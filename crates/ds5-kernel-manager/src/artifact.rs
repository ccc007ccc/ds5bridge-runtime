//! Bounded preparation and independent inspection of validated kernel modules.
//!
//! Inputs have already been selected by a policy-verified manifest, but this
//! layer still treats every byte as hostile. It follows no links, enforces both
//! compressed and decompressed limits, verifies both hashes, and checks the ELF
//! module's own metadata before a path can reach a loader.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use object::{BinaryFormat, Object, ObjectSection};
use rustix::fs::{open, renameat_with, Mode, OFlags, RenameFlags, CWD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Contract, Error, Target, ValidatedBundle, ValidatedModule};

pub const MAX_COMPRESSED_MODULE_SIZE: u64 = 16 * 1024 * 1024;
pub const MAX_UNCOMPRESSED_MODULE_SIZE: u64 = 64 * 1024 * 1024;
pub const MAX_BUNDLE_UNCOMPRESSED_SIZE: u64 = 128 * 1024 * 1024;
pub const MAX_CACHE_RECEIPT_SIZE: u64 = 1024 * 1024;

const CACHE_RECEIPT_SCHEMA: u32 = 1;
const CACHE_RECEIPT_FILE: &str = "receipt.json";
const MAX_STAGING_ATTEMPTS: u64 = 32;
static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedModule {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedBundle {
    pub path: PathBuf,
    pub bundle: ValidatedBundle,
    pub modules: Vec<PreparedModule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CacheReceipt {
    schema: u32,
    bundle: ValidatedBundle,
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
    #[error("kernel cache receipt is unexpectedly large: {0} bytes")]
    ReceiptTooLarge(u64),
    #[error("unsupported kernel cache receipt schema {0}")]
    ReceiptSchema(u32),
    #[error("kernel cache receipt does not match its content-addressed entry: {0}")]
    ReceiptMismatch(PathBuf),
    #[error("unexpected kernel cache entry: {0}")]
    UnexpectedCacheEntry(PathBuf),
    #[error("missing kernel cache entry: {0}")]
    MissingCacheEntry(PathBuf),
    #[error("cannot allocate a private kernel cache staging directory below {0}")]
    CannotAllocateStaging(PathBuf),
}

pub type PreparationResult<T> = std::result::Result<T, PreparationError>;

pub fn publish_bundle(
    bundle: &ValidatedBundle,
    source_directory: &Path,
    cache_root: &Path,
    contract: &Contract,
    target: &Target,
) -> PreparationResult<CachedBundle> {
    require_private_directory(source_directory)?;
    require_private_directory(cache_root)?;
    validate_receipt_bundle(bundle, contract, target)?;

    let cache_directory = cache_root.join(&bundle.manifest_sha256);
    match fs::symlink_metadata(&cache_directory) {
        Ok(_) => {
            let cached = load_cached_bundle(&cache_directory, contract, target)?;
            return require_matching_receipt(cached, bundle);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(io_error(&cache_directory, source)),
    }

    let staging = create_staging_directory(cache_root)?;
    let staged = (|| {
        prepare_bundle(bundle, source_directory, &staging)?;
        write_cache_receipt(bundle, &staging)?;
        sync_directory(&staging)
    })();
    if let Err(error) = staged {
        cleanup_staging_directory(bundle, &staging)?;
        return Err(error);
    }

    match renameat_with(CWD, &staging, CWD, &cache_directory, RenameFlags::NOREPLACE) {
        Ok(()) => {
            sync_directory(cache_root)?;
            let cached = load_cached_bundle(&cache_directory, contract, target)?;
            require_matching_receipt(cached, bundle)
        }
        Err(error) if error == rustix::io::Errno::EXIST => {
            cleanup_staging_directory(bundle, &staging)?;
            let cached = load_cached_bundle(&cache_directory, contract, target)?;
            require_matching_receipt(cached, bundle)
        }
        Err(error) => {
            cleanup_staging_directory(bundle, &staging)?;
            Err(io_error(&cache_directory, error.into()))
        }
    }
}

pub fn load_cached_bundle(
    cache_directory: &Path,
    contract: &Contract,
    target: &Target,
) -> PreparationResult<CachedBundle> {
    load_cached_bundle_inner(cache_directory, contract, target, true)
}

/// Validate a cache entry for schema-aware removal without assuming it belongs
/// to the currently running kernel. Historical entries remain removable only
/// when their own receipt still satisfies the embedded consumer contract.
pub fn load_cached_bundle_for_cleanup(
    cache_directory: &Path,
    contract: &Contract,
    content_addressed: bool,
) -> PreparationResult<CachedBundle> {
    require_private_directory(cache_directory)?;
    let receipt_path = cache_directory.join(CACHE_RECEIPT_FILE);
    let receipt_bytes = read_bounded_private_file(&receipt_path, MAX_CACHE_RECEIPT_SIZE)?;
    let receipt: CacheReceipt = serde_json::from_slice(&receipt_bytes)
        .map_err(Error::from)
        .map_err(PreparationError::from)?;
    if receipt.schema != CACHE_RECEIPT_SCHEMA {
        return Err(PreparationError::ReceiptSchema(receipt.schema));
    }
    validate_receipt_bundle_for_cleanup(&receipt.bundle, contract)?;
    if content_addressed
        && cache_directory.file_name().and_then(|name| name.to_str())
            != Some(receipt.bundle.manifest_sha256.as_str())
    {
        return Err(PreparationError::ReceiptMismatch(
            cache_directory.to_owned(),
        ));
    }

    load_cached_bundle_from_receipt(cache_directory, receipt)
}

fn validate_receipt_bundle_for_cleanup(
    bundle: &ValidatedBundle,
    contract: &Contract,
) -> PreparationResult<()> {
    contract.validate()?;
    crate::require_safe_name("cache.target_id", &bundle.target_id)?;
    crate::require_manifest_value("cache.architecture", &bundle.architecture)?;
    crate::require_manifest_value("cache.kernel_release", &bundle.kernel_release)?;
    crate::require_hash("cache.manifest_sha256", &bundle.manifest_sha256)?;
    if bundle.bundle_name != contract.bundle.name {
        return Err(Error::BundleName {
            expected: contract.bundle.name.clone(),
            actual: bundle.bundle_name.clone(),
        }
        .into());
    }
    if bundle.modules.len() != contract.bundle.modules.len() {
        return Err(Error::ModuleSet.into());
    }

    let mut names = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut total = 0u64;
    for module in &bundle.modules {
        let expected = contract
            .bundle
            .modules
            .iter()
            .find(|expected| expected.name == module.name)
            .ok_or(Error::ModuleSet)?;
        if !names.insert(module.name.as_str()) {
            return Err(Error::ModuleSet.into());
        }
        crate::require_safe_name("cache.module.name", &module.name)?;
        crate::require_safe_name("cache.module.role", &module.role)?;
        crate::require_safe_name("cache.module.file", &module.file)?;
        crate::require_safe_name("cache.module.uncompressed_file", &module.uncompressed_file)?;
        if module.version.is_empty() || module.vermagic.is_empty() {
            return Err(Error::EmptyModuleVersion(module.name.clone()).into());
        }
        if module.file != expected.artifact_file {
            return Err(Error::ArtifactFile {
                module: module.name.clone(),
                expected: expected.artifact_file.clone(),
                actual: module.file.clone(),
            }
            .into());
        }
        if module.uncompressed_file != expected.uncompressed_artifact_file {
            return Err(Error::UncompressedArtifactFile {
                module: module.name.clone(),
                expected: expected.uncompressed_artifact_file.clone(),
                actual: module.uncompressed_file.clone(),
            }
            .into());
        }
        if module.size == 0
            || module.size > MAX_COMPRESSED_MODULE_SIZE
            || module.uncompressed_size == 0
            || module.uncompressed_size > MAX_UNCOMPRESSED_MODULE_SIZE
        {
            return Err(Error::ArtifactTooLarge {
                module: module.name.clone(),
                kind: "cleanup",
                actual: module.size.max(module.uncompressed_size),
                limit: MAX_UNCOMPRESSED_MODULE_SIZE,
            }
            .into());
        }
        crate::require_hash("cache.module.compressed_sha256", &module.compressed_sha256)?;
        crate::require_hash(
            "cache.module.uncompressed_sha256",
            &module.uncompressed_sha256,
        )?;
        if let Some(upstream_commit) = module.upstream_commit.as_deref() {
            if !crate::is_lower_hex(upstream_commit, 40) {
                return Err(Error::InvalidHex {
                    field: "cache.module.upstream_commit",
                    value: upstream_commit.to_owned(),
                }
                .into());
            }
        }
        let mut dependencies = BTreeSet::new();
        for dependency in &module.kernel_dependencies {
            crate::require_safe_name("cache.module.kernel_dependencies", dependency)?;
            if !dependencies.insert(dependency.as_str()) {
                return Err(Error::ModuleSet.into());
            }
        }
        if !files.insert(module.file.as_str())
            || !files.insert(module.uncompressed_file.as_str())
            || module.uncompressed_file == CACHE_RECEIPT_FILE
        {
            return Err(Error::ModuleSet.into());
        }
        total = total
            .checked_add(module.uncompressed_size)
            .ok_or(Error::ArtifactTooLarge {
                module: module.name.clone(),
                kind: "uncompressed bundle",
                actual: u64::MAX,
                limit: MAX_BUNDLE_UNCOMPRESSED_SIZE,
            })?;
    }
    if names
        != contract
            .bundle
            .modules
            .iter()
            .map(|module| module.name.as_str())
            .collect()
        || total > MAX_BUNDLE_UNCOMPRESSED_SIZE
    {
        return Err(Error::ModuleSet.into());
    }
    Ok(())
}

fn load_cached_bundle_inner(
    cache_directory: &Path,
    contract: &Contract,
    target: &Target,
    content_addressed: bool,
) -> PreparationResult<CachedBundle> {
    require_private_directory(cache_directory)?;
    let receipt_path = cache_directory.join(CACHE_RECEIPT_FILE);
    let receipt_bytes = read_bounded_private_file(&receipt_path, MAX_CACHE_RECEIPT_SIZE)?;
    let receipt: CacheReceipt = serde_json::from_slice(&receipt_bytes)
        .map_err(Error::from)
        .map_err(PreparationError::from)?;
    if receipt.schema != CACHE_RECEIPT_SCHEMA {
        return Err(PreparationError::ReceiptSchema(receipt.schema));
    }
    validate_receipt_bundle(&receipt.bundle, contract, target)?;
    if content_addressed
        && cache_directory.file_name().and_then(|name| name.to_str())
            != Some(receipt.bundle.manifest_sha256.as_str())
    {
        return Err(PreparationError::ReceiptMismatch(
            cache_directory.to_owned(),
        ));
    }

    load_cached_bundle_from_receipt(cache_directory, receipt)
}

fn load_cached_bundle_from_receipt(
    cache_directory: &Path,
    receipt: CacheReceipt,
) -> PreparationResult<CachedBundle> {
    let mut expected_entries: BTreeSet<_> = receipt
        .bundle
        .modules
        .iter()
        .map(|module| module.uncompressed_file.as_str())
        .collect();
    expected_entries.insert(CACHE_RECEIPT_FILE);
    for entry in
        fs::read_dir(cache_directory).map_err(|source| io_error(cache_directory, source))?
    {
        let entry = entry.map_err(|source| io_error(cache_directory, source))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(PreparationError::UnexpectedCacheEntry(entry.path()));
        };
        if !expected_entries.remove(name.as_str()) {
            return Err(PreparationError::UnexpectedCacheEntry(entry.path()));
        }
    }
    if let Some(missing) = expected_entries.into_iter().next() {
        return Err(PreparationError::MissingCacheEntry(
            cache_directory.join(missing),
        ));
    }

    let mut modules = Vec::with_capacity(receipt.bundle.modules.len());
    for module in &receipt.bundle.modules {
        let path = cache_directory.join(&module.uncompressed_file);
        inspect_module(module, &path)?;
        modules.push(PreparedModule {
            name: module.name.clone(),
            path,
        });
    }
    Ok(CachedBundle {
        path: cache_directory.to_owned(),
        bundle: receipt.bundle,
        modules,
    })
}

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

pub(crate) fn validate_receipt_bundle(
    bundle: &ValidatedBundle,
    contract: &Contract,
    target: &Target,
) -> PreparationResult<()> {
    contract.validate()?;
    crate::require_safe_name("cache.target_id", &bundle.target_id)?;
    crate::require_manifest_value("cache.architecture", &bundle.architecture)?;
    crate::require_manifest_value("cache.kernel_release", &bundle.kernel_release)?;
    crate::require_hash("cache.manifest_sha256", &bundle.manifest_sha256)?;
    if bundle.architecture != target.architecture {
        return Err(Error::Architecture {
            expected: target.architecture.clone(),
            actual: bundle.architecture.clone(),
        }
        .into());
    }
    if bundle.kernel_release != target.kernel_release {
        return Err(Error::KernelRelease {
            expected: target.kernel_release.clone(),
            actual: bundle.kernel_release.clone(),
        }
        .into());
    }
    if bundle.bundle_name != contract.bundle.name {
        return Err(Error::BundleName {
            expected: contract.bundle.name.clone(),
            actual: bundle.bundle_name.clone(),
        }
        .into());
    }
    if bundle.implementation_stage < contract.bundle.minimum_implementation_stage {
        return Err(Error::BundleStage {
            minimum: contract.bundle.minimum_implementation_stage,
            actual: bundle.implementation_stage,
        }
        .into());
    }
    if bundle.descriptor_contract_revision != contract.bundle.descriptor_contract_revision {
        return Err(Error::DescriptorContractRevision {
            expected: contract.bundle.descriptor_contract_revision,
            actual: bundle.descriptor_contract_revision,
        }
        .into());
    }
    if bundle.modules.len() != contract.bundle.load_order.len()
        || bundle
            .modules
            .iter()
            .map(|module| module.name.as_str())
            .ne(contract.bundle.load_order.iter().map(String::as_str))
    {
        return Err(Error::LoadOrder.into());
    }

    let mut files = BTreeSet::new();
    let mut total = 0u64;
    for module in &bundle.modules {
        let expected = contract
            .bundle
            .modules
            .iter()
            .find(|expected| expected.name == module.name)
            .ok_or(Error::ModuleSet)?;
        crate::require_safe_name("cache.module.name", &module.name)?;
        crate::require_safe_name("cache.module.role", &module.role)?;
        crate::require_safe_name("cache.module.file", &module.file)?;
        crate::require_safe_name("cache.module.uncompressed_file", &module.uncompressed_file)?;
        if module.role != expected.role {
            return Err(Error::ModuleRole {
                module: module.name.clone(),
                expected: expected.role.clone(),
                actual: module.role.clone(),
            }
            .into());
        }
        if !expected.accepted_abis.contains(&module.abi) {
            return Err(Error::ModuleAbi {
                module: module.name.clone(),
                abi: module.abi,
            }
            .into());
        }
        if module.version.is_empty() {
            return Err(Error::EmptyModuleVersion(module.name.clone()).into());
        }
        if !module
            .vermagic
            .starts_with(&format!("{} ", target.kernel_release))
        {
            return Err(Error::Vermagic {
                module: module.name.clone(),
                actual: module.vermagic.clone(),
            }
            .into());
        }
        if module.file != expected.artifact_file {
            return Err(Error::ArtifactFile {
                module: module.name.clone(),
                expected: expected.artifact_file.clone(),
                actual: module.file.clone(),
            }
            .into());
        }
        if module.uncompressed_file != expected.uncompressed_artifact_file {
            return Err(Error::UncompressedArtifactFile {
                module: module.name.clone(),
                expected: expected.uncompressed_artifact_file.clone(),
                actual: module.uncompressed_file.clone(),
            }
            .into());
        }
        if module.size == 0 || module.uncompressed_size == 0 {
            return Err(Error::EmptyArtifact(module.name.clone()).into());
        }
        if module.size > MAX_COMPRESSED_MODULE_SIZE {
            return Err(Error::ArtifactTooLarge {
                module: module.name.clone(),
                kind: "compressed",
                actual: module.size,
                limit: MAX_COMPRESSED_MODULE_SIZE,
            }
            .into());
        }
        if module.uncompressed_size > MAX_UNCOMPRESSED_MODULE_SIZE {
            return Err(Error::ArtifactTooLarge {
                module: module.name.clone(),
                kind: "uncompressed",
                actual: module.uncompressed_size,
                limit: MAX_UNCOMPRESSED_MODULE_SIZE,
            }
            .into());
        }
        crate::require_hash("cache.module.compressed_sha256", &module.compressed_sha256)?;
        crate::require_hash(
            "cache.module.uncompressed_sha256",
            &module.uncompressed_sha256,
        )?;
        if let Some(upstream_commit) = module.upstream_commit.as_deref() {
            if !crate::is_lower_hex(upstream_commit, 40) {
                return Err(Error::InvalidHex {
                    field: "cache.module.upstream_commit",
                    value: upstream_commit.to_owned(),
                }
                .into());
            }
        }
        if !files.insert(module.file.as_str())
            || !files.insert(module.uncompressed_file.as_str())
            || module.uncompressed_file == CACHE_RECEIPT_FILE
        {
            return Err(Error::ModuleSet.into());
        }
        let mut dependencies = BTreeSet::new();
        for dependency in &module.kernel_dependencies {
            crate::require_safe_name("cache.module.kernel_dependencies", dependency)?;
            if !dependencies.insert(dependency.as_str()) {
                return Err(Error::ModuleDependencies(module.name.clone()).into());
            }
        }
        let expected_dependencies: BTreeSet<_> = expected
            .required_kernel_dependencies
            .iter()
            .map(String::as_str)
            .collect();
        if dependencies != expected_dependencies {
            return Err(Error::ModuleDependencies(module.name.clone()).into());
        }
        total = total.checked_add(module.uncompressed_size).ok_or(
            PreparationError::BundleTooLarge {
                limit: MAX_BUNDLE_UNCOMPRESSED_SIZE,
            },
        )?;
    }
    if total > MAX_BUNDLE_UNCOMPRESSED_SIZE {
        return Err(PreparationError::BundleTooLarge {
            limit: MAX_BUNDLE_UNCOMPRESSED_SIZE,
        });
    }
    Ok(())
}

fn write_cache_receipt(bundle: &ValidatedBundle, staging: &Path) -> PreparationResult<()> {
    let receipt = CacheReceipt {
        schema: CACHE_RECEIPT_SCHEMA,
        bundle: bundle.clone(),
    };
    let bytes = serde_json::to_vec(&receipt)
        .map_err(Error::from)
        .map_err(PreparationError::from)?;
    if bytes.len() as u64 > MAX_CACHE_RECEIPT_SIZE {
        return Err(PreparationError::ReceiptTooLarge(bytes.len() as u64));
    }
    let path = staging.join(CACHE_RECEIPT_FILE);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|source| io_error(&path, source))?;
    file.write_all(&bytes)
        .map_err(|source| io_error(&path, source))?;
    file.sync_all().map_err(|source| io_error(&path, source))?;
    Ok(())
}

fn create_staging_directory(cache_root: &Path) -> PreparationResult<PathBuf> {
    for _ in 0..MAX_STAGING_ATTEMPTS {
        let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = cache_root.join(format!(".incoming-{}-{sequence}", std::process::id()));
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(source) => return Err(io_error(&path, source)),
        }
    }
    Err(PreparationError::CannotAllocateStaging(
        cache_root.to_owned(),
    ))
}

