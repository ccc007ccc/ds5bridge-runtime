//! Orchestrate a policy-verified prebuilt release into one exact cache entry.
//!
//! Fetching, signature verification and module inspection remain in their
//! specialized modules. This layer supplies the transaction glue: accept one
//! verified index checkpoint, select the exact running target, stage compressed
//! bytes privately, publish an immutable cache entry, and only then persist the
//! selected candidate.

use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{open, Mode, OFlags};

use crate::artifact::{self, CachedBundle};
use crate::fetch::{DownloadedArtifact, FetchError, ReleaseFetcher};
use crate::{
    select_index_artifact, update_state, ArtifactOrigin, Contract, Error, IndexArtifact, Target,
    ValidatedBundle, VerifiedIndex,
};

const MAX_DOWNLOAD_STAGING_ATTEMPTS: u64 = 32;
static DOWNLOAD_STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseAvailability {
    Exact,
    NoExact,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseSnapshot {
    target: Target,
    verified_index: VerifiedIndex,
    availability: ReleaseAvailability,
    artifact: Option<IndexArtifact>,
}

impl ReleaseSnapshot {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn availability(&self) -> ReleaseAvailability {
        self.availability
    }

    pub fn generated_at(&self) -> u64 {
        self.verified_index.index.generated_at
    }

    pub fn index_sha256(&self) -> &str {
        &self.verified_index.sha256
    }

    pub fn artifact(&self) -> Option<&IndexArtifact> {
        self.artifact.as_ref()
    }
}

#[derive(Debug, Clone)]
pub struct AcquisitionPaths {
    pub state_path: PathBuf,
    pub cache_root: PathBuf,
    pub download_root: PathBuf,
}

impl AcquisitionPaths {
    pub fn new(
        state_path: impl Into<PathBuf>,
        cache_root: impl Into<PathBuf>,
        download_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            state_path: state_path.into(),
            cache_root: cache_root.into(),
            download_root: download_root.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AcquisitionError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error(transparent)]
    State(#[from] Error),
    #[error(transparent)]
    Preparation(#[from] artifact::PreparationError),
    #[error("the release snapshot does not contain an exact installable artifact")]
    NoInstallableArtifact,
    #[error("release snapshot target changed: expected {expected:?}, got {actual:?}")]
    TargetMismatch { expected: Target, actual: Target },
    #[error("release snapshot exact artifact changed during validation")]
    SnapshotMismatch,
    #[error("network release acquisition returned a non-release cache origin: {0:?}")]
    UnexpectedOrigin(ArtifactOrigin),
    #[error("existing immutable cache entry does not match the verified manifest: {0}")]
    CachedBundleMismatch(PathBuf),
    #[error("private acquisition directory is unsafe: {0}")]
    UnsafeDirectory(PathBuf),
    #[error("acquisition directory I/O at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot allocate a private acquisition staging directory below {0}")]
    CannotAllocateStaging(PathBuf),
}

impl AcquisitionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Fetch(FetchError::Validation(Error::NoTrustedSigningKeys)) => {
                "release_key_not_configured"
            }
            Self::Fetch(_) => "release_fetch_failed",
            Self::State(Error::IndexRollback { .. } | Error::IndexEquivocation(_)) => {
                "release_index_rejected"
            }
            Self::State(Error::PendingAttempt | Error::LoadedAttempt) => "release_install_blocked",
            Self::State(_) => "kernel_state_invalid",
            Self::NoInstallableArtifact => "release_not_installable",
            Self::TargetMismatch { .. } | Self::SnapshotMismatch => "release_snapshot_stale",
            Self::Preparation(_)
            | Self::UnexpectedOrigin(_)
            | Self::CachedBundleMismatch(_)
            | Self::UnsafeDirectory(_)
            | Self::Io { .. }
            | Self::CannotAllocateStaging(_) => "release_install_failed",
        }
    }
}

pub type AcquisitionResult<T> = std::result::Result<T, AcquisitionError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcquisitionProgress {
    ValidatingSnapshot,
    FetchingManifest,
    CheckingCache,
    DownloadingModules,
    PublishingCache,
    SelectingCandidate,
}

/// Fetch and persist a verified stable-index checkpoint. Metadata refresh is
/// deliberately separate from installation so a daemon can do it without
/// making any module bytes loadable.
pub fn refresh_release(
    fetcher: &ReleaseFetcher,
    target: &Target,
    state_path: &Path,
) -> AcquisitionResult<ReleaseSnapshot> {
    refresh_release_with(fetcher, fetcher.contract(), target, state_path)
}

