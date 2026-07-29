//! Linux module syscalls used by the lifecycle transaction.

use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Seek};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{open, Mode, OFlags};
use rustix::io::Errno;

use super::{KernelModules, ModuleError, ModuleResult};
use crate::ValidatedModule;

const MODPROBE_CANDIDATES: [&str; 4] = [
    "/usr/bin/modprobe",
    "/usr/sbin/modprobe",
    "/sbin/modprobe",
    "/bin/modprobe",
];
const FINIT_MODULE_FLAGS: libc::c_int = 0;
const DELETE_MODULE_FLAGS: libc::c_int = libc::O_NONBLOCK;
const MODPROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MODPROBE_POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub struct LinuxKernelModules {
    sys_module_root: PathBuf,
    modprobe: PathBuf,
    modprobe_timeout: Duration,
}

impl LinuxKernelModules {
    /// Discover the fixed host dependency loader without consulting `PATH`.
    pub fn discover() -> ModuleResult<Self> {
        if rustix::process::geteuid().as_raw() != 0 {
            return Err(ModuleError::RequiresRoot);
        }
        let modprobe = discover_modprobe()?;
        Ok(Self {
            sys_module_root: "/sys/module".into(),
            modprobe,
            modprobe_timeout: MODPROBE_TIMEOUT,
        })
    }

    fn require_root(&self) -> ModuleResult<()> {
        if rustix::process::geteuid().as_raw() == 0 {
            Ok(())
        } else {
            Err(ModuleError::RequiresRoot)
        }
    }

    fn run_modprobe(&self, module: &str) -> ModuleResult<()> {
        let mut child = Command::new(&self.modprobe)
            .args(modprobe_arguments(module))
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LC_ALL", "C")
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|source| ModuleError::Io {
                operation: "spawn modprobe",
                path: self.modprobe.clone(),
                source,
            })?;
        let deadline = Instant::now() + self.modprobe_timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => {
                    return Err(ModuleError::DependencyFailed {
                        module: module.to_owned(),
                        status: status.code(),
                    });
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(MODPROBE_POLL_INTERVAL),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ModuleError::DependencyTimeout {
                        module: module.to_owned(),
                    });
                }
                Err(source) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ModuleError::Io {
                        operation: "wait for modprobe",
                        path: self.modprobe.clone(),
                        source,
                    });
                }
            }
        }
    }
}

impl KernelModules for LinuxKernelModules {
    fn is_loaded(&mut self, name: &str) -> ModuleResult<bool> {
        require_kernel_name(name)?;
        let path = self.sys_module_root.join(sysfs_module_name(name));
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
            Ok(_) => Err(ModuleError::UnsafeRuntimePath(path)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(ModuleError::Io {
                operation: "inspect loaded module",
                path,
                source,
            }),
        }
    }

    fn ensure_dependencies(&mut self, dependencies: &[String]) -> ModuleResult<()> {
        self.require_root()?;
        for dependency in dependencies {
            require_kernel_name(dependency)?;
            if self.is_loaded(dependency)? {
                continue;
            }
            self.run_modprobe(dependency)?;
            if !self.is_loaded(dependency)? {
                return Err(ModuleError::DependencyMissing(dependency.clone()));
            }
        }
        Ok(())
    }

    fn insert(&mut self, module: &ValidatedModule, path: &Path) -> ModuleResult<()> {
        self.require_root()?;
        require_kernel_name(&module.name)?;
        let file = open_verified_module(module, path, 0)?;
        match rustix::system::finit_module(&file, c"", FINIT_MODULE_FLAGS) {
            Ok(()) => Ok(()),
            Err(error) if error == Errno::EXIST => {
                Err(ModuleError::AlreadyLoaded(module.name.clone()))
            }
            Err(error) => Err(ModuleError::Syscall {
                operation: "finit_module",
                module: module.name.clone(),
                source: error.into(),
            }),
        }
    }

    fn remove(&mut self, name: &str) -> ModuleResult<()> {
        self.require_root()?;
        require_kernel_name(name)?;
        let name = CString::new(name).map_err(|_| ModuleError::InvalidName(name.to_owned()))?;
        rustix::system::delete_module(&name, DELETE_MODULE_FLAGS).map_err(|error| {
            ModuleError::Syscall {
                operation: "delete_module",
                module: name.to_string_lossy().into_owned(),
                source: error.into(),
            }
        })
    }
}

fn discover_modprobe() -> ModuleResult<PathBuf> {
    for candidate in MODPROBE_CANDIDATES {
        let candidate = Path::new(candidate);
        let canonical = match fs::canonicalize(candidate) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(ModuleError::Io {
                    operation: "resolve modprobe",
                    path: candidate.to_owned(),
                    source,
                });
            }
        };
        validate_executable(&canonical, 0)?;
        return Ok(canonical);
    }
    Err(ModuleError::DependencyLoaderUnavailable)
}

fn validate_executable(path: &Path, owner: u32) -> ModuleResult<()> {
    let metadata = fs::metadata(path).map_err(|source| ModuleError::Io {
        operation: "inspect executable",
        path: path.to_owned(),
        source,
    })?;
    if !metadata.is_file()
        || metadata.uid() != owner
        || metadata.mode() & 0o022 != 0
        || metadata.mode() & 0o111 == 0
    {
        return Err(ModuleError::UnsafeFile(path.to_owned()));
    }
    Ok(())
}

