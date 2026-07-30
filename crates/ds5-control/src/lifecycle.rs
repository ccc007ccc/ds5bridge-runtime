//! Kernel-delivery status and settings owned by the always-available daemon.
//!
//! Signed acquisition, candidate selection and privileged module transactions
//! share one operation boundary. Capability fields keep every front end on the
//! same fail-closed state instead of exposing buttons backed by partial work.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, RwLock, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use ds5_bridge::Supervisor;
use ds5_kernel_manager::acquisition::{
    self, AcquisitionError, AcquisitionPaths, ReleaseAvailability, ReleaseSnapshot,
};
use ds5_kernel_manager::artifact::CachedBundle;
use ds5_kernel_manager::fetch::ReleaseFetcher;
use ds5_kernel_manager::local_build::{self, BuildUser, LocalBuildPaths};
use ds5_kernel_manager::platform::{
    self, ContainerEngine, HostPlatform, Provider, UnsignedModulePolicy,
};
use ds5_kernel_manager::transaction::linux::LinuxKernelModules;
use ds5_kernel_manager::transaction::{
    load_last_known_good_cached_bundle, load_owned_cached_bundle, load_recorded_transaction,
    load_selected_cached_bundle, unload_owned_transaction, BundleHealth, BundleQuiesce,
    CandidateError, CandidateSource, ModuleError, OwnershipError, RecordedLoad,
};
use ds5_kernel_manager::{ArtifactOrigin, Attempt, Contract};
use rustix::fs::{open, Mode, OFlags};
use serde::{Deserialize, Serialize};

pub const SETTINGS_PATH: &str = "/var/lib/ds5bridge/lifecycle.json";
pub const KERNEL_STATE_PATH: &str = "/var/lib/ds5bridge/kernel/state/state.json";
pub const KERNEL_CACHE_ROOT: &str = "/var/lib/ds5bridge/kernel/cache";
pub const KERNEL_DOWNLOAD_ROOT: &str = "/var/lib/ds5bridge/kernel/downloads";
pub const KERNEL_BUILD_ROOT: &str = "/var/lib/ds5bridge/kernel/builds";
const SETTINGS_SCHEMA: u32 = 1;
const MAX_SETTINGS_SIZE: u64 = 64 * 1024;
const MAX_SYSFS_VALUE: u64 = 4 * 1024;
const NATIVE_HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const NATIVE_HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(20);
const QUIESCE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoadPolicy {
    Startup,
    Controller,
    Manual,
}

impl LoadPolicy {
    pub const CHOICES: [Self; 3] = [Self::Startup, Self::Controller, Self::Manual];
}

impl FromStr for LoadPolicy {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "startup" => Ok(Self::Startup),
            "controller" => Ok(Self::Controller),
            "manual" => Ok(Self::Manual),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Settings {
    schema: u32,
    load_policy: LoadPolicy,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: SETTINGS_SCHEMA,
            load_policy: LoadPolicy::Startup,
        }
    }
}