/// Install the exact artifact recorded by a previously verified snapshot.
/// Callers cannot supply a URL, release tag, filename or alternate contract.
pub fn install_prebuilt(
    fetcher: &ReleaseFetcher,
    target: &Target,
    paths: &AcquisitionPaths,
    snapshot: &ReleaseSnapshot,
) -> AcquisitionResult<CachedBundle> {
    install_prebuilt_with_progress(fetcher, target, paths, snapshot, |_| {})
}

pub fn install_prebuilt_with_progress(
    fetcher: &ReleaseFetcher,
    target: &Target,
    paths: &AcquisitionPaths,
    snapshot: &ReleaseSnapshot,
    mut progress: impl FnMut(AcquisitionProgress),
) -> AcquisitionResult<CachedBundle> {
    install_prebuilt_from_source(
        fetcher,
        fetcher.contract(),
        target,
        paths,
        snapshot,
        &mut progress,
    )
}

/// Publish a locally built bundle only after the canonical build orchestrator
/// has validated its manifest and reproducible artifact pair. Local builds do
/// not mutate the verified stable-index checkpoint, but selection still uses the
/// same locked manager state and exact content-addressed cache.
pub fn publish_local_build(
    bundle: &ValidatedBundle,
    source_directory: &Path,
    contract: &Contract,
    target: &Target,
    paths: &AcquisitionPaths,
) -> AcquisitionResult<CachedBundle> {
    if bundle.origin != ArtifactOrigin::ExplicitLocalBuild {
        return Err(AcquisitionError::UnexpectedOrigin(bundle.origin));
    }
    artifact::validate_receipt_bundle(bundle, contract, target)?;
    ensure_private_directory(&paths.cache_root)?;
    let cached = artifact::publish_bundle(
        bundle,
        source_directory,
        &paths.cache_root,
        contract,
        target,
    )?;
    update_state(&paths.state_path, |state| {
        state.select_candidate(&cached.bundle)
    })?;
    Ok(cached)
}

trait ReleaseSource {
    fn fetch_verified_index(&self) -> Result<VerifiedIndex, FetchError>;

    fn fetch_validated_manifest(
        &self,
        selected: &IndexArtifact,
        target: &Target,
    ) -> Result<ValidatedBundle, FetchError>;

    fn fetch_module_bundle(
        &self,
        selected: &IndexArtifact,
        bundle: &ValidatedBundle,
        target: &Target,
        output_directory: &Path,
    ) -> Result<Vec<DownloadedArtifact>, FetchError>;
}

impl ReleaseSource for ReleaseFetcher {
    fn fetch_verified_index(&self) -> Result<VerifiedIndex, FetchError> {
        ReleaseFetcher::fetch_verified_index(self)
    }

    fn fetch_validated_manifest(
        &self,
        selected: &IndexArtifact,
        target: &Target,
    ) -> Result<ValidatedBundle, FetchError> {
        ReleaseFetcher::fetch_validated_manifest(self, selected, target)
    }

    fn fetch_module_bundle(
        &self,
        selected: &IndexArtifact,
        bundle: &ValidatedBundle,
        target: &Target,
        output_directory: &Path,
    ) -> Result<Vec<DownloadedArtifact>, FetchError> {
        ReleaseFetcher::fetch_module_bundle(self, selected, bundle, target, output_directory)
    }
}

fn refresh_release_with(
    source: &impl ReleaseSource,
    contract: &Contract,
    target: &Target,
    state_path: &Path,
) -> AcquisitionResult<ReleaseSnapshot> {
    let verified_index = source.fetch_verified_index()?;
    let selection = select_index_artifact(contract, &verified_index.index, target);
    let (availability, artifact) = match selection {
        Ok(artifact) => (ReleaseAvailability::Exact, Some(artifact.clone())),
        Err(Error::NoArtifact { .. }) => (ReleaseAvailability::NoExact, None),
        Err(Error::RevokedArtifact { .. }) => {
            let revoked = verified_index
                .index
                .artifacts
                .iter()
                .find(|artifact| {
                    artifact.architecture == target.architecture
                        && artifact.kernel_release == target.kernel_release
                })
                .cloned()
                .ok_or(AcquisitionError::SnapshotMismatch)?;
            (ReleaseAvailability::Revoked, Some(revoked))
        }
        Err(error) => return Err(error.into()),
    };

    update_state(state_path, |state| state.accept_index(&verified_index))?;
    Ok(ReleaseSnapshot {
        target: target.clone(),
        verified_index,
        availability,
        artifact,
    })
}

