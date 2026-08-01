//! Fail-closed removal of manager-owned kernel delivery state.
//!
//! Removal first validates the complete kernel subtree and records every inode
//! it intends to unlink. Unknown schemas, names, links, owners, modes and
//! special files stop the transaction before mutation. Rootless Podman storage
//! is the sole opaque subtree: the recorded build uid empties it, then root
//! revalidates and removes only the empty top directory, never its contents.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rustix::fs::{open, Mode, OFlags};
use serde::{Deserialize, Serialize};

use crate::artifact::{self, MAX_COMPRESSED_MODULE_SIZE, MAX_UNCOMPRESSED_MODULE_SIZE};
use crate::rootless_path::{BuildTraversalGuard, TraversalError};
use crate::rootless_podman;
use crate::{load_state, Contract, Error as ManagerError, StateLock};

const MAX_JSON_SIZE: u64 = 1024 * 1024;
const MAX_BUILD_ARCHIVE_SIZE: u64 = 64 * 1024 * 1024;
const MAX_BUILD_ENTRY_SIZE: u64 = 32 * 1024 * 1024;
const MAX_BUILD_TREE_SIZE: u64 = 256 * 1024 * 1024;
const MAX_BUILDER_ARCHIVE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const MAX_BUILDER_UNCOMPRESSED_SIZE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_HEADERS_ARCHIVE_SIZE: u64 = 1024 * 1024 * 1024;
const MAX_HEADERS_STREAM_SIZE: u64 = MAX_HEADERS_ARCHIVE_SIZE + 1024 * 1024;
const MAX_BUILD_ENTRIES: usize = 16 * 1024;
const BUILD_WORKSPACE_SCHEMA: u32 = 1;
const BUILDER_CACHE_SCHEMA: u32 = 1;
const OCI_PRIVATE_DIRECTORIES: [&str; 5] = ["home", "runtime", "tmp", "storage", "runroot"];

const BUILD_OUTPUT_FILES: [&str; 6] = [
    "SHA256SUMS",
    "ds5bridge_gadget.ko",
    "ds5bridge_gadget.ko.zst",
    "ds5bridge_vhci.ko",
    "ds5bridge_vhci.ko.zst",
    "manifest.json",
];

#[derive(Debug, Clone)]
pub struct CleanupPaths {
    pub state_path: PathBuf,
    pub cache_root: PathBuf,
    pub download_root: PathBuf,
    pub legacy_build_root: PathBuf,
    pub scratch_root: PathBuf,
}

impl CleanupPaths {
    pub fn new(
        state_path: impl Into<PathBuf>,
        cache_root: impl Into<PathBuf>,
        download_root: impl Into<PathBuf>,
        legacy_build_root: impl Into<PathBuf>,
        scratch_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            state_path: state_path.into(),
            cache_root: cache_root.into(),
            download_root: download_root.into(),
            legacy_build_root: legacy_build_root.into(),
            scratch_root: scratch_root.into(),
        }
    }

    fn kernel_root(&self) -> CleanupResult<&Path> {
        let state_directory = self
            .state_path
            .parent()
            .filter(|path| path.file_name().and_then(|name| name.to_str()) == Some("state"))
            .ok_or(CleanupError::InvalidLayout)?;
        if self.state_path.file_name().and_then(|name| name.to_str()) != Some("state.json") {
            return Err(CleanupError::InvalidLayout);
        }
        let root = state_directory
            .parent()
            .ok_or(CleanupError::InvalidLayout)?;
        for (path, name) in [
            (&self.cache_root, "cache"),
            (&self.download_root, "downloads"),
            (&self.legacy_build_root, "builds"),
        ] {
            if path.parent() != Some(root)
                || path.file_name().and_then(|value| value.to_str()) != Some(name)
            {
                return Err(CleanupError::InvalidLayout);
            }
        }
        Ok(root)
    }

    fn scratch_parent(&self) -> CleanupResult<&Path> {
        if self.scratch_root.file_name().and_then(|name| name.to_str()) != Some("kernel-builds") {
            return Err(CleanupError::InvalidLayout);
        }
        self.scratch_root
            .parent()
            .filter(|path| path.file_name().and_then(|name| name.to_str()) == Some("ds5bridge"))
            .ok_or(CleanupError::InvalidLayout)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupProgress {
    ValidatingState,
    ValidatingCache,
    ValidatingResidue,
    RemovingUserStorage,
    RemovingFiles,
    Finalizing,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub cache_entries: usize,
    pub builder_cache_entries: usize,
    pub download_workspaces: usize,
    pub build_workspaces: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum CleanupError {
    #[error("kernel cleanup paths do not describe the fixed manager layout")]
    InvalidLayout,
    #[error("kernel state still records a pending or loaded attempt for the current boot")]
    ActiveAttempt,
    #[error("unsafe or unexpected manager-owned kernel path: {0}")]
    UnsafePath(PathBuf),
    #[error("kernel cleanup I/O at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("kernel manager state is invalid: {0}")]
    State(#[from] ManagerError),
    #[error("kernel cache is invalid: {0}")]
    Cache(#[from] artifact::PreparationError),
    #[error("local-build workspace receipt is invalid: {0}")]
    WorkspaceReceipt(#[from] serde_json::Error),
    #[error("cannot remove rootless build storage: {0}")]
    OpaqueCleanup(String),
}

impl CleanupError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidLayout | Self::UnsafePath(_) => "kernel_cleanup_unsafe",
            Self::ActiveAttempt => "kernel_cleanup_active_attempt",
            Self::State(_) => "kernel_state_invalid",
            Self::Cache(_) => "kernel_cache_invalid",
            Self::WorkspaceReceipt(_) => "kernel_build_state_invalid",
            Self::Io { .. } | Self::OpaqueCleanup(_) => "kernel_cleanup_failed",
        }
    }
}

pub type CleanupResult<T> = Result<T, CleanupError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    File,
    Directory,
    OpaqueDirectory,
}

#[derive(Debug, Clone)]
struct PlannedNode {
    path: PathBuf,
    device: u64,
    inode: u64,
    kind: NodeKind,
}

#[derive(Debug, Clone)]
struct OpaqueTree {
    node: PlannedNode,
    manager_uid: u32,
    uid: u32,
    gid: u32,
}

#[derive(Debug, Default)]
struct Plan {
    files: Vec<PlannedNode>,
    directories: Vec<PlannedNode>,
    opaque: Vec<OpaqueTree>,
    report: CleanupReport,
}

struct Planner<'a> {
    owner: u32,
    contract: &'a Contract,
    plan: Plan,
}

impl<'a> Planner<'a> {
    fn new(contract: &'a Contract) -> Self {
        Self {
            owner: rustix::process::geteuid().as_raw(),
            contract,
            plan: Plan::default(),
        }
    }

    fn metadata(&self, path: &Path) -> CleanupResult<fs::Metadata> {
        fs::symlink_metadata(path).map_err(|source| io_error(path, source))
    }