fn open_verified_module(module: &ValidatedModule, path: &Path, owner: u32) -> ModuleResult<File> {
    if path.file_name().and_then(|name| name.to_str()) != Some(module.uncompressed_file.as_str()) {
        return Err(ModuleError::UnsafeFile(path.to_owned()));
    }
    let descriptor = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|source| ModuleError::Io {
        operation: "open module",
        path: path.to_owned(),
        source: source.into(),
    })?;
    let mut file = File::from(descriptor);
    let metadata = file.metadata().map_err(|source| ModuleError::Io {
        operation: "inspect module",
        path: path.to_owned(),
        source,
    })?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != owner
        || metadata.mode() & 0o077 != 0
        || metadata.len() != module.uncompressed_size
    {
        return Err(ModuleError::UnsafeFile(path.to_owned()));
    }

    let actual = crate::sha256_hex(&mut file).map_err(|source| ModuleError::Io {
        operation: "hash module",
        path: path.to_owned(),
        source,
    })?;
    if actual != module.uncompressed_sha256 {
        return Err(ModuleError::HashMismatch {
            module: module.name.clone(),
            expected: module.uncompressed_sha256.clone(),
            actual,
        });
    }
    file.rewind().map_err(|source| ModuleError::Io {
        operation: "rewind module",
        path: path.to_owned(),
        source,
    })?;
    Ok(file)
}

fn require_kernel_name(name: &str) -> ModuleResult<()> {
    let mut bytes = name.bytes();
    let first = bytes.next();
    if name.len() > 128
        || !first.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(ModuleError::InvalidName(name.to_owned()));
    }
    Ok(())
}

fn sysfs_module_name(name: &str) -> String {
    name.replace('-', "_")
}

fn modprobe_arguments(module: &str) -> [&str; 3] {
    ["--quiet", "--ignore-install", module]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};
    use std::os::unix::fs::PermissionsExt;

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn module(bytes: &[u8]) -> ValidatedModule {
        ValidatedModule {
            name: "ds5bridge_vhci".into(),
            role: "virtual-controller".into(),
            version: "0.1.0".into(),
            abi: 4,
            implementation_stage: 8,
            vermagic: "6.16.12-test SMP ".into(),
            upstream_commit: None,
            kernel_dependencies: vec!["udc-core".into()],
            file: "ds5bridge_vhci.ko.zst".into(),
            size: 1,
            compressed_sha256: HASH_A.into(),
            uncompressed_file: "ds5bridge_vhci.ko".into(),
            uncompressed_size: bytes.len() as u64,
            uncompressed_sha256: crate::sha256_hex(Cursor::new(bytes)).unwrap(),
        }
    }

    fn backend(root: &Path) -> LinuxKernelModules {
        LinuxKernelModules {
            sys_module_root: root.to_owned(),
            modprobe: "/usr/bin/false".into(),
            modprobe_timeout: Duration::from_millis(50),
        }
    }

    #[test]
    fn module_names_cannot_become_command_options_or_paths() {
        for invalid in ["", "--force", "../module", "module.name", "module name"] {
            assert!(matches!(
                require_kernel_name(invalid),
                Err(ModuleError::InvalidName(_))
            ));
        }
        for valid in ["ds5bridge_vhci", "udc-core", "u_audio", "module9"] {
            require_kernel_name(valid).unwrap();
        }
        assert_eq!(
            modprobe_arguments("udc-core"),
            ["--quiet", "--ignore-install", "udc-core"]
        );
    }

    #[test]
    fn loaded_module_probe_normalizes_hyphens_and_rejects_non_directories() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("udc_core")).unwrap();
        let mut backend = backend(root.path());
        assert!(backend.is_loaded("udc-core").unwrap());
        assert!(!backend.is_loaded("u_audio").unwrap());

        fs::write(root.path().join("u_audio"), b"not sysfs").unwrap();
        assert!(matches!(
            backend.is_loaded("u_audio"),
            Err(ModuleError::UnsafeRuntimePath(_))
        ));
    }

    #[test]
    fn module_hash_is_rechecked_on_the_same_private_descriptor() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("ds5bridge_vhci.ko");
        let bytes = b"module bytes";
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let mut file =
            open_verified_module(&module(bytes), &path, rustix::process::geteuid().as_raw())
                .unwrap();
        let mut reread = Vec::new();
        file.read_to_end(&mut reread).unwrap();
        assert_eq!(reread, bytes);

        fs::write(&path, b"changed bytes").unwrap();
        assert!(matches!(
            open_verified_module(&module(bytes), &path, rustix::process::geteuid().as_raw()),
            Err(ModuleError::UnsafeFile(_)) | Err(ModuleError::HashMismatch { .. })
        ));
    }

    #[test]
    fn links_and_public_module_files_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        let path = root.path().join("ds5bridge_vhci.ko");
        let bytes = b"module bytes";
        fs::write(&outside, bytes).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(
            open_verified_module(&module(bytes), &path, rustix::process::geteuid().as_raw())
                .is_err()
        );

        fs::remove_file(&path).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            open_verified_module(&module(bytes), &path, rustix::process::geteuid().as_raw()),
            Err(ModuleError::UnsafeFile(_))
        ));
    }

    #[test]
    fn executable_must_be_owned_and_not_writable_by_other_users() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("modprobe");
        fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        validate_executable(&path, rustix::process::geteuid().as_raw()).unwrap();

        fs::set_permissions(&path, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(matches!(
            validate_executable(&path, rustix::process::geteuid().as_raw()),
            Err(ModuleError::UnsafeFile(_))
        ));
    }

    #[test]
    fn syscall_flags_never_bypass_compatibility_or_force_unload() {
        assert_eq!(FINIT_MODULE_FLAGS, 0);
        assert_eq!(DELETE_MODULE_FLAGS, libc::O_NONBLOCK);
        assert_eq!(DELETE_MODULE_FLAGS & libc::O_TRUNC, 0);
        assert!(!modprobe_arguments("udc-core")
            .iter()
            .any(|argument| argument.contains("force")));
    }
}