#[cfg(test)]
fn install_prebuilt_with(
    source: &impl ReleaseSource,
    contract: &Contract,
    target: &Target,
    paths: &AcquisitionPaths,
    snapshot: &ReleaseSnapshot,
) -> AcquisitionResult<CachedBundle> {
    install_prebuilt_from_source(source, contract, target, paths, snapshot, &mut |_| {})
}

fn install_prebuilt_from_source(
    source: &impl ReleaseSource,
    contract: &Contract,
    target: &Target,
    paths: &AcquisitionPaths,
    snapshot: &ReleaseSnapshot,
    progress: &mut dyn FnMut(AcquisitionProgress),
) -> AcquisitionResult<CachedBundle> {
    progress(AcquisitionProgress::ValidatingSnapshot);
    if snapshot.target != *target {
        return Err(AcquisitionError::TargetMismatch {
            expected: snapshot.target.clone(),
            actual: target.clone(),
        });
    }
    let selected = snapshot
        .artifact
        .as_ref()
        .filter(|_| snapshot.availability == ReleaseAvailability::Exact)
        .ok_or(AcquisitionError::NoInstallableArtifact)?;
    let current = select_index_artifact(contract, &snapshot.verified_index.index, target)?;
    if current != selected {
        return Err(AcquisitionError::SnapshotMismatch);
    }

    // Checkpoint before any manifest/module request. A newer index accepted by
    // another frontend makes this stale snapshot fail before network or cache
    // work. The same checkpoint is checked again immediately before selection.
    update_state(&paths.state_path, |state| {
        state.accept_index(&snapshot.verified_index)
    })?;

    ensure_private_directory(&paths.download_root)?;
    let cache_exists = validate_optional_private_directory(&paths.cache_root)?;

    progress(AcquisitionProgress::FetchingManifest);
    let bundle = source.fetch_validated_manifest(selected, target)?;
    artifact::validate_receipt_bundle(&bundle, contract, target)?;
    if bundle.origin != ArtifactOrigin::SignedRelease {
        return Err(AcquisitionError::UnexpectedOrigin(bundle.origin));
    }
    if bundle.manifest_sha256 != selected.manifest_sha256 {
        return Err(AcquisitionError::SnapshotMismatch);
    }

    progress(AcquisitionProgress::CheckingCache);
    if cache_exists {
        if let Some(cached) = load_existing_cached(&bundle, &paths.cache_root, contract, target)? {
            progress(AcquisitionProgress::SelectingCandidate);
            select_cached(paths, snapshot, &cached)?;
            return Ok(cached);
        }
    }

    let staging = DownloadStaging::create(&paths.download_root, &bundle)?;
    progress(AcquisitionProgress::DownloadingModules);
    source.fetch_module_bundle(selected, &bundle, target, staging.path())?;
    ensure_private_directory(&paths.cache_root)?;
    progress(AcquisitionProgress::PublishingCache);
    let cached =
        artifact::publish_bundle(&bundle, staging.path(), &paths.cache_root, contract, target)?;
    staging.cleanup()?;
    progress(AcquisitionProgress::SelectingCandidate);
    select_cached(paths, snapshot, &cached)?;
    Ok(cached)
}

fn load_existing_cached(
    bundle: &ValidatedBundle,
    cache_root: &Path,
    contract: &Contract,
    target: &Target,
) -> AcquisitionResult<Option<CachedBundle>> {
    let cache_directory = cache_root.join(&bundle.manifest_sha256);
    match fs::symlink_metadata(&cache_directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error(&cache_directory, source)),
        Ok(_) => {
            let cached = artifact::load_cached_bundle(&cache_directory, contract, target)?;
            if cached.bundle != *bundle {
                return Err(AcquisitionError::CachedBundleMismatch(cache_directory));
            }
            Ok(Some(cached))
        }
    }
}

fn select_cached(
    paths: &AcquisitionPaths,
    snapshot: &ReleaseSnapshot,
    cached: &CachedBundle,
) -> AcquisitionResult<()> {
    update_state(&paths.state_path, |state| {
        state.accept_index(&snapshot.verified_index)?;
        state.select_candidate(&cached.bundle)
    })?;
    Ok(())
}

