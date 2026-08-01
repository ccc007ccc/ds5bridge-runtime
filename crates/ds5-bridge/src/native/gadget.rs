//! Exact, reversible ownership of the Stage 8 composite fixture.
//!
//! Sony identity can only be selected with the descriptor-bound authorization
//! capability. Normal sessions stay on the project identity, and every path
//! this code mutates is recorded explicitly.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ds5bridge_linux_io::gadget::functionfs::{FunctionFsHid, FunctionFsInput, FunctionFsOutput};
use ds5bridge_protocol::usb::{HidPollMode, UsbIdentity, NATIVE_IDENTITY, STAGE8_TEST_IDENTITY};
use rustix::fs::{flock, linkat, openat, AtFlags, FlockOperation, Mode, OFlags, CWD};

use super::SonyIdentityAuthorization;

pub const GADGET_NAME: &str = "ds5bridge_native";
pub const FUNCTIONFS_NAME: &str = "ds5hid";
pub const PROJECT_UDC: &str = "ds5bridge-vhci-udc.0";
pub const INTERNAL_CARD_ID: &str = "DS5BridgeInt";

const PROJECT_HOST_ROOT: &str = "/sys/devices/platform/ds5bridge-vhci-hcd.0";
const INTERNAL_AUDIO_RULE_PATH: &str = "/run/udev/rules.d/61-ds5bridge-internal-audio.rules";
const OWNERSHIP_FILE_NAME: &str = "native.lock";
const OWNERSHIP_REVISION: &str = "ds5bridge-native-owner-v1";
const REMOVE_TIMEOUT: Duration = Duration::from_secs(5);
const HID_POLL_MODE_PATH: &str = "/sys/module/ds5bridge_vhci/parameters/hid_poll_mode";
const INTERNAL_AUDIO_RULE: &str = "# The gadget-side u_audio card is transport plumbing. Only the host-side USB\n\
# Audio card is a user device. The fixed ALSA id is set by ds5bridge_gadget.\n\
SUBSYSTEM==\"sound\", KERNEL==\"card[0-9]*\", ATTR{id}==\"DS5BridgeInt\", ENV{ACP_IGNORE}=\"1\", ENV{PULSE_IGNORE}=\"1\"\n";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GadgetPaths {
    pub gadget_root: PathBuf,
    pub runtime_root: PathBuf,
    pub udc_name: String,
    pub audio_rule_path: PathBuf,
    pub hid_poll_mode_path: PathBuf,
}