    fn directory(&self, path: &Path, owner: u32, modes: &[u32]) -> CleanupResult<fs::Metadata> {
        let metadata = self.metadata(path)?;
        let mode = metadata.permissions().mode() & 0o7777;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != owner
            || metadata.mode() & 0o6000 != 0
            || metadata.mode() & 0o022 != 0
            || !modes.contains(&mode)
        {
            return Err(CleanupError::UnsafePath(path.to_owned()));
        }
        Ok(metadata)
    }

    fn record_directory(&mut self, path: &Path, metadata: &fs::Metadata) {
        self.plan
            .directories
            .push(node(path, metadata, NodeKind::Directory));
    }

    fn file(&mut self, path: &Path, modes: &[u32], maximum: u64) -> CleanupResult<Vec<u8>> {
        let descriptor = open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|source| io_error(path, source.into()))?;
        let mut file = File::from(descriptor);
        let metadata = file.metadata().map_err(|source| io_error(path, source))?;
        let mode = metadata.permissions().mode() & 0o7777;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != self.owner
            || metadata.nlink() != 1
            || metadata.mode() & 0o6000 != 0
            || metadata.mode() & 0o022 != 0
            || !modes.contains(&mode)
            || metadata.len() > maximum
        {
            return Err(CleanupError::UnsafePath(path.to_owned()));
        }
        let mut contents = Vec::with_capacity(metadata.len() as usize);
        file.by_ref()
            .take(maximum + 1)
            .read_to_end(&mut contents)
            .map_err(|source| io_error(path, source))?;
        if contents.len() as u64 != metadata.len() || contents.len() as u64 > maximum {
            return Err(CleanupError::UnsafePath(path.to_owned()));
        }
        self.plan.files.push(node(path, &metadata, NodeKind::File));
        Ok(contents)
    }

    fn file_without_contents(
        &mut self,
        path: &Path,
        modes: &[u32],
        maximum: u64,
    ) -> CleanupResult<fs::Metadata> {
        let descriptor = open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|source| io_error(path, source.into()))?;
        let file = File::from(descriptor);
        let metadata = file.metadata().map_err(|source| io_error(path, source))?;
        let mode = metadata.permissions().mode() & 0o7777;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != self.owner
            || metadata.nlink() != 1
            || metadata.mode() & 0o6000 != 0
            || metadata.mode() & 0o022 != 0
            || !modes.contains(&mode)
            || metadata.len() == 0
            || metadata.len() > maximum
        {
            return Err(CleanupError::UnsafePath(path.to_owned()));
        }
        self.plan.files.push(node(path, &metadata, NodeKind::File));
        Ok(metadata)
    }

    fn entries(&self, path: &Path) -> CleanupResult<Vec<(String, PathBuf)>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path).map_err(|source| io_error(path, source))? {
            let entry = entry.map_err(|source| io_error(path, source))?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| CleanupError::UnsafePath(entry.path()))?;
            if !safe_name(&name) {
                return Err(CleanupError::UnsafePath(entry.path()));
            }
            entries.push((name, entry.path()));
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(entries)
    }

    fn validate_state(
        &mut self,
        paths: &CleanupPaths,
        lock: &StateLock,
        current_identity: Option<(&str, &str)>,
    ) -> CleanupResult<()> {
        let state = load_state(&paths.state_path)?;
        if state.pending_attempt.is_some() || state.loaded_attempt.is_some() {
            let Some((current_boot_id, current_kernel_release)) =
                current_identity.filter(|(boot_id, kernel_release)| {
                    !boot_id.is_empty() && !kernel_release.is_empty()
                })
            else {
                return Err(CleanupError::ActiveAttempt);
            };
            if state
                .pending_attempt
                .iter()
                .chain(state.loaded_attempt.iter())
                .any(|attempt| {
                    attempt.boot_id == current_boot_id
                        && attempt.kernel_release == current_kernel_release
                })
            {
                return Err(CleanupError::ActiveAttempt);
            }
        }
        let directory = paths
            .state_path
            .parent()
            .ok_or(CleanupError::InvalidLayout)?;
        let metadata = self.directory(directory, self.owner, &[0o700])?;
        let expected_lock = lock.path();
        for (name, path) in self.entries(directory)? {
            match name.as_str() {
                "state.json" => {
                    self.file(&path, &[0o600], MAX_JSON_SIZE)?;
                }
                ".state.json.lock" if path == expected_lock => {
                    if !self.file(&path, &[0o600], 0)?.is_empty() {
                        return Err(CleanupError::UnsafePath(path));
                    }
                }
                _ if state_temporary_name(&name) => {
                    self.file(&path, &[0o600], MAX_JSON_SIZE)?;
                }
                _ => return Err(CleanupError::UnsafePath(path)),
            }
        }
        self.record_directory(directory, &metadata);
        Ok(())
    }

    fn validate_cache(&mut self, root: &Path) -> CleanupResult<()> {
        let metadata = self.directory(root, self.owner, &[0o700])?;
        let allowed_staging: BTreeSet<_> = self
            .contract
            .bundle
            .modules
            .iter()
            .map(|module| module.uncompressed_artifact_file.as_str())
            .chain(std::iter::once("receipt.json"))
            .collect();
        for (name, path) in self.entries(root)? {
            if lower_hex_64(&name) {
                let cached = artifact::load_cached_bundle_for_cleanup(&path, self.contract, true)?;
                self.plan_cache_files(&cached)?;
                self.plan.report.cache_entries += 1;
            } else if staging_name(&name, ".incoming-") {
                let directory_metadata = self.directory(&path, self.owner, &[0o700])?;
                let entries = self.entries(&path)?;
                if entries
                    .iter()
                    .any(|(entry, _)| !allowed_staging.contains(entry.as_str()))
                {
                    return Err(CleanupError::UnsafePath(path));
                }
                if entries.iter().any(|(entry, _)| entry == "receipt.json") {
                    let cached =
                        artifact::load_cached_bundle_for_cleanup(&path, self.contract, false)?;
                    self.plan_cache_files(&cached)?;
                } else {
                    for (_, file) in entries {
                        self.file(&file, &[0o600], MAX_UNCOMPRESSED_MODULE_SIZE)?;
                    }
                    self.record_directory(&path, &directory_metadata);
                }
            } else {
                return Err(CleanupError::UnsafePath(path));
            }
        }
        self.record_directory(root, &metadata);
        Ok(())
    }

    fn plan_cache_files(&mut self, cached: &artifact::CachedBundle) -> CleanupResult<()> {
        let metadata = self.directory(&cached.path, self.owner, &[0o700])?;
        self.file(&cached.path.join("receipt.json"), &[0o600], MAX_JSON_SIZE)?;
        for (module, prepared) in cached.bundle.modules.iter().zip(&cached.modules) {
            let contents = self.file(&prepared.path, &[0o600], MAX_UNCOMPRESSED_MODULE_SIZE)?;
            if contents.len() as u64 != module.uncompressed_size {
                return Err(CleanupError::UnsafePath(prepared.path.clone()));
            }
        }
        self.record_directory(&cached.path, &metadata);
        Ok(())
    }

    fn validate_downloads(&mut self, root: &Path) -> CleanupResult<()> {
        let metadata = self.directory(root, self.owner, &[0o700])?;
        let allowed: BTreeSet<_> = self
            .contract
            .bundle
            .modules
            .iter()
            .map(|module| module.artifact_file.as_str())
            .collect();
        for (name, path) in self.entries(root)? {
            if !staging_name(&name, ".download-") {
                return Err(CleanupError::UnsafePath(path));
            }
            let staging_metadata = self.directory(&path, self.owner, &[0o700])?;
            for (entry, file) in self.entries(&path)? {
                if !allowed.contains(entry.as_str()) {
                    return Err(CleanupError::UnsafePath(file));
                }
                self.file(&file, &[0o600], MAX_COMPRESSED_MODULE_SIZE)?;
            }
            self.record_directory(&path, &staging_metadata);
            self.plan.report.download_workspaces += 1;
        }
        self.record_directory(root, &metadata);
        Ok(())
    }

    fn validate_builds(&mut self, root: &Path) -> CleanupResult<()> {
        let metadata = self.directory(root, self.owner, &[0o700, 0o711])?;
        for (name, path) in self.entries(root)? {
            if !staging_name(&name, ".build-") {
                return Err(CleanupError::UnsafePath(path));
            }
            self.validate_build_workspace(&path)?;
            self.plan.report.build_workspaces += 1;
        }
        self.record_directory(root, &metadata);
        Ok(())
    }

    fn validate_builder_cache(&mut self, root: &Path) -> CleanupResult<()> {
        let metadata = self.directory(root, self.owner, &[0o700])?;
        for (name, path) in self.entries(root)? {
            if name.len() != 64
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(CleanupError::UnsafePath(path));
            }
            let entry_metadata = self.directory(&path, self.owner, &[0o700])?;
            let entries = self.entries(&path)?;
            let names: BTreeSet<_> = entries.iter().map(|(name, _)| name.as_str()).collect();
            let allowed = BTreeSet::from([
                "receipt.json",
                "ds5bridge-steamos-builder-x86_64.oci.tar.zst",
            ]);
            if !names.is_subset(&allowed)
                || (names.contains("ds5bridge-steamos-builder-x86_64.oci.tar.zst")
                    && !names.contains("receipt.json"))
            {
                return Err(CleanupError::UnsafePath(path));
            }
            if names.contains("receipt.json") {
                let receipt_path = path.join("receipt.json");
                let receipt: BuilderCacheReceipt = serde_json::from_slice(&self.file(
                    &receipt_path,
                    &[0o600, 0o400],
                    MAX_JSON_SIZE,
                )?)?;
                if receipt.schema != BUILDER_CACHE_SCHEMA
                    || receipt.kind != "ds5bridge_steamos_builder"
                    || receipt.provider != "steamos"
                    || receipt.architecture != "x86_64"
                    || receipt.file != "ds5bridge-steamos-builder-x86_64.oci.tar.zst"
                    || receipt.sha256 != name
                    || receipt.size == 0
                    || receipt.size > MAX_BUILDER_ARCHIVE_SIZE
                    || receipt.uncompressed_size == 0
                    || receipt.uncompressed_size > MAX_BUILDER_UNCOMPRESSED_SIZE
                    || !lower_hex_64(&receipt.uncompressed_sha256)
                {
                    return Err(CleanupError::UnsafePath(receipt_path));
                }
                if names.contains("ds5bridge-steamos-builder-x86_64.oci.tar.zst") {
                    let archive = path.join(&receipt.file);
                    let archive_metadata = self.file_without_contents(
                        &archive,
                        &[0o600, 0o400],
                        MAX_BUILDER_ARCHIVE_SIZE,
                    )?;
                    if archive_metadata.len() != receipt.size {
                        return Err(CleanupError::UnsafePath(archive));
                    }
                }
            }
            self.record_directory(&path, &entry_metadata);
            self.plan.report.builder_cache_entries += 1;
        }
        self.record_directory(root, &metadata);
        Ok(())
    }

    fn validate_build_workspace(&mut self, root: &Path) -> CleanupResult<()> {
        let metadata = self.directory(root, self.owner, &[0o700, 0o711])?;
        let entries = self.entries(root)?;
        let names: BTreeSet<_> = entries.iter().map(|(name, _)| name.as_str()).collect();
        let allowed = BTreeSet::from([
            "workspace.json",
            "download",
            "builder",
            "headers",
            "source",
            "output-a",
            "output-b",
            "artifact-a.tar",
            "artifact-b.tar",
            "headers.tar",
            "oci-user",
        ]);
        if !names.is_subset(&allowed) || !names.contains("workspace.json") {
            return Err(CleanupError::UnsafePath(root.to_owned()));
        }
        let receipt_path = root.join("workspace.json");
        let receipt: BuildWorkspaceReceipt =
            serde_json::from_slice(&self.file(&receipt_path, &[0o600], MAX_JSON_SIZE)?)?;
        if receipt.schema != BUILD_WORKSPACE_SCHEMA || receipt.kind != "ds5bridge_local_build" {
            return Err(CleanupError::UnsafePath(receipt_path));
        }

        if names.contains("download") {
            self.validate_build_download(&root.join("download"))?;
        }
        if names.contains("builder") {
            self.validate_build_builder(&root.join("builder"))?;
        }
        if names.contains("headers") {
            self.validate_build_headers(&root.join("headers"))?;
        }
        let mut entry_count = 0usize;
        let mut total_size = 0u64;
        if names.contains("source") {
            self.validate_build_tree(&root.join("source"), &mut entry_count, &mut total_size)?;
        }
        for name in ["output-a", "output-b"] {
            if names.contains(name) {
                self.validate_build_output(&root.join(name))?;
            }
        }
        for name in ["artifact-a.tar", "artifact-b.tar"] {
            let path = root.join(name);
            if names.contains(name) {
                self.file(&path, &[0o600], MAX_BUILD_ARCHIVE_SIZE)?;
            }
        }
        if names.contains("headers.tar") {
            self.file(&root.join("headers.tar"), &[0o600], MAX_HEADERS_STREAM_SIZE)?;
        }
        if names.contains("oci-user") {
            let path = root.join("oci-user");
            let oci_metadata = self.metadata(&path)?;
            if oci_metadata.uid() == receipt.build_uid {
                let opaque_metadata = self.directory(&path, receipt.build_uid, &[0o700])?;
                if opaque_metadata.gid() != receipt.build_gid {
                    return Err(CleanupError::UnsafePath(path));
                }
                self.plan.opaque.push(OpaqueTree {
                    node: node(&path, &opaque_metadata, NodeKind::OpaqueDirectory),
                    manager_uid: self.owner,
                    uid: receipt.build_uid,
                    gid: receipt.build_gid,
                });
            } else if oci_metadata.uid() == self.owner {
                let initializing = self.directory(&path, self.owner, &[0o700])?;
                if !self.entries(&path)?.is_empty() {
                    return Err(CleanupError::UnsafePath(path));
                }
                self.record_directory(&path, &initializing);
            } else {
                return Err(CleanupError::UnsafePath(path));
            }
        }
        self.record_directory(root, &metadata);
        Ok(())
    }

    fn validate_build_download(&mut self, path: &Path) -> CleanupResult<()> {
        let metadata = self.directory(path, self.owner, &[0o700])?;
        for (name, file) in self.entries(path)? {
            if name != self.contract.local_build.source_asset {
                return Err(CleanupError::UnsafePath(file));
            }
            self.file(&file, &[0o600], MAX_BUILD_ARCHIVE_SIZE)?;
        }
        self.record_directory(path, &metadata);
        Ok(())
    }

    fn validate_build_builder(&mut self, path: &Path) -> CleanupResult<()> {
        let metadata = self.directory(path, self.owner, &[0o700, 0o555])?;
        for (name, file) in self.entries(path)? {
            let maximum = match name.as_str() {
                "ds5bridge-steamos-builder-x86_64.oci.tar.zst" => MAX_BUILDER_ARCHIVE_SIZE,
                "builder.oci.tar" => MAX_BUILDER_UNCOMPRESSED_SIZE,
                _ => return Err(CleanupError::UnsafePath(file)),
            };
            self.file(&file, &[0o600, 0o444], maximum)?;
        }
        self.record_directory(path, &metadata);
        Ok(())
    }

    fn validate_build_headers(&mut self, path: &Path) -> CleanupResult<()> {
        let metadata = self.directory(path, self.owner, &[0o700, 0o555])?;
        for (name, file) in self.entries(path)? {
            let maximum = match name.as_str() {
                "ds5bridge-steamos-headers.pkg.tar.zst" => MAX_HEADERS_ARCHIVE_SIZE,
                "headers.json" => MAX_JSON_SIZE,
                _ => return Err(CleanupError::UnsafePath(file)),
            };
            self.file(&file, &[0o600, 0o444], maximum)?;
        }
        self.record_directory(path, &metadata);
        Ok(())
    }

    fn validate_build_tree(
        &mut self,
        path: &Path,
        entry_count: &mut usize,
        total_size: &mut u64,
    ) -> CleanupResult<()> {
        let metadata = self.directory(path, self.owner, &[0o700, 0o555])?;
        for (_, child) in self.entries(path)? {
            *entry_count += 1;
            if *entry_count > MAX_BUILD_ENTRIES {
                return Err(CleanupError::UnsafePath(path.to_owned()));
            }
            let child_metadata = self.metadata(&child)?;
            if child_metadata.is_dir() && !child_metadata.file_type().is_symlink() {
                self.validate_build_tree(&child, entry_count, total_size)?;
            } else if child_metadata.is_file() && !child_metadata.file_type().is_symlink() {
                let contents = self.file(&child, &[0o600, 0o444, 0o400], MAX_BUILD_ENTRY_SIZE)?;
                *total_size = total_size
                    .checked_add(contents.len() as u64)
                    .ok_or_else(|| CleanupError::UnsafePath(path.to_owned()))?;
                if *total_size > MAX_BUILD_TREE_SIZE {
                    return Err(CleanupError::UnsafePath(path.to_owned()));
                }
            } else {
                return Err(CleanupError::UnsafePath(child));
            }
        }
        self.record_directory(path, &metadata);
        Ok(())
    }

    fn validate_build_output(&mut self, path: &Path) -> CleanupResult<()> {
        let metadata = self.directory(path, self.owner, &[0o700])?;
        for (name, file) in self.entries(path)? {
            if !BUILD_OUTPUT_FILES.contains(&name.as_str()) {
                return Err(CleanupError::UnsafePath(file));
            }
            let maximum = if name == "manifest.json" || name == "SHA256SUMS" {
                MAX_JSON_SIZE
            } else {
                MAX_UNCOMPRESSED_MODULE_SIZE
            };
            self.file(&file, &[0o600], maximum)?;
        }
        self.record_directory(path, &metadata);
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BuildWorkspaceReceipt {
    schema: u32,
    kind: String,
    build_uid: u32,
    build_gid: u32,
}

#[derive(Debug, Deserialize, Serialize)]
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

/// Remove only interrupted local-build workspaces from both the legacy
/// persistent location and the external scratch filesystem. Installed module
/// candidates, manager state and downloads are deliberately retained.
pub fn remove_managed_build_residue(
    paths: &CleanupPaths,
    contract: &Contract,
    mut progress: impl FnMut(CleanupProgress),
) -> CleanupResult<CleanupReport> {
    let root = paths.kernel_root()?;
    let scratch_parent = paths.scratch_parent()?;
    let legacy_present = match fs::symlink_metadata(&paths.legacy_build_root) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(io_error(&paths.legacy_build_root, source)),
    };
    let scratch_present = match fs::symlink_metadata(scratch_parent) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(io_error(scratch_parent, source)),
    };
    if !legacy_present && !scratch_present {
        return Ok(CleanupReport::default());
    }

    let owner = rustix::process::geteuid().as_raw();
    let mut planner = Planner::new(contract);
    let mut sync_parents = BTreeSet::new();
    progress(CleanupProgress::ValidatingResidue);

    if legacy_present {
        require_directory(root, owner, &[0o700, 0o711, 0o755])?;
        planner.validate_builds(&paths.legacy_build_root)?;
        sync_parents.insert(root.to_owned());
    }

    if scratch_present {
        let parent_metadata = require_directory(scratch_parent, owner, &[0o700, 0o711])?;
        let entries = planner.entries(scratch_parent)?;
        if entries.iter().any(|(name, _)| name != "kernel-builds") {
            let path = entries
                .into_iter()
                .find(|(name, _)| name != "kernel-builds")
                .map(|(_, path)| path)
                .unwrap_or_else(|| scratch_parent.to_owned());
            return Err(CleanupError::UnsafePath(path));
        }
        if entries.iter().any(|(name, _)| name == "kernel-builds") {
            planner.validate_builds(&paths.scratch_root)?;
        }
        planner.record_directory(scratch_parent, &parent_metadata);
        sync_parents.insert(
            scratch_parent
                .parent()
                .ok_or(CleanupError::InvalidLayout)?
                .to_owned(),
        );
    }

    execute_cleanup_plan(planner, None, sync_parents, &mut progress)
}

