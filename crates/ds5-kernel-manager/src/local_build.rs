//! Explicit, current-kernel local-build orchestration.
//!
//! The release plan fixes the source and rootless builder, while host probing
//! derives the target from the running kernel. Locally built output re-enters
//! the same manifest, ELF and immutable-cache validation used for prebuilt
//! bytes. Metadata signatures remain an optional contract policy.

use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::acquisition::{self, AcquisitionError, AcquisitionPaths};
use crate::artifact::{self, CachedBundle};
use crate::fetch::{DownloadedArtifact, FetchError, ReleaseFetcher};
use crate::platform::{ContainerEngine, HeadersSource, HostPlatform, Provider};
use crate::rootless_path::{normalize_build_root, BuildTraversalGuard, TraversalError};
use crate::rootless_podman;
use crate::{ArtifactManifest, ArtifactOrigin, Contract, Target, ValidatedBundle};

pub const LOCAL_BUILD_PLAN_SCHEMA: u32 = 3;
pub const MAX_LOCAL_BUILD_PLAN_SIZE: u64 = 4 * 1024 * 1024;
pub const MAX_SOURCE_ARCHIVE_SIZE: u64 = 64 * 1024 * 1024;
pub const MAX_BUILDER_ARCHIVE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const MAX_BUILDER_UNCOMPRESSED_SIZE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_HEADERS_ARCHIVE_SIZE: u64 = 1024 * 1024 * 1024;
const MAX_HEADERS_STREAM_SIZE: u64 = MAX_HEADERS_ARCHIVE_SIZE + 1024 * 1024;
pub const MINIMUM_LOCAL_BUILD_FREE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const LOCAL_BUILD_SOURCE_BUNDLE_SCHEMA: u32 = 1;
const MAX_SOURCE_BUNDLE_SIZE: u64 = 64 * 1024;
const MAX_INSTALLED_HEADERS_ENTRIES: usize = 500_000;
const MAX_SOURCE_UNPACKED_SIZE: u64 = 256 * 1024 * 1024;
const MAX_SOURCE_ENTRY_SIZE: u64 = 32 * 1024 * 1024;
const MAX_SOURCE_ENTRIES: usize = 16 * 1024;
const TAR_BLOCK: usize = 512;
const MAX_MANIFEST_SIZE: u64 = 2 * 1024 * 1024;
const BUILD_IMAGE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const COMPILE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PROCESS_TERMINATION_GRACE: Duration = Duration::from_secs(2);
const DIAGNOSTIC_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_COMMAND_DIAGNOSTIC: usize = 32 * 1024;
const MAX_BUILD_WORKSPACES: u64 = 64;
const BUILDER_CACHE_SCHEMA: u32 = 1;
static BUILD_WORKSPACE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildPlan {
    pub schema: u32,
    pub repository: String,
    pub release_tag: String,
    pub source: LocalBuildSourcePlan,
    pub builders: Vec<LocalBuildBuilderPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildSourcePlan {
    pub revision: String,
    pub date_epoch: u64,
    pub archive: LocalBuildArchive,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildArchive {
    pub file: String,
    pub format: String,
    pub root: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildBuilderPlan {
    pub provider: String,
    pub architecture: String,
    pub release_tag: String,
    pub image: String,
    pub archive: LocalBuildBuilderArchive,
    pub base_image: String,
    pub holo_keyring_url: String,
    pub holo_keyring_sha256: String,
    pub context_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildBuilderArchive {
    pub file: String,
    pub format: String,
    pub size: u64,
    pub sha256: String,
    pub uncompressed_size: u64,
    pub uncompressed_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SteamOsHeadersReceipt {
    schema: u32,
    package: String,
    version: String,
    kernel_release: String,
    archive: String,
    size: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BuilderCacheReceipt {
    schema: u32,
    kind: String,
    provider: String,
    architecture: String,
    file: String,
    size: u64,
    sha256: String,
    uncompressed_size: u64,
    uncompressed_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct LocalBuildSourceBundle {
    schema: u32,
    name: String,
    implementation_stage: u32,
    descriptor_contract_revision: u32,
    load_order: Vec<String>,
    modules: Vec<LocalBuildSourceModule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct LocalBuildSourceModule {
    name: String,
    role: String,
    required_kernel_dependencies: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLocalBuildTarget {
    pub id: String,
    pub architecture: String,
    pub lock_sha256: String,
    pub kernel: ResolvedLocalBuildKernel,
    pub headers: ResolvedLocalBuildHeaders,
    pub input: ResolvedHeadersInput,
    pub builder: LocalBuildBuilderPlan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLocalBuildKernel {
    pub package: String,
    pub version: String,
    pub release: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLocalBuildHeaders {
    pub package: String,
    pub version: String,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedHeadersInput {
    SteamOsArchive { repository_suffix: String },
    Installed { path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedLocalBuildPlan {
    pub plan: LocalBuildPlan,
    pub sha256: String,
    pub signing_key_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum LocalBuildError {
    #[error(transparent)]
    Validation(#[from] crate::Error),
    #[error("invalid local-build JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("local-build release fetch failed: {0}")]
    Fetch(Box<FetchError>),
    #[error(transparent)]
    Preparation(#[from] artifact::PreparationError),
    #[error("local-build cache selection failed: {0}")]
    Acquisition(Box<AcquisitionError>),
    #[error("unsupported local-build plan schema {0}")]
    PlanSchema(u32),
    #[error("local-build plan field {0} is invalid")]
    InvalidPlan(&'static str),
    #[error("local-build plan has duplicate builder for {0}")]
    DuplicateBuilder(String),
    #[error("no local-build builder exists for architecture {0}")]
    NoBuilder(String),
    #[error("local build is currently supported only on SteamOS")]
    UnsupportedProvider,
    #[error("headers for the running kernel are unavailable")]
    HeadersUnavailable,
    #[error("the installed kernel headers path is unsafe: {0}")]
    UnsafeHeadersPath(PathBuf),
    #[error("the installed kernel headers tree exceeds the {limit}-entry limit: {path}")]
    HeadersTreeTooLarge { path: PathBuf, limit: usize },
    #[error("local-build source archive is unsafe: {0}")]
    UnsafeArchive(PathBuf),
    #[error("unsupported local-build source bundle schema {0}")]
    SourceBundleSchema(u32),
    #[error("local-build source bundle Stage {0} is outside the supported range 0..=9")]
    SourceBundleStage(u32),
    #[error("local-build source bundle size {actual} is outside the 1..={limit}-byte limit")]
    SourceBundleSize { actual: u64, limit: u64 },
    #[error("local-build output directory is unsafe: {0}")]
    UnsafeDirectory(PathBuf),
    #[error("local-build archive contains an invalid tar header")]
    TarHeader,
    #[error("local-build archive contains an unsafe path: {0}")]
    TarPath(String),
    #[error("local-build archive contains unsupported entry type {kind:#x} at {path}")]
    TarEntryType { path: String, kind: u8 },
    #[error("local-build archive entry exceeds the {limit}-byte limit: {path}")]
    TarEntryTooLarge { path: String, limit: u64 },
    #[error("local-build archive exceeds the {limit}-byte unpacked limit")]
    TarTooLarge { limit: u64 },
    #[error("local-build archive exceeds the {limit}-entry limit")]
    TarTooManyEntries { limit: usize },
    #[error("local-build archive has invalid PAX metadata")]
    Pax,
    #[error("local-build archive is missing required source path {0}")]
    MissingSourcePath(String),
    #[error("local-build provider requires rootless Podman")]
    UnsupportedContainerEngine,
    #[error("no authorized desktop build user is available")]
    BuildUserUnavailable,
    #[error(
        "local-build workspace {path} has {available} bytes available; at least {required} bytes are required"
    )]
    InsufficientSpace {
        path: PathBuf,
        required: u64,
        available: u64,
    },
    #[error("local-build executable is unsafe or unavailable: {0}")]
    UnsafeExecutable(PathBuf),
    #[error("local-build command {phase} failed with {status}: {detail}")]
    CommandFailed {
        phase: &'static str,
        status: ExitStatus,
        detail: String,
    },
    #[error("local-build command {phase} exceeded its deadline: {detail}")]
    CommandTimeout { phase: &'static str, detail: String },
    #[error("the two local builds produced different artifact {0}")]
    NonReproducible(String),
    #[error("local-build manifest does not equal source-plan field {0}")]
    ManifestPlanMismatch(&'static str),
    #[error("local-build I/O at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

pub type LocalBuildResult<T> = Result<T, LocalBuildError>;

impl From<FetchError> for LocalBuildError {
    fn from(error: FetchError) -> Self {
        Self::Fetch(Box::new(error))
    }
}

impl From<AcquisitionError> for LocalBuildError {
    fn from(error: AcquisitionError) -> Self {
        Self::Acquisition(Box::new(error))
    }
}

impl LocalBuildError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Fetch(error)
                if matches!(
                    error.as_ref(),
                    FetchError::Validation(crate::Error::NoTrustedSigningKeys)
                ) =>
            {
                "release_key_not_configured"
            }
            Self::Fetch(error) if matches!(error.as_ref(), FetchError::HttpStatus(404)) => {
                "local_build_source_unpublished"
            }
            Self::Fetch(_) => "local_build_fetch_failed",
            Self::NoBuilder(_) => "local_build_architecture_unsupported",
            Self::UnsupportedProvider => "local_build_steamos_only",
            Self::HeadersUnavailable => "local_build_missing_headers",
            Self::UnsafeHeadersPath(_) | Self::HeadersTreeTooLarge { .. } => {
                "local_build_headers_unsafe"
            }
            Self::UnsupportedContainerEngine => "local_build_requires_podman",
            Self::BuildUserUnavailable => "local_build_user_unavailable",
            Self::InsufficientSpace { .. } => "local_build_insufficient_space",
            Self::Validation(crate::Error::BundleStage { .. }) => "local_build_stage_too_low",
            Self::Validation(_) | Self::ManifestPlanMismatch(_) => "local_build_output_rejected",
            Self::NonReproducible(_) => "local_build_not_reproducible",
            Self::CommandTimeout { .. } | Self::CommandFailed { .. } => "local_build_failed",
            Self::UnsafeExecutable(_) => "local_build_missing_executor_tools",
            Self::Acquisition(error) => error.code(),
            Self::PlanSchema(_)
            | Self::InvalidPlan(_)
            | Self::DuplicateBuilder(_)
            | Self::UnsafeArchive(_)
            | Self::SourceBundleSchema(_)
            | Self::SourceBundleStage(_)
            | Self::SourceBundleSize { .. }
            | Self::UnsafeDirectory(_)
            | Self::TarHeader
            | Self::TarPath(_)
            | Self::TarEntryType { .. }
            | Self::TarEntryTooLarge { .. }
            | Self::TarTooLarge { .. }
            | Self::TarTooManyEntries { .. }
            | Self::Pax
            | Self::MissingSourcePath(_)
            | Self::Preparation(_)
            | Self::Json(_)
            | Self::Io { .. } => "local_build_failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalBuildPaths {
    pub acquisition: AcquisitionPaths,
    pub work_root: PathBuf,
    pub builder_cache_root: PathBuf,
    pub minimum_free_bytes: u64,
}

impl LocalBuildPaths {
    pub fn new(acquisition: AcquisitionPaths, work_root: impl Into<PathBuf>) -> Self {
        let builder_cache_root = acquisition
            .cache_root
            .parent()
            .map(|root| root.join("build-inputs"))
            .unwrap_or_else(|| PathBuf::from("build-inputs"));
        Self {
            acquisition,
            work_root: work_root.into(),
            builder_cache_root,
            minimum_free_bytes: MINIMUM_LOCAL_BUILD_FREE_BYTES,
        }
    }

    pub fn with_minimum_free_bytes(mut self, minimum_free_bytes: u64) -> Self {
        self.minimum_free_bytes = minimum_free_bytes;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildUser {
    pub uid: u32,
    pub gid: u32,
    pub name: String,
}

impl BuildUser {
    pub fn from_uid(uid: u32) -> LocalBuildResult<Self> {
        let passwd = Path::new("/etc/passwd");
        let metadata = fs::symlink_metadata(passwd).map_err(|source| io_error(passwd, source))?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != 0
            || metadata.mode() & 0o022 != 0
            || metadata.len() > 1024 * 1024
        {
            return Err(LocalBuildError::BuildUserUnavailable);
        }
        let bytes = fs::read(passwd).map_err(|source| io_error(passwd, source))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|_| LocalBuildError::BuildUserUnavailable)?;
        let mut selected = None;
        for line in text.lines() {
            let fields: Vec<_> = line.split(':').collect();
            if fields.len() != 7 || fields[2].parse::<u32>().ok() != Some(uid) {
                continue;
            }
            let name = fields[0];
            let gid = fields[3]
                .parse::<u32>()
                .map_err(|_| LocalBuildError::BuildUserUnavailable)?;
            if !safe_name(name) || selected.is_some() {
                return Err(LocalBuildError::BuildUserUnavailable);
            }
            selected = Some(Self {
                uid,
                gid,
                name: name.to_owned(),
            });
        }
        selected.ok_or(LocalBuildError::BuildUserUnavailable)
    }
}

pub fn install_local_build(
    fetcher: &ReleaseFetcher,
    platform: &HostPlatform,
    engine: ContainerEngine,
    user: &BuildUser,
    paths: &LocalBuildPaths,
) -> LocalBuildResult<CachedBundle> {
    install_local_build_with_progress(fetcher, platform, engine, user, paths, |_| {})
}

pub fn install_local_build_with_progress(
    fetcher: &ReleaseFetcher,
    platform: &HostPlatform,
    engine: ContainerEngine,
    user: &BuildUser,
    paths: &LocalBuildPaths,
    mut progress: impl FnMut(LocalBuildProgress),
) -> LocalBuildResult<CachedBundle> {
    install_local_build_with_updates(
        fetcher,
        platform,
        engine,
        user,
        paths,
        &mut progress,
        |_| {},
    )
}

pub fn install_local_build_with_updates(
    fetcher: &ReleaseFetcher,
    platform: &HostPlatform,
    engine: ContainerEngine,
    user: &BuildUser,
    paths: &LocalBuildPaths,
    mut progress: impl FnMut(LocalBuildProgress),
    mut diagnostic: impl FnMut(String),
) -> LocalBuildResult<CachedBundle> {
    let mut executor = OciBuildExecutor::new(engine, user.clone())?;
    install_local_build_from_source(
        fetcher,
        &mut executor,
        fetcher.contract(),
        platform,
        paths,
        &mut progress,
        &mut diagnostic,
    )
}

/// Finish a local build from a plan that was fetched and resolved before a
/// destructive module replacement began.
///
/// Release tags are immutable, so retaining the verified plan removes the
/// most important availability check from the post-delete half of an update:
/// a missing or incompatible source release fails while the old candidate is
/// still intact. The source archive and build outputs are still verified by
/// the normal path below.
pub fn install_local_build_from_verified_plan_with_updates(
    fetcher: &ReleaseFetcher,
    request: VerifiedLocalBuildRequest<'_>,
    mut progress: impl FnMut(LocalBuildProgress),
    mut diagnostic: impl FnMut(String),
) -> LocalBuildResult<CachedBundle> {
    let mut executor = OciBuildExecutor::new(request.engine, request.user.clone())?;
    install_local_build_from_verified_plan(
        fetcher,
        &mut executor,
        LocalBuildInstall {
            contract: fetcher.contract(),
            platform: request.platform,
            paths: request.paths,
            plan: request.plan,
        },
        &mut progress,
        &mut diagnostic,
    )
}

pub struct VerifiedLocalBuildRequest<'a> {
    pub plan: &'a VerifiedLocalBuildPlan,
    pub platform: &'a HostPlatform,
    pub engine: ContainerEngine,
    pub user: &'a BuildUser,
    pub paths: &'a LocalBuildPaths,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalBuildProgress {
    FetchingPlan,
    SelectingTarget,
    CheckingWorkspaceSpace,
    CreatingWorkspace,
    DownloadingSource,
    DownloadingBuilder,
    VerifyingSource,
    PreparingContainer,
    LoadingBuilder,
    DownloadingHeaders,
    CompilingFirst,
    CompilingSecond,
    CleaningContainer,
    ComparingOutputs,
    PublishingCache,
    CleaningWorkspace,
}

trait LocalBuildSource {
    fn fetch_plan(&self) -> Result<VerifiedLocalBuildPlan, FetchError>;
    fn fetch_source(
        &self,
        plan: &VerifiedLocalBuildPlan,
        output_directory: &Path,
    ) -> Result<DownloadedArtifact, FetchError>;

    fn fetch_builder(
        &self,
        plan: &VerifiedLocalBuildPlan,
        builder: &LocalBuildBuilderPlan,
        output_directory: &Path,
    ) -> Result<DownloadedArtifact, FetchError>;
}

impl LocalBuildSource for ReleaseFetcher {
    fn fetch_plan(&self) -> Result<VerifiedLocalBuildPlan, FetchError> {
        self.fetch_verified_local_build_plan()
    }

    fn fetch_source(
        &self,
        plan: &VerifiedLocalBuildPlan,
        output_directory: &Path,
    ) -> Result<DownloadedArtifact, FetchError> {
        self.fetch_local_build_source(plan, output_directory)
    }

    fn fetch_builder(
        &self,
        plan: &VerifiedLocalBuildPlan,
        builder: &LocalBuildBuilderPlan,
        output_directory: &Path,
    ) -> Result<DownloadedArtifact, FetchError> {
        self.fetch_local_build_builder(plan, builder, output_directory)
    }
}

pub trait BuildExecutor {
    fn build_twice(
        &mut self,
        request: &BuildRequest<'_>,
        progress: &mut dyn FnMut(LocalBuildProgress),
        diagnostic: &mut dyn FnMut(String),
    ) -> LocalBuildResult<()>;

    fn purge_identity(&self) -> (u32, u32) {
        (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        )
    }
}

pub struct BuildRequest<'a> {
    pub workspace_root: &'a Path,
    pub source_root: &'a Path,
    pub builder_archive: &'a Path,
    pub headers_root: &'a Path,
    pub output_a: &'a Path,
    pub output_b: &'a Path,
    pub plan: &'a LocalBuildPlan,
    pub target: &'a ResolvedLocalBuildTarget,
}

#[cfg(test)]
fn install_local_build_with(
    source: &impl LocalBuildSource,
    executor: &mut impl BuildExecutor,
    contract: &Contract,
    platform: &HostPlatform,
    paths: &LocalBuildPaths,
) -> LocalBuildResult<CachedBundle> {
    install_local_build_from_source(
        source,
        executor,
        contract,
        platform,
        paths,
        &mut |_| {},
        &mut |_| {},
    )
}

fn install_local_build_from_source(
    source: &impl LocalBuildSource,
    executor: &mut impl BuildExecutor,
    contract: &Contract,
    platform: &HostPlatform,
    paths: &LocalBuildPaths,
    progress: &mut dyn FnMut(LocalBuildProgress),
    diagnostic: &mut dyn FnMut(String),
) -> LocalBuildResult<CachedBundle> {
    progress(LocalBuildProgress::FetchingPlan);
    let plan = source.fetch_plan()?;
    progress(LocalBuildProgress::SelectingTarget);
    install_local_build_from_verified_plan(
        source,
        executor,
        LocalBuildInstall {
            contract,
            platform,
            paths,
            plan: &plan,
        },
        progress,
        diagnostic,
    )
}

struct LocalBuildInstall<'a> {
    contract: &'a Contract,
    platform: &'a HostPlatform,
    paths: &'a LocalBuildPaths,
    plan: &'a VerifiedLocalBuildPlan,
}

fn install_local_build_from_verified_plan(
    source: &impl LocalBuildSource,
    executor: &mut impl BuildExecutor,
    install: LocalBuildInstall<'_>,
    progress: &mut dyn FnMut(LocalBuildProgress),
    diagnostic: &mut dyn FnMut(String),
) -> LocalBuildResult<CachedBundle> {
    let LocalBuildInstall {
        contract,
        platform,
        paths,
        plan,
    } = install;
    let selected = resolve_target(plan, platform)?;
    progress(LocalBuildProgress::CheckingWorkspaceSpace);
    let available = prepare_build_root(&paths.work_root, paths.minimum_free_bytes)?;
    diagnostic(format!(
        "local-build workspace {}: {} available; {} required",
        paths.work_root.display(),
        format_capacity(available),
        format_capacity(paths.minimum_free_bytes),
    ));
    progress(LocalBuildProgress::CreatingWorkspace);
    let workspace = BuildWorkspace::create_prepared(&paths.work_root, executor.purge_identity())?;
    progress(LocalBuildProgress::DownloadingSource);
    source.fetch_source(plan, &workspace.download)?;
    progress(LocalBuildProgress::DownloadingBuilder);
    stage_builder_archive(
        source,
        plan,
        &selected.builder,
        &workspace.builder,
        &paths.builder_cache_root,
        diagnostic,
    )?;
    progress(LocalBuildProgress::VerifyingSource);
    let archive = workspace.download.join(&plan.plan.source.archive.file);
    crate::verify_artifact(
        File::open(&archive).map_err(|source| io_error(&archive, source))?,
        plan.plan.source.archive.size,
        &plan.plan.source.archive.sha256,
    )?;
    let source_root = extract_source_archive(&archive, &workspace.source, &plan.plan)?;
    let actual_context = builder_context_sha256(&source_root)?;
    if actual_context != selected.builder.context_sha256 {
        return Err(LocalBuildError::ManifestPlanMismatch(
            "builder.context_sha256",
        ));
    }
    validate_source_bundle(contract, &source_root)?;
    let builder_archive = prepare_builder_archive(&workspace.builder, &selected.builder)?;
    executor.build_twice(
        &BuildRequest {
            workspace_root: &workspace.root,
            source_root: &source_root,
            builder_archive: &builder_archive,
            headers_root: &workspace.headers,
            output_a: &workspace.output_a,
            output_b: &workspace.output_b,
            plan: &plan.plan,
            target: &selected,
        },
        progress,
        diagnostic,
    )?;
    progress(LocalBuildProgress::ComparingOutputs);
    compare_build_outputs(&workspace.output_a, &workspace.output_b)?;
    let bundle = validated_local_bundle(
        contract,
        &platform.target,
        &plan.plan,
        &selected,
        &workspace.output_a,
    )?;
    progress(LocalBuildProgress::PublishingCache);
    let cached = acquisition::publish_local_build(
        &bundle,
        &workspace.output_a,
        contract,
        &platform.target,
        &paths.acquisition,
    )?;
    progress(LocalBuildProgress::CleaningWorkspace);
    workspace.cleanup()?;
    Ok(cached)
}

fn builder_context_sha256(source_root: &Path) -> LocalBuildResult<String> {
    let context = source_root.join("tools/kernel-builder");
    let mut lines = Vec::new();
    for name in [
        "Containerfile",
        "build-module.sh",
        "fetch-steamos-headers.sh",
        "pacman.conf",
    ] {
        let path = context.join(name);
        let metadata = fs::symlink_metadata(&path).map_err(|source| io_error(&path, source))?;
        if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.nlink() != 1 {
            return Err(LocalBuildError::MissingSourcePath(
                path.display().to_string(),
            ));
        }
        let digest =
            crate::sha256_hex(File::open(&path).map_err(|source| io_error(&path, source))?)
                .map_err(|source| io_error(&path, source))?;
        lines.extend_from_slice(format!("{digest}  {name}\n").as_bytes());
    }
    crate::sha256_hex(Cursor::new(lines))
        .map_err(|source| io_error(Path::new("builder-context"), source))
}

fn stage_builder_archive(
    source: &impl LocalBuildSource,
    plan: &VerifiedLocalBuildPlan,
    builder: &LocalBuildBuilderPlan,
    output_directory: &Path,
    cache_root: &Path,
    diagnostic: &mut dyn FnMut(String),
) -> LocalBuildResult<()> {
    require_private_empty_directory(output_directory)?;
    ensure_builder_cache_root(cache_root)?;
    let cache_entry = cache_root.join(&builder.archive.sha256);
    if fs::symlink_metadata(&cache_entry).is_ok() {
        if validate_builder_cache_entry(&cache_entry, builder)? {
            copy_builder_archive(
                &cache_entry.join(&builder.archive.file),
                &output_directory.join(&builder.archive.file),
                builder,
            )?;
            diagnostic(format!(
                "reusing cached SteamOS builder {}",
                builder.archive.sha256
            ));
            return Ok(());
        }
        remove_partial_builder_cache_entry(&cache_entry, builder)?;
    }

    source.fetch_builder(plan, builder, output_directory)?;
    let downloaded = output_directory.join(&builder.archive.file);
    require_private_file(&downloaded, builder.archive.size)?;
    crate::verify_artifact(
        File::open(&downloaded).map_err(|source| io_error(&downloaded, source))?,
        builder.archive.size,
        &builder.archive.sha256,
    )?;
    publish_builder_cache_entry(cache_root, &cache_entry, &downloaded, builder)?;
    diagnostic(format!(
        "cached SteamOS builder {} for future local builds",
        builder.archive.sha256
    ));
    Ok(())
}

fn ensure_builder_cache_root(path: &Path) -> LocalBuildResult<()> {
    if path.file_name().and_then(|name| name.to_str()) != Some("build-inputs") {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|source| io_error(path, source))?;
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o022 != 0
    {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|source| io_error(path, source))
}

fn builder_cache_receipt(builder: &LocalBuildBuilderPlan) -> BuilderCacheReceipt {
    BuilderCacheReceipt {
        schema: BUILDER_CACHE_SCHEMA,
        kind: "ds5bridge_steamos_builder".into(),
        provider: builder.provider.clone(),
        architecture: builder.architecture.clone(),
        file: builder.archive.file.clone(),
        size: builder.archive.size,
        sha256: builder.archive.sha256.clone(),
        uncompressed_size: builder.archive.uncompressed_size,
        uncompressed_sha256: builder.archive.uncompressed_sha256.clone(),
    }
}

fn validate_builder_cache_entry(
    path: &Path,
    builder: &LocalBuildBuilderPlan,
) -> LocalBuildResult<bool> {
    if path.file_name().and_then(|name| name.to_str()) != Some(builder.archive.sha256.as_str()) {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o7777 != 0o700
    {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    let entries = fs::read_dir(path)
        .map_err(|source| io_error(path, source))?
        .map(|entry| {
            entry
                .map_err(|source| io_error(path, source))
                .and_then(|entry| {
                    entry
                        .file_name()
                        .into_string()
                        .map(|name| (name, entry.path()))
                        .map_err(|_| LocalBuildError::UnsafeDirectory(entry.path()))
                })
        })
        .collect::<LocalBuildResult<Vec<_>>>()?;
    if entries
        .iter()
        .any(|(name, _)| name != "receipt.json" && name.as_str() != builder.archive.file.as_str())
    {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    let receipt_path = path.join("receipt.json");
    if fs::symlink_metadata(&receipt_path).is_err() {
        return if entries.is_empty() {
            Ok(false)
        } else {
            Err(LocalBuildError::UnsafeDirectory(path.to_owned()))
        };
    }
    let receipt_metadata = private_regular_metadata(&receipt_path)?;
    if receipt_metadata.len() == 0 || receipt_metadata.len() > 1024 * 1024 {
        return Err(LocalBuildError::UnsafeArchive(receipt_path));
    }
    let receipt: BuilderCacheReceipt = serde_json::from_slice(
        &fs::read(&receipt_path).map_err(|source| io_error(&receipt_path, source))?,
    )?;
    if receipt != builder_cache_receipt(builder) {
        return Err(LocalBuildError::UnsafeArchive(receipt_path));
    }
    let archive = path.join(&builder.archive.file);
    if fs::symlink_metadata(&archive).is_err() {
        return Ok(false);
    }
    require_private_file(&archive, builder.archive.size)?;
    crate::verify_artifact(
        File::open(&archive).map_err(|source| io_error(&archive, source))?,
        builder.archive.size,
        &builder.archive.sha256,
    )?;
    Ok(true)
}

fn remove_partial_builder_cache_entry(
    path: &Path,
    builder: &LocalBuildBuilderPlan,
) -> LocalBuildResult<()> {
    let names = fs::read_dir(path)
        .map_err(|source| io_error(path, source))?
        .map(|entry| {
            entry
                .map_err(|source| io_error(path, source))
                .and_then(|entry| {
                    entry
                        .file_name()
                        .into_string()
                        .map(|name| (name, entry.path()))
                        .map_err(|_| LocalBuildError::UnsafeDirectory(entry.path()))
                })
        })
        .collect::<LocalBuildResult<Vec<_>>>()?;
    for (name, file) in &names {
        if name != "receipt.json" && name.as_str() != builder.archive.file.as_str() {
            return Err(LocalBuildError::UnsafeDirectory(file.clone()));
        }
        private_regular_metadata(file)?;
    }
    for (_, file) in names {
        fs::remove_file(&file).map_err(|source| io_error(&file, source))?;
    }
    fs::remove_dir(path).map_err(|source| io_error(path, source))
}

fn publish_builder_cache_entry(
    cache_root: &Path,
    entry: &Path,
    source: &Path,
    builder: &LocalBuildBuilderPlan,
) -> LocalBuildResult<()> {
    match DirBuilder::new().mode(0o700).create(entry) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if validate_builder_cache_entry(entry, builder)? {
                return Ok(());
            }
            remove_partial_builder_cache_entry(entry, builder)?;
            DirBuilder::new()
                .mode(0o700)
                .create(entry)
                .map_err(|source| io_error(entry, source))?;
        }
        Err(source) => return Err(io_error(entry, source)),
    }
    let receipt_path = entry.join("receipt.json");
    let mut receipt = serde_json::to_vec_pretty(&builder_cache_receipt(builder))?;
    receipt.push(b'\n');
    let mut receipt_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&receipt_path)
        .map_err(|source| io_error(&receipt_path, source))?;
    receipt_file
        .write_all(&receipt)
        .map_err(|source| io_error(&receipt_path, source))?;
    receipt_file
        .sync_all()
        .map_err(|source| io_error(&receipt_path, source))?;
    copy_builder_archive(source, &entry.join(&builder.archive.file), builder)?;
    File::open(entry)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| io_error(entry, source))?;
    File::open(cache_root)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| io_error(cache_root, source))?;
    Ok(())
}

fn copy_builder_archive(
    source: &Path,
    destination: &Path,
    builder: &LocalBuildBuilderPlan,
) -> LocalBuildResult<()> {
    require_private_file(source, builder.archive.size)?;
    let mut input = File::open(source).map_err(|error| io_error(source, error))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)
        .map_err(|source| io_error(destination, source))?;
    let copied =
        io::copy(&mut input, &mut output).map_err(|source| io_error(destination, source))?;
    if copied != builder.archive.size {
        return Err(LocalBuildError::UnsafeArchive(destination.to_owned()));
    }
    output
        .sync_all()
        .map_err(|source| io_error(destination, source))?;
    crate::verify_artifact(
        File::open(destination).map_err(|source| io_error(destination, source))?,
        builder.archive.size,
        &builder.archive.sha256,
    )?;
    Ok(())
}

fn prepare_builder_archive(
    directory: &Path,
    builder: &LocalBuildBuilderPlan,
) -> LocalBuildResult<PathBuf> {
    let compressed = directory.join(&builder.archive.file);
    require_private_file(&compressed, builder.archive.size)?;
    crate::verify_artifact(
        File::open(&compressed).map_err(|source| io_error(&compressed, source))?,
        builder.archive.size,
        &builder.archive.sha256,
    )?;
    if builder.archive.uncompressed_size == 0
        || builder.archive.uncompressed_size > MAX_BUILDER_UNCOMPRESSED_SIZE
    {
        return Err(LocalBuildError::InvalidPlan(
            "builders.archive.uncompressed_size",
        ));
    }
    let output = directory.join("builder.oci.tar");
    let source = File::open(&compressed).map_err(|source| io_error(&compressed, source))?;
    let decoder =
        zstd::stream::read::Decoder::new(source).map_err(|source| io_error(&compressed, source))?;
    let mut limited = decoder.take(builder.archive.uncompressed_size.saturating_add(1));
    let mut target = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&output)
        .map_err(|source| io_error(&output, source))?;
    let copied = io::copy(&mut limited, &mut target).map_err(|source| io_error(&output, source))?;
    if copied != builder.archive.uncompressed_size {
        return Err(LocalBuildError::UnsafeArchive(output));
    }
    target
        .sync_all()
        .map_err(|source| io_error(&output, source))?;
    crate::verify_artifact(
        File::open(&output).map_err(|source| io_error(&output, source))?,
        builder.archive.uncompressed_size,
        &builder.archive.uncompressed_sha256,
    )?;
    Ok(output)
}

fn validate_source_bundle(contract: &Contract, source_root: &Path) -> LocalBuildResult<()> {
    contract.validate()?;
    let path = source_root.join("kernel/bundle.json");
    let metadata = private_regular_metadata(&path)?;
    if metadata.len() == 0 || metadata.len() > MAX_SOURCE_BUNDLE_SIZE {
        return Err(LocalBuildError::SourceBundleSize {
            actual: metadata.len(),
            limit: MAX_SOURCE_BUNDLE_SIZE,
        });
    }
    let bytes = fs::read(&path).map_err(|source| io_error(&path, source))?;
    let bundle: LocalBuildSourceBundle = serde_json::from_slice(&bytes)?;

    if bundle.schema != LOCAL_BUILD_SOURCE_BUNDLE_SCHEMA {
        return Err(LocalBuildError::SourceBundleSchema(bundle.schema));
    }
    if bundle.implementation_stage > 9 {
        return Err(LocalBuildError::SourceBundleStage(
            bundle.implementation_stage,
        ));
    }
    if bundle.name != contract.bundle.name {
        return Err(crate::Error::BundleName {
            expected: contract.bundle.name.clone(),
            actual: bundle.name,
        }
        .into());
    }
    if bundle.implementation_stage < contract.bundle.minimum_implementation_stage {
        return Err(crate::Error::BundleStage {
            minimum: contract.bundle.minimum_implementation_stage,
            actual: bundle.implementation_stage,
        }
        .into());
    }
    if bundle.descriptor_contract_revision != contract.bundle.descriptor_contract_revision {
        return Err(crate::Error::DescriptorContractRevision {
            expected: contract.bundle.descriptor_contract_revision,
            actual: bundle.descriptor_contract_revision,
        }
        .into());
    }
    if bundle.load_order != contract.bundle.load_order
        || bundle.modules.len() != contract.bundle.modules.len()
        || bundle
            .modules
            .iter()
            .map(|module| module.name.as_str())
            .ne(contract.bundle.load_order.iter().map(String::as_str))
    {
        return Err(crate::Error::LoadOrder.into());
    }

    let mut module_names = BTreeSet::new();
    for module in &bundle.modules {
        crate::require_safe_name("source_bundle.modules.name", &module.name)?;
        crate::require_safe_name("source_bundle.modules.role", &module.role)?;
        if !module_names.insert(module.name.as_str()) {
            return Err(crate::Error::ModuleSet.into());
        }
        let expected = contract
            .bundle
            .modules
            .iter()
            .find(|expected| expected.name == module.name)
            .ok_or(crate::Error::ModuleSet)?;
        if module.role != expected.role {
            return Err(crate::Error::ModuleRole {
                module: module.name.clone(),
                expected: expected.role.clone(),
                actual: module.role.clone(),
            }
            .into());
        }

        let mut dependencies = BTreeSet::new();
        for dependency in &module.required_kernel_dependencies {
            crate::require_safe_name(
                "source_bundle.modules.required_kernel_dependencies",
                dependency,
            )?;
            if !dependencies.insert(dependency.as_str()) {
                return Err(crate::Error::ModuleDependencies(module.name.clone()).into());
            }
        }
        let expected_dependencies: BTreeSet<_> = expected
            .required_kernel_dependencies
            .iter()
            .map(String::as_str)
            .collect();
        if dependencies != expected_dependencies {
            return Err(crate::Error::ModuleDependencies(module.name.clone()).into());
        }
    }

    Ok(())
}

fn compare_build_outputs(a: &Path, b: &Path) -> LocalBuildResult<()> {
    for name in [
        "SHA256SUMS",
        "ds5bridge_gadget.ko",
        "ds5bridge_gadget.ko.zst",
        "ds5bridge_vhci.ko",
        "ds5bridge_vhci.ko.zst",
        "manifest.json",
    ] {
        let a_path = a.join(name);
        let b_path = b.join(name);
        let a_metadata = private_regular_metadata(&a_path)?;
        let b_metadata = private_regular_metadata(&b_path)?;
        if a_metadata.len() != b_metadata.len()
            || crate::sha256_hex(File::open(&a_path).map_err(|source| io_error(&a_path, source))?)
                .map_err(|source| io_error(&a_path, source))?
                != crate::sha256_hex(
                    File::open(&b_path).map_err(|source| io_error(&b_path, source))?,
                )
                .map_err(|source| io_error(&b_path, source))?
        {
            return Err(LocalBuildError::NonReproducible(name.into()));
        }
    }
    Ok(())
}

fn validated_local_bundle(
    contract: &Contract,
    target: &Target,
    plan: &LocalBuildPlan,
    selected: &ResolvedLocalBuildTarget,
    output: &Path,
) -> LocalBuildResult<ValidatedBundle> {
    let manifest_path = output.join("manifest.json");
    let metadata = private_regular_metadata(&manifest_path)?;
    if metadata.len() == 0 || metadata.len() > MAX_MANIFEST_SIZE {
        return Err(LocalBuildError::ManifestPlanMismatch("manifest.size"));
    }
    let bytes = fs::read(&manifest_path).map_err(|source| io_error(&manifest_path, source))?;
    let manifest: ArtifactManifest = serde_json::from_slice(&bytes)?;
    let manifest_sha256 = crate::sha256_hex(Cursor::new(&bytes))
        .map_err(|source| io_error(&manifest_path, source))?;
    validate_manifest_plan(&manifest, plan, selected)?;
    Ok(crate::validate_manifest(
        contract,
        &manifest,
        target,
        ArtifactOrigin::ExplicitLocalBuild,
        &manifest_sha256,
    )?)
}

fn validate_manifest_plan(
    manifest: &ArtifactManifest,
    plan: &LocalBuildPlan,
    selected: &ResolvedLocalBuildTarget,
) -> LocalBuildResult<()> {
    let exact = [
        (manifest.target.id == selected.id, "target.id"),
        (
            manifest.target.architecture == selected.architecture,
            "target.architecture",
        ),
        (
            manifest.target.kernel_release == selected.kernel.release,
            "target.kernel_release",
        ),
        (
            manifest.target.lock_sha256 == selected.lock_sha256,
            "target.lock_sha256",
        ),
        (
            manifest.target.kernel.package == selected.kernel.package,
            "target.kernel.package",
        ),
        (
            manifest.target.kernel.version == selected.kernel.version,
            "target.kernel.version",
        ),
        (
            manifest.target.headers.package == selected.headers.package,
            "target.headers.package",
        ),
        (
            manifest.target.headers.version == selected.headers.version,
            "target.headers.version",
        ),
        (
            selected
                .headers
                .sha256
                .as_ref()
                .is_none_or(|sha256| manifest.target.headers.sha256 == *sha256),
            "target.headers.sha256",
        ),
        (
            manifest.source.revision == plan.source.revision,
            "source.revision",
        ),
        (
            manifest.source.date_epoch == plan.source.date_epoch,
            "source.date_epoch",
        ),
        (!manifest.source.dirty, "source.dirty"),
        (
            manifest.builder.base_image == selected.builder.base_image,
            "builder.base_image",
        ),
        (
            manifest.builder.context_sha256 == selected.builder.context_sha256,
            "builder.context_sha256",
        ),
    ];
    if let Some((_, field)) = exact.into_iter().find(|(matches, _)| !matches) {
        return Err(LocalBuildError::ManifestPlanMismatch(field));
    }
    Ok(())
}

struct BuildWorkspace {
    root: PathBuf,
    download: PathBuf,
    builder: PathBuf,
    headers: PathBuf,
    source: PathBuf,
    output_a: PathBuf,
    output_b: PathBuf,
    active: bool,
}

struct BuildWorkspaceInitialization {
    root: PathBuf,
    active: bool,
}

impl Drop for BuildWorkspaceInitialization {
    fn drop(&mut self) {
        if self.active {
            let _ = require_root_owned_tree(&self.root).and_then(|()| {
                fs::remove_dir_all(&self.root).map_err(|source| io_error(&self.root, source))
            });
        }
    }
}

#[derive(Serialize)]
struct BuildWorkspaceReceipt {
    schema: u32,
    kind: &'static str,
    build_uid: u32,
    build_gid: u32,
}

impl BuildWorkspace {
    #[cfg(test)]
    fn create(work_root: &Path, purge_identity: (u32, u32)) -> LocalBuildResult<Self> {
        prepare_build_root(work_root, 0)?;
        Self::create_prepared(work_root, purge_identity)
    }

    fn create_prepared(work_root: &Path, purge_identity: (u32, u32)) -> LocalBuildResult<Self> {
        for _ in 0..MAX_BUILD_WORKSPACES {
            let sequence = BUILD_WORKSPACE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let root = work_root.join(format!(".build-{}-{sequence}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => {
                    let mut initialization = BuildWorkspaceInitialization {
                        root: root.clone(),
                        active: true,
                    };
                    // The receipt is the ownership proof used by interrupted
                    // build cleanup. Publish it before creating the optional
                    // workspace children so every later partial state remains
                    // safely recognizable.
                    write_workspace_receipt(&root, purge_identity)?;
                    let download = root.join("download");
                    let builder = root.join("builder");
                    let headers = root.join("headers");
                    let source = root.join("source");
                    let output_a = root.join("output-a");
                    let output_b = root.join("output-b");
                    for path in [&download, &builder, &headers, &source, &output_a, &output_b] {
                        DirBuilder::new()
                            .mode(0o700)
                            .create(path)
                            .map_err(|source| io_error(path, source))?;
                    }
                    initialization.active = false;
                    return Ok(Self {
                        root,
                        download,
                        builder,
                        headers,
                        source,
                        output_a,
                        output_b,
                        active: true,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => return Err(io_error(&root, source)),
            }
        }
        Err(LocalBuildError::UnsafeDirectory(work_root.to_owned()))
    }

    fn cleanup(mut self) -> LocalBuildResult<()> {
        require_root_owned_tree(&self.root)?;
        fs::remove_dir_all(&self.root).map_err(|source| io_error(&self.root, source))?;
        prune_empty_build_root(
            self.root
                .parent()
                .ok_or_else(|| LocalBuildError::UnsafeDirectory(self.root.clone()))?,
        )?;
        self.active = false;
        Ok(())
    }
}

fn write_workspace_receipt(root: &Path, purge_identity: (u32, u32)) -> LocalBuildResult<()> {
    let path = root.join("workspace.json");
    let receipt = BuildWorkspaceReceipt {
        schema: 1,
        kind: "ds5bridge_local_build",
        build_uid: purge_identity.0,
        build_gid: purge_identity.1,
    };
    let mut bytes = serde_json::to_vec_pretty(&receipt)?;
    bytes.push(b'\n');
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|source| io_error(&path, source))?;
    file.write_all(&bytes)
        .map_err(|source| io_error(&path, source))?;
    file.sync_all().map_err(|source| io_error(&path, source))
}

impl Drop for BuildWorkspace {
    fn drop(&mut self) {
        // A failed rootless job may leave user-owned container storage. Root
        // never recursively deletes that tree; schema-aware purge performs a
        // separately constrained cleanup. Successful jobs call cleanup only
        // after the executor removed its user-owned private storage.
        if self.active {
            let work_root = self.root.parent().map(Path::to_owned);
            let removed = require_root_owned_tree(&self.root).and_then(|()| {
                fs::remove_dir_all(&self.root).map_err(|source| io_error(&self.root, source))
            });
            if removed.is_ok() {
                if let Some(work_root) = work_root {
                    let _ = prune_empty_build_root(&work_root);
                }
            }
        }
    }
}

pub struct OciBuildExecutor {
    setpriv: PathBuf,
    podman: PathBuf,
    find: PathBuf,
    user: BuildUser,
}

struct OciCompilePass<'a> {
    oci_root: &'a Path,
    headers: &'a SteamOsHeadersReceipt,
    stream_path: &'a Path,
    output_directory: &'a Path,
}

struct UserStorageInitialization {
    root: PathBuf,
    children: Vec<PathBuf>,
    active: bool,
}

impl UserStorageInitialization {
    fn create(
        root: &Path,
        user: &BuildUser,
        mut change_owner: impl FnMut(&Path, u32, u32) -> io::Result<()>,
    ) -> LocalBuildResult<Self> {
        DirBuilder::new()
            .mode(0o700)
            .create(root)
            .map_err(|source| io_error(root, source))?;
        let mut initialization = Self {
            root: root.to_owned(),
            children: Vec::new(),
            active: true,
        };
        // The workspace ancestry is still manager-private here, so assigning
        // the empty root to the desktop user does not make it reachable.  If
        // the daemon is killed after this point, schema-aware cleanup can
        // always treat the user-owned root as opaque; a kill before this
        // chown leaves the one separately accepted manager-owned empty shell.
        change_owner(root, user.uid, user.gid).map_err(|source| io_error(root, source))?;
        for name in ["home", "runtime", "tmp", "storage", "runroot"] {
            let path = root.join(name);
            DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .map_err(|source| io_error(&path, source))?;
            initialization.children.push(path.clone());
            change_owner(&path, user.uid, user.gid).map_err(|source| io_error(&path, source))?;
        }
        Ok(initialization)
    }

    fn commit(mut self) -> PathBuf {
        self.active = false;
        self.root.clone()
    }
}

impl Drop for UserStorageInitialization {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        for path in self.children.iter().rev() {
            let _ = fs::remove_dir(path);
        }
        let _ = fs::remove_dir(&self.root);
    }
}

struct PreparedUserStorage {
    root: PathBuf,
    traversal: Option<BuildTraversalGuard>,
}

impl PreparedUserStorage {
    fn verify(&self) -> LocalBuildResult<()> {
        self.traversal
            .as_ref()
            .ok_or_else(|| LocalBuildError::UnsafeDirectory(self.root.clone()))?
            .verify_exposed()
            .map_err(local_build_traversal_error)
    }

    fn restore(mut self) -> LocalBuildResult<()> {
        self.traversal
            .take()
            .ok_or_else(|| LocalBuildError::UnsafeDirectory(self.root.clone()))?
            .restore()
            .map_err(local_build_traversal_error)
    }
}

impl OciBuildExecutor {
    pub fn new(engine: ContainerEngine, user: BuildUser) -> LocalBuildResult<Self> {
        if engine != ContainerEngine::Podman {
            return Err(LocalBuildError::UnsupportedContainerEngine);
        }
        Ok(Self {
            setpriv: secure_executable("setpriv")?,
            podman: secure_executable("podman")?,
            find: secure_executable("find")?,
            user,
        })
    }

    fn command(&self, oci_root: &Path) -> Command {
        let home = oci_root.join("home");
        let runtime = oci_root.join("runtime");
        let temporary = oci_root.join("tmp");
        let mut command = Command::new(&self.setpriv);
        command
            .env_clear()
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("TMPDIR", &temporary)
            .env("USER", &self.user.name)
            .env("LOGNAME", &self.user.name)
            .env("PATH", "/usr/bin:/bin")
            .arg("--reuid")
            .arg(self.user.uid.to_string())
            .arg("--regid")
            .arg(self.user.gid.to_string())
            .arg("--clear-groups")
            .arg("--")
            .arg(&self.podman)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit());
        rootless_podman::configure_isolated(&mut command, oci_root);
        command
    }

    fn cleanup_command(&self, oci_root: &Path) -> Command {
        let mut command = Command::new(&self.setpriv);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg("--reuid")
            .arg(self.user.uid.to_string())
            .arg("--regid")
            .arg(self.user.gid.to_string())
            .arg("--clear-groups")
            .arg("--")
            .arg(&self.find)
            .arg(oci_root)
            .arg("-xdev")
            .arg("-mindepth")
            .arg("1")
            .arg("-delete")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        command
    }

    fn reset_command(&self, oci_root: &Path) -> Command {
        let mut command = self.command(oci_root);
        command
            .arg("system")
            .arg("reset")
            .arg("--force")
            .stdout(Stdio::null());
        command
    }

    fn load_builder(
        &self,
        request: &BuildRequest<'_>,
        oci_root: &Path,
        diagnostic: &mut dyn FnMut(String),
    ) -> LocalBuildResult<()> {
        let mut command = self.command(oci_root);
        command
            .arg("load")
            .arg("--input")
            .arg(request.builder_archive)
            .stdout(Stdio::piped());
        run_bounded_with_diagnostic(
            &mut command,
            "builder-load",
            BUILD_IMAGE_TIMEOUT,
            diagnostic,
        )
    }

    fn fetch_steamos_headers(
        &self,
        request: &BuildRequest<'_>,
        oci_root: &Path,
        stream_path: &Path,
        diagnostic: &mut dyn FnMut(String),
    ) -> LocalBuildResult<SteamOsHeadersReceipt> {
        let ResolvedHeadersInput::SteamOsArchive { repository_suffix } = &request.target.input
        else {
            return Err(LocalBuildError::UnsupportedProvider);
        };
        let stream = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(stream_path)
            .map_err(|source| io_error(stream_path, source))?;
        let mut command = self.command(oci_root);
        command
            .arg("run")
            .arg("--rm")
            .arg("--read-only")
            .arg("--cap-drop=all")
            .arg("--security-opt=no-new-privileges")
            .arg("--security-opt=label=disable")
            .arg("--pids-limit=1024")
            .arg("--memory=3g")
            .arg("--tmpfs")
            .arg("/tmp:rw,nosuid,nodev,noexec,mode=1777,size=2g")
            .arg("--userns=keep-id")
            .arg("--user")
            .arg(format!("{}:{}", self.user.uid, self.user.gid))
            .arg("--entrypoint")
            .arg("/usr/local/bin/ds5bridge-steamos-headers")
            .arg("--env")
            .arg(format!("REPOSITORY_SUFFIX={repository_suffix}"))
            .arg("--env")
            .arg(format!(
                "HEADERS_PACKAGE={}",
                request.target.headers.package
            ))
            .arg("--env")
            .arg(format!(
                "HEADERS_VERSION={}",
                request.target.headers.version
            ))
            .arg("--env")
            .arg(format!("KERNEL_RELEASE={}", request.target.kernel.release))
            .arg(&request.target.builder.image)
            .stdout(Stdio::from(stream));
        run_bounded_with_diagnostic(
            &mut command,
            "steamos-headers",
            BUILD_IMAGE_TIMEOUT,
            diagnostic,
        )?;
        File::open(stream_path)
            .and_then(|file| file.sync_all())
            .map_err(|source| io_error(stream_path, source))?;
        let receipt = extract_headers_stream(stream_path, request.headers_root, request.target)?;
        make_source_read_only(request.headers_root)?;
        Ok(receipt)
    }

    fn compile_once(
        &self,
        request: &BuildRequest<'_>,
        pass: OciCompilePass<'_>,
        diagnostic: &mut dyn FnMut(String),
    ) -> LocalBuildResult<()> {
        let stream = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(pass.stream_path)
            .map_err(|source| io_error(pass.stream_path, source))?;
        let target = request.target;
        let source_volume = format!("{}:/src:ro", request.source_root.display());
        let mut command = self.command(pass.oci_root);
        command
            .arg("run")
            .arg("--rm")
            .arg("--network=none")
            .arg("--read-only")
            .arg("--cap-drop=all")
            .arg("--security-opt=no-new-privileges")
            .arg("--security-opt=label=disable")
            .arg("--pids-limit=4096")
            .arg("--memory=8g")
            .arg("--tmpfs")
            .arg("/build:rw,nosuid,nodev,mode=1777,size=4g")
            .arg("--tmpfs")
            .arg("/tmp:rw,nosuid,nodev,noexec,mode=1777,size=256m")
            .arg("--userns=keep-id")
            .arg("--user")
            .arg(format!("{}:{}", self.user.uid, self.user.gid))
            .arg("--volume")
            .arg(source_volume)
            .arg("--env")
            .arg(format!("TARGET_ID={}", target.id))
            .arg("--env")
            .arg(format!("KERNEL_RELEASE={}", target.kernel.release))
            .arg("--env")
            .arg(format!("KERNEL_PACKAGE={}", target.kernel.package))
            .arg("--env")
            .arg(format!("KERNEL_VERSION={}", target.kernel.version))
            .arg("--env")
            .arg(format!("HEADERS_PACKAGE={}", target.headers.package))
            .arg("--env")
            .arg(format!("HEADERS_VERSION={}", target.headers.version))
            .arg("--env")
            .arg(format!("HEADERS_SHA256={}", pass.headers.sha256))
            .arg("--env")
            .arg(format!("TARGET_ARCHITECTURE={}", target.architecture))
            .arg("--env")
            .arg(format!("TARGET_SHA256={}", target.lock_sha256))
            .arg("--env")
            .arg(format!("BUILDER_BASE_IMAGE={}", target.builder.base_image))
            .arg("--env")
            .arg(format!(
                "BUILDER_CONTEXT_SHA256={}",
                target.builder.context_sha256
            ))
            .arg("--env")
            .arg(format!("SOURCE_REVISION={}", request.plan.source.revision))
            .arg("--env")
            .arg(format!(
                "SOURCE_DATE_EPOCH={}",
                request.plan.source.date_epoch
            ))
            .arg("--env")
            .arg("SOURCE_DIRTY=false")
            .arg("--env")
            .arg("OUTPUT_ROOT=/build/output")
            .arg("--env")
            .arg("DS5BRIDGE_ARTIFACT_STREAM=true")
            .arg("--env")
            .arg("MODULE_SIGNING=disabled");
        command
            .arg("--volume")
            .arg(format!("{}:/headers:ro", request.headers_root.display()))
            .arg("--env")
            .arg("HEADERS_ARCHIVE=/headers/ds5bridge-steamos-headers.pkg.tar.zst");
        command
            .arg(&request.target.builder.image)
            .stdout(Stdio::from(stream));
        run_bounded_with_diagnostic(&mut command, "offline-compile", COMPILE_TIMEOUT, diagnostic)?;
        File::open(pass.stream_path)
            .and_then(|file| file.sync_all())
            .map_err(|source| io_error(pass.stream_path, source))?;
        extract_artifact_stream(pass.stream_path, pass.output_directory)
    }

    fn prepare_user_storage(
        &self,
        request: &BuildRequest<'_>,
    ) -> LocalBuildResult<PreparedUserStorage> {
        make_source_read_only(request.source_root)?;
        let builder_parent = request
            .builder_archive
            .parent()
            .filter(|parent| parent.parent() == Some(request.workspace_root))
            .ok_or_else(|| LocalBuildError::UnsafeDirectory(request.builder_archive.to_owned()))?;
        make_source_read_only(builder_parent)?;
        let source_parent = request
            .source_root
            .parent()
            .filter(|parent| parent.parent() == Some(request.workspace_root))
            .ok_or_else(|| LocalBuildError::UnsafeDirectory(request.source_root.to_owned()))?;
        let metadata = fs::symlink_metadata(source_parent)
            .map_err(|source| io_error(source_parent, source))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(LocalBuildError::UnsafeDirectory(source_parent.to_owned()));
        }
        fs::set_permissions(source_parent, fs::Permissions::from_mode(0o555))
            .map_err(|source| io_error(source_parent, source))?;
        let owner = rustix::process::geteuid().as_raw();
        let mut traversal = BuildTraversalGuard::open(request.workspace_root, owner)
            .map_err(local_build_traversal_error)?;
        let root = request.workspace_root.join("oci-user");
        let initialization =
            UserStorageInitialization::create(&root, &self.user, |path, uid, gid| {
                std::os::unix::fs::chown(path, Some(uid), Some(gid))
            })?;
        traversal.expose().map_err(local_build_traversal_error)?;
        Ok(PreparedUserStorage {
            root: initialization.commit(),
            traversal: Some(traversal),
        })
    }

    fn cleanup_user_storage(
        &self,
        workspace_root: &Path,
        storage: PreparedUserStorage,
    ) -> LocalBuildResult<()> {
        storage.verify()?;
        let oci_root = storage.root.clone();
        let metadata =
            fs::symlink_metadata(&oci_root).map_err(|source| io_error(&oci_root, source))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != self.user.uid
            || metadata.mode() & 0o077 != 0
            || oci_root.parent() != Some(workspace_root)
        {
            return Err(LocalBuildError::UnsafeDirectory(oci_root));
        }
        let oci_device = metadata.dev();
        let oci_inode = metadata.ino();
        let mut reset = self.reset_command(&oci_root);
        let reset = run_bounded(&mut reset, "builder-reset", Duration::from_secs(120));
        let mut cleanup = self.cleanup_command(&oci_root);
        let removal = reset
            .and_then(|()| run_bounded(&mut cleanup, "builder-cleanup", Duration::from_secs(120)))
            .and_then(|()| {
                let current = fs::symlink_metadata(&oci_root)
                    .map_err(|_| LocalBuildError::UnsafeDirectory(oci_root.clone()))?;
                if !current.is_dir()
                    || current.file_type().is_symlink()
                    || current.dev() != oci_device
                    || current.ino() != oci_inode
                    || current.uid() != self.user.uid
                    || current.gid() != self.user.gid
                    || current.mode() & 0o7777 != 0o700
                    || fs::read_dir(&oci_root)
                        .map_err(|source| io_error(&oci_root, source))?
                        .next()
                        .is_some()
                {
                    return Err(LocalBuildError::UnsafeDirectory(oci_root.clone()));
                }
                fs::remove_dir(&oci_root).map_err(|source| io_error(&oci_root, source))
            });
        let restoration = storage.restore();
        match (removal, restoration) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(error),
            (_, Err(error)) => Err(error),
        }
    }
}

impl BuildExecutor for OciBuildExecutor {
    fn purge_identity(&self) -> (u32, u32) {
        (self.user.uid, self.user.gid)
    }

    fn build_twice(
        &mut self,
        request: &BuildRequest<'_>,
        progress: &mut dyn FnMut(LocalBuildProgress),
        diagnostic: &mut dyn FnMut(String),
    ) -> LocalBuildResult<()> {
        progress(LocalBuildProgress::PreparingContainer);
        let storage = self.prepare_user_storage(request)?;
        let result = (|| {
            progress(LocalBuildProgress::LoadingBuilder);
            self.load_builder(request, &storage.root, diagnostic)?;
            progress(LocalBuildProgress::DownloadingHeaders);
            let headers = self.fetch_steamos_headers(
                request,
                &storage.root,
                &request.workspace_root.join("headers.tar"),
                diagnostic,
            )?;
            progress(LocalBuildProgress::CompilingFirst);
            self.compile_once(
                request,
                OciCompilePass {
                    oci_root: &storage.root,
                    headers: &headers,
                    stream_path: &request.workspace_root.join("artifact-a.tar"),
                    output_directory: request.output_a,
                },
                diagnostic,
            )?;
            progress(LocalBuildProgress::CompilingSecond);
            self.compile_once(
                request,
                OciCompilePass {
                    oci_root: &storage.root,
                    headers: &headers,
                    stream_path: &request.workspace_root.join("artifact-b.tar"),
                    output_directory: request.output_b,
                },
                diagnostic,
            )
        })();
        progress(LocalBuildProgress::CleaningContainer);
        let cleanup = self.cleanup_user_storage(request.workspace_root, storage);
        match (result, cleanup) {
            (Err(error), Err(cleanup_error)) => {
                diagnostic(format!(
                    "local-build cleanup also failed after the build error: {cleanup_error}"
                ));
                Err(error)
            }
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}

fn run_bounded(
    command: &mut Command,
    phase: &'static str,
    timeout: Duration,
) -> LocalBuildResult<()> {
    let mut ignore_diagnostic = |_| {};
    run_bounded_with_diagnostic(command, phase, timeout, &mut ignore_diagnostic)
}

fn run_bounded_with_diagnostic(
    command: &mut Command,
    phase: &'static str,
    timeout: Duration,
    on_diagnostic: &mut dyn FnMut(String),
) -> LocalBuildResult<()> {
    command.process_group(0).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|source| io_error(command.get_program().as_ref(), source))?;
    let mut readers: Vec<Box<dyn Read + Send>> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(Box::new(stdout));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(Box::new(stderr));
    }
    let mut diagnostic = capture_command_diagnostics(readers);
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(capture) = diagnostic.as_mut() {
            capture.publish_if_changed(phase, on_diagnostic);
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|source| io_error(command.get_program().as_ref(), source))?
        {
            let detail = diagnostic
                .take()
                .and_then(|capture| capture.finish(phase, on_diagnostic));
            return if status.success() {
                Ok(())
            } else {
                Err(LocalBuildError::CommandFailed {
                    phase,
                    status,
                    detail: detail.unwrap_or_else(missing_command_diagnostic),
                })
            };
        }
        if Instant::now() >= deadline {
            terminate_process_group(&mut child);
            let detail = diagnostic
                .take()
                .and_then(|capture| capture.finish(phase, on_diagnostic));
            return Err(LocalBuildError::CommandTimeout {
                phase,
                detail: detail.unwrap_or_else(missing_command_diagnostic),
            });
        }
        thread::sleep(PROCESS_POLL_INTERVAL);
    }
}

#[derive(Default)]
struct CommandDiagnosticState {
    tail: VecDeque<u8>,
    generation: u64,
}

impl CommandDiagnosticState {
    fn append(&mut self, bytes: &[u8]) {
        self.tail.extend(bytes);
        let excess = self.tail.len().saturating_sub(MAX_COMMAND_DIAGNOSTIC);
        if excess > 0 {
            self.tail.drain(..excess);
        }
        self.generation = self.generation.wrapping_add(1);
    }
}

struct CommandDiagnosticCapture {
    state: Arc<Mutex<CommandDiagnosticState>>,
    finished: Receiver<()>,
    readers: usize,
    published_generation: u64,
}

impl CommandDiagnosticCapture {
    fn snapshot(&self) -> (u64, Option<String>) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = state.generation;
        let bytes = state.tail.iter().copied().collect::<Vec<_>>();
        drop(state);
        let detail = sanitize_command_diagnostic(&bytes);
        (generation, (!detail.is_empty()).then_some(detail))
    }

    fn publish_if_changed(&mut self, phase: &'static str, on_diagnostic: &mut dyn FnMut(String)) {
        let (generation, detail) = self.snapshot();
        if generation == self.published_generation {
            return;
        }
        self.published_generation = generation;
        if let Some(detail) = detail {
            on_diagnostic(format!("{phase}:\n{detail}"));
        }
    }

    fn finish(
        mut self,
        phase: &'static str,
        on_diagnostic: &mut dyn FnMut(String),
    ) -> Option<String> {
        let deadline = Instant::now() + DIAGNOSTIC_DRAIN_TIMEOUT;
        for _ in 0..self.readers {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || self.finished.recv_timeout(remaining).is_err() {
                break;
            }
        }
        self.publish_if_changed(phase, on_diagnostic);
        self.snapshot().1
    }
}

fn capture_command_diagnostics(
    readers: Vec<Box<dyn Read + Send>>,
) -> Option<CommandDiagnosticCapture> {
    if readers.is_empty() {
        return None;
    }
    let reader_count = readers.len();
    let state = Arc::new(Mutex::new(CommandDiagnosticState::default()));
    let (sender, receiver) = mpsc::sync_channel(reader_count);
    for mut reader in readers {
        let state = Arc::clone(&state);
        let sender = sender.clone();
        thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            let mut journal = io::stderr();
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        let bytes = &buffer[..count];
                        let _ = journal.write_all(bytes);
                        state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .append(bytes);
                    }
                    Err(error) => {
                        let message = format!("\ncould not read command diagnostics: {error}\n");
                        state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .append(message.as_bytes());
                        break;
                    }
                }
            }
            let _ = journal.flush();
            let _ = sender.send(());
        });
    }
    drop(sender);
    Some(CommandDiagnosticCapture {
        state,
        finished: receiver,
        readers: reader_count,
        published_generation: 0,
    })
}

fn missing_command_diagnostic() -> String {
    "no bounded command diagnostics were available".into()
}

fn sanitize_command_diagnostic(bytes: &[u8]) -> String {
    let value = String::from_utf8_lossy(bytes);
    let safe: String = value
        .chars()
        .filter_map(|character| match character {
            '\n' | '\t' => Some(character),
            '\r' => Some('\n'),
            character if character.is_control() => None,
            character => Some(character),
        })
        .collect();
    let safe = safe.trim();
    if safe.len() <= MAX_COMMAND_DIAGNOSTIC {
        return safe.to_owned();
    }
    let mut start = safe.len() - MAX_COMMAND_DIAGNOSTIC;
    while !safe.is_char_boundary(start) {
        start += 1;
    }
    safe[start..].to_owned()
}

fn terminate_process_group(child: &mut Child) {
    let group = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    if let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::TERM);
    }
    let deadline = Instant::now() + PROCESS_TERMINATION_GRACE;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => thread::sleep(PROCESS_POLL_INTERVAL),
            Err(_) => break,
        }
    }
    if let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn secure_executable(name: &str) -> LocalBuildResult<PathBuf> {
    for directory in ["/usr/bin", "/usr/local/bin", "/bin"] {
        let path = Path::new(directory).join(name);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == 0
            && metadata.mode() & 0o022 == 0
            && metadata.mode() & 0o111 != 0
        {
            return Ok(path);
        }
        return Err(LocalBuildError::UnsafeExecutable(path));
    }
    Err(LocalBuildError::UnsafeExecutable(PathBuf::from(name)))
}

