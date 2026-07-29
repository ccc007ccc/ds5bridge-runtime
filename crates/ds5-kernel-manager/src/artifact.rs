//! Bounded preparation and independent inspection of validated kernel modules.
//!
//! Inputs have already been selected by a signed manifest, but this layer still
//! treats every byte as hostile. It follows no links, enforces both compressed
//! and decompressed limits, verifies both hashes, and checks the ELF module's
//! own metadata before a path can reach a loader.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use object::{BinaryFormat, Object, ObjectSection};
use rustix::fs::{open, Mode, OFlags};
use sha2::{Digest, Sha256};

use crate::{Error, ValidatedBundle, ValidatedModule};

pub const MAX_COMPRESSED_MODULE_SIZE: u64 = 16 * 1024 * 1024;
pub const MAX_UNCOMPRESSED_MODULE_SIZE: u64 = 64 * 1024 * 1024;
pub const MAX_BUNDLE_UNCOMPRESSED_SIZE: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedModule {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum PreparationError {
    #[error("unsafe kernel artifact directory: {0}")]
    UnsafeDirectory(PathBuf),
    #[error("kernel artifact directory is not empty: {0}")]
    OutputNotEmpty(PathBuf),
    #[error("kernel artifact path is unsafe: {0}")]
    UnsafeFile(PathBuf),
    #[error("kernel artifact I/O at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Validation(#[from] Error),
    #[error("module {module} decompression failed: {source}")]
    Decompression {
        module: String,
        #[source]
        source: std::io::Error,
    },
    #[error("module {module} is not a supported ELF object: {reason}")]
    ModuleFormat { module: String, reason: String },
    #[error("module {module} has no .modinfo section")]
    MissingModinfo { module: String },
    #[error("module {module} has duplicate .modinfo field {field}")]
    DuplicateModinfo { module: String, field: String },
    #[error("module {module} metadata {field} mismatch: expected {expected}, got {actual}")]
    ModuleMetadata {
        module: String,
        field: &'static str,
        expected: String,
        actual: String,
    },
    #[error("validated bundle exceeds the {limit}-byte uncompressed limit")]
    BundleTooLarge { limit: u64 },
}

pub type PreparationResult<T> = std::result::Result<T, PreparationError>;

pub fn prepare_bundle(
    bundle: &ValidatedBundle,
    source_directory: &Path,
    output_directory: &Path,
) -> PreparationResult<Vec<PreparedModule>> {
    require_private_directory(source_directory)?;
    require_private_directory(output_directory)?;
    if fs::read_dir(output_directory)
        .map_err(|source| io_error(output_directory, source))?
        .next()
        .is_some()
    {
        return Err(PreparationError::OutputNotEmpty(
            output_directory.to_owned(),
        ));
    }

    let total = bundle.modules.iter().try_fold(0u64, |total, module| {
        total.checked_add(module.uncompressed_size)
    });
    if total.is_none_or(|total| total > MAX_BUNDLE_UNCOMPRESSED_SIZE) {
        return Err(PreparationError::BundleTooLarge {
            limit: MAX_BUNDLE_UNCOMPRESSED_SIZE,
        });
    }

    let mut prepared = Vec::with_capacity(bundle.modules.len());
    let result = (|| {
        for module in &bundle.modules {
            let compressed_path = source_directory.join(&module.file);
            let compressed =
                read_exact_private_file(&compressed_path, module.size, MAX_COMPRESSED_MODULE_SIZE)?;
            crate::verify_artifact(
                Cursor::new(&compressed),
                module.size,
                &module.compressed_sha256,
            )?;

            let output_path = output_directory.join(&module.uncompressed_file);
            decode_module(module, &compressed, &output_path)?;
            inspect_module(module, &output_path)?;
            prepared.push(PreparedModule {
                name: module.name.clone(),
                path: output_path,
            });
        }
        Ok(())
    })();
    if let Err(error) = result {
        for module in &prepared {
            let _ = fs::remove_file(&module.path);
        }
        for module in &bundle.modules {
            let _ = fs::remove_file(output_directory.join(&module.uncompressed_file));
        }
        return Err(error);
    }
    Ok(prepared)
}

fn require_private_directory(path: &Path) -> PreparationResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(PreparationError::UnsafeDirectory(path.to_owned()));
    }
    Ok(())
}