struct DownloadStaging {
    root: PathBuf,
    path: PathBuf,
    expected_files: Vec<String>,
    active: bool,
}

impl DownloadStaging {
    fn create(root: &Path, bundle: &ValidatedBundle) -> AcquisitionResult<Self> {
        let expected_files = bundle
            .modules
            .iter()
            .map(|module| module.file.clone())
            .collect();
        for _ in 0..MAX_DOWNLOAD_STAGING_ATTEMPTS {
            let sequence = DOWNLOAD_STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!(".download-{}-{sequence}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    require_private_directory(&path)?;
                    return Ok(Self {
                        root: root.to_owned(),
                        path,
                        expected_files,
                        active: true,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(source) => return Err(io_error(&path, source)),
            }
        }
        Err(AcquisitionError::CannotAllocateStaging(root.to_owned()))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn cleanup(mut self) -> AcquisitionResult<()> {
        self.cleanup_inner()?;
        self.active = false;
        Ok(())
    }

    fn cleanup_inner(&self) -> AcquisitionResult<()> {
        for name in &self.expected_files {
            remove_known_file(&self.path.join(name))?;
        }
        fs::remove_dir(&self.path).map_err(|source| io_error(&self.path, source))?;
        sync_directory(&self.root)
    }
}

impl Drop for DownloadStaging {
    fn drop(&mut self) {
        if self.active {
            let _ = self.cleanup_inner();
        }
    }
}

fn ensure_private_directory(path: &Path) -> AcquisitionResult<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|source| io_error(path, source))?;
    require_private_directory(path)
}

fn validate_optional_private_directory(path: &Path) -> AcquisitionResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            require_private_directory(path)?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(io_error(path, source)),
    }
}

fn require_private_directory(path: &Path) -> AcquisitionResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(AcquisitionError::UnsafeDirectory(path.to_owned()));
    }
    Ok(())
}

fn remove_known_file(path: &Path) -> AcquisitionResult<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error(path, source)),
    }
}