fn make_source_read_only(path: &Path) -> LocalBuildResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.file_type().is_symlink() {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    if metadata.is_file() {
        if metadata.nlink() != 1 {
            return Err(LocalBuildError::UnsafeArchive(path.to_owned()));
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o444))
            .map_err(|source| io_error(path, source))?;
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    for entry in fs::read_dir(path).map_err(|source| io_error(path, source))? {
        let entry = entry.map_err(|source| io_error(path, source))?;
        make_source_read_only(&entry.path())?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o555))
        .map_err(|source| io_error(path, source))
}

fn prepare_build_root(path: &Path, minimum_free_bytes: u64) -> LocalBuildResult<u64> {
    ensure_private_directory(path)?;
    let statistics = rustix::fs::statvfs(path).map_err(|source| io_error(path, source.into()))?;
    let fragment_size = if statistics.f_frsize == 0 {
        statistics.f_bsize
    } else {
        statistics.f_frsize
    };
    let available = statistics.f_bavail.saturating_mul(fragment_size);
    if available < minimum_free_bytes {
        let _ = prune_empty_build_root(path);
        return Err(LocalBuildError::InsufficientSpace {
            path: path.to_owned(),
            required: minimum_free_bytes,
            available,
        });
    }
    Ok(available)
}

fn format_capacity(bytes: u64) -> String {
    const GIB: f64 = (1024_u64 * 1024 * 1024) as f64;
    format!("{:.2} GiB", bytes as f64 / GIB)
}