fn read_exact_private_file(path: &Path, expected: u64, limit: u64) -> PreparationResult<Vec<u8>> {
    if expected > limit || expected > usize::MAX as u64 {
        return Err(PreparationError::UnsafeFile(path.to_owned()));
    }
    let descriptor = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|source| io_error(path, source.into()))?;
    let file = File::from(descriptor);
    let metadata = file.metadata().map_err(|source| io_error(path, source))?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o022 != 0
        || metadata.len() != expected
    {
        return Err(PreparationError::UnsafeFile(path.to_owned()));
    }
    let mut bytes = Vec::with_capacity(expected as usize);
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| io_error(path, source))?;
    if bytes.len() as u64 != expected {
        return Err(Error::SizeMismatch {
            expected,
            actual: bytes.len() as u64,
        }
        .into());
    }
    Ok(bytes)
}

fn decode_module(
    module: &ValidatedModule,
    compressed: &[u8],
    output_path: &Path,
) -> PreparationResult<()> {
    if module.uncompressed_size > MAX_UNCOMPRESSED_MODULE_SIZE {
        return Err(Error::ArtifactTooLarge {
            module: module.name.clone(),
            kind: "uncompressed",
            actual: module.uncompressed_size,
            limit: MAX_UNCOMPRESSED_MODULE_SIZE,
        }
        .into());
    }
    let mut decoder =
        zstd::stream::read::Decoder::new(Cursor::new(compressed)).map_err(|source| {
            PreparationError::Decompression {
                module: module.name.clone(),
                source,
            }
        })?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output_path)
        .map_err(|source| io_error(output_path, source))?;
    let mut digest = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = decoder
            .read(&mut buffer)
            .map_err(|source| PreparationError::Decompression {
                module: module.name.clone(),
                source,
            })?;
        if read == 0 {
            break;
        }
        size = size.saturating_add(read as u64);
        if size > module.uncompressed_size || size > MAX_UNCOMPRESSED_MODULE_SIZE {
            return Err(Error::SizeMismatch {
                expected: module.uncompressed_size,
                actual: size,
            }
            .into());
        }
        output
            .write_all(&buffer[..read])
            .map_err(|source| io_error(output_path, source))?;
        digest.update(&buffer[..read]);
    }
    if size != module.uncompressed_size {
        return Err(Error::SizeMismatch {
            expected: module.uncompressed_size,
            actual: size,
        }
        .into());
    }
    let actual_hash = format!("{:x}", digest.finalize());
    if actual_hash != module.uncompressed_sha256 {
        return Err(Error::HashMismatch {
            expected: module.uncompressed_sha256.clone(),
            actual: actual_hash,
        }
        .into());
    }
    output
        .sync_all()
        .map_err(|source| io_error(output_path, source))?;
    Ok(())
}