pub fn remove_managed_kernel_state(
    paths: &CleanupPaths,
    contract: &Contract,
    current_identity: Option<(&str, &str)>,
    mut progress: impl FnMut(CleanupProgress),
) -> CleanupResult<CleanupReport> {
    let root = paths.kernel_root()?;
    let scratch_parent = paths.scratch_parent()?;
    let root_present = match fs::symlink_metadata(root) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(io_error(root, source)),
    };
    let scratch_present = match fs::symlink_metadata(scratch_parent) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(io_error(scratch_parent, source)),
    };
    if !root_present && !scratch_present {
        return Ok(CleanupReport::default());
    }

    let owner = rustix::process::geteuid().as_raw();
    let mut planner = Planner::new(contract);
    let mut lock = None;
    let mut sync_parents = BTreeSet::new();

    if root_present {
        let root_metadata = require_directory(root, owner, &[0o700, 0o711, 0o755])?;
        let entries = planner.entries(root)?;
        if entries.iter().any(|(name, _)| {
            !matches!(
                name.as_str(),
                "state" | "cache" | "downloads" | "builds" | "build-inputs"
            )
        }) {
            let path = entries
                .into_iter()
                .find(|(name, _)| {
                    !matches!(
                        name.as_str(),
                        "state" | "cache" | "downloads" | "builds" | "build-inputs"
                    )
                })
                .map(|(_, path)| path)
                .unwrap_or_else(|| root.to_owned());
            return Err(CleanupError::UnsafePath(path));
        }

        let entry_names: BTreeSet<_> = entries.iter().map(|(name, _)| name.as_str()).collect();
        if entry_names.contains("state") {
            lock = Some(StateLock::acquire(&paths.state_path)?);
        }
        progress(CleanupProgress::ValidatingState);
        if let Some(lock) = lock.as_ref() {
            planner.validate_state(paths, lock, current_identity)?;
        }
        progress(CleanupProgress::ValidatingCache);
        if entry_names.contains("cache") {
            planner.validate_cache(&paths.cache_root)?;
        }
        progress(CleanupProgress::ValidatingResidue);
        if entry_names.contains("downloads") {
            planner.validate_downloads(&paths.download_root)?;
        }
        if entry_names.contains("build-inputs") {
            planner.validate_builder_cache(&root.join("build-inputs"))?;
        }
        if entry_names.contains("builds") {
            planner.validate_builds(&paths.legacy_build_root)?;
        }
        planner.record_directory(root, &root_metadata);
        sync_parents.insert(root.parent().ok_or(CleanupError::InvalidLayout)?.to_owned());
    } else {
        progress(CleanupProgress::ValidatingState);
        progress(CleanupProgress::ValidatingCache);
        progress(CleanupProgress::ValidatingResidue);
    }

    if scratch_present {
        let parent_metadata = require_directory(scratch_parent, owner, &[0o700, 0o711])?;
        let entries = planner.entries(scratch_parent)?;
        if entries.iter().any(|(name, _)| name != "kernel-builds") {
            let path = entries
                .into_iter()
                .find(|(name, _)| name != "kernel-builds")
                .map(|(_, path)| path)
                .unwrap_or_else(|| scratch_parent.to_owned());
            return Err(CleanupError::UnsafePath(path));
        }
        if entries.iter().any(|(name, _)| name == "kernel-builds") {
            planner.validate_builds(&paths.scratch_root)?;
        }
        planner.record_directory(scratch_parent, &parent_metadata);
        sync_parents.insert(
            scratch_parent
                .parent()
                .ok_or(CleanupError::InvalidLayout)?
                .to_owned(),
        );
    }

    execute_cleanup_plan(
        planner,
        lock.as_ref().map(StateLock::path),
        sync_parents,
        &mut progress,
    )
}