impl Default for GadgetPaths {
    fn default() -> Self {
        Self {
            gadget_root: "/sys/kernel/config/usb_gadget".into(),
            runtime_root: "/run/ds5bridge/functionfs".into(),
            udc_name: PROJECT_UDC.into(),
            audio_rule_path: INTERNAL_AUDIO_RULE_PATH.into(),
            hid_poll_mode_path: HID_POLL_MODE_PATH.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("native gadget setup requires root")]
    NeedRoot,
    #[error("required path {0} is absent; the exact-kernel modules are not loaded")]
    Missing(PathBuf),
    #[error("project UDC {udc} is already bound by {owner}")]
    UdcBusy { udc: String, owner: PathBuf },
    #[error("another native ds5bridge session owns {0}")]
    ActiveSession(PathBuf),
    #[error("native ownership marker at {0} does not match this build")]
    ForeignOwnership(PathBuf),
    #[error("project object {0} exists without a valid native ownership marker")]
    UnownedStale(PathBuf),
    #[error("stale native topology contains an unexpected object at {0}")]
    ForeignOwnedObject(PathBuf),
    #[error("stale or active project gadget already exists at {0}")]
    ExistingGadget(PathBuf),
    #[error("FunctionFS runtime path is not empty: {0}")]
    RuntimeBusy(PathBuf),
    #[error("cannot {operation} {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{program} failed ({status}): {stderr}")]
    Command {
        program: &'static str,
        status: String,
        stderr: String,
    },
    #[error(transparent)]
    FunctionFs(#[from] ds5bridge_linux_io::gadget::functionfs::Error),
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("internal audio udev rule has unexpected contents at {0}")]
    ForeignAudioRule(PathBuf),
    #[error("native gadget cleanup failed: {0}")]
    Cleanup(String),
}

impl Error {
    pub(crate) fn is_cleanup_failure(&self) -> bool {
        matches!(self, Self::Cleanup(_))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn io_error(operation: &'static str, path: &Path, source: io::Error) -> Error {
    Error::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

fn write_attr(path: &Path, value: impl std::fmt::Display) -> Result<()> {
    fs::write(path, format!("{value}\n")).map_err(|error| io_error("write", path, error))
}

fn clear_udc(path: &Path) -> Result<()> {
    match write_attr(path, "") {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                &error,
                Error::Io { source, .. } if source.raw_os_error() == Some(libc::ENODEV)
            ) && fs::read_to_string(path).is_ok_and(|value| value.trim().is_empty()) =>
        {
            // Closing FunctionFS ep0 can detach the composite before the
            // supervisor reaches this write. ConfigFS reports ENODEV for a
            // second detach even though the requested state is already true.
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn create_dir(path: &Path) -> Result<()> {
    fs::create_dir(path).map_err(|error| io_error("create directory", path, error))
}

fn create_file_atomically(path: &Path, contents: &str, mode: u32) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::ForeignAudioRule(path.to_owned()))?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::ForeignAudioRule(path.to_owned()))?;
    let directory = openat(
        CWD,
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| io_error("open directory", parent, error.into()))?;
    let temporary = openat(
        &directory,
        ".",
        OFlags::WRONLY | OFlags::TMPFILE | OFlags::CLOEXEC,
        Mode::from_raw_mode(mode),
    )
    .map_err(|error| io_error("create unnamed temporary file", parent, error.into()))?;
    let mut temporary = File::from(temporary);
    temporary
        .write_all(contents.as_bytes())
        .map_err(|error| io_error("write temporary file", path, error))?;
    temporary
        .sync_all()
        .map_err(|error| io_error("sync temporary file", path, error))?;

    match linkat(&temporary, "", &directory, name, AtFlags::EMPTY_PATH) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::PERM | rustix::io::Errno::NOENT) => {
            let proc_fd = format!("/proc/self/fd/{}", temporary.as_raw_fd());
            linkat(CWD, proc_fd, &directory, name, AtFlags::SYMLINK_FOLLOW)
                .map_err(|error| io_error("publish temporary file", path, error.into()))
        }
        Err(error) => Err(io_error("publish temporary file", path, error.into())),
    }
}

fn run(program: &'static str, arguments: &[&std::ffi::OsStr]) -> Result<()> {
    let output = Command::new(program)
        .args(arguments)
        .output()
        .map_err(|error| io_error("execute", Path::new(program), error))?;
    if output.status.success() {
        return Ok(());
    }
    Err(Error::Command {
        program,
        status: output.status.to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

fn reload_udev() -> Result<()> {
    run(
        "udevadm",
        &[
            std::ffi::OsStr::new("control"),
            std::ffi::OsStr::new("--reload"),
        ],
    )
}

fn settle_udev() -> Result<()> {
    run(
        "udevadm",
        &[
            std::ffi::OsStr::new("settle"),
            std::ffi::OsStr::new("--timeout=5"),
        ],
    )
}

fn ownership_path(paths: &GadgetPaths) -> Result<PathBuf> {
    let Some(parent) = paths.runtime_root.parent() else {
        return Err(Error::ForeignOwnership(paths.runtime_root.clone()));
    };
    Ok(parent.join(OWNERSHIP_FILE_NAME))
}

fn ownership_marker(paths: &GadgetPaths) -> String {
    format!(
        "{OWNERSHIP_REVISION}\ngadget_root={}\nruntime_root={}\ngadget={GADGET_NAME}\nfunctionfs={FUNCTIONFS_NAME}\nudc={}\n",
        paths.gadget_root.display(),
        paths.runtime_root.display(),
        paths.udc_name,
    )
}

fn path_present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn first_owned_artifact(paths: &GadgetPaths) -> Option<PathBuf> {
    let candidates = [
        paths.gadget_root.join(GADGET_NAME),
        paths.runtime_root.clone(),
        paths.runtime_root.join(FUNCTIONFS_NAME),
        paths.audio_rule_path.clone(),
    ];
    candidates.into_iter().find(|path| path_present(path))
}

fn validate_named_children(path: &Path, allowed: &[&str]) -> Result<()> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error("read directory", path, error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| io_error("read directory", path, error))?;
        let file_type = entry
            .file_type()
            .map_err(|error| io_error("inspect", &entry.path(), error))?;
        if !file_type.is_dir() && !file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if !allowed.iter().any(|allowed| name == *allowed) {
            return Err(Error::ForeignOwnedObject(entry.path()));
        }
    }
    Ok(())
}

fn functionfs_is_mounted(mountpoint: &Path) -> Result<bool> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| io_error("read", Path::new("/proc/self/mountinfo"), error))?;
    let wanted = mountpoint.to_string_lossy();
    for line in mountinfo.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        if fields.get(4).copied() != Some(wanted.as_ref()) {
            continue;
        }
        let Some(separator) = fields.iter().position(|field| *field == "-") else {
            return Err(Error::ForeignOwnedObject(mountpoint.to_owned()));
        };
        if fields.get(separator + 1) != Some(&"functionfs")
            || fields.get(separator + 2) != Some(&FUNCTIONFS_NAME)
        {
            return Err(Error::ForeignOwnedObject(mountpoint.to_owned()));
        }
        return Ok(true);
    }
    Ok(false)
}

