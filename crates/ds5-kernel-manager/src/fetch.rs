//! Bounded acquisition of release metadata and compressed modules.
//!
//! Public methods construct every URL from the embedded repository contract.
//! Redirects are followed manually so every hop is checked before a connection
//! is made. Downloaded modules remain inert private files until the artifact
//! layer independently decompresses and inspects them.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{open, Mode, OFlags};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    artifact, local_build, Contract, Error, IndexArtifact, MetadataSignaturePolicy, Target,
    ValidatedBundle, ValidatedModule, VerifiedIndex,
};

pub const MAX_INDEX_SIZE: u64 = 4 * 1024 * 1024;
pub const MAX_MANIFEST_SIZE: u64 = 2 * 1024 * 1024;
pub const MAX_SIGNATURE_SIZE: u64 = 32 * 1024;

const MAX_URL_SIZE: usize = 8 * 1024;
const MAX_RESPONSE_HEADER_SIZE: usize = 32 * 1024;
const MAX_REDIRECTS: u32 = 4;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const ARTIFACT_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchedSignedDocument {
    pub(crate) payload: Vec<u8>,
    pub(crate) signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedArtifact {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error(transparent)]
    Validation(#[from] Error),
    #[error(transparent)]
    Preparation(#[from] artifact::PreparationError),
    #[error(transparent)]
    LocalBuild(#[from] local_build::LocalBuildError),
    #[error("release URL is invalid: {0}")]
    InvalidUrl(#[from] url::ParseError),
    #[error("release URL exceeds the {MAX_URL_SIZE}-byte limit")]
    UrlTooLong,
    #[error("release URL contains credentials")]
    UrlCredentials,
    #[error("release URL scheme is not allowed: {0}")]
    UrlScheme(String),
    #[error("release URL host is not allowed: {0}")]
    UrlHost(String),
    #[error("release URL uses a non-default port")]
    UrlPort,
    #[error("release URL contains a fragment")]
    UrlFragment,
    #[error("release transport failed: {0}")]
    Transport(#[from] ureq::Error),
    #[error("release request exceeded its total deadline")]
    DeadlineExceeded,
    #[error("release server returned HTTP status {0}")]
    HttpStatus(u16),
    #[error("release redirect has no single valid Location header")]
    RedirectLocation,
    #[error("release response exceeded the {0}-redirect limit")]
    RedirectLimit(u32),
    #[error("release response has an invalid Content-Length header")]
    InvalidContentLength,
    #[error("release response Content-Length values disagree")]
    ConflictingContentLength,
    #[error("release response uses unsupported Content-Encoding: {0}")]
    ContentEncoding(String),
    #[error("release response exceeds the {limit}-byte limit")]
    ResponseTooLarge { limit: u64 },
    #[error("release response size mismatch: expected {expected}, got {actual}")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("release response SHA-256 mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },
    #[error("release response body failed: {0}")]
    Body(#[source] std::io::Error),
    #[error("release signature is not UTF-8")]
    SignatureEncoding,
    #[error("unsafe release download directory: {0}")]
    UnsafeDirectory(PathBuf),
    #[error("release download directory is not empty: {0}")]
    OutputNotEmpty(PathBuf),
    #[error("release download I/O at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

pub type FetchResult<T> = std::result::Result<T, FetchError>;

pub struct ReleaseFetcher {
    contract: Contract,
    base_url: Url,
    client: HttpClient,
}

impl ReleaseFetcher {
    pub fn new(contract: &Contract) -> FetchResult<Self> {
        contract.validate()?;
        let base_url = Url::parse("https://github.com/")?;
        Ok(Self {
            contract: contract.clone(),
            base_url,
            client: HttpClient::production(),
        })
    }

    pub fn contract(&self) -> &Contract {
        &self.contract
    }

    pub fn fetch_verified_index(&self) -> FetchResult<VerifiedIndex> {
        let document = self.fetch_stable_index_document()?;
        Ok(crate::parse_verified_index(
            &self.contract,
            &document.payload,
            &document.signature,
        )?)
    }

    pub fn fetch_verified_local_build_plan(
        &self,
    ) -> FetchResult<local_build::VerifiedLocalBuildPlan> {
        let payload_url = self.asset_url(
            Some(&self.contract.local_build.release_tag),
            &self.contract.local_build.plan_asset,
        )?;
        let signature_url = self.asset_url(
            Some(&self.contract.local_build.release_tag),
            &self.contract.local_build.plan_signature_asset,
        )?;
        let document = self.fetch_signed_document(
            &payload_url,
            local_build::MAX_LOCAL_BUILD_PLAN_SIZE,
            &signature_url,
            METADATA_TIMEOUT,
        )?;
        Ok(local_build::parse_verified_plan(
            &self.contract,
            &document.payload,
            &document.signature,
        )?)
    }

    pub fn fetch_local_build_source(
        &self,
        verified: &local_build::VerifiedLocalBuildPlan,
        output_directory: &Path,
    ) -> FetchResult<DownloadedArtifact> {
        local_build::validate_plan(&self.contract, &verified.plan)?;
        require_private_empty_directory(output_directory)?;
        let archive = &verified.plan.source.archive;
        let url = self.asset_url(
            Some(&self.contract.local_build.release_tag),
            &self.contract.local_build.source_asset,
        )?;
        let downloaded = self.client.download_exact_asset(
            &url,
            &archive.file,
            archive.size,
            &archive.sha256,
            output_directory,
            local_build::MAX_SOURCE_ARCHIVE_SIZE,
            ARTIFACT_TIMEOUT,
        )?;
        sync_directory(output_directory)?;
        Ok(downloaded)
    }

    pub fn fetch_local_build_builder(
        &self,
        verified: &local_build::VerifiedLocalBuildPlan,
        builder: &local_build::LocalBuildBuilderPlan,
        output_directory: &Path,
    ) -> FetchResult<DownloadedArtifact> {
        local_build::validate_plan(&self.contract, &verified.plan)?;
        if !verified
            .plan
            .builders
            .iter()
            .any(|candidate| candidate == builder)
        {
            return Err(local_build::LocalBuildError::InvalidPlan("builders.selection").into());
        }
        require_private_empty_directory(output_directory)?;
        let url = self.asset_url(Some(&builder.release_tag), &builder.archive.file)?;
        let downloaded = self.client.download_exact_asset(
            &url,
            &builder.archive.file,
            builder.archive.size,
            &builder.archive.sha256,
            output_directory,
            local_build::MAX_BUILDER_ARCHIVE_SIZE,
            ARTIFACT_TIMEOUT,
        )?;
        sync_directory(output_directory)?;
        Ok(downloaded)
    }

    pub fn fetch_validated_manifest(
        &self,
        selected: &IndexArtifact,
        target: &Target,
    ) -> FetchResult<ValidatedBundle> {
        let document = self.fetch_manifest_document(selected, target)?;
        let verified = crate::parse_verified_manifest(
            &self.contract,
            &document.payload,
            &document.signature,
            &selected.manifest_sha256,
        )?;
        Ok(crate::validate_selected_manifest(
            &self.contract,
            selected,
            &verified,
            target,
        )?)
    }

    fn fetch_stable_index_document(&self) -> FetchResult<FetchedSignedDocument> {
        let payload_url = self.asset_url(None, &self.contract.release.stable_index_asset)?;
        let signature_url =
            self.asset_url(None, &self.contract.release.stable_index_signature_asset)?;
        self.fetch_signed_document(
            &payload_url,
            MAX_INDEX_SIZE,
            &signature_url,
            METADATA_TIMEOUT,
        )
    }

    fn fetch_manifest_document(
        &self,
        selected: &IndexArtifact,
        target: &Target,
    ) -> FetchResult<FetchedSignedDocument> {
        self.validate_selected_entry(selected, target)?;
        let payload_url = self.asset_url(Some(&selected.release_tag), &selected.manifest_asset)?;
        let signature_url = self.asset_url(
            Some(&selected.release_tag),
            &selected.manifest_signature_asset,
        )?;
        let document = self.fetch_signed_document(
            &payload_url,
            MAX_MANIFEST_SIZE,
            &signature_url,
            METADATA_TIMEOUT,
        )?;
        crate::verify_sha256(Cursor::new(&document.payload), &selected.manifest_sha256)?;
        Ok(document)
    }

    pub fn fetch_module_bundle(
        &self,
        selected: &IndexArtifact,
        bundle: &ValidatedBundle,
        target: &Target,
        output_directory: &Path,
    ) -> FetchResult<Vec<DownloadedArtifact>> {
        self.validate_selected_entry(selected, target)?;
        artifact::validate_receipt_bundle(bundle, &self.contract, target)?;
        if selected.manifest_sha256 != bundle.manifest_sha256 {
            return Err(FetchError::HashMismatch {
                expected: selected.manifest_sha256.clone(),
                actual: bundle.manifest_sha256.clone(),
            });
        }
        require_private_empty_directory(output_directory)?;

        let mut downloaded = Vec::with_capacity(bundle.modules.len());
        let result = (|| {
            for module in &bundle.modules {
                let url = self.asset_url(Some(&selected.release_tag), &module.file)?;
                downloaded.push(self.client.download_module(
                    &url,
                    module,
                    output_directory,
                    ARTIFACT_TIMEOUT,
                )?);
            }
            sync_directory(output_directory)?;
            Ok(())
        })();
        if let Err(error) = result {
            cleanup_downloads(bundle, output_directory)?;
            return Err(error);
        }
        Ok(downloaded)
    }

    fn fetch_signed_document(
        &self,
        payload_url: &Url,
        payload_limit: u64,
        signature_url: &Url,
        timeout: Duration,
    ) -> FetchResult<FetchedSignedDocument> {
        let payload = self
            .client
            .fetch_bytes(payload_url, payload_limit, timeout)?;
        let signature = match self.contract.trust.metadata_signatures {
            MetadataSignaturePolicy::Disabled => String::new(),
            MetadataSignaturePolicy::Required => {
                let signature =
                    self.client
                        .fetch_bytes(signature_url, MAX_SIGNATURE_SIZE, timeout)?;
                String::from_utf8(signature).map_err(|_| FetchError::SignatureEncoding)?
            }
        };
        Ok(FetchedSignedDocument { payload, signature })
    }

    fn validate_selected_entry(
        &self,
        selected: &IndexArtifact,
        target: &Target,
    ) -> FetchResult<()> {
        if selected.revoked {
            return Err(Error::RevokedArtifact {
                architecture: selected.architecture.clone(),
                kernel_release: selected.kernel_release.clone(),
            }
            .into());
        }
        if selected.architecture != target.architecture {
            return Err(Error::Architecture {
                expected: target.architecture.clone(),
                actual: selected.architecture.clone(),
            }
            .into());
        }
        if selected.kernel_release != target.kernel_release {
            return Err(Error::KernelRelease {
                expected: target.kernel_release.clone(),
                actual: selected.kernel_release.clone(),
            }
            .into());
        }
        if selected.bundle_name != self.contract.bundle.name {
            return Err(Error::IndexBundleName {
                expected: self.contract.bundle.name.clone(),
                actual: selected.bundle_name.clone(),
            }
            .into());
        }
        crate::require_safe_name("index.release_tag", &selected.release_tag)?;
        crate::require_safe_name("index.manifest_asset", &selected.manifest_asset)?;
        crate::require_safe_name(
            "index.manifest_signature_asset",
            &selected.manifest_signature_asset,
        )?;
        crate::require_hash("index.manifest_sha256", &selected.manifest_sha256)?;
        Ok(())
    }

    fn asset_url(&self, release_tag: Option<&str>, asset: &str) -> FetchResult<Url> {
        crate::require_safe_name("release.asset", asset)?;
        if let Some(release_tag) = release_tag {
            crate::require_safe_name("release.tag", release_tag)?;
        }
        let mut url = self.base_url.clone();
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| FetchError::InvalidUrl(url::ParseError::RelativeUrlWithoutBase))?;
        segments.pop_if_empty();
        for component in self.contract.release.repository.split('/') {
            segments.push(component);
        }
        segments.push("releases");
        match release_tag {
            Some(release_tag) => {
                segments.push("download");
                segments.push(release_tag);
            }
            None => {
                segments.push("latest");
                segments.push("download");
            }
        }
        segments.push(asset);
        drop(segments);
        Ok(url)
    }

    #[cfg(test)]
    fn for_test(contract: &Contract, base_url: Url, timeout: Duration) -> FetchResult<Self> {
        contract.validate()?;
        let host = base_url
            .host_str()
            .ok_or_else(|| FetchError::UrlHost(String::new()))?;
        Ok(Self {
            contract: contract.clone(),
            client: HttpClient::for_test(host, timeout),
            base_url,
        })
    }
}

struct HttpClient {
    agent: ureq::Agent,
    policy: HttpPolicy,
}

struct HttpPolicy {
    scheme: &'static str,
    allowed_hosts: BTreeSet<String>,
    allow_non_default_port: bool,
    max_redirects: u32,
}

impl HttpClient {
    fn production() -> Self {
        let allowed_hosts = [
            "github.com",
            "objects.githubusercontent.com",
            "release-assets.githubusercontent.com",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        Self::new(
            HttpPolicy {
                scheme: "https",
                allowed_hosts,
                allow_non_default_port: false,
                max_redirects: MAX_REDIRECTS,
            },
            CONNECT_TIMEOUT,
            RESPONSE_TIMEOUT,
        )
    }

    #[cfg(test)]
    fn for_test(host: &str, timeout: Duration) -> Self {
        Self::new(
            HttpPolicy {
                scheme: "http",
                allowed_hosts: BTreeSet::from([host.to_owned()]),
                allow_non_default_port: true,
                max_redirects: 2,
            },
            timeout,
            timeout,
        )
    }

    fn new(policy: HttpPolicy, connect_timeout: Duration, response_timeout: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .https_only(policy.scheme == "https")
            .proxy(None)
            .max_redirects(0)
            .user_agent(concat!("ds5bridge/", env!("CARGO_PKG_VERSION")))
            .accept_encoding("")
            .max_response_header_size(MAX_RESPONSE_HEADER_SIZE)
            .timeout_connect(Some(connect_timeout))
            .timeout_recv_response(Some(response_timeout))
            .build();
        Self {
            agent: config.into(),
            policy,
        }
    }

    fn fetch_bytes(&self, url: &Url, limit: u64, timeout: Duration) -> FetchResult<Vec<u8>> {
        let mut bytes = Vec::with_capacity(limit.min(64 * 1024) as usize);
        self.transfer(url, limit, None, None, timeout, &mut bytes)?;
        Ok(bytes)
    }

    fn download_module(
        &self,
        url: &Url,
        module: &ValidatedModule,
        output_directory: &Path,
        timeout: Duration,
    ) -> FetchResult<DownloadedArtifact> {
        if module.size == 0 || module.size > artifact::MAX_COMPRESSED_MODULE_SIZE {
            return Err(FetchError::ResponseTooLarge {
                limit: artifact::MAX_COMPRESSED_MODULE_SIZE,
            });
        }
        let mut downloaded = self.download_exact_asset(
            url,
            &module.file,
            module.size,
            &module.compressed_sha256,
            output_directory,
            artifact::MAX_COMPRESSED_MODULE_SIZE,
            timeout,
        )?;
        downloaded.name = module.name.clone();
        Ok(downloaded)
    }

    #[allow(clippy::too_many_arguments)]
    fn download_exact_asset(
        &self,
        url: &Url,
        name: &str,
        size: u64,
        sha256: &str,
        output_directory: &Path,
        limit: u64,
        timeout: Duration,
    ) -> FetchResult<DownloadedArtifact> {
        crate::require_safe_name("release.asset", name)?;
        crate::require_hash("download.expected_sha256", sha256)?;
        if size == 0 || size > limit {
            return Err(FetchError::ResponseTooLarge { limit });
        }
        let path = output_directory.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|source| io_error(&path, source))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|source| io_error(&path, source))?;
        let result = self.transfer(url, size, Some(size), Some(sha256), timeout, &mut file);
        if let Err(error) = result {
            drop(file);
            fs::remove_file(&path).map_err(|source| io_error(&path, source))?;
            return Err(error);
        }
        file.sync_all().map_err(|source| io_error(&path, source))?;
        Ok(DownloadedArtifact {
            name: name.to_owned(),
            path,
            size,
            sha256: sha256.to_owned(),
        })
    }

    fn transfer(
        &self,
        initial_url: &Url,
        limit: u64,
        expected_size: Option<u64>,
        expected_sha256: Option<&str>,
        timeout: Duration,
        output: &mut dyn Write,
    ) -> FetchResult<()> {
        self.validate_url(initial_url)?;
        if let Some(expected_sha256) = expected_sha256 {
            crate::require_hash("download.expected_sha256", expected_sha256)?;
        }
        let started = Instant::now();
        let mut url = initial_url.clone();
        let mut redirects = 0;
        loop {
            let remaining = timeout
                .checked_sub(started.elapsed())
                .ok_or(FetchError::DeadlineExceeded)?;
            let mut response = self
                .agent
                .get(url.as_str())
                .header("Accept-Encoding", "identity")
                .config()
                .timeout_global(Some(remaining))
                .build()
                .call()?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirects >= self.policy.max_redirects {
                    return Err(FetchError::RedirectLimit(self.policy.max_redirects));
                }
                let locations: Vec<_> = response.headers().get_all("location").iter().collect();
                if locations.len() != 1 {
                    return Err(FetchError::RedirectLocation);
                }
                let location = locations[0]
                    .to_str()
                    .map_err(|_| FetchError::RedirectLocation)?;
                if location.len() > MAX_URL_SIZE {
                    return Err(FetchError::UrlTooLong);
                }
                let next = url.join(location)?;
                self.validate_url(&next)?;
                url = next;
                redirects += 1;
                continue;
            }
            if status != 200 {
                return Err(FetchError::HttpStatus(status));
            }
            require_identity_encoding(response.headers())?;
            let declared = parse_content_length(response.headers())?;
            let hard_limit = expected_size.map_or(limit, |expected| expected.min(limit));
            if declared.is_some_and(|declared| declared > hard_limit) {
                return Err(FetchError::ResponseTooLarge { limit: hard_limit });
            }
            if let (Some(declared), Some(expected)) = (declared, expected_size) {
                if declared != expected {
                    return Err(FetchError::SizeMismatch {
                        expected,
                        actual: declared,
                    });
                }
            }

            let mut digest = Sha256::new();
            let mut actual = 0u64;
            let mut buffer = [0u8; 64 * 1024];
            let mut reader = response.body_mut().as_reader();
            loop {
                let read = reader.read(&mut buffer).map_err(FetchError::Body)?;
                if read == 0 {
                    break;
                }
                actual = actual
                    .checked_add(read as u64)
                    .ok_or(FetchError::ResponseTooLarge { limit: hard_limit })?;
                if actual > hard_limit {
                    return Err(FetchError::ResponseTooLarge { limit: hard_limit });
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(FetchError::Body)?;
                digest.update(&buffer[..read]);
            }
            if let Some(declared) = declared {
                if actual != declared {
                    return Err(FetchError::SizeMismatch {
                        expected: declared,
                        actual,
                    });
                }
            }
            if let Some(expected) = expected_size {
                if actual != expected {
                    return Err(FetchError::SizeMismatch { expected, actual });
                }
            }
            let sha256 = format!("{:x}", digest.finalize());
            if let Some(expected) = expected_sha256 {
                if sha256 != expected {
                    return Err(FetchError::HashMismatch {
                        expected: expected.to_owned(),
                        actual: sha256,
                    });
                }
            }
            return Ok(());
        }
    }

    fn validate_url(&self, url: &Url) -> FetchResult<()> {
        if url.as_str().len() > MAX_URL_SIZE {
            return Err(FetchError::UrlTooLong);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(FetchError::UrlCredentials);
        }
        if url.scheme() != self.policy.scheme {
            return Err(FetchError::UrlScheme(url.scheme().to_owned()));
        }
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::UrlHost(String::new()))?;
        if !self.policy.allowed_hosts.contains(host) {
            return Err(FetchError::UrlHost(host.to_owned()));
        }
        if !self.policy.allow_non_default_port && url.port_or_known_default() != Some(443) {
            return Err(FetchError::UrlPort);
        }
        if url.fragment().is_some() {
            return Err(FetchError::UrlFragment);
        }
        Ok(())
    }
}

fn require_identity_encoding(headers: &ureq::http::HeaderMap) -> FetchResult<()> {
    for value in headers.get_all("content-encoding") {
        let value = value
            .to_str()
            .map_err(|_| FetchError::ContentEncoding("non-ASCII".into()))?;
        for encoding in value.split(',').map(str::trim) {
            if !encoding.is_empty() && !encoding.eq_ignore_ascii_case("identity") {
                return Err(FetchError::ContentEncoding(encoding.to_owned()));
            }
        }
    }
    Ok(())
}

fn parse_content_length(headers: &ureq::http::HeaderMap) -> FetchResult<Option<u64>> {
    let mut parsed = None;
    for value in headers.get_all("content-length") {
        let value = value
            .to_str()
            .map_err(|_| FetchError::InvalidContentLength)?;
        for value in value.split(',') {
            let current = value
                .trim()
                .parse::<u64>()
                .map_err(|_| FetchError::InvalidContentLength)?;
            if parsed.is_some_and(|previous| previous != current) {
                return Err(FetchError::ConflictingContentLength);
            }
            parsed = Some(current);
        }
    }
    Ok(parsed)
}

fn require_private_empty_directory(path: &Path) -> FetchResult<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| io_error(path, source))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(FetchError::UnsafeDirectory(path.to_owned()));
    }
    if fs::read_dir(path)
        .map_err(|source| io_error(path, source))?
        .next()
        .is_some()
    {
        return Err(FetchError::OutputNotEmpty(path.to_owned()));
    }
    Ok(())
}

fn cleanup_downloads(bundle: &ValidatedBundle, directory: &Path) -> FetchResult<()> {
    for module in &bundle.modules {
        let path = directory.join(&module.file);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(io_error(&path, source)),
        }
    }
    Ok(())
}

