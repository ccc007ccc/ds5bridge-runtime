//! Verify and track the kernel backend before any privileged load operation.
//!
//! Network transport and `finit_module` deliberately live outside this crate.
//! This layer turns signed release metadata into one exact, validated artifact
//! and persists the attempt state that prevents a failed module from becoming a
//! boot loop.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const EMBEDDED_CONTRACT_JSON: &str = include_str!("../../../config/kernel-contract.json");
pub const CONTRACT_SCHEMA: u32 = 1;
pub const STATE_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Contract {
    pub schema: u32,
    pub module: ModuleContract,
    pub accepted_manifest_schemas: Vec<u32>,
    pub accepted_index_schemas: Vec<u32>,
    pub release: ReleaseContract,
    pub trusted_public_keys: Vec<TrustedPublicKey>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ModuleContract {
    pub name: String,
    pub accepted_abis: Vec<u32>,
    pub minimum_implementation_stage: u32,
    pub artifact_file: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseContract {
    pub repository: String,
    pub stable_index_asset: String,
    pub stable_index_signature_asset: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct TrustedPublicKey {
    pub id: String,
    pub minisign_base64: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ArtifactManifest {
    pub schema: u32,
    pub target: ManifestTarget,
    pub module: ManifestModule,
    pub source: ManifestSource,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ManifestTarget {
    pub id: String,
    pub architecture: String,
    pub kernel_release: String,
    pub lock_sha256: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ManifestModule {
    pub name: String,
    pub version: String,
    pub abi: u32,
    pub implementation_stage: u32,
    pub vermagic: String,
    pub file: String,
    pub sha256: String,
    pub uncompressed_sha256: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ManifestSource {
    pub revision: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub architecture: String,
    pub kernel_release: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactOrigin {
    SignedRelease,
    ExplicitLocalBuild,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedArtifact {
    pub target_id: String,
    pub module_version: String,
    pub compressed_sha256: String,
    pub uncompressed_sha256: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseIndex {
    pub schema: u32,
    pub channel: String,
    pub generated_at: u64,
    pub artifacts: Vec<IndexArtifact>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct IndexArtifact {
    pub architecture: String,
    pub kernel_release: String,
    pub release_tag: String,
    pub manifest_asset: String,
    pub manifest_signature_asset: String,
    pub manifest_sha256: String,
    pub artifact_sha256: String,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attempt {
    pub boot_id: String,
    pub kernel_release: String,
    pub artifact_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuarantineEntry {
    pub kernel_release: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagerState {
    pub schema: u32,
    pub last_known_good: Option<Attempt>,
    pub pending_attempt: Option<Attempt>,
    pub quarantine: BTreeMap<String, QuarantineEntry>,
}

impl Default for ManagerState {
    fn default() -> Self {
        Self {
            schema: STATE_SCHEMA,
            last_known_good: None,
            pending_attempt: None,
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
    #[error("module name mismatch: expected {expected}, got {actual}")]
    ModuleName { expected: String, actual: String },
    #[error("module ABI {0} is not accepted")]
    ModuleAbi(u32),
    #[error("module implementation Stage {actual} is below required Stage {minimum}")]
    ModuleStage { minimum: u32, actual: u32 },
    #[error("architecture mismatch: expected {expected}, got {actual}")]
    Architecture { expected: String, actual: String },
    #[error("kernel release mismatch: expected {expected}, got {actual}")]
    KernelRelease { expected: String, actual: String },
    #[error("module vermagic does not begin with the complete target release: {0}")]
    Vermagic(String),
    #[error("artifact filename mismatch: expected {expected}, got {actual}")]
    ArtifactFile { expected: String, actual: String },
    #[error("remote release manifest describes dirty source")]
    DirtyRemoteSource,
    #[error("invalid lowercase hexadecimal {field}: {value}")]
    InvalidHex { field: &'static str, value: String },
    #[error("module version must not be empty")]
    EmptyModuleVersion,
    #[error("unsupported release-index schema {0}")]
    IndexSchema(u32),
    #[error("release-index channel must be stable, got {0}")]
    IndexChannel(String),
    #[error("release-index generation time must be nonzero")]
    IndexTime,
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
    #[error("artifact I/O: {0}")]
    ArtifactIo(#[source] io::Error),
    #[error("unsupported manager-state schema {0}")]
    StateSchema(u32),
    #[error("manager-state field {0} must not be empty")]
    EmptyStateField(&'static str),
    #[error("an earlier module attempt is still pending")]
    PendingAttempt,
    #[error("artifact is quarantined: {0}")]
    Quarantined(String),
    #[error("health result does not match the pending module attempt")]
    AttemptMismatch,
    #[error("state I/O at {path}: {source}")]
    StateIo {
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

fn require_unique_positive(field: &'static str, values: &[u32]) -> Result<()> {
    if values.is_empty() {
        return Err(Error::EmptyContractField(field));
    }
    let unique: BTreeSet<_> = values.iter().copied().collect();
    if values.iter().any(|value| *value == 0) || unique.len() != values.len() {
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
        require_safe_name("module.name", &self.module.name)?;
        require_safe_name("module.artifact_file", &self.module.artifact_file)?;
        require_unique_positive("module.accepted_abis", &self.module.accepted_abis)?;
        require_unique_positive("accepted_manifest_schemas", &self.accepted_manifest_schemas)?;
        require_unique_positive("accepted_index_schemas", &self.accepted_index_schemas)?;
        if self.module.minimum_implementation_stage == 0 {
            return Err(Error::InvalidContractValues(
                "module.minimum_implementation_stage",
            ));
        }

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
) -> Result<ReleaseIndex> {
    verify_with_trusted_key(contract, payload, encoded_signature)?;
    let index: ReleaseIndex = serde_json::from_slice(payload)?;
    validate_index(contract, &index)?;
    Ok(index)
}

pub fn parse_verified_manifest(
    contract: &Contract,
    payload: &[u8],
    encoded_signature: &str,
    expected_sha256: &str,
) -> Result<ArtifactManifest> {
    verify_sha256(payload, expected_sha256)?;
    verify_with_trusted_key(contract, payload, encoded_signature)?;
    let manifest: ArtifactManifest = serde_json::from_slice(payload)?;
    if !contract
        .accepted_manifest_schemas
        .contains(&manifest.schema)
    {
        return Err(Error::ManifestSchema(manifest.schema));
    }
    Ok(manifest)
}

pub fn validate_selected_manifest(
    contract: &Contract,
    selected: &IndexArtifact,
    manifest: &ArtifactManifest,
    target: &Target,
    origin: ArtifactOrigin,
) -> Result<ValidatedArtifact> {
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
    if selected.artifact_sha256 != manifest.module.sha256 {
        return Err(Error::HashMismatch {
            expected: selected.artifact_sha256.clone(),
            actual: manifest.module.sha256.clone(),
        });
    }
    validate_manifest(contract, manifest, target, origin)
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

pub fn validate_manifest(
    contract: &Contract,
    manifest: &ArtifactManifest,
    target: &Target,
    origin: ArtifactOrigin,
) -> Result<ValidatedArtifact> {
    contract.validate()?;
    if !contract
        .accepted_manifest_schemas
        .contains(&manifest.schema)
    {
        return Err(Error::ManifestSchema(manifest.schema));
    }
    if manifest.module.name != contract.module.name {
        return Err(Error::ModuleName {
            expected: contract.module.name.clone(),
            actual: manifest.module.name.clone(),
        });
    }
    if !contract.module.accepted_abis.contains(&manifest.module.abi) {
        return Err(Error::ModuleAbi(manifest.module.abi));
    }
    if manifest.module.implementation_stage < contract.module.minimum_implementation_stage {
        return Err(Error::ModuleStage {
            minimum: contract.module.minimum_implementation_stage,
            actual: manifest.module.implementation_stage,
        });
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
    let vermagic_prefix = format!("{} ", target.kernel_release);
    if !manifest.module.vermagic.starts_with(&vermagic_prefix) {
        return Err(Error::Vermagic(manifest.module.vermagic.clone()));
    }
    if manifest.module.file != contract.module.artifact_file {
        return Err(Error::ArtifactFile {
            expected: contract.module.artifact_file.clone(),
            actual: manifest.module.file.clone(),
        });
    }
    if origin == ArtifactOrigin::SignedRelease && manifest.source.dirty {
        return Err(Error::DirtyRemoteSource);
    }
    if manifest.module.version.is_empty() {
        return Err(Error::EmptyModuleVersion);
    }
    require_safe_name("target.id", &manifest.target.id)?;
    require_hash("target.lock_sha256", &manifest.target.lock_sha256)?;
    require_hash("module.sha256", &manifest.module.sha256)?;
    require_hash(
        "module.uncompressed_sha256",
        &manifest.module.uncompressed_sha256,
    )?;
    if !is_lower_hex(&manifest.source.revision, 40) {
        return Err(Error::InvalidHex {
            field: "source.revision",
            value: manifest.source.revision.clone(),
        });
    }

    Ok(ValidatedArtifact {
        target_id: manifest.target.id.clone(),
        module_version: manifest.module.version.clone(),
        compressed_sha256: manifest.module.sha256.clone(),
        uncompressed_sha256: manifest.module.uncompressed_sha256.clone(),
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
        require_safe_name("index.release_tag", &artifact.release_tag)?;
        require_safe_name("index.manifest_asset", &artifact.manifest_asset)?;
        require_safe_name(
            "index.manifest_signature_asset",
            &artifact.manifest_signature_asset,
        )?;
        require_hash("index.manifest_sha256", &artifact.manifest_sha256)?;
        require_hash("index.artifact_sha256", &artifact.artifact_sha256)?;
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

pub fn sha256_hex(mut reader: impl Read) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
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

impl ManagerState {
    pub fn validate(&self) -> Result<()> {
        if self.schema != STATE_SCHEMA {
            return Err(Error::StateSchema(self.schema));
        }
        for attempt in self
            .last_known_good
            .iter()
            .chain(self.pending_attempt.iter())
        {
            if attempt.boot_id.is_empty() {
                return Err(Error::EmptyStateField("attempt.boot_id"));
            }
            if attempt.kernel_release.is_empty() {
                return Err(Error::EmptyStateField("attempt.kernel_release"));
            }
            require_hash("state.artifact_sha256", &attempt.artifact_sha256)?;
        }
        for hash in self.quarantine.keys() {
            require_hash("state.quarantine key", hash)?;
        }
        Ok(())
    }

    pub fn begin_attempt(&mut self, attempt: Attempt) -> Result<()> {
        self.validate()?;
        require_hash("attempt.artifact_sha256", &attempt.artifact_sha256)?;
        if self.pending_attempt.is_some() {
            return Err(Error::PendingAttempt);
        }
        if self.quarantine.contains_key(&attempt.artifact_sha256) {
            return Err(Error::Quarantined(attempt.artifact_sha256));
        }
        self.pending_attempt = Some(attempt);
        Ok(())
    }

    pub fn complete_attempt(&mut self, attempt: &Attempt) -> Result<()> {
        if self.pending_attempt.as_ref() != Some(attempt) {
            return Err(Error::AttemptMismatch);
        }
        self.last_known_good = Some(attempt.clone());
        self.pending_attempt = None;
        Ok(())
    }

    pub fn fail_pending(&mut self, reason: impl Into<String>) -> bool {
        let Some(attempt) = self.pending_attempt.take() else {
            return false;
        };
        if self
            .last_known_good
            .as_ref()
            .is_some_and(|known| known.artifact_sha256 == attempt.artifact_sha256)
        {
            self.last_known_good = None;
        }
        self.quarantine.insert(
            attempt.artifact_sha256,
            QuarantineEntry {
                kernel_release: attempt.kernel_release,
                reason: reason.into(),
            },
        );
        true
    }

    pub fn recover_previous_boot(&mut self, current_boot_id: &str) -> bool {
        let from_previous_boot = self
            .pending_attempt
            .as_ref()
            .is_some_and(|attempt| attempt.boot_id != current_boot_id);
        if from_previous_boot {
            self.fail_pending("uncleared module attempt from a previous boot")
        } else {
            false
        }
    }
}

pub fn load_state(path: &Path) -> Result<ManagerState> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ManagerState::default()),
        Err(source) => {
            return Err(Error::StateIo {
                path: path.to_owned(),
                source,
            });
        }
    };
    let state: ManagerState = serde_json::from_slice(&bytes)?;
    state.validate()?;
    Ok(state)
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn save_state_atomic(path: &Path, state: &ManagerState) -> Result<()> {
    state.validate()?;
    let parent = path.parent().ok_or_else(|| Error::StateIo {
        path: path.to_owned(),
        source: io::Error::new(io::ErrorKind::InvalidInput, "state path has no parent"),
    })?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|source| Error::StateIo {
            path: parent.to_owned(),
            source,
        })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::StateIo {
            path: path.to_owned(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "invalid state filename"),
        })?;
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".{name}.tmp-{}-{sequence}", std::process::id()));

    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|source| Error::StateIo {
                path: temporary.clone(),
                source,
            })?;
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

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const RELEASE: &str = "6.16.12-drmexec7-valve24.5-1-neptune-616-drm-exec-gf253f5da553e";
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
            schema: 1,
            target: ManifestTarget {
                id: "steamos-test-x86_64".into(),
                architecture: "x86_64".into(),
                kernel_release: RELEASE.into(),
                lock_sha256: HASH_A.into(),
            },
            module: ManifestModule {
                name: "ds5bridge_vhci".into(),
                version: "0.9.0".into(),
                abi: 1,
                implementation_stage: stage,
                vermagic: format!("{RELEASE} SMP preempt mod_unload "),
                file: "ds5bridge_vhci.ko.zst".into(),
                sha256: HASH_B.into(),
                uncompressed_sha256: HASH_A.into(),
            },
            source: ManifestSource {
                revision: "0123456789abcdef0123456789abcdef01234567".into(),
                dirty: false,
            },
        }
    }

    fn index_artifact() -> IndexArtifact {
        IndexArtifact {
            architecture: "x86_64".into(),
            kernel_release: RELEASE.into(),
            release_tag: "kernel-v0.9.0".into(),
            manifest_asset: "manifest.json".into(),
            manifest_signature_asset: "manifest.json.minisig".into(),
            manifest_sha256: HASH_A.into(),
            artifact_sha256: HASH_B.into(),
            revoked: false,
        }
    }

    fn attempt(boot: &str) -> Attempt {
        Attempt {
            boot_id: boot.into(),
            kernel_release: RELEASE.into(),
            artifact_sha256: HASH_A.into(),
        }
    }

    #[test]
    fn embedded_contract_is_valid_but_trusts_no_unpublished_key() {
        let contract = contract();
        assert_eq!(contract.module.accepted_abis, [1]);
        assert_eq!(contract.module.minimum_implementation_stage, 8);
        assert!(contract.trusted_public_keys.is_empty());
    }

    #[test]
    fn stage_seven_transport_is_not_mistaken_for_product_integration() {
        let error = validate_manifest(
            &contract(),
            &manifest(7),
            &target(),
            ArtifactOrigin::SignedRelease,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            Error::ModuleStage {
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
        )
        .unwrap();
        assert_eq!(validated.compressed_sha256, HASH_B);
        assert_eq!(validated.uncompressed_sha256, HASH_A);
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
                ArtifactOrigin::SignedRelease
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
                ArtifactOrigin::SignedRelease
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
                ArtifactOrigin::SignedRelease
            ),
            Err(Error::DirtyRemoteSource)
        ));
        validate_manifest(
            &contract(),
            &dirty,
            &target(),
            ArtifactOrigin::ExplicitLocalBuild,
        )
        .unwrap();
    }

    #[test]
    fn stable_index_selects_one_exact_non_revoked_target() {
        let index = ReleaseIndex {
            schema: 1,
            channel: "stable".into(),
            generated_at: 1,
            artifacts: vec![index_artifact()],
        };
        let selected = select_index_artifact(&contract(), &index, &target()).unwrap();
        assert_eq!(selected.artifact_sha256, HASH_B);
        validate_selected_manifest(
            &contract(),
            selected,
            &manifest(8),
            &target(),
            ArtifactOrigin::SignedRelease,
        )
        .unwrap();
    }

    #[test]
    fn signed_index_hash_is_bound_to_the_selected_manifest() {
        let mut selected = index_artifact();
        selected.artifact_sha256 = HASH_A.into();
        assert!(matches!(
            validate_selected_manifest(
                &contract(),
                &selected,
                &manifest(8),
                &target(),
                ArtifactOrigin::SignedRelease
            ),
            Err(Error::HashMismatch { .. })
        ));
    }

    #[test]
    fn duplicate_and_revoked_index_entries_are_rejected() {
        let artifact = index_artifact();
        let duplicate = ReleaseIndex {
            schema: 1,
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
            schema: 1,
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
    fn embedded_contract_cannot_verify_remote_bytes_without_a_release_key() {
        assert!(matches!(
            verify_with_trusted_key(&contract(), b"test", TEST_SIGNATURE),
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
    }

    #[test]
    fn pending_attempt_from_previous_boot_is_quarantined_once() {
        let mut state = ManagerState::default();
        state.begin_attempt(attempt("boot-a")).unwrap();
        assert!(!state.recover_previous_boot("boot-a"));
        assert!(state.recover_previous_boot("boot-b"));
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
        assert_eq!(state.last_known_good, Some(attempt));
        assert!(state.pending_attempt.is_none());
    }

    #[test]
    fn later_failure_revokes_the_same_last_known_good_bytes() {
        let mut state = ManagerState::default();
        let first = attempt("boot-a");
        state.begin_attempt(first.clone()).unwrap();
        state.complete_attempt(&first).unwrap();

        let second = attempt("boot-b");
        state.begin_attempt(second).unwrap();
        assert!(state.fail_pending("health check failed"));
        assert!(state.last_known_good.is_none());
        assert!(state.quarantine.contains_key(HASH_A));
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
}