fn validate_stale_topology(paths: &GadgetPaths) -> Result<()> {
    let gadget = paths.gadget_root.join(GADGET_NAME);
    let config = gadget.join("configs/c.1");
    let mountpoint = paths.runtime_root.join(FUNCTIONFS_NAME);

    validate_named_children(&gadget.join("configs"), &["c.1"])?;
    validate_named_children(&gadget.join("functions"), &["ds5uac1.usb0", "ffs.ds5hid"])?;
    validate_named_children(&gadget.join("strings"), &["0x409"])?;
    validate_named_children(&config, &["strings", "ds5uac1.usb0", "ffs.ds5hid"])?;
    validate_named_children(&paths.runtime_root, &[FUNCTIONFS_NAME])?;

    if let Ok(udc) = fs::read_to_string(gadget.join("UDC")) {
        let udc = udc.trim();
        if !udc.is_empty() && udc != paths.udc_name {
            return Err(Error::ForeignOwnedObject(gadget.join("UDC")));
        }
    }
    validate_audio_rule(&paths.audio_rule_path)?;
    if path_present(&mountpoint) && !functionfs_is_mounted(&mountpoint)? {
        let mut entries = fs::read_dir(&mountpoint)
            .map_err(|error| io_error("read directory", &mountpoint, error))?;
        if entries.next().is_some() {
            return Err(Error::RuntimeBusy(mountpoint));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct NativeOwnership {
    paths: GadgetPaths,
    _lock: File,
}

impl NativeOwnership {
    fn acquire(paths: GadgetPaths) -> Result<Self> {
        let process = fs::metadata("/proc/self")
            .map_err(|error| io_error("inspect", Path::new("/proc/self"), error))?;
        if process.uid() != 0 {
            return Err(Error::NeedRoot);
        }
        Self::acquire_impl(paths, true)
    }

    #[cfg(test)]
    fn acquire_inner(paths: GadgetPaths) -> Result<Self> {
        Self::acquire_impl(paths, false)
    }

    fn acquire_impl(paths: GadgetPaths, require_root_owner: bool) -> Result<Self> {
        let marker_path = ownership_path(&paths)?;
        let parent = marker_path
            .parent()
            .expect("an ownership path always has a parent");
        fs::create_dir_all(parent).map_err(|error| io_error("create directory", parent, error))?;
        let parent_metadata =
            fs::symlink_metadata(parent).map_err(|error| io_error("inspect", parent, error))?;
        if !parent_metadata.is_dir()
            || parent_metadata.file_type().is_symlink()
            || (require_root_owner
                && (parent_metadata.uid() != 0 || parent_metadata.mode() & 0o022 != 0))
        {
            return Err(Error::ForeignOwnership(parent.to_owned()));
        }
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let mut file = options
            .open(&marker_path)
            .map_err(|error| io_error("open", &marker_path, error))?;
        let marker_metadata = file
            .metadata()
            .map_err(|error| io_error("inspect", &marker_path, error))?;
        if !marker_metadata.is_file()
            || marker_metadata.mode() & 0o077 != 0
            || (require_root_owner && marker_metadata.uid() != 0)
        {
            return Err(Error::ForeignOwnership(marker_path));
        }
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(error) if error == rustix::io::Errno::WOULDBLOCK => {
                return Err(Error::ActiveSession(marker_path));
            }
            Err(error) => return Err(io_error("lock", &marker_path, error.into())),
        }

        let expected = ownership_marker(&paths);
        let mut existing = String::new();
        file.read_to_string(&mut existing)
            .map_err(|error| io_error("read", &marker_path, error))?;
        let stale = first_owned_artifact(&paths);
        if existing.is_empty() || (expected.starts_with(&existing) && stale.is_none()) {
            if existing.is_empty() {
                if let Some(stale) = stale.as_ref() {
                    return Err(Error::UnownedStale(stale.clone()));
                }
            }
            file.seek(SeekFrom::Start(0))
                .map_err(|error| io_error("seek", &marker_path, error))?;
            file.write_all(expected.as_bytes())
                .map_err(|error| io_error("write", &marker_path, error))?;
            file.set_len(expected.len() as u64)
                .map_err(|error| io_error("truncate", &marker_path, error))?;
            file.sync_data()
                .map_err(|error| io_error("sync", &marker_path, error))?;
        } else if existing != expected {
            return Err(Error::ForeignOwnership(marker_path));
        }

        if stale.is_some() {
            recover_owned(&paths)?;
        }
        Ok(Self { paths, _lock: file })
    }
}

struct AudioRule {
    path: PathBuf,
    removed: bool,
    released: bool,
}

fn validate_audio_rule(path: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io_error("inspect", path, error)),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
    {
        return Err(Error::ForeignAudioRule(path.to_owned()));
    }
    let contents = fs::read_to_string(path).map_err(|error| io_error("read", path, error))?;
    if contents != INTERNAL_AUDIO_RULE {
        return Err(Error::ForeignAudioRule(path.to_owned()));
    }
    Ok(true)
}

impl AudioRule {
    fn existing(path: PathBuf) -> Result<Option<Self>> {
        if validate_audio_rule(&path)? {
            Ok(Some(Self {
                path,
                removed: false,
                released: false,
            }))
        } else {
            Ok(None)
        }
    }

    fn install(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| io_error("create directory", parent, error))?;
            let metadata =
                fs::symlink_metadata(parent).map_err(|error| io_error("inspect", parent, error))?;
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || metadata.uid() != 0
                || metadata.mode() & 0o022 != 0
            {
                return Err(Error::ForeignAudioRule(parent.to_owned()));
            }
        }

        if !validate_audio_rule(&path)? {
            create_file_atomically(&path, INTERNAL_AUDIO_RULE, 0o644)?;
        }
        let mut rule = Self {
            path,
            removed: false,
            released: false,
        };
        if let Err(error) = reload_udev() {
            return match rule.release() {
                Ok(()) => Err(error),
                Err(cleanup) => Err(Error::Cleanup(format!(
                    "install audio rule failed: {error}; rollback failed: {cleanup}"
                ))),
            };
        }
        Ok(rule)
    }

    fn release(&mut self) -> Result<()> {
        if self.released {
            return Ok(());
        }
        if !self.removed {
            if validate_audio_rule(&self.path)? {
                fs::remove_file(&self.path)
                    .map_err(|error| io_error("remove", &self.path, error))?;
            }
            self.removed = true;
        }
        reload_udev()?;
        self.released = true;
        Ok(())
    }
}

impl Drop for AudioRule {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// FunctionFS descriptors and both interrupt endpoints, opened before the UDC
/// connection gate can expose the device.
pub struct HidTransport {
    pub control: FunctionFsHid,
    pub input: FunctionFsInput,
    pub output: FunctionFsOutput,
}

/// Resources owned by one exact native composite instance.
pub struct NativeGadget {
    _ownership: Option<NativeOwnership>,
    paths: GadgetPaths,
    gadget: PathBuf,
    config: PathBuf,
    audio_function: PathBuf,
    hid_function: PathBuf,
    mountpoint: PathBuf,
    connect_ready: PathBuf,
    audio_rule: Option<AudioRule>,
    mounted: bool,
    created: bool,
    bound: bool,
    connected: bool,
}

impl NativeGadget {
    pub(super) fn acquire(paths: GadgetPaths) -> Result<NativeOwnership> {
        NativeOwnership::acquire(paths)
    }

    pub fn recover_stale(paths: GadgetPaths) -> Result<()> {
        drop(NativeOwnership::acquire(paths)?);
        Ok(())
    }

    pub fn create_non_sony(paths: GadgetPaths) -> Result<(Self, HidTransport)> {
        let ownership = NativeOwnership::acquire(paths)?;
        Self::create_non_sony_owned(ownership)
    }

    pub fn create_sony(
        paths: GadgetPaths,
        authorization: &SonyIdentityAuthorization,
    ) -> Result<(Self, HidTransport)> {
        let ownership = NativeOwnership::acquire(paths)?;
        Self::create_sony_owned(ownership, authorization)
    }

    pub(super) fn create_non_sony_owned(
        ownership: NativeOwnership,
    ) -> Result<(Self, HidTransport)> {
        Self::create(ownership, non_sony_identity())
    }