fn sync_directory(path: &Path) -> FetchResult<()> {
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

fn io_error(path: &Path, source: std::io::Error) -> FetchError {
    FetchError::Io {
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ArtifactOrigin, ValidatedModule};
    use std::net::{Shutdown, TcpListener};
    use std::thread::{self, JoinHandle};

    const RELEASE: &str = "6.16.12-test";

    struct Reply {
        path: String,
        status: &'static str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        delay: Duration,
    }

    impl Reply {
        fn ok(path: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
            let body = body.into();
            Self {
                path: path.into(),
                status: "200 OK",
                headers: vec![("Content-Length".into(), body.len().to_string())],
                body,
                delay: Duration::ZERO,
            }
        }

        fn raw(
            path: impl Into<String>,
            status: &'static str,
            headers: Vec<(&str, String)>,
            body: impl Into<Vec<u8>>,
        ) -> Self {
            Self {
                path: path.into(),
                status,
                headers: headers
                    .into_iter()
                    .map(|(name, value)| (name.to_owned(), value))
                    .collect(),
                body: body.into(),
                delay: Duration::ZERO,
            }
        }
    }

    fn server(replies: Vec<Reply>) -> (Url, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    assert!(request.len() <= MAX_RESPONSE_HEADER_SIZE);
                }
                let request = String::from_utf8(request).unwrap();
                let request_line = request.lines().next().unwrap();
                assert_eq!(request_line, format!("GET {} HTTP/1.1", reply.path));
                if !reply.delay.is_zero() {
                    thread::sleep(reply.delay);
                }
                let mut response = format!("HTTP/1.1 {}\r\nConnection: close\r\n", reply.status);
                for (name, value) in reply.headers {
                    response.push_str(&format!("{name}: {value}\r\n"));
                }
                response.push_str("\r\n");
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&reply.body);
                let _ = stream.shutdown(Shutdown::Both);
            }
        });
        (Url::parse(&format!("http://{address}/")).unwrap(), handle)
    }

    fn contract() -> Contract {
        Contract::embedded().unwrap()
    }

    fn target() -> Target {
        Target {
            architecture: "x86_64".into(),
            kernel_release: RELEASE.into(),
        }
    }

    fn selected(manifest_sha256: String) -> IndexArtifact {
        IndexArtifact {
            architecture: "x86_64".into(),
            kernel_release: RELEASE.into(),
            release_tag: "kernel-v1.0.0".into(),
            bundle_name: "ds5bridge-native-usb".into(),
            manifest_asset: "manifest.json".into(),
            manifest_signature_asset: "manifest.json.minisig".into(),
            manifest_sha256,
            revoked: false,
        }
    }

    fn module(
        expected: &crate::ModuleContract,
        contents: &[u8],
        uncompressed_hash: char,
    ) -> ValidatedModule {
        ValidatedModule {
            name: expected.name.clone(),
            role: expected.role.clone(),
            version: "1.0.0".into(),
            abi: expected.accepted_abis[0],
            implementation_stage: 8,
            vermagic: format!("{RELEASE} SMP preempt mod_unload "),
            upstream_commit: None,
            kernel_dependencies: expected.required_kernel_dependencies.clone(),
            file: expected.artifact_file.clone(),
            size: contents.len() as u64,
            compressed_sha256: crate::sha256_hex(Cursor::new(contents)).unwrap(),
            uncompressed_file: expected.uncompressed_artifact_file.clone(),
            uncompressed_size: 1,
            uncompressed_sha256: uncompressed_hash.to_string().repeat(64),
        }
    }

    fn bundle(contract: &Contract, contents: &[Vec<u8>], manifest_hash: &str) -> ValidatedBundle {
        let modules = contract
            .bundle
            .load_order
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let expected = contract
                    .bundle
                    .modules
                    .iter()
                    .find(|module| module.name == *name)
                    .unwrap();
                module(expected, &contents[index], (b'a' + index as u8) as char)
            })
            .collect();
        ValidatedBundle {
            origin: ArtifactOrigin::SignedRelease,
            target_id: "test-x86_64".into(),
            architecture: "x86_64".into(),
            kernel_release: RELEASE.into(),
            bundle_name: contract.bundle.name.clone(),
            implementation_stage: 8,
            descriptor_contract_revision: contract.bundle.descriptor_contract_revision,
            manifest_sha256: manifest_hash.into(),
            modules,
        }
    }

    fn private_directory() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let output = root.path().join("download");
        fs::create_dir(&output).unwrap();
        fs::set_permissions(&output, fs::Permissions::from_mode(0o700)).unwrap();
        (root, output)
    }

    fn release_path(suffix: &str) -> String {
        format!("/ccc007ccc/ds5bridge-kernel/releases/{suffix}")
    }

    #[test]
    fn production_urls_are_derived_only_from_the_embedded_repository() {
        let fetcher = ReleaseFetcher::new(&contract()).unwrap();
        assert_eq!(
            fetcher.asset_url(None, "index.json").unwrap().as_str(),
            "https://github.com/ccc007ccc/ds5bridge-kernel/releases/latest/download/index.json"
        );
        assert_eq!(
            fetcher
                .asset_url(Some("kernel-v1.0.0"), "manifest.json")
                .unwrap()
                .as_str(),
            "https://github.com/ccc007ccc/ds5bridge-kernel/releases/download/kernel-v1.0.0/manifest.json"
        );
        assert!(matches!(
            fetcher.client.validate_url(
                &Url::parse("https://example.com/ccc007ccc/ds5bridge-kernel").unwrap()
            ),
            Err(FetchError::UrlHost(host)) if host == "example.com"
        ));
        assert!(matches!(
            fetcher
                .client
                .validate_url(&Url::parse("http://github.com/release").unwrap()),
            Err(FetchError::UrlScheme(scheme)) if scheme == "http"
        ));
    }

    #[test]
    fn signed_index_and_manifest_are_bounded_and_hash_bound() {
        let mut contract = contract();
        contract.trust.metadata_signatures = MetadataSignaturePolicy::Required;
        let index_path = release_path(&format!(
            "latest/download/{}",
            contract.release.stable_index_asset
        ));
        let index_signature_path = release_path(&format!(
            "latest/download/{}",
            contract.release.stable_index_signature_asset
        ));
        let (base_url, handle) = server(vec![
            Reply::ok(index_path, b"index"),
            Reply::ok(index_signature_path, b"index-signature"),
        ]);
        let fetcher =
            ReleaseFetcher::for_test(&contract, base_url, Duration::from_secs(2)).unwrap();
        let index = fetcher.fetch_stable_index_document().unwrap();
        assert_eq!(index.payload, b"index");
        assert_eq!(index.signature, "index-signature");
        handle.join().unwrap();

        let manifest = b"manifest";
        let manifest_hash = crate::sha256_hex(Cursor::new(manifest)).unwrap();
        let selected = selected(manifest_hash);
        let (base_url, handle) = server(vec![
            Reply::ok(
                release_path("download/kernel-v1.0.0/manifest.json"),
                manifest,
            ),
            Reply::ok(
                release_path("download/kernel-v1.0.0/manifest.json.minisig"),
                b"manifest-signature",
            ),
        ]);
        let fetcher =
            ReleaseFetcher::for_test(&contract, base_url, Duration::from_secs(2)).unwrap();
        let fetched = fetcher
            .fetch_manifest_document(&selected, &target())
            .unwrap();
        assert_eq!(fetched.payload, manifest);
        assert_eq!(fetched.signature, "manifest-signature");
        handle.join().unwrap();
    }

    #[test]
    fn default_metadata_policy_does_not_request_signature_assets() {
        let contract = contract();
        assert_eq!(
            contract.trust.metadata_signatures,
            MetadataSignaturePolicy::Disabled
        );
        let index_path = release_path(&format!(
            "latest/download/{}",
            contract.release.stable_index_asset
        ));
        let (base_url, handle) = server(vec![Reply::ok(index_path, b"index")]);
        let fetcher =
            ReleaseFetcher::for_test(&contract, base_url, Duration::from_secs(2)).unwrap();
        let index = fetcher.fetch_stable_index_document().unwrap();
        assert_eq!(index.payload, b"index");
        assert!(index.signature.is_empty());
        handle.join().unwrap();
    }

    #[test]
    fn public_metadata_api_never_returns_unverified_remote_bytes() {
        let mut contract = contract();
        contract.trust.metadata_signatures = MetadataSignaturePolicy::Required;
        contract.trusted_public_keys.clear();
        let index_path = release_path(&format!(
            "latest/download/{}",
            contract.release.stable_index_asset
        ));
        let signature_path = release_path(&format!(
            "latest/download/{}",
            contract.release.stable_index_signature_asset
        ));
        let (base_url, handle) = server(vec![
            Reply::ok(index_path, b"untrusted-index"),
            Reply::ok(signature_path, b"untrusted-signature"),
        ]);
        let fetcher =
            ReleaseFetcher::for_test(&contract, base_url, Duration::from_secs(2)).unwrap();
        assert!(matches!(
            fetcher.fetch_verified_index(),
            Err(FetchError::Validation(Error::NoTrustedSigningKeys))
        ));
        handle.join().unwrap();
    }

    #[test]
    fn redirects_are_checked_before_the_next_connection() {
        let (base_url, handle) = server(vec![
            Reply::raw(
                "/start",
                "302 Found",
                vec![("Location", "/final".into())],
                b"",
            ),
            Reply::ok("/final", b"complete"),
        ]);
        let client = HttpClient::for_test("127.0.0.1", Duration::from_secs(2));
        assert_eq!(
            client
                .fetch_bytes(&base_url.join("start").unwrap(), 64, Duration::from_secs(2))
                .unwrap(),
            b"complete"
        );
        handle.join().unwrap();

        let (base_url, handle) = server(vec![Reply::raw(
            "/start",
            "302 Found",
            vec![("Location", "http://example.com/blocked".into())],
            b"",
        )]);
        let client = HttpClient::for_test("127.0.0.1", Duration::from_secs(2));
        assert!(matches!(
            client.fetch_bytes(&base_url.join("start").unwrap(), 64, Duration::from_secs(2)),
            Err(FetchError::UrlHost(host)) if host == "example.com"
        ));
        handle.join().unwrap();
    }

    #[test]
    fn redirect_loops_stop_at_the_fixed_limit() {
        let redirects = (0..=2)
            .map(|_| {
                Reply::raw(
                    "/loop",
                    "302 Found",
                    vec![("Location", "/loop".into())],
                    b"",
                )
            })
            .collect();
        let (base_url, handle) = server(redirects);
        let client = HttpClient::for_test("127.0.0.1", Duration::from_secs(2));
        assert!(matches!(
            client.fetch_bytes(&base_url.join("loop").unwrap(), 64, Duration::from_secs(2)),
            Err(FetchError::RedirectLimit(2))
        ));
        handle.join().unwrap();
    }

    #[test]
    fn advertised_and_streamed_body_growth_are_both_bounded() {
        let (base_url, handle) = server(vec![Reply::raw(
            "/large",
            "200 OK",
            vec![("Content-Length", "100".into())],
            vec![0u8; 100],
        )]);
        let client = HttpClient::for_test("127.0.0.1", Duration::from_secs(2));
        assert!(matches!(
            client.fetch_bytes(&base_url.join("large").unwrap(), 4, Duration::from_secs(2)),
            Err(FetchError::ResponseTooLarge { limit: 4 })
        ));
        handle.join().unwrap();

        let (base_url, handle) =
            server(vec![Reply::raw("/stream", "200 OK", Vec::new(), b"12345")]);
        let client = HttpClient::for_test("127.0.0.1", Duration::from_secs(2));
        assert!(matches!(
            client.fetch_bytes(&base_url.join("stream").unwrap(), 4, Duration::from_secs(2)),
            Err(FetchError::ResponseTooLarge { limit: 4 })
        ));
        handle.join().unwrap();
    }

    #[test]
    fn encoded_error_and_slow_responses_fail_closed() {
        let (base_url, handle) = server(vec![Reply::raw(
            "/encoded",
            "200 OK",
            vec![
                ("Content-Encoding", "gzip".into()),
                ("Content-Length", "3".into()),
            ],
            b"abc",
        )]);
        let client = HttpClient::for_test("127.0.0.1", Duration::from_secs(2));
        assert!(matches!(
            client.fetch_bytes(&base_url.join("encoded").unwrap(), 4, Duration::from_secs(2)),
            Err(FetchError::ContentEncoding(encoding)) if encoding == "gzip"
        ));
        handle.join().unwrap();

        let mut slow = Reply::ok("/slow", b"eventually");
        slow.delay = Duration::from_millis(200);
        let (base_url, handle) = server(vec![slow]);
        let timeout = Duration::from_millis(40);
        let client = HttpClient::for_test("127.0.0.1", timeout);
        assert!(matches!(
            client.fetch_bytes(&base_url.join("slow").unwrap(), 64, timeout),
            Err(FetchError::Transport(_)) | Err(FetchError::DeadlineExceeded)
        ));
        handle.join().unwrap();
    }

    #[test]
    fn a_partial_module_pair_is_removed_on_any_hash_failure() {
        let contract = contract();
        let contents = vec![b"first-module".to_vec(), b"second-module".to_vec()];
        let manifest_hash = "c".repeat(64);
        let mut bundle = bundle(&contract, &contents, &manifest_hash);
        bundle.modules[1].compressed_sha256 = "d".repeat(64);
        let selected = selected(manifest_hash);
        let replies = bundle
            .modules
            .iter()
            .zip(&contents)
            .map(|(module, contents)| {
                Reply::ok(
                    release_path(&format!("download/kernel-v1.0.0/{}", module.file)),
                    contents.clone(),
                )
            })
            .collect();
        let (base_url, handle) = server(replies);
        let fetcher =
            ReleaseFetcher::for_test(&contract, base_url, Duration::from_secs(2)).unwrap();
        let (_root, output) = private_directory();
        assert!(matches!(
            fetcher.fetch_module_bundle(&selected, &bundle, &target(), &output),
            Err(FetchError::HashMismatch { .. })
        ));
        assert!(fs::read_dir(output).unwrap().next().is_none());
        handle.join().unwrap();
    }

    #[test]
    fn an_interrupted_module_pair_leaves_no_accepted_source_files() {
        let contract = contract();
        let contents = vec![b"first-module".to_vec(), b"second-module".to_vec()];
        let manifest_hash = "c".repeat(64);
        let bundle = bundle(&contract, &contents, &manifest_hash);
        let selected = selected(manifest_hash);
        let first = &bundle.modules[0];
        let second = &bundle.modules[1];
        let (base_url, handle) = server(vec![
            Reply::ok(
                release_path(&format!("download/kernel-v1.0.0/{}", first.file)),
                contents[0].clone(),
            ),
            Reply::raw(
                release_path(&format!("download/kernel-v1.0.0/{}", second.file)),
                "200 OK",
                vec![("Content-Length", second.size.to_string())],
                b"cut",
            ),
        ]);
        let fetcher =
            ReleaseFetcher::for_test(&contract, base_url, Duration::from_secs(2)).unwrap();
        let (_root, output) = private_directory();
        assert!(matches!(
            fetcher.fetch_module_bundle(&selected, &bundle, &target(), &output),
            Err(FetchError::Body(_)) | Err(FetchError::SizeMismatch { .. })
        ));
        assert!(fs::read_dir(output).unwrap().next().is_none());
        handle.join().unwrap();
    }

    #[test]
    fn a_complete_module_pair_is_private_and_ready_for_artifact_validation() {
        let contract = contract();
        let contents = vec![b"first-module".to_vec(), b"second-module".to_vec()];
        let manifest_hash = "c".repeat(64);
        let bundle = bundle(&contract, &contents, &manifest_hash);
        let selected = selected(manifest_hash);
        let replies = bundle
            .modules
            .iter()
            .zip(&contents)
            .map(|(module, contents)| {
                Reply::ok(
                    release_path(&format!("download/kernel-v1.0.0/{}", module.file)),
                    contents.clone(),
                )
            })
            .collect();
        let (base_url, handle) = server(replies);
        let fetcher =
            ReleaseFetcher::for_test(&contract, base_url, Duration::from_secs(2)).unwrap();
        let (_root, output) = private_directory();
        let downloaded = fetcher
            .fetch_module_bundle(&selected, &bundle, &target(), &output)
            .unwrap();
        assert_eq!(downloaded.len(), 2);
        for (downloaded, expected) in downloaded.iter().zip(&contents) {
            assert_eq!(fs::read(&downloaded.path).unwrap(), *expected);
            assert_eq!(
                fs::metadata(&downloaded.path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        handle.join().unwrap();
    }
}