fn execute_cleanup_plan(
    mut planner: Planner<'_>,
    lock_path: Option<&Path>,
    sync_parents: BTreeSet<PathBuf>,
    progress: &mut impl FnMut(CleanupProgress),
) -> CleanupResult<CleanupReport> {
    progress(CleanupProgress::RemovingUserStorage);
    for tree in &planner.plan.opaque {
        remove_opaque_as_user(tree)?;
    }
    progress(CleanupProgress::RemovingFiles);
    planner.plan.files.sort_by(|left, right| {
        let left_lock = lock_path.is_some_and(|path| left.path == path);
        let right_lock = lock_path.is_some_and(|path| right.path == path);
        left_lock
            .cmp(&right_lock)
            .then_with(|| left.path.cmp(&right.path))
    });
    for file in &planner.plan.files {
        require_same_node(file)?;
        fs::remove_file(&file.path).map_err(|source| io_error(&file.path, source))?;
    }
    planner.plan.directories.sort_by(|left, right| {
        right
            .path
            .components()
            .count()
            .cmp(&left.path.components().count())
            .then_with(|| left.path.cmp(&right.path))
    });
    for directory in &planner.plan.directories {
        require_same_node(directory)?;
        fs::remove_dir(&directory.path).map_err(|source| io_error(&directory.path, source))?;
    }
    progress(CleanupProgress::Finalizing);
    for parent in sync_parents {
        sync_directory(&parent)?;
    }
    Ok(planner.plan.report)
}