    pub(super) fn create_sony_owned(
        ownership: NativeOwnership,
        authorization: &SonyIdentityAuthorization,
    ) -> Result<(Self, HidTransport)> {
        Self::create(ownership, sony_identity(authorization))
    }

    fn create(ownership: NativeOwnership, identity: UsbIdentity) -> Result<(Self, HidTransport)> {
        let paths = ownership.paths.clone();

        let udc_class = Path::new("/sys/class/udc").join(&paths.udc_name);
        let connect_ready = Path::new("/sys/bus/platform/devices")
            .join(&paths.udc_name)
            .join("connect_ready");
        for required in [
            &paths.gadget_root,
            &udc_class,
            &connect_ready,
            &paths.hid_poll_mode_path,
        ] {
            if !required.exists() {
                return Err(Error::Missing(required.to_path_buf()));
            }
        }

        let gadget = paths.gadget_root.join(GADGET_NAME);
        if gadget.exists() {
            return Err(Error::ExistingGadget(gadget));
        }
        if let Some(owner) = udc_owner(&paths.gadget_root, &paths.udc_name)? {
            return Err(Error::UdcBusy {
                udc: paths.udc_name.clone(),
                owner,
            });
        }

        let mountpoint = paths.runtime_root.join(FUNCTIONFS_NAME);
        if mountpoint.exists() {
            let mut entries = fs::read_dir(&mountpoint)
                .map_err(|error| io_error("read directory", &mountpoint, error))?;
            if entries.next().is_some() {
                return Err(Error::RuntimeBusy(mountpoint));
            }
        }

        let config = gadget.join("configs/c.1");
        let audio_function = gadget.join("functions/ds5uac1.usb0");
        let hid_function = gadget.join("functions/ffs.ds5hid");
        let mut lifecycle = Self {
            _ownership: Some(ownership),
            paths,
            gadget,
            config,
            audio_function,
            hid_function,
            mountpoint,
            connect_ready,
            audio_rule: None,
            mounted: false,
            created: false,
            bound: false,
            connected: false,
        };

        // Creating ffs.ds5hid registers FunctionFS on the target SteamOS
        // kernel. It remains unlinked and the UDC remains untouched while
        // userspace primes all descriptors and opens the endpoints.
        let setup = (|| -> Result<HidTransport> {
            fs::create_dir_all(&lifecycle.mountpoint)
                .map_err(|error| io_error("create directory", &lifecycle.mountpoint, error))?;
            fs::set_permissions(&lifecycle.mountpoint, fs::Permissions::from_mode(0o700))
                .map_err(|error| io_error("set permissions", &lifecycle.mountpoint, error))?;
            lifecycle.audio_rule =
                Some(AudioRule::install(lifecycle.paths.audio_rule_path.clone())?);
            lifecycle.create_configfs(identity)?;
            lifecycle.mount_functionfs()?;
            let control = FunctionFsHid::prime(&lifecycle.mountpoint)?;
            let (input, output) = control.open_endpoints()?;
            lifecycle.link_functions()?;
            lifecycle.bind()?;
            Ok(HidTransport {
                control,
                input,
                output,
            })
        })();

        match setup {
            Ok(transport) => Ok((lifecycle, transport)),
            Err(error) => {
                let setup_reason = error.to_string();
                match lifecycle.shutdown() {
                    Ok(()) => Err(error),
                    Err(cleanup) => Err(Error::Cleanup(format!(
                        "setup failed: {setup_reason}; rollback failed: {cleanup}"
                    ))),
                }
            }
        }
    }

    fn mount_functionfs(&mut self) -> Result<()> {
        run(
            "mount",
            &[
                std::ffi::OsStr::new("-t"),
                std::ffi::OsStr::new("functionfs"),
                std::ffi::OsStr::new(FUNCTIONFS_NAME),
                self.mountpoint.as_os_str(),
            ],
        )?;
        self.mounted = true;
        Ok(())
    }

    fn create_configfs(&mut self, identity: UsbIdentity) -> Result<()> {
        create_dir(&self.gadget)?;
        self.created = true;
        write_attr(
            &self.gadget.join("idVendor"),
            format_args!("0x{:04x}", identity.vendor_id),
        )?;
        write_attr(
            &self.gadget.join("idProduct"),
            format_args!("0x{:04x}", identity.product_id),
        )?;
        write_attr(
            &self.gadget.join("bcdDevice"),
            format_args!("0x{:04x}", identity.device_release),
        )?;
        write_attr(&self.gadget.join("bcdUSB"), "0x0200")?;
        write_attr(&self.gadget.join("bDeviceClass"), 0)?;
        write_attr(&self.gadget.join("bDeviceSubClass"), 0)?;
        write_attr(&self.gadget.join("bDeviceProtocol"), 0)?;
        write_attr(&self.gadget.join("bMaxPacketSize0"), 64)?;
        write_attr(&self.gadget.join("max_speed"), "high-speed")?;

        let strings = self.gadget.join("strings/0x409");
        create_dir(&strings)?;
        write_attr(&strings.join("manufacturer"), identity.manufacturer)?;
        write_attr(&strings.join("product"), identity.product)?;

        create_dir(&self.config)?;
        write_attr(&self.config.join("bmAttributes"), "0xc0")?;
        write_attr(&self.config.join("MaxPower"), 500)?;
        create_dir(&self.audio_function)?;
        create_dir(&self.hid_function)?;
        Ok(())
    }

    fn link_functions(&mut self) -> Result<()> {
        symlink(&self.audio_function, self.config.join("ds5uac1.usb0"))
            .map_err(|error| io_error("link", &self.audio_function, error))?;
        symlink(&self.hid_function, self.config.join("ffs.ds5hid"))
            .map_err(|error| io_error("link", &self.hid_function, error))?;
        Ok(())
    }

    fn bind(&mut self) -> Result<()> {
        write_attr(&self.connect_ready, 0)?;
        write_attr(&self.gadget.join("UDC"), &self.paths.udc_name)?;
        self.bound = true;
        Ok(())
    }

