//! Read-only host facts used by every distribution provider.
//!
//! This module never executes a command and never decides that a module is
//! compatible. It reports bounded, typed inputs; the release selector and
//! provider-specific build planner make the later decisions.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Target;

const MAX_OS_RELEASE: u64 = 64 * 1024;
const MAX_SMALL_FILE: u64 = 4 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HostPlatform {
    pub target: Target,
    pub boot_id: String,
    pub distribution: Distribution,
    pub provider: Provider,
    pub init_system: InitSystem,
    pub security: KernelSecurity,
    pub build: BuildEnvironment,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Distribution {
    pub id: String,
    pub name: String,
    pub version_id: Option<String>,
    pub build_id: Option<String>,
    pub variant_id: Option<String>,
    pub id_like: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    SteamOs,
    Arch,
    Debian,
    Fedora,
    Generic,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InitSystem {
    Systemd,
    OpenRc,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct KernelSecurity {
    pub secure_boot: SecureBoot,
    pub lockdown: Lockdown,
    pub module_signature_enforced: Detection,
    pub unsigned_module_policy: UnsignedModulePolicy,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SecureBoot {
    Enabled,
    Disabled,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Lockdown {
    None,
    Integrity,
    Confidentiality,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Detection {
    Yes,
    No,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnsignedModulePolicy {
    Allowed,
    Blocked,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BuildEnvironment {
    pub container_engine: Option<ContainerEngine>,
    pub headers: HeadersSource,
    pub readiness: BuildReadiness,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContainerEngine {
    Podman,
    Docker,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HeadersSource {
    ProviderArchive {
        package: String,
        version: String,
        repository_suffix: String,
    },
    Installed {
        path: String,
    },
    Missing,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BuildReadiness {
    CandidateInputsPresent,
    MissingContainer,
    MissingHeaders,
    MissingExecutorTools,
    UnsupportedArchitecture,
}

#[derive(Debug, Clone)]
pub struct ProbePaths {
    pub os_release: PathBuf,
    pub kernel_release: PathBuf,
    pub boot_id: PathBuf,
    pub lockdown: PathBuf,
    pub module_sig_enforce: PathBuf,
    pub cmdline: PathBuf,
    pub efi_vars: PathBuf,
    pub modules_root: PathBuf,
    pub pacman_conf: PathBuf,
    pub filesystem_root: PathBuf,
    pub systemd_runtime: PathBuf,
    pub openrc_runtime: PathBuf,
    pub command_dirs: Vec<PathBuf>,
}

impl Default for ProbePaths {
    fn default() -> Self {
        Self {
            os_release: "/etc/os-release".into(),
            kernel_release: "/proc/sys/kernel/osrelease".into(),
            boot_id: "/proc/sys/kernel/random/boot_id".into(),
            lockdown: "/sys/kernel/security/lockdown".into(),
            module_sig_enforce: "/sys/module/module/parameters/sig_enforce".into(),
            cmdline: "/proc/cmdline".into(),
            efi_vars: "/sys/firmware/efi/efivars".into(),
            modules_root: "/lib/modules".into(),
            pacman_conf: "/etc/pacman.conf".into(),
            filesystem_root: "/".into(),
            systemd_runtime: "/run/systemd/system".into(),
            openrc_runtime: "/run/openrc".into(),
            command_dirs: vec!["/usr/bin".into(), "/usr/local/bin".into(), "/bin".into()],
        }
    }
}

impl ProbePaths {
    #[cfg(test)]
    fn rooted(root: &Path) -> Self {
        let at = |path: &str| root.join(path.trim_start_matches('/'));
        Self {
            os_release: at("/etc/os-release"),
            kernel_release: at("/proc/sys/kernel/osrelease"),
            boot_id: at("/proc/sys/kernel/random/boot_id"),
            lockdown: at("/sys/kernel/security/lockdown"),
            module_sig_enforce: at("/sys/module/module/parameters/sig_enforce"),
            cmdline: at("/proc/cmdline"),
            efi_vars: at("/sys/firmware/efi/efivars"),
            modules_root: at("/lib/modules"),
            pacman_conf: at("/etc/pacman.conf"),
            filesystem_root: root.to_owned(),
            systemd_runtime: at("/run/systemd/system"),
            openrc_runtime: at("/run/openrc"),
            command_dirs: vec![at("/usr/bin"), at("/usr/local/bin"), at("/bin")],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot read platform fact {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("platform fact is not valid UTF-8: {0}")]
    Utf8(PathBuf),
    #[error("invalid os-release line {line}")]
    OsRelease { line: usize },
    #[error("required os-release field {0} is missing")]
    MissingOsRelease(&'static str),
    #[error("invalid platform value in {0}")]
    InvalidValue(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn probe_host() -> Result<HostPlatform> {
    probe(&ProbePaths::default(), std::env::consts::ARCH)
}

pub fn probe(paths: &ProbePaths, raw_architecture: &str) -> Result<HostPlatform> {
    let os_release = read_text_required(&paths.os_release, MAX_OS_RELEASE)?;
    let fields = parse_os_release(&os_release)?;
    let distribution = distribution(&fields)?;
    let provider = provider(&distribution);

    let kernel_release = required_value(
        "kernel release",
        read_text_required(&paths.kernel_release, MAX_SMALL_FILE)?.trim(),
    )?;
    if kernel_release.contains(char::is_whitespace) || !safe_value(&kernel_release, 256) {
        return Err(Error::InvalidValue("kernel release"));
    }
    let architecture =
        normalize_architecture(raw_architecture).ok_or(Error::InvalidValue("architecture"))?;
    let architecture_supported = matches!(architecture.as_str(), "x86_64" | "aarch64");

    let boot_id = required_value(
        "boot id",
        read_text_required(&paths.boot_id, MAX_SMALL_FILE)?.trim(),
    )?;
    if !safe_boot_id(&boot_id) {
        return Err(Error::InvalidValue("boot id"));
    }

    let secure_boot = detect_secure_boot(&paths.efi_vars);
    let lockdown = read_text_optional(&paths.lockdown, MAX_SMALL_FILE)
        .map_or(Lockdown::Unsupported, |value| parse_lockdown(&value));
    let cmdline = read_text_optional(&paths.cmdline, MAX_SMALL_FILE).unwrap_or_default();
    let module_signature_enforced = detect_module_signature(
        read_text_optional(&paths.module_sig_enforce, MAX_SMALL_FILE).as_deref(),
        &cmdline,
    );
    let unsigned_module_policy = unsigned_policy(secure_boot, lockdown, module_signature_enforced);

    let init_system = if paths.systemd_runtime.is_dir() {
        InitSystem::Systemd
    } else if paths.openrc_runtime.is_dir() {
        InitSystem::OpenRc
    } else {
        InitSystem::Unknown
    };
    let trusted_uid = trusted_filesystem_uid(&paths.filesystem_root);
    let container_engine = trusted_uid.and_then(|trusted_uid| {
        find_trusted_executable(&paths.command_dirs, "podman", trusted_uid)
            .then_some(ContainerEngine::Podman)
            .or_else(|| {
                find_trusted_executable(&paths.command_dirs, "docker", trusted_uid)
                    .then_some(ContainerEngine::Docker)
            })
    });
    let executor_tools_ready = trusted_uid.is_some_and(|trusted_uid| {
        ["setpriv", "find"]
            .into_iter()
            .all(|name| find_trusted_executable(&paths.command_dirs, name, trusted_uid))
    });
    let headers = detect_headers(paths, &kernel_release, provider);
    let readiness = build_readiness(
        architecture_supported,
        container_engine,
        &headers,
        executor_tools_ready,
    );

    Ok(HostPlatform {
        target: Target {
            architecture,
            kernel_release,
        },
        boot_id,
        distribution,
        provider,
        init_system,
        security: KernelSecurity {
            secure_boot,
            lockdown,
            module_signature_enforced,
            unsigned_module_policy,
        },
        build: BuildEnvironment {
            container_engine,
            headers,
            readiness,
        },
    })
}

fn read_bounded(path: &Path, maximum: u64) -> std::result::Result<Vec<u8>, io::Error> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() || (metadata.len() != 0 && metadata.len() > maximum) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a bounded regular file",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "platform fact exceeds size limit",
        ));
    }
    Ok(bytes)
}

fn read_text_required(path: &Path, maximum: u64) -> Result<String> {
    let bytes = read_bounded(path, maximum).map_err(|source| Error::Read {
        path: path.to_owned(),
        source,
    })?;
    String::from_utf8(bytes).map_err(|_| Error::Utf8(path.to_owned()))
}

fn read_text_optional(path: &Path, maximum: u64) -> Option<String> {
    let bytes = read_bounded(path, maximum).ok()?;
    String::from_utf8(bytes).ok()
}

fn parse_os_release(input: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for (index, source) in input.lines().enumerate() {
        let line = source.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, encoded)) = line.split_once('=') else {
            return Err(Error::OsRelease { line: index + 1 });
        };
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(Error::OsRelease { line: index + 1 });
        }
        let value = parse_os_release_value(encoded).ok_or(Error::OsRelease { line: index + 1 })?;
        if !safe_value(&value, 4096) || values.insert(key.to_owned(), value).is_some() {
            return Err(Error::OsRelease { line: index + 1 });
        }
    }
    Ok(values)
}

fn parse_os_release_value(encoded: &str) -> Option<String> {
    if encoded.is_empty() {
        return Some(String::new());
    }
    let bytes = encoded.as_bytes();
    if matches!(bytes[0], b'\'' | b'"') {
        let quote = bytes[0];
        if bytes.len() < 2 || *bytes.last()? != quote {
            return None;
        }
        let contents = &encoded[1..encoded.len() - 1];
        if quote == b'\'' {
            return (!contents.contains('\'')).then(|| contents.to_owned());
        }
        let mut value = String::new();
        let mut escaped = false;
        for character in contents.chars() {
            if escaped {
                if !matches!(character, '"' | '\\' | '$' | '`') {
                    value.push('\\');
                }
                value.push(character);
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else {
                value.push(character);
            }
        }
        (!escaped).then_some(value)
    } else if encoded
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
    {
        Some(encoded.to_owned())
    } else {
        None
    }
}

fn distribution(fields: &BTreeMap<String, String>) -> Result<Distribution> {
    let id = fields
        .get("ID")
        .filter(|value| !value.is_empty())
        .ok_or(Error::MissingOsRelease("ID"))?
        .to_ascii_lowercase();
    if !id.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
    }) {
        return Err(Error::InvalidValue("os-release ID"));
    }
    let name = fields
        .get("NAME")
        .or_else(|| fields.get("PRETTY_NAME"))
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or_else(|| id.clone());
    let id_like = fields
        .get("ID_LIKE")
        .map(|value| {
            value
                .split_ascii_whitespace()
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default();
    Ok(Distribution {
        id,
        name,
        version_id: nonempty(fields.get("VERSION_ID")),
        build_id: nonempty(fields.get("BUILD_ID")),
        variant_id: nonempty(fields.get("VARIANT_ID")),
        id_like,
    })
}

fn nonempty(value: Option<&String>) -> Option<String> {
    value.filter(|value| !value.is_empty()).cloned()
}

fn provider(distribution: &Distribution) -> Provider {
    let family = |candidate: &str| {
        distribution.id == candidate || distribution.id_like.iter().any(|id| id == candidate)
    };
    if distribution.id == "steamos" {
        Provider::SteamOs
    } else if family("arch") {
        Provider::Arch
    } else if family("debian") || family("ubuntu") {
        Provider::Debian
    } else if family("fedora") || family("rhel") || family("centos") {
        Provider::Fedora
    } else {
        Provider::Generic
    }
}

fn required_value(field: &'static str, value: &str) -> Result<String> {
    if value.is_empty() {
        Err(Error::InvalidValue(field))
    } else {
        Ok(value.to_owned())
    }
}

fn safe_value(value: &str, maximum: usize) -> bool {
    value.len() <= maximum && !value.chars().any(char::is_control)
}

fn safe_boot_id(value: &str) -> bool {
    (16..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

fn normalize_architecture(raw: &str) -> Option<String> {
    let lowercase = raw.trim().to_ascii_lowercase();
    let normalized = match lowercase.as_str() {
        "amd64" | "x86_64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        "riscv64" => "riscv64",
        "arm" | "armv7" | "armv7l" => "armv7",
        other
            if !other.is_empty()
                && other
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')) =>
        {
            other
        }
        _ => return None,
    };
    Some(normalized.to_owned())
}

fn parse_lockdown(value: &str) -> Lockdown {
    let active = value
        .split_ascii_whitespace()
        .find_map(|word| word.strip_prefix('[')?.strip_suffix(']'));
    match active {
        Some("none") => Lockdown::None,
        Some("integrity") => Lockdown::Integrity,
        Some("confidentiality") => Lockdown::Confidentiality,
        _ => Lockdown::Unknown,
    }
}

fn detect_module_signature(value: Option<&str>, cmdline: &str) -> Detection {
    match value.map(str::trim) {
        Some("1" | "Y" | "y") => Detection::Yes,
        Some("0" | "N" | "n") => Detection::No,
        Some(_) => Detection::Unknown,
        None if cmdline
            .split_ascii_whitespace()
            .any(|argument| matches!(argument, "module.sig_enforce" | "module.sig_enforce=1")) =>
        {
            Detection::Yes
        }
        None if cmdline
            .split_ascii_whitespace()
            .any(|argument| argument == "module.sig_enforce=0") =>
        {
            Detection::No
        }
        None => Detection::Unknown,
    }
}

fn detect_secure_boot(directory: &Path) -> SecureBoot {
    if !directory.is_dir() {
        return SecureBoot::Unsupported;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return SecureBoot::Unknown;
    };
    let mut found = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("SecureBoot-") {
            continue;
        }
        let Ok(bytes) = read_bounded(&entry.path(), MAX_SMALL_FILE) else {
            return SecureBoot::Unknown;
        };
        let state = match bytes.get(4) {
            Some(0) => SecureBoot::Disabled,
            Some(1) => SecureBoot::Enabled,
            _ => SecureBoot::Unknown,
        };
        if found.is_some_and(|previous| previous != state) {
            return SecureBoot::Unknown;
        }
        found = Some(state);
    }
    found.unwrap_or(SecureBoot::Unknown)
}

fn unsigned_policy(
    secure_boot: SecureBoot,
    lockdown: Lockdown,
    module_signature: Detection,
) -> UnsignedModulePolicy {
    if module_signature == Detection::Yes
        || matches!(lockdown, Lockdown::Integrity | Lockdown::Confidentiality)
    {
        UnsignedModulePolicy::Blocked
    } else if module_signature == Detection::No
        && lockdown == Lockdown::None
        && secure_boot != SecureBoot::Enabled
    {
        UnsignedModulePolicy::Allowed
    } else {
        UnsignedModulePolicy::Unknown
    }
}

fn trusted_filesystem_uid(root: &Path) -> Option<u32> {
    let metadata = fs::symlink_metadata(root).ok()?;
    (metadata.is_dir() && !metadata.file_type().is_symlink()).then(|| metadata.uid())
}

fn find_trusted_executable(directories: &[PathBuf], name: &str, trusted_uid: u32) -> bool {
    for directory in directories {
        let path = directory.join(name);
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        return metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == trusted_uid
            && metadata.mode() & 0o022 == 0
            && metadata.mode() & 0o111 != 0;
    }
    false
}

fn detect_headers(paths: &ProbePaths, kernel_release: &str, provider: Provider) -> HeadersSource {
    if provider == Provider::SteamOs {
        return detect_steamos_headers(paths, kernel_release).unwrap_or(HeadersSource::Missing);
    }
    let path = paths.modules_root.join(kernel_release).join("build");
    if let Ok(canonical) = fs::canonicalize(&path) {
        if canonical.is_dir() && installed_headers_path_allowed(paths, kernel_release, &canonical) {
            return HeadersSource::Installed {
                path: canonical.display().to_string(),
            };
        }
    }
    HeadersSource::Missing
}

fn detect_steamos_headers(paths: &ProbePaths, kernel_release: &str) -> Option<HeadersSource> {
    let trusted_uid = fs::symlink_metadata(&paths.filesystem_root).ok()?.uid();
    let package = read_trusted_text_optional(
        trusted_uid,
        &paths.modules_root.join(kernel_release).join("pkgbase"),
        MAX_SMALL_FILE,
    )?;
    let package = package.trim();
    if !safe_package_name(package) {
        return None;
    }
    let pacman_conf = read_trusted_text_optional(trusted_uid, &paths.pacman_conf, MAX_OS_RELEASE)?;
    let database = pacman_database_path(paths, &pacman_conf)?;
    let version = installed_pacman_version(&database.join("local"), package, trusted_uid)?;
    let repository_suffix = steamos_repository_suffix(&pacman_conf)?;
    Some(HeadersSource::ProviderArchive {
        package: format!("{package}-headers"),
        version,
        repository_suffix,
    })
}

fn pacman_database_path(paths: &ProbePaths, config: &str) -> Option<PathBuf> {
    let configured = config.lines().find_map(|source| {
        let line = source.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        (key.trim() == "DBPath").then(|| value.trim())
    });
    let value = configured.unwrap_or("/var/lib/pacman");
    if !value.starts_with('/')
        || value.len() > 4096
        || value.contains(char::is_whitespace)
        || value.split('/').any(|part| part == "..")
    {
        return None;
    }
    let relative = value.trim_start_matches('/');
    let path = paths.filesystem_root.join(relative);
    let canonical = fs::canonicalize(path).ok()?;
    let root = fs::canonicalize(&paths.filesystem_root).ok()?;
    (canonical.starts_with(root) && canonical.is_dir()).then_some(canonical)
}

fn installed_pacman_version(
    local_database: &Path,
    package: &str,
    trusted_uid: u32,
) -> Option<String> {
    let mut found = None;
    let database_metadata = fs::symlink_metadata(local_database).ok()?;
    if !database_metadata.is_dir()
        || database_metadata.file_type().is_symlink()
        || database_metadata.uid() != trusted_uid
        || database_metadata.mode() & 0o022 != 0
    {
        return None;
    }
    let entries = fs::read_dir(local_database).ok()?;
    for entry in entries.take(4096) {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != trusted_uid
            || metadata.mode() & 0o022 != 0
        {
            continue;
        }
        let Some(desc) =
            read_trusted_text_optional(trusted_uid, &entry.path().join("desc"), MAX_SMALL_FILE)
        else {
            continue;
        };
        let Some(fields) = pacman_desc_fields(&desc) else {
            continue;
        };
        if fields.get("NAME").map(String::as_str) != Some(package) {
            continue;
        }
        let version = fields.get("VERSION")?.to_owned();
        if !safe_value(&version, 256) || version.contains(char::is_whitespace) || found.is_some() {
            return None;
        }
        found = Some(version);
    }
    found
}

fn read_trusted_text_optional(trusted_uid: u32, path: &Path, maximum: u64) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != trusted_uid
        || metadata.mode() & 0o022 != 0
    {
        return None;
    }
    let bytes = read_bounded(path, maximum).ok()?;
    String::from_utf8(bytes).ok()
}

fn pacman_desc_fields(input: &str) -> Option<BTreeMap<String, String>> {
    let mut fields = BTreeMap::new();
    let mut lines = input.lines();
    while let Some(line) = lines.next() {
        if !(line.starts_with('%') && line.ends_with('%') && line.len() > 2) {
            continue;
        }
        let key = &line[1..line.len() - 1];
        let value = lines.next()?.trim();
        if !value.is_empty() && fields.insert(key.to_owned(), value.to_owned()).is_some() {
            return None;
        }
    }
    Some(fields)
}

fn steamos_repository_suffix(config: &str) -> Option<String> {
    let mut found = None;
    for source in config.lines() {
        let line = source.trim();
        let Some(repository) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        else {
            continue;
        };
        let Some(suffix) = repository.strip_prefix("jupiter-") else {
            continue;
        };
        if !safe_repository_suffix(suffix) || found.as_deref().is_some_and(|value| value != suffix)
        {
            return None;
        }
        found = Some(suffix.to_owned());
    }
    found
}

fn installed_headers_path_allowed(
    paths: &ProbePaths,
    kernel_release: &str,
    canonical: &Path,
) -> bool {
    let root = fs::canonicalize(&paths.filesystem_root).unwrap_or_else(|_| PathBuf::from("/"));
    let allowed = [
        root.join("usr/src"),
        root.join("usr/lib/modules").join(kernel_release),
        root.join("lib/modules").join(kernel_release),
    ];
    allowed.into_iter().any(|prefix| {
        fs::canonicalize(prefix)
            .ok()
            .is_some_and(|prefix| canonical.starts_with(prefix))
    })
}

fn safe_package_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
}

fn safe_repository_suffix(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn build_readiness(
    architecture_supported: bool,
    engine: Option<ContainerEngine>,
    headers: &HeadersSource,
    executor_tools_ready: bool,
) -> BuildReadiness {
    if !architecture_supported {
        return BuildReadiness::UnsupportedArchitecture;
    }
    if engine.is_none() {
        return BuildReadiness::MissingContainer;
    }
    if matches!(headers, HeadersSource::Missing) {
        return BuildReadiness::MissingHeaders;
    }
    if !executor_tools_ready {
        return BuildReadiness::MissingExecutorTools;
    }
    BuildReadiness::CandidateInputsPresent
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

    struct Fixture {
        root: PathBuf,
        paths: ProbePaths,
    }

    impl Fixture {
        fn new(os_release: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "ds5bridge-platform-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            let paths = ProbePaths::rooted(&root);
            let fixture = Self { root, paths };
            fixture.write("etc/os-release", os_release.as_bytes());
            fixture.write("proc/sys/kernel/osrelease", b"6.16.12-test-exact\n");
            fixture.write(
                "proc/sys/kernel/random/boot_id",
                b"02be5b6c-3267-47d9-af65-3b3706066704\n",
            );
            fixture.write("proc/cmdline", b"quiet splash\n");
            fixture
        }

        fn write(&self, relative: &str, bytes: &[u8]) {
            let path = self.root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }

        fn executable(&self, relative: &str) {
            self.write(relative, b"fixture");
            let path = self.root.join(relative);
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn steamos_uses_provider_headers_without_claiming_build_ready() {
        let fixture = Fixture::new(
            "NAME=\"SteamOS\"\nID=steamos\nID_LIKE=arch\nVERSION_ID=3.8.24\nBUILD_ID=20260716.2\nVARIANT_ID=steamdeck\n",
        );
        fixture.write(
            "sys/kernel/security/lockdown",
            b"[none] integrity confidentiality\n",
        );
        fixture.write("sys/module/module/parameters/sig_enforce", b"N\n");
        fixture.write("sys/firmware/efi/efivars/SecureBoot-test", &[7, 0, 0, 0, 0]);
        fixture.write(
            "lib/modules/6.16.12-test-exact/pkgbase",
            b"linux-neptune-test\n",
        );
        fixture.write(
            "etc/pacman.conf",
            b"[options]\nDBPath = /usr/lib/holo/pacmandb/\n[jupiter-3.8]\n",
        );
        fixture.write(
            "usr/lib/holo/pacmandb/local/linux-neptune-test-6.16.12-1/desc",
            b"%NAME%\nlinux-neptune-test\n\n%VERSION%\n6.16.12-1\n",
        );
        fixture.executable("usr/bin/podman");
        fixture.executable("usr/bin/setpriv");
        fixture.executable("usr/bin/find");
        fs::create_dir_all(&fixture.paths.systemd_runtime).unwrap();

        let platform = probe(&fixture.paths, "amd64").unwrap();
        assert_eq!(platform.target.architecture, "x86_64");
        assert_eq!(platform.provider, Provider::SteamOs);
        assert_eq!(platform.init_system, InitSystem::Systemd);
        assert_eq!(platform.security.secure_boot, SecureBoot::Disabled);
        assert_eq!(
            platform.security.unsigned_module_policy,
            UnsignedModulePolicy::Allowed
        );
        assert_eq!(
            platform.build.container_engine,
            Some(ContainerEngine::Podman)
        );
        assert_eq!(
            platform.build.headers,
            HeadersSource::ProviderArchive {
                package: "linux-neptune-test-headers".into(),
                version: "6.16.12-1".into(),
                repository_suffix: "3.8".into(),
            }
        );
        assert_eq!(
            platform.build.readiness,
            BuildReadiness::CandidateInputsPresent
        );
    }

    #[test]
    fn steamos_missing_package_metadata_is_not_build_ready() {
        let fixture = Fixture::new("NAME=SteamOS\nID=steamos\nID_LIKE=arch\n");
        fixture.executable("usr/bin/podman");
        let platform = probe(&fixture.paths, "x86_64").unwrap();
        assert_eq!(platform.build.headers, HeadersSource::Missing);
        assert_eq!(platform.build.readiness, BuildReadiness::MissingHeaders);
    }

    #[test]
    fn local_build_requires_the_fixed_executor_tools() {
        let fixture = Fixture::new("NAME=SteamOS\nID=steamos\nID_LIKE=arch\nVERSION_ID=3.8.24\n");
        fixture.write(
            "lib/modules/6.16.12-test-exact/pkgbase",
            b"linux-neptune-test\n",
        );
        fixture.write(
            "etc/pacman.conf",
            b"[options]\nDBPath = /usr/lib/holo/pacmandb/\n[jupiter-3.8]\n",
        );
        fixture.write(
            "usr/lib/holo/pacmandb/local/linux-neptune-test-6.16.12-1/desc",
            b"%NAME%\nlinux-neptune-test\n\n%VERSION%\n6.16.12-1\n",
        );
        fixture.executable("usr/bin/podman");

        let platform = probe(&fixture.paths, "x86_64").unwrap();
        assert_eq!(
            platform.build.readiness,
            BuildReadiness::MissingExecutorTools
        );
    }

    #[test]
    fn debian_family_needs_exact_installed_headers_and_container() {
        let fixture = Fixture::new(
            "NAME=\"Ubuntu Linux\"\nID=ubuntu\nID_LIKE=\"debian linux\"\nVERSION_ID=\"26.04\"\n",
        );
        fs::create_dir_all(fixture.paths.modules_root.join("6.16.12-test-exact/build")).unwrap();
        fixture.executable("usr/bin/setpriv");
        fixture.executable("usr/bin/find");
        let platform = probe(&fixture.paths, "x86_64").unwrap();
        assert_eq!(platform.provider, Provider::Debian);
        assert!(matches!(
            platform.build.headers,
            HeadersSource::Installed { .. }
        ));
        assert_eq!(platform.build.readiness, BuildReadiness::MissingContainer);
        assert_eq!(
            platform.security.unsigned_module_policy,
            UnsignedModulePolicy::Unknown
        );
    }

    #[cfg(unix)]
    #[test]
    fn installed_headers_symlink_outside_standard_roots_is_rejected() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new("NAME=Ubuntu\nID=ubuntu\nID_LIKE=debian\n");
        let outside = fixture.root.join("opt/untrusted-headers");
        fs::create_dir_all(&outside).unwrap();
        let link = fixture.paths.modules_root.join("6.16.12-test-exact/build");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&outside, &link).unwrap();
        fixture.executable("usr/bin/podman");

        let platform = probe(&fixture.paths, "x86_64").unwrap();
        assert_eq!(platform.build.headers, HeadersSource::Missing);
        assert_eq!(platform.build.readiness, BuildReadiness::MissingHeaders);
    }

    #[test]
    fn lockdown_and_signature_enforcement_block_unsigned_modules() {
        let fixture = Fixture::new("NAME=Fedora\nID=fedora\n");
        fixture.write(
            "sys/kernel/security/lockdown",
            b"none [integrity] confidentiality\n",
        );
        fixture.write("sys/module/module/parameters/sig_enforce", b"Y\n");
        fixture.write("sys/firmware/efi/efivars/SecureBoot-test", &[7, 0, 0, 0, 1]);
        let platform = probe(&fixture.paths, "aarch64").unwrap();
        assert_eq!(platform.provider, Provider::Fedora);
        assert_eq!(platform.security.secure_boot, SecureBoot::Enabled);
        assert_eq!(platform.security.lockdown, Lockdown::Integrity);
        assert_eq!(platform.security.module_signature_enforced, Detection::Yes);
        assert_eq!(
            platform.security.unsigned_module_policy,
            UnsignedModulePolicy::Blocked
        );
    }

    #[test]
    fn generic_provider_does_not_inherit_an_unrelated_family() {
        let fixture = Fixture::new("NAME='Independent Linux'\nID=independent\nID_LIKE=linux\n");
        fixture.executable("usr/bin/docker");
        let platform = probe(&fixture.paths, "riscv64").unwrap();
        assert_eq!(platform.provider, Provider::Generic);
        assert_eq!(
            platform.build.readiness,
            BuildReadiness::UnsupportedArchitecture
        );
    }

    #[test]
    fn os_release_parser_handles_quotes_and_rejects_shell_syntax() {
        let parsed = parse_os_release("NAME=\"A \\\"quoted\\\" OS\"\nID=test-linux\n").unwrap();
        assert_eq!(parsed["NAME"], "A \"quoted\" OS");
        assert_eq!(parsed["ID"], "test-linux");
        assert!(parse_os_release("ID=$(touch /tmp/no)\n").is_err());
        assert!(parse_os_release("ID=test\nID=other\n").is_err());
    }

    #[test]
    fn cmdline_signature_policy_is_used_when_sysctl_is_absent() {
        let fixture = Fixture::new("NAME=Arch\nID=arch\n");
        fixture.write("proc/cmdline", b"quiet module.sig_enforce=1\n");
        let platform = probe(&fixture.paths, "x86_64").unwrap();
        assert_eq!(platform.security.module_signature_enforced, Detection::Yes);
        assert_eq!(
            platform.security.unsigned_module_policy,
            UnsignedModulePolicy::Blocked
        );
    }
}
