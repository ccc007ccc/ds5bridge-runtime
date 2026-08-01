//! Temporarily expose one manager-owned build workspace to a rootless worker.
//!
//! The kernel manager keeps the managed build parent, build root, and each
//! build workspace private.  A rootless Podman process only needs directory
//! traversal, so these three directories are pinned with `O_NOFOLLOW`, checked
//! against one of the supported fixed layouts, changed to `0711` for the
//! lifetime of this guard, and restored through the pinned descriptors on every
//! exit path.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{open, Mode, OFlags};

#[derive(Debug)]
pub(crate) struct TraversalError {
    path: PathBuf,
    source: Option<io::Error>,
}

impl TraversalError {
    fn unsafe_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            source: None,
        }
    }

    fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self {
            path: path.into(),
            source: Some(source),
        }
    }

    pub(crate) fn into_parts(self) -> (PathBuf, Option<io::Error>) {
        (self.path, self.source)
    }
}

struct PinnedDirectory {
    path: PathBuf,
    file: File,
    device: u64,
    inode: u64,
    restore_mode: u32,
}

impl PinnedDirectory {
    fn open(path: &Path, owner: u32, allowed_modes: &[u32]) -> Result<Self, TraversalError> {
        let descriptor = open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|source| TraversalError::io(path, source.into()))?;
        let file = File::from(descriptor);
        let metadata = file
            .metadata()
            .map_err(|source| TraversalError::io(path, source))?;
        let mode = metadata.mode() & 0o7777;
        if !metadata.is_dir()
            || metadata.uid() != owner
            || metadata.mode() & 0o6000 != 0
            || metadata.mode() & 0o022 != 0
            || !allowed_modes.contains(&mode)
        {
            return Err(TraversalError::unsafe_path(path));
        }
        let pinned = Self {
            path: path.to_owned(),
            file,
            device: metadata.dev(),
            inode: metadata.ino(),
            restore_mode: if mode == 0o711 { 0o700 } else { mode },
        };
        pinned.require_same_path()?;
        Ok(pinned)
    }

    fn require_same_path(&self) -> Result<(), TraversalError> {
        let metadata = fs::symlink_metadata(&self.path)
            .map_err(|source| TraversalError::io(&self.path, source))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.dev() != self.device
            || metadata.ino() != self.inode
        {
            return Err(TraversalError::unsafe_path(&self.path));
        }
        Ok(())
    }

    fn set_mode(&self, mode: u32) -> Result<(), TraversalError> {
        self.file
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|source| TraversalError::io(&self.path, source))?;
        let actual = self
            .file
            .metadata()
            .map_err(|source| TraversalError::io(&self.path, source))?
            .mode()
            & 0o7777;
        if actual != mode {
            return Err(TraversalError::unsafe_path(&self.path));
        }
        Ok(())
    }
}

pub(crate) struct BuildTraversalGuard {
    directories: Vec<PinnedDirectory>,
    exposed: bool,
}

fn managed_build_parent(build_root: &Path) -> Result<&Path, TraversalError> {
    let parent = build_root
        .parent()
        .ok_or_else(|| TraversalError::unsafe_path(build_root))?;
    let root_name = build_root.file_name().and_then(|value| value.to_str());
    let parent_name = parent.file_name().and_then(|value| value.to_str());
    if !matches!(
        (parent_name, root_name),
        (Some("kernel"), Some("builds")) | (Some("ds5bridge"), Some("kernel-builds"))
    ) {
        return Err(TraversalError::unsafe_path(build_root));
    }
    Ok(parent)
}

pub(crate) fn normalize_build_root(build_root: &Path, owner: u32) -> Result<(), TraversalError> {
    let parent = managed_build_parent(build_root)?;
    let directories = [
        PinnedDirectory::open(parent, owner, &[0o700, 0o711, 0o755])?,
        PinnedDirectory::open(build_root, owner, &[0o700, 0o711])?,
    ];
    for directory in directories.iter().rev() {
        directory.require_same_path()?;
        directory.set_mode(directory.restore_mode)?;
    }
    Ok(())
}