fn remove_opaque_as_user(tree: &OpaqueTree) -> CleanupResult<()> {
    remove_opaque_with(tree, |tree| {
        let setpriv = secure_executable("setpriv")?;
        let podman = secure_executable("podman")?;
        let find = secure_executable("find")?;
        let mut reset = opaque_user_command(tree, &setpriv, &podman);
        rootless_podman::configure_isolated(&mut reset, &tree.node.path);
        reset.arg("system").arg("reset").arg("--force");
        run_opaque_command(&mut reset, "rootless Podman reset")?;

        let mut cleanup = opaque_user_command(tree, &setpriv, &find);
        cleanup
            .arg(&tree.node.path)
            .arg("-xdev")
            .arg("-mindepth")
            .arg("1")
            .arg("-delete");
        run_opaque_command(&mut cleanup, "rootless storage residue cleanup")
    })
}

fn opaque_user_command(tree: &OpaqueTree, setpriv: &Path, executable: &Path) -> Command {
    let mut command = Command::new(setpriv);
    command
        .env_clear()
        .env("HOME", tree.node.path.join("home"))
        .env("XDG_RUNTIME_DIR", tree.node.path.join("runtime"))
        .env("TMPDIR", tree.node.path.join("tmp"))
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .arg("--reuid")
        .arg(tree.uid.to_string())
        .arg("--regid")
        .arg(tree.gid.to_string())
        .arg("--clear-groups")
        .arg("--")
        .arg(executable)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

fn run_opaque_command(command: &mut Command, phase: &str) -> CleanupResult<()> {
    let completed = command
        .output()
        .map_err(|error| CleanupError::OpaqueCleanup(format!("{phase}: {error}")))?;
    if completed.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&completed.stderr).trim().to_owned();
    Err(CleanupError::OpaqueCleanup(if detail.is_empty() {
        format!("{phase} exited with {}", completed.status)
    } else {
        format!("{phase}: {detail}")
    }))
}

