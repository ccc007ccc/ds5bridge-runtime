//! Verify and track the kernel backend before any privileged load operation.
//!
//! This layer turns release metadata validated under the configured trust
//! policy into one exact module bundle and persists the attempt state that
//! prevents failed kernel bytes from becoming a boot loop. Privileged module
//! operations sit behind the narrow transaction traits so failure paths can be
//! qualified without touching the running kernel.

#![forbid(unsafe_code)]

pub mod acquisition;
pub mod artifact;
pub mod cleanup;
pub mod fetch;
pub mod local_build;
pub mod platform;
pub mod transaction;

mod rootless_path;
mod rootless_podman;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use minisign_verify::{PublicKey, Signature};
use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const EMBEDDED_CONTRACT_JSON: &str = include_str!("../../../config/kernel-contract.json");
pub const CONTRACT_SCHEMA: u32 = 3;
pub const STATE_SCHEMA: u32 = 5;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    pub schema: u32,
    pub trust: TrustContract,
    pub bundle: BundleContract,
    pub accepted_manifest_schemas: Vec<u32>,
    pub accepted_index_schemas: Vec<u32>,
    pub release: ReleaseContract,
    pub local_build: LocalBuildReleaseContract,
    pub trusted_public_keys: Vec<TrustedPublicKey>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrustContract {
    pub metadata_signatures: MetadataSignaturePolicy,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MetadataSignaturePolicy {
    Disabled,
    Required,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BundleContract {
    pub name: String,
    pub minimum_implementation_stage: u32,
    pub descriptor_contract_revision: u32,
    pub load_order: Vec<String>,
    pub modules: Vec<ModuleContract>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModuleContract {
    pub name: String,
    pub role: String,
    pub accepted_abis: Vec<u32>,
    pub artifact_file: String,
    pub uncompressed_artifact_file: String,
    pub required_kernel_dependencies: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseContract {
    pub repository: String,
    pub stable_index_asset: String,
    pub stable_index_signature_asset: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildReleaseContract {
    pub implementation_stage: u32,
    pub release_tag: String,
    pub plan_asset: String,
    pub plan_signature_asset: String,
    pub source_asset: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrustedPublicKey {
    pub id: String,
    pub minisign_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactManifest {
    pub schema: u32,
    pub target: ManifestTarget,
    pub bundle: ManifestBundle,
    pub source: ManifestSource,
    pub toolchain: ManifestToolchain,
    pub builder: ManifestBuilder,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestTarget {
    pub id: String,
    pub architecture: String,
    pub kernel_release: String,
    pub lock_sha256: String,
    pub kernel: ManifestKernel,
    pub headers: ManifestHeaders,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestKernel {
    pub package: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestHeaders {
    pub package: String,
    pub version: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestBundle {
    pub name: String,
    pub implementation_stage: u32,
    pub descriptor_contract_revision: u32,
    pub load_order: Vec<String>,
    pub modules: Vec<ManifestModule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestModule {
    pub name: String,
    pub role: String,
    pub version: String,
    pub abi: u32,
    pub implementation_stage: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init_failpoints: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_commit: Option<String>,
    pub vermagic: String,
    pub kernel_dependencies: Vec<String>,
    pub file: String,
    pub size: u64,
    pub sha256: String,
    pub uncompressed_file: String,
    pub uncompressed_size: u64,
    pub uncompressed_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestSource {
    pub revision: String,
    pub date_epoch: u64,
    pub dirty: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestToolchain {
    pub gcc: String,
    pub binutils: String,
    pub make: String,
    pub pahole: String,
    pub python: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManifestBuilder {
    pub base_image: String,
    pub context_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub architecture: String,
    pub kernel_release: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactOrigin {
    // Protocol compatibility name: metadata signatures may be disabled even
    // though the serialized variant remains `signed_release` in schema 14.
    SignedRelease,
    ExplicitLocalBuild,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedManifest {
    pub manifest: ArtifactManifest,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ValidatedBundle {
    pub origin: ArtifactOrigin,
    pub target_id: String,
    pub architecture: String,
    pub kernel_release: String,
    pub bundle_name: String,
    pub implementation_stage: u32,
    pub descriptor_contract_revision: u32,
    pub manifest_sha256: String,
    pub modules: Vec<ValidatedModule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ValidatedModule {
    pub name: String,
    pub role: String,
    pub version: String,
    pub abi: u32,
    pub implementation_stage: u32,
    pub vermagic: String,
    pub upstream_commit: Option<String>,
    pub kernel_dependencies: Vec<String>,
    pub file: String,
    pub size: u64,
    pub compressed_sha256: String,
    pub uncompressed_file: String,
    pub uncompressed_size: u64,
    pub uncompressed_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseIndex {
    pub schema: u32,
    pub channel: String,
    pub generated_at: u64,
    pub artifacts: Vec<IndexArtifact>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIndex {
    pub index: ReleaseIndex,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexArtifact {
    pub architecture: String,
    pub kernel_release: String,
    pub release_tag: String,
    pub bundle_name: String,
    pub manifest_asset: String,
    pub manifest_signature_asset: String,
    pub manifest_sha256: String,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub boot_id: String,
    pub kernel_release: String,
    pub manifest_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SelectedCandidate {
    pub target: Target,
    pub manifest_sha256: String,
    pub origin: ArtifactOrigin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuarantineEntry {
    pub kernel_release: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexCheckpoint {
    pub generated_at: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManagerState {
    pub schema: u32,
    pub accepted_index: Option<IndexCheckpoint>,
    pub selected_candidate: Option<SelectedCandidate>,
    pub last_known_good: Option<Attempt>,
    pub pending_attempt: Option<Attempt>,
    pub loaded_attempt: Option<Attempt>,
    pub quarantine: BTreeMap<String, QuarantineEntry>,
}

impl Default for ManagerState {
    fn default() -> Self {
        Self {
            schema: STATE_SCHEMA,
            accepted_index: None,
            selected_candidate: None,
            last_known_good: None,
            pending_attempt: None,
            loaded_attempt: None,
            quarantine: BTreeMap::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported contract schema {0}")]
    ContractSchema(u32),
    #[error("contract field {0} must contain at least one value")]
    EmptyContractField(&'static str),
    #[error("contract field {0} contains zero or duplicate values")]
    InvalidContractValues(&'static str),
    #[error("unsafe release name in {field}: {value}")]
    UnsafeName { field: &'static str, value: String },
    #[error("release repository must be exactly owner/name: {0}")]
    InvalidRepository(String),
    #[error("trusted signing key id is duplicated: {0}")]
    DuplicateSigningKey(String),
    #[error("trusted signing key {id} is invalid: {reason}")]
    InvalidPublicKey { id: String, reason: String },
    #[error("unknown signing key: {0}")]
    UnknownSigningKey(String),
    #[error("no trusted kernel-release signing key is configured")]
    NoTrustedSigningKeys,
    #[error("invalid Minisign signature: {0}")]
    InvalidSignature(String),
    #[error("unsupported manifest schema {0}")]
    ManifestSchema(u32),
    #[error("bundle name mismatch: expected {expected}, got {actual}")]
    BundleName { expected: String, actual: String },
    #[error("bundle implementation Stage {actual} is below required Stage {minimum}")]
    BundleStage { minimum: u32, actual: u32 },
    #[error("descriptor contract revision mismatch: expected {expected}, got {actual}")]
    DescriptorContractRevision { expected: u32, actual: u32 },
    #[error("bundle module load order does not match the consumer contract")]
    LoadOrder,
    #[error("bundle module set does not match the consumer contract")]
    ModuleSet,
    #[error("bundle manifest contains duplicate module {0}")]
    DuplicateManifestModule(String),
    #[error("module {module} role mismatch: expected {expected}, got {actual}")]
    ModuleRole {
        module: String,
        expected: String,
        actual: String,
    },
    #[error("module {module} ABI {abi} is not accepted")]
    ModuleAbi { module: String, abi: u32 },
    #[error("architecture mismatch: expected {expected}, got {actual}")]
    Architecture { expected: String, actual: String },
    #[error("kernel release mismatch: expected {expected}, got {actual}")]
    KernelRelease { expected: String, actual: String },
    #[error("module {module} vermagic does not begin with the complete target release: {actual}")]
    Vermagic { module: String, actual: String },
    #[error("module {module} artifact filename mismatch: expected {expected}, got {actual}")]
    ArtifactFile {
        module: String,
        expected: String,
        actual: String,
    },
    #[error("module {module} uncompressed filename mismatch: expected {expected}, got {actual}")]
    UncompressedArtifactFile {
        module: String,
        expected: String,
        actual: String,
    },
    #[error("module {0} kernel dependencies do not match the consumer contract")]
    ModuleDependencies(String),
    #[error("module {0} has an empty version")]
    EmptyModuleVersion(String),
    #[error("module {0} has a zero-sized artifact")]
    EmptyArtifact(String),
    #[error("module {module} {kind} size {actual} exceeds the {limit}-byte limit")]
    ArtifactTooLarge {
        module: String,
        kind: &'static str,
        actual: u64,
        limit: u64,
    },
    #[error("manifest field {0} must not be empty")]
    EmptyManifestField(&'static str),
    #[error("remote release manifest describes dirty source")]
    DirtyRemoteSource,
    #[error("manifest source timestamp must be nonzero")]
    SourceTime,
    #[error("invalid lowercase hexadecimal {field}: {value}")]
    InvalidHex { field: &'static str, value: String },
    #[error("unsupported release-index schema {0}")]
    IndexSchema(u32),
    #[error("release-index channel must be stable, got {0}")]
    IndexChannel(String),
    #[error("release-index generation time must be nonzero")]
    IndexTime,
    #[error("release-index rollback: accepted generation {accepted}, offered {offered}")]
    IndexRollback { accepted: u64, offered: u64 },
    #[error("release-index generation {0} has conflicting contents")]
    IndexEquivocation(u64),
    #[error("release-index field {0} must not be empty")]
    EmptyIndexField(&'static str),
    #[error("release-index bundle name mismatch: expected {expected}, got {actual}")]
    IndexBundleName { expected: String, actual: String },
    #[error("release index contains duplicate target {architecture}/{kernel_release}")]
    DuplicateIndexTarget {
        architecture: String,
        kernel_release: String,
    },
    #[error("no stable artifact for {architecture}/{kernel_release}")]
    NoArtifact {
        architecture: String,
        kernel_release: String,
    },
    #[error("stable artifact is revoked for {architecture}/{kernel_release}")]
    RevokedArtifact {
        architecture: String,
        kernel_release: String,
    },
    #[error("SHA-256 mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },
    #[error("artifact size mismatch: expected {expected}, got {actual}")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("artifact I/O: {0}")]
    ArtifactIo(#[source] io::Error),
    #[error("unsupported manager-state schema {0}")]
    StateSchema(u32),
    #[error("manager-state field {0} must not be empty")]
    EmptyStateField(&'static str),
    #[error("manager state refers to a quarantined manifest as active or known-good")]
    InvalidStateInvariant,
    #[error("an earlier bundle attempt is still pending")]
    PendingAttempt,
    #[error("a module bundle is already recorded as loaded")]
    LoadedAttempt,
    #[error("bundle manifest is quarantined: {0}")]
    Quarantined(String),
    #[error("health result does not match the pending bundle attempt")]
    AttemptMismatch,
    #[error("loaded bundle ownership does not match the requested operation")]
    LoadedAttemptMismatch,
    #[error("selected bundle does not match the requested operation")]
    SelectedCandidateMismatch,
    #[error("state I/O at {path}: {source}")]
    StateIo {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("kernel-manager state path is not a private regular path: {0}")]
    UnsafeStatePath(PathBuf),
    #[error("kernel-manager state data is unexpectedly large: {0} bytes")]
    StateTooLarge(u64),
    #[error("cannot lock kernel-manager state at {path}: {source}")]
    StateLock {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

fn is_safe_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn require_hash(field: &'static str, value: &str) -> Result<()> {
    if is_lower_hex(value, 64) {
        Ok(())
    } else {
        Err(Error::InvalidHex {
            field,
            value: value.to_owned(),
        })
    }
}

fn require_safe_name(field: &'static str, value: &str) -> Result<()> {
    if is_safe_name(value) {
        Ok(())
    } else {
        Err(Error::UnsafeName {
            field,
            value: value.to_owned(),
        })
    }
}

fn require_manifest_value(field: &'static str, value: &str) -> Result<()> {
    if value.is_empty() {
        Err(Error::EmptyManifestField(field))
    } else {
        Ok(())
    }
}

fn require_unique_positive(field: &'static str, values: &[u32]) -> Result<()> {
    if values.is_empty() {
        return Err(Error::EmptyContractField(field));
    }
    let unique: BTreeSet<_> = values.iter().copied().collect();
    if values.contains(&0) || unique.len() != values.len() {
        return Err(Error::InvalidContractValues(field));
    }
    Ok(())
}

impl Contract {
    pub fn embedded() -> Result<Self> {
        let contract: Self = serde_json::from_str(EMBEDDED_CONTRACT_JSON)?;
        contract.validate()?;
        Ok(contract)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema != CONTRACT_SCHEMA {
            return Err(Error::ContractSchema(self.schema));
        }
        require_safe_name("bundle.name", &self.bundle.name)?;
        if self.bundle.minimum_implementation_stage == 0 {
            return Err(Error::InvalidContractValues(
                "bundle.minimum_implementation_stage",
            ));
        }
        if self.bundle.descriptor_contract_revision == 0 {
            return Err(Error::InvalidContractValues(
                "bundle.descriptor_contract_revision",
            ));
        }
        if self.bundle.modules.is_empty() {
            return Err(Error::EmptyContractField("bundle.modules"));
        }

        let mut module_names = BTreeSet::new();
        let mut module_roles = BTreeSet::new();
        let mut artifact_files = BTreeSet::new();
        for module in &self.bundle.modules {
            require_safe_name("bundle.modules.name", &module.name)?;
            require_safe_name("bundle.modules.role", &module.role)?;
            require_safe_name("bundle.modules.artifact_file", &module.artifact_file)?;
            require_safe_name(
                "bundle.modules.uncompressed_artifact_file",
                &module.uncompressed_artifact_file,
            )?;
            require_unique_positive("bundle.modules.accepted_abis", &module.accepted_abis)?;
            if !module_names.insert(module.name.as_str())
                || !module_roles.insert(module.role.as_str())
                || !artifact_files.insert(module.artifact_file.as_str())
                || !artifact_files.insert(module.uncompressed_artifact_file.as_str())
            {
                return Err(Error::InvalidContractValues("bundle.modules"));
            }

            let mut dependencies = BTreeSet::new();
            for dependency in &module.required_kernel_dependencies {
                require_safe_name("bundle.modules.required_kernel_dependencies", dependency)?;
                if !dependencies.insert(dependency.as_str()) {
                    return Err(Error::InvalidContractValues(
                        "bundle.modules.required_kernel_dependencies",
                    ));
                }
            }
        }

        if self.bundle.load_order.is_empty() {
            return Err(Error::EmptyContractField("bundle.load_order"));
        }
        let mut load_order = BTreeSet::new();
        for module in &self.bundle.load_order {
            require_safe_name("bundle.load_order", module)?;
            if !load_order.insert(module.as_str()) {
                return Err(Error::InvalidContractValues("bundle.load_order"));
            }
        }
        if load_order != module_names {
            return Err(Error::InvalidContractValues("bundle.load_order"));
        }

        require_unique_positive("accepted_manifest_schemas", &self.accepted_manifest_schemas)?;
        require_unique_positive("accepted_index_schemas", &self.accepted_index_schemas)?;

        let repository: Vec<_> = self.release.repository.split('/').collect();
        if repository.len() != 2 || repository.iter().any(|part| !is_safe_name(part)) {
            return Err(Error::InvalidRepository(self.release.repository.clone()));
        }
        require_safe_name(
            "release.stable_index_asset",
            &self.release.stable_index_asset,
        )?;
        require_safe_name(
            "release.stable_index_signature_asset",
            &self.release.stable_index_signature_asset,
        )?;
        for (field, value) in [
            (
                "local_build.release_tag",
                self.local_build.release_tag.as_str(),
            ),
            (
                "local_build.plan_asset",
                self.local_build.plan_asset.as_str(),
            ),
            (
                "local_build.plan_signature_asset",
                self.local_build.plan_signature_asset.as_str(),
            ),
            (
                "local_build.source_asset",
                self.local_build.source_asset.as_str(),
            ),
        ] {
            require_safe_name(field, value)?;
        }
        if !self
            .local_build
            .release_tag
            .starts_with("kernel-local-build-source-")
        {
            return Err(Error::InvalidContractValues("local_build.release_tag"));
        }
        if self.local_build.implementation_stage > 9 {
            return Err(Error::InvalidContractValues(
                "local_build.implementation_stage",
            ));
        }

        let mut ids = BTreeSet::new();
        for key in &self.trusted_public_keys {
            require_safe_name("trusted_public_keys.id", &key.id)?;
            if !ids.insert(key.id.clone()) {
                return Err(Error::DuplicateSigningKey(key.id.clone()));
            }
            PublicKey::from_base64(&key.minisign_base64).map_err(|error| {
                Error::InvalidPublicKey {
                    id: key.id.clone(),
                    reason: error.to_string(),
                }
            })?;
        }
        Ok(())
    }

    pub fn metadata_access_configured(&self) -> bool {
        self.trust.metadata_signatures == MetadataSignaturePolicy::Disabled
            || !self.trusted_public_keys.is_empty()
    }
}

pub fn verify_signed_bytes(
    contract: &Contract,
    key_id: &str,
    payload: &[u8],
    encoded_signature: &str,
) -> Result<()> {
    contract.validate()?;
    let key = contract
        .trusted_public_keys
        .iter()
        .find(|key| key.id == key_id)
        .ok_or_else(|| Error::UnknownSigningKey(key_id.to_owned()))?;
    let public_key =
        PublicKey::from_base64(&key.minisign_base64).map_err(|error| Error::InvalidPublicKey {
            id: key.id.clone(),
            reason: error.to_string(),
        })?;
    let signature = Signature::decode(encoded_signature)
        .map_err(|error| Error::InvalidSignature(error.to_string()))?;
    public_key
        .verify(payload, &signature, false)
        .map_err(|error| Error::InvalidSignature(error.to_string()))
}

pub fn parse_verified_index(
    contract: &Contract,
    payload: &[u8],
    encoded_signature: &str,
) -> Result<VerifiedIndex> {
    verify_metadata_signature(contract, payload, encoded_signature)?;
    let index: ReleaseIndex = serde_json::from_slice(payload)?;
    validate_index(contract, &index)?;
    Ok(VerifiedIndex {
        index,
        sha256: sha256_hex(payload).map_err(Error::ArtifactIo)?,
    })
}

pub fn parse_verified_manifest(
    contract: &Contract,
    payload: &[u8],
    encoded_signature: &str,
    expected_sha256: &str,
) -> Result<VerifiedManifest> {
    verify_sha256(payload, expected_sha256)?;
    verify_metadata_signature(contract, payload, encoded_signature)?;
    let manifest: ArtifactManifest = serde_json::from_slice(payload)?;
    if !contract
        .accepted_manifest_schemas
        .contains(&manifest.schema)
    {
        return Err(Error::ManifestSchema(manifest.schema));
    }
    Ok(VerifiedManifest {
        manifest,
        sha256: expected_sha256.to_owned(),
    })
}

pub fn validate_selected_manifest(
    contract: &Contract,
    selected: &IndexArtifact,
    verified: &VerifiedManifest,
    target: &Target,
) -> Result<ValidatedBundle> {
    if selected.revoked {
        return Err(Error::RevokedArtifact {
            architecture: selected.architecture.clone(),
            kernel_release: selected.kernel_release.clone(),
        });
    }
    if selected.architecture != target.architecture {
        return Err(Error::Architecture {
            expected: target.architecture.clone(),
            actual: selected.architecture.clone(),
        });
    }
    if selected.kernel_release != target.kernel_release {
        return Err(Error::KernelRelease {
            expected: target.kernel_release.clone(),
            actual: selected.kernel_release.clone(),
        });
    }
    if selected.bundle_name != contract.bundle.name {
        return Err(Error::IndexBundleName {
            expected: contract.bundle.name.clone(),
            actual: selected.bundle_name.clone(),
        });
    }
    if selected.manifest_sha256 != verified.sha256 {
        return Err(Error::HashMismatch {
            expected: selected.manifest_sha256.clone(),
            actual: verified.sha256.clone(),
        });
    }
    validate_manifest(
        contract,
        &verified.manifest,
        target,
        ArtifactOrigin::SignedRelease,
        &verified.sha256,
    )
}

pub fn verify_with_trusted_key<'a>(
    contract: &'a Contract,
    payload: &[u8],
    encoded_signature: &str,
) -> Result<&'a str> {
    contract.validate()?;
    if contract.trusted_public_keys.is_empty() {
        return Err(Error::NoTrustedSigningKeys);
    }
    let signature = Signature::decode(encoded_signature)
        .map_err(|error| Error::InvalidSignature(error.to_string()))?;
    for key in &contract.trusted_public_keys {
        let public_key = PublicKey::from_base64(&key.minisign_base64).map_err(|error| {
            Error::InvalidPublicKey {
                id: key.id.clone(),
                reason: error.to_string(),
            }
        })?;
        if public_key.verify(payload, &signature, false).is_ok() {
            return Ok(&key.id);
        }
    }
    Err(Error::InvalidSignature(
        "signature did not match any trusted key".into(),
    ))
}

pub fn verify_metadata_signature<'a>(
    contract: &'a Contract,
    payload: &[u8],
    encoded_signature: &str,
) -> Result<Option<&'a str>> {
    contract.validate()?;
    match contract.trust.metadata_signatures {
        MetadataSignaturePolicy::Disabled => Ok(None),
        MetadataSignaturePolicy::Required => {
            verify_with_trusted_key(contract, payload, encoded_signature).map(Some)
        }
    }
}

pub fn validate_manifest(
    contract: &Contract,
    manifest: &ArtifactManifest,
    target: &Target,
    origin: ArtifactOrigin,
    manifest_sha256: &str,
) -> Result<ValidatedBundle> {
    contract.validate()?;
    if !contract
        .accepted_manifest_schemas
        .contains(&manifest.schema)
    {
        return Err(Error::ManifestSchema(manifest.schema));
    }
    require_hash("manifest.sha256", manifest_sha256)?;
    if manifest.bundle.name != contract.bundle.name {
        return Err(Error::BundleName {
            expected: contract.bundle.name.clone(),
            actual: manifest.bundle.name.clone(),
        });
    }
    if manifest.bundle.implementation_stage < contract.bundle.minimum_implementation_stage {
        return Err(Error::BundleStage {
            minimum: contract.bundle.minimum_implementation_stage,
            actual: manifest.bundle.implementation_stage,
        });
    }
    if manifest.bundle.descriptor_contract_revision != contract.bundle.descriptor_contract_revision
    {
        return Err(Error::DescriptorContractRevision {
            expected: contract.bundle.descriptor_contract_revision,
            actual: manifest.bundle.descriptor_contract_revision,
        });
    }
    if manifest.bundle.load_order != contract.bundle.load_order {
        return Err(Error::LoadOrder);
    }
    if manifest.target.architecture != target.architecture {
        return Err(Error::Architecture {
            expected: target.architecture.clone(),
            actual: manifest.target.architecture.clone(),
        });
    }
    if manifest.target.kernel_release != target.kernel_release {
        return Err(Error::KernelRelease {
            expected: target.kernel_release.clone(),
            actual: manifest.target.kernel_release.clone(),
        });
    }
    if origin == ArtifactOrigin::SignedRelease && manifest.source.dirty {
        return Err(Error::DirtyRemoteSource);
    }
    if manifest.source.date_epoch == 0 {
        return Err(Error::SourceTime);
    }
    require_safe_name("target.id", &manifest.target.id)?;
    require_hash("target.lock_sha256", &manifest.target.lock_sha256)?;
    require_manifest_value("target.kernel.package", &manifest.target.kernel.package)?;
    require_manifest_value("target.kernel.version", &manifest.target.kernel.version)?;
    require_manifest_value("target.headers.package", &manifest.target.headers.package)?;
    require_manifest_value("target.headers.version", &manifest.target.headers.version)?;
    require_hash("target.headers.sha256", &manifest.target.headers.sha256)?;
    if !is_lower_hex(&manifest.source.revision, 40) {
        return Err(Error::InvalidHex {
            field: "source.revision",
            value: manifest.source.revision.clone(),
        });
    }
    for (field, value) in [
        ("toolchain.gcc", manifest.toolchain.gcc.as_str()),
        ("toolchain.binutils", manifest.toolchain.binutils.as_str()),
        ("toolchain.make", manifest.toolchain.make.as_str()),
        ("toolchain.pahole", manifest.toolchain.pahole.as_str()),
        ("toolchain.python", manifest.toolchain.python.as_str()),
        ("builder.base_image", manifest.builder.base_image.as_str()),
    ] {
        require_manifest_value(field, value)?;
    }
    require_hash("builder.context_sha256", &manifest.builder.context_sha256)?;

    if manifest.bundle.modules.len() != contract.bundle.modules.len() {
        return Err(Error::ModuleSet);
    }
    let mut module_names = BTreeSet::new();
    for module in &manifest.bundle.modules {
        require_safe_name("bundle.modules.name", &module.name)?;
        if !module_names.insert(module.name.as_str()) {
            return Err(Error::DuplicateManifestModule(module.name.clone()));
        }
    }
    let expected_names: BTreeSet<_> = contract
        .bundle
        .modules
        .iter()
        .map(|module| module.name.as_str())
        .collect();
    if module_names != expected_names {
        return Err(Error::ModuleSet);
    }
    let manifest_order: Vec<_> = manifest
        .bundle
        .modules
        .iter()
        .map(|module| module.name.as_str())
        .collect();
    if manifest_order
        != manifest
            .bundle
            .load_order
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    {
        return Err(Error::LoadOrder);
    }

    let vermagic_prefix = format!("{} ", target.kernel_release);
    let mut modules = Vec::with_capacity(manifest.bundle.modules.len());
    for module_name in &manifest.bundle.load_order {
        let module = manifest
            .bundle
            .modules
            .iter()
            .find(|module| module.name == *module_name)
            .ok_or(Error::ModuleSet)?;
        let expected = contract
            .bundle
            .modules
            .iter()
            .find(|expected| expected.name == *module_name)
            .ok_or(Error::ModuleSet)?;

        if module.role != expected.role {
            return Err(Error::ModuleRole {
                module: module.name.clone(),
                expected: expected.role.clone(),
                actual: module.role.clone(),
            });
        }
        if !expected.accepted_abis.contains(&module.abi) {
            return Err(Error::ModuleAbi {
                module: module.name.clone(),
                abi: module.abi,
            });
        }
        if module.version.is_empty() {
            return Err(Error::EmptyModuleVersion(module.name.clone()));
        }
        if !module.vermagic.starts_with(&vermagic_prefix) {
            return Err(Error::Vermagic {
                module: module.name.clone(),
                actual: module.vermagic.clone(),
            });
        }
        if module.file != expected.artifact_file {
            return Err(Error::ArtifactFile {
                module: module.name.clone(),
                expected: expected.artifact_file.clone(),
                actual: module.file.clone(),
            });
        }
        if module.uncompressed_file != expected.uncompressed_artifact_file {
            return Err(Error::UncompressedArtifactFile {
                module: module.name.clone(),
                expected: expected.uncompressed_artifact_file.clone(),
                actual: module.uncompressed_file.clone(),
            });
        }
        if module.size == 0 || module.uncompressed_size == 0 {
            return Err(Error::EmptyArtifact(module.name.clone()));
        }
        if module.size > artifact::MAX_COMPRESSED_MODULE_SIZE {
            return Err(Error::ArtifactTooLarge {
                module: module.name.clone(),
                kind: "compressed",
                actual: module.size,
                limit: artifact::MAX_COMPRESSED_MODULE_SIZE,
            });
        }
        if module.uncompressed_size > artifact::MAX_UNCOMPRESSED_MODULE_SIZE {
            return Err(Error::ArtifactTooLarge {
                module: module.name.clone(),
                kind: "uncompressed",
                actual: module.uncompressed_size,
                limit: artifact::MAX_UNCOMPRESSED_MODULE_SIZE,
            });
        }
        require_safe_name("bundle.modules.role", &module.role)?;
        require_safe_name("bundle.modules.file", &module.file)?;
        require_safe_name(
            "bundle.modules.uncompressed_file",
            &module.uncompressed_file,
        )?;
        require_hash("bundle.modules.sha256", &module.sha256)?;
        require_hash(
            "bundle.modules.uncompressed_sha256",
            &module.uncompressed_sha256,
        )?;
        if let Some(upstream_commit) = module.upstream_commit.as_deref() {
            if !is_lower_hex(upstream_commit, 40) {
                return Err(Error::InvalidHex {
                    field: "bundle.modules.upstream_commit",
                    value: upstream_commit.to_owned(),
                });
            }
        }

        let mut dependencies = BTreeSet::new();
        for dependency in &module.kernel_dependencies {
            require_safe_name("bundle.modules.kernel_dependencies", dependency)?;
            if !dependencies.insert(dependency.as_str()) {
                return Err(Error::ModuleDependencies(module.name.clone()));
            }
        }
        let expected_dependencies: BTreeSet<_> = expected
            .required_kernel_dependencies
            .iter()
            .map(String::as_str)
            .collect();
        if dependencies != expected_dependencies {
            return Err(Error::ModuleDependencies(module.name.clone()));
        }

        modules.push(ValidatedModule {
            name: module.name.clone(),
            role: module.role.clone(),
            version: module.version.clone(),
            abi: module.abi,
            implementation_stage: module.implementation_stage,
            vermagic: module.vermagic.clone(),
            upstream_commit: module.upstream_commit.clone(),
            kernel_dependencies: module.kernel_dependencies.clone(),
            file: module.file.clone(),
            size: module.size,
            compressed_sha256: module.sha256.clone(),
            uncompressed_file: module.uncompressed_file.clone(),
            uncompressed_size: module.uncompressed_size,
            uncompressed_sha256: module.uncompressed_sha256.clone(),
        });
    }

    Ok(ValidatedBundle {
        origin,
        target_id: manifest.target.id.clone(),
        architecture: manifest.target.architecture.clone(),
        kernel_release: manifest.target.kernel_release.clone(),
        bundle_name: manifest.bundle.name.clone(),
        implementation_stage: manifest.bundle.implementation_stage,
        descriptor_contract_revision: manifest.bundle.descriptor_contract_revision,
        manifest_sha256: manifest_sha256.to_owned(),
        modules,
    })
}

pub fn validate_index(contract: &Contract, index: &ReleaseIndex) -> Result<()> {
    contract.validate()?;
    if !contract.accepted_index_schemas.contains(&index.schema) {
        return Err(Error::IndexSchema(index.schema));
    }
    if index.channel != "stable" {
        return Err(Error::IndexChannel(index.channel.clone()));
    }
    if index.generated_at == 0 {
        return Err(Error::IndexTime);
    }

    let mut targets = BTreeSet::new();
    for artifact in &index.artifacts {
        if artifact.architecture.is_empty() {
            return Err(Error::EmptyIndexField("architecture"));
        }
        if artifact.kernel_release.is_empty() {
            return Err(Error::EmptyIndexField("kernel_release"));
        }
        let identity = (
            artifact.architecture.clone(),
            artifact.kernel_release.clone(),
        );
        if !targets.insert(identity) {
            return Err(Error::DuplicateIndexTarget {
                architecture: artifact.architecture.clone(),
                kernel_release: artifact.kernel_release.clone(),
            });
        }
        if artifact.bundle_name != contract.bundle.name {
            return Err(Error::IndexBundleName {
                expected: contract.bundle.name.clone(),
                actual: artifact.bundle_name.clone(),
            });
        }
        require_safe_name("index.release_tag", &artifact.release_tag)?;
        require_safe_name("index.manifest_asset", &artifact.manifest_asset)?;
        require_safe_name(
            "index.manifest_signature_asset",
            &artifact.manifest_signature_asset,
        )?;
        require_hash("index.manifest_sha256", &artifact.manifest_sha256)?;
    }
    Ok(())
}

pub fn select_index_artifact<'a>(
    contract: &Contract,
    index: &'a ReleaseIndex,
    target: &Target,
) -> Result<&'a IndexArtifact> {
    validate_index(contract, index)?;
    let artifact = index
        .artifacts
        .iter()
        .find(|artifact| {
            artifact.architecture == target.architecture
                && artifact.kernel_release == target.kernel_release
        })
        .ok_or_else(|| Error::NoArtifact {
            architecture: target.architecture.clone(),
            kernel_release: target.kernel_release.clone(),
        })?;
    if artifact.revoked {
        return Err(Error::RevokedArtifact {
            architecture: target.architecture.clone(),
            kernel_release: target.kernel_release.clone(),
        });
    }
    Ok(artifact)
}

fn sha256_and_size(mut reader: impl Read) -> io::Result<(u64, String)> {
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        digest.update(&buffer[..read]);
    }
    Ok((size, format!("{:x}", digest.finalize())))
}

pub fn sha256_hex(reader: impl Read) -> io::Result<String> {
    sha256_and_size(reader).map(|(_, sha256)| sha256)
}

pub fn verify_sha256(reader: impl Read, expected: &str) -> Result<()> {
    require_hash("expected_sha256", expected)?;
    let actual = sha256_hex(reader).map_err(Error::ArtifactIo)?;
    if actual == expected {
        Ok(())
    } else {
        Err(Error::HashMismatch {
            expected: expected.to_owned(),
            actual,
        })
    }
}

pub fn verify_artifact(reader: impl Read, expected_size: u64, expected_sha256: &str) -> Result<()> {
    require_hash("expected_sha256", expected_sha256)?;
    let (actual_size, actual_sha256) = sha256_and_size(reader).map_err(Error::ArtifactIo)?;
    if actual_size != expected_size {
        return Err(Error::SizeMismatch {
            expected: expected_size,
            actual: actual_size,
        });
    }
    if actual_sha256 != expected_sha256 {
        return Err(Error::HashMismatch {
            expected: expected_sha256.to_owned(),
            actual: actual_sha256,
        });
    }
    Ok(())
}

impl ManagerState {
    pub fn validate(&self) -> Result<()> {
        if self.schema != STATE_SCHEMA {
            return Err(Error::StateSchema(self.schema));
        }
        if let Some(index) = &self.accepted_index {
            if index.generated_at == 0 {
                return Err(Error::IndexTime);
            }
            require_hash("state.accepted_index.sha256", &index.sha256)?;
        }
        if let Some(selected) = &self.selected_candidate {
            if selected.target.architecture.is_empty() {
                return Err(Error::EmptyStateField(
                    "selected_candidate.target.architecture",
                ));
            }
            if selected.target.kernel_release.is_empty() {
                return Err(Error::EmptyStateField(
                    "selected_candidate.target.kernel_release",
                ));
            }
            require_hash(
                "state.selected_candidate.manifest_sha256",
                &selected.manifest_sha256,
            )?;
        }
        for attempt in self
            .last_known_good
            .iter()
            .chain(self.pending_attempt.iter())
            .chain(self.loaded_attempt.iter())
        {
            if attempt.boot_id.is_empty() {
                return Err(Error::EmptyStateField("attempt.boot_id"));
            }
            if attempt.kernel_release.is_empty() {
                return Err(Error::EmptyStateField("attempt.kernel_release"));
            }
            require_hash("state.manifest_sha256", &attempt.manifest_sha256)?;
        }
        for (hash, entry) in &self.quarantine {
            require_hash("state.quarantine key", hash)?;
            if entry.kernel_release.is_empty() {
                return Err(Error::EmptyStateField("quarantine.kernel_release"));
            }
            if entry.reason.is_empty() {
                return Err(Error::EmptyStateField("quarantine.reason"));
            }
        }
        if self
            .last_known_good
            .iter()
            .chain(self.pending_attempt.iter())
            .chain(self.loaded_attempt.iter())
            .any(|attempt| self.quarantine.contains_key(&attempt.manifest_sha256))
        {
            return Err(Error::InvalidStateInvariant);
        }
        if self
            .selected_candidate
            .as_ref()
            .is_some_and(|selected| self.quarantine.contains_key(&selected.manifest_sha256))
        {
            return Err(Error::InvalidStateInvariant);
        }
        if self.loaded_attempt.is_some()
            && (self.loaded_attempt != self.last_known_good || self.pending_attempt.is_some())
        {
            return Err(Error::InvalidStateInvariant);
        }
        Ok(())
    }

    /// Persist the exact immutable cache entry chosen by an install job. This
    /// is deliberately separate from last-known-good: a newly downloaded
    /// update is not eligible for automatic startup until it passes health.
    pub fn select_candidate(&mut self, bundle: &ValidatedBundle) -> Result<()> {
        self.validate()?;
        if self.pending_attempt.is_some() {
            return Err(Error::PendingAttempt);
        }
        if bundle.architecture.is_empty() {
            return Err(Error::EmptyStateField(
                "selected_candidate.target.architecture",
            ));
        }
        if bundle.kernel_release.is_empty() {
            return Err(Error::EmptyStateField(
                "selected_candidate.target.kernel_release",
            ));
        }
        require_hash(
            "selected_candidate.manifest_sha256",
            &bundle.manifest_sha256,
        )?;
        if self.quarantine.contains_key(&bundle.manifest_sha256) {
            return Err(Error::Quarantined(bundle.manifest_sha256.clone()));
        }
        self.selected_candidate = Some(SelectedCandidate {
            target: Target {
                architecture: bundle.architecture.clone(),
                kernel_release: bundle.kernel_release.clone(),
            },
            manifest_sha256: bundle.manifest_sha256.clone(),
            origin: bundle.origin,
        });
        Ok(())
    }

    /// Clear only the selection observed by the caller, so a stale UI action
    /// cannot discard a newer candidate selected by another frontend.
    pub fn clear_selected_candidate(&mut self, selected: &SelectedCandidate) -> Result<()> {
        self.validate()?;
        if self.selected_candidate.as_ref() != Some(selected) {
            return Err(Error::SelectedCandidateMismatch);
        }
        self.selected_candidate = None;
        Ok(())
    }

    /// Reject an older verified stable index, or different verified contents
    /// that reuse the same generation number. This prevents accepted historical
    /// metadata from re-enabling an artifact revoked by a newer index.
    pub fn accept_index(&mut self, verified: &VerifiedIndex) -> Result<()> {
        self.validate()?;
        validate_index_checkpoint(verified)?;
        if let Some(accepted) = &self.accepted_index {
            if verified.index.generated_at < accepted.generated_at {
                return Err(Error::IndexRollback {
                    accepted: accepted.generated_at,
                    offered: verified.index.generated_at,
                });
            }
            if verified.index.generated_at == accepted.generated_at
                && verified.sha256 != accepted.sha256
            {
                return Err(Error::IndexEquivocation(verified.index.generated_at));
            }
        }
        self.accepted_index = Some(IndexCheckpoint {
            generated_at: verified.index.generated_at,
            sha256: verified.sha256.clone(),
        });
        Ok(())
    }

    pub fn begin_attempt(&mut self, attempt: Attempt) -> Result<()> {
        self.validate()?;
        if attempt.boot_id.is_empty() {
            return Err(Error::EmptyStateField("attempt.boot_id"));
        }
        if attempt.kernel_release.is_empty() {
            return Err(Error::EmptyStateField("attempt.kernel_release"));
        }
        require_hash("attempt.manifest_sha256", &attempt.manifest_sha256)?;
        if self.pending_attempt.is_some() {
            return Err(Error::PendingAttempt);
        }
        if self.loaded_attempt.is_some() {
            return Err(Error::LoadedAttempt);
        }
        if self.quarantine.contains_key(&attempt.manifest_sha256) {
            return Err(Error::Quarantined(attempt.manifest_sha256));
        }
        self.pending_attempt = Some(attempt);
        Ok(())
    }

    pub fn complete_attempt(&mut self, attempt: &Attempt) -> Result<()> {
        self.validate()?;
        if self.pending_attempt.as_ref() != Some(attempt) {
            return Err(Error::AttemptMismatch);
        }
        self.last_known_good = Some(attempt.clone());
        self.loaded_attempt = Some(attempt.clone());
        self.pending_attempt = None;
        Ok(())
    }

    /// Cancel a candidate that never reached a project-module insertion.
    pub fn cancel_attempt(&mut self, attempt: &Attempt) -> Result<()> {
        self.validate()?;
        if self.pending_attempt.as_ref() != Some(attempt) {
            return Err(Error::AttemptMismatch);
        }
        self.pending_attempt = None;
        Ok(())
    }

    /// Quarantine one exact pending attempt after all inserted project modules
    /// have been removed successfully.
    pub fn fail_attempt(&mut self, attempt: &Attempt, reason: impl Into<String>) -> Result<()> {
        self.validate()?;
        if self.pending_attempt.as_ref() != Some(attempt) {
            return Err(Error::AttemptMismatch);
        }
        self.fail_pending(reason)?;
        Ok(())
    }

    /// Clear current-boot ownership after a verified, non-forced unload.
    /// Historical health remains available for a later startup-policy load.
    pub fn clear_loaded(&mut self, attempt: &Attempt) -> Result<()> {
        self.validate()?;
        if self.loaded_attempt.as_ref() != Some(attempt) {
            return Err(Error::LoadedAttemptMismatch);
        }
        self.loaded_attempt = None;
        Ok(())
    }

    /// Quarantine a previously healthy bundle only after its owned runtime and
    /// modules have been removed successfully.
    pub fn fail_loaded(&mut self, attempt: &Attempt, reason: impl Into<String>) -> Result<()> {
        self.validate()?;
        let reason = reason.into();
        if reason.is_empty() {
            return Err(Error::EmptyStateField("quarantine.reason"));
        }
        if self.loaded_attempt.as_ref() != Some(attempt) {
            return Err(Error::LoadedAttemptMismatch);
        }
        if self
            .selected_candidate
            .as_ref()
            .is_some_and(|selected| selected.manifest_sha256 == attempt.manifest_sha256)
        {
            self.selected_candidate = None;
        }
        self.loaded_attempt = None;
        self.last_known_good = None;
        self.quarantine.insert(
            attempt.manifest_sha256.clone(),
            QuarantineEntry {
                kernel_release: attempt.kernel_release.clone(),
                reason,
            },
        );
        Ok(())
    }

    pub fn fail_pending(&mut self, reason: impl Into<String>) -> Result<bool> {
        self.validate()?;
        let reason = reason.into();
        if reason.is_empty() {
            return Err(Error::EmptyStateField("quarantine.reason"));
        }
        let Some(attempt) = self.pending_attempt.take() else {
            return Ok(false);
        };
        if self
            .selected_candidate
            .as_ref()
            .is_some_and(|selected| selected.manifest_sha256 == attempt.manifest_sha256)
        {
            self.selected_candidate = None;
        }
        if self
            .last_known_good
            .as_ref()
            .is_some_and(|known| known.manifest_sha256 == attempt.manifest_sha256)
        {
            self.last_known_good = None;
        }
        self.quarantine.insert(
            attempt.manifest_sha256,
            QuarantineEntry {
                kernel_release: attempt.kernel_release,
                reason,
            },
        );
        Ok(true)
    }

    pub fn recover_previous_boot(&mut self, current_boot_id: &str) -> Result<bool> {
        self.validate()?;
        if current_boot_id.is_empty() {
            return Err(Error::EmptyStateField("current_boot_id"));
        }
        let pending_from_previous_boot = self
            .pending_attempt
            .as_ref()
            .is_some_and(|attempt| attempt.boot_id != current_boot_id);
        let loaded_from_previous_boot = self
            .loaded_attempt
            .as_ref()
            .is_some_and(|attempt| attempt.boot_id != current_boot_id);

        let mut changed = false;
        if pending_from_previous_boot {
            changed = self.fail_pending("uncleared bundle attempt from a previous boot")?;
        }
        if loaded_from_previous_boot {
            self.loaded_attempt = None;
            changed = true;
        }
        Ok(changed)
    }
}

fn validate_index_checkpoint(verified: &VerifiedIndex) -> Result<()> {
    if verified.index.generated_at == 0 {
        return Err(Error::IndexTime);
    }
    require_hash("verified_index.sha256", &verified.sha256)
}

const MAX_STATE_BYTES: u64 = 1024 * 1024;

fn state_parent(path: &Path) -> Result<&Path> {
    path.parent().ok_or_else(|| Error::StateIo {
        path: path.to_owned(),
        source: io::Error::new(io::ErrorKind::InvalidInput, "state path has no parent"),
    })
}

fn validate_state_parent(parent: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(parent).map_err(|source| Error::StateIo {
        path: parent.to_owned(),
        source,
    })?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.mode() & 0o022 != 0
        || metadata.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(Error::UnsafeStatePath(parent.to_owned()));
    }
    Ok(metadata)
}

/// Exclusive ownership of a complete state read-modify-write transaction.
///
/// Atomic rename prevents torn JSON but cannot prevent two package frontends
/// from both reading the same state and later overwriting one another. Callers
/// must hold this guard from load through save; the helper below makes that the
/// default for mutations.
pub struct StateLock {
    path: PathBuf,
    _file: File,
}

impl StateLock {
    pub fn acquire(state_path: &Path) -> Result<Self> {
        let parent = state_parent(state_path)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|source| Error::StateIo {
                path: parent.to_owned(),
                source,
            })?;
        let parent_metadata = validate_state_parent(parent)?;
        let name = state_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::StateIo {
                path: state_path.to_owned(),
                source: io::Error::new(io::ErrorKind::InvalidInput, "invalid state filename"),
            })?;
        let path = parent.join(format!(".{name}.lock"));
        let descriptor = open(
            &path,
            OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|source| Error::StateLock {
            path: path.clone(),
            source: source.into(),
        })?;
        let file = File::from(descriptor);
        let metadata = file.metadata().map_err(|source| Error::StateLock {
            path: path.clone(),
            source,
        })?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.mode() & 0o077 != 0
            || metadata.uid() != parent_metadata.uid()
        {
            return Err(Error::UnsafeStatePath(path));
        }
        flock(&file, FlockOperation::LockExclusive).map_err(|source| Error::StateLock {
            path: path.clone(),
            source: source.into(),
        })?;
        Ok(Self { path, _file: file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn update_state<T>(
    path: &Path,
    update: impl FnOnce(&mut ManagerState) -> Result<T>,
) -> Result<T> {
    let _lock = StateLock::acquire(path)?;
    let mut state = load_state(path)?;
    let value = update(&mut state)?;
    state.validate()?;
    save_state_atomic(path, &state)?;
    Ok(value)
}

pub fn load_state(path: &Path) -> Result<ManagerState> {
    let parent = state_parent(path)?;
    let parent_metadata = match fs::symlink_metadata(parent) {
        Ok(_) => validate_state_parent(parent)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ManagerState::default());
        }
        Err(source) => {
            return Err(Error::StateIo {
                path: parent.to_owned(),
                source,
            });
        }
    };
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ManagerState::default());
        }
        Err(source) => {
            return Err(Error::StateIo {
                path: path.to_owned(),
                source,
            });
        }
    };
    let metadata = file.metadata().map_err(|source| Error::StateIo {
        path: path.to_owned(),
        source,
    })?;
    if !metadata.is_file()
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
        || metadata.uid() != parent_metadata.uid()
    {
        return Err(Error::UnsafeStatePath(path.to_owned()));
    }
    if metadata.len() > MAX_STATE_BYTES {
        return Err(Error::StateTooLarge(metadata.len()));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| Error::StateIo {
            path: path.to_owned(),
            source,
        })?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(Error::StateTooLarge(bytes.len() as u64));
    }
    let state: ManagerState = serde_json::from_slice(&bytes)?;
    state.validate()?;
    Ok(state)
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn save_state_atomic(path: &Path, state: &ManagerState) -> Result<()> {
    state.validate()?;
    let parent = state_parent(path)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|source| Error::StateIo {
            path: parent.to_owned(),
            source,
        })?;
    validate_state_parent(parent)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::StateIo {
            path: path.to_owned(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "invalid state filename"),
        })?;
    let mut temporary = None;
    let mut staged = None;
    for _ in 0..128 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.tmp-{}-{sequence}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&candidate)
        {
            Ok(file) => {
                temporary = Some(candidate);
                staged = Some(file);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(Error::StateIo {
                    path: candidate,
                    source,
                });
            }
        }
    }
    let temporary = temporary.ok_or_else(|| Error::StateIo {
        path: path.to_owned(),
        source: io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a private temporary state file",
        ),
    })?;
    let mut file = staged.expect("temporary path and file are created together");

    let result = (|| -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(state)?;
        bytes.push(b'\n');
        file.write_all(&bytes).map_err(|source| Error::StateIo {
            path: temporary.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| Error::StateIo {
            path: temporary.clone(),
            source,
        })?;
        fs::rename(&temporary, path).map_err(|source| Error::StateIo {
            path: path.to_owned(),
            source,
        })?;
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| Error::StateIo {
                path: parent.to_owned(),
                source,
            })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HASH_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const HASH_D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const RELEASE: &str = "6.16.12-drmexec7-valve24.5-1-neptune-616-drm-exec-gf253f5da553e";
    const PRODUCTION_KEY_ID: &str = "release-2026-07";
    const PRODUCTION_PUBLIC_KEY_FILE: &str = include_str!("../../../keys/release-2026-07.pub");
    const PRODUCTION_TEST_MESSAGE: &[u8] =
        include_bytes!("../../../keys/release-2026-07.test-message");
    const PRODUCTION_TEST_SIGNATURE: &str =
        include_str!("../../../keys/release-2026-07.test-message.minisig");
    const TEST_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    const TEST_SIGNATURE: &str = "untrusted comment: signature from minisign secret key\n\
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\n\
trusted comment: timestamp:1556193335\tfile:test\n\
y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";

    fn contract() -> Contract {
        Contract::embedded().unwrap()
    }

    fn target() -> Target {
        Target {
            architecture: "x86_64".into(),
            kernel_release: RELEASE.into(),
        }
    }

    fn manifest(stage: u32) -> ArtifactManifest {
        ArtifactManifest {
            schema: 2,
            target: ManifestTarget {
                id: "steamos-test-x86_64".into(),
                architecture: "x86_64".into(),
                kernel_release: RELEASE.into(),
                lock_sha256: HASH_A.into(),
                kernel: ManifestKernel {
                    package: "linux-neptune-test".into(),
                    version: "6.16.12-1".into(),
                },
                headers: ManifestHeaders {
                    package: "linux-neptune-test-headers".into(),
                    version: "6.16.12-1".into(),
                    sha256: HASH_B.into(),
                },
            },
            bundle: ManifestBundle {
                name: "ds5bridge-native-usb".into(),
                implementation_stage: stage,
                descriptor_contract_revision: 2,
                load_order: vec!["ds5bridge_vhci".into(), "ds5bridge_gadget".into()],
                modules: vec![
                    ManifestModule {
                        name: "ds5bridge_vhci".into(),
                        role: "virtual-controller".into(),
                        version: "0.10.0".into(),
                        abi: 4,
                        implementation_stage: 7,
                        init_failpoints: Some(14),
                        upstream_commit: Some("d997d33eb340e2add100eac1222e107cc1396e76".into()),
                        vermagic: format!("{RELEASE} SMP preempt mod_unload "),
                        kernel_dependencies: vec!["udc-core".into()],
                        file: "ds5bridge_vhci.ko.zst".into(),
                        size: 101,
                        sha256: HASH_B.into(),
                        uncompressed_file: "ds5bridge_vhci.ko".into(),
                        uncompressed_size: 202,
                        uncompressed_sha256: HASH_C.into(),
                    },
                    ManifestModule {
                        name: "ds5bridge_gadget".into(),
                        role: "native-uac1-function".into(),
                        version: "0.1.0".into(),
                        abi: 2,
                        implementation_stage: 0,
                        init_failpoints: None,
                        upstream_commit: None,
                        vermagic: format!("{RELEASE} SMP preempt mod_unload "),
                        kernel_dependencies: vec![
                            "u_audio".into(),
                            "libcomposite".into(),
                            "udc-core".into(),
                        ],
                        file: "ds5bridge_gadget.ko.zst".into(),
                        size: 303,
                        sha256: HASH_C.into(),
                        uncompressed_file: "ds5bridge_gadget.ko".into(),
                        uncompressed_size: 404,
                        uncompressed_sha256: HASH_D.into(),
                    },
                ],
            },
            source: ManifestSource {
                revision: "0123456789abcdef0123456789abcdef01234567".into(),
                date_epoch: 1,
                dirty: false,
            },
            toolchain: ManifestToolchain {
                gcc: "15.1.1-1".into(),
                binutils: "2.45-1".into(),
                make: "4.4.1-2".into(),
                pahole: "1.30-2".into(),
                python: "3.13.5-1".into(),
            },
            builder: ManifestBuilder {
                base_image: "docker.io/library/archlinux@sha256:test".into(),
                context_sha256: HASH_D.into(),
            },
        }
    }

    fn index_artifact() -> IndexArtifact {
        IndexArtifact {
            architecture: "x86_64".into(),
            kernel_release: RELEASE.into(),
            release_tag: "kernel-v0.9.0".into(),
            bundle_name: "ds5bridge-native-usb".into(),
            manifest_asset: "manifest.json".into(),
            manifest_signature_asset: "manifest.json.minisig".into(),
            manifest_sha256: HASH_A.into(),
            revoked: false,
        }
    }

    fn attempt(boot: &str) -> Attempt {
        Attempt {
            boot_id: boot.into(),
            kernel_release: RELEASE.into(),
            manifest_sha256: HASH_A.into(),
        }
    }

    fn verified_manifest(stage: u32) -> VerifiedManifest {
        VerifiedManifest {
            manifest: manifest(stage),
            sha256: HASH_A.into(),
        }
    }

    fn validate_test_manifest(manifest: &ArtifactManifest) -> Result<ValidatedBundle> {
        validate_manifest(
            &contract(),
            manifest,
            &target(),
            ArtifactOrigin::SignedRelease,
            HASH_A,
        )
    }

    #[test]
    fn embedded_contract_is_valid_and_trusts_the_published_release_key() {
        let contract = contract();
        assert_eq!(contract.schema, 3);
        assert_eq!(
            contract.trust.metadata_signatures,
            MetadataSignaturePolicy::Disabled
        );
        assert_eq!(contract.bundle.name, "ds5bridge-native-usb");
        assert_eq!(contract.bundle.minimum_implementation_stage, 8);
        assert_eq!(contract.local_build.implementation_stage, 7);
        assert_eq!(
            contract.local_build.release_tag,
            "kernel-local-build-source-0003"
        );
        assert_eq!(contract.bundle.load_order.len(), 2);
        assert_eq!(contract.bundle.modules[0].accepted_abis, [4]);
        assert_eq!(contract.trusted_public_keys.len(), 1);
        assert_eq!(contract.trusted_public_keys[0].id, PRODUCTION_KEY_ID);
    }

    #[test]
    fn production_key_file_contract_and_signed_vector_stay_consistent() {
        let contract = contract();
        let mut public_key_lines = PRODUCTION_PUBLIC_KEY_FILE.lines();
        assert_eq!(
            public_key_lines.next(),
            Some("untrusted comment: minisign public key 7F97BE8E6F882830")
        );
        let public_key = public_key_lines.next().unwrap();
        assert_eq!(public_key_lines.next(), None);

        let trusted_key = contract
            .trusted_public_keys
            .iter()
            .find(|key| key.id == PRODUCTION_KEY_ID)
            .unwrap();
        assert_eq!(trusted_key.minisign_base64, public_key);
        verify_signed_bytes(
            &contract,
            PRODUCTION_KEY_ID,
            PRODUCTION_TEST_MESSAGE,
            PRODUCTION_TEST_SIGNATURE,
        )
        .unwrap();
        assert_eq!(
            verify_with_trusted_key(
                &contract,
                PRODUCTION_TEST_MESSAGE,
                PRODUCTION_TEST_SIGNATURE,
            )
            .unwrap(),
            PRODUCTION_KEY_ID
        );

        let mut corrupted = PRODUCTION_TEST_MESSAGE.to_vec();
        corrupted[0] ^= 1;
        assert!(matches!(
            verify_signed_bytes(
                &contract,
                PRODUCTION_KEY_ID,
                &corrupted,
                PRODUCTION_TEST_SIGNATURE,
            ),
            Err(Error::InvalidSignature(_))
        ));
    }

    #[test]
    fn contract_rejects_ambiguous_module_topology() {
        let mut duplicate_order = contract();
        duplicate_order.bundle.load_order[1] = "ds5bridge_vhci".into();
        assert!(matches!(
            duplicate_order.validate(),
            Err(Error::InvalidContractValues("bundle.load_order"))
        ));

        let mut duplicate_file = contract();
        duplicate_file.bundle.modules[1].artifact_file =
            duplicate_file.bundle.modules[0].artifact_file.clone();
        assert!(matches!(
            duplicate_file.validate(),
            Err(Error::InvalidContractValues("bundle.modules"))
        ));

        let mut zero_revision = contract();
        zero_revision.bundle.descriptor_contract_revision = 0;
        assert!(matches!(
            zero_revision.validate(),
            Err(Error::InvalidContractValues(
                "bundle.descriptor_contract_revision"
            ))
        ));
    }

    #[test]
    fn stage_seven_transport_is_not_mistaken_for_product_integration() {
        let error = validate_manifest(
            &contract(),
            &manifest(7),
            &target(),
            ArtifactOrigin::SignedRelease,
            HASH_A,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            Error::BundleStage {
                minimum: 8,
                actual: 7
            }
        ));
    }

    #[test]
    fn exact_clean_stage_eight_manifest_is_accepted() {
        let validated = validate_manifest(
            &contract(),
            &manifest(8),
            &target(),
            ArtifactOrigin::SignedRelease,
            HASH_A,
        )
        .unwrap();
        assert_eq!(validated.origin, ArtifactOrigin::SignedRelease);
        assert_eq!(validated.architecture, "x86_64");
        assert_eq!(validated.kernel_release, RELEASE);
        assert_eq!(validated.manifest_sha256, HASH_A);
        assert_eq!(validated.modules.len(), 2);
        assert_eq!(validated.modules[0].compressed_sha256, HASH_B);
        assert_eq!(validated.modules[1].uncompressed_sha256, HASH_D);
        assert_eq!(validated.modules[1].implementation_stage, 0);
    }

    #[test]
    fn manifest_artifact_sizes_are_bounded_before_any_download() {
        let mut oversized = manifest(8);
        oversized.bundle.modules[0].size = artifact::MAX_COMPRESSED_MODULE_SIZE + 1;
        assert!(matches!(
            validate_test_manifest(&oversized),
            Err(Error::ArtifactTooLarge {
                kind: "compressed",
                ..
            })
        ));

        let mut oversized = manifest(8);
        oversized.bundle.modules[0].uncompressed_size = artifact::MAX_UNCOMPRESSED_MODULE_SIZE + 1;
        assert!(matches!(
            validate_test_manifest(&oversized),
            Err(Error::ArtifactTooLarge {
                kind: "uncompressed",
                ..
            })
        ));
    }

    #[test]
    fn signed_json_boundaries_reject_unknown_fields() {
        let expected = manifest(8);
        let encoded = serde_json::to_vec(&expected).unwrap();
        assert_eq!(
            serde_json::from_slice::<ArtifactManifest>(&encoded).unwrap(),
            expected
        );

        let mut top_level = serde_json::to_value(manifest(8)).unwrap();
        top_level
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::json!(true));
        assert!(serde_json::from_value::<ArtifactManifest>(top_level).is_err());

        let mut nested = serde_json::to_value(manifest(8)).unwrap();
        nested["target"]
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::json!(true));
        assert!(serde_json::from_value::<ArtifactManifest>(nested).is_err());

        let mut runtime_local_builder = serde_json::to_value(manifest(8)).unwrap();
        runtime_local_builder["builder"]
            .as_object_mut()
            .unwrap()
            .insert("local_image_id".into(), serde_json::json!(HASH_A));
        assert!(serde_json::from_value::<ArtifactManifest>(runtime_local_builder).is_err());

        let index = ReleaseIndex {
            schema: 2,
            channel: "stable".into(),
            generated_at: 1,
            artifacts: vec![index_artifact()],
        };
        let mut nested_index = serde_json::to_value(index).unwrap();
        nested_index["artifacts"][0]
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::json!(true));
        assert!(serde_json::from_value::<ReleaseIndex>(nested_index).is_err());
    }

    #[test]
    fn manifest_provenance_is_complete_and_well_formed() {
        let mut empty_tool = manifest(8);
        empty_tool.toolchain.gcc.clear();
        assert!(matches!(
            validate_test_manifest(&empty_tool),
            Err(Error::EmptyManifestField("toolchain.gcc"))
        ));

        let mut bad_headers = manifest(8);
        bad_headers.target.headers.sha256 = "A".repeat(64);
        assert!(matches!(
            validate_test_manifest(&bad_headers),
            Err(Error::InvalidHex {
                field: "target.headers.sha256",
                ..
            })
        ));

        let mut bad_upstream = manifest(8);
        bad_upstream.bundle.modules[0].upstream_commit = Some("not-a-commit".into());
        assert!(matches!(
            validate_test_manifest(&bad_upstream),
            Err(Error::InvalidHex {
                field: "bundle.modules.upstream_commit",
                ..
            })
        ));
    }

    #[test]
    fn bundle_stage_is_independent_from_component_stage_metadata() {
        let mut candidate = manifest(8);
        candidate.bundle.modules[0].implementation_stage = 7;
        candidate.bundle.modules[1].implementation_stage = 0;
        validate_test_manifest(&candidate).unwrap();
    }

    #[test]
    fn descriptor_revision_and_load_order_are_exact() {
        let mut wrong_revision = manifest(8);
        wrong_revision.bundle.descriptor_contract_revision = 1;
        assert!(matches!(
            validate_test_manifest(&wrong_revision),
            Err(Error::DescriptorContractRevision { .. })
        ));

        let mut wrong_order = manifest(8);
        wrong_order.bundle.load_order.reverse();
        assert!(matches!(
            validate_test_manifest(&wrong_order),
            Err(Error::LoadOrder)
        ));

        let mut modules_out_of_order = manifest(8);
        modules_out_of_order.bundle.modules.reverse();
        assert!(matches!(
            validate_test_manifest(&modules_out_of_order),
            Err(Error::LoadOrder)
        ));
    }

    #[test]
    fn module_set_role_and_abi_are_fail_closed() {
        let mut missing = manifest(8);
        missing.bundle.modules.pop();
        assert!(matches!(
            validate_test_manifest(&missing),
            Err(Error::ModuleSet)
        ));

        let mut duplicate = manifest(8);
        duplicate.bundle.modules[1] = duplicate.bundle.modules[0].clone();
        assert!(matches!(
            validate_test_manifest(&duplicate),
            Err(Error::DuplicateManifestModule(_))
        ));

        let mut wrong_role = manifest(8);
        wrong_role.bundle.modules[1].role = "other".into();
        assert!(matches!(
            validate_test_manifest(&wrong_role),
            Err(Error::ModuleRole { .. })
        ));

        let mut wrong_abi = manifest(8);
        wrong_abi.bundle.modules[1].abi = 1;
        assert!(matches!(
            validate_test_manifest(&wrong_abi),
            Err(Error::ModuleAbi { .. })
        ));
    }

    #[test]
    fn every_module_file_dependency_size_and_hash_is_validated() {
        let mut wrong_file = manifest(8);
        wrong_file.bundle.modules[1].file = "ds5bridge_vhci.ko.zst".into();
        assert!(matches!(
            validate_test_manifest(&wrong_file),
            Err(Error::ArtifactFile { .. })
        ));

        let mut wrong_uncompressed_file = manifest(8);
        wrong_uncompressed_file.bundle.modules[1].uncompressed_file = "other.ko".into();
        assert!(matches!(
            validate_test_manifest(&wrong_uncompressed_file),
            Err(Error::UncompressedArtifactFile { .. })
        ));

        let mut missing_dependency = manifest(8);
        missing_dependency.bundle.modules[1]
            .kernel_dependencies
            .pop();
        assert!(matches!(
            validate_test_manifest(&missing_dependency),
            Err(Error::ModuleDependencies(_))
        ));

        let mut duplicate_dependency = manifest(8);
        duplicate_dependency.bundle.modules[1]
            .kernel_dependencies
            .push("u_audio".into());
        assert!(matches!(
            validate_test_manifest(&duplicate_dependency),
            Err(Error::ModuleDependencies(_))
        ));

        let mut zero_size = manifest(8);
        zero_size.bundle.modules[0].size = 0;
        assert!(matches!(
            validate_test_manifest(&zero_size),
            Err(Error::EmptyArtifact(_))
        ));

        let mut malformed_hash = manifest(8);
        malformed_hash.bundle.modules[0].sha256 = "A".repeat(64);
        assert!(matches!(
            validate_test_manifest(&malformed_hash),
            Err(Error::InvalidHex { .. })
        ));
    }

    #[test]
    fn kernel_and_architecture_are_exact_not_prefix_matches() {
        let mut wrong_kernel = target();
        wrong_kernel.kernel_release.push_str("-other");
        assert!(matches!(
            validate_manifest(
                &contract(),
                &manifest(8),
                &wrong_kernel,
                ArtifactOrigin::SignedRelease,
                HASH_A,
            ),
            Err(Error::KernelRelease { .. })
        ));

        let mut wrong_arch = target();
        wrong_arch.architecture = "aarch64".into();
        assert!(matches!(
            validate_manifest(
                &contract(),
                &manifest(8),
                &wrong_arch,
                ArtifactOrigin::SignedRelease,
                HASH_A,
            ),
            Err(Error::Architecture { .. })
        ));
    }

    #[test]
    fn dirty_source_is_local_only() {
        let mut dirty = manifest(8);
        dirty.source.dirty = true;
        assert!(matches!(
            validate_manifest(
                &contract(),
                &dirty,
                &target(),
                ArtifactOrigin::SignedRelease,
                HASH_A,
            ),
            Err(Error::DirtyRemoteSource)
        ));
        validate_manifest(
            &contract(),
            &dirty,
            &target(),
            ArtifactOrigin::ExplicitLocalBuild,
            HASH_A,
        )
        .unwrap();

        let mut signed = verified_manifest(8);
        signed.manifest.source.dirty = true;
        assert!(matches!(
            validate_selected_manifest(&contract(), &index_artifact(), &signed, &target()),
            Err(Error::DirtyRemoteSource)
        ));
    }

    #[test]
    fn stable_index_selects_one_exact_non_revoked_target() {
        let index = ReleaseIndex {
            schema: 2,
            channel: "stable".into(),
            generated_at: 1,
            artifacts: vec![index_artifact()],
        };
        let selected = select_index_artifact(&contract(), &index, &target()).unwrap();
        assert_eq!(selected.manifest_sha256, HASH_A);
        validate_selected_manifest(&contract(), selected, &verified_manifest(8), &target())
            .unwrap();
    }

    #[test]
    fn accepted_index_checkpoint_rejects_signed_rollback_and_equivocation() {
        let mut state = ManagerState::default();
        let current = VerifiedIndex {
            index: ReleaseIndex {
                schema: 2,
                channel: "stable".into(),
                generated_at: 20,
                artifacts: vec![index_artifact()],
            },
            sha256: HASH_A.into(),
        };
        state.accept_index(&current).unwrap();
        assert_eq!(
            state.accepted_index,
            Some(IndexCheckpoint {
                generated_at: 20,
                sha256: HASH_A.into(),
            })
        );

        let older = VerifiedIndex {
            index: ReleaseIndex {
                generated_at: 19,
                ..current.index.clone()
            },
            sha256: HASH_B.into(),
        };
        assert!(matches!(
            state.accept_index(&older),
            Err(Error::IndexRollback {
                accepted: 20,
                offered: 19
            })
        ));

        let conflicting = VerifiedIndex {
            index: current.index.clone(),
            sha256: HASH_C.into(),
        };
        assert!(matches!(
            state.accept_index(&conflicting),
            Err(Error::IndexEquivocation(20))
        ));

        state.accept_index(&current).unwrap();
    }

    #[test]
    fn schema_one_metadata_cannot_be_reinterpreted_as_a_bundle() {
        let mut old_manifest_number = manifest(8);
        old_manifest_number.schema = 1;
        assert!(matches!(
            validate_test_manifest(&old_manifest_number),
            Err(Error::ManifestSchema(1))
        ));

        let old_index = ReleaseIndex {
            schema: 1,
            channel: "stable".into(),
            generated_at: 1,
            artifacts: vec![index_artifact()],
        };
        assert!(matches!(
            validate_index(&contract(), &old_index),
            Err(Error::IndexSchema(1))
        ));

        let old_single_module = serde_json::json!({
            "schema": 1,
            "target": {
                "id": "old",
                "architecture": "x86_64",
                "kernel_release": RELEASE,
                "lock_sha256": HASH_A
            },
            "module": {},
            "source": {
                "revision": "0123456789abcdef0123456789abcdef01234567",
                "dirty": false
            }
        });
        assert!(serde_json::from_value::<ArtifactManifest>(old_single_module).is_err());
    }

    #[test]
    fn index_rejects_another_bundle_and_selected_revocation_is_rechecked() {
        let mut other_bundle = index_artifact();
        other_bundle.bundle_name = "other".into();
        let index = ReleaseIndex {
            schema: 2,
            channel: "stable".into(),
            generated_at: 1,
            artifacts: vec![other_bundle],
        };
        assert!(matches!(
            validate_index(&contract(), &index),
            Err(Error::IndexBundleName { .. })
        ));

        let mut revoked = index_artifact();
        revoked.revoked = true;
        assert!(matches!(
            validate_selected_manifest(&contract(), &revoked, &verified_manifest(8), &target(),),
            Err(Error::RevokedArtifact { .. })
        ));
    }

    #[test]
    fn signed_index_hash_is_bound_to_the_selected_manifest() {
        let selected = index_artifact();
        let mut verified = verified_manifest(8);
        verified.sha256 = HASH_B.into();
        assert!(matches!(
            validate_selected_manifest(&contract(), &selected, &verified, &target(),),
            Err(Error::HashMismatch { .. })
        ));
    }

    #[test]
    fn duplicate_and_revoked_index_entries_are_rejected() {
        let artifact = index_artifact();
        let duplicate = ReleaseIndex {
            schema: 2,
            channel: "stable".into(),
            generated_at: 1,
            artifacts: vec![artifact.clone(), artifact.clone()],
        };
        assert!(matches!(
            validate_index(&contract(), &duplicate),
            Err(Error::DuplicateIndexTarget { .. })
        ));

        let mut revoked = artifact;
        revoked.revoked = true;
        let index = ReleaseIndex {
            schema: 2,
            channel: "stable".into(),
            generated_at: 1,
            artifacts: vec![revoked],
        };
        assert!(matches!(
            select_index_artifact(&contract(), &index, &target()),
            Err(Error::RevokedArtifact { .. })
        ));
    }

    #[test]
    fn prehashed_minisign_vector_verifies_and_corruption_fails() {
        let mut contract = contract();
        contract.trusted_public_keys.push(TrustedPublicKey {
            id: "test-only".into(),
            minisign_base64: TEST_KEY.into(),
        });
        verify_signed_bytes(&contract, "test-only", b"test", TEST_SIGNATURE).unwrap();
        assert_eq!(
            verify_with_trusted_key(&contract, b"test", TEST_SIGNATURE).unwrap(),
            "test-only"
        );
        assert!(matches!(
            verify_signed_bytes(&contract, "test-only", b"Test", TEST_SIGNATURE),
            Err(Error::InvalidSignature(_))
        ));
        assert!(matches!(
            verify_signed_bytes(&contract, "other", b"test", TEST_SIGNATURE),
            Err(Error::UnknownSigningKey(_))
        ));
    }

    #[test]
    fn empty_trust_configuration_cannot_verify_remote_bytes() {
        let mut contract = contract();
        contract.trusted_public_keys.clear();
        assert!(matches!(
            verify_with_trusted_key(&contract, b"test", TEST_SIGNATURE),
            Err(Error::NoTrustedSigningKeys)
        ));
    }

    #[test]
    fn sha256_is_streamed_and_compared() {
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_hex(&b"abc"[..]).unwrap(), expected);
        verify_sha256(&b"abc"[..], expected).unwrap();
        assert!(matches!(
            verify_sha256(&b"abd"[..], expected),
            Err(Error::HashMismatch { .. })
        ));
        verify_artifact(&b"abc"[..], 3, expected).unwrap();
        assert!(matches!(
            verify_artifact(&b"abc"[..], 4, expected),
            Err(Error::SizeMismatch {
                expected: 4,
                actual: 3
            })
        ));
    }

    #[test]
    fn selected_candidate_records_exact_target_hash_and_origin() {
        let bundle = validate_test_manifest(&manifest(8)).unwrap();
        let mut state = ManagerState::default();

        state.select_candidate(&bundle).unwrap();

        assert_eq!(
            state.selected_candidate,
            Some(SelectedCandidate {
                target: target(),
                manifest_sha256: HASH_A.into(),
                origin: ArtifactOrigin::SignedRelease,
            })
        );
        state.validate().unwrap();
    }

    #[test]
    fn pending_attempt_blocks_candidate_reselection() {
        let mut state = ManagerState::default();
        state.begin_attempt(attempt("boot-a")).unwrap();

        assert!(matches!(
            state.select_candidate(&validate_test_manifest(&manifest(8)).unwrap()),
            Err(Error::PendingAttempt)
        ));
        assert!(state.selected_candidate.is_none());
    }

    #[test]
    fn new_selection_can_coexist_with_loaded_known_good() {
        let mut state = ManagerState::default();
        let active = attempt("boot-a");
        state.begin_attempt(active.clone()).unwrap();
        state.complete_attempt(&active).unwrap();

        let mut update = validate_test_manifest(&manifest(8)).unwrap();
        update.manifest_sha256 = HASH_B.into();
        update.origin = ArtifactOrigin::ExplicitLocalBuild;
        state.select_candidate(&update).unwrap();

        assert_eq!(state.last_known_good, Some(active.clone()));
        assert_eq!(state.loaded_attempt, Some(active));
        assert_eq!(
            state.selected_candidate,
            Some(SelectedCandidate {
                target: target(),
                manifest_sha256: HASH_B.into(),
                origin: ArtifactOrigin::ExplicitLocalBuild,
            })
        );
        state.validate().unwrap();
    }

    #[test]
    fn stale_clear_cannot_discard_a_newer_selection() {
        let mut state = ManagerState::default();
        let mut bundle = validate_test_manifest(&manifest(8)).unwrap();
        state.select_candidate(&bundle).unwrap();
        let stale = state.selected_candidate.clone().unwrap();

        bundle.manifest_sha256 = HASH_B.into();
        state.select_candidate(&bundle).unwrap();
        assert!(matches!(
            state.clear_selected_candidate(&stale),
            Err(Error::SelectedCandidateMismatch)
        ));
        assert_eq!(
            state.selected_candidate.as_ref().unwrap().manifest_sha256,
            HASH_B
        );

        let current = state.selected_candidate.clone().unwrap();
        state.clear_selected_candidate(&current).unwrap();
        assert!(state.selected_candidate.is_none());
    }

    #[test]
    fn quarantined_bytes_cannot_be_selected() {
        let mut state = ManagerState::default();
        state.quarantine.insert(
            HASH_A.into(),
            QuarantineEntry {
                kernel_release: RELEASE.into(),
                reason: "failed qualification".into(),
            },
        );

        assert!(matches!(
            state.select_candidate(&validate_test_manifest(&manifest(8)).unwrap()),
            Err(Error::Quarantined(hash)) if hash == HASH_A
        ));
        assert!(state.selected_candidate.is_none());
    }

    #[test]
    fn quarantine_clears_only_a_matching_selection() {
        let bundle = validate_test_manifest(&manifest(8)).unwrap();
        let mut pending = ManagerState::default();
        pending.select_candidate(&bundle).unwrap();
        pending.begin_attempt(attempt("boot-a")).unwrap();
        pending.fail_pending("health failed").unwrap();
        assert!(pending.selected_candidate.is_none());

        let mut loaded = ManagerState::default();
        let active = attempt("boot-a");
        loaded.begin_attempt(active.clone()).unwrap();
        loaded.complete_attempt(&active).unwrap();
        let mut update = bundle.clone();
        update.manifest_sha256 = HASH_B.into();
        loaded.select_candidate(&update).unwrap();
        loaded.fail_loaded(&active, "runtime failed").unwrap();
        assert_eq!(
            loaded
                .selected_candidate
                .as_ref()
                .map(|selected| selected.manifest_sha256.as_str()),
            Some(HASH_B)
        );

        let mut matching_loaded = ManagerState::default();
        let active = attempt("boot-a");
        matching_loaded.begin_attempt(active.clone()).unwrap();
        matching_loaded.complete_attempt(&active).unwrap();
        matching_loaded.select_candidate(&bundle).unwrap();
        matching_loaded
            .fail_loaded(&active, "runtime failed")
            .unwrap();
        assert!(matching_loaded.selected_candidate.is_none());
    }

    #[test]
    fn persisted_selection_cannot_reference_quarantined_bytes() {
        let mut state = ManagerState {
            selected_candidate: Some(SelectedCandidate {
                target: target(),
                manifest_sha256: HASH_A.into(),
                origin: ArtifactOrigin::SignedRelease,
            }),
            ..ManagerState::default()
        };
        state.quarantine.insert(
            HASH_A.into(),
            QuarantineEntry {
                kernel_release: RELEASE.into(),
                reason: "failed qualification".into(),
            },
        );

        assert!(matches!(
            state.validate(),
            Err(Error::InvalidStateInvariant)
        ));
    }

    #[test]
    fn invalid_attempt_is_rejected_before_it_enters_state() {
        let mut state = ManagerState::default();
        let mut invalid = attempt("");
        assert!(matches!(
            state.begin_attempt(invalid.clone()),
            Err(Error::EmptyStateField("attempt.boot_id"))
        ));
        assert!(state.pending_attempt.is_none());

        invalid.boot_id = "boot-a".into();
        invalid.kernel_release.clear();
        assert!(matches!(
            state.begin_attempt(invalid),
            Err(Error::EmptyStateField("attempt.kernel_release"))
        ));
        assert!(state.pending_attempt.is_none());
    }

    #[test]
    fn quarantine_requires_a_reason_and_valid_state() {
        let mut state = ManagerState::default();
        state.begin_attempt(attempt("boot-a")).unwrap();
        assert!(matches!(
            state.fail_pending(""),
            Err(Error::EmptyStateField("quarantine.reason"))
        ));
        assert!(state.pending_attempt.is_some());

        state.schema = 999;
        assert!(matches!(
            state.fail_pending("failed"),
            Err(Error::StateSchema(999))
        ));
        assert!(state.pending_attempt.is_some());
    }

    #[test]
    fn pending_attempt_from_previous_boot_is_quarantined_once() {
        let mut state = ManagerState::default();
        state.begin_attempt(attempt("boot-a")).unwrap();
        assert!(!state.recover_previous_boot("boot-a").unwrap());
        assert!(state.recover_previous_boot("boot-b").unwrap());
        assert!(state.pending_attempt.is_none());
        assert!(state.quarantine.contains_key(HASH_A));
        assert!(matches!(
            state.begin_attempt(attempt("boot-b")),
            Err(Error::Quarantined(_))
        ));
    }

    #[test]
    fn healthy_attempt_becomes_last_known_good() {
        let mut state = ManagerState::default();
        let attempt = attempt("boot-a");
        state.begin_attempt(attempt.clone()).unwrap();
        state.complete_attempt(&attempt).unwrap();
        assert_eq!(state.last_known_good, Some(attempt.clone()));
        assert_eq!(state.loaded_attempt, Some(attempt));
        assert!(state.pending_attempt.is_none());
    }

    #[test]
    fn explicit_unload_clears_only_current_boot_ownership() {
        let mut state = ManagerState::default();
        let attempt = attempt("boot-a");
        state.begin_attempt(attempt.clone()).unwrap();
        state.complete_attempt(&attempt).unwrap();
        state
            .select_candidate(&validate_test_manifest(&manifest(8)).unwrap())
            .unwrap();

        state.clear_loaded(&attempt).unwrap();
        assert!(state.loaded_attempt.is_none());
        assert_eq!(state.last_known_good, Some(attempt.clone()));
        assert!(state.selected_candidate.is_some());
        assert!(matches!(
            state.clear_loaded(&attempt),
            Err(Error::LoadedAttemptMismatch)
        ));
    }

    #[test]
    fn loaded_bundle_blocks_a_second_attempt_until_unloaded() {
        let mut state = ManagerState::default();
        let active = attempt("boot-a");
        state.begin_attempt(active.clone()).unwrap();
        state.complete_attempt(&active).unwrap();

        assert!(matches!(
            state.begin_attempt(attempt("boot-a")),
            Err(Error::LoadedAttempt)
        ));
        state.clear_loaded(&active).unwrap();
        state.begin_attempt(attempt("boot-a")).unwrap();
    }

    #[test]
    fn failed_loaded_bundle_is_quarantined_after_cleanup() {
        let mut state = ManagerState::default();
        let active = attempt("boot-a");
        state.begin_attempt(active.clone()).unwrap();
        state.complete_attempt(&active).unwrap();

        state
            .fail_loaded(&active, "runtime health check failed")
            .unwrap();
        assert!(state.loaded_attempt.is_none());
        assert!(state.last_known_good.is_none());
        assert!(state.quarantine.contains_key(HASH_A));
    }

    #[test]
    fn stale_loaded_ownership_is_cleared_without_losing_known_good() {
        let mut state = ManagerState::default();
        let active = attempt("boot-a");
        state.begin_attempt(active.clone()).unwrap();
        state.complete_attempt(&active).unwrap();

        assert!(!state.recover_previous_boot("boot-a").unwrap());
        assert!(state.recover_previous_boot("boot-b").unwrap());
        assert!(state.loaded_attempt.is_none());
        assert_eq!(state.last_known_good, Some(active));
        assert!(!state.recover_previous_boot("boot-b").unwrap());
    }

    #[test]
    fn later_failure_revokes_the_same_last_known_good_bytes() {
        let mut state = ManagerState::default();
        let first = attempt("boot-a");
        state.begin_attempt(first.clone()).unwrap();
        state.complete_attempt(&first).unwrap();
        state.recover_previous_boot("boot-b").unwrap();

        let second = attempt("boot-b");
        state.begin_attempt(second).unwrap();
        assert!(state.fail_pending("health check failed").unwrap());
        assert!(state.last_known_good.is_none());
        assert!(state.quarantine.contains_key(HASH_A));
    }

    #[test]
    fn corrupt_state_cannot_keep_a_quarantined_bundle_active() {
        let active = attempt("boot-a");
        let mut state = ManagerState {
            last_known_good: Some(active.clone()),
            ..ManagerState::default()
        };
        state.quarantine.insert(
            active.manifest_sha256.clone(),
            QuarantineEntry {
                kernel_release: active.kernel_release,
                reason: "failed".into(),
            },
        );
        assert!(matches!(
            state.validate(),
            Err(Error::InvalidStateInvariant)
        ));
    }

    #[test]
    fn loaded_ownership_must_equal_known_good_and_exclude_pending() {
        let active = attempt("boot-a");
        let mut missing_known_good = ManagerState {
            loaded_attempt: Some(active.clone()),
            ..ManagerState::default()
        };
        assert!(matches!(
            missing_known_good.validate(),
            Err(Error::InvalidStateInvariant)
        ));

        missing_known_good.last_known_good = Some(active.clone());
        missing_known_good.pending_attempt = Some(active);
        assert!(matches!(
            missing_known_good.validate(),
            Err(Error::InvalidStateInvariant)
        ));
    }

    #[test]
    fn state_json_rejects_unknown_fields() {
        let mut encoded = serde_json::to_value(ManagerState::default()).unwrap();
        encoded
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::json!(true));
        assert!(serde_json::from_value::<ManagerState>(encoded).is_err());
    }

    #[test]
    fn state_schema_five_records_selection_ownership_and_index_checkpoint() {
        let state = ManagerState::default();
        assert_eq!(state.schema, 5);
        assert!(state.selected_candidate.is_none());
        assert!(state.loaded_attempt.is_none());

        let mut previous = serde_json::to_value(&state).unwrap();
        previous["schema"] = serde_json::json!(4);
        let previous: ManagerState = serde_json::from_value(previous).unwrap();
        assert!(matches!(previous.validate(), Err(Error::StateSchema(4))));
    }

    #[test]
    fn state_rejects_an_invalid_index_checkpoint() {
        let mut state = ManagerState {
            accepted_index: Some(IndexCheckpoint {
                generated_at: 0,
                sha256: HASH_A.into(),
            }),
            ..ManagerState::default()
        };
        assert!(matches!(state.validate(), Err(Error::IndexTime)));

        state.accepted_index = Some(IndexCheckpoint {
            generated_at: 1,
            sha256: "A".repeat(64),
        });
        assert!(matches!(state.validate(), Err(Error::InvalidHex { .. })));
    }

    #[test]
    fn state_write_rejects_a_publicly_writable_parent() {
        let directory = std::env::temp_dir().join(format!(
            "ds5bridge-kernel-state-unsafe-test-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();
        let path = directory.join("state.json");

        assert!(matches!(
            save_state_atomic(&path, &ManagerState::default()),
            Err(Error::UnsafeStatePath(found)) if found == directory
        ));

        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn state_file_round_trips_atomically() {
        let directory = std::env::temp_dir().join(format!(
            "ds5bridge-kernel-state-test-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let path = directory.join("state.json");
        let mut state = ManagerState::default();
        state.begin_attempt(attempt("boot-a")).unwrap();
        save_state_atomic(&path, &state).unwrap();
        assert_eq!(load_state(&path).unwrap(), state);
        fs::remove_file(path).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn state_lock_serializes_the_whole_transaction() {
        let directory = std::env::temp_dir().join(format!(
            "ds5bridge-kernel-state-lock-test-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let path = directory.join("state.json");
        let first = StateLock::acquire(&path).unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        let contender_path = path.clone();
        let contender = std::thread::spawn(move || {
            let lock = StateLock::acquire(&contender_path).unwrap();
            sent.send(()).unwrap();
            drop(lock);
        });

        assert!(received
            .recv_timeout(std::time::Duration::from_millis(100))
            .is_err());
        drop(first);
        received
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        contender.join().unwrap();

        update_state(&path, |state| {
            state.begin_attempt(attempt("boot-a"))?;
            Ok(())
        })
        .unwrap();
        assert!(load_state(&path).unwrap().pending_attempt.is_some());

        fs::remove_file(&path).unwrap();
        fs::remove_file(directory.join(".state.json.lock")).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn stale_temporary_state_file_does_not_block_future_saves() {
        let directory = std::env::temp_dir().join(format!(
            "ds5bridge-kernel-state-stale-temp-test-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("state.json");

        let collision_sequence = TEMP_SEQUENCE.load(Ordering::Relaxed);
        let collision = directory.join(format!(
            ".state.json.tmp-{}-{collision_sequence}",
            std::process::id()
        ));
        fs::write(&collision, b"stale").unwrap();

        save_state_atomic(&path, &ManagerState::default()).unwrap();
        assert_eq!(load_state(&path).unwrap(), ManagerState::default());
        assert_eq!(fs::read(&collision).unwrap(), b"stale");

        fs::remove_file(path).unwrap();
        fs::remove_file(collision).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
