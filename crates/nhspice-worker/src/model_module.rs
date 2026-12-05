use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, Read},
    path::Path,
};

const MAX_MODULE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) struct VerifiedModule {
    native_path: CString,
    _file: File,
    #[cfg(windows)]
    _directories: Vec<File>,
}

impl VerifiedModule {
    pub(crate) fn open(path: &Path, expected: &str) -> io::Result<Self> {
        if !path.is_absolute()
            || expected.len() != 64
            || !expected
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "code model requires an absolute path and lowercase SHA-256",
            ));
        }
        Self::open_platform(path, expected)
    }

    pub(crate) fn native_path(&self) -> &CStr {
        &self.native_path
    }

    #[cfg(target_os = "linux")]
    fn open_platform(path: &Path, expected: &str) -> io::Result<Self> {
        use std::{
            fs::OpenOptions,
            io::Write,
            os::fd::{AsRawFd, FromRawFd},
            os::unix::fs::OpenOptionsExt,
        };

        let source = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let bytes = read_verified(&source, expected)?;
        let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
        let create = |flags| {
            // SAFETY: The name is a fixed NUL-terminated string.
            let fd = unsafe { libc::memfd_create(c"nhspice-digital.cm".as_ptr(), flags) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: A successful memfd_create returns a new owned descriptor.
            Ok(unsafe { File::from_raw_fd(fd) })
        };
        let mut file = match create(flags | libc::MFD_EXEC) {
            // Older kernels reject the flag and already create executable memfds.
            Err(error) if error.raw_os_error() == Some(libc::EINVAL) => create(flags)?,
            result => result?,
        };
        file.write_all(&bytes)?;
        let fd = file.as_raw_fd();
        let seals =
            libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
        // SAFETY: fd is open and seals is the integer mask required by F_ADD_SEALS.
        if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let native_path = CString::new(format!("/proc/self/fd/{fd}")).map_err(io::Error::other)?;
        Ok(Self {
            native_path,
            _file: file,
        })
    }

    #[cfg(windows)]
    fn open_platform(path: &Path, expected: &str) -> io::Result<Self> {
        use std::{
            fs::{self, OpenOptions},
            os::windows::fs::{MetadataExt, OpenOptionsExt},
            path::{Component, Prefix},
        };

        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

        let invalid_path = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "code model requires a local path without reparse points",
            )
        };
        let mut components = path.components();
        if !matches!(
            (components.next(), components.next()),
            (Some(Component::Prefix(prefix)), Some(Component::RootDir))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        ) || !components.all(|component| {
            matches!(component, Component::Normal(part) if part.to_str().is_some_and(|part|
                !part.contains([':', '*', '?', '"', '<', '>', '|']) && !part.ends_with(['.', ' '])
            ))
        }) || path.file_name().is_none()
        {
            return Err(invalid_path());
        }

        // Keep each directory open without share-delete through the loader's path reopen.
        let parent = path.parent().ok_or_else(invalid_path)?;
        let mut directories = Vec::new();
        for directory in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let handle = OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(directory)?;
            let metadata = handle.metadata()?;
            if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(invalid_path());
            }
            directories.push(handle);
        }

        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid_path());
        }
        read_verified(&file, expected)?;
        let canonical = fs::canonicalize(path)?;
        let native_path = CString::new(canonical.to_str().ok_or_else(invalid_path)?)
            .map_err(|_| invalid_path())?;
        Ok(Self {
            native_path,
            _file: file,
            _directories: directories,
        })
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn open_platform(_path: &Path, _expected: &str) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "trusted code model loading is unavailable on this OS",
        ))
    }
}

fn read_verified(file: &File, expected: &str) -> io::Result<Vec<u8>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || !(1..=MAX_MODULE_BYTES).contains(&metadata.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "code model is not a nonempty regular file within the size limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_MODULE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty()
        || bytes.len() as u64 > MAX_MODULE_BYTES
        || format!("{:x}", Sha256::digest(&bytes)) != expected
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "code model SHA-256 mismatch or size limit exceeded",
        ));
    }
    Ok(bytes)
}