pub fn inspect_module(module: &ValidatedModule, path: &Path) -> PreparationResult<()> {
    let bytes =
        read_exact_private_file(path, module.uncompressed_size, MAX_UNCOMPRESSED_MODULE_SIZE)?;
    let object =
        object::File::parse(bytes.as_slice()).map_err(|error| PreparationError::ModuleFormat {
            module: module.name.clone(),
            reason: error.to_string(),
        })?;
    if object.format() != BinaryFormat::Elf {
        return Err(PreparationError::ModuleFormat {
            module: module.name.clone(),
            reason: "not ELF".into(),
        });
    }
    let section =
        object
            .section_by_name(".modinfo")
            .ok_or_else(|| PreparationError::MissingModinfo {
                module: module.name.clone(),
            })?;
    let data = section
        .uncompressed_data()
        .map_err(|error| PreparationError::ModuleFormat {
            module: module.name.clone(),
            reason: error.to_string(),
        })?;
    let metadata = parse_modinfo(&module.name, &data)?;

    require_metadata(module, &metadata, "name", &module.name)?;
    require_metadata(module, &metadata, "version", &module.version)?;
    require_metadata(module, &metadata, "vermagic", &module.vermagic)?;
    require_metadata(module, &metadata, "ds5bridge_abi", &module.abi.to_string())?;
    require_metadata(
        module,
        &metadata,
        "ds5bridge_stage",
        &module.implementation_stage.to_string(),
    )?;
    if let Some(expected) = module.upstream_commit.as_deref() {
        require_metadata(module, &metadata, "ds5bridge_upstream_commit", expected)?;
    }
    let actual_dependencies: BTreeSet<_> = metadata
        .get("depends")
        .map(String::as_str)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|dependency| !dependency.is_empty())
        .collect();
    let expected_dependencies: BTreeSet<_> = module
        .kernel_dependencies
        .iter()
        .map(String::as_str)
        .collect();
    if actual_dependencies != expected_dependencies {
        return Err(PreparationError::ModuleMetadata {
            module: module.name.clone(),
            field: "depends",
            expected: module.kernel_dependencies.join(","),
            actual: metadata.get("depends").cloned().unwrap_or_default(),
        });
    }
    Ok(())
}

fn parse_modinfo(module: &str, data: &[u8]) -> PreparationResult<BTreeMap<String, String>> {
    const FIELDS: [&str; 7] = [
        "name",
        "version",
        "vermagic",
        "depends",
        "ds5bridge_abi",
        "ds5bridge_stage",
        "ds5bridge_upstream_commit",
    ];
    let mut values = BTreeMap::new();
    for entry in data
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let Some(separator) = entry.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        let Ok(key) = std::str::from_utf8(&entry[..separator]) else {
            continue;
        };
        if !FIELDS.contains(&key) {
            continue;
        }
        let value = std::str::from_utf8(&entry[separator + 1..]).map_err(|error| {
            PreparationError::ModuleFormat {
                module: module.to_owned(),
                reason: format!("non-UTF-8 .modinfo {key}: {error}"),
            }
        })?;
        if values.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(PreparationError::DuplicateModinfo {
                module: module.to_owned(),
                field: key.to_owned(),
            });
        }
    }
    Ok(values)
}

fn require_metadata(
    module: &ValidatedModule,
    metadata: &BTreeMap<String, String>,
    field: &'static str,
    expected: &str,
) -> PreparationResult<()> {
    let actual = metadata.get(field).cloned().unwrap_or_default();
    let comparable = match field {
        "ds5bridge_abi" | "ds5bridge_stage" => actual.trim(),
        _ => actual.as_str(),
    };
    if comparable == expected {
        Ok(())
    } else {
        Err(PreparationError::ModuleMetadata {
            module: module.name.clone(),
            field,
            expected: expected.to_owned(),
            actual,
        })
    }
}