    pub fn wait_for_internal_pcm(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if internal_pcm_exists(INTERNAL_CARD_ID) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(Error::Timeout("internal DS5BridgeInt PCM"))
    }

    /// Change only the completion cadence. The endpoint keeps its advertised
    /// 1 ms ceiling, so this is live and never re-enumerates the USB parent.
    pub fn set_hid_poll_mode(&self, mode: HidPollMode) -> Result<()> {
        write_attr(&self.paths.hid_poll_mode_path, mode.as_str())
    }

    /// Open the project connection gate after every transport is healthy.
    pub fn connect(&mut self) -> Result<()> {
        if !self.bound {
            return Err(Error::Cleanup("cannot connect an unbound gadget".into()));
        }
        write_attr(&self.connect_ready, 1)?;
        self.connected = true;
        Ok(())
    }

    pub fn disconnect(&mut self) -> Result<()> {
        if self.connected {
            write_attr(&self.connect_ready, 0)?;
            self.connected = false;
        }
        Ok(())
    }

    /// Detach from the project UDC while leaving the exact ConfigFS objects in
    /// place for orderly worker shutdown. FunctionFS receives UNBIND, which is
    /// what wakes an ep0 service blocked in read(2).
    pub fn unbind(&mut self) -> Result<()> {
        let mut failures = Vec::new();
        if let Err(error) = self.disconnect() {
            // The connection gate is an optimisation in the project UDC, not
            // the authority for detaching FunctionFS. A failed gate write must
            // not prevent the UDC clear that wakes endpoint workers.
            failures.push(error.to_string());
        }
        if self.bound {
            match clear_udc(&self.gadget.join("UDC")) {
                Ok(()) => {
                    self.bound = false;
                    self.connected = false;
                }
                Err(error) => failures.push(error.to_string()),
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Error::Cleanup(failures.join("; ")))
        }
    }