fn remove_opaque_with(
    tree: &OpaqueTree,
    remover: impl FnOnce(&OpaqueTree) -> CleanupResult<()>,
) -> CleanupResult<()> {
    let metadata = require_same_node(&tree.node)?;
    if metadata.uid() != tree.uid
        || metadata.gid() != tree.gid
        || metadata.permissions().mode() & 0o7777 != 0o700
    {
        return Err(CleanupError::UnsafePath(tree.node.path.clone()));
    }
    let workspace = tree.node.path.parent().ok_or(CleanupError::InvalidLayout)?;
    let mut traversal =
        BuildTraversalGuard::open(workspace, tree.manager_uid).map_err(cleanup_traversal_error)?;
    prepare_opaque_runtime(tree)?;
    traversal.expose().map_err(cleanup_traversal_error)?;
    let removal = (|| {
        let metadata = require_same_node(&tree.node)?;
        if metadata.uid() != tree.uid
            || metadata.gid() != tree.gid
            || metadata.permissions().mode() & 0o7777 != 0o700
        {
            return Err(CleanupError::UnsafePath(tree.node.path.clone()));
        }
        remover(tree)?;
        let metadata = require_same_node(&tree.node)?;
        if metadata.uid() != tree.uid
            || metadata.gid() != tree.gid
            || metadata.permissions().mode() & 0o7777 != 0o700
            || fs::read_dir(&tree.node.path)
                .map_err(|source| io_error(&tree.node.path, source))?
                .next()
                .is_some()
        {
            return Err(CleanupError::UnsafePath(tree.node.path.clone()));
        }
        fs::remove_dir(&tree.node.path).map_err(|source| io_error(&tree.node.path, source))
    })();
    let restoration = traversal.restore().map_err(cleanup_traversal_error);
    match (removal, restoration) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (_, Err(error)) => Err(error),
    }
}

fn prepare_opaque_runtime(tree: &OpaqueTree) -> CleanupResult<()> {
    require_same_node(&tree.node)?;
    let manager_gid = rustix::process::getegid().as_raw();
    for name in OCI_PRIVATE_DIRECTORIES {
        let path = tree.node.path.join(name);
        let mut metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&path)
                    .map_err(|source| io_error(&path, source))?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                    .map_err(|source| io_error(&path, source))?;
                std::os::unix::fs::chown(&path, Some(tree.uid), Some(tree.gid))
                    .map_err(|source| io_error(&path, source))?;
                fs::symlink_metadata(&path).map_err(|source| io_error(&path, source))?
            }
            Err(source) => return Err(io_error(&path, source)),
        };
        let mode = metadata.permissions().mode() & 0o7777;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || mode != 0o700
            || metadata.mode() & 0o6000 != 0
        {
            return Err(CleanupError::UnsafePath(path));
        }
        if metadata.uid() == tree.uid && metadata.gid() == tree.gid {
            continue;
        }
        if metadata.uid() != tree.manager_uid
            || metadata.gid() != manager_gid
            || fs::read_dir(&path)
                .map_err(|source| io_error(&path, source))?
                .next()
                .is_some()
        {
            return Err(CleanupError::UnsafePath(path));
        }
        let device = metadata.dev();
        let inode = metadata.ino();
        std::os::unix::fs::chown(&path, Some(tree.uid), Some(tree.gid))
            .map_err(|source| io_error(&path, source))?;
        metadata = fs::symlink_metadata(&path).map_err(|source| io_error(&path, source))?;
        if metadata.dev() != device
            || metadata.ino() != inode
            || metadata.uid() != tree.uid
            || metadata.gid() != tree.gid
            || metadata.permissions().mode() & 0o7777 != 0o700
        {
            return Err(CleanupError::UnsafePath(path));
        }
    }
    require_same_node(&tree.node)?;
    Ok(())
}

fn secure_executable(name: &str) -> CleanupResult<PathBuf> {
    for directory in [
        Path::new("/usr/bin"),
        Path::new("/usr/local/bin"),
        Path::new("/bin"),
    ] {
        let path = directory.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(io_error(&path, source)),
        };
        if metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == 0
            && metadata.mode() & 0o022 == 0
            && metadata.mode() & 0o111 != 0
        {
            return Ok(path);
        }
        return Err(CleanupError::UnsafePath(path));
    }
    Err(CleanupError::OpaqueCleanup(format!(
        "required executable {name} is unavailable"
    )))
}

fn require_directory(path: &Path, owner: u32, modes: &[u32]) -> CleanupResult<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    let mode = metadata.permissions().mode() & 0o7777;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != owner
        || metadata.mode() & 0o6000 != 0
        || metadata.mode() & 0o022 != 0
        || !modes.contains(&mode)
    {
        return Err(CleanupError::UnsafePath(path.to_owned()));
    }
    Ok(metadata)
}

fn require_same_node(node: &PlannedNode) -> CleanupResult<fs::Metadata> {
    let metadata =
        fs::symlink_metadata(&node.path).map_err(|source| io_error(&node.path, source))?;
    let kind_matches = match node.kind {
        NodeKind::File => metadata.is_file() && !metadata.file_type().is_symlink(),
        NodeKind::Directory | NodeKind::OpaqueDirectory => {
            metadata.is_dir() && !metadata.file_type().is_symlink()
        }
    };
    if metadata.dev() != node.device || metadata.ino() != node.inode || !kind_matches {
        return Err(CleanupError::UnsafePath(node.path.clone()));
    }
    Ok(metadata)
}

fn node(path: &Path, metadata: &fs::Metadata, kind: NodeKind) -> PlannedNode {
    PlannedNode {
        path: path.to_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
        kind,
    }
}

fn state_temporary_name(name: &str) -> bool {
    name.strip_prefix(".state.json.tmp-")
        .is_some_and(two_decimal_components)
}

fn staging_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(two_decimal_components)
}

fn two_decimal_components(value: &str) -> bool {
    let mut parts = value.split('-');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(first), Some(second), None)
            if !first.is_empty()
                && !second.is_empty()
                && first.bytes().all(|byte| byte.is_ascii_digit())
                && second.bytes().all(|byte| byte.is_ascii_digit())
    )
}

fn lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\0')
}