fn prune_empty_build_root(path: &Path) -> LocalBuildResult<()> {
    match fs::remove_dir(path) {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            return Ok(())
        }
        Err(source) => return Err(io_error(path, source)),
    }
    let parent = path
        .parent()
        .ok_or_else(|| LocalBuildError::UnsafeDirectory(path.to_owned()))?;
    if path.file_name().and_then(|value| value.to_str()) == Some("kernel-builds")
        && parent.file_name().and_then(|value| value.to_str()) == Some("ds5bridge")
    {
        match fs::remove_dir(parent) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(source) => return Err(io_error(parent, source)),
        }
    }
    Ok(())
}

fn ensure_private_directory(path: &Path) -> LocalBuildResult<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|source| io_error(path, source))?;
    normalize_build_root(path, rustix::process::geteuid().as_raw())
        .map_err(local_build_traversal_error)?;
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    Ok(())
}

fn private_regular_metadata(path: &Path) -> LocalBuildResult<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(LocalBuildError::UnsafeArchive(path.to_owned()));
    }
    Ok(metadata)
}

fn require_root_owned_tree(path: &Path) -> LocalBuildResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.file_type().is_symlink()
        || metadata.mode() & 0o022 != 0
    {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    if metadata.is_file() {
        return (metadata.nlink() == 1)
            .then_some(())
            .ok_or_else(|| LocalBuildError::UnsafeArchive(path.to_owned()));
    }
    if !metadata.is_dir() {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    for entry in fs::read_dir(path).map_err(|source| io_error(path, source))? {
        let entry = entry.map_err(|source| io_error(path, source))?;
        require_root_owned_tree(&entry.path())?;
    }
    Ok(())
}

pub fn parse_verified_plan(
    contract: &Contract,
    payload: &[u8],
    encoded_signature: &str,
) -> LocalBuildResult<VerifiedLocalBuildPlan> {
    if payload.len() as u64 > MAX_LOCAL_BUILD_PLAN_SIZE {
        return Err(LocalBuildError::InvalidPlan("size"));
    }
    let key =
        crate::verify_metadata_signature(contract, payload, encoded_signature)?.map(str::to_owned);
    let plan: LocalBuildPlan = serde_json::from_slice(payload)?;
    validate_plan(contract, &plan)?;
    Ok(VerifiedLocalBuildPlan {
        plan,
        sha256: crate::sha256_hex(Cursor::new(payload))
            .map_err(|source| io_error(Path::new("local-build-plan"), source))?,
        signing_key_id: key,
    })
}

pub fn validate_plan(contract: &Contract, plan: &LocalBuildPlan) -> LocalBuildResult<()> {
    contract.validate()?;
    if plan.schema != LOCAL_BUILD_PLAN_SCHEMA {
        return Err(LocalBuildError::PlanSchema(plan.schema));
    }
    if plan.repository != contract.release.repository {
        return Err(LocalBuildError::InvalidPlan("repository"));
    }
    if plan.release_tag != contract.local_build.release_tag {
        return Err(LocalBuildError::InvalidPlan("release_tag"));
    }
    if !lower_hex(&plan.source.revision, 40) || plan.source.date_epoch == 0 {
        return Err(LocalBuildError::InvalidPlan("source"));
    }
    if plan.source.archive.file != contract.local_build.source_asset
        || plan.source.archive.format != "tar.zst"
        || plan.source.archive.root != "ds5bridge-kernel"
        || plan.source.archive.size == 0
        || plan.source.archive.size > MAX_SOURCE_ARCHIVE_SIZE
        || !lower_hex(&plan.source.archive.sha256, 64)
    {
        return Err(LocalBuildError::InvalidPlan("source.archive"));
    }
    if plan.builders.is_empty() {
        return Err(LocalBuildError::InvalidPlan("builders"));
    }
    let mut builders = BTreeSet::new();
    for builder in &plan.builders {
        validate_builder(builder)?;
        if !builders.insert((builder.provider.as_str(), builder.architecture.as_str())) {
            return Err(LocalBuildError::DuplicateBuilder(format!(
                "{}-{}",
                builder.provider, builder.architecture
            )));
        }
    }
    Ok(())
}

pub fn resolve_target(
    verified: &VerifiedLocalBuildPlan,
    platform: &HostPlatform,
) -> LocalBuildResult<ResolvedLocalBuildTarget> {
    if platform.provider != Provider::SteamOs {
        return Err(LocalBuildError::UnsupportedProvider);
    }
    let builder = verified
        .plan
        .builders
        .iter()
        .find(|builder| {
            builder.provider == "steamos" && builder.architecture == platform.target.architecture
        })
        .cloned()
        .ok_or_else(|| LocalBuildError::NoBuilder(platform.target.architecture.clone()))?;
    let release = platform.target.kernel_release.clone();
    let (kernel, headers, input) = match &platform.build.headers {
        HeadersSource::ProviderArchive {
            package,
            version,
            repository_suffix,
        } if platform.provider == Provider::SteamOs => {
            let kernel_package = package
                .strip_suffix("-headers")
                .filter(|value| safe_name(value))
                .ok_or(LocalBuildError::InvalidPlan("host.headers.package"))?;
            if !safe_name(package)
                || !safe_value(version, 256)
                || !safe_repository_suffix(repository_suffix)
            {
                return Err(LocalBuildError::InvalidPlan("host.headers"));
            }
            (
                ResolvedLocalBuildKernel {
                    package: kernel_package.to_owned(),
                    version: version.clone(),
                    release,
                },
                ResolvedLocalBuildHeaders {
                    package: package.clone(),
                    version: version.clone(),
                    sha256: None,
                },
                ResolvedHeadersInput::SteamOsArchive {
                    repository_suffix: repository_suffix.clone(),
                },
            )
        }
        HeadersSource::Installed { path } => {
            let path = validate_installed_headers(Path::new(path), &release)?;
            let sha256 = installed_headers_sha256(&path, &release)?;
            (
                ResolvedLocalBuildKernel {
                    package: "running-kernel".into(),
                    version: release.clone(),
                    release: release.clone(),
                },
                ResolvedLocalBuildHeaders {
                    package: "installed-headers".into(),
                    version: release,
                    sha256: Some(sha256),
                },
                ResolvedHeadersInput::Installed { path },
            )
        }
        HeadersSource::Missing | HeadersSource::ProviderArchive { .. } => {
            return Err(LocalBuildError::HeadersUnavailable);
        }
    };
    let lock_sha256 = resolved_target_sha256(
        &verified.plan.source,
        &platform.target.architecture,
        &kernel,
        &headers,
        &input,
        &builder,
    )?;
    Ok(ResolvedLocalBuildTarget {
        id: format!(
            "local-{}-{}",
            platform.target.architecture,
            &lock_sha256[..16]
        ),
        architecture: platform.target.architecture.clone(),
        lock_sha256,
        kernel,
        headers,
        input,
        builder,
    })
}

fn validate_builder(builder: &LocalBuildBuilderPlan) -> LocalBuildResult<()> {
    if builder.provider != "steamos"
        || builder.architecture != "x86_64"
        || builder.release_tag.len() > 256
        || !safe_name(&builder.release_tag)
        || !builder
            .release_tag
            .starts_with("kernel-local-build-builder-")
        || builder.archive.file != "ds5bridge-steamos-builder-x86_64.oci.tar.zst"
        || builder.archive.format != "oci-archive.zst"
        || builder.archive.size == 0
        || builder.archive.size > MAX_BUILDER_ARCHIVE_SIZE
        || !lower_hex(&builder.archive.sha256, 64)
        || builder.archive.uncompressed_size == 0
        || builder.archive.uncompressed_size > MAX_BUILDER_UNCOMPRESSED_SIZE
        || !lower_hex(&builder.archive.uncompressed_sha256, 64)
        || !lower_hex(&builder.holo_keyring_sha256, 64)
        || !lower_hex(&builder.context_sha256, 64)
    {
        return Err(LocalBuildError::InvalidPlan("builders"));
    }
    validate_builder_image(&builder.base_image)?;
    validate_runtime_builder_image(&builder.image, &builder.context_sha256)?;
    validate_keyring_url(&builder.holo_keyring_url)?;
    Ok(())
}

fn validate_installed_headers(path: &Path, kernel_release: &str) -> LocalBuildResult<PathBuf> {
    let canonical =
        fs::canonicalize(path).map_err(|_| LocalBuildError::UnsafeHeadersPath(path.to_owned()))?;
    let metadata =
        fs::symlink_metadata(&canonical).map_err(|source| io_error(&canonical, source))?;
    let manager_uid = rustix::process::geteuid().as_raw();
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != manager_uid
        || metadata.mode() & 0o022 != 0
        || !runtime_headers_path_allowed(&canonical, kernel_release)
    {
        return Err(LocalBuildError::UnsafeHeadersPath(canonical));
    }
    let (mount_root, _) = installed_headers_mount(&canonical)?;
    validate_installed_headers_tree(&canonical, &mount_root, manager_uid)?;
    Ok(canonical)
}

fn validate_installed_headers_tree(
    path: &Path,
    mount_root: &Path,
    trusted_uid: u32,
) -> LocalBuildResult<()> {
    let canonical_mount = fs::canonicalize(mount_root)
        .map_err(|_| LocalBuildError::UnsafeHeadersPath(mount_root.to_owned()))?;
    if !path.starts_with(&canonical_mount) {
        return Err(LocalBuildError::UnsafeHeadersPath(path.to_owned()));
    }
    validate_headers_ancestor_chain(path, &canonical_mount, trusted_uid)?;

    let mut pending = vec![path.to_owned()];
    let mut visited = BTreeSet::new();
    let mut entries = 0usize;
    while let Some(current) = pending.pop() {
        entries = entries.saturating_add(1);
        if entries > MAX_INSTALLED_HEADERS_ENTRIES {
            return Err(LocalBuildError::HeadersTreeTooLarge {
                path: path.to_owned(),
                limit: MAX_INSTALLED_HEADERS_ENTRIES,
            });
        }
        let metadata =
            fs::symlink_metadata(&current).map_err(|source| io_error(&current, source))?;
        if metadata.uid() != trusted_uid {
            return Err(LocalBuildError::UnsafeHeadersPath(current));
        }
        if !visited.insert((metadata.dev(), metadata.ino())) {
            continue;
        }
        if metadata.file_type().is_symlink() {
            let target = fs::canonicalize(&current)
                .map_err(|_| LocalBuildError::UnsafeHeadersPath(current.clone()))?;
            if !target.starts_with(&canonical_mount) {
                return Err(LocalBuildError::UnsafeHeadersPath(current));
            }
            validate_headers_ancestor_chain(&target, &canonical_mount, trusted_uid)?;
            pending.push(target);
        } else if metadata.is_dir() {
            if metadata.mode() & 0o022 != 0 || metadata.mode() & 0o005 != 0o005 {
                return Err(LocalBuildError::UnsafeHeadersPath(current));
            }
            for entry in fs::read_dir(&current).map_err(|source| io_error(&current, source))? {
                pending.push(entry.map_err(|source| io_error(&current, source))?.path());
            }
        } else if metadata.is_file() {
            if metadata.mode() & 0o022 != 0 || metadata.mode() & 0o004 == 0 {
                return Err(LocalBuildError::UnsafeHeadersPath(current));
            }
        } else {
            return Err(LocalBuildError::UnsafeHeadersPath(current));
        }
    }
    Ok(())
}

fn validate_headers_ancestor_chain(
    path: &Path,
    mount_root: &Path,
    trusted_uid: u32,
) -> LocalBuildResult<()> {
    let mut current = path.parent();
    let mut reached_mount = path == mount_root;
    while let Some(directory) = current {
        if !directory.starts_with(mount_root) {
            break;
        }
        let metadata =
            fs::symlink_metadata(directory).map_err(|source| io_error(directory, source))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != trusted_uid
            || metadata.mode() & 0o022 != 0
            || metadata.mode() & 0o005 != 0o005
        {
            return Err(LocalBuildError::UnsafeHeadersPath(directory.to_owned()));
        }
        if directory == mount_root {
            reached_mount = true;
            break;
        }
        current = directory.parent();
    }
    reached_mount
        .then_some(())
        .ok_or_else(|| LocalBuildError::UnsafeHeadersPath(path.to_owned()))
}

fn runtime_headers_path_allowed(path: &Path, kernel_release: &str) -> bool {
    path.starts_with("/usr/src")
        || path.starts_with(Path::new("/usr/lib/modules").join(kernel_release))
        || path.starts_with(Path::new("/lib/modules").join(kernel_release))
}

fn installed_headers_mount(path: &Path) -> LocalBuildResult<(PathBuf, PathBuf)> {
    if path.starts_with("/usr/src") {
        Ok((PathBuf::from("/usr/src"), PathBuf::from("/usr/src")))
    } else if path.starts_with("/usr/lib/modules") {
        Ok((
            PathBuf::from("/usr/lib/modules"),
            PathBuf::from("/usr/lib/modules"),
        ))
    } else if path.starts_with("/lib/modules") {
        Ok((PathBuf::from("/lib/modules"), PathBuf::from("/lib/modules")))
    } else {
        Err(LocalBuildError::UnsafeHeadersPath(path.to_owned()))
    }
}

fn installed_headers_sha256(path: &Path, kernel_release: &str) -> LocalBuildResult<String> {
    const IDENTITY_FILES: [&str; 5] = [
        ".config",
        "Module.symvers",
        "include/config/kernel.release",
        "include/generated/utsrelease.h",
        "include/generated/autoconf.h",
    ];
    const MAX_IDENTITY_FILE: u64 = 64 * 1024 * 1024;

    let manager_uid = rustix::process::geteuid().as_raw();
    let mut identity = Vec::new();
    let mut release_matches = false;
    for relative in IDENTITY_FILES {
        let candidate = path.join(relative);
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            continue;
        };
        if !runtime_headers_path_allowed(&canonical, kernel_release) {
            return Err(LocalBuildError::UnsafeHeadersPath(canonical));
        }
        let metadata =
            fs::symlink_metadata(&canonical).map_err(|source| io_error(&canonical, source))?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != manager_uid
            || metadata.mode() & 0o022 != 0
            || metadata.len() == 0
            || metadata.len() > MAX_IDENTITY_FILE
        {
            return Err(LocalBuildError::UnsafeHeadersPath(canonical));
        }
        if relative == "include/config/kernel.release" {
            let value =
                fs::read_to_string(&canonical).map_err(|source| io_error(&canonical, source))?;
            release_matches = value.trim() == kernel_release;
        } else if relative == "include/generated/utsrelease.h" && !release_matches {
            let value =
                fs::read_to_string(&canonical).map_err(|source| io_error(&canonical, source))?;
            release_matches = value.contains(&format!("\"{kernel_release}\""));
        }
        let digest = crate::sha256_hex(
            File::open(&canonical).map_err(|source| io_error(&canonical, source))?,
        )
        .map_err(|source| io_error(&canonical, source))?;
        identity.extend_from_slice(format!("{digest}  {relative}\n").as_bytes());
    }
    if !release_matches || identity.is_empty() {
        return Err(LocalBuildError::UnsafeHeadersPath(path.to_owned()));
    }
    crate::sha256_hex(Cursor::new(identity))
        .map_err(|source| io_error(Path::new("installed-headers-identity"), source))
}