impl Settings {
    fn fail_closed() -> Self {
        Self {
            schema: SETTINGS_SCHEMA,
            load_policy: LoadPolicy::Manual,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LifecycleStatus {
    pub state: LifecycleState,
    pub service_version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<HostPlatform>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_error: Option<String>,
    pub load_policy: LoadPolicy,
    pub load_policy_choices: [LoadPolicy; 3],
    pub applies_when_idle: bool,
    pub bundle: RuntimeBundleStatus,
    pub candidates: CandidateStatuses,
    pub release: ReleaseStatus,
    pub job: LifecycleJobStatus,
    pub release_trust_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_error: Option<String>,
    pub actions: LifecycleActions,
}

impl Default for LifecycleStatus {
    fn default() -> Self {
        let unavailable = ActionCapability::unavailable("status_not_probed");
        Self {
            state: LifecycleState::ProbeFailed,
            service_version: env!("CARGO_PKG_VERSION"),
            platform: None,
            platform_error: Some("status_not_probed".into()),
            load_policy: LoadPolicy::Startup,
            load_policy_choices: LoadPolicy::CHOICES,
            applies_when_idle: false,
            bundle: RuntimeBundleStatus {
                state: RuntimeBundleState::Missing,
                modules: Vec::new(),
                udc_present: false,
                uac_state_present: false,
                uac_device_present: false,
                ownership: RuntimeOwnershipStatus::missing(),
            },
            candidates: CandidateStatuses::default(),
            release: ReleaseStatus::unconfigured(),
            job: LifecycleJobStatus::default(),
            release_trust_configured: false,
            settings_error: None,
            actions: LifecycleActions {
                set_load_policy: unavailable.clone(),
                refresh_platform: unavailable.clone(),
                refresh_releases: unavailable.clone(),
                install_prebuilt: unavailable.clone(),
                build_local: unavailable.clone(),
                load: unavailable.clone(),
                unload: unavailable.clone(),
                remove: unavailable,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ReleaseStatus {
    pub state: ReleaseState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ReleaseStatus {
    const fn unconfigured() -> Self {
        Self {
            state: ReleaseState::Unconfigured,
            generated_at: None,
            index_sha256: None,
            release_tag: None,
            manifest_sha256: None,
            reason: Some("release_key_not_configured"),
            detail: None,
        }
    }

    const fn not_refreshed() -> Self {
        Self {
            state: ReleaseState::NotRefreshed,
            generated_at: None,
            index_sha256: None,
            release_tag: None,
            manifest_sha256: None,
            reason: Some("release_not_refreshed"),
            detail: None,
        }
    }

    fn from_snapshot(snapshot: &ReleaseSnapshot) -> Self {
        let artifact = snapshot.artifact();
        Self {
            state: match snapshot.availability() {
                ReleaseAvailability::Exact => ReleaseState::Exact,
                ReleaseAvailability::NoExact => ReleaseState::NoExact,
                ReleaseAvailability::Revoked => ReleaseState::Revoked,
            },
            generated_at: Some(snapshot.generated_at()),
            index_sha256: Some(snapshot.index_sha256().to_owned()),
            release_tag: artifact.map(|artifact| artifact.release_tag.clone()),
            manifest_sha256: artifact.map(|artifact| artifact.manifest_sha256.clone()),
            reason: match snapshot.availability() {
                ReleaseAvailability::Exact => None,
                ReleaseAvailability::NoExact => Some("release_no_exact_artifact"),
                ReleaseAvailability::Revoked => Some("release_artifact_revoked"),
            },
            detail: None,
        }
    }

    fn failed(previous: &Self, error: &LifecycleOperationError) -> Self {
        Self {
            state: ReleaseState::Failed,
            generated_at: previous.generated_at,
            index_sha256: previous.index_sha256.clone(),
            release_tag: previous.release_tag.clone(),
            manifest_sha256: previous.manifest_sha256.clone(),
            reason: Some(error.code()),
            detail: Some(error.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseState {
    Unconfigured,
    NotRefreshed,
    Exact,
    NoExact,
    Revoked,
    Failed,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct CandidateStatuses {
    pub selected: CandidateStatus,
    pub last_known_good: CandidateStatus,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CandidateStatus {
    pub state: CandidateState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<ArtifactOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl CandidateStatus {
    const fn missing() -> Self {
        Self {
            state: CandidateState::Missing,
            manifest_sha256: None,
            origin: None,
            reason: None,
            detail: None,
        }
    }

    fn unavailable(reason: &'static str, detail: Option<String>) -> Self {
        Self {
            state: CandidateState::Invalid,
            manifest_sha256: None,
            origin: None,
            reason: Some(reason),
            detail,
        }
    }
}

impl Default for CandidateStatus {
    fn default() -> Self {
        Self::missing()
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CandidateState {
    Missing,
    Ready,
    Stale,
    Invalid,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LifecycleJobStatus {
    pub id: u64,
    pub state: LifecycleJobState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<LifecycleJobKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Default for LifecycleJobStatus {
    fn default() -> Self {
        Self {
            id: 0,
            state: LifecycleJobState::Idle,
            kind: None,
            manifest_sha256: None,
            reason: None,
            detail: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleJobState {
    Idle,
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleJobKind {
    RefreshReleases,
    InstallPrebuilt,
    BuildLocal,
    LoadSelected,
    LoadLastKnownGood,
    Unload,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    ProbeFailed,
    ModuleMissing,
    ModulePartial,
    ModuleIncompatible,
    ModuleUnowned,
    ModuleLoaded,
    SecurityBlocked,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RuntimeBundleStatus {
    pub state: RuntimeBundleState,
    pub modules: Vec<RuntimeModuleStatus>,
    pub udc_present: bool,
    pub uac_state_present: bool,
    pub uac_device_present: bool,
    pub ownership: RuntimeOwnershipStatus,
}

impl RuntimeBundleStatus {
    fn native_ready(&self) -> bool {
        self.state == RuntimeBundleState::LoadedCompatible
            && self.udc_present
            && self.uac_state_present
            && self.uac_device_present
    }

    pub fn can_attach(&self) -> bool {
        self.native_ready() && self.ownership.state == RuntimeOwnershipState::Owned
    }

    pub fn empty_for_load(&self) -> bool {
        self.state == RuntimeBundleState::Missing
            && !self.udc_present
            && !self.uac_state_present
            && !self.uac_device_present
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeOwnershipState {
    Missing,
    Owned,
    Unowned,
    Stale,
    Invalid,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RuntimeOwnershipStatus {
    pub state: RuntimeOwnershipState,
    pub current_boot_recorded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl RuntimeOwnershipStatus {
    const fn missing() -> Self {
        Self {
            state: RuntimeOwnershipState::Missing,
            current_boot_recorded: false,
            manifest_sha256: None,
            reason: None,
            detail: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeBundleState {
    Missing,
    Partial,
    Incompatible,
    LoadedCompatible,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RuntimeModuleStatus {
    pub name: String,
    pub loaded: bool,
    pub expected_abis: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_abi: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub compatible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LifecycleActions {
    pub set_load_policy: ActionCapability,
    pub refresh_platform: ActionCapability,
    pub refresh_releases: ActionCapability,
    pub install_prebuilt: ActionCapability,
    pub build_local: ActionCapability,
    pub load: ActionCapability,
    pub unload: ActionCapability,
    pub remove: ActionCapability,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ActionCapability {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

impl ActionCapability {
    const fn available() -> Self {
        Self {
            available: true,
            reason: None,
        }
    }

    const fn unavailable(reason: &'static str) -> Self {
        Self {
            available: false,
            reason: Some(reason),
        }
    }
}

#[derive(Debug, Clone)]
struct PlatformSnapshot {
    platform: Option<HostPlatform>,
    error: Option<String>,
    ownership: OwnershipSnapshot,
    candidates: CandidateStatuses,
}

#[derive(Debug, Clone)]
struct ReleaseRecord {
    status: ReleaseStatus,
    snapshot: Option<ReleaseSnapshot>,
}

impl ReleaseRecord {
    fn new(trust_configured: bool) -> Self {
        Self {
            status: if trust_configured {
                ReleaseStatus::not_refreshed()
            } else {
                ReleaseStatus::unconfigured()
            },
            snapshot: None,
        }
    }
}

impl PlatformSnapshot {
    fn probe(contract: &Contract, manager_paths: &ManagerPaths) -> Self {
        match platform::probe_host() {
            Ok(platform) => {
                let ownership = resolve_ownership(contract, manager_paths, &platform);
                let candidates = CandidateStatuses {
                    selected: resolve_candidate(
                        contract,
                        manager_paths,
                        &platform,
                        CandidateSource::Selected,
                    ),
                    last_known_good: resolve_candidate(
                        contract,
                        manager_paths,
                        &platform,
                        CandidateSource::LastKnownGood,
                    ),
                };
                Self {
                    platform: Some(platform),
                    error: None,
                    ownership,
                    candidates,
                }
            }
            Err(error) => Self {
                platform: None,
                error: Some(error.to_string()),
                ownership: OwnershipSnapshot::Failed {
                    state: RuntimeOwnershipState::Invalid,
                    current_boot_recorded: false,
                    reason: "platform_unavailable",
                    detail: None,
                },
                candidates: CandidateStatuses {
                    selected: CandidateStatus::unavailable("platform_unavailable", None),
                    last_known_good: CandidateStatus::unavailable("platform_unavailable", None),
                },
            },
        }
    }
}

#[derive(Debug, Clone)]
enum OwnershipSnapshot {
    Missing,
    Verified(CachedBundle),
    Failed {
        state: RuntimeOwnershipState,
        current_boot_recorded: bool,
        reason: &'static str,
        detail: Option<String>,
    },
}

#[derive(Debug, Clone)]
struct RuntimePaths {
    modules: PathBuf,
    udc: PathBuf,
    uac_state: PathBuf,
    uac_device_number: PathBuf,
    uac_device: PathBuf,
}

#[derive(Debug, Clone)]
struct ManagerPaths {
    state: PathBuf,
    cache_root: PathBuf,
    download_root: PathBuf,
    build_root: PathBuf,
}

impl Default for ManagerPaths {
    fn default() -> Self {
        Self {
            state: KERNEL_STATE_PATH.into(),
            cache_root: KERNEL_CACHE_ROOT.into(),
            download_root: KERNEL_DOWNLOAD_ROOT.into(),
            build_root: KERNEL_BUILD_ROOT.into(),
        }
    }
}

impl Default for RuntimePaths {
    fn default() -> Self {
        Self {
            modules: "/sys/module".into(),
            udc: "/sys/class/udc/ds5bridge-vhci-udc.0".into(),
            uac_state: "/sys/class/misc/ds5bridge-uac-state".into(),
            uac_device_number: "/sys/class/misc/ds5bridge-uac-state/dev".into(),
            uac_device: "/dev/ds5bridge-uac-state".into(),
        }
    }
}

#[derive(Debug)]
pub struct NativeBundleHealth {
    paths: RuntimePaths,
    timeout: Duration,
    poll_interval: Duration,
}

impl Default for NativeBundleHealth {
    fn default() -> Self {
        Self {
            paths: RuntimePaths::default(),
            timeout: NATIVE_HEALTH_TIMEOUT,
            poll_interval: NATIVE_HEALTH_POLL_INTERVAL,
        }
    }
}

impl BundleHealth for NativeBundleHealth {
    fn qualify(&mut self, bundle: &CachedBundle) -> Result<(), String> {
        let deadline = Instant::now() + self.timeout;
        loop {
            let status = candidate_runtime_bundle(bundle, &self.paths);
            if status.native_ready() {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(describe_health_failure(&status));
            }
            thread::sleep(
                self.poll_interval
                    .min(deadline.saturating_duration_since(now)),
            );
        }
    }
}

struct SupervisorQuiesce<'a> {
    supervisor: &'a Supervisor,
}

impl BundleQuiesce for SupervisorQuiesce<'_> {
    fn quiesce(&mut self, _attempt: &Attempt) -> Result<(), String> {
        self.supervisor.stop().map_err(|error| error.to_string())?;
        let deadline = Instant::now() + QUIESCE_TIMEOUT;
        while self.supervisor.is_bridged() {
            if Instant::now() >= deadline {
                return Err("timed out waiting for the native bridge to stop".into());
            }
            thread::sleep(NATIVE_HEALTH_POLL_INTERVAL);
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LifecycleOperationError {
    #[error("another kernel lifecycle operation is already running")]
    Busy,
    #[error("the kernel lifecycle operation lock is poisoned; restart the service")]
    OperationLockPoisoned,
    #[error("host platform is unavailable: {0}")]
    PlatformUnavailable(String),
    #[error("the current kernel policy blocks unsigned project modules")]
    SecurityBlocked,
    #[error("no production kernel-release signing key is configured")]
    ReleaseTrustUnavailable,
    #[error("no exact verified release snapshot is ready: {0}")]
    ReleaseUnavailable(&'static str),
    #[error("kernel release acquisition failed: {0}")]
    Acquisition(#[source] AcquisitionError),
    #[error("local kernel build failed: {0}")]
    LocalBuild(#[source] local_build::LocalBuildError),
    #[error("the {candidate_source} kernel candidate is not ready: {reason}")]
    CandidateUnavailable {
        candidate_source: CandidateSource,
        reason: &'static str,
    },
    #[error("no manager-owned kernel bundle is recorded for this boot")]
    NotOwned,
    #[error("kernel module backend is unavailable: {0}")]
    KernelBackend(#[source] ModuleError),
    #[error("kernel bundle transaction failed: {0}")]
    Transaction(#[source] ds5_kernel_manager::transaction::Error),
    #[error("cannot persist kernel lifecycle settings: {0}")]
    SettingsPersistence(String),
    #[error("the exact compatible kernel bundle is not loaded and ready")]
    KernelUnavailable,
    #[error("project module or native USB/audio runtime objects are already present")]
    RuntimeNotEmpty,
    #[error("native bridge startup failed: {0}")]
    Bridge(#[source] ds5_bridge::Error),
}

impl LifecycleOperationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Busy => "lifecycle_busy",
            Self::OperationLockPoisoned => "lifecycle_restart_required",
            Self::PlatformUnavailable(_) => "platform_unavailable",
            Self::SecurityBlocked => "module_signature_required",
            Self::ReleaseTrustUnavailable => "release_key_not_configured",
            Self::ReleaseUnavailable(reason) => reason,
            Self::Acquisition(error) => error.code(),
            Self::LocalBuild(error) => error.code(),
            Self::CandidateUnavailable { .. } => "candidate_unavailable",
            Self::NotOwned => "module_not_owned",
            Self::KernelBackend(_) => "kernel_backend_unavailable",
            Self::Transaction(_) => "kernel_transaction_failed",
            Self::SettingsPersistence(_) => "persistence_failed",
            Self::KernelUnavailable => "kernel_unavailable",
            Self::RuntimeNotEmpty => "module_runtime_not_empty",
            Self::Bridge(error) if error.is_cleanup_failure() => "blocked",
            Self::Bridge(ds5_bridge::Error::NoController) => "no_controller",
            Self::Bridge(ds5_bridge::Error::MultipleControllers(_)) => "blocked",
            Self::Bridge(ds5_bridge::Error::Busy) => "busy",
            Self::Bridge(ds5_bridge::Error::Access(_)) => "blocked",
            Self::Bridge(ds5_bridge::Error::Native(
                ds5_bridge::native::session::Error::NoController,
            )) => "no_controller",
            Self::Bridge(ds5_bridge::Error::Native(
                ds5_bridge::native::session::Error::MultipleControllers(_),
            )) => "blocked",
            Self::Bridge(_) => "internal",
        }
    }
}

struct JobCompletion<'a> {
    status: &'a RwLock<LifecycleJobStatus>,
    id: u64,
    manifest_sha256: Option<String>,
    finished: bool,
}

impl JobCompletion<'_> {
    fn finish(
        &mut self,
        state: LifecycleJobState,
        manifest: Option<String>,
        reason: Option<&'static str>,
        detail: Option<String>,
    ) {
        let mut status = self
            .status
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if status.id == self.id {
            status.state = state;
            status.manifest_sha256 = manifest;
            status.reason = reason;
            status.detail = detail;
        }
        self.finished = true;
    }
}

impl Drop for JobCompletion<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.finish(
                LifecycleJobState::Failed,
                self.manifest_sha256.clone(),
                Some("lifecycle_restart_required"),
                Some("kernel lifecycle operation aborted unexpectedly".into()),
            );
        }
    }
}

pub struct Lifecycle {
    contract: Contract,
    settings_path: PathBuf,
    settings: Mutex<Settings>,
    settings_error: Mutex<Option<String>>,
    platform: RwLock<PlatformSnapshot>,
    release: RwLock<ReleaseRecord>,
    runtime_paths: RuntimePaths,
    manager_paths: ManagerPaths,
    operation: Mutex<()>,
    next_job_id: AtomicU64,
    job: RwLock<LifecycleJobStatus>,
    build_user: Option<BuildUser>,
}

impl Lifecycle {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, String> {
        Self::open_with_paths(
            path.into(),
            RuntimePaths::default(),
            ManagerPaths::default(),
            None,
        )
    }

    pub fn open_for_user(path: impl Into<PathBuf>, uid: Option<u32>) -> Result<Self, String> {
        Self::open_with_paths(
            path.into(),
            RuntimePaths::default(),
            ManagerPaths::default(),
            uid,
        )
    }

    fn open_with_paths(
        settings_path: PathBuf,
        runtime_paths: RuntimePaths,
        manager_paths: ManagerPaths,
        build_uid: Option<u32>,
    ) -> Result<Self, String> {
        let contract = Contract::embedded().map_err(|error| error.to_string())?;
        Self::open_with_contract_and_paths(
            settings_path,
            runtime_paths,
            manager_paths,
            contract,
            build_uid,
        )
    }

    fn open_with_contract_and_paths(
        settings_path: PathBuf,
        runtime_paths: RuntimePaths,
        manager_paths: ManagerPaths,
        contract: Contract,
        build_uid: Option<u32>,
    ) -> Result<Self, String> {
        contract.validate().map_err(|error| error.to_string())?;
        let (settings, settings_error) = match load_settings(&settings_path) {
            Ok(Some(settings)) if settings.schema == SETTINGS_SCHEMA => (settings, None),
            Ok(Some(settings)) => (
                Settings::fail_closed(),
                Some(format!(
                    "unsupported lifecycle settings schema {}",
                    settings.schema
                )),
            ),
            Ok(None) => (Settings::default(), None),
            Err(error) => (Settings::fail_closed(), Some(error)),
        };
        let platform = PlatformSnapshot::probe(&contract, &manager_paths);
        let release = ReleaseRecord::new(!contract.trusted_public_keys.is_empty());
        let build_user = build_uid.and_then(|uid| BuildUser::from_uid(uid).ok());
        Ok(Self {
            contract,
            settings_path,
            settings: Mutex::new(settings),
            settings_error: Mutex::new(settings_error),
            platform: RwLock::new(platform),
            release: RwLock::new(release),
            runtime_paths,
            manager_paths,
            operation: Mutex::new(()),
            next_job_id: AtomicU64::new(1),
            job: RwLock::new(LifecycleJobStatus::default()),
            build_user,
        })
    }

    #[cfg(test)]
    pub(crate) fn open_unconfigured_for_test(path: impl Into<PathBuf>) -> Result<Self, String> {
        let mut contract = Contract::embedded().map_err(|error| error.to_string())?;
        contract.trusted_public_keys.clear();
        Self::open_with_contract_and_paths(
            path.into(),
            RuntimePaths::default(),
            ManagerPaths::default(),
            contract,
            None,
        )
    }

    pub fn refresh_platform(&self) {
        *self
            .platform
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            PlatformSnapshot::probe(&self.contract, &self.manager_paths);
    }

    pub fn refresh_system(&self) -> Result<(), LifecycleOperationError> {
        if self.contract.trusted_public_keys.is_empty() {
            let _operation = self.try_operation_lock()?;
            self.refresh_platform();
            *self
                .release
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = ReleaseRecord::new(false);
            return Ok(());
        }

        self.run_lifecycle_job(
            LifecycleJobKind::RefreshReleases,
            None,
            || {
                self.refresh_platform();
                let outcome = (|| {
                    let platform = self.platform_for_operation(false)?;
                    let fetcher = ReleaseFetcher::new(&self.contract)
                        .map_err(AcquisitionError::from)
                        .map_err(LifecycleOperationError::Acquisition)?;
                    acquisition::refresh_release(
                        &fetcher,
                        &platform.target,
                        &self.manager_paths.state,
                    )
                    .map_err(LifecycleOperationError::Acquisition)
                })();
                match &outcome {
                    Ok(snapshot) => {
                        *self
                            .release
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = ReleaseRecord {
                            status: ReleaseStatus::from_snapshot(snapshot),
                            snapshot: Some(snapshot.clone()),
                        };
                    }
                    Err(error) => {
                        let mut release = self
                            .release
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let status = ReleaseStatus::failed(&release.status, error);
                        *release = ReleaseRecord {
                            status,
                            snapshot: None,
                        };
                    }
                }
                outcome
            },
            |snapshot| {
                snapshot
                    .artifact()
                    .map(|artifact| artifact.manifest_sha256.clone())
            },
        )
        .map(|_| ())
    }

    pub fn install_prebuilt(&self) -> Result<CachedBundle, LifecycleOperationError> {
        if self.contract.trusted_public_keys.is_empty() {
            return Err(LifecycleOperationError::ReleaseTrustUnavailable);
        }
        let manifest_sha256 = self
            .release
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .status
            .manifest_sha256
            .clone();
        self.run_lifecycle_job(
            LifecycleJobKind::InstallPrebuilt,
            manifest_sha256,
            || {
                let platform = self.platform_for_operation(false)?;
                let snapshot = self.release_snapshot_for_install()?;
                let fetcher = ReleaseFetcher::new(&self.contract)
                    .map_err(AcquisitionError::from)
                    .map_err(LifecycleOperationError::Acquisition)?;
                let paths = AcquisitionPaths::new(
                    &self.manager_paths.state,
                    &self.manager_paths.cache_root,
                    &self.manager_paths.download_root,
                );
                let result =
                    acquisition::install_prebuilt(&fetcher, &platform.target, &paths, &snapshot)
                        .map_err(LifecycleOperationError::Acquisition);
                if result.as_ref().is_err_and(|error| {
                    matches!(
                        error.code(),
                        "release_index_rejected" | "release_snapshot_stale"
                    )
                }) {
                    let error = result.as_ref().unwrap_err();
                    let mut release = self
                        .release
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let status = ReleaseStatus::failed(&release.status, error);
                    *release = ReleaseRecord {
                        status,
                        snapshot: None,
                    };
                }
                result
            },
            |cached| Some(cached.bundle.manifest_sha256.clone()),
        )
    }

    pub fn build_local(&self) -> Result<CachedBundle, LifecycleOperationError> {
        if self.contract.trusted_public_keys.is_empty() {
            return Err(LifecycleOperationError::ReleaseTrustUnavailable);
        }
        self.run_lifecycle_job(
            LifecycleJobKind::BuildLocal,
            None,
            || {
                let platform = self.platform_for_operation(true)?;
                let user = self.build_user.as_ref().ok_or_else(|| {
                    LifecycleOperationError::LocalBuild(
                        local_build::LocalBuildError::BuildUserUnavailable,
                    )
                })?;
                if platform.provider != Provider::SteamOs {
                    return Err(LifecycleOperationError::LocalBuild(
                        local_build::LocalBuildError::UnsupportedProvider,
                    ));
                }
                let engine = platform.build.container_engine.ok_or_else(|| {
                    LifecycleOperationError::LocalBuild(
                        local_build::LocalBuildError::UnsupportedContainerEngine,
                    )
                })?;
                if engine != ContainerEngine::Podman {
                    return Err(LifecycleOperationError::LocalBuild(
                        local_build::LocalBuildError::UnsupportedContainerEngine,
                    ));
                }
                let fetcher = ReleaseFetcher::new(&self.contract)
                    .map_err(local_build::LocalBuildError::from)
                    .map_err(LifecycleOperationError::LocalBuild)?;
                let paths = LocalBuildPaths::new(
                    AcquisitionPaths::new(
                        &self.manager_paths.state,
                        &self.manager_paths.cache_root,
                        &self.manager_paths.download_root,
                    ),
                    &self.manager_paths.build_root,
                );
                local_build::install_local_build(&fetcher, &platform.target, engine, user, &paths)
                    .map_err(LifecycleOperationError::LocalBuild)
            },
            |cached| Some(cached.bundle.manifest_sha256.clone()),
        )
    }

    pub fn load_policy(&self) -> LoadPolicy {
        self.settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .load_policy
    }

    pub fn set_load_policy(&self, policy: LoadPolicy) -> Result<(), LifecycleOperationError> {
        let _operation = self.try_operation_lock()?;
        let mut settings = self
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next = Settings {
            schema: SETTINGS_SCHEMA,
            load_policy: policy,
        };
        save_settings(&self.settings_path, &next)
            .map_err(LifecycleOperationError::SettingsPersistence)?;
        *settings = next;
        self.settings_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        Ok(())
    }

    pub fn start_bridge(
        &self,
        supervisor: &Supervisor,
    ) -> Result<ds5_bridge::State, LifecycleOperationError> {
        let _operation = self.try_operation_lock()?;
        if !self.runtime_bundle().can_attach() {
            return Err(LifecycleOperationError::KernelUnavailable);
        }
        supervisor.start().map_err(LifecycleOperationError::Bridge)
    }

    pub fn job_status(&self) -> LifecycleJobStatus {
        self.job
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn operation_running(&self) -> bool {
        self.job_status().state == LifecycleJobState::Running
    }

    pub fn candidate_manifest(&self, source: CandidateSource) -> Option<String> {
        let snapshot = self
            .platform
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let candidate = match source {
            CandidateSource::Selected => &snapshot.candidates.selected,
            CandidateSource::LastKnownGood => &snapshot.candidates.last_known_good,
        };
        (candidate.state == CandidateState::Ready)
            .then(|| candidate.manifest_sha256.clone())
            .flatten()
    }

    pub fn load_kernel(&self, source: CandidateSource) -> Result<Attempt, LifecycleOperationError> {
        let kind = match source {
            CandidateSource::Selected => LifecycleJobKind::LoadSelected,
            CandidateSource::LastKnownGood => LifecycleJobKind::LoadLastKnownGood,
        };
        let manifest_sha256 = self.candidate_manifest(source);
        self.run_lifecycle_job(
            kind,
            manifest_sha256,
            || {
                let platform = self.platform_for_operation(true)?;
                self.require_empty_runtime()?;
                self.require_candidate(source)?;
                self.require_candidate_not_revoked(source)?;
                let mut kernel = LinuxKernelModules::discover()
                    .map_err(LifecycleOperationError::KernelBackend)?;
                let mut health = NativeBundleHealth {
                    paths: self.runtime_paths.clone(),
                    timeout: NATIVE_HEALTH_TIMEOUT,
                    poll_interval: NATIVE_HEALTH_POLL_INTERVAL,
                };
                load_recorded_transaction(
                    RecordedLoad {
                        state_path: &self.manager_paths.state,
                        cache_root: &self.manager_paths.cache_root,
                        contract: &self.contract,
                        target: &platform.target,
                        boot_id: &platform.boot_id,
                        source,
                    },
                    &mut kernel,
                    &mut health,
                )
                .map_err(LifecycleOperationError::Transaction)
            },
            |attempt| Some(attempt.manifest_sha256.clone()),
        )
    }

    pub fn unload_kernel(
        &self,
        supervisor: &Supervisor,
    ) -> Result<Attempt, LifecycleOperationError> {
        let manifest_sha256 = self.runtime_bundle().ownership.manifest_sha256;
        self.run_lifecycle_job(
            LifecycleJobKind::Unload,
            manifest_sha256,
            || {
                let platform = self.platform_for_operation(false)?;
                if !self.runtime_bundle().ownership.current_boot_recorded {
                    return Err(LifecycleOperationError::NotOwned);
                }
                let mut kernel = LinuxKernelModules::discover()
                    .map_err(LifecycleOperationError::KernelBackend)?;
                let mut quiesce = SupervisorQuiesce { supervisor };
                unload_owned_transaction(
                    &self.manager_paths.state,
                    &self.contract,
                    &platform.target,
                    &platform.boot_id,
                    &mut kernel,
                    &mut quiesce,
                )
                .map_err(LifecycleOperationError::Transaction)
            },
            |attempt| Some(attempt.manifest_sha256.clone()),
        )
    }

    fn platform_for_operation(
        &self,
        enforce_unsigned_policy: bool,
    ) -> Result<HostPlatform, LifecycleOperationError> {
        let snapshot = self
            .platform
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let platform = snapshot.platform.clone().ok_or_else(|| {
            LifecycleOperationError::PlatformUnavailable(
                snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| "platform probe failed".into()),
            )
        })?;
        if enforce_unsigned_policy
            && platform.security.unsigned_module_policy == UnsignedModulePolicy::Blocked
        {
            return Err(LifecycleOperationError::SecurityBlocked);
        }
        Ok(platform)
    }

    fn require_candidate(&self, source: CandidateSource) -> Result<(), LifecycleOperationError> {
        let snapshot = self
            .platform
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let candidate = match source {
            CandidateSource::Selected => &snapshot.candidates.selected,
            CandidateSource::LastKnownGood => &snapshot.candidates.last_known_good,
        };
        match candidate.state {
            CandidateState::Ready => Ok(()),
            CandidateState::Missing => Err(LifecycleOperationError::CandidateUnavailable {
                candidate_source: source,
                reason: "candidate_missing",
            }),
            CandidateState::Stale => Err(LifecycleOperationError::CandidateUnavailable {
                candidate_source: source,
                reason: "candidate_stale",
            }),
            CandidateState::Invalid => Err(LifecycleOperationError::CandidateUnavailable {
                candidate_source: source,
                reason: "candidate_invalid",
            }),
        }
    }

    fn require_candidate_not_revoked(
        &self,
        source: CandidateSource,
    ) -> Result<(), LifecycleOperationError> {
        let manifest_sha256 = {
            let snapshot = self
                .platform
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let candidate = match source {
                CandidateSource::Selected => &snapshot.candidates.selected,
                CandidateSource::LastKnownGood => &snapshot.candidates.last_known_good,
            };
            candidate.manifest_sha256.clone()
        };
        let release = self
            .release
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if candidate_matches_revoked_release(manifest_sha256.as_deref(), &release.status) {
            return Err(LifecycleOperationError::ReleaseUnavailable(
                "release_artifact_revoked",
            ));
        }
        Ok(())
    }

    fn require_empty_runtime(&self) -> Result<(), LifecycleOperationError> {
        if self.runtime_bundle().empty_for_load() {
            Ok(())
        } else {
            Err(LifecycleOperationError::RuntimeNotEmpty)
        }
    }

    fn release_snapshot_for_install(&self) -> Result<ReleaseSnapshot, LifecycleOperationError> {
        let release = self
            .release
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if release.status.state != ReleaseState::Exact {
            return Err(LifecycleOperationError::ReleaseUnavailable(
                release.status.reason.unwrap_or("release_not_installable"),
            ));
        }
        release
            .snapshot
            .clone()
            .ok_or(LifecycleOperationError::ReleaseUnavailable(
                "release_snapshot_stale",
            ))
    }

    fn run_lifecycle_job<T>(
        &self,
        kind: LifecycleJobKind,
        manifest_sha256: Option<String>,
        operation: impl FnOnce() -> Result<T, LifecycleOperationError>,
        success_manifest: impl FnOnce(&T) -> Option<String>,
    ) -> Result<T, LifecycleOperationError> {
        let _operation = self.try_operation_lock()?;
        let id = self.next_job_id.fetch_add(1, Ordering::Relaxed);
        *self
            .job
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = LifecycleJobStatus {
            id,
            state: LifecycleJobState::Running,
            kind: Some(kind),
            manifest_sha256: manifest_sha256.clone(),
            reason: None,
            detail: None,
        };
        let mut completion = JobCompletion {
            status: &self.job,
            id,
            manifest_sha256: manifest_sha256.clone(),
            finished: false,
        };
        let result = operation();
        self.refresh_platform();
        match result {
            Ok(value) => {
                completion.finish(
                    LifecycleJobState::Succeeded,
                    success_manifest(&value).or(manifest_sha256),
                    None,
                    None,
                );
                Ok(value)
            }
            Err(error) => {
                completion.finish(
                    LifecycleJobState::Failed,
                    manifest_sha256,
                    Some(error.code()),
                    Some(error.to_string()),
                );
                Err(error)
            }
        }
    }

    fn try_operation_lock(&self) -> Result<MutexGuard<'_, ()>, LifecycleOperationError> {
        match self.operation.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::WouldBlock) => Err(LifecycleOperationError::Busy),
            Err(TryLockError::Poisoned(_)) => Err(LifecycleOperationError::OperationLockPoisoned),
        }
    }

    pub fn runtime_bundle(&self) -> RuntimeBundleStatus {
        let snapshot = self
            .platform
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        runtime_bundle(&self.contract, &self.runtime_paths, &snapshot.ownership)
    }

    pub fn status(&self, bridge_active: bool) -> LifecycleStatus {
        let snapshot = self
            .platform
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let load_policy = self.load_policy();
        let bundle = runtime_bundle(&self.contract, &self.runtime_paths, &snapshot.ownership);
        let job = self.job_status();
        let release_record = self
            .release
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let release_snapshot_ready = release_record.snapshot.is_some();
        let release = release_record.status;
        let selected_revoked = candidate_matches_revoked_release(
            snapshot.candidates.selected.manifest_sha256.as_deref(),
            &release,
        );
        let release_trust_configured = !self.contract.trusted_public_keys.is_empty();
        let security_blocked = snapshot.platform.as_ref().is_some_and(|platform| {
            platform.security.unsigned_module_policy == UnsignedModulePolicy::Blocked
        });
        let state = if snapshot.platform.is_none() {
            LifecycleState::ProbeFailed
        } else if bundle.can_attach() {
            LifecycleState::ModuleLoaded
        } else if bundle.ownership.state != RuntimeOwnershipState::Missing {
            LifecycleState::ModuleUnowned
        } else if security_blocked {
            LifecycleState::SecurityBlocked
        } else {
            match bundle.state {
                RuntimeBundleState::Missing => LifecycleState::ModuleMissing,
                RuntimeBundleState::Partial => LifecycleState::ModulePartial,
                RuntimeBundleState::Incompatible => LifecycleState::ModuleIncompatible,
                RuntimeBundleState::LoadedCompatible => LifecycleState::ModuleUnowned,
            }
        };
        let operation_busy = job.state == LifecycleJobState::Running;
        let set_load_policy = if operation_busy {
            ActionCapability::unavailable("lifecycle_busy")
        } else {
            ActionCapability::available()
        };
        let refresh_platform = if operation_busy {
            ActionCapability::unavailable("lifecycle_busy")
        } else {
            ActionCapability::available()
        };
        let refresh_releases = if operation_busy {
            ActionCapability::unavailable("lifecycle_busy")
        } else if snapshot.platform.is_none() {
            ActionCapability::unavailable("platform_unavailable")
        } else if !release_trust_configured {
            ActionCapability::unavailable("release_key_not_configured")
        } else {
            ActionCapability::available()
        };
        let install_prebuilt = if operation_busy {
            ActionCapability::unavailable("lifecycle_busy")
        } else if snapshot.platform.is_none() {
            ActionCapability::unavailable("platform_unavailable")
        } else if !release_trust_configured {
            ActionCapability::unavailable("release_key_not_configured")
        } else {
            match release.state {
                ReleaseState::Exact if release_snapshot_ready => ActionCapability::available(),
                ReleaseState::Exact => ActionCapability::unavailable("release_snapshot_stale"),
                ReleaseState::Unconfigured => {
                    ActionCapability::unavailable("release_key_not_configured")
                }
                ReleaseState::NotRefreshed => {
                    ActionCapability::unavailable("release_not_refreshed")
                }
                ReleaseState::NoExact => ActionCapability::unavailable("release_no_exact_artifact"),
                ReleaseState::Revoked => ActionCapability::unavailable("release_artifact_revoked"),
                ReleaseState::Failed => ActionCapability::unavailable(
                    release.reason.unwrap_or("release_refresh_failed"),
                ),
            }
        };
        let build_local = if operation_busy {
            ActionCapability::unavailable("lifecycle_busy")
        } else if snapshot.platform.is_none() {
            ActionCapability::unavailable("platform_unavailable")
        } else if !release_trust_configured {
            ActionCapability::unavailable("release_key_not_configured")
        } else if security_blocked {
            ActionCapability::unavailable("module_signature_required")
        } else if self.build_user.is_none() {
            ActionCapability::unavailable("local_build_user_unavailable")
        } else {
            let platform = snapshot.platform.as_ref().unwrap();
            if platform.provider != Provider::SteamOs {
                ActionCapability::unavailable("local_build_provider_unsupported")
            } else if platform.build.container_engine != Some(ContainerEngine::Podman) {
                ActionCapability::unavailable("local_build_requires_podman")
            } else {
                ActionCapability::available()
            }
        };
        let load = if operation_busy {
            ActionCapability::unavailable("lifecycle_busy")
        } else if snapshot.platform.is_none() {
            ActionCapability::unavailable("platform_unavailable")
        } else if security_blocked {
            ActionCapability::unavailable("module_signature_required")
        } else if selected_revoked {
            ActionCapability::unavailable("release_artifact_revoked")
        } else if bundle.ownership.current_boot_recorded {
            ActionCapability::unavailable("module_already_loaded")
        } else if !bundle.empty_for_load() {
            ActionCapability::unavailable("module_runtime_not_empty")
        } else {
            match snapshot.candidates.selected.state {
                CandidateState::Ready => ActionCapability::available(),
                CandidateState::Missing => ActionCapability::unavailable("candidate_missing"),
                CandidateState::Stale => ActionCapability::unavailable("candidate_stale"),
                CandidateState::Invalid => ActionCapability::unavailable("candidate_invalid"),
            }
        };
        let unload = if operation_busy {
            ActionCapability::unavailable("lifecycle_busy")
        } else if snapshot.platform.is_none() {
            ActionCapability::unavailable("platform_unavailable")
        } else if bundle.ownership.current_boot_recorded {
            ActionCapability::available()
        } else {
            ActionCapability::unavailable("module_not_owned")
        };
        let lifecycle_unavailable =
            ActionCapability::unavailable("module_lifecycle_not_implemented");
        LifecycleStatus {
            state,
            service_version: env!("CARGO_PKG_VERSION"),
            platform: snapshot.platform,
            platform_error: snapshot.error,
            load_policy,
            load_policy_choices: LoadPolicy::CHOICES,
            applies_when_idle: bridge_active && load_policy != LoadPolicy::Startup,
            bundle,
            candidates: snapshot.candidates,
            release,
            job,
            release_trust_configured,
            settings_error: self
                .settings_error
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
            actions: LifecycleActions {
                set_load_policy,
                refresh_platform,
                refresh_releases,
                install_prebuilt,
                build_local,
                load,
                unload,
                remove: lifecycle_unavailable,
            },
        }
    }
}

fn candidate_matches_revoked_release(
    manifest_sha256: Option<&str>,
    release: &ReleaseStatus,
) -> bool {
    release.state == ReleaseState::Revoked
        && manifest_sha256.is_some()
        && manifest_sha256 == release.manifest_sha256.as_deref()
}

fn runtime_bundle(
    contract: &Contract,
    paths: &RuntimePaths,
    ownership: &OwnershipSnapshot,
) -> RuntimeBundleStatus {
    let expected = contract
        .bundle
        .modules
        .iter()
        .map(|module| RuntimeModuleExpectation {
            name: module.name.as_str(),
            accepted_abis: module.accepted_abis.as_slice(),
            version: None,
        })
        .collect::<Vec<_>>();
    let mut status = runtime_bundle_from_expected(&expected, paths);
    status.ownership = classify_ownership(&status, ownership, paths);
    status
}

fn candidate_runtime_bundle(bundle: &CachedBundle, paths: &RuntimePaths) -> RuntimeBundleStatus {
    let expected = bundle
        .bundle
        .modules
        .iter()
        .map(|module| RuntimeModuleExpectation {
            name: module.name.as_str(),
            accepted_abis: std::slice::from_ref(&module.abi),
            version: Some(module.version.as_str()),
        })
        .collect::<Vec<_>>();
    runtime_bundle_from_expected(&expected, paths)
}

#[derive(Debug, Clone, Copy)]
struct RuntimeModuleExpectation<'a> {
    name: &'a str,
    accepted_abis: &'a [u32],
    version: Option<&'a str>,
}

fn runtime_bundle_from_expected(
    expected: &[RuntimeModuleExpectation<'_>],
    paths: &RuntimePaths,
) -> RuntimeBundleStatus {
    let modules = expected
        .iter()
        .map(|expected| probe_runtime_module(*expected, paths))
        .collect::<Vec<_>>();
    let loaded = modules.iter().filter(|module| module.loaded).count();
    let state = if loaded == 0 {
        RuntimeBundleState::Missing
    } else if loaded != modules.len() {
        RuntimeBundleState::Partial
    } else if modules.iter().any(|module| !module.compatible) {
        RuntimeBundleState::Incompatible
    } else {
        RuntimeBundleState::LoadedCompatible
    };
    RuntimeBundleStatus {
        state,
        modules,
        udc_present: is_directory(&paths.udc),
        uac_state_present: is_directory(&paths.uac_state),
        uac_device_present: uac_device_matches_sysfs(paths),
        ownership: RuntimeOwnershipStatus::missing(),
    }
}

fn classify_ownership(
    runtime: &RuntimeBundleStatus,
    owned: &OwnershipSnapshot,
    paths: &RuntimePaths,
) -> RuntimeOwnershipStatus {
    match owned {
        OwnershipSnapshot::Verified(cached) => {
            let manifest_sha256 = Some(cached.bundle.manifest_sha256.clone());
            let exact = candidate_runtime_bundle(cached, paths);
            if exact.native_ready() {
                RuntimeOwnershipStatus {
                    state: RuntimeOwnershipState::Owned,
                    current_boot_recorded: true,
                    manifest_sha256,
                    reason: None,
                    detail: None,
                }
            } else {
                RuntimeOwnershipStatus {
                    state: RuntimeOwnershipState::Invalid,
                    current_boot_recorded: true,
                    manifest_sha256,
                    reason: Some("owned_runtime_mismatch"),
                    detail: Some(describe_health_failure(&exact)),
                }
            }
        }
        OwnershipSnapshot::Missing if runtime.modules.iter().any(|module| module.loaded) => {
            RuntimeOwnershipStatus {
                state: RuntimeOwnershipState::Unowned,
                current_boot_recorded: false,
                manifest_sha256: None,
                reason: Some("ownership_not_recorded"),
                detail: None,
            }
        }
        OwnershipSnapshot::Missing => RuntimeOwnershipStatus::missing(),
        OwnershipSnapshot::Failed {
            state,
            current_boot_recorded,
            reason,
            detail,
        } => RuntimeOwnershipStatus {
            state: *state,
            current_boot_recorded: *current_boot_recorded,
            manifest_sha256: None,
            reason: Some(reason),
            detail: detail.clone(),
        },
    }
}

fn resolve_ownership(
    contract: &Contract,
    manager_paths: &ManagerPaths,
    platform: &HostPlatform,
) -> OwnershipSnapshot {
    match load_owned_cached_bundle(
        &manager_paths.state,
        &manager_paths.cache_root,
        contract,
        &platform.target,
        &platform.boot_id,
    ) {
        Ok(Some(cached)) => OwnershipSnapshot::Verified(cached),
        Ok(None) => OwnershipSnapshot::Missing,
        Err(
            error @ (OwnershipError::BootMismatch { .. } | OwnershipError::KernelMismatch { .. }),
        ) => OwnershipSnapshot::Failed {
            state: RuntimeOwnershipState::Stale,
            current_boot_recorded: false,
            reason: "ownership_stale",
            detail: Some(error.to_string()),
        },
        Err(error @ OwnershipError::State(_)) => OwnershipSnapshot::Failed {
            state: RuntimeOwnershipState::Invalid,
            current_boot_recorded: false,
            reason: "ownership_state_invalid",
            detail: Some(error.to_string()),
        },
        Err(error @ (OwnershipError::Cache(_) | OwnershipError::ManifestMismatch)) => {
            OwnershipSnapshot::Failed {
                state: RuntimeOwnershipState::Invalid,
                current_boot_recorded: true,
                reason: "ownership_cache_invalid",
                detail: Some(error.to_string()),
            }
        }
        Err(error @ OwnershipError::InvalidBootId) => OwnershipSnapshot::Failed {
            state: RuntimeOwnershipState::Invalid,
            current_boot_recorded: false,
            reason: "platform_unavailable",
            detail: Some(error.to_string()),
        },
    }
}

fn resolve_candidate(
    contract: &Contract,
    manager_paths: &ManagerPaths,
    platform: &HostPlatform,
    source: CandidateSource,
) -> CandidateStatus {
    let result = match source {
        CandidateSource::Selected => load_selected_cached_bundle(
            &manager_paths.state,
            &manager_paths.cache_root,
            contract,
            &platform.target,
        ),
        CandidateSource::LastKnownGood => load_last_known_good_cached_bundle(
            &manager_paths.state,
            &manager_paths.cache_root,
            contract,
            &platform.target,
        ),
    };
    match result {
        Ok(Some(cached)) => CandidateStatus {
            state: CandidateState::Ready,
            manifest_sha256: Some(cached.bundle.manifest_sha256),
            origin: Some(cached.bundle.origin),
            reason: None,
            detail: None,
        },
        Ok(None) => CandidateStatus::missing(),
        Err(
            error @ (CandidateError::ArchitectureMismatch { .. }
            | CandidateError::KernelMismatch { .. }),
        ) => CandidateStatus {
            state: CandidateState::Stale,
            manifest_sha256: None,
            origin: None,
            reason: Some("candidate_target_stale"),
            detail: Some(error.to_string()),
        },
        Err(error @ CandidateError::State(_)) => {
            CandidateStatus::unavailable("candidate_state_invalid", Some(error.to_string()))
        }
        Err(
            error @ (CandidateError::Cache(_)
            | CandidateError::ManifestMismatch
            | CandidateError::OriginMismatch { .. }),
        ) => CandidateStatus::unavailable("candidate_cache_invalid", Some(error.to_string())),
    }
}

fn probe_runtime_module(
    expected: RuntimeModuleExpectation<'_>,
    paths: &RuntimePaths,
) -> RuntimeModuleStatus {
    let directory = paths.modules.join(expected.name);
    if !is_directory(&directory) {
        return RuntimeModuleStatus {
            name: expected.name.to_owned(),
            loaded: false,
            expected_abis: expected.accepted_abis.to_vec(),
            actual_abi: None,
            version: None,
            compatible: false,
            reason: Some("not_loaded"),
        };
    }
    let actual_abi = read_small(&directory.join("parameters/abi_version"))
        .and_then(|value| value.trim().parse::<u32>().ok());
    let version = read_small(&directory.join("version"))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let abi_compatible = actual_abi.is_some_and(|abi| expected.accepted_abis.contains(&abi));
    let version_compatible = expected
        .version
        .is_none_or(|expected| version.as_deref() == Some(expected));
    let compatible = abi_compatible && version_compatible;
    let reason = if actual_abi.is_none() {
        Some("abi_unavailable")
    } else if !abi_compatible {
        Some("abi_mismatch")
    } else if expected.version.is_some() && version.is_none() {
        Some("version_unavailable")
    } else if !version_compatible {
        Some("version_mismatch")
    } else {
        None
    };
    RuntimeModuleStatus {
        name: expected.name.to_owned(),
        loaded: true,
        expected_abis: expected.accepted_abis.to_vec(),
        actual_abi,
        version,
        compatible,
        reason,
    }
}

fn is_directory(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn uac_device_matches_sysfs(paths: &RuntimePaths) -> bool {
    let Some((expected_major, expected_minor)) = read_small(&paths.uac_device_number)
        .as_deref()
        .and_then(parse_device_number)
    else {
        return false;
    };
    let Ok(metadata) = fs::symlink_metadata(&paths.uac_device) else {
        return false;
    };
    metadata.file_type().is_char_device()
        && u64::from(libc::major(metadata.rdev())) == expected_major
        && u64::from(libc::minor(metadata.rdev())) == expected_minor
}

fn parse_device_number(value: &str) -> Option<(u64, u64)> {
    let (major, minor) = value.trim().split_once(':')?;
    if major.is_empty() || minor.is_empty() || minor.contains(':') {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn describe_health_failure(status: &RuntimeBundleStatus) -> String {
    let modules = status
        .modules
        .iter()
        .filter(|module| !module.compatible)
        .map(|module| {
            format!(
                "{}:{}",
                module.name,
                module.reason.unwrap_or("incompatible")
            )
        })
        .collect::<Vec<_>>();
    format!(
        "native kernel bundle is not ready: state={:?}, modules={modules:?}, udc={}, uac_state={}, uac_device={}",
        status.state,
        status.udc_present,
        status.uac_state_present,
        status.uac_device_present
    )
}

fn read_small(path: &Path) -> Option<String> {
    let descriptor = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .ok()?;
    let file = File::from(descriptor);
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || (metadata.len() != 0 && metadata.len() > MAX_SYSFS_VALUE) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_SYSFS_VALUE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SYSFS_VALUE {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn load_settings(path: &Path) -> Result<Option<Settings>, String> {
    let descriptor = match open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(descriptor) => descriptor,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let file = File::from(descriptor);
    let metadata = file
        .metadata()
        .map_err(|error| format!("inspect {}: {error}", path.display()))?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_SETTINGS_SIZE
    {
        return Err(format!(
            "refusing unsafe lifecycle settings {}",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_SIZE + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_SETTINGS_SIZE {
        return Err(format!(
            "lifecycle settings are too large: {}",
            path.display()
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("parse {}: {error}", path.display()))
}

fn ensure_private_parent(path: &Path) -> Result<&Path, String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| format!("lifecycle settings path has no parent: {}", path.display()))?;
    if !parent.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("secure {}: {error}", parent.display()))?;
    }
    let metadata = fs::symlink_metadata(parent)
        .map_err(|error| format!("inspect {}: {error}", parent.display()))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o022 != 0
    {
        return Err(format!(
            "refusing unsafe lifecycle directory {}",
            parent.display()
        ));
    }
    Ok(parent)
}

fn save_settings(path: &Path, settings: &Settings) -> Result<(), String> {
    static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(1);

    let parent = ensure_private_parent(path)?;
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("encode lifecycle settings: {error}"))?;
    let mut temporary = None;
    for _ in 0..16 {
        let sequence = NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".lifecycle-{}-{sequence}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(file) => {
                temporary = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("create {}: {error}", candidate.display())),
        }
    }
    let (temporary_path, mut file) = temporary
        .ok_or_else(|| format!("cannot allocate temporary file in {}", parent.display()))?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("secure {}: {error}", temporary_path.display()))?;
        file.write_all(&bytes)
            .and_then(|()| file.write_all(b"\n"))
            .map_err(|error| format!("write {}: {error}", temporary_path.display()))?;
        file.sync_all()
            .map_err(|error| format!("sync {}: {error}", temporary_path.display()))?;
        fs::rename(&temporary_path, path).map_err(|error| {
            format!(
                "replace {} using {}: {error}",
                path.display(),
                temporary_path.display()
            )
        })?;
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync {}: {error}", parent.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ds5_kernel_manager::{
        save_state_atomic, ArtifactOrigin, ManagerState, SelectedCandidate, ValidatedBundle,
        ValidatedModule,
    };
    use std::sync::{mpsc, Arc};

    fn runtime_paths(root: &Path) -> RuntimePaths {
        RuntimePaths {
            modules: root.join("sys/module"),
            udc: root.join("sys/class/udc/ds5bridge-vhci-udc.0"),
            uac_state: root.join("sys/class/misc/ds5bridge-uac-state"),
            uac_device_number: root.join("sys/class/misc/ds5bridge-uac-state/dev"),
            uac_device: "/dev/null".into(),
        }
    }

    fn manager_paths(root: &Path) -> ManagerPaths {
        ManagerPaths {
            state: root.join("kernel/state/state.json"),
            cache_root: root.join("kernel/cache"),
            download_root: root.join("kernel/downloads"),
            build_root: root.join("kernel/builds"),
        }
    }

    fn open_lifecycle(root: &Path) -> Lifecycle {
        let mut contract = Contract::embedded().unwrap();
        contract.trusted_public_keys.clear();
        Lifecycle::open_with_contract_and_paths(
            root.join("state/lifecycle.json"),
            runtime_paths(root),
            manager_paths(root),
            contract,
            None,
        )
        .unwrap()
    }

    fn open_trusted_lifecycle(root: &Path, build_user: bool) -> Lifecycle {
        let contract = Contract::embedded().unwrap();
        let mut lifecycle = Lifecycle::open_with_contract_and_paths(
            root.join("state/lifecycle.json"),
            runtime_paths(root),
            manager_paths(root),
            contract,
            None,
        )
        .unwrap();
        if build_user {
            lifecycle.build_user = Some(BuildUser {
                uid: 1000,
                gid: 1000,
                name: "build-user".into(),
            });
        }
        lifecycle
    }

    fn set_local_build_platform(
        lifecycle: &Lifecycle,
        provider: Provider,
        container_engine: Option<ContainerEngine>,
        unsigned_module_policy: UnsignedModulePolicy,
    ) {
        let mut snapshot = lifecycle
            .platform
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshot.platform = Some(HostPlatform {
            target: ds5_kernel_manager::Target {
                architecture: "x86_64".into(),
                kernel_release: "6.16.12-test-exact".into(),
            },
            boot_id: "02be5b6c-3267-47d9-af65-3b3706066704".into(),
            distribution: platform::Distribution {
                id: if provider == Provider::SteamOs {
                    "steamos".into()
                } else {
                    "test-linux".into()
                },
                name: "Test Linux".into(),
                version_id: Some("1".into()),
                build_id: None,
                variant_id: None,
                id_like: Vec::new(),
            },
            provider,
            init_system: platform::InitSystem::Systemd,
            security: platform::KernelSecurity {
                secure_boot: platform::SecureBoot::Disabled,
                lockdown: platform::Lockdown::None,
                module_signature_enforced: platform::Detection::No,
                unsigned_module_policy,
            },
            build: platform::BuildEnvironment {
                container_engine,
                headers: platform::HeadersSource::ProviderArchive,
                readiness: platform::BuildReadiness::ProviderTargetRequired,
            },
        });
        snapshot.error = None;
    }

    fn write(root: &Path, relative: &str, value: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    }

    fn write_runtime_module(root: &Path, name: &str, abi: u32, version: &str) {
        write(
            root,
            &format!("sys/module/{name}/parameters/abi_version"),
            &format!("{abi}\n"),
        );
        write(
            root,
            &format!("sys/module/{name}/version"),
            &format!("{version}\n"),
        );
    }

    fn write_native_nodes(root: &Path) {
        fs::create_dir_all(root.join("sys/class/udc/ds5bridge-vhci-udc.0")).unwrap();
        fs::create_dir_all(root.join("sys/class/misc/ds5bridge-uac-state")).unwrap();
        let metadata = fs::metadata("/dev/null").unwrap();
        write(
            root,
            "sys/class/misc/ds5bridge-uac-state/dev",
            &format!(
                "{}:{}\n",
                libc::major(metadata.rdev()),
                libc::minor(metadata.rdev())
            ),
        );
    }

    fn validated_module(name: &str, version: &str, abi: u32) -> ValidatedModule {
        ValidatedModule {
            name: name.into(),
            role: format!("{name}-test"),
            version: version.into(),
            abi,
            implementation_stage: 8,
            vermagic: "test SMP ".into(),
            upstream_commit: None,
            kernel_dependencies: Vec::new(),
            file: format!("{name}.ko.zst"),
            size: 1,
            compressed_sha256: "a".repeat(64),
            uncompressed_file: format!("{name}.ko"),
            uncompressed_size: 1,
            uncompressed_sha256: "b".repeat(64),
        }
    }

    fn cached_bundle(root: &Path) -> CachedBundle {
        CachedBundle {
            path: root.join("cache"),
            bundle: ValidatedBundle {
                origin: ArtifactOrigin::ExplicitLocalBuild,
                target_id: "test-target".into(),
                architecture: "x86_64".into(),
                kernel_release: "test-kernel".into(),
                bundle_name: "ds5bridge-native-usb".into(),
                implementation_stage: 8,
                descriptor_contract_revision: 2,
                manifest_sha256: "c".repeat(64),
                modules: vec![
                    validated_module("ds5bridge_vhci", "0.10.0", 4),
                    validated_module("ds5bridge_gadget", "0.1.0", 2),
                ],
            },
            modules: Vec::new(),
        }
    }

    fn job_attempt() -> Attempt {
        Attempt {
            boot_id: "test-boot".into(),
            kernel_release: "test-kernel".into(),
            manifest_sha256: "d".repeat(64),
        }
    }

    #[test]
    fn startup_is_default_and_every_policy_round_trips_privately() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_lifecycle(directory.path());
        assert_eq!(lifecycle.load_policy(), LoadPolicy::Startup);
        lifecycle.set_load_policy(LoadPolicy::Controller).unwrap();

        let restored = open_lifecycle(directory.path());
        assert_eq!(restored.load_policy(), LoadPolicy::Controller);
        let metadata = fs::metadata(directory.path().join("state/lifecycle.json")).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::read_dir(directory.path().join("state"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn candidate_and_job_status_are_available_without_runtime_modules() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_lifecycle(directory.path());
        let status = lifecycle.status(false);

        assert_eq!(status.candidates.selected.state, CandidateState::Missing);
        assert_eq!(
            status.candidates.last_known_good.state,
            CandidateState::Missing
        );
        assert_eq!(status.release.state, ReleaseState::Unconfigured);
        assert_eq!(
            status.actions.refresh_releases.reason,
            Some("release_key_not_configured")
        );
        assert_eq!(
            status.actions.install_prebuilt.reason,
            Some("release_key_not_configured")
        );
        assert_eq!(status.job, LifecycleJobStatus::default());
        assert_eq!(status.actions.unload.reason, Some("module_not_owned"));

        lifecycle.refresh_system().unwrap();
        assert_eq!(lifecycle.job_status(), LifecycleJobStatus::default());
        assert!(matches!(
            lifecycle.install_prebuilt(),
            Err(LifecycleOperationError::ReleaseTrustUnavailable)
        ));
    }

    #[test]
    fn local_build_capability_reports_each_fail_closed_prerequisite() {
        let directory = tempfile::tempdir().unwrap();

        let no_user = open_trusted_lifecycle(directory.path(), false);
        set_local_build_platform(
            &no_user,
            Provider::SteamOs,
            Some(ContainerEngine::Podman),
            UnsignedModulePolicy::Allowed,
        );
        assert_eq!(
            no_user.status(false).actions.build_local.reason,
            Some("local_build_user_unavailable")
        );

        let blocked = open_trusted_lifecycle(directory.path(), true);
        set_local_build_platform(
            &blocked,
            Provider::SteamOs,
            Some(ContainerEngine::Podman),
            UnsignedModulePolicy::Blocked,
        );
        assert_eq!(
            blocked.status(false).actions.build_local.reason,
            Some("module_signature_required")
        );

        let unsupported = open_trusted_lifecycle(directory.path(), true);
        set_local_build_platform(
            &unsupported,
            Provider::Debian,
            Some(ContainerEngine::Podman),
            UnsignedModulePolicy::Allowed,
        );
        assert_eq!(
            unsupported.status(false).actions.build_local.reason,
            Some("local_build_provider_unsupported")
        );

        let docker_only = open_trusted_lifecycle(directory.path(), true);
        set_local_build_platform(
            &docker_only,
            Provider::SteamOs,
            Some(ContainerEngine::Docker),
            UnsignedModulePolicy::Allowed,
        );
        assert_eq!(
            docker_only.status(false).actions.build_local.reason,
            Some("local_build_requires_podman")
        );

        let available = open_trusted_lifecycle(directory.path(), true);
        set_local_build_platform(
            &available,
            Provider::SteamOs,
            Some(ContainerEngine::Podman),
            UnsignedModulePolicy::Allowed,
        );
        assert!(available.status(false).actions.build_local.available);
    }

    #[test]
    fn direct_local_build_rejects_an_unsupported_provider_before_fetching() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_trusted_lifecycle(directory.path(), true);
        set_local_build_platform(
            &lifecycle,
            Provider::Fedora,
            Some(ContainerEngine::Podman),
            UnsignedModulePolicy::Allowed,
        );

        assert!(matches!(
            lifecycle.build_local(),
            Err(LifecycleOperationError::LocalBuild(
                local_build::LocalBuildError::UnsupportedProvider
            ))
        ));
        let job = lifecycle.job_status();
        assert_eq!(job.kind, Some(LifecycleJobKind::BuildLocal));
        assert_eq!(job.state, LifecycleJobState::Failed);
        assert_eq!(job.reason, Some("local_build_provider_unsupported"));
    }

    #[test]
    fn a_refreshed_revocation_blocks_matching_selected_and_known_good_loads() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_lifecycle(directory.path());
        let revoked_manifest = "e".repeat(64);
        {
            let mut platform = lifecycle
                .platform
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            platform
                .platform
                .as_mut()
                .unwrap()
                .security
                .unsigned_module_policy = UnsignedModulePolicy::Allowed;
            let candidate = CandidateStatus {
                state: CandidateState::Ready,
                manifest_sha256: Some(revoked_manifest.clone()),
                origin: Some(ArtifactOrigin::SignedRelease),
                reason: None,
                detail: None,
            };
            platform.candidates.selected = candidate.clone();
            platform.candidates.last_known_good = candidate;
        }
        {
            let mut release = lifecycle
                .release
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            release.status = ReleaseStatus {
                state: ReleaseState::Revoked,
                generated_at: Some(11),
                index_sha256: Some("f".repeat(64)),
                release_tag: Some("kernel-v0.10.0".into()),
                manifest_sha256: Some(revoked_manifest),
                reason: Some("release_artifact_revoked"),
                detail: None,
            };
            release.snapshot = None;
        }

        assert_eq!(
            lifecycle.status(false).actions.load.reason,
            Some("release_artifact_revoked")
        );
        assert!(matches!(
            lifecycle.require_candidate_not_revoked(CandidateSource::Selected),
            Err(LifecycleOperationError::ReleaseUnavailable(
                "release_artifact_revoked"
            ))
        ));
        assert!(matches!(
            lifecycle.require_candidate_not_revoked(CandidateSource::LastKnownGood),
            Err(LifecycleOperationError::ReleaseUnavailable(
                "release_artifact_revoked"
            ))
        ));

        let error = lifecycle
            .load_kernel(CandidateSource::Selected)
            .unwrap_err();
        assert!(matches!(
            error,
            LifecycleOperationError::ReleaseUnavailable("release_artifact_revoked")
        ));
        assert_eq!(
            lifecycle.job_status().reason,
            Some("release_artifact_revoked")
        );
    }

    #[test]
    fn leftover_native_objects_block_every_load_path() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_lifecycle(directory.path());
        fs::create_dir_all(directory.path().join("sys/class/udc/ds5bridge-vhci-udc.0")).unwrap();

        let status = lifecycle.status(false);
        assert_eq!(status.bundle.state, RuntimeBundleState::Missing);
        assert!(!status.bundle.empty_for_load());
        assert_eq!(status.actions.load.reason, Some("module_runtime_not_empty"));
        assert!(matches!(
            lifecycle.require_empty_runtime(),
            Err(LifecycleOperationError::RuntimeNotEmpty)
        ));
    }

    #[test]
    fn selected_candidate_status_distinguishes_stale_and_invalid_cache() {
        let stale_root = tempfile::tempdir().unwrap();
        let platform = platform::probe_host().unwrap();
        let mut stale_target = platform.target.clone();
        stale_target.kernel_release.push_str("-old");
        let stale_state = ManagerState {
            selected_candidate: Some(SelectedCandidate {
                target: stale_target,
                manifest_sha256: "a".repeat(64),
                origin: ArtifactOrigin::SignedRelease,
            }),
            ..ManagerState::default()
        };
        save_state_atomic(&manager_paths(stale_root.path()).state, &stale_state).unwrap();
        let stale = open_lifecycle(stale_root.path()).status(false);
        assert_eq!(stale.candidates.selected.state, CandidateState::Stale);
        assert_eq!(
            stale.candidates.selected.reason,
            Some("candidate_target_stale")
        );

        let invalid_root = tempfile::tempdir().unwrap();
        let invalid_state = ManagerState {
            selected_candidate: Some(SelectedCandidate {
                target: platform.target,
                manifest_sha256: "b".repeat(64),
                origin: ArtifactOrigin::SignedRelease,
            }),
            ..ManagerState::default()
        };
        save_state_atomic(&manager_paths(invalid_root.path()).state, &invalid_state).unwrap();
        let invalid = open_lifecycle(invalid_root.path()).status(false);
        assert_eq!(invalid.candidates.selected.state, CandidateState::Invalid);
        assert_eq!(
            invalid.candidates.selected.reason,
            Some("candidate_cache_invalid")
        );
    }

    #[test]
    fn one_kernel_job_runs_while_other_frontends_fail_busy() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = Arc::new(open_lifecycle(directory.path()));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_lifecycle = Arc::clone(&lifecycle);
        let worker = std::thread::spawn(move || {
            worker_lifecycle.run_lifecycle_job(
                LifecycleJobKind::LoadSelected,
                Some("candidate".into()),
                || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(job_attempt())
                },
                |attempt| Some(attempt.manifest_sha256.clone()),
            )
        });
        started_rx.recv().unwrap();

        assert!(lifecycle.operation_running());
        assert_eq!(lifecycle.job_status().state, LifecycleJobState::Running);
        assert_eq!(
            lifecycle.status(false).actions.build_local.reason,
            Some("lifecycle_busy")
        );
        assert!(matches!(
            lifecycle.run_lifecycle_job(
                LifecycleJobKind::Unload,
                None,
                || Ok(job_attempt()),
                |attempt| Some(attempt.manifest_sha256.clone()),
            ),
            Err(LifecycleOperationError::Busy)
        ));
        let supervisor = Supervisor::new(Arc::new(ds5_telemetry::Metrics::new()));
        assert!(matches!(
            lifecycle.start_bridge(&supervisor),
            Err(LifecycleOperationError::Busy)
        ));
        assert!(matches!(
            lifecycle.set_load_policy(LoadPolicy::Manual),
            Err(LifecycleOperationError::Busy)
        ));
        assert_eq!(lifecycle.load_policy(), LoadPolicy::Startup);

        release_tx.send(()).unwrap();
        let attempt = worker.join().unwrap().unwrap();
        let job = lifecycle.job_status();
        assert_eq!(job.state, LifecycleJobState::Succeeded);
        assert_eq!(job.kind, Some(LifecycleJobKind::LoadSelected));
        assert_eq!(job.manifest_sha256, Some(attempt.manifest_sha256));
        assert!(job.detail.is_none());
    }

    #[test]
    fn bridge_start_fails_before_controller_access_when_kernel_is_unavailable() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_lifecycle(directory.path());
        let supervisor = Supervisor::new(Arc::new(ds5_telemetry::Metrics::new()));

        assert!(matches!(
            lifecycle.start_bridge(&supervisor),
            Err(LifecycleOperationError::KernelUnavailable)
        ));
        assert!(!supervisor.is_bridged());
    }

    #[test]
    fn failed_kernel_job_is_retained_for_other_frontends() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_lifecycle(directory.path());
        let error = lifecycle
            .run_lifecycle_job(
                LifecycleJobKind::Unload,
                Some("recorded-manifest".into()),
                || Err::<Attempt, _>(LifecycleOperationError::NotOwned),
                |attempt| Some(attempt.manifest_sha256.clone()),
            )
            .unwrap_err();

        assert!(matches!(error, LifecycleOperationError::NotOwned));
        let job = lifecycle.job_status();
        assert_eq!(job.state, LifecycleJobState::Failed);
        assert_eq!(job.kind, Some(LifecycleJobKind::Unload));
        assert_eq!(job.manifest_sha256.as_deref(), Some("recorded-manifest"));
        assert_eq!(job.reason, Some("module_not_owned"));
        assert!(job
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("no manager-owned")));
    }

    #[test]
    fn malformed_settings_are_visible_and_replaced_only_by_an_explicit_change() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state/lifecycle.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&path, b"not json").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let lifecycle = open_lifecycle(directory.path());
        assert!(lifecycle.status(false).settings_error.is_some());
        assert_eq!(lifecycle.load_policy(), LoadPolicy::Manual);
        lifecycle.set_load_policy(LoadPolicy::Manual).unwrap();
        assert!(lifecycle.status(false).settings_error.is_none());
        assert_eq!(
            open_lifecycle(directory.path()).load_policy(),
            LoadPolicy::Manual
        );
    }

    #[test]
    fn symlinked_settings_file_is_rejected_and_fails_closed() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        fs::create_dir_all(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let elsewhere = directory.path().join("elsewhere.json");
        fs::write(&elsewhere, br#"{"schema":1,"load_policy":"startup"}"#).unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, state.join("lifecycle.json")).unwrap();

        let lifecycle = open_lifecycle(directory.path());
        assert_eq!(lifecycle.load_policy(), LoadPolicy::Manual);
        assert!(lifecycle.status(false).settings_error.is_some());
    }

    #[test]
    fn a_non_startup_policy_reports_that_an_active_bridge_must_stop_first() {
        let directory = tempfile::tempdir().unwrap();
        let lifecycle = open_lifecycle(directory.path());
        lifecycle.set_load_policy(LoadPolicy::Controller).unwrap();

        assert!(!lifecycle.status(false).applies_when_idle);
        assert!(lifecycle.status(true).applies_when_idle);
    }

    #[test]
    fn symlinked_settings_directory_is_never_followed() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), directory.path().join("state")).unwrap();
        let lifecycle = open_lifecycle(directory.path());
        assert!(lifecycle.set_load_policy(LoadPolicy::Manual).is_err());
        assert!(fs::read_dir(elsewhere.path()).unwrap().next().is_none());
    }

    #[test]
    fn both_runtime_abis_are_required_and_reported_independently() {
        let directory = tempfile::tempdir().unwrap();
        write(
            directory.path(),
            "sys/module/ds5bridge_vhci/parameters/abi_version",
            "4\n",
        );
        write(
            directory.path(),
            "sys/module/ds5bridge_vhci/version",
            "0.10.0\n",
        );
        write(
            directory.path(),
            "sys/module/ds5bridge_gadget/parameters/abi_version",
            "1\n",
        );
        write(
            directory.path(),
            "sys/module/ds5bridge_gadget/version",
            "0.1.0\n",
        );
        let lifecycle = open_lifecycle(directory.path());
        let bundle = lifecycle.runtime_bundle();
        assert_eq!(bundle.state, RuntimeBundleState::Incompatible);
        assert_eq!(bundle.modules[0].actual_abi, Some(4));
        assert!(bundle.modules[0].compatible);
        assert_eq!(bundle.modules[1].actual_abi, Some(1));
        assert_eq!(bundle.modules[1].reason, Some("abi_mismatch"));
    }

    #[test]
    fn module_and_native_node_readiness_are_separate_facts() {
        let directory = tempfile::tempdir().unwrap();
        write_runtime_module(directory.path(), "ds5bridge_vhci", 4, "0.10.0");
        write_runtime_module(directory.path(), "ds5bridge_gadget", 2, "0.1.0");
        let lifecycle = open_lifecycle(directory.path());
        let bundle = lifecycle.runtime_bundle();
        assert_eq!(bundle.state, RuntimeBundleState::LoadedCompatible);
        assert!(!bundle.can_attach());

        write_native_nodes(directory.path());
        let bundle = lifecycle.runtime_bundle();
        assert!(bundle.native_ready());
        assert!(!bundle.can_attach());
    }

    #[test]
    fn candidate_health_requires_exact_module_versions() {
        let directory = tempfile::tempdir().unwrap();
        write_runtime_module(directory.path(), "ds5bridge_vhci", 4, "0.10.0");
        write_runtime_module(directory.path(), "ds5bridge_gadget", 2, "0.1.0");
        write_native_nodes(directory.path());
        let cached = cached_bundle(directory.path());
        let mut health = NativeBundleHealth {
            paths: runtime_paths(directory.path()),
            timeout: Duration::ZERO,
            poll_interval: Duration::ZERO,
        };
        health.qualify(&cached).unwrap();

        write_runtime_module(directory.path(), "ds5bridge_gadget", 2, "0.0.9");
        let error = health.qualify(&cached).unwrap_err();
        assert!(error.contains("ds5bridge_gadget:version_mismatch"));
    }

    #[test]
    fn runtime_attach_requires_verified_manager_ownership() {
        let directory = tempfile::tempdir().unwrap();
        write_runtime_module(directory.path(), "ds5bridge_vhci", 4, "0.10.0");
        write_runtime_module(directory.path(), "ds5bridge_gadget", 2, "0.1.0");
        write_native_nodes(directory.path());
        let paths = runtime_paths(directory.path());
        let contract = Contract::embedded().unwrap();
        let expected = contract
            .bundle
            .modules
            .iter()
            .map(|module| RuntimeModuleExpectation {
                name: module.name.as_str(),
                accepted_abis: module.accepted_abis.as_slice(),
                version: None,
            })
            .collect::<Vec<_>>();
        let mut runtime = runtime_bundle_from_expected(&expected, &paths);
        assert!(runtime.native_ready());

        runtime.ownership = classify_ownership(&runtime, &OwnershipSnapshot::Missing, &paths);
        assert_eq!(runtime.ownership.state, RuntimeOwnershipState::Unowned);
        assert!(!runtime.can_attach());

        runtime.ownership = classify_ownership(
            &runtime,
            &OwnershipSnapshot::Verified(cached_bundle(directory.path())),
            &paths,
        );
        assert_eq!(runtime.ownership.state, RuntimeOwnershipState::Owned);
        assert!(runtime.can_attach());
    }

    #[test]
    fn stale_or_invalid_ownership_is_visible_and_fails_closed() {
        let directory = tempfile::tempdir().unwrap();
        let paths = runtime_paths(directory.path());
        let runtime = runtime_bundle_from_expected(&[], &paths);
        let stale = classify_ownership(
            &runtime,
            &OwnershipSnapshot::Failed {
                state: RuntimeOwnershipState::Stale,
                current_boot_recorded: false,
                reason: "ownership_stale",
                detail: Some("boot mismatch".into()),
            },
            &paths,
        );
        assert_eq!(stale.state, RuntimeOwnershipState::Stale);
        assert_eq!(stale.reason, Some("ownership_stale"));
        assert!(stale.detail.is_some());

        let invalid = classify_ownership(
            &runtime,
            &OwnershipSnapshot::Failed {
                state: RuntimeOwnershipState::Invalid,
                current_boot_recorded: true,
                reason: "ownership_cache_invalid",
                detail: Some("manifest mismatch".into()),
            },
            &paths,
        );
        assert_eq!(invalid.state, RuntimeOwnershipState::Invalid);
        assert_eq!(invalid.reason, Some("ownership_cache_invalid"));
    }

    #[test]
    fn uac_device_must_be_the_character_device_named_by_sysfs() {
        let directory = tempfile::tempdir().unwrap();
        write_native_nodes(directory.path());
        let mut paths = runtime_paths(directory.path());
        assert!(uac_device_matches_sysfs(&paths));

        let regular = directory.path().join("not-a-device");
        fs::write(&regular, b"fixture").unwrap();
        paths.uac_device = regular;
        assert!(!uac_device_matches_sysfs(&paths));

        paths.uac_device = "/dev/null".into();
        write(
            directory.path(),
            "sys/class/misc/ds5bridge-uac-state/dev",
            "999:999\n",
        );
        assert!(!uac_device_matches_sysfs(&paths));
    }

    #[test]
    fn malformed_sysfs_device_numbers_fail_closed() {
        for value in ["", "10", "10:", ":20", "10:20:30", "major:20"] {
            assert_eq!(parse_device_number(value), None, "value={value:?}");
        }
        assert_eq!(parse_device_number("10:262\n"), Some((10, 262)));
    }
}