fn sync_directory(path: &Path) -> AcquisitionResult<()> {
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

fn io_error(path: &Path, source: std::io::Error) -> AcquisitionError {
    AcquisitionError::Io {
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{load_state, ArtifactOrigin, Attempt, ReleaseIndex, ValidatedModule};
    use object::write::Object as WriteObject;
    use object::{Architecture, BinaryFormat, Endianness, SectionKind};
    use std::cell::Cell;
    use std::fs::OpenOptions;
    use std::io::{Cursor, Write};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::rc::Rc;

    const RELEASE: &str = "6.16.12-test";

    #[derive(Clone)]
    struct FakeSource {
        index: VerifiedIndex,
        bundle: ValidatedBundle,
        modules: Vec<Vec<u8>>,
        fail_modules: bool,
        unexpected_download: bool,
        accept_during_download: Option<(PathBuf, VerifiedIndex)>,
        manifest_calls: Rc<Cell<u32>>,
        module_calls: Rc<Cell<u32>>,
    }

    impl FakeSource {
        fn fixture() -> (Contract, Target, Self) {
            let (module, compressed) = fixture_module("ds5bridge_vhci", 4);
            let mut contract = Contract::embedded().unwrap();
            contract.bundle.load_order = vec![module.name.clone()];
            contract
                .bundle
                .modules
                .retain(|candidate| candidate.name == module.name);
            contract.validate().unwrap();

            let target = Target {
                architecture: "x86_64".into(),
                kernel_release: RELEASE.into(),
            };
            let bundle = ValidatedBundle {
                origin: ArtifactOrigin::SignedRelease,
                target_id: "test-x86_64".into(),
                architecture: target.architecture.clone(),
                kernel_release: target.kernel_release.clone(),
                bundle_name: contract.bundle.name.clone(),
                implementation_stage: 8,
                descriptor_contract_revision: contract.bundle.descriptor_contract_revision,
                manifest_sha256: "a".repeat(64),
                modules: vec![module],
            };
            let index = VerifiedIndex {
                index: ReleaseIndex {
                    schema: 2,
                    channel: "stable".into(),
                    generated_at: 10,
                    artifacts: vec![index_artifact(&target, &contract, &bundle, false)],
                },
                sha256: "b".repeat(64),
            };
            (
                contract,
                target,
                Self {
                    index,
                    bundle,
                    modules: vec![compressed],
                    fail_modules: false,
                    unexpected_download: false,
                    accept_during_download: None,
                    manifest_calls: Rc::new(Cell::new(0)),
                    module_calls: Rc::new(Cell::new(0)),
                },
            )
        }
    }

    impl ReleaseSource for FakeSource {
        fn fetch_verified_index(&self) -> Result<VerifiedIndex, FetchError> {
            Ok(self.index.clone())
        }

        fn fetch_validated_manifest(
            &self,
            selected: &IndexArtifact,
            target: &Target,
        ) -> Result<ValidatedBundle, FetchError> {
            self.manifest_calls.set(self.manifest_calls.get() + 1);
            assert_eq!(selected.manifest_sha256, self.bundle.manifest_sha256);
            assert_eq!(target.kernel_release, self.bundle.kernel_release);
            Ok(self.bundle.clone())
        }

        fn fetch_module_bundle(
            &self,
            selected: &IndexArtifact,
            bundle: &ValidatedBundle,
            target: &Target,
            output_directory: &Path,
        ) -> Result<Vec<DownloadedArtifact>, FetchError> {
            self.module_calls.set(self.module_calls.get() + 1);
            assert_eq!(selected.manifest_sha256, bundle.manifest_sha256);
            assert_eq!(target.kernel_release, bundle.kernel_release);
            if self.fail_modules {
                write_private(&output_directory.join(&bundle.modules[0].file), b"partial");
                return Err(FetchError::HttpStatus(503));
            }

            let mut downloaded = Vec::with_capacity(bundle.modules.len());
            for (module, bytes) in bundle.modules.iter().zip(&self.modules) {
                let path = output_directory.join(&module.file);
                write_private(&path, bytes);
                downloaded.push(DownloadedArtifact {
                    name: module.name.clone(),
                    path,
                    size: module.size,
                    sha256: module.compressed_sha256.clone(),
                });
            }
            if self.unexpected_download {
                write_private(
                    &output_directory.join("unexpected"),
                    b"do not delete broadly",
                );
            }
            if let Some((state_path, checkpoint)) = &self.accept_during_download {
                update_state(state_path, |state| state.accept_index(checkpoint)).unwrap();
            }
            Ok(downloaded)
        }
    }

    fn fixture_module(name: &str, abi: u32) -> (ValidatedModule, Vec<u8>) {
        let version = "0.10.0";
        let stage = 8;
        let vermagic = format!("{RELEASE} SMP preempt mod_unload ");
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
            vermagic,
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

    fn index_artifact(
        target: &Target,
        contract: &Contract,
        bundle: &ValidatedBundle,
        revoked: bool,
    ) -> IndexArtifact {
        IndexArtifact {
            architecture: target.architecture.clone(),
            kernel_release: target.kernel_release.clone(),
            release_tag: "kernel-v1.0.0".into(),
            bundle_name: contract.bundle.name.clone(),
            manifest_asset: "manifest.json".into(),
            manifest_signature_asset: "manifest.json.minisig".into(),
            manifest_sha256: bundle.manifest_sha256.clone(),
            revoked,
        }
    }

    fn paths(root: &Path) -> AcquisitionPaths {
        AcquisitionPaths::new(
            root.join("state/state.json"),
            root.join("cache"),
            root.join("downloads"),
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

    fn assert_no_download_staging(root: &Path) {
        let downloads = root.join("downloads");
        if downloads.exists() {
            assert!(fs::read_dir(downloads).unwrap().next().is_none());
        }
    }

    #[test]
    fn refresh_accepts_checkpoint_and_reports_exact_artifact() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, source) = FakeSource::fixture();
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths(root.path()).state_path)
                .unwrap();

        assert_eq!(snapshot.target(), &target);
        assert_eq!(snapshot.availability(), ReleaseAvailability::Exact);
        assert_eq!(snapshot.generated_at(), 10);
        assert_eq!(snapshot.index_sha256(), "b".repeat(64));
        assert_eq!(
            snapshot.artifact().unwrap().manifest_sha256,
            source.bundle.manifest_sha256
        );
        assert_eq!(
            load_state(&paths(root.path()).state_path)
                .unwrap()
                .accepted_index
                .unwrap()
                .sha256,
            snapshot.index_sha256()
        );
    }

    #[test]
    fn refresh_records_no_exact_and_revoked_without_selecting_a_candidate() {
        let no_exact_root = tempfile::tempdir().unwrap();
        let (contract, target, mut source) = FakeSource::fixture();
        source.index.index.artifacts[0].kernel_release = "other-kernel".into();
        let no_exact = refresh_release_with(
            &source,
            &contract,
            &target,
            &paths(no_exact_root.path()).state_path,
        )
        .unwrap();
        assert_eq!(no_exact.availability(), ReleaseAvailability::NoExact);
        assert!(no_exact.artifact().is_none());
        assert!(matches!(
            install_prebuilt_with(
                &source,
                &contract,
                &target,
                &paths(no_exact_root.path()),
                &no_exact,
            ),
            Err(AcquisitionError::NoInstallableArtifact)
        ));

        let revoked_root = tempfile::tempdir().unwrap();
        let (contract, target, mut source) = FakeSource::fixture();
        source.index.index.artifacts[0].revoked = true;
        let revoked = refresh_release_with(
            &source,
            &contract,
            &target,
            &paths(revoked_root.path()).state_path,
        )
        .unwrap();
        assert_eq!(revoked.availability(), ReleaseAvailability::Revoked);
        assert!(revoked.artifact().unwrap().revoked);
        assert!(matches!(
            install_prebuilt_with(
                &source,
                &contract,
                &target,
                &paths(revoked_root.path()),
                &revoked,
            ),
            Err(AcquisitionError::NoInstallableArtifact)
        ));
        assert!(load_state(&paths(revoked_root.path()).state_path)
            .unwrap()
            .selected_candidate
            .is_none());
    }

    #[test]
    fn prebuilt_install_publishes_cache_and_selects_exact_signed_candidate() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, source) = FakeSource::fixture();
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();
        let cached = install_prebuilt_with(&source, &contract, &target, &paths, &snapshot).unwrap();

        assert_eq!(source.manifest_calls.get(), 1);
        assert_eq!(source.module_calls.get(), 1);
        assert_eq!(cached.bundle.manifest_sha256, source.bundle.manifest_sha256);
        assert!(cached.path.ends_with(&source.bundle.manifest_sha256));
        let selected = load_state(&paths.state_path)
            .unwrap()
            .selected_candidate
            .unwrap();
        assert_eq!(selected.manifest_sha256, source.bundle.manifest_sha256);
        assert_eq!(selected.target.kernel_release, RELEASE);
        assert_eq!(selected.origin, ArtifactOrigin::SignedRelease);
        assert_no_download_staging(root.path());
    }

    #[test]
    fn an_existing_exact_cache_entry_is_revalidated_without_redownloading_modules() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, source) = FakeSource::fixture();
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();
        install_prebuilt_with(&source, &contract, &target, &paths, &snapshot).unwrap();
        source.manifest_calls.set(0);
        source.module_calls.set(0);

        let cached = install_prebuilt_with(&source, &contract, &target, &paths, &snapshot).unwrap();

        assert_eq!(source.manifest_calls.get(), 1);
        assert_eq!(source.module_calls.get(), 0);
        assert_eq!(cached.bundle, source.bundle);
        assert_no_download_staging(root.path());
    }

    #[test]
    fn stale_snapshot_is_rejected_before_manifest_or_module_network_work() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, source) = FakeSource::fixture();
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();
        update_state(&paths.state_path, |state| {
            state.accept_index(&VerifiedIndex {
                index: ReleaseIndex {
                    generated_at: 11,
                    ..source.index.index.clone()
                },
                sha256: "c".repeat(64),
            })
        })
        .unwrap();

        assert!(matches!(
            install_prebuilt_with(&source, &contract, &target, &paths, &snapshot),
            Err(AcquisitionError::State(Error::IndexRollback {
                accepted: 11,
                offered: 10
            }))
        ));
        assert_eq!(source.manifest_calls.get(), 0);
        assert_eq!(source.module_calls.get(), 0);
        assert!(!paths.cache_root.exists());
        assert!(!paths.download_root.exists());
    }

    #[test]
    fn a_newer_index_accepted_during_download_prevents_final_selection() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, mut source) = FakeSource::fixture();
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();
        source.accept_during_download = Some((
            paths.state_path.clone(),
            VerifiedIndex {
                index: ReleaseIndex {
                    generated_at: 11,
                    ..source.index.index.clone()
                },
                sha256: "c".repeat(64),
            },
        ));

        assert!(matches!(
            install_prebuilt_with(&source, &contract, &target, &paths, &snapshot),
            Err(AcquisitionError::State(Error::IndexRollback {
                accepted: 11,
                offered: 10
            }))
        ));
        assert!(paths
            .cache_root
            .join(&source.bundle.manifest_sha256)
            .exists());
        assert!(load_state(&paths.state_path)
            .unwrap()
            .selected_candidate
            .is_none());
        assert_no_download_staging(root.path());
    }

    #[test]
    fn failed_download_cleans_only_known_private_staging_and_does_not_select() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, mut source) = FakeSource::fixture();
        source.fail_modules = true;
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();

        assert!(matches!(
            install_prebuilt_with(&source, &contract, &target, &paths, &snapshot),
            Err(AcquisitionError::Fetch(FetchError::HttpStatus(503)))
        ));
        assert!(load_state(&paths.state_path)
            .unwrap()
            .selected_candidate
            .is_none());
        assert!(!paths.cache_root.exists());
        assert_no_download_staging(root.path());
    }

    #[test]
    fn an_unexpected_staging_entry_is_never_recursively_deleted_or_selected() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, mut source) = FakeSource::fixture();
        source.unexpected_download = true;
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();

        assert!(matches!(
            install_prebuilt_with(&source, &contract, &target, &paths, &snapshot),
            Err(AcquisitionError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::DirectoryNotEmpty
        ));
        assert!(paths
            .cache_root
            .join(&source.bundle.manifest_sha256)
            .exists());
        assert!(load_state(&paths.state_path)
            .unwrap()
            .selected_candidate
            .is_none());
        let staging = fs::read_dir(&paths.download_root)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(
            fs::read(staging.join("unexpected")).unwrap(),
            b"do not delete broadly"
        );
    }

    #[test]
    fn pending_load_blocks_final_selection_but_leaves_the_immutable_cache() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, source) = FakeSource::fixture();
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();
        update_state(&paths.state_path, |state| {
            state.begin_attempt(Attempt {
                boot_id: "boot".into(),
                kernel_release: RELEASE.into(),
                manifest_sha256: "d".repeat(64),
            })
        })
        .unwrap();

        assert!(matches!(
            install_prebuilt_with(&source, &contract, &target, &paths, &snapshot),
            Err(AcquisitionError::State(Error::PendingAttempt))
        ));
        assert!(paths
            .cache_root
            .join(&source.bundle.manifest_sha256)
            .exists());
        assert!(load_state(&paths.state_path)
            .unwrap()
            .selected_candidate
            .is_none());
        assert_no_download_staging(root.path());
    }

    #[test]
    fn target_and_private_directory_mismatches_fail_before_remote_payloads() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, source) = FakeSource::fixture();
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();
        let other_target = Target {
            architecture: target.architecture.clone(),
            kernel_release: "other".into(),
        };
        assert!(matches!(
            install_prebuilt_with(&source, &contract, &other_target, &paths, &snapshot),
            Err(AcquisitionError::TargetMismatch { .. })
        ));
        assert_eq!(source.manifest_calls.get(), 0);

        fs::create_dir_all(&paths.download_root).unwrap();
        fs::set_permissions(&paths.download_root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            install_prebuilt_with(&source, &contract, &target, &paths, &snapshot),
            Err(AcquisitionError::UnsafeDirectory(path)) if path == paths.download_root
        ));
        assert_eq!(source.manifest_calls.get(), 0);
        assert_eq!(source.module_calls.get(), 0);
    }

    #[test]
    fn a_non_release_bundle_cannot_enter_the_signed_release_cache_path() {
        let root = tempfile::tempdir().unwrap();
        let (contract, target, mut source) = FakeSource::fixture();
        source.bundle.origin = ArtifactOrigin::ExplicitLocalBuild;
        let paths = paths(root.path());
        let snapshot =
            refresh_release_with(&source, &contract, &target, &paths.state_path).unwrap();

        assert!(matches!(
            install_prebuilt_with(&source, &contract, &target, &paths, &snapshot),
            Err(AcquisitionError::UnexpectedOrigin(
                ArtifactOrigin::ExplicitLocalBuild
            ))
        ));
        assert_eq!(source.module_calls.get(), 0);
        assert!(load_state(&paths.state_path)
            .unwrap()
            .selected_candidate
            .is_none());
    }
}