fn resolved_target_sha256(
    source: &LocalBuildSourcePlan,
    architecture: &str,
    kernel: &ResolvedLocalBuildKernel,
    headers: &ResolvedLocalBuildHeaders,
    input: &ResolvedHeadersInput,
    builder: &LocalBuildBuilderPlan,
) -> LocalBuildResult<String> {
    let (input_kind, input_value) = match input {
        ResolvedHeadersInput::SteamOsArchive { repository_suffix } => {
            ("steamos_archive", repository_suffix.as_str())
        }
        ResolvedHeadersInput::Installed { path } => (
            "installed",
            path.to_str()
                .ok_or_else(|| LocalBuildError::UnsafeHeadersPath(path.clone()))?,
        ),
    };
    let mut values = BTreeSet::new();
    for (name, value) in [
        ("source_revision", source.revision.as_str()),
        ("architecture", architecture),
        ("kernel_package", kernel.package.as_str()),
        ("kernel_version", kernel.version.as_str()),
        ("kernel_release", kernel.release.as_str()),
        ("headers_package", headers.package.as_str()),
        ("headers_version", headers.version.as_str()),
        (
            "headers_sha256",
            headers.sha256.as_deref().unwrap_or("dynamic"),
        ),
        ("input_kind", input_kind),
        ("input_value", input_value),
        ("builder_provider", builder.provider.as_str()),
        ("builder_release", builder.release_tag.as_str()),
        ("builder_image", builder.image.as_str()),
        ("builder_archive", builder.archive.sha256.as_str()),
        ("base_image", builder.base_image.as_str()),
        ("builder_context", builder.context_sha256.as_str()),
    ] {
        values.insert(format!("{name}\0{value}\n"));
    }
    crate::sha256_hex(Cursor::new(values.into_iter().collect::<String>()))
        .map_err(|source| io_error(Path::new("resolved-build-target"), source))
}

