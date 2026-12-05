use crate::model_module::VerifiedModule;
use nhspice::{csep, MAX_DECK_BYTES};
use nhspice_sys as native;
use serde::Deserialize;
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

const CIDER_SLOT: usize = 7;
const CIDER_NAME: &str = "NV_CIDER_DIODE";
const CIDER_DIGEST: &str = "a8d15d5e096f01ad2a5e7800793ae033810115b5fb21c1d093a2e6619532e6ce";

#[derive(Deserialize)]
struct Catalog {
    schema_version: u32,
    models: Vec<CatalogModel>,
}

#[derive(Deserialize)]
struct CatalogModel {
    native_subcircuit: String,
    resource: String,
    sha256: String,
}

struct Definition {
    name: String,
    pins: usize,
    source: Vec<u8>,
}

fn catalog_models(bytes: &[u8]) -> io::Result<Vec<CatalogModel>> {
    let catalog: Catalog =
        serde_json::from_slice(bytes).map_err(|_| invalid("invalid trusted model catalog"))?;
    if catalog.schema_version != 1 || catalog.models.is_empty() || catalog.models.len() > CIDER_SLOT
    {
        return Err(invalid("unsupported trusted model catalog"));
    }
    Ok(catalog.models)
}

fn model_file(resource: &str) -> io::Result<&str> {
    let file = resource
        .strip_prefix("models/")
        .and_then(|name| name.strip_suffix(".cir"))
        .filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        })
        .ok_or_else(|| invalid("invalid trusted model resource name"))?;
    Ok(&resource["models/".len()..][..file.len() + ".cir".len()])
}

// Read only the interface of a hash-verified subcircuit. Native owns SPICE parsing.
fn subcircuit_pins(bytes: &[u8], name: &str) -> io::Result<usize> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(invalid("invalid trusted model subcircuit name"));
    }
    let source = std::str::from_utf8(bytes).map_err(|_| invalid("invalid model encoding"))?;
    let mut interfaces = source.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        if fields.next()?.eq_ignore_ascii_case(".subckt")
            && fields.next()?.eq_ignore_ascii_case(name)
        {
            Some(
                fields
                    .take_while(|field| !field.eq_ignore_ascii_case("params:"))
                    .count(),
            )
        } else {
            None
        }
    });
    let pins = interfaces
        .next()
        .filter(|pins| (1..=64).contains(pins))
        .ok_or_else(|| invalid("missing or invalid trusted model interface"))?;
    if interfaces.next().is_some() {
        return Err(invalid("duplicate trusted model interface"));
    }
    Ok(pins)
}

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
    models: Vec<Definition>,
    numerical: Option<Definition>,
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
        // Allow only reviewed catalog bytes. Catalog entries cannot approve new model types.
        let catalog = read_verified(&root.join("catalog.json"), CATALOG)?;
        read_verified(&root.join("bindings.json"), BINDINGS)?;
        let models = catalog_models(&catalog)?
            .into_iter()
            .map(|entry| {
                let filename = model_file(&entry.resource)?;
                let source = read_verified(&resource_dir.join(filename), &entry.sha256)?;
                let pins = subcircuit_pins(&source, &entry.native_subcircuit)?;
                Ok(Definition {
                    name: entry.native_subcircuit,
                    pins,
                    source,
                })
            })
            .collect::<io::Result<_>>()?;
        let numerical = numerical_model
            .map(|path| {
                let source = read_verified(path, CIDER_DIGEST)?;
                let pins = subcircuit_pins(&source, CIDER_NAME)?;
                Ok::<_, io::Error>(Definition {
                    name: CIDER_NAME.into(),
                    pins,
                    source,
                })
            })
            .transpose()?;
        Ok(Self {
            models,
            numerical,
            module: VerifiedModule::open(module, digest)?,
        })
    }

    pub(crate) fn has_numerical_model(&self) -> bool {
        self.numerical.is_some()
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
        let mut used = [false; CIDER_SLOT + 1];
        for (index, placement) in placements.iter().enumerate() {
            let slot = usize::from(placement.model)
                .checked_sub(1)
                .ok_or_else(|| invalid("unknown model slot"))?;
            let definition = if slot == CIDER_SLOT {
                self.numerical.as_ref()
            } else {
                self.models.get(slot)
            }
            .ok_or_else(|| invalid("model slot unavailable in selected profile"))?;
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

                native_models.push(native::Model {
                    name: definition.name.as_ptr().cast(),
                    name_size: definition.name.len() as u32,
                    pin_count: definition.pins as u32,
                    source: definition.source.as_ptr().cast(),
                    source_size: definition.source.len() as u32,
                });
            }
        }
        if deck.len() > MAX_DECK_BYTES {
            return Err(invalid("compiled model deck exceeds limit"));
        }
        Ok((deck, native_models))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_order_defines_placement_slots() {
        let catalog = br#"{"schema_version":1,"library":{"id":"fixture","version":"1"},"models":[
            {"component_id":"other","revision":"1","variant":"default","native_subcircuit":"MY_R",
             "resource":"models/r.cir","sha256":"hash","ports":{"A":"a","B":"b"},"hardware_model":null},
            {"component_id":"first","revision":"1","variant":"default","native_subcircuit":"MY_C",
             "resource":"models/c.cir","sha256":"hash","ports":{"A":"a","B":"b"},"hardware_model":null}]}"#;
        let definitions = catalog_models(catalog).unwrap();
        assert_eq!(definitions[0].native_subcircuit, "MY_R");
        assert_eq!(definitions[1].native_subcircuit, "MY_C");
        assert_eq!(
            subcircuit_pins(b".subckt MY_R a b params: R=1k\n.ends MY_R", "MY_R").unwrap(),
            2
        );
        assert!(subcircuit_pins(b".subckt OTHER a b\n.ends OTHER", "MY_R").is_err());
    }
}