    pub fn shutdown(mut self) -> Result<()> {
        let failures = self.cleanup();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Error::Cleanup(failures.join("; ")))
        }
    }

    fn cleanup(&mut self) -> Vec<String> {
        let mut failures = Vec::new();
        let needs_udev_settle =
            self.connected || self.bound || self.created || self.audio_rule.is_some();
        if !self.connected
            && !self.bound
            && !self.created
            && !self.mounted
            && self.audio_rule.is_none()
            && !path_present(&self.mountpoint)
            && !path_present(&self.paths.runtime_root)
        {
            return failures;
        }

        if self.connected {
            match write_attr(&self.connect_ready, 0) {
                Ok(()) => self.connected = false,
                Err(error) => failures.push(error.to_string()),
            }
        }
        if self.bound {
            if let Err(error) = clear_udc(&self.gadget.join("UDC")) {
                failures.push(error.to_string());
            } else {
                self.bound = false;
                self.connected = false;
            }
        }

        if self.created {
            cleanup_io(
                &mut failures,
                "unlink FunctionFS",
                fs::remove_file(self.config.join("ffs.ds5hid")),
            );
            cleanup_io(
                &mut failures,
                "unlink UAC1",
                fs::remove_file(self.config.join("ds5uac1.usb0")),
            );
        }

        // FunctionFS pins its function instance while mounted. Unlink it from
        // the configuration first, then unmount before removing either
        // function directory. This is the strict reverse of create/prime/link
        // and avoids relying on a second Drop pass to recover from EBUSY.
        if self.mounted {
            let result = Command::new("umount")
                .arg("--")
                .arg(&self.mountpoint)
                .output();
            match result {
                Ok(output) if output.status.success() => self.mounted = false,
                Ok(output) => failures.push(format!(
                    "unmount FunctionFS: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(error) => failures.push(format!("unmount FunctionFS: {error}")),
            }
        }
        if !self.mounted {
            cleanup_io(
                &mut failures,
                "remove FunctionFS mountpoint",
                fs::remove_dir(&self.mountpoint),
            );
            if let Some(parent) = self.mountpoint.parent() {
                let _ = fs::remove_dir(parent);
            }
        }

        if self.created && !self.mounted {
            cleanup_io(
                &mut failures,
                "remove FunctionFS function",
                fs::remove_dir(&self.hid_function),
            );
            cleanup_io(
                &mut failures,
                "remove UAC1 function",
                fs::remove_dir(&self.audio_function),
            );
            cleanup_io(
                &mut failures,
                "remove configuration",
                fs::remove_dir(&self.config),
            );
            cleanup_io(
                &mut failures,
                "remove strings",
                fs::remove_dir(self.gadget.join("strings/0x409")),
            );
            cleanup_io(&mut failures, "remove gadget", fs::remove_dir(&self.gadget));
            if !self.gadget.exists() {
                self.created = false;
            }
        }

        let topology_removed = !self.bound && !self.gadget.exists();
        let objects_removed = if topology_removed {
            match self.wait_for_project_objects_removed(REMOVE_TIMEOUT) {
                Ok(()) => true,
                Err(error) => {
                    failures.push(error.to_string());
                    false
                }
            }
        } else {
            false
        };
        let udev_settled = if !objects_removed {
            false
        } else if needs_udev_settle {
            match settle_udev() {
                Ok(()) => true,
                Err(error) => {
                    failures.push(error.to_string());
                    false
                }
            }
        } else {
            true
        };

        if udev_settled {
            if let Some(rule) = self.audio_rule.as_mut() {
                if let Err(error) = rule.release() {
                    failures.push(error.to_string());
                }
            }
            if self.audio_rule.as_ref().is_some_and(|rule| rule.released) {
                self.audio_rule.take();
            }
        }
        if self.audio_rule.is_some() && (!topology_removed || !objects_removed || !udev_settled) {
            let rule = self
                .audio_rule
                .take()
                .expect("the internal audio rule is still owned");
            // A surviving internal card must remain hidden if teardown failed.
            // The exact /run rule is harmless while no card exists and a later
            // startup recognizes and adopts it.
            std::mem::forget(rule);
        }
        failures
    }

    fn wait_for_project_objects_removed(&self, timeout: Duration) -> Result<()> {
        // Synthetic paths used by unit tests have no matching host controller.
        if self.paths.udc_name != PROJECT_UDC {
            return Ok(());
        }

        let host_root = Path::new(PROJECT_HOST_ROOT);
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let usb_present = project_host_usb_present(host_root)
                .map_err(|error| io_error("inspect", host_root, error))?;
            let host_audio_present = project_host_audio_present(host_root)
                .map_err(|error| io_error("inspect", host_root, error))?;
            if !usb_present && !host_audio_present && !internal_card_exists(INTERNAL_CARD_ID) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(Error::Timeout("project USB and ALSA object removal"))
    }
}

fn recover_owned(paths: &GadgetPaths) -> Result<()> {
    validate_stale_topology(paths)?;

    let gadget = paths.gadget_root.join(GADGET_NAME);
    let config = gadget.join("configs/c.1");
    let audio_function = gadget.join("functions/ds5uac1.usb0");
    let hid_function = gadget.join("functions/ffs.ds5hid");
    let mountpoint = paths.runtime_root.join(FUNCTIONFS_NAME);
    let connect_ready = Path::new("/sys/bus/platform/devices")
        .join(&paths.udc_name)
        .join("connect_ready");
    let created = path_present(&gadget);
    let bound = if created {
        let udc_path = gadget.join("UDC");
        !fs::read_to_string(&udc_path)
            .map_err(|error| io_error("read", &udc_path, error))?
            .trim()
            .is_empty()
    } else {
        false
    };
    let connected =
        bound && fs::read_to_string(&connect_ready).is_ok_and(|value| value.trim() == "1");
    let mounted = path_present(&mountpoint) && functionfs_is_mounted(&mountpoint)?;
    let audio_rule = AudioRule::existing(paths.audio_rule_path.clone())?;
    let mut stale = NativeGadget {
        _ownership: None,
        paths: paths.clone(),
        gadget,
        config,
        audio_function,
        hid_function,
        mountpoint,
        connect_ready,
        audio_rule,
        mounted,
        created,
        bound,
        connected,
    };
    let failures = stale.cleanup();
    if !failures.is_empty() {
        return Err(Error::Cleanup(failures.join("; ")));
    }
    Ok(())
}

fn non_sony_identity() -> UsbIdentity {
    STAGE8_TEST_IDENTITY
}

fn sony_identity(_authorization: &SonyIdentityAuthorization) -> UsbIdentity {
    NATIVE_IDENTITY
}

fn cleanup_io(failures: &mut Vec<String>, label: &'static str, result: io::Result<()>) {
    if let Err(error) = result {
        if error.kind() != io::ErrorKind::NotFound {
            failures.push(format!("{label}: {error}"));
        }
    }
}

impl Drop for NativeGadget {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn udc_owner(gadget_root: &Path, udc: &str) -> Result<Option<PathBuf>> {
    let entries = fs::read_dir(gadget_root)
        .map_err(|error| io_error("read directory", gadget_root, error))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let value = match fs::read_to_string(path.join("UDC")) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if value.trim() == udc {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn internal_pcm_exists(card_id: &str) -> bool {
    let Ok(cards) = fs::read_dir("/sys/class/sound") else {
        return false;
    };
    cards.flatten().any(|card| {
        let name = card.file_name();
        let Some(number) = name.to_str().and_then(|name| name.strip_prefix("card")) else {
            return false;
        };
        !number.is_empty()
            && number.bytes().all(|byte| byte.is_ascii_digit())
            && fs::read_to_string(card.path().join("id")).is_ok_and(|id| id.trim() == card_id)
            && Path::new(&format!("/dev/snd/pcmC{number}D0c")).exists()
            && Path::new(&format!("/dev/snd/pcmC{number}D0p")).exists()
    })
}

fn internal_card_exists(card_id: &str) -> bool {
    let Ok(cards) = fs::read_dir("/sys/class/sound") else {
        return false;
    };
    cards.flatten().any(|card| {
        let name = card.file_name();
        name.to_str()
            .and_then(|name| name.strip_prefix("card"))
            .is_some_and(|number| {
                !number.is_empty()
                    && number.bytes().all(|byte| byte.is_ascii_digit())
                    && fs::read_to_string(card.path().join("id"))
                        .is_ok_and(|id| id.trim() == card_id)
            })
    })
}

fn project_host_usb_present(root: &Path) -> io::Result<bool> {
    let roots = match fs::read_dir(root) {
        Ok(roots) => roots,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for root_bus in roots {
        let root_bus = root_bus?;
        let name = root_bus.file_name();
        let Some(number) = name.to_str().and_then(|name| name.strip_prefix("usb")) else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        for child in fs::read_dir(root_bus.path())? {
            let child = child?;
            let name = child.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.contains('-') && !name.contains(':') && child.path().join("idVendor").exists() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn project_host_audio_present(root: &Path) -> io::Result<bool> {
    project_host_audio_present_in(Path::new("/sys/class/sound"), root)
}

fn project_host_audio_present_in(sound_class: &Path, root: &Path) -> io::Result<bool> {
    let cards = match fs::read_dir(sound_class) {
        Ok(cards) => cards,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for card in cards {
        let card = card?;
        let name = card.file_name();
        let Some(number) = name.to_str().and_then(|name| name.strip_prefix("card")) else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        match fs::canonicalize(card.path()) {
            Ok(path) if path.starts_with(root) => return Ok(true),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::sony_identity_token;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    struct TestPaths {
        root: PathBuf,
        paths: GadgetPaths,
    }

    impl TestPaths {
        fn new(label: &str) -> Self {
            let number = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "ds5bridge-native-{label}-{}-{number}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            let paths = GadgetPaths {
                gadget_root: root.join("configfs"),
                runtime_root: root.join("run/functionfs"),
                udc_name: "ds5bridge-test-udc.0".into(),
                audio_rule_path: root.join("run/udev/61-ds5bridge-internal-audio.rules"),
                hid_poll_mode_path: root.join("sys/hid_poll_mode"),
            };
            fs::create_dir_all(&paths.gadget_root).unwrap();
            fs::create_dir_all(paths.hid_poll_mode_path.parent().unwrap()).unwrap();
            fs::write(&paths.hid_poll_mode_path, "realtime\n").unwrap();
            Self { root, paths }
        }
    }

    impl Drop for TestPaths {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn default_paths_name_only_project_owned_objects() {
        let paths = GadgetPaths::default();
        assert_eq!(
            paths.gadget_root.join(GADGET_NAME),
            Path::new("/sys/kernel/config/usb_gadget/ds5bridge_native")
        );
        assert_eq!(
            paths.runtime_root.join(FUNCTIONFS_NAME),
            Path::new("/run/ds5bridge/functionfs/ds5hid")
        );
        assert_eq!(paths.audio_rule_path, Path::new(INTERNAL_AUDIO_RULE_PATH));
        assert_eq!(paths.hid_poll_mode_path, Path::new(HID_POLL_MODE_PATH));
        assert_ne!(GADGET_NAME, "ds5bridge_probe");
        assert_ne!(PROJECT_UDC, "dummy_udc.0");
    }

    #[test]
    fn hid_poll_mode_is_written_live_without_reenumeration() {
        let fixture = TestPaths::new("hid-poll");
        let gadget = NativeGadget {
            _ownership: None,
            paths: fixture.paths.clone(),
            gadget: fixture.root.join("missing/gadget"),
            config: fixture.root.join("missing/config"),
            audio_function: fixture.root.join("missing/audio"),
            hid_function: fixture.root.join("missing/hid"),
            mountpoint: fixture.root.join("missing/functionfs"),
            connect_ready: fixture.root.join("missing/connect-ready"),
            audio_rule: None,
            mounted: false,
            created: false,
            bound: false,
            connected: false,
        };

        gadget.set_hid_poll_mode(HidPollMode::Fixed500).unwrap();
        assert_eq!(
            fs::read_to_string(&fixture.paths.hid_poll_mode_path)
                .unwrap()
                .trim(),
            "500"
        );
        gadget.set_hid_poll_mode(HidPollMode::Realtime).unwrap();
        assert_eq!(
            fs::read_to_string(&fixture.paths.hid_poll_mode_path)
                .unwrap()
                .trim(),
            "realtime"
        );
    }

    #[test]
    fn identity_selection_is_explicit_and_defaults_to_the_project_ids() {
        assert_eq!(non_sony_identity(), STAGE8_TEST_IDENTITY);
        assert_eq!(non_sony_identity().vendor_id, 0x1d6b);
        assert_eq!(non_sony_identity().product_id, 0x0109);

        let authorization = SonyIdentityAuthorization::parse(&sony_identity_token()).unwrap();
        assert_eq!(sony_identity(&authorization), NATIVE_IDENTITY);
        assert_eq!(sony_identity(&authorization).vendor_id, 0x054c);
        assert_eq!(sony_identity(&authorization).product_id, 0x0ce6);
    }

    #[test]
    fn ownership_lock_rejects_a_concurrent_native_session() {
        let fixture = TestPaths::new("lock");
        let first = NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap();
        let error = NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap_err();
        assert!(matches!(error, Error::ActiveSession(_)));
        drop(first);
        NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap();
    }

    #[test]
    fn ownership_marker_mismatch_fails_without_touching_objects() {
        let fixture = TestPaths::new("foreign-marker");
        let marker = ownership_path(&fixture.paths).unwrap();
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, "not-ds5bridge\n").unwrap();

        let error = NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap_err();
        assert!(matches!(error, Error::ForeignOwnership(path) if path == marker));
        assert_eq!(fs::read_to_string(marker).unwrap(), "not-ds5bridge\n");
    }

    #[test]
    fn interrupted_ownership_marker_prefix_is_completed_before_any_objects_exist() {
        let fixture = TestPaths::new("partial-marker");
        let marker = ownership_path(&fixture.paths).unwrap();
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        let expected = ownership_marker(&fixture.paths);
        fs::write(&marker, &expected[..expected.len() / 2]).unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();

        drop(NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap());
        assert_eq!(fs::read_to_string(marker).unwrap(), expected);
    }

    #[test]
    fn an_unmarked_stale_gadget_is_never_adopted() {
        let fixture = TestPaths::new("unmarked");
        let gadget = fixture.paths.gadget_root.join(GADGET_NAME);
        fs::create_dir(&gadget).unwrap();

        let error = NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap_err();
        assert!(matches!(error, Error::UnownedStale(path) if path == gadget));
        assert!(gadget.is_dir());
    }

    #[test]
    fn an_unmarked_runtime_directory_is_never_adopted() {
        let fixture = TestPaths::new("unmarked-runtime");
        fs::create_dir_all(&fixture.paths.runtime_root).unwrap();

        let error = NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap_err();
        assert!(matches!(error, Error::UnownedStale(path) if path == fixture.paths.runtime_root));
        assert!(fixture.paths.runtime_root.is_dir());
    }

    #[test]
    fn an_owned_empty_runtime_directory_is_recovered_before_start() {
        let fixture = TestPaths::new("owned-runtime");
        drop(NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap());
        fs::create_dir_all(&fixture.paths.runtime_root).unwrap();

        drop(NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap());
        assert!(!fixture.paths.runtime_root.exists());
    }

    #[test]
    fn unexpected_stale_children_fail_closed() {
        let fixture = TestPaths::new("foreign-child");
        drop(NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap());
        let foreign = fixture
            .paths
            .gadget_root
            .join(GADGET_NAME)
            .join("configs/foreign");
        fs::create_dir_all(&foreign).unwrap();

        let error = NativeOwnership::acquire_inner(fixture.paths.clone()).unwrap_err();
        assert!(matches!(error, Error::ForeignOwnedObject(path) if path == foreign));
        assert!(foreign.is_dir());
    }

    #[test]
    fn shipped_rule_matches_only_the_internal_card_id() {
        // The runtime owns this rule outright: it is written to a tmpfs udev
        // directory only for the life of a session and removed on teardown, so
        // the constant here is the single source of truth. What matters is that
        // it hides the gadget-side transport card by its fixed ALSA id and
        // never matches the host-facing Sony device by VID or product name.
        assert!(INTERNAL_AUDIO_RULE.contains("ATTR{id}==\"DS5BridgeInt\""));
        assert!(INTERNAL_AUDIO_RULE.contains("ACP_IGNORE"));
        assert!(INTERNAL_AUDIO_RULE.contains("PULSE_IGNORE"));
        assert!(!INTERNAL_AUDIO_RULE.contains("054c"));
        assert!(!INTERNAL_AUDIO_RULE.contains("DualSense"));
    }

    #[test]
    fn audio_rule_validation_rejects_symlinks_even_with_exact_contents() {
        let fixture = TestPaths::new("audio-rule-symlink");
        let target = fixture.root.join("rule-target");
        let rule = fixture.root.join("rule");
        fs::write(&target, INTERNAL_AUDIO_RULE).unwrap();
        symlink(&target, &rule).unwrap();

        let error = validate_audio_rule(&rule).unwrap_err();
        assert!(matches!(error, Error::ForeignAudioRule(path) if path == rule));
    }

    #[test]
    fn failed_connection_gate_cleanup_keeps_state_for_retry() {
        let mut gadget = NativeGadget {
            _ownership: None,
            paths: GadgetPaths {
                udc_name: "ds5bridge-test-udc.0".into(),
                ..GadgetPaths::default()
            },
            gadget: "/missing/gadget".into(),
            config: "/missing/config".into(),
            audio_function: "/missing/audio".into(),
            hid_function: "/missing/hid".into(),
            mountpoint: "/missing/functionfs".into(),
            connect_ready: "/missing/connect_ready".into(),
            audio_rule: None,
            mounted: false,
            created: false,
            bound: true,
            connected: true,
        };

        let failures = gadget.cleanup();
        assert!(!failures.is_empty());
        assert!(gadget.connected);
        assert!(gadget.bound);

        // Keep Drop from repeating I/O against this synthetic fixture.
        gadget.connected = false;
        gadget.bound = false;
    }

    #[test]
    fn disconnect_is_idempotent_while_the_gadget_remains_bound() {
        let mut gadget = NativeGadget {
            _ownership: None,
            paths: GadgetPaths::default(),
            gadget: "/missing/gadget".into(),
            config: "/missing/config".into(),
            audio_function: "/missing/audio".into(),
            hid_function: "/missing/hid".into(),
            mountpoint: "/missing/functionfs".into(),
            connect_ready: "/missing/connect_ready".into(),
            audio_rule: None,
            mounted: false,
            created: false,
            bound: true,
            connected: false,
        };

        gadget.disconnect().unwrap();
        assert!(gadget.bound);
        assert!(!gadget.connected);
        // Keep Drop from trying to unbind this synthetic fixture.
        gadget.bound = false;
    }

    #[test]
    fn unbind_still_clears_the_udc_when_the_connection_gate_fails() {
        let fixture = TestPaths::new("unbind-after-gate-failure");
        let gadget_path = fixture.paths.gadget_root.join(GADGET_NAME);
        fs::create_dir(&gadget_path).unwrap();
        fs::write(gadget_path.join("UDC"), "ds5bridge-test-udc.0\n").unwrap();
        let mut gadget = NativeGadget {
            _ownership: None,
            paths: fixture.paths.clone(),
            gadget: gadget_path.clone(),
            config: gadget_path.join("configs/c.1"),
            audio_function: gadget_path.join("functions/ds5uac1.usb0"),
            hid_function: gadget_path.join("functions/ffs.ds5hid"),
            mountpoint: fixture.paths.runtime_root.join(FUNCTIONFS_NAME),
            connect_ready: fixture.root.join("missing/connect-ready"),
            audio_rule: None,
            mounted: false,
            created: false,
            bound: true,
            connected: true,
        };

        assert!(gadget.unbind().is_err(), "the gate failure remains visible");
        assert!(!gadget.bound, "UDC clear still completed");
        assert!(!gadget.connected);
        assert!(fs::read_to_string(gadget_path.join("UDC"))
            .unwrap()
            .trim()
            .is_empty());
    }

    #[test]
    fn project_usb_scan_ignores_the_root_hub_and_interfaces() {
        let fixture = TestPaths::new("host-usb-scan");
        let host = fixture.root.join("host");
        let root_bus = host.join("usb9");
        fs::create_dir_all(root_bus.join("9-1:1.0")).unwrap();
        fs::write(root_bus.join("idVendor"), "1d6b\n").unwrap();
        fs::write(root_bus.join("9-1:1.0/idVendor"), "054c\n").unwrap();
        assert!(!project_host_usb_present(&host).unwrap());

        fs::create_dir(root_bus.join("9-1")).unwrap();
        fs::write(root_bus.join("9-1/idVendor"), "054c\n").unwrap();
        assert!(project_host_usb_present(&host).unwrap());
    }

    #[test]
    fn project_audio_scan_follows_only_cards_below_the_project_host() {
        let fixture = TestPaths::new("host-audio-scan");
        let host = fixture.root.join("host");
        let sound_class = fixture.root.join("class/sound");
        let project_card = host.join("usb9/9-1/sound/card7");
        let foreign_card = fixture.root.join("foreign/card8");
        fs::create_dir_all(&project_card).unwrap();
        fs::create_dir_all(&foreign_card).unwrap();
        fs::create_dir_all(&sound_class).unwrap();
        symlink(&foreign_card, sound_class.join("card8")).unwrap();
        assert!(!project_host_audio_present_in(&sound_class, &host).unwrap());

        symlink(&project_card, sound_class.join("card7")).unwrap();
        assert!(project_host_audio_present_in(&sound_class, &host).unwrap());
    }
}
