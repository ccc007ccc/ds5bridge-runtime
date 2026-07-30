//! Signed-source, explicit local kernel-build orchestration.
//!
//! A local build is never an alternate trust bypass. The source archive and
//! exact target plan are signed by the normal release key, the container build
//! runs only after an explicit lifecycle request, and its output re-enters the
//! same manifest, ELF and immutable-cache validation used for prebuilt bytes.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::acquisition::{self, AcquisitionError, AcquisitionPaths};
use crate::artifact::{self, CachedBundle};
use crate::fetch::{DownloadedArtifact, FetchError, ReleaseFetcher};
use crate::platform::ContainerEngine;
use crate::{
    ArtifactManifest, ArtifactOrigin, Contract, ManifestToolchain, Target, ValidatedBundle,
};

pub const LOCAL_BUILD_PLAN_SCHEMA: u32 = 1;
pub const MAX_LOCAL_BUILD_PLAN_SIZE: u64 = 4 * 1024 * 1024;
pub const MAX_SOURCE_ARCHIVE_SIZE: u64 = 64 * 1024 * 1024;
const MAX_SOURCE_UNPACKED_SIZE: u64 = 256 * 1024 * 1024;
const MAX_SOURCE_ENTRY_SIZE: u64 = 32 * 1024 * 1024;
const MAX_SOURCE_ENTRIES: usize = 16 * 1024;
const TAR_BLOCK: usize = 512;
const MAX_MANIFEST_SIZE: u64 = 2 * 1024 * 1024;
const BUILD_IMAGE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const COMPILE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_BUILD_WORKSPACES: u64 = 64;
static BUILD_WORKSPACE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildPlan {
    pub schema: u32,
    pub repository: String,
    pub release_tag: String,
    pub source: LocalBuildSourcePlan,
    pub targets: Vec<LocalBuildTargetPlan>,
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
pub struct LocalBuildTargetPlan {
    pub id: String,
    pub stream: String,
    pub architecture: String,
    pub lock_sha256: String,
    pub kernel: LocalBuildKernel,
    pub toolchain: ManifestToolchain,
    pub builder: LocalBuildBuilder,
    pub builder_context_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildKernel {
    pub package: String,
    pub version: String,
    pub release: String,
    pub headers_package: String,
    pub headers_version: String,
    pub headers_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LocalBuildBuilder {
    pub base_image: String,
    pub holo_keyring_url: String,
    pub holo_keyring_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedLocalBuildPlan {
    pub plan: LocalBuildPlan,
    pub sha256: String,
    pub signing_key_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LocalBuildError {
    #[error(transparent)]
    Validation(#[from] crate::Error),
    #[error("invalid local-build plan JSON: {0}")]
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
    #[error("local-build plan has duplicate target {0}")]
    DuplicateTarget(String),
    #[error("no signed local-build target exists for {architecture}/{kernel_release}")]
    NoTarget {
        architecture: String,
        kernel_release: String,
    },
    #[error("local-build source archive is unsafe: {0}")]
    UnsafeArchive(PathBuf),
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
    #[error("the current distribution provider has no canonical local-build plan")]
    UnsupportedProvider,
    #[error("no authorized desktop build user is available")]
    BuildUserUnavailable,
    #[error("local-build executable is unsafe or unavailable: {0}")]
    UnsafeExecutable(PathBuf),
    #[error("local-build command {phase} failed with {status}")]
    CommandFailed {
        phase: &'static str,
        status: ExitStatus,
    },
    #[error("local-build command {0} exceeded its deadline")]
    CommandTimeout(&'static str),
    #[error("the two local builds produced different artifact {0}")]
    NonReproducible(String),
    #[error("local-build manifest does not equal signed plan field {0}")]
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
            Self::Fetch(_) => "local_build_fetch_failed",
            Self::NoTarget { .. } => "local_build_no_exact_target",
            Self::UnsupportedContainerEngine => "local_build_requires_podman",
            Self::UnsupportedProvider => "local_build_provider_unsupported",
            Self::BuildUserUnavailable => "local_build_user_unavailable",
            Self::Validation(crate::Error::BundleStage { .. }) => "local_build_stage_too_low",
            Self::Validation(_) | Self::ManifestPlanMismatch(_) => "local_build_output_rejected",
            Self::NonReproducible(_) => "local_build_not_reproducible",
            Self::CommandTimeout(_) | Self::CommandFailed { .. } => "local_build_failed",
            Self::Acquisition(error) => error.code(),
            Self::PlanSchema(_)
            | Self::InvalidPlan(_)
            | Self::DuplicateTarget(_)
            | Self::UnsafeArchive(_)
            | Self::UnsafeDirectory(_)
            | Self::TarHeader
            | Self::TarPath(_)
            | Self::TarEntryType { .. }
            | Self::TarEntryTooLarge { .. }
            | Self::TarTooLarge { .. }
            | Self::TarTooManyEntries { .. }
            | Self::Pax
            | Self::MissingSourcePath(_)
            | Self::UnsafeExecutable(_)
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
}

impl LocalBuildPaths {
    pub fn new(acquisition: AcquisitionPaths, work_root: impl Into<PathBuf>) -> Self {
        Self {
            acquisition,
            work_root: work_root.into(),
        }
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
    target: &Target,
    engine: ContainerEngine,
    user: &BuildUser,
    paths: &LocalBuildPaths,
) -> LocalBuildResult<CachedBundle> {
    let mut executor = OciBuildExecutor::new(engine, user.clone())?;
    install_local_build_with(fetcher, &mut executor, fetcher.contract(), target, paths)
}

trait LocalBuildSource {
    fn fetch_plan(&self) -> Result<VerifiedLocalBuildPlan, FetchError>;
    fn fetch_source(
        &self,
        plan: &VerifiedLocalBuildPlan,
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
}

pub trait BuildExecutor {
    fn build_twice(&mut self, request: &BuildRequest<'_>) -> LocalBuildResult<()>;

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
    pub output_a: &'a Path,
    pub output_b: &'a Path,
    pub plan: &'a LocalBuildPlan,
    pub target: &'a LocalBuildTargetPlan,
}

fn install_local_build_with(
    source: &impl LocalBuildSource,
    executor: &mut impl BuildExecutor,
    contract: &Contract,
    target: &Target,
    paths: &LocalBuildPaths,
) -> LocalBuildResult<CachedBundle> {
    let plan = source.fetch_plan()?;
    let selected = select_target(&plan, target)?.clone();
    let workspace = BuildWorkspace::create(&paths.work_root, executor.purge_identity())?;
    source.fetch_source(&plan, &workspace.download)?;
    let archive = workspace.download.join(&plan.plan.source.archive.file);
    crate::verify_artifact(
        File::open(&archive).map_err(|source| io_error(&archive, source))?,
        plan.plan.source.archive.size,
        &plan.plan.source.archive.sha256,
    )?;
    let source_root = extract_source_archive(&archive, &workspace.source, &plan.plan)?;
    let actual_context = builder_context_sha256(&source_root)?;
    if actual_context != selected.builder_context_sha256 {
        return Err(LocalBuildError::ManifestPlanMismatch(
            "builder.context_sha256",
        ));
    }
    executor.build_twice(&BuildRequest {
        workspace_root: &workspace.root,
        source_root: &source_root,
        output_a: &workspace.output_a,
        output_b: &workspace.output_b,
        plan: &plan.plan,
        target: &selected,
    })?;
    compare_build_outputs(&workspace.output_a, &workspace.output_b)?;
    let bundle =
        validated_local_bundle(contract, target, &plan.plan, &selected, &workspace.output_a)?;
    let cached = acquisition::publish_local_build(
        &bundle,
        &workspace.output_a,
        contract,
        target,
        &paths.acquisition,
    )?;
    workspace.cleanup()?;
    Ok(cached)
}

fn builder_context_sha256(source_root: &Path) -> LocalBuildResult<String> {
    let context = source_root.join("tools/kernel-builder");
    let mut lines = Vec::new();
    for name in ["Containerfile", "build-module.sh", "pacman.conf"] {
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
    selected: &LocalBuildTargetPlan,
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
    selected: &LocalBuildTargetPlan,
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
            manifest.target.headers.package == selected.kernel.headers_package,
            "target.headers.package",
        ),
        (
            manifest.target.headers.version == selected.kernel.headers_version,
            "target.headers.version",
        ),
        (
            manifest.target.headers.sha256 == selected.kernel.headers_sha256,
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
        (manifest.toolchain == selected.toolchain, "toolchain"),
        (
            manifest.builder.base_image == selected.builder.base_image,
            "builder.base_image",
        ),
        (
            manifest.builder.context_sha256 == selected.builder_context_sha256,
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
    source: PathBuf,
    output_a: PathBuf,
    output_b: PathBuf,
    active: bool,
}

#[derive(Serialize)]
struct BuildWorkspaceReceipt {
    schema: u32,
    kind: &'static str,
    build_uid: u32,
    build_gid: u32,
}

impl BuildWorkspace {
    fn create(work_root: &Path, purge_identity: (u32, u32)) -> LocalBuildResult<Self> {
        ensure_private_directory(work_root)?;
        for _ in 0..MAX_BUILD_WORKSPACES {
            let sequence = BUILD_WORKSPACE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let root = work_root.join(format!(".build-{}-{sequence}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => {
                    let download = root.join("download");
                    let source = root.join("source");
                    let output_a = root.join("output-a");
                    let output_b = root.join("output-b");
                    for path in [&download, &source, &output_a, &output_b] {
                        DirBuilder::new()
                            .mode(0o700)
                            .create(path)
                            .map_err(|source| io_error(path, source))?;
                    }
                    write_workspace_receipt(&root, purge_identity)?;
                    return Ok(Self {
                        root,
                        download,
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
            let _ = require_root_owned_tree(&self.root).and_then(|()| {
                fs::remove_dir_all(&self.root).map_err(|source| io_error(&self.root, source))
            });
        }
    }
}

pub struct OciBuildExecutor {
    setpriv: PathBuf,
    podman: PathBuf,
    remove: PathBuf,
    user: BuildUser,
}

impl OciBuildExecutor {
    pub fn new(engine: ContainerEngine, user: BuildUser) -> LocalBuildResult<Self> {
        if engine != ContainerEngine::Podman {
            return Err(LocalBuildError::UnsupportedContainerEngine);
        }
        Ok(Self {
            setpriv: secure_executable("setpriv")?,
            podman: secure_executable("podman")?,
            remove: secure_executable("rm")?,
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
            .arg("--root")
            .arg(oci_root.join("storage"))
            .arg("--runroot")
            .arg(oci_root.join("runroot"))
            .arg("--tmpdir")
            .arg(&temporary)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit());
        command
    }

    fn build_image(&self, request: &BuildRequest<'_>, oci_root: &Path) -> LocalBuildResult<String> {
        let target = request.target;
        let image_tag = format!("localhost/ds5bridge-kernel-builder:{}", target.id);
        let context = request.source_root.join("tools/kernel-builder");
        let mut command = self.command(oci_root);
        command
            .arg("build")
            .arg("--pull=always")
            .arg("--file")
            .arg(context.join("Containerfile"))
            .arg("--build-arg")
            .arg(format!("BASE_IMAGE={}", target.builder.base_image))
            .arg("--build-arg")
            .arg(format!(
                "HOLO_KEYRING_URL={}",
                target.builder.holo_keyring_url
            ))
            .arg("--build-arg")
            .arg(format!(
                "HOLO_KEYRING_SHA256={}",
                target.builder.holo_keyring_sha256
            ))
            .arg("--build-arg")
            .arg(format!("GCC_VERSION={}", target.toolchain.gcc))
            .arg("--build-arg")
            .arg(format!("BINUTILS_VERSION={}", target.toolchain.binutils))
            .arg("--build-arg")
            .arg(format!("MAKE_VERSION={}", target.toolchain.make))
            .arg("--build-arg")
            .arg(format!("PAHOLE_VERSION={}", target.toolchain.pahole))
            .arg("--build-arg")
            .arg(format!("PYTHON_VERSION={}", target.toolchain.python))
            .arg("--build-arg")
            .arg(format!("HEADERS_PACKAGE={}", target.kernel.headers_package))
            .arg("--build-arg")
            .arg(format!("HEADERS_VERSION={}", target.kernel.headers_version))
            .arg("--build-arg")
            .arg(format!("HEADERS_SHA256={}", target.kernel.headers_sha256))
            .arg("--build-arg")
            .arg(format!("KERNEL_RELEASE={}", target.kernel.release))
            .arg("--label")
            .arg(format!("org.ds5bridge.kernel-target={}", target.id))
            .arg("--label")
            .arg(format!(
                "org.ds5bridge.target-lock-sha256={}",
                target.lock_sha256
            ))
            .arg("--label")
            .arg(format!(
                "org.ds5bridge.builder-context-sha256={}",
                target.builder_context_sha256
            ))
            .arg("--tag")
            .arg(&image_tag)
            .arg(&context)
            .stdout(Stdio::inherit());
        run_bounded(&mut command, "builder-image", BUILD_IMAGE_TIMEOUT)?;
        Ok(image_tag)
    }

    fn compile_once(
        &self,
        request: &BuildRequest<'_>,
        oci_root: &Path,
        image: &str,
        stream_path: &Path,
        output_directory: &Path,
    ) -> LocalBuildResult<()> {
        let stream = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(stream_path)
            .map_err(|source| io_error(stream_path, source))?;
        let target = request.target;
        let source_volume = format!("{}:/src:ro", request.source_root.display());
        let mut command = self.command(oci_root);
        command
            .arg("run")
            .arg("--rm")
            .arg("--network=none")
            .arg("--read-only")
            .arg("--cap-drop=all")
            .arg("--security-opt=no-new-privileges")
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
            .arg(format!("HEADERS_PACKAGE={}", target.kernel.headers_package))
            .arg("--env")
            .arg(format!("HEADERS_VERSION={}", target.kernel.headers_version))
            .arg("--env")
            .arg(format!("HEADERS_SHA256={}", target.kernel.headers_sha256))
            .arg("--env")
            .arg(format!("TARGET_SHA256={}", target.lock_sha256))
            .arg("--env")
            .arg(format!("BUILDER_BASE_IMAGE={}", target.builder.base_image))
            .arg("--env")
            .arg(format!(
                "BUILDER_CONTEXT_SHA256={}",
                target.builder_context_sha256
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
            .arg(image)
            .stdout(Stdio::from(stream));
        run_bounded(&mut command, "offline-compile", COMPILE_TIMEOUT)?;
        File::open(stream_path)
            .and_then(|file| file.sync_all())
            .map_err(|source| io_error(stream_path, source))?;
        extract_artifact_stream(stream_path, output_directory)
    }

    fn prepare_user_storage(&self, request: &BuildRequest<'_>) -> LocalBuildResult<PathBuf> {
        make_source_read_only(request.source_root)?;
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
        fs::set_permissions(request.workspace_root, fs::Permissions::from_mode(0o711))
            .map_err(|source| io_error(request.workspace_root, source))?;
        let root = request.workspace_root.join("oci-user");
        DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(|source| io_error(&root, source))?;
        for name in ["home", "runtime", "tmp", "storage", "runroot"] {
            let path = root.join(name);
            DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .map_err(|source| io_error(&path, source))?;
            std::os::unix::fs::chown(&path, Some(self.user.uid), Some(self.user.gid))
                .map_err(|source| io_error(&path, source))?;
        }
        std::os::unix::fs::chown(&root, Some(self.user.uid), Some(self.user.gid))
            .map_err(|source| io_error(&root, source))?;
        Ok(root)
    }

    fn cleanup_user_storage(&self, workspace_root: &Path, oci_root: &Path) -> LocalBuildResult<()> {
        let metadata =
            fs::symlink_metadata(oci_root).map_err(|source| io_error(oci_root, source))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != self.user.uid
            || metadata.mode() & 0o077 != 0
            || oci_root.parent() != Some(workspace_root)
        {
            return Err(LocalBuildError::UnsafeDirectory(oci_root.to_owned()));
        }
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
            .arg(&self.remove)
            .arg("--recursive")
            .arg("--force")
            .arg("--one-file-system")
            .arg("--")
            .arg(oci_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        run_bounded(&mut command, "builder-cleanup", Duration::from_secs(120))?;
        if fs::symlink_metadata(oci_root).is_ok() {
            return Err(LocalBuildError::UnsafeDirectory(oci_root.to_owned()));
        }
        fs::set_permissions(workspace_root, fs::Permissions::from_mode(0o700))
            .map_err(|source| io_error(workspace_root, source))?;
        Ok(())
    }
}

impl BuildExecutor for OciBuildExecutor {
    fn purge_identity(&self) -> (u32, u32) {
        (self.user.uid, self.user.gid)
    }

    fn build_twice(&mut self, request: &BuildRequest<'_>) -> LocalBuildResult<()> {
        let oci_root = self.prepare_user_storage(request)?;
        let result = (|| {
            let image = self.build_image(request, &oci_root)?;
            self.compile_once(
                request,
                &oci_root,
                &image,
                &request.workspace_root.join("artifact-a.tar"),
                request.output_a,
            )?;
            self.compile_once(
                request,
                &oci_root,
                &image,
                &request.workspace_root.join("artifact-b.tar"),
                request.output_b,
            )
        })();
        let cleanup = self.cleanup_user_storage(request.workspace_root, &oci_root);
        match (result, cleanup) {
            (Err(error), _) => Err(error),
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
    let mut child = command
        .spawn()
        .map_err(|source| io_error(command.get_program().as_ref(), source))?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|source| io_error(command.get_program().as_ref(), source))?
        {
            return if status.success() {
                Ok(())
            } else {
                Err(LocalBuildError::CommandFailed { phase, status })
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(LocalBuildError::CommandTimeout(phase));
        }
        thread::sleep(PROCESS_POLL_INTERVAL);
    }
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

fn ensure_private_directory(path: &Path) -> LocalBuildResult<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|source| io_error(path, source))?;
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
    let key = crate::verify_with_trusted_key(contract, payload, encoded_signature)?.to_owned();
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
    if plan.targets.is_empty() {
        return Err(LocalBuildError::InvalidPlan("targets"));
    }
    let mut ids = BTreeSet::new();
    let mut identities = BTreeSet::new();
    for target in &plan.targets {
        if !safe_name(&target.id) || !safe_name(&target.stream) {
            return Err(LocalBuildError::InvalidPlan("targets.name"));
        }
        if !ids.insert(target.id.as_str()) {
            return Err(LocalBuildError::DuplicateTarget(target.id.clone()));
        }
        if !identities.insert((target.architecture.as_str(), target.kernel.release.as_str())) {
            return Err(LocalBuildError::DuplicateTarget(format!(
                "{}/{}",
                target.architecture, target.kernel.release
            )));
        }
        validate_target(target)?;
    }
    Ok(())
}

pub fn select_target<'a>(
    verified: &'a VerifiedLocalBuildPlan,
    target: &Target,
) -> LocalBuildResult<&'a LocalBuildTargetPlan> {
    let mut matches = verified.plan.targets.iter().filter(|candidate| {
        candidate.architecture == target.architecture
            && candidate.kernel.release == target.kernel_release
    });
    let selected = matches.next().ok_or_else(|| LocalBuildError::NoTarget {
        architecture: target.architecture.clone(),
        kernel_release: target.kernel_release.clone(),
    })?;
    if matches.next().is_some() {
        return Err(LocalBuildError::DuplicateTarget(format!(
            "{}/{}",
            target.architecture, target.kernel_release
        )));
    }
    Ok(selected)
}

fn validate_target(target: &LocalBuildTargetPlan) -> LocalBuildResult<()> {
    if !matches!(target.architecture.as_str(), "x86_64" | "aarch64")
        || !safe_value(&target.kernel.release, 256)
        || target.kernel.release.chars().any(char::is_whitespace)
        || !lower_hex(&target.lock_sha256, 64)
        || !safe_name(&target.kernel.package)
        || !safe_name(&target.kernel.headers_package)
        || !safe_value(&target.kernel.version, 256)
        || !safe_value(&target.kernel.headers_version, 256)
        || !lower_hex(&target.kernel.headers_sha256, 64)
        || !lower_hex(&target.builder.holo_keyring_sha256, 64)
        || !lower_hex(&target.builder_context_sha256, 64)
    {
        return Err(LocalBuildError::InvalidPlan("targets"));
    }
    for value in [
        target.toolchain.gcc.as_str(),
        target.toolchain.binutils.as_str(),
        target.toolchain.make.as_str(),
        target.toolchain.pahole.as_str(),
        target.toolchain.python.as_str(),
    ] {
        if !safe_value(value, 256) || value.is_empty() {
            return Err(LocalBuildError::InvalidPlan("targets.toolchain"));
        }
    }
    validate_builder_image(&target.builder.base_image)?;
    validate_keyring_url(&target.builder.holo_keyring_url)?;
    Ok(())
}

fn validate_builder_image(value: &str) -> LocalBuildResult<()> {
    let Some((name, digest)) = value.rsplit_once("@sha256:") else {
        return Err(LocalBuildError::InvalidPlan("targets.builder.base_image"));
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

fn validate_keyring_url(value: &str) -> LocalBuildResult<()> {
    let url = url::Url::parse(value)
        .map_err(|_| LocalBuildError::InvalidPlan("targets.builder.holo_keyring_url"))?;
    if url.scheme() != "https"
        || url.host_str() != Some("steamdeck-packages.steamos.cloud")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(LocalBuildError::InvalidPlan(
            "targets.builder.holo_keyring_url",
        ));
    }
    Ok(())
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
        "kernel/targets/targets.json",
        "tools/kernel-builder/Containerfile",
        "tools/kernel-builder/build-module.sh",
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

#[cfg(test)]
mod tests {
    use super::*;
    use object::write::Object as WriteObject;
    use object::{Architecture, BinaryFormat, Endianness, SectionKind};
    use std::cell::Cell;
    use std::io::Write;
    use std::process::Command;
    use std::rc::Rc;

    fn plan(contract: &Contract, archive: &Path, revision: &str) -> LocalBuildPlan {
        LocalBuildPlan {
            schema: 1,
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
            targets: vec![LocalBuildTargetPlan {
                id: "test-target".into(),
                stream: "test".into(),
                architecture: "x86_64".into(),
                lock_sha256: "a".repeat(64),
                kernel: LocalBuildKernel {
                    package: "linux-test".into(),
                    version: "1-1".into(),
                    release: "6.16.12-test".into(),
                    headers_package: "linux-test-headers".into(),
                    headers_version: "1-1".into(),
                    headers_sha256: "b".repeat(64),
                },
                toolchain: ManifestToolchain {
                    gcc: "15.1-1".into(),
                    binutils: "2.45-1".into(),
                    make: "4.4-1".into(),
                    pahole: "1.30-1".into(),
                    python: "3.13-1".into(),
                },
                builder: LocalBuildBuilder {
                    base_image: format!("docker.io/library/archlinux@sha256:{}", "c".repeat(64)),
                    holo_keyring_url:
                        "https://steamdeck-packages.steamos.cloud/test/keyring.pkg.tar.zst".into(),
                    holo_keyring_sha256: "d".repeat(64),
                },
                builder_context_sha256: "e".repeat(64),
            }],
        }
    }

    fn source_package(root: &Path, contract: &Contract) -> (LocalBuildPlan, Vec<u8>) {
        let repository = root.join("source-repository");
        let files = [
            ("kernel/bundle.json", "{}"),
            ("kernel/targets/targets.json", "{}"),
            ("tools/kernel-builder/Containerfile", "FROM scratch\n"),
            ("tools/kernel-builder/build-module.sh", "#!/bin/sh\n"),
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
        value.targets[0].builder_context_sha256 = builder_context_sha256(&repository).unwrap();
        (value, fs::read(archive_path).unwrap())
    }

    #[derive(Clone)]
    struct FakeSource {
        plan: VerifiedLocalBuildPlan,
        archive: Vec<u8>,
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
    }

    struct FakeExecutor {
        stage: u32,
        change_second: bool,
        calls: Rc<Cell<u32>>,
    }

    impl BuildExecutor for FakeExecutor {
        fn build_twice(&mut self, request: &BuildRequest<'_>) -> LocalBuildResult<()> {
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
                    package: selected.kernel.headers_package.clone(),
                    version: selected.kernel.headers_version.clone(),
                    sha256: selected.kernel.headers_sha256.clone(),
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
            toolchain: selected.toolchain.clone(),
            builder: crate::ManifestBuilder {
                base_image: selected.builder.base_image.clone(),
                context_sha256: selected.builder_context_sha256.clone(),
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
    fn exact_signed_plan_target_is_selected_and_nearby_targets_are_rejected() {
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
            signing_key_id: "release-2026-07".into(),
        };
        assert_eq!(
            select_target(
                &verified,
                &Target {
                    architecture: "x86_64".into(),
                    kernel_release: "6.16.12-test".into(),
                }
            )
            .unwrap()
            .id,
            "test-target"
        );
        assert!(matches!(
            select_target(
                &verified,
                &Target {
                    architecture: "x86_64".into(),
                    kernel_release: "6.16.12-test-extra".into(),
                }
            ),
            Err(LocalBuildError::NoTarget { .. })
        ));
    }

    #[test]
    fn podman_is_always_started_after_clearing_inherited_root_groups() {
        let executor = OciBuildExecutor {
            setpriv: "/usr/bin/setpriv".into(),
            podman: "/usr/bin/podman".into(),
            remove: "/usr/bin/rm".into(),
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
        let work_root = root.path().join("builds");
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
    fn canonical_local_build_is_reproduced_published_and_selected() {
        let root = tempfile::tempdir().unwrap();
        let contract = Contract::embedded().unwrap();
        let (plan, archive) = source_package(root.path(), &contract);
        let target = Target {
            architecture: plan.targets[0].architecture.clone(),
            kernel_release: plan.targets[0].kernel.release.clone(),
        };
        let source = FakeSource {
            plan: VerifiedLocalBuildPlan {
                plan,
                sha256: "f".repeat(64),
                signing_key_id: "release-2026-07".into(),
            },
            archive,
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
            root.path().join("work"),
        );

        let cached =
            install_local_build_with(&source, &mut executor, &contract, &target, &paths).unwrap();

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
        assert!(fs::read_dir(&paths.work_root).unwrap().next().is_none());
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
            let target = Target {
                architecture: plan.targets[0].architecture.clone(),
                kernel_release: plan.targets[0].kernel.release.clone(),
            };
            let source = FakeSource {
                plan: VerifiedLocalBuildPlan {
                    plan,
                    sha256: "f".repeat(64),
                    signing_key_id: "release-2026-07".into(),
                },
                archive,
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
                root.path().join("work"),
            );

            let error =
                install_local_build_with(&source, &mut executor, &contract, &target, &paths)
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
