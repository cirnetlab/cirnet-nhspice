use crate::model_module::VerifiedModule;
use nhspice::{csep, MAX_DECK_BYTES};
use nhspice_sys as native;
use sha2::{Digest, Sha256};
use std::{
    ffi::CStr,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::{self, Read},
    path::Path,
};

const CATALOG: &str = "88104d725c99feaa97377c2b088fc6ba71347ed9557e484ecb6202a030c19e6a";
const BINDINGS: &str = "5e0a62f2216612dd14c967c38a8674ca91814d6074f52422cd971ae10b818405";

struct Definition {
    file: &'static str,
    digest: &'static str,
    name: &'static str,
    pins: usize,
}

const CIDER_SLOT: usize = 7;

const DEFINITIONS: [Definition; 8] = [
    Definition {
        file: "hc08.cir",
        digest: "0049ff4371cdc3e67f536fa5f6170ecaf9b5be3fd4fd538e5221856fbcf89389",
        name: "EDU_HC08",
        pins: 14,
    },
    Definition {
        file: "led.cir",
        digest: "6b66ec38b5782146658bd0528b681cb308016cae09953018aeb3bcdf2dba476a",
        name: "EDU_LED",
        pins: 2,
    },
    Definition {
        file: "clock.cir",
        digest: "186b4ac2d6ae335087b36351949e79197fe6ec5b876111df7749bbda4b425fa7",
        name: "EDU_CLOCK",
        pins: 2,
    },
    Definition {
        file: "switch.cir",
        digest: "5704adc8bd14e4cba13c84fd8ca1814b7604dda8bd6994e8a53a3bf192532a6a",
        name: "EDU_SWITCH",
        pins: 2,
    },
    Definition {
        file: "resistor.cir",
        digest: "defcbf38c0a391b7d4ef4c303f5865351ea3b2a5faa83145dcebc502f9e26389",
        name: "EDU_RESISTOR",
        pins: 2,
    },
    Definition {
        file: "capacitor.cir",
        digest: "ddbea6510a58c3f6929e6e05cdd874a353a7c087c53341986b75ddcdb1c6ce17",
        name: "EDU_CAPACITOR",
        pins: 2,
    },
    Definition {
        file: "inductor.cir",
        digest: "39a4d6d61f79297dc64710f4dd89d5b16606fd44b6f1fc7fa1a09983b62d917f",
        name: "EDU_INDUCTOR",
        pins: 2,
    },
    Definition {
        file: "numerical-diode.cir",
        digest: "a8d15d5e096f01ad2a5e7800793ae033810115b5fb21c1d093a2e6619532e6ce",
        name: "NV_CIDER_DIODE",
        pins: 2,
    },
];

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_verified(path: &Path, expected: &str) -> io::Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid("model package entry must not be a reparse point"));
        }
    }
    if !metadata.is_file() {
        return Err(invalid("model package entry must be a regular file"));
    }
    let mut data = Vec::new();
    file.take((MAX_DECK_BYTES + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > MAX_DECK_BYTES || format!("{:x}", Sha256::digest(&data)) != expected {
        return Err(invalid("model package entry digest mismatch"));
    }
    Ok(data)
}

pub(crate) struct ModelAssets {
    sources: Vec<Vec<u8>>,
    module: VerifiedModule,
}

impl ModelAssets {
    pub(crate) fn open(
        root: &Path,
        module: &Path,
        digest: &str,
        numerical_model: Option<&Path>,
    ) -> io::Result<Self> {
        let resource_dir = root.join("models");
        if !fs::symlink_metadata(root)?.is_dir() || !fs::symlink_metadata(&resource_dir)?.is_dir() {
            return Err(invalid("model package must be a regular directory"));
        }
        read_verified(&root.join("catalog.json"), CATALOG)?;
        read_verified(&root.join("bindings.json"), BINDINGS)?;
        let mut sources: Vec<Vec<u8>> = DEFINITIONS[..CIDER_SLOT]
            .iter()
            .map(|definition| read_verified(&resource_dir.join(definition.file), definition.digest))
            .collect::<io::Result<_>>()?;
        if let Some(path) = numerical_model {
            sources.push(read_verified(path, DEFINITIONS[CIDER_SLOT].digest)?);
        }
        Ok(Self {
            sources,
            module: VerifiedModule::open(module, digest)?,
        })
    }

    pub(crate) fn has_numerical_model(&self) -> bool {
        self.sources.len() > CIDER_SLOT
    }

    pub(crate) fn native_module(&self) -> &CStr {
        self.module.native_path()
    }

    pub(crate) fn render(
        &self,
        primitives: &str,
        placements: &[csep::Placement],
    ) -> io::Result<(String, Vec<native::Model>)> {
        let mut deck = String::from(primitives);
        let mut native_models = Vec::new();
        let mut used = [false; DEFINITIONS.len()];
        for (index, placement) in placements.iter().enumerate() {
            let slot = usize::from(placement.model)
                .checked_sub(1)
                .ok_or_else(|| invalid("unknown model slot"))?;
            let definition = DEFINITIONS
                .get(slot)
                .ok_or_else(|| invalid("unknown model slot"))?;
            if placement.nodes.len() != definition.pins {
                return Err(invalid("wrong number of model terminals"));
            }
            write!(deck, "\nx{}", index + 1).unwrap();
            for node in &placement.nodes {
                if *node == 0 {
                    deck.push_str(" 0");
                } else {
                    write!(deck, " n{node}").unwrap();
                }
            }
            write!(deck, " {}", definition.name).unwrap();
            if !used[slot] {
                used[slot] = true;
                let source = self
                    .sources
                    .get(slot)
                    .ok_or_else(|| invalid("model slot unavailable in selected profile"))?;
                native_models.push(native::Model {
                    name: definition.name.as_ptr().cast(),
                    name_size: definition.name.len() as u32,
                    pin_count: definition.pins as u32,
                    source: source.as_ptr().cast(),
                    source_size: source.len() as u32,
                });
            }
        }
        if deck.len() > MAX_DECK_BYTES {
            return Err(invalid("compiled model deck exceeds limit"));
        }
        Ok((deck, native_models))
    }
}
