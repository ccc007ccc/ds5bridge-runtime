//! Crash-safe kernel bundle load and unload transactions.
//!
//! The transaction owns the manager-state lock across every kernel operation.
//! The concrete syscall backend and native health probe are injected so all
//! rollback branches can be exercised without loading a module on the host.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::artifact::{load_cached_bundle, CachedBundle, PreparationError};
use crate::{
    load_state, save_state_atomic, ArtifactOrigin, Attempt, Contract, ManagerState,
    SelectedCandidate, StateLock, Target, ValidatedModule,
};

#[cfg(target_os = "linux")]
pub mod linux;

#[derive(Debug, thiserror::Error)]
pub enum ModuleError {
    #[error("invalid kernel module name: {0}")]
    InvalidName(String),
    #[error("unsafe kernel module file: {0}")]
    UnsafeFile(PathBuf),
    #[error("unsafe kernel module runtime path: {0}")]
    UnsafeRuntimePath(PathBuf),
    #[error("kernel module {module} hash mismatch: expected {expected}, got {actual}")]
    HashMismatch {
        module: String,
        expected: String,
        actual: String,
    },
    #[error("kernel module operations require effective uid 0")]
    RequiresRoot,
    #[error("kernel module I/O during {operation} at {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("no trusted modprobe executable is available")]
    DependencyLoaderUnavailable,
    #[error("loading kernel dependency {module} failed with status {status:?}")]
    DependencyFailed { module: String, status: Option<i32> },
    #[error("loading kernel dependency {module} timed out")]
    DependencyTimeout { module: String },
    #[error("kernel dependency {0} is still absent after modprobe succeeded")]
    DependencyMissing(String),
    #[error("project module is already loaded: {0}")]
    AlreadyLoaded(String),
    #[error("kernel {operation} for {module} failed: {source}")]
    Syscall {
        operation: &'static str,
        module: String,
        #[source]
        source: io::Error,
    },
    #[error("injected kernel operation failure: {0}")]
    Injected(String),
}

pub type ModuleResult<T> = std::result::Result<T, ModuleError>;