fn cleanup_staging_directory(bundle: &ValidatedBundle, staging: &Path) -> PreparationResult<()> {
    for module in &bundle.modules {
        remove_known_file(&staging.join(&module.uncompressed_file))?;
    }
    remove_known_file(&staging.join(CACHE_RECEIPT_FILE))?;
    fs::remove_dir(staging).map_err(|source| io_error(staging, source))
}

fn remove_known_file(path: &Path) -> PreparationResult<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error(path, source)),
    }
}

fn sync_directory(path: &Path) -> PreparationResult<()> {
    let descriptor = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|source| io_error(path, source.into()))?;
    File::from(descriptor)
        .sync_all()
        .map_err(|source| io_error(path, source))
}

fn require_matching_receipt(
    cached: CachedBundle,
    expected: &ValidatedBundle,
) -> PreparationResult<CachedBundle> {
    if &cached.bundle == expected {
        Ok(cached)
    } else {
        Err(PreparationError::ReceiptMismatch(cached.path))
    }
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

fn read_bounded_private_file(path: &Path, limit: u64) -> PreparationResult<Vec<u8>> {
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
        || metadata.mode() & 0o077 != 0
    {
        return Err(PreparationError::UnsafeFile(path.to_owned()));
    }
    if metadata.len() > limit || metadata.len() > usize::MAX as u64 {
        return Err(PreparationError::ReceiptTooLarge(metadata.len()));
    }
    let expected = metadata.len();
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
        || metadata.mode() & 0o077 != 0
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
    crate::verify_artifact(
        Cursor::new(&bytes),
        module.uncompressed_size,
        &module.uncompressed_sha256,
    )?;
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

    fn cache_directories() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let cache = root.path().join("cache");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&cache).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
        (root, source, cache)
    }

    fn write_compressed(source: &Path, module: &ValidatedModule, bytes: &[u8]) {
        let path = source.join(&module.file);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn bundle(module: ValidatedModule) -> ValidatedBundle {
        ValidatedBundle {
            origin: crate::ArtifactOrigin::SignedRelease,
            target_id: "test-x86_64".into(),
            architecture: "x86_64".into(),
            kernel_release: "6.16.12-test".into(),
            bundle_name: "ds5bridge-native-usb".into(),
            implementation_stage: 8,
            descriptor_contract_revision: 2,
            manifest_sha256: "a".repeat(64),
            modules: vec![module],
        }
    }

    fn contract_for(module: &ValidatedModule) -> Contract {
        let mut contract = Contract::embedded().unwrap();
        contract.bundle.load_order = vec![module.name.clone()];
        contract
            .bundle
            .modules
            .retain(|candidate| candidate.name == module.name);
        contract.validate().unwrap();
        contract
    }

    fn target() -> Target {
        Target {
            architecture: "x86_64".into(),
            kernel_release: "6.16.12-test".into(),
        }
    }

    fn assert_no_staging_directories(cache: &Path) {
        assert!(fs::read_dir(cache).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".incoming-")
        }));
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

    #[test]
    fn a_bundle_is_atomically_published_and_revalidated_from_disk() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);

        let published = publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap();
        assert_eq!(published.path, cache.join(bundle.manifest_sha256.as_str()));
        assert_eq!(published.bundle, bundle);
        assert_eq!(published.modules.len(), 1);
        assert_eq!(
            fs::metadata(published.path.join(CACHE_RECEIPT_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_no_staging_directories(&cache);

        let loaded = load_cached_bundle(&published.path, &contract, &target()).unwrap();
        assert_eq!(loaded, published);
        let reused = publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap();
        assert_eq!(reused, published);
    }

    #[test]
    fn concurrent_publishers_converge_on_one_complete_entry() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);

        std::thread::scope(|scope| {
            let first = scope
                .spawn(|| publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap());
            let second = scope
                .spawn(|| publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap());
            assert_eq!(first.join().unwrap(), second.join().unwrap());
        });
        assert_no_staging_directories(&cache);
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1);
    }

    #[test]
    fn cached_module_hash_is_rechecked_after_restart() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);
        let published = publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap();

        let path = published.path.join(&module.uncompressed_file);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 0xff;
        fs::write(path, bytes).unwrap();
        assert!(matches!(
            load_cached_bundle(&published.path, &contract, &target()),
            Err(PreparationError::Validation(Error::HashMismatch { .. }))
        ));
    }

    #[test]
    fn unexpected_cache_content_is_rejected() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);
        let published = publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap();

        let extra = published.path.join("untrusted.ko");
        fs::write(&extra, b"unexpected").unwrap();
        fs::set_permissions(&extra, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            load_cached_bundle(&published.path, &contract, &target()),
            Err(PreparationError::UnexpectedCacheEntry(path)) if path == extra
        ));
    }

    #[test]
    fn cache_receipt_schema_and_private_mode_fail_closed() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);
        let published = publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap();

        let receipt_path = published.path.join(CACHE_RECEIPT_FILE);
        let original = fs::read(&receipt_path).unwrap();
        let mut receipt: serde_json::Value = serde_json::from_slice(&original).unwrap();
        receipt
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::Value::Bool(true));
        fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(matches!(
            load_cached_bundle(&published.path, &contract, &target()),
            Err(PreparationError::Validation(Error::Json(_)))
        ));

        fs::write(&receipt_path, original).unwrap();
        fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            load_cached_bundle(&published.path, &contract, &target()),
            Err(PreparationError::UnsafeFile(path)) if path == receipt_path
        ));
    }

    #[test]
    fn cached_symlinks_are_never_followed() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);
        let published = publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap();

        let module_path = published.path.join(&module.uncompressed_file);
        let outside_module = cache.join("outside-module");
        fs::rename(&module_path, &outside_module).unwrap();
        std::os::unix::fs::symlink(&outside_module, &module_path).unwrap();
        assert!(matches!(
            load_cached_bundle(&published.path, &contract, &target()),
            Err(PreparationError::Io { .. }) | Err(PreparationError::UnsafeFile(_))
        ));

        fs::remove_file(&module_path).unwrap();
        fs::rename(&outside_module, &module_path).unwrap();
        let receipt_path = published.path.join(CACHE_RECEIPT_FILE);
        let outside_receipt = cache.join("outside-receipt");
        fs::rename(&receipt_path, &outside_receipt).unwrap();
        std::os::unix::fs::symlink(&outside_receipt, &receipt_path).unwrap();
        assert!(matches!(
            load_cached_bundle(&published.path, &contract, &target()),
            Err(PreparationError::Io { .. }) | Err(PreparationError::UnsafeFile(_))
        ));
    }

    #[test]
    fn an_existing_content_address_is_never_replaced() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let original = bundle(module.clone());
        write_compressed(&source, &module, &compressed);
        let published = publish_bundle(&original, &source, &cache, &contract, &target()).unwrap();

        let mut conflicting = original.clone();
        conflicting.origin = crate::ArtifactOrigin::ExplicitLocalBuild;
        assert!(matches!(
            publish_bundle(&conflicting, &source, &cache, &contract, &target()),
            Err(PreparationError::ReceiptMismatch(path)) if path == published.path
        ));
        assert_eq!(
            load_cached_bundle(&published.path, &contract, &target())
                .unwrap()
                .bundle,
            original
        );
        assert_no_staging_directories(&cache);
    }

    #[test]
    fn failed_publication_removes_only_its_private_staging_directory() {
        let (_root, source, cache) = cache_directories();
        let (mut module, compressed) = fixture_module("ds5bridge_vhci", 4);
        module.compressed_sha256 = "b".repeat(64);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);

        assert!(matches!(
            publish_bundle(&bundle, &source, &cache, &contract, &target()),
            Err(PreparationError::Validation(Error::HashMismatch { .. }))
        ));
        assert_no_staging_directories(&cache);
        assert!(fs::read_dir(cache).unwrap().next().is_none());
    }

    #[test]
    fn cached_bundle_is_bound_to_the_complete_running_kernel_release() {
        let (_root, source, cache) = cache_directories();
        let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
        let contract = contract_for(&module);
        let bundle = bundle(module.clone());
        write_compressed(&source, &module, &compressed);
        let published = publish_bundle(&bundle, &source, &cache, &contract, &target()).unwrap();

        let mut other_target = target();
        other_target.kernel_release.push_str("-other");
        assert!(matches!(
            load_cached_bundle(&published.path, &contract, &other_target),
            Err(PreparationError::Validation(Error::KernelRelease { .. }))
        ));
    }
}