impl BuildTraversalGuard {
    pub(crate) fn open(workspace: &Path, owner: u32) -> Result<Self, TraversalError> {
        let name = workspace
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| TraversalError::unsafe_path(workspace))?;
        if !build_workspace_name(name) {
            return Err(TraversalError::unsafe_path(workspace));
        }
        let build_root = workspace
            .parent()
            .ok_or_else(|| TraversalError::unsafe_path(workspace))?;
        let parent = managed_build_parent(build_root)?;

        let directories = vec![
            PinnedDirectory::open(parent, owner, &[0o700, 0o711, 0o755])?,
            PinnedDirectory::open(build_root, owner, &[0o700, 0o711])?,
            PinnedDirectory::open(workspace, owner, &[0o700, 0o711])?,
        ];
        let mut nodes = directories
            .iter()
            .map(|directory| (directory.device, directory.inode))
            .collect::<Vec<_>>();
        nodes.sort_unstable();
        nodes.dedup();
        if nodes.len() != directories.len() {
            return Err(TraversalError::unsafe_path(workspace));
        }
        let mut guard = Self {
            directories,
            exposed: false,
        };
        guard.normalize_private()?;
        Ok(guard)
    }

    fn normalize_private(&mut self) -> Result<(), TraversalError> {
        self.verify_paths()?;
        for directory in self.directories.iter().rev() {
            directory.set_mode(directory.restore_mode)?;
        }
        self.exposed = false;
        Ok(())
    }

    pub(crate) fn expose(&mut self) -> Result<(), TraversalError> {
        self.verify_paths()?;
        for directory in &self.directories {
            if let Err(error) = directory.set_mode(0o711) {
                let _ = self.restore_inner();
                return Err(error);
            }
        }
        self.exposed = true;
        self.verify_exposed()
    }

    pub(crate) fn verify_exposed(&self) -> Result<(), TraversalError> {
        self.verify_paths()?;
        if !self.exposed {
            return Err(TraversalError::unsafe_path(
                self.directories
                    .last()
                    .map(|directory| directory.path.clone())
                    .unwrap_or_default(),
            ));
        }
        for directory in &self.directories {
            let mode = directory
                .file
                .metadata()
                .map_err(|source| TraversalError::io(&directory.path, source))?
                .mode()
                & 0o7777;
            if mode != 0o711 {
                return Err(TraversalError::unsafe_path(&directory.path));
            }
        }
        Ok(())
    }

    pub(crate) fn restore(mut self) -> Result<(), TraversalError> {
        let result = self.restore_inner();
        self.exposed = false;
        result
    }

    fn verify_paths(&self) -> Result<(), TraversalError> {
        for directory in &self.directories {
            directory.require_same_path()?;
        }
        Ok(())
    }

    fn restore_inner(&mut self) -> Result<(), TraversalError> {
        let mut first_error = self.verify_paths().err();
        for directory in self.directories.iter().rev() {
            if let Err(error) = directory.set_mode(directory.restore_mode) {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        self.exposed = false;
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for BuildTraversalGuard {
    fn drop(&mut self) {
        if self.exposed {
            let _ = self.restore_inner();
        }
    }
}

fn build_workspace_name(name: &str) -> bool {
    let Some(value) = name.strip_prefix(".build-") else {
        return false;
    };
    let mut fields = value.split('-');
    matches!(
        (fields.next(), fields.next(), fields.next()),
        (Some(pid), Some(sequence), None)
            if !pid.is_empty()
                && !sequence.is_empty()
                && pid.bytes().all(|byte| byte.is_ascii_digit())
                && sequence.bytes().all(|byte| byte.is_ascii_digit())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    fn create_directory(path: &Path, mode: u32) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(path)
            .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("kernel/builds/.build-123-4");
        create_directory(workspace.parent().unwrap().parent().unwrap(), 0o700);
        create_directory(workspace.parent().unwrap(), 0o700);
        create_directory(&workspace, 0o700);
        (root, workspace)
    }

    fn scratch_fixture() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ds5bridge/kernel-builds/.build-123-4");
        create_directory(workspace.parent().unwrap().parent().unwrap(), 0o700);
        create_directory(workspace.parent().unwrap(), 0o700);
        create_directory(&workspace, 0o700);
        (root, workspace)
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }

    #[test]
    fn exposes_all_private_ancestors_and_restores_them() {
        let (_root, workspace) = fixture();
        let kernel = workspace.parent().unwrap().parent().unwrap();
        let builds = workspace.parent().unwrap();
        let owner = rustix::process::geteuid().as_raw();
        let mut guard = BuildTraversalGuard::open(&workspace, owner).unwrap();

        guard.expose().unwrap();
        assert_eq!(mode(kernel), 0o711);
        assert_eq!(mode(builds), 0o711);
        assert_eq!(mode(&workspace), 0o711);

        guard.restore().unwrap();
        assert_eq!(mode(kernel), 0o700);
        assert_eq!(mode(builds), 0o700);
        assert_eq!(mode(&workspace), 0o700);
    }

    #[test]
    fn external_scratch_layout_has_the_same_pinned_traversal_contract() {
        let (_root, workspace) = scratch_fixture();
        let parent = workspace.parent().unwrap().parent().unwrap();
        let build_root = workspace.parent().unwrap();
        let owner = rustix::process::geteuid().as_raw();
        let mut guard = BuildTraversalGuard::open(&workspace, owner).unwrap();

        guard.expose().unwrap();
        assert_eq!(mode(parent), 0o711);
        assert_eq!(mode(build_root), 0o711);
        assert_eq!(mode(&workspace), 0o711);

        guard.restore().unwrap();
        assert_eq!(mode(parent), 0o700);
        assert_eq!(mode(build_root), 0o700);
        assert_eq!(mode(&workspace), 0o700);
    }

    #[test]
    fn drop_restores_and_crash_modes_are_normalized() {
        let (_root, workspace) = fixture();
        let kernel = workspace.parent().unwrap().parent().unwrap();
        let builds = workspace.parent().unwrap();
        fs::set_permissions(kernel, fs::Permissions::from_mode(0o711)).unwrap();
        fs::set_permissions(builds, fs::Permissions::from_mode(0o711)).unwrap();
        fs::set_permissions(&workspace, fs::Permissions::from_mode(0o711)).unwrap();
        let mut guard =
            BuildTraversalGuard::open(&workspace, rustix::process::geteuid().as_raw()).unwrap();
        assert_eq!(mode(kernel), 0o700);
        assert_eq!(mode(builds), 0o700);
        assert_eq!(mode(&workspace), 0o700);
        {
            guard.expose().unwrap();
        }
        drop(guard);
        assert_eq!(mode(kernel), 0o700);
        assert_eq!(mode(builds), 0o700);
        assert_eq!(mode(&workspace), 0o700);
    }

    #[test]
    fn rejects_wrong_owner_writable_directory_link_and_layout() {
        let (root, workspace) = fixture();
        let owner = rustix::process::geteuid().as_raw();
        assert!(BuildTraversalGuard::open(&workspace, owner.saturating_add(1)).is_err());

        fs::set_permissions(
            workspace.parent().unwrap(),
            fs::Permissions::from_mode(0o770),
        )
        .unwrap();
        assert!(BuildTraversalGuard::open(&workspace, owner).is_err());
        fs::set_permissions(
            workspace.parent().unwrap(),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();

        let linked = root.path().join("kernel/builds/.build-9-9");
        std::os::unix::fs::symlink(&workspace, &linked).unwrap();
        assert!(BuildTraversalGuard::open(&linked, owner).is_err());
        assert!(BuildTraversalGuard::open(root.path(), owner).is_err());
    }

    #[test]
    fn inode_replacement_is_detected_and_the_pinned_inode_is_restored() {
        let (_root, workspace) = fixture();
        let owner = rustix::process::geteuid().as_raw();
        let displaced = workspace.with_file_name(".build-123-5");
        let mut guard = BuildTraversalGuard::open(&workspace, owner).unwrap();
        guard.expose().unwrap();
        fs::rename(&workspace, &displaced).unwrap();
        create_directory(&workspace, 0o700);

        assert!(guard.restore().is_err());
        assert_eq!(mode(&displaced), 0o700);
    }

    #[test]
    fn build_root_crash_modes_are_normalized_before_a_new_workspace_exists() {
        let root = tempfile::tempdir().unwrap();
        let builds = root.path().join("kernel/builds");
        create_directory(builds.parent().unwrap(), 0o711);
        create_directory(&builds, 0o711);

        normalize_build_root(&builds, rustix::process::geteuid().as_raw()).unwrap();

        assert_eq!(mode(builds.parent().unwrap()), 0o700);
        assert_eq!(mode(&builds), 0o700);
    }
}