fn validate_builder_image(value: &str) -> LocalBuildResult<()> {
    let Some((name, digest)) = value.rsplit_once("@sha256:") else {
        return Err(LocalBuildError::InvalidPlan("builders.base_image"));
    };
    if name.is_empty()
        || name.len() > 1024
        || name.chars().any(char::is_whitespace)
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"./:_+-".contains(&byte))
        || !lower_hex(digest, 64)
    {
        return Err(LocalBuildError::InvalidPlan("targets.builder.base_image"));
    }
    Ok(())
}

fn validate_runtime_builder_image(value: &str, context_sha256: &str) -> LocalBuildResult<()> {
    let expected = format!(
        "localhost/ds5bridge-steamos-builder:{}",
        &context_sha256[..16]
    );
    if value != expected {
        return Err(LocalBuildError::InvalidPlan("builders.image"));
    }
    Ok(())
}

fn validate_keyring_url(value: &str) -> LocalBuildResult<()> {
    let url = url::Url::parse(value)
        .map_err(|_| LocalBuildError::InvalidPlan("builders.holo_keyring_url"))?;
    if url.scheme() != "https"
        || url.host_str() != Some("steamdeck-packages.steamos.cloud")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(LocalBuildError::InvalidPlan("builders.holo_keyring_url"));
    }
    Ok(())
}