fn sync_directory(path: &Path) -> CleanupResult<()> {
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

fn io_error(path: &Path, source: io::Error) -> CleanupError {
    CleanupError::Io {
        path: path.to_owned(),
        source,
    }
}

fn cleanup_traversal_error(error: TraversalError) -> CleanupError {
    let (path, source) = error.into_parts();
    match source {
        Some(source) => CleanupError::Io { path, source },
        None => CleanupError::UnsafePath(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{save_state_atomic, Attempt, ManagerState};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    fn paths(root: &Path) -> CleanupPaths {
        CleanupPaths::new(
            root.join("kernel/state/state.json"),
            root.join("kernel/cache"),
            root.join("kernel/downloads"),
            root.join("kernel/builds"),
            root.join("scratch/ds5bridge/kernel-builds"),
        )
    }

    fn create_directory(path: &Path, mode: u32) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(path)
            .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn validated_empty_manager_tree_is_removed_without_touching_parent() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        save_state_atomic(&paths.state_path, &ManagerState::default()).unwrap();
        for path in [
            &paths.cache_root,
            &paths.download_root,
            &paths.legacy_build_root,
        ] {
            create_directory(path, 0o700);
        }
        let contract = Contract::embedded().unwrap();
        let mut stages = Vec::new();
        let report =
            remove_managed_kernel_state(&paths, &contract, Some(("boot", "kernel")), |stage| {
                stages.push(stage)
            })
            .unwrap();
        assert_eq!(report, CleanupReport::default());
        assert!(!root.path().join("kernel").exists());
        assert!(root.path().exists());
        assert_eq!(stages.first(), Some(&CleanupProgress::ValidatingState));
        assert_eq!(stages.last(), Some(&CleanupProgress::Finalizing));
    }

    #[test]
    fn module_removal_includes_the_verified_steamos_builder_cache() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        save_state_atomic(&paths.state_path, &ManagerState::default()).unwrap();
        let digest = "a".repeat(64);
        let entry = root.path().join("kernel/build-inputs").join(&digest);
        create_directory(&entry, 0o700);
        let archive = entry.join("ds5bridge-steamos-builder-x86_64.oci.tar.zst");
        fs::write(&archive, b"builder").unwrap();
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o600)).unwrap();
        let receipt = BuilderCacheReceipt {
            schema: BUILDER_CACHE_SCHEMA,
            kind: "ds5bridge_steamos_builder".into(),
            provider: "steamos".into(),
            architecture: "x86_64".into(),
            file: "ds5bridge-steamos-builder-x86_64.oci.tar.zst".into(),
            size: 7,
            sha256: digest,
            uncompressed_size: 12,
            uncompressed_sha256: "b".repeat(64),
        };
        let receipt_path = entry.join("receipt.json");
        fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o600)).unwrap();

        let report = remove_managed_kernel_state(
            &paths,
            &Contract::embedded().unwrap(),
            Some(("boot", "kernel")),
            |_| {},
        )
        .unwrap();

        assert_eq!(report.builder_cache_entries, 1);
        assert!(!root.path().join("kernel").exists());
    }

    #[test]
    fn unknown_entry_refuses_before_any_mutation() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        save_state_atomic(&paths.state_path, &ManagerState::default()).unwrap();
        fs::write(root.path().join("kernel/foreign"), b"foreign").unwrap();
        let error = remove_managed_kernel_state(
            &paths,
            &Contract::embedded().unwrap(),
            Some(("boot", "kernel")),
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, CleanupError::UnsafePath(_)));
        assert!(paths.state_path.exists());
        assert!(root.path().join("kernel/foreign").exists());
    }

    #[test]
    fn active_attempt_refuses_before_state_or_cache_deletion() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let attempt = Attempt {
            boot_id: "boot".into(),
            kernel_release: "kernel".into(),
            manifest_sha256: "a".repeat(64),
        };
        let state = ManagerState {
            pending_attempt: Some(attempt),
            ..ManagerState::default()
        };
        save_state_atomic(&paths.state_path, &state).unwrap();
        let error = remove_managed_kernel_state(
            &paths,
            &Contract::embedded().unwrap(),
            Some(("boot", "kernel")),
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, CleanupError::ActiveAttempt));
        assert!(paths.state_path.exists());
    }

    #[test]
    fn previous_boot_loaded_attempt_is_removable_after_runtime_preflight() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let attempt = Attempt {
            boot_id: "old-boot".into(),
            kernel_release: "kernel".into(),
            manifest_sha256: "a".repeat(64),
        };
        let state = ManagerState {
            last_known_good: Some(attempt.clone()),
            loaded_attempt: Some(attempt),
            ..ManagerState::default()
        };
        save_state_atomic(&paths.state_path, &state).unwrap();

        remove_managed_kernel_state(
            &paths,
            &Contract::embedded().unwrap(),
            Some(("new-boot", "kernel")),
            |_| {},
        )
        .unwrap();

        assert!(!root.path().join("kernel").exists());
    }

    fn opaque_fixture() -> (tempfile::TempDir, PathBuf, OpaqueTree) {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("kernel/builds/.build-44-2");
        let oci = workspace.join("oci-user");
        create_directory(&oci.join("storage"), 0o700);
        fs::write(oci.join("storage/private"), b"opaque").unwrap();
        for path in [
            workspace.parent().unwrap().parent().unwrap(),
            workspace.parent().unwrap(),
            workspace.as_path(),
            oci.as_path(),
            oci.join("storage").as_path(),
        ] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let metadata = fs::symlink_metadata(&oci).unwrap();
        let tree = OpaqueTree {
            node: node(&oci, &metadata, NodeKind::OpaqueDirectory),
            manager_uid: rustix::process::geteuid().as_raw(),
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
        };
        (root, workspace, tree)
    }

    #[test]
    fn opaque_cleanup_exposes_all_parents_only_for_the_user_removal() {
        let (_root, workspace, tree) = opaque_fixture();
        let kernel = workspace.parent().unwrap().parent().unwrap();
        let builds = workspace.parent().unwrap();

        remove_opaque_with(&tree, |tree| {
            for path in [kernel, builds, workspace.as_path()] {
                assert_eq!(fs::symlink_metadata(path).unwrap().mode() & 0o7777, 0o711);
            }
            fs::remove_file(tree.node.path.join("storage/private"))
                .map_err(|source| io_error(&tree.node.path, source))?;
            for name in OCI_PRIVATE_DIRECTORIES {
                fs::remove_dir(tree.node.path.join(name))
                    .map_err(|source| io_error(&tree.node.path, source))?;
            }
            Ok(())
        })
        .unwrap();

        for path in [kernel, builds, workspace.as_path()] {
            assert_eq!(fs::symlink_metadata(path).unwrap().mode() & 0o7777, 0o700);
        }
    }

    #[test]
    fn opaque_cleanup_failure_still_restores_all_parent_modes() {
        let (_root, workspace, tree) = opaque_fixture();
        let error = remove_opaque_with(&tree, |_| {
            Err(CleanupError::OpaqueCleanup("fixture failure".into()))
        })
        .unwrap_err();

        assert!(matches!(error, CleanupError::OpaqueCleanup(_)));
        assert!(tree.node.path.exists());
        for path in [
            workspace.parent().unwrap().parent().unwrap(),
            workspace.parent().unwrap(),
            workspace.as_path(),
        ] {
            assert_eq!(fs::symlink_metadata(path).unwrap().mode() & 0o7777, 0o700);
        }
    }

    #[test]
    fn opaque_cleanup_commands_use_receipted_identity_and_private_storage() {
        let (_root, _workspace, tree) = opaque_fixture();
        let setpriv = Path::new("/usr/bin/setpriv");
        let podman = Path::new("/usr/bin/podman");
        let find = Path::new("/usr/bin/find");

        let mut reset = opaque_user_command(&tree, setpriv, podman);
        rootless_podman::configure_isolated(&mut reset, &tree.node.path);
        reset.arg("system").arg("reset").arg("--force");
        let arguments = reset
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let expected_prefix = vec![
            "--reuid".to_owned(),
            tree.uid.to_string(),
            "--regid".to_owned(),
            tree.gid.to_string(),
            "--clear-groups".to_owned(),
            "--".to_owned(),
            "/usr/bin/podman".to_owned(),
        ];
        assert_eq!(&arguments[..7], expected_prefix);
        assert_eq!(arguments[7], rootless_podman::CGROUP_MANAGER_ARGUMENT);
        assert!(arguments.windows(2).any(|pair| {
            pair[0] == "--root" && pair[1] == tree.node.path.join("storage").to_string_lossy()
        }));
        assert!(arguments.windows(2).any(|pair| {
            pair[0] == "--runroot" && pair[1] == tree.node.path.join("runroot").to_string_lossy()
        }));
        assert_eq!(
            &arguments[arguments.len() - 3..],
            ["system", "reset", "--force"]
        );
        let environment = reset
            .get_envs()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let expected_home = tree.node.path.join("home").to_string_lossy().into_owned();
        let expected_runtime = tree
            .node
            .path
            .join("runtime")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            environment.get("HOME").and_then(Option::as_deref),
            Some(expected_home.as_str())
        );
        assert_eq!(
            environment
                .get("XDG_RUNTIME_DIR")
                .and_then(Option::as_deref),
            Some(expected_runtime.as_str())
        );

        let mut cleanup = opaque_user_command(&tree, setpriv, find);
        cleanup
            .arg(&tree.node.path)
            .arg("-xdev")
            .arg("-mindepth")
            .arg("1")
            .arg("-delete");
        assert_eq!(
            cleanup
                .get_args()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .last()
                .map(String::as_str),
            Some("-delete")
        );
    }

    #[test]
    fn opaque_runtime_preparation_recovers_every_initialization_boundary() {
        let (_root, _workspace, tree) = opaque_fixture();
        fs::remove_file(tree.node.path.join("storage/private")).unwrap();
        fs::remove_dir(tree.node.path.join("storage")).unwrap();

        prepare_opaque_runtime(&tree).unwrap();

        for name in OCI_PRIVATE_DIRECTORIES {
            let metadata = fs::symlink_metadata(tree.node.path.join(name)).unwrap();
            assert!(metadata.is_dir());
            assert!(!metadata.file_type().is_symlink());
            assert_eq!(metadata.uid(), tree.uid);
            assert_eq!(metadata.gid(), tree.gid);
            assert_eq!(metadata.mode() & 0o7777, 0o700);
        }
    }

    #[test]
    fn interrupted_receipted_build_workspace_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        create_directory(&paths.legacy_build_root, 0o700);
        let workspace = paths.legacy_build_root.join(".build-123-1");
        create_directory(&workspace, 0o700);
        let manager_uid = rustix::process::geteuid().as_raw();
        let receipt = serde_json::json!({
            "schema": BUILD_WORKSPACE_SCHEMA,
            "kind": "ds5bridge_local_build",
            "build_uid": manager_uid.checked_add(1).unwrap_or(manager_uid - 1),
            "build_gid": rustix::process::getegid().as_raw(),
        });
        let receipt_path = workspace.join("workspace.json");
        fs::write(&receipt_path, format!("{receipt}\n")).unwrap();
        fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o600)).unwrap();
        create_directory(&workspace.join("oci-user"), 0o700);

        let report = remove_managed_kernel_state(
            &paths,
            &Contract::embedded().unwrap(),
            Some(("boot", "kernel")),
            |_| {},
        )
        .unwrap();

        assert_eq!(report.build_workspaces, 1);
        assert!(!root.path().join("kernel").exists());
    }

    #[test]
    fn external_build_scratch_is_removed_when_kernel_state_is_absent() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        create_directory(&paths.scratch_root, 0o700);
        let workspace = paths.scratch_root.join(".build-77-3");
        create_directory(&workspace, 0o700);
        let receipt_path = workspace.join("workspace.json");
        let receipt = serde_json::json!({
            "schema": BUILD_WORKSPACE_SCHEMA,
            "kind": "ds5bridge_local_build",
            "build_uid": rustix::process::geteuid().as_raw(),
            "build_gid": rustix::process::getegid().as_raw(),
        });
        fs::write(&receipt_path, format!("{receipt}\n")).unwrap();
        fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o600)).unwrap();

        let report =
            remove_managed_kernel_state(&paths, &Contract::embedded().unwrap(), None, |_| {})
                .unwrap();

        assert_eq!(report.build_workspaces, 1);
        assert!(!paths.scratch_root.exists());
        assert!(!paths.scratch_root.parent().unwrap().exists());
    }

    #[test]
    fn build_residue_cleanup_retains_candidates_state_and_downloads() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        save_state_atomic(&paths.state_path, &ManagerState::default()).unwrap();
        create_directory(&paths.cache_root, 0o700);
        create_directory(&paths.download_root, 0o700);
        let owner = rustix::process::geteuid().as_raw();
        let group = rustix::process::getegid().as_raw();
        for (build_root, name) in [
            (&paths.legacy_build_root, ".build-10-1"),
            (&paths.scratch_root, ".build-10-2"),
        ] {
            create_directory(build_root, 0o700);
            let workspace = build_root.join(name);
            create_directory(&workspace, 0o700);
            let receipt_path = workspace.join("workspace.json");
            let receipt = serde_json::json!({
                "schema": BUILD_WORKSPACE_SCHEMA,
                "kind": "ds5bridge_local_build",
                "build_uid": owner,
                "build_gid": group,
            });
            fs::write(&receipt_path, format!("{receipt}\n")).unwrap();
            fs::set_permissions(&receipt_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let report =
            remove_managed_build_residue(&paths, &Contract::embedded().unwrap(), |_| {}).unwrap();

        assert_eq!(report.build_workspaces, 2);
        assert!(paths.state_path.exists());
        assert!(paths.cache_root.exists());
        assert!(paths.download_root.exists());
        assert!(!paths.legacy_build_root.exists());
        assert!(!paths.scratch_root.exists());
        assert!(!paths.scratch_root.parent().unwrap().exists());
    }

    #[test]
    fn unknown_external_scratch_entry_refuses_before_kernel_mutation() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        save_state_atomic(&paths.state_path, &ManagerState::default()).unwrap();
        let scratch_parent = paths.scratch_root.parent().unwrap();
        create_directory(scratch_parent, 0o700);
        fs::write(scratch_parent.join("foreign"), b"not managed").unwrap();

        let error = remove_managed_kernel_state(
            &paths,
            &Contract::embedded().unwrap(),
            Some(("boot", "kernel")),
            |_| {},
        )
        .unwrap_err();

        assert!(matches!(error, CleanupError::UnsafePath(_)));
        assert!(paths.state_path.exists());
        assert!(scratch_parent.join("foreign").exists());
    }
}