fn io_error(path: &Path, source: std::io::Error) -> PreparationError {
    PreparationError::Io {
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use object::write::Object as WriteObject;
    use object::{Architecture, Endianness, SectionKind};
    use std::os::unix::fs::PermissionsExt;

    fn fixture_module(name: &str, abi: u32) -> (ValidatedModule, Vec<u8>) {
        let version = "0.10.0";
        let stage = 8;
        let vermagic = "6.16.12-test SMP preempt mod_unload ";
        let upstream = "0123456789abcdef0123456789abcdef01234567";
        let modinfo = format!(
            "name={name}\0version={version}\0vermagic={vermagic}\0depends=udc-core\0\
             ds5bridge_abi=  {abi}\0ds5bridge_stage={stage}\0\
             ds5bridge_upstream_commit={upstream}\0"
        );
        let mut object =
            WriteObject::new(BinaryFormat::Elf, Architecture::X86_64, Endianness::Little);
        let section =
            object.add_section(Vec::new(), b".modinfo".to_vec(), SectionKind::ReadOnlyData);
        object.append_section_data(section, modinfo.as_bytes(), 1);
        let bytes = object.write().unwrap();
        let compressed = zstd::stream::encode_all(Cursor::new(&bytes), 3).unwrap();
        let module = ValidatedModule {
            name: name.into(),
            role: "virtual-controller".into(),
            version: version.into(),
            abi,
            implementation_stage: stage,
            vermagic: vermagic.into(),
            upstream_commit: Some(upstream.into()),
            kernel_dependencies: vec!["udc-core".into()],
            file: format!("{name}.ko.zst"),
            size: compressed.len() as u64,
            compressed_sha256: crate::sha256_hex(Cursor::new(&compressed)).unwrap(),
            uncompressed_file: format!("{name}.ko"),
            uncompressed_size: bytes.len() as u64,
            uncompressed_sha256: crate::sha256_hex(Cursor::new(&bytes)).unwrap(),
        };
        (module, compressed)
    }

    fn directories() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let output = root.path().join("output");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&output).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&output, fs::Permissions::from_mode(0o700)).unwrap();
        (root, source, output)
    }

    fn write_compressed(source: &Path, module: &ValidatedModule, bytes: &[u8]) {
        let path = source.join(&module.file);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn bundle(module: ValidatedModule) -> ValidatedBundle {
        ValidatedBundle {
            target_id: "test-x86_64".into(),
            bundle_name: "ds5bridge-native-usb".into(),
            implementation_stage: 8,
            descriptor_contract_revision: 2,
            manifest_sha256: "a".repeat(64),
            modules: vec![module],
        }
    }

    #[test]
    fn a_verified_zstd_module_is_prepared_and_inspected() {
        let (_root, source, output) = directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        write_compressed(&source, &module, &compressed);

        let prepared = prepare_bundle(&bundle(module), &source, &output).unwrap();
        assert_eq!(prepared.len(), 1);
        assert!(prepared[0].path.is_file());
        assert_eq!(
            fs::metadata(&prepared[0].path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn a_symlinked_compressed_artifact_is_rejected() {
        let (_root, source, output) = directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let target = source.join("bytes");
        fs::write(&target, &compressed).unwrap();
        std::os::unix::fs::symlink(&target, source.join(&module.file)).unwrap();

        assert!(matches!(
            prepare_bundle(&bundle(module), &source, &output),
            Err(PreparationError::Io { .. }) | Err(PreparationError::UnsafeFile(_))
        ));
        assert!(fs::read_dir(output).unwrap().next().is_none());
    }

    #[test]
    fn a_bad_compressed_hash_is_rejected_before_any_output_exists() {
        let (_root, source, output) = directories();
        let (mut module, compressed) = fixture_module("ds5bridge_vhci", 4);
        module.compressed_sha256 = "b".repeat(64);
        write_compressed(&source, &module, &compressed);

        assert!(matches!(
            prepare_bundle(&bundle(module), &source, &output),
            Err(PreparationError::Validation(Error::HashMismatch { .. }))
        ));
        assert!(fs::read_dir(output).unwrap().next().is_none());
    }

    #[test]
    fn decompressed_growth_past_the_manifest_is_bounded_and_cleaned() {
        let (_root, source, output) = directories();
        let (mut module, compressed) = fixture_module("ds5bridge_vhci", 4);
        module.uncompressed_size -= 1;
        write_compressed(&source, &module, &compressed);

        assert!(matches!(
            prepare_bundle(&bundle(module), &source, &output),
            Err(PreparationError::Validation(Error::SizeMismatch { .. }))
        ));
        assert!(fs::read_dir(output).unwrap().next().is_none());
    }

    #[test]
    fn internal_module_metadata_must_match_the_signed_manifest() {
        let (_root, source, output) = directories();
        let (mut module, compressed) = fixture_module("ds5bridge_vhci", 4);
        module.abi = 3;
        write_compressed(&source, &module, &compressed);

        assert!(matches!(
            prepare_bundle(&bundle(module), &source, &output),
            Err(PreparationError::ModuleMetadata {
                field: "ds5bridge_abi",
                ..
            })
        ));
        assert!(fs::read_dir(output).unwrap().next().is_none());
    }
}