#[derive(Debug, thiserror::Error)]
pub enum OwnershipError {
    #[error("current boot ID is empty")]
    InvalidBootId,
    #[error(transparent)]
    State(#[from] crate::Error),
    #[error(transparent)]
    Cache(#[from] PreparationError),
    #[error("loaded ownership belongs to boot {recorded}, not current boot {current}")]
    BootMismatch { recorded: String, current: String },
    #[error("loaded ownership targets kernel {recorded}, not current kernel {current}")]
    KernelMismatch { recorded: String, current: String },
    #[error("loaded cache manifest does not match manager ownership")]
    ManifestMismatch,
}

pub type OwnershipResult<T> = std::result::Result<T, OwnershipError>;

#[derive(Debug, thiserror::Error)]
pub enum CandidateError {
    #[error(transparent)]
    State(#[from] crate::Error),
    #[error(transparent)]
    Cache(#[from] PreparationError),
    #[error("recorded candidate architecture {recorded} does not match current {current}")]
    ArchitectureMismatch { recorded: String, current: String },
    #[error("recorded candidate kernel {recorded} does not match current {current}")]
    KernelMismatch { recorded: String, current: String },
    #[error("recorded cache manifest does not match the selected candidate")]
    ManifestMismatch,
    #[error("recorded cache origin {actual:?} does not match selected origin {recorded:?}")]
    OriginMismatch {
        recorded: ArtifactOrigin,
        actual: ArtifactOrigin,
    },
}

pub type CandidateResult<T> = std::result::Result<T, CandidateError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateSource {
    Selected,
    LastKnownGood,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionProgress {
    ValidatingCandidate,
    RecordingAttempt,
    LoadingDependencies,
    LoadingModules,
    QualifyingRuntime,
    RecordingLoaded,
    StoppingBridge,
    UnloadingModules,
    RecordingStopped,
}

impl fmt::Display for CandidateSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Selected => "selected",
            Self::LastKnownGood => "last-known-good",
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RecordedLoad<'a> {
    pub state_path: &'a Path,
    pub cache_root: &'a Path,
    pub contract: &'a Contract,
    pub target: &'a Target,
    pub boot_id: &'a str,
    pub source: CandidateSource,
}

/// Operations permitted to change kernel module state.
///
/// Implementations must never force vermagic/modversion checks or force an
/// unload. Dependencies are host modules and are deliberately not removed by
/// rollback; only project modules successfully inserted by this transaction
/// are eligible for removal.
pub trait KernelModules {
    fn is_loaded(&mut self, name: &str) -> ModuleResult<bool>;
    fn ensure_dependencies(&mut self, dependencies: &[String]) -> ModuleResult<()>;
    fn insert(&mut self, module: &ValidatedModule, path: &Path) -> ModuleResult<()>;
    fn remove(&mut self, name: &str) -> ModuleResult<()>;
}

pub trait BundleHealth {
    /// Qualify module ABI parameters, owned runtime nodes and the native bridge.
    fn qualify(&mut self, bundle: &CachedBundle) -> std::result::Result<(), String>;
}

pub trait BundleQuiesce {
    /// Stop owned bridge activity and remove USB/audio runtime before unload.
    fn quiesce(&mut self, attempt: &Attempt) -> std::result::Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackDisposition {
    Cancelled,
    Quarantined,
    PendingRecovery {
        failed_unloads: Vec<String>,
        state_error: Option<String>,
    },
}

impl fmt::Display for RollbackDisposition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("candidate cancelled"),
            Self::Quarantined => formatter.write_str("candidate quarantined"),
            Self::PendingRecovery {
                failed_unloads,
                state_error,
            } => write!(
                formatter,
                "pending recovery (failed unloads: {failed_unloads:?}, state error: {state_error:?})"
            ),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Preparation(#[from] PreparationError),
    #[error(transparent)]
    State(#[from] crate::Error),
    #[error("validated bundle has inconsistent prepared-module topology")]
    BundleTopology,
    #[error("no compatible {0} kernel candidate is recorded")]
    NoRecordedCandidate(CandidateSource),
    #[error(transparent)]
    RecordedCandidate(#[from] CandidateError),
    #[error("cannot inspect project module {module} before load: {reason}")]
    Preflight { module: String, reason: String },
    #[error("foreign or unowned project module is already loaded: {0}")]
    ForeignModule(String),
    #[error("cannot load allowlisted kernel dependencies: {0}")]
    Dependencies(String),
    #[error("candidate {phase} failed for {subject}: {reason}; {rollback}")]
    Candidate {
        phase: &'static str,
        subject: String,
        reason: String,
        rollback: RollbackDisposition,
    },
    #[error(
        "candidate passed health but ownership-state commit failed; modules remain loaded for recovery: {source}"
    )]
    CompletionState {
        #[source]
        source: crate::Error,
    },
    #[error("no manager-owned module bundle is recorded as loaded")]
    NotOwned,
    #[error("loaded ownership belongs to boot {recorded}, not current boot {current}")]
    OwnershipBoot { recorded: String, current: String },
    #[error("loaded ownership targets kernel {recorded}, not current kernel {current}")]
    OwnershipKernel { recorded: String, current: String },
    #[error("cannot inspect owned module {module} before unload: {reason}")]
    UnloadPreflight { module: String, reason: String },
    #[error("owned module disappeared before unload: {0}")]
    OwnedModuleMissing(String),
    #[error("cannot quiesce the owned bridge before module unload: {0}")]
    Quiesce(String),
    #[error("non-forced unload failed for {module}: {reason}; already removed: {removed:?}")]
    Unload {
        module: String,
        reason: String,
        removed: Vec<String>,
    },
    #[error(
        "modules were unloaded but clearing ownership state failed; recovery must reconcile it: {source}"
    )]
    UnloadState {
        #[source]
        source: crate::Error,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

/// Revalidate the immutable cache entry recorded as loaded for this exact boot.
///
/// This is deliberately read-only. A missing ownership record means there is
/// nothing the manager may use; it never adopts project modules discovered in
/// sysfs merely because their names or ABIs look compatible.
pub fn load_owned_cached_bundle(
    state_path: &Path,
    cache_root: &Path,
    contract: &Contract,
    target: &Target,
    boot_id: &str,
) -> OwnershipResult<Option<CachedBundle>> {
    if boot_id.is_empty() {
        return Err(OwnershipError::InvalidBootId);
    }
    let state = load_state(state_path)?;
    let Some(attempt) = current_owned_attempt(&state, target, boot_id)? else {
        return Ok(None);
    };
    let cache_directory = cache_root.join(&attempt.manifest_sha256);
    let cached = load_cached_bundle(&cache_directory, contract, target)?;
    if cached.bundle.manifest_sha256 != attempt.manifest_sha256 {
        return Err(OwnershipError::ManifestMismatch);
    }
    Ok(Some(cached))
}

/// Revalidate the immutable cache entry explicitly selected by an install job.
///
/// This path is for manual and controller-event policy. It never falls back to
/// last-known-good and never enumerates cache entries.
pub fn load_selected_cached_bundle(
    state_path: &Path,
    cache_root: &Path,
    contract: &Contract,
    target: &Target,
) -> CandidateResult<Option<CachedBundle>> {
    let state = load_state(state_path)?;
    let Some(selected) = selected_candidate_for_target(&state, target)? else {
        return Ok(None);
    };
    let cached = load_cached_bundle(
        &cache_root.join(&selected.manifest_sha256),
        contract,
        target,
    )?;
    validate_selected_cache(&selected, &cached)?;
    Ok(Some(cached))
}

/// Revalidate only the exact compatible bundle that previously passed health.
///
/// Startup policy uses this path. A newly installed selection cannot become a
/// boot candidate until a successful transaction promotes it to known-good.
pub fn load_last_known_good_cached_bundle(
    state_path: &Path,
    cache_root: &Path,
    contract: &Contract,
    target: &Target,
) -> CandidateResult<Option<CachedBundle>> {
    let state = load_state(state_path)?;
    let Some(attempt) = last_known_good_for_target(&state, target)? else {
        return Ok(None);
    };
    let cached = load_cached_bundle(&cache_root.join(&attempt.manifest_sha256), contract, target)?;
    if cached.bundle.manifest_sha256 != attempt.manifest_sha256 {
        return Err(CandidateError::ManifestMismatch);
    }
    Ok(Some(cached))
}

fn selected_candidate_for_target(
    state: &ManagerState,
    target: &Target,
) -> CandidateResult<Option<SelectedCandidate>> {
    state.validate()?;
    let Some(selected) = state.selected_candidate.as_ref() else {
        return Ok(None);
    };
    if selected.target.architecture != target.architecture {
        return Err(CandidateError::ArchitectureMismatch {
            recorded: selected.target.architecture.clone(),
            current: target.architecture.clone(),
        });
    }
    if selected.target.kernel_release != target.kernel_release {
        return Err(CandidateError::KernelMismatch {
            recorded: selected.target.kernel_release.clone(),
            current: target.kernel_release.clone(),
        });
    }
    Ok(Some(selected.clone()))
}

fn last_known_good_for_target(
    state: &ManagerState,
    target: &Target,
) -> CandidateResult<Option<Attempt>> {
    state.validate()?;
    let Some(attempt) = state.last_known_good.as_ref() else {
        return Ok(None);
    };
    if attempt.kernel_release != target.kernel_release {
        return Err(CandidateError::KernelMismatch {
            recorded: attempt.kernel_release.clone(),
            current: target.kernel_release.clone(),
        });
    }
    Ok(Some(attempt.clone()))
}

fn validate_selected_cache(
    selected: &SelectedCandidate,
    cached: &CachedBundle,
) -> CandidateResult<()> {
    if cached.bundle.manifest_sha256 != selected.manifest_sha256 {
        return Err(CandidateError::ManifestMismatch);
    }
    if cached.bundle.origin != selected.origin {
        return Err(CandidateError::OriginMismatch {
            recorded: selected.origin,
            actual: cached.bundle.origin,
        });
    }
    Ok(())
}

fn current_owned_attempt(
    state: &ManagerState,
    target: &Target,
    boot_id: &str,
) -> OwnershipResult<Option<Attempt>> {
    state.validate()?;
    let Some(attempt) = state.loaded_attempt.as_ref() else {
        return Ok(None);
    };
    if attempt.boot_id != boot_id {
        return Err(OwnershipError::BootMismatch {
            recorded: attempt.boot_id.clone(),
            current: boot_id.to_owned(),
        });
    }
    if attempt.kernel_release != target.kernel_release {
        return Err(OwnershipError::KernelMismatch {
            recorded: attempt.kernel_release.clone(),
            current: target.kernel_release.clone(),
        });
    }
    Ok(Some(attempt.clone()))
}

/// Revalidate one immutable cache entry and load it as one durable attempt.
pub fn load_cached_transaction(
    state_path: &Path,
    cache_directory: &Path,
    contract: &Contract,
    target: &Target,
    boot_id: &str,
    kernel: &mut impl KernelModules,
    health: &mut impl BundleHealth,
) -> Result<Attempt> {
    let cached = load_cached_bundle(cache_directory, contract, target)?;
    load_validated_transaction(state_path, &cached, boot_id, kernel, health)
}

/// Load only a candidate authorized by one exact manager-state record.
///
/// Cache hashing happens before the long state lock. The record is checked
/// again under that lock immediately before pending state is written, closing
/// the race between two frontends selecting and loading different bundles.
pub fn load_recorded_transaction(
    request: RecordedLoad<'_>,
    kernel: &mut impl KernelModules,
    health: &mut impl BundleHealth,
) -> Result<Attempt> {
    load_recorded_transaction_with_progress(request, kernel, health, |_| {})
}

pub fn load_recorded_transaction_with_progress(
    request: RecordedLoad<'_>,
    kernel: &mut impl KernelModules,
    health: &mut impl BundleHealth,
    mut progress: impl FnMut(TransactionProgress),
) -> Result<Attempt> {
    progress(TransactionProgress::ValidatingCandidate);
    let cached = match request.source {
        CandidateSource::Selected => load_selected_cached_bundle(
            request.state_path,
            request.cache_root,
            request.contract,
            request.target,
        )?,
        CandidateSource::LastKnownGood => load_last_known_good_cached_bundle(
            request.state_path,
            request.cache_root,
            request.contract,
            request.target,
        )?,
    }
    .ok_or(Error::NoRecordedCandidate(request.source))?;
    load_validated_transaction_inner(
        request.state_path,
        &cached,
        request.boot_id,
        Some((request.source, request.target)),
        kernel,
        health,
        &mut progress,
    )
}

fn load_validated_transaction(
    state_path: &Path,
    cached: &CachedBundle,
    boot_id: &str,
    kernel: &mut impl KernelModules,
    health: &mut impl BundleHealth,
) -> Result<Attempt> {
    load_validated_transaction_inner(
        state_path,
        cached,
        boot_id,
        None,
        kernel,
        health,
        &mut |_| {},
    )
}

#[cfg(test)]
fn load_validated_recorded_transaction(
    state_path: &Path,
    cached: &CachedBundle,
    target: &Target,
    boot_id: &str,
    source: CandidateSource,
    kernel: &mut impl KernelModules,
    health: &mut impl BundleHealth,
) -> Result<Attempt> {
    load_validated_transaction_inner(
        state_path,
        cached,
        boot_id,
        Some((source, target)),
        kernel,
        health,
        &mut |_| {},
    )
}

fn load_validated_transaction_inner(
    state_path: &Path,
    cached: &CachedBundle,
    boot_id: &str,
    authorization: Option<(CandidateSource, &Target)>,
    kernel: &mut impl KernelModules,
    health: &mut impl BundleHealth,
    progress: &mut dyn FnMut(TransactionProgress),
) -> Result<Attempt> {
    validate_prepared_topology(cached)?;
    let attempt = Attempt {
        boot_id: boot_id.to_owned(),
        kernel_release: cached.bundle.kernel_release.clone(),
        manifest_sha256: cached.bundle.manifest_sha256.clone(),
    };

    progress(TransactionProgress::RecordingAttempt);
    let _lock = StateLock::acquire(state_path)?;
    let mut state = load_state(state_path)?;
    if state.recover_previous_boot(boot_id)? {
        save_state_atomic(state_path, &state)?;
    }
    if let Some((source, target)) = authorization {
        authorize_cached_candidate(&state, cached, target, source)?;
    }
    state.begin_attempt(attempt.clone())?;
    save_state_atomic(state_path, &state)?;

    for module in &cached.bundle.modules {
        match kernel.is_loaded(&module.name) {
            Ok(false) => {}
            Ok(true) => {
                cancel_before_insertion(state_path, &mut state, &attempt)?;
                return Err(Error::ForeignModule(module.name.clone()));
            }
            Err(error) => {
                cancel_before_insertion(state_path, &mut state, &attempt)?;
                return Err(Error::Preflight {
                    module: module.name.clone(),
                    reason: error.to_string(),
                });
            }
        }
    }

    progress(TransactionProgress::LoadingDependencies);
    let dependencies = ordered_dependencies(cached);
    if let Err(error) = kernel.ensure_dependencies(&dependencies) {
        cancel_before_insertion(state_path, &mut state, &attempt)?;
        return Err(Error::Dependencies(error.to_string()));
    }

    progress(TransactionProgress::LoadingModules);
    let mut inserted = Vec::with_capacity(cached.bundle.modules.len());
    for (module, prepared) in cached.bundle.modules.iter().zip(&cached.modules) {
        if let Err(error) = kernel.insert(module, &prepared.path) {
            let conflict = matches!(error, ModuleError::AlreadyLoaded(_));
            let rollback = rollback_candidate(
                state_path,
                &mut state,
                &attempt,
                &inserted,
                kernel,
                !conflict,
                "module insertion failed",
            );
            return Err(Error::Candidate {
                phase: "module insertion",
                subject: module.name.clone(),
                reason: error.to_string(),
                rollback,
            });
        }
        inserted.push(module.name.clone());
    }

    progress(TransactionProgress::QualifyingRuntime);
    if let Err(reason) = health.qualify(cached) {
        let rollback = rollback_candidate(
            state_path,
            &mut state,
            &attempt,
            &inserted,
            kernel,
            true,
            "native backend health check failed",
        );
        return Err(Error::Candidate {
            phase: "health check",
            subject: cached.bundle.bundle_name.clone(),
            reason: nonempty_reason(reason, "health check failed"),
            rollback,
        });
    }

    progress(TransactionProgress::RecordingLoaded);
    state.complete_attempt(&attempt)?;
    save_state_atomic(state_path, &state).map_err(|source| Error::CompletionState { source })?;
    Ok(attempt)
}

fn authorize_cached_candidate(
    state: &ManagerState,
    cached: &CachedBundle,
    target: &Target,
    source: CandidateSource,
) -> Result<()> {
    match source {
        CandidateSource::Selected => {
            let selected = selected_candidate_for_target(state, target)?
                .ok_or(Error::NoRecordedCandidate(source))?;
            validate_selected_cache(&selected, cached)?;
        }
        CandidateSource::LastKnownGood => {
            let known_good = last_known_good_for_target(state, target)?
                .ok_or(Error::NoRecordedCandidate(source))?;
            if cached.bundle.manifest_sha256 != known_good.manifest_sha256 {
                return Err(CandidateError::ManifestMismatch.into());
            }
        }
    }
    Ok(())
}

/// Unload exactly the current-boot bundle recorded as manager-owned.
///
/// The caller-provided quiesce operation must remove the native USB/audio
/// runtime first. Project modules are then removed in reverse contract order;
/// dependencies are left to the distribution.
pub fn unload_owned_transaction(
    state_path: &Path,
    contract: &Contract,
    target: &Target,
    boot_id: &str,
    kernel: &mut impl KernelModules,
    quiesce: &mut impl BundleQuiesce,
) -> Result<Attempt> {
    unload_owned_transaction_with_progress(
        state_path,
        contract,
        target,
        boot_id,
        kernel,
        quiesce,
        |_| {},
    )
}

pub fn unload_owned_transaction_with_progress(
    state_path: &Path,
    contract: &Contract,
    target: &Target,
    boot_id: &str,
    kernel: &mut impl KernelModules,
    quiesce: &mut impl BundleQuiesce,
    mut progress: impl FnMut(TransactionProgress),
) -> Result<Attempt> {
    contract.validate()?;
    let _lock = StateLock::acquire(state_path)?;
    let mut state = load_state(state_path)?;
    let attempt = state.loaded_attempt.clone().ok_or(Error::NotOwned)?;
    if attempt.boot_id != boot_id {
        return Err(Error::OwnershipBoot {
            recorded: attempt.boot_id,
            current: boot_id.to_owned(),
        });
    }
    if attempt.kernel_release != target.kernel_release {
        return Err(Error::OwnershipKernel {
            recorded: attempt.kernel_release,
            current: target.kernel_release.clone(),
        });
    }

    for module in &contract.bundle.load_order {
        match kernel.is_loaded(module) {
            Ok(true) => {}
            Ok(false) => return Err(Error::OwnedModuleMissing(module.clone())),
            Err(error) => {
                return Err(Error::UnloadPreflight {
                    module: module.clone(),
                    reason: error.to_string(),
                });
            }
        }
    }

    progress(TransactionProgress::StoppingBridge);
    quiesce
        .quiesce(&attempt)
        .map_err(|reason| Error::Quiesce(nonempty_reason(reason, "quiesce failed")))?;

    progress(TransactionProgress::UnloadingModules);
    let mut removed = Vec::with_capacity(contract.bundle.load_order.len());
    for module in contract.bundle.load_order.iter().rev() {
        if let Err(error) = kernel.remove(module) {
            return Err(Error::Unload {
                module: module.clone(),
                reason: error.to_string(),
                removed,
            });
        }
        removed.push(module.clone());
    }

    progress(TransactionProgress::RecordingStopped);
    state.clear_loaded(&attempt)?;
    save_state_atomic(state_path, &state).map_err(|source| Error::UnloadState { source })?;
    Ok(attempt)
}

fn validate_prepared_topology(cached: &CachedBundle) -> Result<()> {
    if cached.bundle.modules.len() != cached.modules.len()
        || cached
            .bundle
            .modules
            .iter()
            .zip(&cached.modules)
            .any(|(module, prepared)| module.name != prepared.name)
    {
        return Err(Error::BundleTopology);
    }
    Ok(())
}

fn ordered_dependencies(cached: &CachedBundle) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut dependencies = Vec::new();
    for dependency in cached
        .bundle
        .modules
        .iter()
        .flat_map(|module| &module.kernel_dependencies)
    {
        if seen.insert(dependency.as_str()) {
            dependencies.push(dependency.clone());
        }
    }
    dependencies
}

fn cancel_before_insertion(
    state_path: &Path,
    state: &mut ManagerState,
    attempt: &Attempt,
) -> Result<()> {
    state.cancel_attempt(attempt)?;
    save_state_atomic(state_path, state)?;
    Ok(())
}

fn rollback_candidate(
    state_path: &Path,
    state: &mut ManagerState,
    attempt: &Attempt,
    inserted: &[String],
    kernel: &mut impl KernelModules,
    quarantine: bool,
    quarantine_reason: &'static str,
) -> RollbackDisposition {
    let mut failed_unloads = Vec::new();
    for module in inserted.iter().rev() {
        if let Err(error) = kernel.remove(module) {
            failed_unloads.push(format!("{module}: {error}"));
        }
    }
    if !failed_unloads.is_empty() {
        return RollbackDisposition::PendingRecovery {
            failed_unloads,
            state_error: None,
        };
    }

    let transition = if quarantine {
        state.fail_attempt(attempt, quarantine_reason)
    } else {
        state.cancel_attempt(attempt)
    };
    if let Err(error) = transition {
        return RollbackDisposition::PendingRecovery {
            failed_unloads,
            state_error: Some(error.to_string()),
        };
    }
    if let Err(error) = save_state_atomic(state_path, state) {
        return RollbackDisposition::PendingRecovery {
            failed_unloads,
            state_error: Some(error.to_string()),
        };
    }

    if quarantine {
        RollbackDisposition::Quarantined
    } else {
        RollbackDisposition::Cancelled
    }
}

fn nonempty_reason(reason: String, fallback: &'static str) -> String {
    if reason.is_empty() {
        fallback.to_owned()
    } else {
        reason
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::PreparedModule;
    use crate::{ArtifactOrigin, ValidatedBundle};
    use std::collections::BTreeSet;

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const RELEASE: &str = "6.16.12-test";

    fn module(name: &str, abi: u32, dependencies: &[&str]) -> ValidatedModule {
        ValidatedModule {
            name: name.into(),
            role: format!("{name}-role"),
            version: "0.1.0".into(),
            abi,
            implementation_stage: 8,
            vermagic: format!("{RELEASE} SMP "),
            upstream_commit: None,
            kernel_dependencies: dependencies.iter().map(|value| (*value).into()).collect(),
            file: format!("{name}.ko.zst"),
            size: 1,
            compressed_sha256: HASH.into(),
            uncompressed_file: format!("{name}.ko"),
            uncompressed_size: 1,
            uncompressed_sha256: HASH.into(),
        }
    }

    fn cached_bundle() -> CachedBundle {
        let modules = vec![
            module("ds5bridge_vhci", 4, &["udc-core"]),
            module(
                "ds5bridge_gadget",
                2,
                &["libcomposite", "u_audio", "udc-core"],
            ),
        ];
        CachedBundle {
            path: "/cache/manifest".into(),
            modules: modules
                .iter()
                .map(|module| PreparedModule {
                    name: module.name.clone(),
                    path: PathBuf::from("/cache/manifest").join(&module.uncompressed_file),
                })
                .collect(),
            bundle: ValidatedBundle {
                origin: ArtifactOrigin::SignedRelease,
                target_id: "test-x86_64".into(),
                architecture: "x86_64".into(),
                kernel_release: RELEASE.into(),
                bundle_name: "ds5bridge-native-usb".into(),
                implementation_stage: 8,
                descriptor_contract_revision: 2,
                manifest_sha256: HASH.into(),
                modules,
            },
        }
    }

    fn target() -> Target {
        Target {
            architecture: "x86_64".into(),
            kernel_release: RELEASE.into(),
        }
    }

    fn attempt(boot_id: &str, kernel_release: &str) -> Attempt {
        Attempt {
            boot_id: boot_id.into(),
            kernel_release: kernel_release.into(),
            manifest_sha256: HASH.into(),
        }
    }

    fn loaded_state(boot_id: &str, kernel_release: &str) -> ManagerState {
        let attempt = attempt(boot_id, kernel_release);
        ManagerState {
            last_known_good: Some(attempt.clone()),
            loaded_attempt: Some(attempt),
            ..ManagerState::default()
        }
    }

    fn selected_candidate(hash: &str, origin: ArtifactOrigin) -> SelectedCandidate {
        SelectedCandidate {
            target: target(),
            manifest_sha256: hash.into(),
            origin,
        }
    }

    struct Fixture {
        _root: tempfile::TempDir,
        state: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let state = root.path().join("state/state.json");
            Self { _root: root, state }
        }
    }

    #[test]
    fn owned_cache_resolution_never_adopts_an_unrecorded_module() {
        assert_eq!(
            current_owned_attempt(&ManagerState::default(), &target(), "boot-a").unwrap(),
            None
        );
    }

    #[test]
    fn owned_cache_resolution_is_bound_to_boot_and_complete_kernel_release() {
        let state = loaded_state("boot-a", RELEASE);
        assert!(matches!(
            current_owned_attempt(&state, &target(), "boot-b"),
            Err(OwnershipError::BootMismatch { .. })
        ));

        let mut another_kernel = target();
        another_kernel.kernel_release.push_str("-new");
        assert!(matches!(
            current_owned_attempt(&state, &another_kernel, "boot-a"),
            Err(OwnershipError::KernelMismatch { .. })
        ));
        assert_eq!(
            current_owned_attempt(&state, &target(), "boot-a").unwrap(),
            Some(attempt("boot-a", RELEASE))
        );
    }

    #[test]
    fn owned_cache_resolution_revalidates_the_recorded_content_address() {
        let fixture = Fixture::new();
        save_state_atomic(&fixture.state, &loaded_state("boot-a", RELEASE)).unwrap();
        let cache_root = fixture
            .state
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("cache");
        let contract = Contract::embedded().unwrap();

        assert!(matches!(
            load_owned_cached_bundle(&fixture.state, &cache_root, &contract, &target(), "boot-a"),
            Err(OwnershipError::Cache(_))
        ));
        assert!(matches!(
            load_owned_cached_bundle(&fixture.state, &cache_root, &contract, &target(), ""),
            Err(OwnershipError::InvalidBootId)
        ));
    }

    #[test]
    fn selected_and_known_good_records_never_fallback_to_each_other() {
        let mut state = loaded_state("old-boot", RELEASE);
        state.selected_candidate = Some(selected_candidate(
            HASH_B,
            ArtifactOrigin::ExplicitLocalBuild,
        ));

        assert_eq!(
            selected_candidate_for_target(&state, &target())
                .unwrap()
                .unwrap()
                .manifest_sha256,
            HASH_B
        );
        assert_eq!(
            last_known_good_for_target(&state, &target())
                .unwrap()
                .unwrap()
                .manifest_sha256,
            HASH
        );

        let empty = ManagerState::default();
        assert!(selected_candidate_for_target(&empty, &target())
            .unwrap()
            .is_none());
        assert!(last_known_good_for_target(&empty, &target())
            .unwrap()
            .is_none());
    }

    #[test]
    fn selected_record_is_bound_to_architecture_and_complete_kernel_release() {
        let state = ManagerState {
            selected_candidate: Some(selected_candidate(HASH, ArtifactOrigin::SignedRelease)),
            ..ManagerState::default()
        };
        let mut another_architecture = target();
        another_architecture.architecture = "aarch64".into();
        assert!(matches!(
            selected_candidate_for_target(&state, &another_architecture),
            Err(CandidateError::ArchitectureMismatch { .. })
        ));

        let mut another_kernel = target();
        another_kernel.kernel_release.push_str("-new");
        assert!(matches!(
            selected_candidate_for_target(&state, &another_kernel),
            Err(CandidateError::KernelMismatch { .. })
        ));
        let known_good = loaded_state("old-boot", RELEASE);
        assert!(matches!(
            last_known_good_for_target(&known_good, &another_kernel),
            Err(CandidateError::KernelMismatch { .. })
        ));
    }

    #[test]
    fn selected_cache_must_match_manifest_and_install_origin() {
        let cached = cached_bundle();
        let selected = selected_candidate(HASH, ArtifactOrigin::SignedRelease);
        validate_selected_cache(&selected, &cached).unwrap();

        let wrong_hash = selected_candidate(HASH_B, ArtifactOrigin::SignedRelease);
        assert!(matches!(
            validate_selected_cache(&wrong_hash, &cached),
            Err(CandidateError::ManifestMismatch)
        ));
        let wrong_origin = selected_candidate(HASH, ArtifactOrigin::ExplicitLocalBuild);
        assert!(matches!(
            validate_selected_cache(&wrong_origin, &cached),
            Err(CandidateError::OriginMismatch { .. })
        ));
    }

    #[test]
    fn selected_cache_resolution_uses_only_the_recorded_content_address() {
        let fixture = Fixture::new();
        let state = ManagerState {
            selected_candidate: Some(selected_candidate(HASH_B, ArtifactOrigin::SignedRelease)),
            ..ManagerState::default()
        };
        save_state_atomic(&fixture.state, &state).unwrap();
        let cache_root = fixture
            .state
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("cache");

        assert!(matches!(
            load_selected_cached_bundle(
                &fixture.state,
                &cache_root,
                &Contract::embedded().unwrap(),
                &target(),
            ),
            Err(CandidateError::Cache(PreparationError::Io { path, .. }))
                if path == cache_root.join(HASH_B)
        ));
    }

    #[derive(Default)]
    struct FakeKernel {
        loaded: BTreeSet<String>,
        events: Vec<String>,
        fail_dependencies: bool,
        fail_insert: Option<String>,
        conflict_insert: Option<String>,
        fail_remove: Option<String>,
    }

    impl KernelModules for FakeKernel {
        fn is_loaded(&mut self, name: &str) -> ModuleResult<bool> {
            self.events.push(format!("inspect:{name}"));
            Ok(self.loaded.contains(name))
        }

        fn ensure_dependencies(&mut self, dependencies: &[String]) -> ModuleResult<()> {
            self.events
                .push(format!("dependencies:{}", dependencies.join(",")));
            if self.fail_dependencies {
                Err(ModuleError::Injected("dependencies".into()))
            } else {
                Ok(())
            }
        }

        fn insert(&mut self, module: &ValidatedModule, _path: &Path) -> ModuleResult<()> {
            self.events.push(format!("insert:{}", module.name));
            if self.conflict_insert.as_deref() == Some(module.name.as_str()) {
                return Err(ModuleError::AlreadyLoaded(module.name.clone()));
            }
            if self.fail_insert.as_deref() == Some(module.name.as_str()) {
                return Err(ModuleError::Injected(format!("insert {}", module.name)));
            }
            if !self.loaded.insert(module.name.clone()) {
                return Err(ModuleError::AlreadyLoaded(module.name.clone()));
            }
            Ok(())
        }

        fn remove(&mut self, name: &str) -> ModuleResult<()> {
            self.events.push(format!("remove:{name}"));
            if self.fail_remove.as_deref() == Some(name) {
                return Err(ModuleError::Injected(format!("remove {name}")));
            }
            self.loaded.remove(name);
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeHealth {
        calls: usize,
        failure: Option<String>,
    }

    impl BundleHealth for FakeHealth {
        fn qualify(&mut self, _bundle: &CachedBundle) -> std::result::Result<(), String> {
            self.calls += 1;
            match self.failure.take() {
                Some(reason) => Err(reason),
                None => Ok(()),
            }
        }
    }

    #[derive(Default)]
    struct FakeQuiesce {
        calls: usize,
        failure: Option<String>,
    }

    impl BundleQuiesce for FakeQuiesce {
        fn quiesce(&mut self, _attempt: &Attempt) -> std::result::Result<(), String> {
            self.calls += 1;
            match self.failure.take() {
                Some(reason) => Err(reason),
                None => Ok(()),
            }
        }
    }

    fn load_success(fixture: &Fixture, kernel: &mut FakeKernel) -> Attempt {
        load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            kernel,
            &mut FakeHealth::default(),
        )
        .unwrap()
    }

    #[test]
    fn healthy_pair_is_loaded_in_order_and_owned_durably() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel::default();
        let mut health = FakeHealth::default();
        let attempt = load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            &mut kernel,
            &mut health,
        )
        .unwrap();

        assert_eq!(health.calls, 1);
        assert_eq!(
            kernel.events,
            [
                "inspect:ds5bridge_vhci",
                "inspect:ds5bridge_gadget",
                "dependencies:udc-core,libcomposite,u_audio",
                "insert:ds5bridge_vhci",
                "insert:ds5bridge_gadget",
            ]
        );
        let state = load_state(&fixture.state).unwrap();
        assert_eq!(state.last_known_good, Some(attempt.clone()));
        assert_eq!(state.loaded_attempt, Some(attempt));
        assert!(state.pending_attempt.is_none());
    }

    #[test]
    fn selected_load_is_reauthorized_under_the_transaction_lock() {
        let fixture = Fixture::new();
        let state = ManagerState {
            selected_candidate: Some(selected_candidate(HASH, ArtifactOrigin::SignedRelease)),
            ..ManagerState::default()
        };
        save_state_atomic(&fixture.state, &state).unwrap();
        let mut kernel = FakeKernel::default();

        let loaded = load_validated_recorded_transaction(
            &fixture.state,
            &cached_bundle(),
            &target(),
            "boot-a",
            CandidateSource::Selected,
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap();

        let state = load_state(&fixture.state).unwrap();
        assert_eq!(state.loaded_attempt, Some(loaded));
        assert_eq!(
            state
                .selected_candidate
                .as_ref()
                .map(|selected| selected.manifest_sha256.as_str()),
            Some(HASH)
        );
    }

    #[test]
    fn stale_selected_load_is_rejected_before_any_kernel_operation() {
        let fixture = Fixture::new();
        let state = ManagerState {
            selected_candidate: Some(selected_candidate(HASH_B, ArtifactOrigin::SignedRelease)),
            ..ManagerState::default()
        };
        save_state_atomic(&fixture.state, &state).unwrap();
        let mut kernel = FakeKernel::default();

        let error = load_validated_recorded_transaction(
            &fixture.state,
            &cached_bundle(),
            &target(),
            "boot-a",
            CandidateSource::Selected,
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::RecordedCandidate(CandidateError::ManifestMismatch)
        ));
        assert!(kernel.events.is_empty());
        assert!(load_state(&fixture.state)
            .unwrap()
            .pending_attempt
            .is_none());
    }

    #[test]
    fn startup_load_uses_known_good_without_overwriting_new_selection() {
        let fixture = Fixture::new();
        let state = ManagerState {
            selected_candidate: Some(selected_candidate(
                HASH_B,
                ArtifactOrigin::ExplicitLocalBuild,
            )),
            last_known_good: Some(attempt("old-boot", RELEASE)),
            ..ManagerState::default()
        };
        save_state_atomic(&fixture.state, &state).unwrap();

        load_validated_recorded_transaction(
            &fixture.state,
            &cached_bundle(),
            &target(),
            "new-boot",
            CandidateSource::LastKnownGood,
            &mut FakeKernel::default(),
            &mut FakeHealth::default(),
        )
        .unwrap();

        let state = load_state(&fixture.state).unwrap();
        assert_eq!(state.loaded_attempt.as_ref().unwrap().boot_id, "new-boot");
        assert_eq!(
            state
                .selected_candidate
                .as_ref()
                .map(|selected| selected.manifest_sha256.as_str()),
            Some(HASH_B)
        );
    }

    #[test]
    fn prior_boot_pending_is_durably_quarantined_before_authorization() {
        let fixture = Fixture::new();
        let state = ManagerState {
            selected_candidate: Some(selected_candidate(HASH, ArtifactOrigin::SignedRelease)),
            pending_attempt: Some(attempt("old-boot", RELEASE)),
            ..ManagerState::default()
        };
        save_state_atomic(&fixture.state, &state).unwrap();
        let mut kernel = FakeKernel::default();

        let error = load_validated_recorded_transaction(
            &fixture.state,
            &cached_bundle(),
            &target(),
            "new-boot",
            CandidateSource::Selected,
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::NoRecordedCandidate(CandidateSource::Selected)
        ));
        assert!(kernel.events.is_empty());
        let recovered = load_state(&fixture.state).unwrap();
        assert!(recovered.pending_attempt.is_none());
        assert!(recovered.selected_candidate.is_none());
        assert!(recovered.quarantine.contains_key(HASH));
    }

    #[test]
    fn recorded_load_requires_its_named_state_record() {
        let fixture = Fixture::new();
        let cache_root = fixture
            .state
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("cache");
        let error = load_recorded_transaction(
            RecordedLoad {
                state_path: &fixture.state,
                cache_root: &cache_root,
                contract: &Contract::embedded().unwrap(),
                target: &target(),
                boot_id: "boot-a",
                source: CandidateSource::Selected,
            },
            &mut FakeKernel::default(),
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::NoRecordedCandidate(CandidateSource::Selected)
        ));
    }

    #[test]
    fn foreign_module_cancels_pending_without_quarantining_candidate() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel::default();
        kernel.loaded.insert("ds5bridge_vhci".into());
        let error = load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(error, Error::ForeignModule(ref name) if name == "ds5bridge_vhci"));
        let state = load_state(&fixture.state).unwrap();
        assert!(state.pending_attempt.is_none());
        assert!(state.quarantine.is_empty());
    }

    #[test]
    fn dependency_failure_happens_before_insertion_and_does_not_quarantine() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel {
            fail_dependencies: true,
            ..FakeKernel::default()
        };
        let error = load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(error, Error::Dependencies(_)));
        assert!(!kernel
            .events
            .iter()
            .any(|event| event.starts_with("insert:")));
        let state = load_state(&fixture.state).unwrap();
        assert!(state.pending_attempt.is_none());
        assert!(state.quarantine.is_empty());
    }

    #[test]
    fn second_insert_failure_unloads_first_and_quarantines_exact_pair() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel {
            fail_insert: Some("ds5bridge_gadget".into()),
            ..FakeKernel::default()
        };
        let error = load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::Candidate {
                rollback: RollbackDisposition::Quarantined,
                ..
            }
        ));
        assert!(kernel.loaded.is_empty());
        assert!(kernel.events.ends_with(&["remove:ds5bridge_vhci".into()]));
        let state = load_state(&fixture.state).unwrap();
        assert!(state.pending_attempt.is_none());
        assert!(state.quarantine.contains_key(HASH));
    }

    #[test]
    fn insertion_conflict_rolls_back_without_blaming_candidate_bytes() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel {
            conflict_insert: Some("ds5bridge_gadget".into()),
            ..FakeKernel::default()
        };
        let error = load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::Candidate {
                rollback: RollbackDisposition::Cancelled,
                ..
            }
        ));
        let state = load_state(&fixture.state).unwrap();
        assert!(state.pending_attempt.is_none());
        assert!(state.quarantine.is_empty());
    }

    #[test]
    fn health_failure_unloads_in_reverse_order_then_quarantines() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel::default();
        let mut health = FakeHealth {
            failure: Some("native nodes incomplete".into()),
            ..FakeHealth::default()
        };
        let error = load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            &mut kernel,
            &mut health,
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::Candidate {
                phase: "health check",
                rollback: RollbackDisposition::Quarantined,
                ..
            }
        ));
        assert!(kernel.events.ends_with(&[
            "remove:ds5bridge_gadget".into(),
            "remove:ds5bridge_vhci".into(),
        ]));
        assert!(load_state(&fixture.state)
            .unwrap()
            .quarantine
            .contains_key(HASH));
    }

    #[test]
    fn rollback_failure_keeps_pending_for_same_boot_recovery() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel {
            fail_insert: Some("ds5bridge_gadget".into()),
            fail_remove: Some("ds5bridge_vhci".into()),
            ..FakeKernel::default()
        };
        let error = load_validated_transaction(
            &fixture.state,
            &cached_bundle(),
            "boot-a",
            &mut kernel,
            &mut FakeHealth::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::Candidate {
                rollback: RollbackDisposition::PendingRecovery { .. },
                ..
            }
        ));
        let state = load_state(&fixture.state).unwrap();
        assert!(state.pending_attempt.is_some());
        assert!(state.quarantine.is_empty());
        assert!(kernel.loaded.contains("ds5bridge_vhci"));
    }

    #[test]
    fn explicit_unload_quiesces_then_removes_reverse_order_and_keeps_lkg() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel::default();
        let attempt = load_success(&fixture, &mut kernel);
        kernel.events.clear();
        let mut quiesce = FakeQuiesce::default();

        let unloaded = unload_owned_transaction(
            &fixture.state,
            &Contract::embedded().unwrap(),
            &target(),
            "boot-a",
            &mut kernel,
            &mut quiesce,
        )
        .unwrap();

        assert_eq!(unloaded, attempt.clone());
        assert_eq!(quiesce.calls, 1);
        assert!(kernel.events.ends_with(&[
            "remove:ds5bridge_gadget".into(),
            "remove:ds5bridge_vhci".into(),
        ]));
        let state = load_state(&fixture.state).unwrap();
        assert!(state.loaded_attempt.is_none());
        assert_eq!(state.last_known_good, Some(attempt));
    }

    #[test]
    fn unload_failure_retains_ownership_and_never_forces_or_removes_dependencies() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel::default();
        let attempt = load_success(&fixture, &mut kernel);
        kernel.events.clear();
        kernel.fail_remove = Some("ds5bridge_vhci".into());

        let error = unload_owned_transaction(
            &fixture.state,
            &Contract::embedded().unwrap(),
            &target(),
            "boot-a",
            &mut kernel,
            &mut FakeQuiesce::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Error::Unload {
                ref module,
                ref removed,
                ..
            } if module == "ds5bridge_vhci" && removed == &["ds5bridge_gadget"]
        ));
        assert_eq!(
            load_state(&fixture.state).unwrap().loaded_attempt,
            Some(attempt)
        );
        assert!(kernel.loaded.contains("ds5bridge_vhci"));
        assert!(!kernel.loaded.contains("ds5bridge_gadget"));
        assert!(!kernel.events.iter().any(|event| event.contains("udc-core")));
    }

    #[test]
    fn unload_refuses_absent_or_cross_boot_ownership_before_quiescing() {
        let fixture = Fixture::new();
        let mut kernel = FakeKernel::default();
        let mut quiesce = FakeQuiesce::default();
        assert!(matches!(
            unload_owned_transaction(
                &fixture.state,
                &Contract::embedded().unwrap(),
                &target(),
                "boot-a",
                &mut kernel,
                &mut quiesce,
            ),
            Err(Error::NotOwned)
        ));

        load_success(&fixture, &mut kernel);
        assert!(matches!(
            unload_owned_transaction(
                &fixture.state,
                &Contract::embedded().unwrap(),
                &target(),
                "boot-b",
                &mut kernel,
                &mut quiesce,
            ),
            Err(Error::OwnershipBoot { .. })
        ));
        assert_eq!(quiesce.calls, 0);
    }

    #[test]
    fn inconsistent_prepared_topology_never_persists_pending() {
        let fixture = Fixture::new();
        let mut cached = cached_bundle();
        cached.modules.reverse();
        let error = load_validated_transaction(
            &fixture.state,
            &cached,
            "boot-a",
            &mut FakeKernel::default(),
            &mut FakeHealth::default(),
        )
        .unwrap_err();
        assert!(matches!(error, Error::BundleTopology));
        assert!(!fixture.state.exists());
    }
}