fn safe_repository_suffix(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub fn extract_source_archive(
    archive_path: &Path,
    output_directory: &Path,
    plan: &LocalBuildPlan,
) -> LocalBuildResult<PathBuf> {
    require_private_file(archive_path, plan.source.archive.size)?;
    require_private_empty_directory(output_directory)?;
    let file = File::open(archive_path).map_err(|source| io_error(archive_path, source))?;
    let decoder =
        zstd::stream::read::Decoder::new(file).map_err(|source| io_error(archive_path, source))?;
    let policy = TarPolicy::source(&plan.source.archive.root, &plan.source.revision);
    extract_tar(decoder, output_directory, &policy)?;
    let source_root = output_directory.join(&plan.source.archive.root);
    for relative in [
        "kernel/bundle.json",
        "tools/kernel-builder/Containerfile",
        "tools/kernel-builder/build-module.sh",
        "tools/kernel-builder/fetch-steamos-headers.sh",
        "tools/kernel-builder/pacman.conf",
    ] {
        let path = source_root.join(relative);
        if !path.is_file() || path.is_symlink() {
            return Err(LocalBuildError::MissingSourcePath(relative.into()));
        }
    }
    Ok(source_root)
}

pub(crate) fn extract_artifact_stream(
    archive_path: &Path,
    output_directory: &Path,
) -> LocalBuildResult<()> {
    require_private_file_at_most(archive_path, MAX_SOURCE_ARCHIVE_SIZE)?;
    require_private_empty_directory(output_directory)?;
    let file = File::open(archive_path).map_err(|source| io_error(archive_path, source))?;
    extract_tar(file, output_directory, &TarPolicy::artifacts())
}

fn extract_headers_stream(
    archive_path: &Path,
    output_directory: &Path,
    target: &ResolvedLocalBuildTarget,
) -> LocalBuildResult<SteamOsHeadersReceipt> {
    require_private_file_at_most(archive_path, MAX_HEADERS_STREAM_SIZE)?;
    require_private_empty_directory(output_directory)?;
    let file = File::open(archive_path).map_err(|source| io_error(archive_path, source))?;
    extract_tar(file, output_directory, &TarPolicy::headers())?;
    let receipt_path = output_directory.join("headers.json");
    let receipt_bytes =
        fs::read(&receipt_path).map_err(|source| io_error(&receipt_path, source))?;
    if receipt_bytes.is_empty() || receipt_bytes.len() as u64 > 1024 * 1024 {
        return Err(LocalBuildError::UnsafeArchive(receipt_path));
    }
    let receipt: SteamOsHeadersReceipt = serde_json::from_slice(&receipt_bytes)?;
    if receipt.schema != 1
        || receipt.package != target.headers.package
        || receipt.version != target.headers.version
        || receipt.kernel_release != target.kernel.release
        || receipt.archive != "ds5bridge-steamos-headers.pkg.tar.zst"
        || receipt.size == 0
        || receipt.size > MAX_HEADERS_ARCHIVE_SIZE
        || !lower_hex(&receipt.sha256, 64)
    {
        return Err(LocalBuildError::InvalidPlan("steamos_headers_receipt"));
    }
    let headers_archive = output_directory.join(&receipt.archive);
    crate::verify_artifact(
        File::open(&headers_archive).map_err(|source| io_error(&headers_archive, source))?,
        receipt.size,
        &receipt.sha256,
    )?;
    Ok(receipt)
}

struct TarPolicy<'a> {
    root: Option<&'a str>,
    pax_revision: Option<&'a str>,
    allowed_files: Option<BTreeSet<&'static str>>,
    max_entries: usize,
    max_entry_size: u64,
    max_total_size: u64,
}

impl<'a> TarPolicy<'a> {
    fn source(root: &'a str, revision: &'a str) -> Self {
        Self {
            root: Some(root),
            pax_revision: Some(revision),
            allowed_files: None,
            max_entries: MAX_SOURCE_ENTRIES,
            max_entry_size: MAX_SOURCE_ENTRY_SIZE,
            max_total_size: MAX_SOURCE_UNPACKED_SIZE,
        }
    }

    fn artifacts() -> Self {
        Self {
            root: None,
            pax_revision: None,
            allowed_files: Some(BTreeSet::from([
                "SHA256SUMS",
                "ds5bridge_gadget.ko",
                "ds5bridge_gadget.ko.zst",
                "ds5bridge_vhci.ko",
                "ds5bridge_vhci.ko.zst",
                "manifest.json",
            ])),
            max_entries: 6,
            max_entry_size: MAX_SOURCE_ENTRY_SIZE,
            max_total_size: MAX_SOURCE_UNPACKED_SIZE,
        }
    }

    fn headers() -> Self {
        Self {
            root: None,
            pax_revision: None,
            allowed_files: Some(BTreeSet::from([
                "ds5bridge-steamos-headers.pkg.tar.zst",
                "headers.json",
            ])),
            max_entries: 2,
            max_entry_size: MAX_HEADERS_ARCHIVE_SIZE,
            max_total_size: MAX_HEADERS_STREAM_SIZE,
        }
    }
}

fn extract_tar(
    mut reader: impl Read,
    output_directory: &Path,
    policy: &TarPolicy<'_>,
) -> LocalBuildResult<()> {
    let mut entries = 0usize;
    let mut total = 0u64;
    let mut seen_files = BTreeSet::new();
    let mut saw_zero = false;
    loop {
        let mut header = [0u8; TAR_BLOCK];
        read_exact_archive(&mut reader, &mut header)?;
        if header.iter().all(|byte| *byte == 0) {
            if saw_zero {
                break;
            }
            saw_zero = true;
            continue;
        }
        if saw_zero {
            return Err(LocalBuildError::TarHeader);
        }
        validate_tar_header(&header)?;
        entries += 1;
        if entries > policy.max_entries {
            return Err(LocalBuildError::TarTooManyEntries {
                limit: policy.max_entries,
            });
        }
        let path = tar_path(&header)?;
        let size = tar_octal(&header[124..136])?;
        if size > policy.max_entry_size {
            return Err(LocalBuildError::TarEntryTooLarge {
                path,
                limit: policy.max_entry_size,
            });
        }
        total = total
            .checked_add(size)
            .ok_or(LocalBuildError::TarTooLarge {
                limit: policy.max_total_size,
            })?;
        if total > policy.max_total_size {
            return Err(LocalBuildError::TarTooLarge {
                limit: policy.max_total_size,
            });
        }
        let kind = header[156];
        if kind == b'g' {
            let mut pax = vec![0u8; usize::try_from(size).map_err(|_| LocalBuildError::Pax)?];
            read_exact_archive(&mut reader, &mut pax)?;
            validate_pax(&pax, policy.pax_revision)?;
            discard_padding(&mut reader, size)?;
            continue;
        }
        let relative = validated_relative_path(&path, policy)?;
        let destination = output_directory.join(&relative);
        match kind {
            0 | b'0' => {
                if let Some(parent) = destination.parent() {
                    if !parent.is_dir() || parent.is_symlink() {
                        return Err(LocalBuildError::TarPath(path));
                    }
                }
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&destination)
                    .map_err(|source| io_error(&destination, source))?;
                copy_exact(&mut reader, &mut file, size, &destination)?;
                file.sync_all()
                    .map_err(|source| io_error(&destination, source))?;
                discard_padding(&mut reader, size)?;
                let name = relative.to_string_lossy().into_owned();
                if !seen_files.insert(name.clone()) {
                    return Err(LocalBuildError::TarPath(name));
                }
            }
            b'5' if policy.allowed_files.is_none() => {
                if size != 0 {
                    return Err(LocalBuildError::TarHeader);
                }
                fs::create_dir(&destination).map_err(|source| io_error(&destination, source))?;
                fs::set_permissions(&destination, fs::Permissions::from_mode(0o700))
                    .map_err(|source| io_error(&destination, source))?;
            }
            _ => return Err(LocalBuildError::TarEntryType { path, kind }),
        }
    }
    let mut trailing = [0u8; TAR_BLOCK];
    loop {
        let read = reader
            .read(&mut trailing)
            .map_err(|source| io_error(output_directory, source))?;
        if read == 0 {
            break;
        }
        if trailing[..read].iter().any(|byte| *byte != 0) {
            return Err(LocalBuildError::TarHeader);
        }
    }
    if let Some(allowed) = &policy.allowed_files {
        let expected: BTreeSet<_> = allowed.iter().map(|name| (*name).to_owned()).collect();
        if seen_files != expected {
            return Err(LocalBuildError::MissingSourcePath(
                "fixed artifact set".into(),
            ));
        }
    }
    Ok(())
}

fn validated_relative_path(path: &str, policy: &TarPolicy<'_>) -> LocalBuildResult<PathBuf> {
    let parsed = Path::new(path);
    let components: Vec<_> = parsed.components().collect();
    if components.is_empty()
        || components
            .iter()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(LocalBuildError::TarPath(path.into()));
    }
    if let Some(root) = policy.root {
        if components[0].as_os_str() != root {
            return Err(LocalBuildError::TarPath(path.into()));
        }
    } else if components.len() != 1 {
        return Err(LocalBuildError::TarPath(path.into()));
    }
    let relative = parsed.to_owned();
    if let Some(allowed) = &policy.allowed_files {
        let name = relative
            .to_str()
            .filter(|name| allowed.contains(name))
            .ok_or_else(|| LocalBuildError::TarPath(path.into()))?;
        if name != path.trim_end_matches('/') {
            return Err(LocalBuildError::TarPath(path.into()));
        }
    }
    Ok(relative)
}

fn validate_tar_header(header: &[u8; TAR_BLOCK]) -> LocalBuildResult<()> {
    if &header[257..263] != b"ustar\0" || &header[263..265] != b"00" {
        return Err(LocalBuildError::TarHeader);
    }
    let expected = tar_octal(&header[148..156])?;
    let actual: u64 = header
        .iter()
        .enumerate()
        .map(|(index, byte)| {
            if (148..156).contains(&index) {
                b' ' as u64
            } else {
                *byte as u64
            }
        })
        .sum();
    if actual != expected {
        return Err(LocalBuildError::TarHeader);
    }
    Ok(())
}

fn tar_path(header: &[u8; TAR_BLOCK]) -> LocalBuildResult<String> {
    let name = tar_text(&header[..100])?;
    let prefix = tar_text(&header[345..500])?;
    let path = if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    };
    if path.is_empty() || path.len() > 4096 {
        return Err(LocalBuildError::TarHeader);
    }
    Ok(path.trim_end_matches('/').to_owned())
}

fn tar_text(field: &[u8]) -> LocalBuildResult<String> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    if field[end..].iter().any(|byte| *byte != 0) {
        return Err(LocalBuildError::TarHeader);
    }
    let value = std::str::from_utf8(&field[..end]).map_err(|_| LocalBuildError::TarHeader)?;
    if value.chars().any(char::is_control) {
        return Err(LocalBuildError::TarHeader);
    }
    Ok(value.to_owned())
}

fn tar_octal(field: &[u8]) -> LocalBuildResult<u64> {
    if field.first().is_some_and(|byte| byte & 0x80 != 0) {
        return Err(LocalBuildError::TarHeader);
    }
    let value = field
        .iter()
        .copied()
        .take_while(|byte| *byte != 0)
        .collect::<Vec<_>>();
    let value = std::str::from_utf8(&value).map_err(|_| LocalBuildError::TarHeader)?;
    let value = value.trim();
    if value.is_empty() {
        return Ok(0);
    }
    if !value.bytes().all(|byte| (b'0'..=b'7').contains(&byte)) {
        return Err(LocalBuildError::TarHeader);
    }
    u64::from_str_radix(value, 8).map_err(|_| LocalBuildError::TarHeader)
}

fn validate_pax(payload: &[u8], revision: Option<&str>) -> LocalBuildResult<()> {
    let Some(revision) = revision else {
        return Err(LocalBuildError::Pax);
    };
    let mut offset = 0usize;
    let mut comment = None;
    while offset < payload.len() {
        let space = payload[offset..]
            .iter()
            .position(|byte| *byte == b' ')
            .map(|position| offset + position)
            .ok_or(LocalBuildError::Pax)?;
        let length = std::str::from_utf8(&payload[offset..space])
            .map_err(|_| LocalBuildError::Pax)?
            .parse::<usize>()
            .map_err(|_| LocalBuildError::Pax)?;
        let end = offset.checked_add(length).ok_or(LocalBuildError::Pax)?;
        if end > payload.len() || payload.get(end - 1) != Some(&b'\n') {
            return Err(LocalBuildError::Pax);
        }
        let record =
            std::str::from_utf8(&payload[space + 1..end - 1]).map_err(|_| LocalBuildError::Pax)?;
        let (key, value) = record.split_once('=').ok_or(LocalBuildError::Pax)?;
        if key != "comment" || comment.replace(value).is_some() {
            return Err(LocalBuildError::Pax);
        }
        offset = end;
    }
    if comment != Some(revision) {
        return Err(LocalBuildError::Pax);
    }
    Ok(())
}

fn read_exact_archive(reader: &mut impl Read, output: &mut [u8]) -> LocalBuildResult<()> {
    reader
        .read_exact(output)
        .map_err(|source| io_error(Path::new("archive"), source))
}

fn copy_exact(
    reader: &mut impl Read,
    output: &mut File,
    size: u64,
    path: &Path,
) -> LocalBuildResult<()> {
    let copied =
        io::copy(&mut reader.take(size), output).map_err(|source| io_error(path, source))?;
    if copied != size {
        return Err(io_error(
            path,
            io::Error::new(io::ErrorKind::UnexpectedEof, "short tar entry"),
        ));
    }
    Ok(())
}

fn discard_padding(reader: &mut impl Read, size: u64) -> LocalBuildResult<()> {
    let padding = (TAR_BLOCK as u64 - size % TAR_BLOCK as u64) % TAR_BLOCK as u64;
    let mut buffer = [0u8; TAR_BLOCK];
    let count = usize::try_from(padding).map_err(|_| LocalBuildError::TarHeader)?;
    reader
        .read_exact(&mut buffer[..count])
        .map_err(|source| io_error(Path::new("archive"), source))?;
    if buffer[..count].iter().any(|byte| *byte != 0) {
        return Err(LocalBuildError::TarHeader);
    }
    Ok(())
}

fn require_private_file(path: &Path, expected_size: u64) -> LocalBuildResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
        || metadata.len() != expected_size
    {
        return Err(LocalBuildError::UnsafeArchive(path.to_owned()));
    }
    Ok(())
}

fn require_private_file_at_most(path: &Path, limit: u64) -> LocalBuildResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
        || metadata.len() == 0
        || metadata.len() > limit
    {
        return Err(LocalBuildError::UnsafeArchive(path.to_owned()));
    }
    Ok(())
}

fn require_private_empty_directory(path: &Path) -> LocalBuildResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    if fs::read_dir(path)
        .map_err(|source| io_error(path, source))?
        .next()
        .is_some()
    {
        return Err(LocalBuildError::UnsafeDirectory(path.to_owned()));
    }
    Ok(())
}

fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn safe_value(value: &str, maximum: usize) -> bool {
    !value.is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn io_error(path: &Path, source: io::Error) -> LocalBuildError {
    LocalBuildError::Io {
        path: path.to_owned(),
        source,
    }
}

fn local_build_traversal_error(error: TraversalError) -> LocalBuildError {
    let (path, source) = error.into_parts();
    match source {
        Some(source) => LocalBuildError::Io { path, source },
        None => LocalBuildError::UnsafeDirectory(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use object::write::Object as WriteObject;
    use object::{Architecture, BinaryFormat, Endianness, SectionKind};
    use std::cell::Cell;
    use std::io::Write;
    use std::process::Command;
    use std::rc::Rc;

    fn fake_builder_archive() -> (Vec<u8>, Vec<u8>) {
        let uncompressed = b"fake-oci-builder".to_vec();
        let mut compressed = Vec::new();
        let mut encoder = zstd::stream::write::Encoder::new(&mut compressed, 1).unwrap();
        encoder.write_all(&uncompressed).unwrap();
        encoder.finish().unwrap();
        (compressed, uncompressed)
    }

    fn plan(contract: &Contract, archive: &Path, revision: &str) -> LocalBuildPlan {
        let (builder_archive, builder_uncompressed) = fake_builder_archive();
        let context_sha256 = "e".repeat(64);
        LocalBuildPlan {
            schema: LOCAL_BUILD_PLAN_SCHEMA,
            repository: contract.release.repository.clone(),
            release_tag: contract.local_build.release_tag.clone(),
            source: LocalBuildSourcePlan {
                revision: revision.into(),
                date_epoch: 1,
                archive: LocalBuildArchive {
                    file: contract.local_build.source_asset.clone(),
                    format: "tar.zst".into(),
                    root: "ds5bridge-kernel".into(),
                    size: fs::metadata(archive).unwrap().len(),
                    sha256: crate::sha256_hex(File::open(archive).unwrap()).unwrap(),
                },
            },
            builders: vec![LocalBuildBuilderPlan {
                provider: "steamos".into(),
                architecture: "x86_64".into(),
                release_tag: "kernel-local-build-builder-test".into(),
                image: format!(
                    "localhost/ds5bridge-steamos-builder:{}",
                    &context_sha256[..16]
                ),
                archive: LocalBuildBuilderArchive {
                    file: "ds5bridge-steamos-builder-x86_64.oci.tar.zst".into(),
                    format: "oci-archive.zst".into(),
                    size: builder_archive.len() as u64,
                    sha256: crate::sha256_hex(Cursor::new(&builder_archive)).unwrap(),
                    uncompressed_size: builder_uncompressed.len() as u64,
                    uncompressed_sha256: crate::sha256_hex(Cursor::new(&builder_uncompressed))
                        .unwrap(),
                },
                base_image: format!("docker.io/library/archlinux@sha256:{}", "c".repeat(64)),
                holo_keyring_url:
                    "https://steamdeck-packages.steamos.cloud/test/keyring.pkg.tar.zst".into(),
                holo_keyring_sha256: "d".repeat(64),
                context_sha256,
            }],
        }
    }

    fn steamos_platform(kernel_release: &str) -> HostPlatform {
        HostPlatform {
            target: Target {
                architecture: "x86_64".into(),
                kernel_release: kernel_release.into(),
            },
            boot_id: "02be5b6c-3267-47d9-af65-3b3706066704".into(),
            distribution: crate::platform::Distribution {
                id: "steamos".into(),
                name: "SteamOS".into(),
                version_id: Some("3.8".into()),
                build_id: None,
                variant_id: None,
                id_like: vec!["arch".into()],
            },
            provider: Provider::SteamOs,
            init_system: crate::platform::InitSystem::Systemd,
            security: crate::platform::KernelSecurity {
                secure_boot: crate::platform::SecureBoot::Disabled,
                lockdown: crate::platform::Lockdown::None,
                module_signature_enforced: crate::platform::Detection::No,
                unsigned_module_policy: crate::platform::UnsignedModulePolicy::Allowed,
            },
            build: crate::platform::BuildEnvironment {
                container_engine: Some(ContainerEngine::Podman),
                headers: HeadersSource::ProviderArchive {
                    package: "linux-test-headers".into(),
                    version: "1-1".into(),
                    repository_suffix: "3.8".into(),
                },
                readiness: crate::platform::BuildReadiness::CandidateInputsPresent,
            },
        }
    }

    fn source_bundle_json(contract: &Contract, implementation_stage: u32) -> String {
        serde_json::to_string_pretty(&LocalBuildSourceBundle {
            schema: LOCAL_BUILD_SOURCE_BUNDLE_SCHEMA,
            name: contract.bundle.name.clone(),
            implementation_stage,
            descriptor_contract_revision: contract.bundle.descriptor_contract_revision,
            load_order: contract.bundle.load_order.clone(),
            modules: contract
                .bundle
                .modules
                .iter()
                .map(|module| LocalBuildSourceModule {
                    name: module.name.clone(),
                    role: module.role.clone(),
                    required_kernel_dependencies: module.required_kernel_dependencies.clone(),
                })
                .collect(),
        })
        .unwrap()
    }

    fn source_package(root: &Path, contract: &Contract) -> (LocalBuildPlan, Vec<u8>) {
        source_package_with_bundle(
            root,
            contract,
            &source_bundle_json(contract, contract.bundle.minimum_implementation_stage),
        )
    }

    fn source_package_with_bundle(
        root: &Path,
        contract: &Contract,
        bundle_json: &str,
    ) -> (LocalBuildPlan, Vec<u8>) {
        let repository = root.join("source-repository");
        let files = [
            ("kernel/bundle.json", bundle_json),
            ("tools/kernel-builder/Containerfile", "FROM scratch\n"),
            ("tools/kernel-builder/build-module.sh", "#!/bin/sh\n"),
            (
                "tools/kernel-builder/fetch-steamos-headers.sh",
                "#!/bin/sh\n",
            ),
            ("tools/kernel-builder/pacman.conf", "[options]\n"),
        ];
        for (relative, contents) in files {
            let path = repository.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let git = |arguments: &[&str]| {
            let status = Command::new("git")
                .args(arguments)
                .current_dir(&repository)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.name", "DS5Bridge Test"]);
        git(&["config", "user.email", "test@ds5bridge.invalid"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "fixture"]);
        let revision = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repository)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let tar_path = root.join("source-package.tar");
        let status = Command::new("git")
            .args([
                "archive",
                "--format=tar",
                "--prefix=ds5bridge-kernel/",
                "HEAD",
            ])
            .current_dir(&repository)
            .stdout(File::create(&tar_path).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let archive_path = root.join("source-package.tar.zst");
        let mut encoder =
            zstd::stream::write::Encoder::new(File::create(&archive_path).unwrap(), 3).unwrap();
        io::copy(&mut File::open(tar_path).unwrap(), &mut encoder).unwrap();
        encoder.finish().unwrap();
        fs::set_permissions(&archive_path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut value = plan(contract, &archive_path, revision.trim());
        let context_sha256 = builder_context_sha256(&repository).unwrap();
        value.builders[0].context_sha256 = context_sha256.clone();
        value.builders[0].image = format!(
            "localhost/ds5bridge-steamos-builder:{}",
            &context_sha256[..16]
        );
        (value, fs::read(archive_path).unwrap())
    }

    #[derive(Clone)]
    struct FakeSource {
        plan: VerifiedLocalBuildPlan,
        archive: Vec<u8>,
        builder_fetches: Option<Rc<Cell<u32>>>,
    }

    impl LocalBuildSource for FakeSource {
        fn fetch_plan(&self) -> Result<VerifiedLocalBuildPlan, FetchError> {
            Ok(self.plan.clone())
        }

        fn fetch_source(
            &self,
            plan: &VerifiedLocalBuildPlan,
            output_directory: &Path,
        ) -> Result<DownloadedArtifact, FetchError> {
            let path = output_directory.join(&plan.plan.source.archive.file);
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            file.write_all(&self.archive).unwrap();
            file.sync_all().unwrap();
            Ok(DownloadedArtifact {
                name: plan.plan.source.archive.file.clone(),
                path,
                size: self.archive.len() as u64,
                sha256: plan.plan.source.archive.sha256.clone(),
            })
        }

        fn fetch_builder(
            &self,
            _plan: &VerifiedLocalBuildPlan,
            builder: &LocalBuildBuilderPlan,
            output_directory: &Path,
        ) -> Result<DownloadedArtifact, FetchError> {
            if let Some(fetches) = &self.builder_fetches {
                fetches.set(fetches.get() + 1);
            }
            let (payload, _) = fake_builder_archive();
            let path = output_directory.join(&builder.archive.file);
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            file.write_all(&payload).unwrap();
            file.sync_all().unwrap();
            Ok(DownloadedArtifact {
                name: builder.archive.file.clone(),
                path,
                size: payload.len() as u64,
                sha256: builder.archive.sha256.clone(),
            })
        }
    }

    struct FakeExecutor {
        stage: u32,
        change_second: bool,
        calls: Rc<Cell<u32>>,
    }

    impl BuildExecutor for FakeExecutor {
        fn build_twice(
            &mut self,
            request: &BuildRequest<'_>,
            _progress: &mut dyn FnMut(LocalBuildProgress),
            _diagnostic: &mut dyn FnMut(String),
        ) -> LocalBuildResult<()> {
            self.calls.set(self.calls.get() + 1);
            write_fixture_build(request.output_a, request, self.stage);
            write_fixture_build(request.output_b, request, self.stage);
            if self.change_second {
                let path = request.output_b.join("SHA256SUMS");
                let mut bytes = fs::read(&path).unwrap();
                bytes.push(b'\n');
                fs::write(&path, bytes).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            }
            Ok(())
        }
    }

    fn fixture_module(
        name: &str,
        role: &str,
        abi: u32,
        stage: u32,
        release: &str,
        dependencies: &[&str],
    ) -> (crate::ManifestModule, Vec<u8>, Vec<u8>) {
        let version = "1.0.0";
        let vermagic = format!("{release} SMP preempt mod_unload ");
        let upstream = "0123456789abcdef0123456789abcdef01234567";
        let mut modinfo = format!(
            "name={name}\0version={version}\0vermagic={vermagic}\0depends={}\0\
             ds5bridge_abi={abi}\0ds5bridge_stage={stage}\0",
            dependencies.join(",")
        );
        if name == "ds5bridge_vhci" {
            modinfo.push_str(&format!("ds5bridge_upstream_commit={upstream}\0"));
        }
        let mut object =
            WriteObject::new(BinaryFormat::Elf, Architecture::X86_64, Endianness::Little);
        let section =
            object.add_section(Vec::new(), b".modinfo".to_vec(), SectionKind::ReadOnlyData);
        object.append_section_data(section, modinfo.as_bytes(), 1);
        let bytes = object.write().unwrap();
        let compressed = zstd::stream::encode_all(Cursor::new(&bytes), 3).unwrap();
        (
            crate::ManifestModule {
                name: name.into(),
                role: role.into(),
                version: version.into(),
                abi,
                implementation_stage: stage,
                init_failpoints: (name == "ds5bridge_vhci").then_some(14),
                upstream_commit: (name == "ds5bridge_vhci").then(|| upstream.into()),
                vermagic,
                kernel_dependencies: dependencies.iter().map(|value| (*value).into()).collect(),
                file: format!("{name}.ko.zst"),
                size: compressed.len() as u64,
                sha256: crate::sha256_hex(Cursor::new(&compressed)).unwrap(),
                uncompressed_file: format!("{name}.ko"),
                uncompressed_size: bytes.len() as u64,
                uncompressed_sha256: crate::sha256_hex(Cursor::new(&bytes)).unwrap(),
            },
            bytes,
            compressed,
        )
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
    }

    fn write_fixture_build(output: &Path, request: &BuildRequest<'_>, bundle_stage: u32) {
        let selected = request.target;
        let (vhci, vhci_bytes, vhci_compressed) = fixture_module(
            "ds5bridge_vhci",
            "virtual-controller",
            4,
            7,
            &selected.kernel.release,
            &["udc-core"],
        );
        let (gadget, gadget_bytes, gadget_compressed) = fixture_module(
            "ds5bridge_gadget",
            "native-uac1-function",
            2,
            0,
            &selected.kernel.release,
            &["libcomposite", "u_audio", "udc-core"],
        );
        for (name, bytes) in [
            ("ds5bridge_vhci.ko", vhci_bytes.as_slice()),
            ("ds5bridge_vhci.ko.zst", vhci_compressed.as_slice()),
            ("ds5bridge_gadget.ko", gadget_bytes.as_slice()),
            ("ds5bridge_gadget.ko.zst", gadget_compressed.as_slice()),
        ] {
            write_private(&output.join(name), bytes);
        }
        let manifest = ArtifactManifest {
            schema: 2,
            target: crate::ManifestTarget {
                id: selected.id.clone(),
                architecture: selected.architecture.clone(),
                kernel_release: selected.kernel.release.clone(),
                lock_sha256: selected.lock_sha256.clone(),
                kernel: crate::ManifestKernel {
                    package: selected.kernel.package.clone(),
                    version: selected.kernel.version.clone(),
                },
                headers: crate::ManifestHeaders {
                    package: selected.headers.package.clone(),
                    version: selected.headers.version.clone(),
                    sha256: selected
                        .headers
                        .sha256
                        .clone()
                        .unwrap_or_else(|| "b".repeat(64)),
                },
            },
            bundle: crate::ManifestBundle {
                name: "ds5bridge-native-usb".into(),
                implementation_stage: bundle_stage,
                descriptor_contract_revision: 2,
                load_order: vec!["ds5bridge_vhci".into(), "ds5bridge_gadget".into()],
                modules: vec![vhci, gadget],
            },
            source: crate::ManifestSource {
                revision: request.plan.source.revision.clone(),
                date_epoch: request.plan.source.date_epoch,
                dirty: false,
            },
            toolchain: crate::ManifestToolchain {
                gcc: "15.1".into(),
                binutils: "2.45".into(),
                make: "4.4".into(),
                pahole: "1.30".into(),
                python: "3.13".into(),
            },
            builder: crate::ManifestBuilder {
                base_image: selected.builder.base_image.clone(),
                context_sha256: selected.builder.context_sha256.clone(),
            },
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        write_private(&output.join("manifest.json"), &manifest_bytes);
        let mut checksums = Vec::new();
        for name in [
            "ds5bridge_gadget.ko",
            "ds5bridge_gadget.ko.zst",
            "ds5bridge_vhci.ko",
            "ds5bridge_vhci.ko.zst",
            "manifest.json",
        ] {
            let path = output.join(name);
            let digest = crate::sha256_hex(File::open(path).unwrap()).unwrap();
            checksums.extend_from_slice(format!("{digest}  {name}\n").as_bytes());
        }
        write_private(&output.join("SHA256SUMS"), &checksums);
    }

    #[test]
    fn one_plan_resolves_each_running_steamos_kernel_without_a_target_registry() {
        let contract = Contract::embedded().unwrap();
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("source");
        fs::write(&archive, b"source").unwrap();
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o600)).unwrap();
        let plan = plan(&contract, &archive, &"a".repeat(40));
        validate_plan(&contract, &plan).unwrap();
        let verified = VerifiedLocalBuildPlan {
            plan,
            sha256: "f".repeat(64),
            signing_key_id: Some("release-2026-07".into()),
        };
        let first = resolve_target(&verified, &steamos_platform("6.16.12-test")).unwrap();
        let second = resolve_target(&verified, &steamos_platform("6.17.1-test")).unwrap();
        assert_eq!(first.kernel.release, "6.16.12-test");
        assert_eq!(second.kernel.release, "6.17.1-test");
        assert_ne!(first.id, second.id);
        assert_ne!(first.lock_sha256, second.lock_sha256);
    }

    #[test]
    fn installed_headers_tree_must_be_immutable_and_rootless_readable() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("usr-src");
        let headers = mount.join("linux-headers-test");
        let nested = headers.join("include/generated");
        fs::create_dir_all(&nested).unwrap();
        for directory in [&mount, &headers, &headers.join("include"), &nested] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let file = nested.join("autoconf.h");
        fs::write(&file, b"#define CONFIG_TEST 1\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let uid = fs::symlink_metadata(&headers).unwrap().uid();

        validate_installed_headers_tree(&headers, &mount, uid).unwrap();

        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        assert!(matches!(
            validate_installed_headers_tree(&headers, &mount, uid),
            Err(LocalBuildError::UnsafeHeadersPath(path)) if path == file
        ));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            validate_installed_headers_tree(&headers, &mount, uid),
            Err(LocalBuildError::UnsafeHeadersPath(path)) if path == file
        ));
    }

    #[test]
    fn installed_headers_symlinks_cannot_escape_the_read_only_mount() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("usr-src");
        let headers = mount.join("linux-headers-test");
        let outside = root.path().join("outside");
        fs::create_dir_all(&headers).unwrap();
        fs::create_dir(&outside).unwrap();
        for directory in [&mount, &headers, &outside] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let target = outside.join("generated.h");
        fs::write(&target, b"outside\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let link = headers.join("generated.h");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let uid = fs::symlink_metadata(&headers).unwrap().uid();

        assert!(matches!(
            validate_installed_headers_tree(&headers, &mount, uid),
            Err(LocalBuildError::UnsafeHeadersPath(path)) if path == link
        ));
    }

    #[test]
    fn podman_uses_fixed_rootless_contract_without_a_user_systemd_session() {
        let executor = OciBuildExecutor {
            setpriv: "/usr/bin/setpriv".into(),
            podman: "/usr/bin/podman".into(),
            find: "/usr/bin/find".into(),
            user: BuildUser {
                uid: 1000,
                gid: 1000,
                name: "build-user".into(),
            },
        };
        let command = executor.command(Path::new("/private/build/oci-user"));
        assert_eq!(command.get_program(), "/usr/bin/setpriv");
        let arguments = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            &arguments[..7],
            [
                "--reuid",
                "1000",
                "--regid",
                "1000",
                "--clear-groups",
                "--",
                "/usr/bin/podman",
            ]
        );
        assert!(!arguments.iter().any(|argument| argument == "--keep-groups"));
        assert_eq!(
            arguments[7],
            rootless_podman::CGROUP_MANAGER_ARGUMENT,
            "cgroupfs must be a Podman global option before every subcommand"
        );

        let cleanup = executor.cleanup_command(Path::new("/private/build/oci-user"));
        let cleanup_arguments = cleanup
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            cleanup_arguments,
            [
                "--reuid",
                "1000",
                "--regid",
                "1000",
                "--clear-groups",
                "--",
                "/usr/bin/find",
                "/private/build/oci-user",
                "-xdev",
                "-mindepth",
                "1",
                "-delete",
            ]
        );

        let reset = executor.reset_command(Path::new("/private/build/oci-user"));
        let reset_arguments = reset
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(reset_arguments
            .windows(2)
            .any(|arguments| { arguments == ["--root", "/private/build/oci-user/storage"] }));
        assert!(reset_arguments
            .windows(2)
            .any(|arguments| { arguments == ["--runroot", "/private/build/oci-user/runroot"] }));
        assert_eq!(reset_arguments[7], rootless_podman::CGROUP_MANAGER_ARGUMENT);
        assert_eq!(
            &reset_arguments[reset_arguments.len() - 3..],
            ["system", "reset", "--force"]
        );
    }

    #[test]
    fn partial_user_storage_ownership_is_rolled_back_before_exposure() {
        let root = tempfile::tempdir().unwrap();
        let storage = root.path().join("oci-user");
        let user = BuildUser {
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
            name: "fixture".into(),
        };
        let mut calls = 0usize;
        let error = UserStorageInitialization::create(&storage, &user, |_, _, _| {
            calls += 1;
            if calls == 3 {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "fixture chown failure",
                ))
            } else {
                Ok(())
            }
        })
        .err()
        .expect("the injected ownership transition must fail");

        assert!(matches!(error, LocalBuildError::Io { .. }));
        assert!(!storage.exists());
    }

    #[test]
    fn completed_user_storage_has_only_the_fixed_private_directories() {
        let root = tempfile::tempdir().unwrap();
        let storage = root.path().join("oci-user");
        let user = BuildUser {
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
            name: "fixture".into(),
        };
        let initialization =
            UserStorageInitialization::create(&storage, &user, |_, _, _| Ok(())).unwrap();
        let committed = initialization.commit();

        assert_eq!(committed, storage);
        let names = fs::read_dir(&committed)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            names,
            BTreeSet::from([
                "home".to_owned(),
                "runtime".to_owned(),
                "runroot".to_owned(),
                "storage".to_owned(),
                "tmp".to_owned(),
            ])
        );
        for name in names {
            let metadata = fs::symlink_metadata(committed.join(name)).unwrap();
            assert!(metadata.is_dir());
            assert_eq!(metadata.mode() & 0o7777, 0o700);
        }
    }

    #[test]
    fn failed_build_command_keeps_a_bounded_safe_diagnostic_tail() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r"printf '\033[31mactionable compiler failure\033[0m\n' >&2; exit 7",
        ]);

        let error = run_bounded(&mut command, "fixture-build", Duration::from_secs(2))
            .expect_err("the fixture command must fail");
        match error {
            LocalBuildError::CommandFailed { phase, detail, .. } => {
                assert_eq!(phase, "fixture-build");
                assert!(detail.contains("actionable compiler failure"));
                assert!(!detail.contains('\u{1b}'));
                assert!(detail.len() <= MAX_COMMAND_DIAGNOSTIC);
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn running_build_command_publishes_sanitized_stdout_and_stderr() {
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                r"printf 'builder layer ready\n'; printf '\033[31mcompiler started\033[0m\n' >&2",
            ])
            .stdout(Stdio::piped());
        let mut updates = Vec::new();

        run_bounded_with_diagnostic(
            &mut command,
            "fixture-live",
            Duration::from_secs(2),
            &mut |detail| updates.push(detail),
        )
        .unwrap();

        let detail = updates
            .last()
            .expect("the live diagnostic must be published");
        assert!(detail.starts_with("fixture-live:\n"));
        assert!(detail.contains("builder layer ready"));
        assert!(detail.contains("compiler started"));
        assert!(!detail.contains('\u{1b}'));
        assert!(detail.len() <= MAX_COMMAND_DIAGNOSTIC + "fixture-live:\n".len());
    }

    #[test]
    fn timed_out_build_command_terminates_its_process_group_and_keeps_diagnostics() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 'build stalled\n' >&2; sleep 30"]);
        let started = Instant::now();

        let error = run_bounded(&mut command, "fixture-timeout", Duration::from_millis(50))
            .expect_err("the fixture command must time out");
        assert!(started.elapsed() < Duration::from_secs(3));
        match error {
            LocalBuildError::CommandTimeout { phase, detail } => {
                assert_eq!(phase, "fixture-timeout");
                assert!(detail.contains("build stalled"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn git_source_archive_extracts_without_links_or_path_escape() {
        let contract = Contract::embedded().unwrap();
        let root = tempfile::tempdir().unwrap();
        let repository = root.path().join("repository");
        for relative in [
            "kernel/bundle.json",
            "kernel/targets/targets.json",
            "tools/kernel-builder/Containerfile",
            "tools/kernel-builder/build-module.sh",
            "tools/kernel-builder/fetch-steamos-headers.sh",
            "tools/kernel-builder/pacman.conf",
        ] {
            let path = repository.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, relative.as_bytes()).unwrap();
        }
        let git = |arguments: &[&str]| {
            let status = Command::new("git")
                .args(arguments)
                .current_dir(&repository)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.name", "DS5Bridge Test"]);
        git(&["config", "user.email", "test@ds5bridge.invalid"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "fixture"]);
        let tar_path = root.path().join("source.tar");
        let status = Command::new("git")
            .args([
                "archive",
                "--format=tar",
                "--prefix=ds5bridge-kernel/",
                "HEAD",
                "kernel",
                "tools/kernel-builder",
            ])
            .current_dir(&repository)
            .stdout(File::create(&tar_path).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let compressed = root.path().join("source.tar.zst");
        let mut input = File::open(&tar_path).unwrap();
        let mut encoder =
            zstd::stream::write::Encoder::new(File::create(&compressed).unwrap(), 3).unwrap();
        io::copy(&mut input, &mut encoder).unwrap();
        encoder.finish().unwrap();
        fs::set_permissions(&compressed, fs::Permissions::from_mode(0o600)).unwrap();
        let revision = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repository)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let plan = plan(&contract, &compressed, revision.trim());
        let output = root.path().join("output");
        fs::create_dir(&output).unwrap();
        fs::set_permissions(&output, fs::Permissions::from_mode(0o700)).unwrap();
        let source = extract_source_archive(&compressed, &output, &plan).unwrap();
        assert!(source.join("kernel/bundle.json").is_file());
        assert!(source.join("tools/kernel-builder/Containerfile").is_file());
    }

    #[test]
    fn build_workspace_records_the_exact_purge_identity() {
        let root = tempfile::tempdir().unwrap();
        let work_root = root.path().join("ds5bridge/kernel-builds");
        let workspace = BuildWorkspace::create(&work_root, (1234, 5678)).unwrap();
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(workspace.root.join("workspace.json")).unwrap())
                .unwrap();

        assert_eq!(
            receipt,
            serde_json::json!({
                "schema": 1,
                "kind": "ds5bridge_local_build",
                "build_uid": 1234,
                "build_gid": 5678,
            })
        );
        assert_eq!(
            fs::metadata(workspace.root.join("workspace.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        workspace.cleanup().unwrap();
    }

    #[test]
    fn failed_workspace_initialization_removes_its_partial_tree() {
        let root = tempfile::tempdir().unwrap();
        let partial = root.path().join(".build-partial");
        DirBuilder::new().mode(0o700).create(&partial).unwrap();
        fs::write(partial.join("partial"), b"partial").unwrap();

        {
            let _initialization = BuildWorkspaceInitialization {
                root: partial.clone(),
                active: true,
            };
        }

        assert!(!partial.exists());
    }

    #[test]
    fn source_bundle_json_rejects_unknown_and_duplicate_fields() {
        let root = tempfile::tempdir().unwrap();
        let contract = Contract::embedded().unwrap();
        let kernel = root.path().join("kernel");
        fs::create_dir(&kernel).unwrap();
        let path = kernel.join("bundle.json");
        let valid = source_bundle_json(&contract, contract.bundle.minimum_implementation_stage);
        let mut unknown: serde_json::Value = serde_json::from_str(&valid).unwrap();
        unknown
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::Value::Bool(true));
        let duplicate = valid.replacen('{', "{\n  \"schema\": 1,", 1);

        for (contents, expected) in [
            (serde_json::to_string(&unknown).unwrap(), "unknown field"),
            (duplicate, "duplicate field"),
        ] {
            fs::write(&path, contents).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let error = validate_source_bundle(&contract, root.path()).unwrap_err();
            match error {
                LocalBuildError::Json(error) => {
                    assert!(error.to_string().contains(expected), "{error}");
                }
                other => panic!("unexpected error: {other}"),
            }
        }
    }

    #[test]
    fn source_stage_is_rejected_before_the_build_executor_runs() {
        let root = tempfile::tempdir().unwrap();
        let contract = Contract::embedded().unwrap();
        let source_stage = contract.bundle.minimum_implementation_stage - 1;
        let source_bundle = source_bundle_json(&contract, source_stage);
        let (plan, archive) = source_package_with_bundle(root.path(), &contract, &source_bundle);
        let platform = steamos_platform("6.16.12-test");
        let source = FakeSource {
            plan: VerifiedLocalBuildPlan {
                plan,
                sha256: "f".repeat(64),
                signing_key_id: Some("release-2026-07".into()),
            },
            archive,
            builder_fetches: None,
        };
        let calls = Rc::new(Cell::new(0));
        let mut executor = FakeExecutor {
            stage: contract.bundle.minimum_implementation_stage,
            change_second: false,
            calls: Rc::clone(&calls),
        };
        let paths = LocalBuildPaths::new(
            AcquisitionPaths::new(
                root.path().join("state/state.json"),
                root.path().join("cache"),
                root.path().join("downloads"),
            ),
            root.path().join("ds5bridge/kernel-builds"),
        )
        .with_minimum_free_bytes(0);

        let error = install_local_build_with(&source, &mut executor, &contract, &platform, &paths)
            .unwrap_err();

        assert_eq!(error.code(), "local_build_stage_too_low");
        assert!(matches!(
            error,
            LocalBuildError::Validation(crate::Error::BundleStage {
                minimum,
                actual
            }) if minimum == contract.bundle.minimum_implementation_stage && actual == source_stage
        ));
        assert_eq!(calls.get(), 0);
        assert!(!paths.acquisition.cache_root.exists());
    }

    #[test]
    fn missing_published_source_and_host_executor_failures_are_distinct() {
        let unpublished = LocalBuildError::Fetch(Box::new(FetchError::HttpStatus(404)));
        assert_eq!(unpublished.code(), "local_build_source_unpublished");

        let missing_executor = LocalBuildError::UnsafeExecutable(PathBuf::from("setpriv"));
        assert_eq!(
            missing_executor.code(),
            "local_build_missing_executor_tools"
        );
    }

    #[test]
    fn a_new_workspace_normalizes_safe_parent_modes_left_by_a_crash() {
        let root = tempfile::tempdir().unwrap();
        let work_root = root.path().join("kernel/builds");
        fs::create_dir_all(&work_root).unwrap();
        fs::set_permissions(
            work_root.parent().unwrap(),
            fs::Permissions::from_mode(0o711),
        )
        .unwrap();
        fs::set_permissions(&work_root, fs::Permissions::from_mode(0o711)).unwrap();

        let workspace = BuildWorkspace::create(
            &work_root,
            (
                rustix::process::geteuid().as_raw(),
                rustix::process::getegid().as_raw(),
            ),
        )
        .unwrap();

        assert_eq!(
            fs::symlink_metadata(work_root.parent().unwrap())
                .unwrap()
                .mode()
                & 0o7777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&work_root).unwrap().mode() & 0o7777,
            0o700
        );
        workspace.cleanup().unwrap();
    }

    #[test]
    fn canonical_local_build_is_reproduced_published_and_selected() {
        let root = tempfile::tempdir().unwrap();
        let contract = Contract::embedded().unwrap();
        let (plan, archive) = source_package(root.path(), &contract);
        let platform = steamos_platform("6.16.12-test");
        let source = FakeSource {
            plan: VerifiedLocalBuildPlan {
                plan,
                sha256: "f".repeat(64),
                signing_key_id: Some("release-2026-07".into()),
            },
            archive,
            builder_fetches: None,
        };
        let calls = Rc::new(Cell::new(0));
        let mut executor = FakeExecutor {
            stage: 8,
            change_second: false,
            calls: Rc::clone(&calls),
        };
        let paths = LocalBuildPaths::new(
            AcquisitionPaths::new(
                root.path().join("state/state.json"),
                root.path().join("cache"),
                root.path().join("downloads"),
            ),
            root.path().join("ds5bridge/kernel-builds"),
        )
        .with_minimum_free_bytes(0);

        let cached =
            install_local_build_with(&source, &mut executor, &contract, &platform, &paths).unwrap();

        assert_eq!(calls.get(), 1);
        assert_eq!(cached.bundle.origin, ArtifactOrigin::ExplicitLocalBuild);
        assert_eq!(cached.bundle.implementation_stage, 8);
        assert!(cached.path.is_dir());
        let selected = crate::load_state(&paths.acquisition.state_path)
            .unwrap()
            .selected_candidate
            .unwrap();
        assert_eq!(selected.origin, ArtifactOrigin::ExplicitLocalBuild);
        assert_eq!(selected.manifest_sha256, cached.bundle.manifest_sha256);
        assert!(!paths.work_root.exists());
        assert!(!paths.work_root.parent().unwrap().exists());
    }

    #[test]
    fn verified_steamos_builder_is_downloaded_once_and_reused_by_hash() {
        let root = tempfile::tempdir().unwrap();
        let contract = Contract::embedded().unwrap();
        let (plan, archive) = source_package(root.path(), &contract);
        let builder_sha256 = plan.builders[0].archive.sha256.clone();
        let platform = steamos_platform("6.16.12-test");
        let fetches = Rc::new(Cell::new(0));
        let source = FakeSource {
            plan: VerifiedLocalBuildPlan {
                plan,
                sha256: "f".repeat(64),
                signing_key_id: Some("release-2026-07".into()),
            },
            archive,
            builder_fetches: Some(Rc::clone(&fetches)),
        };
        let paths = LocalBuildPaths::new(
            AcquisitionPaths::new(
                root.path().join("state/state.json"),
                root.path().join("cache"),
                root.path().join("downloads"),
            ),
            root.path().join("ds5bridge/kernel-builds"),
        )
        .with_minimum_free_bytes(0);

        for _ in 0..2 {
            let mut executor = FakeExecutor {
                stage: 8,
                change_second: false,
                calls: Rc::new(Cell::new(0)),
            };
            install_local_build_with(&source, &mut executor, &contract, &platform, &paths).unwrap();
        }

        assert_eq!(fetches.get(), 1);
        let entry = paths.builder_cache_root.join(builder_sha256);
        assert!(entry.join("receipt.json").is_file());
        assert!(entry
            .join("ds5bridge-steamos-builder-x86_64.oci.tar.zst")
            .is_file());
    }

    #[test]
    fn insufficient_workspace_space_fails_before_allocation_and_prunes_empty_roots() {
        let root = tempfile::tempdir().unwrap();
        let work_root = root.path().join("ds5bridge/kernel-builds");

        let error = prepare_build_root(&work_root, u64::MAX).unwrap_err();

        assert!(matches!(
            &error,
            LocalBuildError::InsufficientSpace {
                path,
                required: u64::MAX,
                available: _
            } if path == &work_root
        ));
        assert_eq!(error.code(), "local_build_insufficient_space");
        assert!(!work_root.exists());
        assert!(!work_root.parent().unwrap().exists());
    }

    #[test]
    fn streamed_artifact_tar_accepts_only_the_fixed_six_file_set() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("input");
        let output = root.path().join("output");
        fs::create_dir(&input).unwrap();
        fs::create_dir(&output).unwrap();
        fs::set_permissions(&input, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&output, fs::Permissions::from_mode(0o700)).unwrap();
        let names = [
            "SHA256SUMS",
            "ds5bridge_gadget.ko",
            "ds5bridge_gadget.ko.zst",
            "ds5bridge_vhci.ko",
            "ds5bridge_vhci.ko.zst",
            "manifest.json",
        ];
        for name in names {
            write_private(&input.join(name), name.as_bytes());
        }
        let archive = root.path().join("artifacts.tar");
        let mut command = Command::new("tar");
        command
            .args(["--create", "--format=ustar", "--file"])
            .arg(&archive)
            .arg("--directory")
            .arg(&input)
            .args(names);
        assert!(command.status().unwrap().success());
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o600)).unwrap();

        extract_artifact_stream(&archive, &output).unwrap();
        let actual: BTreeSet<_> = fs::read_dir(output)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(actual, names.into_iter().map(str::to_owned).collect());
    }

    #[test]
    fn stage_seven_and_nonreproducible_local_outputs_never_enter_cache() {
        for (stage, change_second, expected_code) in [
            (7, false, "local_build_stage_too_low"),
            (8, true, "local_build_not_reproducible"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let contract = Contract::embedded().unwrap();
            let (plan, archive) = source_package(root.path(), &contract);
            let platform = steamos_platform("6.16.12-test");
            let source = FakeSource {
                plan: VerifiedLocalBuildPlan {
                    plan,
                    sha256: "f".repeat(64),
                    signing_key_id: Some("release-2026-07".into()),
                },
                archive,
                builder_fetches: None,
            };
            let mut executor = FakeExecutor {
                stage,
                change_second,
                calls: Rc::new(Cell::new(0)),
            };
            let paths = LocalBuildPaths::new(
                AcquisitionPaths::new(
                    root.path().join("state/state.json"),
                    root.path().join("cache"),
                    root.path().join("downloads"),
                ),
                root.path().join("ds5bridge/kernel-builds"),
            )
            .with_minimum_free_bytes(0);

            let error =
                install_local_build_with(&source, &mut executor, &contract, &platform, &paths)
                    .unwrap_err();
            assert_eq!(error.code(), expected_code);
            assert!(!paths.acquisition.cache_root.exists());
            assert!(crate::load_state(&paths.acquisition.state_path)
                .unwrap()
                .selected_candidate
                .is_none());
        }
    }
}
