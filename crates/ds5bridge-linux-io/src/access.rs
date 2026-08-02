//! Reserve the private Bluetooth transport for the bridge runtime.
//!
//! The BlueZ hook gives its UHID source a private virtual identity and a
//! raw-only descriptor. This layer additionally removes desktop access to its
//! hidraw node and revokes descriptors opened before the runtime started.
//! Everything is reversible and nothing is written outside `/run`, which is a
//! tmpfs, so an OS update has nothing to inherit.
//!
//! # How access is granted in the first place
//!
//! Distribution rules may tag HID devices with `uaccess`. `73-seat-late.rules`
//! is what turns that tag into an ACL for the logged-in user:
//!
//! ```text
//! TAG=="uaccess", ENV{MAJOR}!="", RUN{builtin}+="uaccess"
//! ```
//!
//! Two consequences drive this module's design:
//!
//! * A rule that drops the tag must sort **before** 73.  Later is too late,
//!   because rule 73 has already queued the action by then.
//! * The `uaccess` builtin only ever *grants*.  With the tag gone it simply
//!   does not run, so it never revokes an ACL that already exists.  Engaging
//!   therefore has to strip live nodes directly, while releasing can just drop
//!   the rule and retrigger.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use ds5bridge_core::protocol::{INTERNAL_HID_BUS, INTERNAL_HID_PRODUCT, INTERNAL_HID_VENDOR};
use rustix::fs::{flock, linkat, openat, AtFlags, FlockOperation, Mode, OFlags, CWD};

/// Sorts after the rules that add the `uaccess` tag and before 73-seat-late,
/// which is the only window where dropping the tag has any effect. One file
/// per claimed controller, so two bridged controllers do not fight over one
/// path and releasing either leaves the other claimed.
const RULE_PREFIX: &str = "72-ds5bridge-claim";
const RULE_DIRS: [&str; 1] = ["/run/udev/rules.d"];

const UHID_ROOT: &str = "/sys/devices/virtual/misc/uhid";
/// The private source is intentionally handled by the generic HID driver, not
/// `hid-playstation`; only the final VHCI device may bind the Sony driver.
const INTERNAL_HID_DRIVER: &str = "/sys/bus/hid/drivers/hid-generic";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this needs root: {0}")]
    NeedRoot(&'static str),
    #[error("no writable udev rules directory (tried {})", RULE_DIRS.join(", "))]
    NoRulesDir,
    #[error("{0} is missing; install acl or run on a filesystem with ACL support")]
    MissingTool(&'static str),
    #[error("refusing to remove an unrecognized ds5bridge rule at {0}")]
    ForeignRule(PathBuf),
    #[error("refusing an unsafe ds5bridge claim lock at {0}")]
    ForeignLock(PathBuf),
    #[error("controller {0} is already claimed by another ds5bridge process")]
    ActiveClaim(String),
    #[error("invalid Bluetooth controller address {0}")]
    InvalidAddress(String),
    #[error("controller claim cleanup failed: {0}")]
    Cleanup(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl Error {
    pub fn is_cleanup_failure(&self) -> bool {
        matches!(self, Self::Cleanup(_))
    }
}

type Result<T> = std::result::Result<T, Error>;

/// A controller node the bridge wants to claim.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Node {
    pub path: PathBuf,
    pub kind: NodeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NodeKind {
    /// The raw report channel the bridge needs for the DualSense protocol.
    Hidraw,
    /// evdev and joydev nodes that games would otherwise see.
    Input,
}

fn is_root() -> bool {
    // Safety: getuid is always safe to call.
    unsafe { libc::getuid() == 0 }
}

/// The controller address carried by the HID parent uevent.
///
/// UHID does not expose a `<hid>/uniq` sysfs attribute. The old public gamepad
/// descriptor happened to create input children from which it could be read;
/// the raw-only internal descriptor correctly creates no such children, so the
/// parent `HID_UNIQ` is the stable source of truth.
fn read_uniq(hid_dir: &Path) -> Option<String> {
    let uevent = fs::read_to_string(hid_dir.join("uevent")).ok()?;
    let uniq = uevent
        .lines()
        .find_map(|line| line.strip_prefix("HID_UNIQ="))?;
    normalize_address(uniq.trim()).ok()
}

fn hooked_transport_dirs() -> Vec<PathBuf> {
    let prefix =
        format!("{INTERNAL_HID_BUS:04X}:{INTERNAL_HID_VENDOR:04X}:{INTERNAL_HID_PRODUCT:04X}.");
    let Ok(entries) = fs::read_dir(UHID_ROOT) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect()
}

/// Nodes for a hooked Bluetooth controller. A physical USB device never lives
/// below the UHID root and therefore cannot enter this set.
pub fn discover_hooked_for(uniq: &str) -> Vec<Node> {
    let Ok(wanted) = normalize_address(uniq) else {
        return Vec::new();
    };
    let mut nodes: Vec<Node> = hooked_transport_dirs()
        .iter()
        .filter(|dir| read_uniq(dir).as_deref() == Some(wanted.as_str()))
        .flat_map(|dir| collect_nodes(dir))
        .collect();
    nodes.sort();
    nodes.dedup();
    nodes
}

fn collect_nodes(hid_dir: &Path) -> Vec<Node> {
    let mut nodes = Vec::new();

    if let Ok(entries) = fs::read_dir(hid_dir.join("hidraw")) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                nodes.push(Node {
                    path: PathBuf::from("/dev").join(name),
                    kind: NodeKind::Hidraw,
                });
            }
        }
    }

    if let Ok(inputs) = fs::read_dir(hid_dir.join("input")) {
        for input in inputs.flatten() {
            let Ok(children) = fs::read_dir(input.path()) else {
                continue;
            };
            for child in children.flatten() {
                let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if name.starts_with("event") || name.starts_with("js") || name.starts_with("mouse")
                {
                    nodes.push(Node {
                        path: PathBuf::from("/dev/input").join(name),
                        kind: NodeKind::Input,
                    });
                }
            }
        }
    }

    nodes.sort();
    nodes.dedup();
    nodes
}

fn rules_dir() -> Option<PathBuf> {
    RULE_DIRS.iter().map(PathBuf::from).find(|dir| {
        if fs::create_dir_all(dir).is_err() {
            return false;
        }
        fs::symlink_metadata(dir).is_ok_and(|metadata| {
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0
        })
    })
}

fn hooked_rule_text(uniq: &str) -> String {
    let input_scope = format!("ATTRS{{uniq}}==\"{}\", ", uniq.to_ascii_lowercase());
    let hidraw_scope = format!(
        "IMPORT{{parent}}=\"HID_UNIQ\", ENV{{HID_UNIQ}}==\"{}\", ",
        uniq.to_ascii_lowercase()
    );
    format!(
        concat!(
            "# ds5bridge: reserve one private Bluetooth transport for the runtime.\n",
            "#\n",
            "# The private BUS_VIRTUAL identity exists only below BlueZ's UHID\n",
            "# ancestry. Physical USB and the public VHCI device cannot match.\n",
            "SUBSYSTEM==\"hidraw\", ",
            "DEVPATH==\"/devices/virtual/misc/uhid/{bus}:{vendor}:{product}.*/hidraw/hidraw*\", \\\n",
            "{hidraw_scope}TAG-=\"uaccess\", MODE=\"0600\", OWNER=\"root\"\n",
            "SUBSYSTEM==\"input\", ",
            "KERNEL==\"event*|js*|mouse*\", ",
            "DEVPATH==\"/devices/virtual/misc/uhid/{bus}:{vendor}:{product}.*/input/input*/*\", \\\n",
            "{scope}TAG-=\"uaccess\", MODE=\"0600\", OWNER=\"root\", \\\n",
            "ENV{{ID_INPUT}}=\"\", ENV{{ID_INPUT_JOYSTICK}}=\"\", \\\n",
            "ENV{{ID_INPUT_TOUCHPAD}}=\"\", ",
            "ENV{{ID_INPUT_POINTINGSTICK}}=\"\", \\\n",
            "ENV{{ID_INPUT_MOUSE}}=\"\", ENV{{ID_INPUT_KEY}}=\"\", \\\n",
            "ENV{{ID_INPUT_ACCELEROMETER}}=\"\", ",
            "ENV{{LIBINPUT_IGNORE_DEVICE}}=\"1\"\n",
        ),
        bus = format_args!("{INTERNAL_HID_BUS:04X}"),
        vendor = format_args!("{INTERNAL_HID_VENDOR:04X}"),
        product = format_args!("{INTERNAL_HID_PRODUCT:04X}"),
        hidraw_scope = hidraw_scope,
        scope = input_scope,
    )
}

/// Exact volatile rule emitted by runtime 0.2.0-alpha.4 and earlier.
///
/// Keeping this one immutable spelling lets a new runtime safely replace or
/// remove a claim left across an interrupted plugin update. Anything else at
/// the same path remains foreign and is never touched.
fn legacy_hooked_rule_text(uniq: &str) -> String {
    let input_scope = format!("ATTRS{{uniq}}==\"{}\", ", uniq.to_ascii_lowercase());
    format!(
        concat!(
            "# ds5bridge: hand one hooked Bluetooth DualSense to the native bridge.\n",
            "#\n",
            "# BUS_USB is safe here only because DEVPATH requires BlueZ's UHID\n",
            "# ancestry. A cabled controller and the native USB gadget live under\n",
            "# physical/platform USB paths and cannot match either rule.\n",
            "SUBSYSTEM==\"hidraw\", ",
            "DEVPATH==\"/devices/virtual/misc/uhid/0003:054C:0CE6.*/hidraw/hidraw*\", \\\n",
            "TAG-=\"uaccess\", MODE=\"0600\", OWNER=\"root\"\n",
            "SUBSYSTEM==\"input\", ",
            "KERNEL==\"event*|js*|mouse*\", ",
            "DEVPATH==\"/devices/virtual/misc/uhid/0003:054C:0CE6.*/input/input*/*\", \\\n",
            "{scope}TAG-=\"uaccess\", MODE=\"0600\", OWNER=\"root\", \\\n",
            "ENV{{ID_INPUT}}=\"\", ENV{{ID_INPUT_JOYSTICK}}=\"\", \\\n",
            "ENV{{ID_INPUT_TOUCHPAD}}=\"\", ",
            "ENV{{ID_INPUT_POINTINGSTICK}}=\"\", \\\n",
            "ENV{{ID_INPUT_MOUSE}}=\"\", ENV{{ID_INPUT_KEY}}=\"\", \\\n",
            "ENV{{ID_INPUT_ACCELEROMETER}}=\"\", ",
            "ENV{{LIBINPUT_IGNORE_DEVICE}}=\"1\"\n",
        ),
        scope = input_scope,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HookedRuleVersion {
    Current,
    Legacy,
}

fn classify_hooked_rule_text(actual: &str, address: &str) -> Option<HookedRuleVersion> {
    if actual == hooked_rule_text(address) {
        Some(HookedRuleVersion::Current)
    } else if actual == legacy_hooked_rule_text(address) {
        Some(HookedRuleVersion::Legacy)
    } else {
        None
    }
}

fn hooked_rule_file_name(uniq: &str) -> String {
    format!("{RULE_PREFIX}-hooked-{}.rules", uniq.replace(':', ""))
}

fn address_from_compact(compact: &str) -> Option<String> {
    if compact.len() != 12 || !compact.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(
        compact
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| std::str::from_utf8(pair).expect("ASCII hex was validated"))
            .collect::<Vec<_>>()
            .join(":")
            .to_ascii_lowercase(),
    )
}

fn normalize_address(uniq: &str) -> Result<String> {
    let parts: Vec<_> = uniq.split(':').collect();
    if parts.len() != 6
        || parts
            .iter()
            .any(|part| part.len() != 2 || !part.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(Error::InvalidAddress(uniq.to_owned()));
    }
    Ok(parts.join(":").to_ascii_lowercase())
}

fn claim_lock_path(rule_path: &Path) -> Result<PathBuf> {
    let parent = rule_path
        .parent()
        .ok_or_else(|| Error::ForeignLock(rule_path.to_owned()))?;
    let name = rule_path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| Error::ForeignLock(rule_path.to_owned()))?;
    Ok(parent.join(format!(".{name}.lock")))
}

fn acquire_claim_lock(rule_path: &Path, address: &str) -> Result<File> {
    acquire_claim_lock_inner(rule_path, address, true)
}

fn acquire_claim_lock_inner(
    rule_path: &Path,
    address: &str,
    require_root_owner: bool,
) -> Result<File> {
    let path = claim_lock_path(rule_path)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let file = options
        .open(&path)
        .map_err(|error| Error::Io(io::Error::other(format!("{}: {error}", path.display()))))?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
        || (require_root_owner && metadata.uid() != 0)
    {
        return Err(Error::ForeignLock(path));
    }
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(file),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(Error::ActiveClaim(address.to_owned())),
        Err(error) => Err(Error::Io(error.into())),
    }
}

/// Publish a complete rule without ever exposing a partially written `.rules`
/// file to udev. `O_TMPFILE` also means SIGKILL cannot leave a staging name
/// behind. The proc-fd fallback avoids requiring `CAP_DAC_READ_SEARCH` when
/// this helper is exercised outside the root-only claim path in tests.
fn create_rule_atomically(path: &Path, text: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "rule path has no parent"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "rule path has no filename"))?;
    let directory = openat(
        CWD,
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let temporary = openat(
        &directory,
        ".",
        OFlags::WRONLY | OFlags::TMPFILE | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o644),
    )
    .map_err(io::Error::from)?;
    let mut temporary = File::from(temporary);
    temporary.write_all(text.as_bytes())?;
    temporary.sync_all()?;

    match linkat(&temporary, "", &directory, name, AtFlags::EMPTY_PATH) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::PERM | rustix::io::Errno::NOENT) => {
            let proc_fd = format!("/proc/self/fd/{}", temporary.as_raw_fd());
            linkat(CWD, proc_fd, &directory, name, AtFlags::SYMLINK_FOLLOW).map_err(io::Error::from)
        }
        Err(error) => Err(error.into()),
    }
}

fn replace_owned_rule(path: &Path, previous: &str, replacement: &str) -> Result<()> {
    if !validate_rule_contents(path, previous)? {
        return Err(Error::ForeignRule(path.to_owned()));
    }
    fs::remove_file(path)?;
    if let Err(primary) = create_rule_atomically(path, replacement) {
        let rollback = create_rule_atomically(path, previous).map_err(Error::Io);
        return Err(match rollback {
            Ok(()) => Error::Io(primary),
            Err(rollback) => Error::Cleanup(format!(
                "replace {}: {primary}; restore previous rule: {rollback}",
                path.display()
            )),
        });
    }
    Ok(())
}

fn udevadm_best_effort<S: AsRef<std::ffi::OsStr>>(args: &[S]) {
    // Used only after a best-effort driver recycle. Claim installation,
    // reassertion and release all use the checked path below.
    let _ = Command::new("udevadm").args(args).status();
}

fn udevadm_checked<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Result<()> {
    let output = Command::new("udevadm").args(args).output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "udevadm failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
    .into())
}

fn reload_rules_checked() -> Result<()> {
    udevadm_checked(&["control", "--reload"])
}

fn restore_access_checked() -> Result<()> {
    reload_rules_checked()?;
    udevadm_checked(&[
        "trigger",
        "--subsystem-match=hidraw",
        "--subsystem-match=input",
        "--action=change",
    ])?;
    udevadm_checked(&["settle"])
}

/// Re-run the rules over exactly these input nodes, and nothing else.
///
/// Needed because udev properties are applied when a device event happens,
/// not when a rule file appears: a controller that connected before the claim
/// keeps `ID_INPUT_TOUCHPAD=1` until something re-evaluates it, and libinput
/// goes on treating it as a second touchpad on the seat. One `change` per
/// node fixes that.
///
/// Deliberately not the blanket `retrigger()`. That one also re-runs the
/// hidraw rules, and `60-steam-input.rules` re-adds the `uaccess` tag there,
/// which hands back the very ACL the strip just removed — measured, not
/// feared. Input nodes have no such re-tagging rule, so they are safe to
/// refresh and the raw channel is left alone.
fn refresh_input_nodes(nodes: &[Node]) -> Result<()> {
    let mut touched = false;
    for node in nodes {
        if node.kind != NodeKind::Input {
            continue;
        }
        let Some(name) = node.path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        udevadm_checked(&[
            "trigger",
            "--action=change",
            &format!("--sysname-match={name}"),
        ])?;
        touched = true;
    }
    if touched {
        udevadm_checked(&["settle"])?;
    }
    Ok(())
}

fn rollback_error(primary: Error, rollback: Result<()>) -> Error {
    match rollback {
        Ok(()) => primary,
        Err(rollback) => {
            Error::Cleanup(format!("{primary}; claim rollback also failed: {rollback}"))
        }
    }
}

/// Remove validated ownership markers, perform the udev restoration, and put
/// the exact markers back if any part of that transaction fails.
///
/// The files are not just rules: after a crash they are the durable evidence
/// under /run that access may still need restoring. Removing them before a
/// failed udevadm command used to lose that evidence and made the next startup
/// unable to retry. Re-creating only the already validated contents, then
/// reloading them into udev, preserves both the live security boundary and a
/// deterministic recovery path.
fn remove_rules_then_restore<F>(rules: &[(PathBuf, String)], restore: F) -> Result<()>
where
    F: FnOnce() -> Result<()>,
{
    remove_rules_then_restore_inner(rules, restore, || reactivate_claim_rules(rules))
}

fn remove_rules_then_restore_inner<F, R>(
    rules: &[(PathBuf, String)],
    restore: F,
    reactivate_claim: R,
) -> Result<()>
where
    F: FnOnce() -> Result<()>,
    R: FnOnce() -> Result<()>,
{
    let mut removed = Vec::with_capacity(rules.len());
    for (path, text) in rules {
        if let Err(error) = fs::remove_file(path) {
            let rollback = recreate_rule_markers(&removed).and_then(|()| {
                if removed.is_empty() {
                    Ok(())
                } else {
                    reactivate_claim()
                }
            });
            return Err(rule_restore_error(Error::Io(error), rollback));
        }
        removed.push((path.clone(), text.clone()));
    }

    match restore() {
        Ok(()) => Ok(()),
        Err(primary) => {
            let rollback = recreate_rule_markers(&removed).and_then(|()| {
                if removed.is_empty() {
                    Ok(())
                } else {
                    reactivate_claim()
                }
            });
            Err(rule_restore_error(primary, rollback))
        }
    }
}

fn recreate_rule_markers(rules: &[(PathBuf, String)]) -> Result<()> {
    let mut failures = Vec::new();
    for (path, text) in rules {
        match create_rule_atomically(path, text) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match validate_rule_contents(path, text) {
                    Ok(true) => {}
                    Ok(false) => failures.push(format!("{} disappeared", path.display())),
                    Err(error) => failures.push(error.to_string()),
                }
            }
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Error::Io(io::Error::other(format!(
            "could not recreate removed udev ownership markers: {}",
            failures.join("; ")
        ))))
    }
}

/// Put a failed release transaction back into the fully claimed live state.
///
/// Reloading the recreated files is not enough. The failed restoration may
/// already have retriggered some nodes and granted their login ACLs before a
/// later `udevadm settle` failed. Re-evaluate the scoped input nodes under the
/// restored rules, then revoke every live node again so retrying the release
/// cannot leave a controller exposed in the meantime.
fn reactivate_claim_rules(rules: &[(PathBuf, String)]) -> Result<()> {
    let mut nodes = Vec::new();
    for (path, _) in rules {
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| Error::ForeignRule(path.clone()))?;
        let address =
            hooked_address_from_rule_name(name).ok_or_else(|| Error::ForeignRule(path.clone()))?;
        nodes.extend(discover_hooked_for(&address));
    }
    nodes.sort();
    nodes.dedup();

    reactivate_live_claim(&nodes, reload_rules_checked, refresh_input_nodes, |node| {
        strip_live_node(&node.path)
    })
}

fn reactivate_live_claim<R, F, S>(nodes: &[Node], reload: R, refresh: F, mut strip: S) -> Result<()>
where
    R: FnOnce() -> Result<()>,
    F: FnOnce(&[Node]) -> Result<()>,
    S: FnMut(&Node) -> Result<()>,
{
    let mut failures = Vec::new();
    if let Err(error) = reload() {
        failures.push(format!("reload recreated claim rules: {error}"));
    }
    if let Err(error) = refresh(nodes) {
        failures.push(format!("refresh claimed input nodes: {error}"));
    }
    // Revocation is the final safety boundary. Attempt every node even when
    // the rule reload or an earlier node failed, then report the whole result.
    for node in nodes {
        if let Err(error) = strip(node) {
            failures.push(format!("revoke {}: {error}", node.path.display()));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Error::Io(io::Error::other(failures.join("; "))))
    }
}

fn rule_restore_error(primary: Error, rollback: Result<()>) -> Error {
    match rollback {
        Ok(()) => primary,
        Err(rollback) => Error::Cleanup(format!(
            "{primary}; restoring the udev ownership markers also failed: {rollback}"
        )),
    }
}

fn strip_live_node(path: &Path) -> Result<()> {
    let status = Command::new("setfacl")
        .arg("-b")
        .arg(path)
        .status()
        .map_err(|_| Error::MissingTool("setfacl"))?;
    if !status.success() {
        return Err(Error::MissingTool("setfacl"));
    }
    // joydev nodes are world readable, so clearing ACLs alone leaves them open.
    let mode = fs::metadata(path)?.mode() & 0o777;
    if mode & 0o007 != 0 || mode & 0o070 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn read_owned_hooked_rule(
    path: &Path,
    address: &str,
) -> Result<Option<(HookedRuleVersion, String)>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
    {
        return Err(Error::ForeignRule(path.to_owned()));
    }
    let text = fs::read_to_string(path)?;
    let version = classify_hooked_rule_text(&text, address)
        .ok_or_else(|| Error::ForeignRule(path.to_owned()))?;
    Ok(Some((version, text)))
}

/// Remove only the stale native-hook claim for one controller.
///
/// The exact filename and complete generated contents must both match. An
/// address lock prevents crash recovery from taking a live supervisor's
/// reconnect claim.
pub fn clear_stale_hooked_for(uniq: &str) -> Result<bool> {
    if !is_root() {
        return Err(Error::NeedRoot("clearing a stale hooked udev rule"));
    }
    let address = normalize_address(uniq)?;
    let name = hooked_rule_file_name(&address);
    let path = rules_dir().ok_or(Error::NoRulesDir)?.join(&name);
    let _lock = acquire_claim_lock(&path, &address)?;
    let Some((_, text)) = read_owned_hooked_rule(&path, &address)? else {
        return Ok(false);
    };
    remove_rules_then_restore(&[(path, text)], restore_access_checked)?;
    Ok(true)
}

fn hooked_address_from_rule_name(name: &str) -> Option<String> {
    let compact = name
        .strip_prefix(&format!("{RULE_PREFIX}-hooked-"))?
        .strip_suffix(".rules")?;
    address_from_compact(compact)
}

/// Remove all well-formed stale rules owned by the native hooked backend.
///
/// Used by explicit crash recovery when the controller itself is no longer
/// present, so its address cannot be rediscovered from sysfs.
pub fn clear_stale_hooked() -> Result<bool> {
    if !is_root() {
        return Err(Error::NeedRoot("clearing stale hooked udev rules"));
    }
    let mut owned = Vec::new();
    let mut locks = Vec::new();
    let directory = rules_dir().ok_or(Error::NoRulesDir)?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.starts_with(&format!("{RULE_PREFIX}-hooked-")) {
            continue;
        }
        let address =
            hooked_address_from_rule_name(&name).ok_or_else(|| Error::ForeignRule(entry.path()))?;
        locks.push(acquire_claim_lock(&entry.path(), &address)?);
        if let Some((_, text)) = read_owned_hooked_rule(&entry.path(), &address)? {
            owned.push((entry.path(), text));
        }
    }
    let removed = !owned.is_empty();
    if removed {
        remove_rules_then_restore(&owned, restore_access_checked)?;
    }
    Ok(removed)
}

/// An engaged claim.  Dropping it releases, so a panic or an early return
/// cannot leave the controller unusable for the desktop user.
#[derive(Debug)]
pub struct Claim {
    rule_path: PathBuf,
    rule_text: String,
    address: String,
    released: bool,
    _lock: File,
}

impl Claim {
    /// Claim the private UHID transport for one Bluetooth controller. The
    /// generated rule is path-scoped to the project's virtual identity, so
    /// physical USB and the public VHCI device are never affected.
    pub fn engage_hooked_for(uniq: &str) -> Result<Self> {
        enum Setup {
            Adopted,
            Created,
            Migrated(String),
        }

        let address = normalize_address(uniq)?;
        if !is_root() {
            return Err(Error::NeedRoot("claiming the controller"));
        }
        let dir = rules_dir().ok_or(Error::NoRulesDir)?;
        let rule_path = dir.join(hooked_rule_file_name(&address));
        let text = hooked_rule_text(&address);
        let claim_lock = acquire_claim_lock(&rule_path, &address)?;
        let setup = match read_owned_hooked_rule(&rule_path, &address)? {
            None => {
                create_rule_atomically(&rule_path, &text)?;
                Setup::Created
            }
            Some((HookedRuleVersion::Current, _)) => Setup::Adopted,
            Some((HookedRuleVersion::Legacy, legacy)) => {
                replace_owned_rule(&rule_path, &legacy, &text)?;
                Setup::Migrated(legacy)
            }
        };
        if let Err(error) = reload_rules_checked() {
            let rollback = match setup {
                Setup::Adopted => Ok(()),
                Setup::Created => validate_rule_contents(&rule_path, &text).and_then(|owned| {
                    if !owned {
                        return Err(Error::ForeignRule(rule_path.clone()));
                    }
                    fs::remove_file(&rule_path)?;
                    reload_rules_checked()
                }),
                Setup::Migrated(legacy) => replace_owned_rule(&rule_path, &text, &legacy)
                    .and_then(|()| reload_rules_checked()),
            };
            return Err(rule_restore_error(error, rollback));
        }

        let mut claim = Claim {
            rule_path,
            rule_text: text,
            address,
            released: false,
            _lock: claim_lock,
        };

        let nodes = discover_hooked_for(&claim.address);
        // Refresh BEFORE stripping, and the order is the whole trick.
        //
        // The refresh is a udev `change`, and a change re-runs
        // `70-uaccess.rules`, which re-grants the ACL to any node still
        // looking like a joystick. Dropping the `uaccess` tag does not stop
        // it: `73-seat-late.rules` matches the device's *accumulated* TAGS,
        // which keep `uaccess` from the first time the device was ever
        // tagged, so the builtin runs regardless. Measured, after stripping
        // first and finding `user:deck:rw-` back on the gamepad node.
        //
        // So: let the refresh happen and re-grant whatever it wants, then
        // strip. Nothing triggers another event afterwards, and the refresh
        // has by then cleared `ID_INPUT_JOYSTICK`, so even a later event
        // would no longer match the rule that re-grants.
        if let Err(error) = refresh_input_nodes(&nodes) {
            let rollback = claim.try_release();
            return Err(rollback_error(error, rollback));
        }
        for node in &nodes {
            if let Err(error) = strip_live_node(&node.path) {
                let rollback = claim.try_release();
                return Err(rollback_error(error, rollback));
            }
        }
        Ok(claim)
    }

    /// Where the rule was written, for diagnostics.
    pub fn rule_path(&self) -> &Path {
        &self.rule_path
    }

    /// Re-apply the claim to whatever nodes exist now.
    ///
    /// A controller that disconnects and comes back gets brand new nodes. The
    /// rule catches them as they are created, but this closes the gap for
    /// anything the rule cannot reach — and costs nothing when there is
    /// nothing to do.
    pub fn reassert(&self) -> Result<()> {
        let nodes = discover_hooked_for(&self.address);
        refresh_input_nodes(&nodes)?;
        for node in &nodes {
            strip_live_node(&node.path)?;
        }
        Ok(())
    }

    /// Drop the rule and let udev hand the ACLs back.  Idempotent.
    pub fn release(mut self) -> Result<()> {
        self.release_inner()
    }

    /// Try to release while retaining this handle if a transient udev step
    /// fails. A supervisor can retry without reconstructing ownership state.
    pub fn try_release(&mut self) -> Result<()> {
        self.release_inner()
    }

    fn release_inner(&mut self) -> Result<()> {
        if self.released {
            return Ok(());
        }
        let owned = validate_rule_contents(&self.rule_path, &self.rule_text)?
            .then(|| vec![(self.rule_path.clone(), self.rule_text.clone())]);
        // Retriggering is what restores access: the uaccess builtin runs again
        // now that the tag survives, and re-adds the ACL for the live session.
        // Keep this strict on the explicit release path. If one command fails,
        // `Drop` retries because `released` remains false.
        remove_rules_then_restore(owned.as_deref().unwrap_or(&[]), restore_access_checked)?;
        self.released = true;
        Ok(())
    }
}

fn validate_rule_contents(path: &Path, expected: &str) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
    {
        return Err(Error::ForeignRule(path.to_owned()));
    }
    if fs::read_to_string(path)? != expected {
        return Err(Error::ForeignRule(path.to_owned()));
    }
    Ok(true)
}

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = self.release_inner();
    }
}

/// Force every descriptor anyone already holds on this controller to die.
///
/// Revoking access cannot close a descriptor that is already open — Unix
/// permissions are checked at `open()` and never again — so a program that
/// reached the controller before the claim keeps it indefinitely. At boot
/// that program is usually Steam, which starts long before any of this and
/// then shows the user two controllers for the rest of the session.
///
/// Unbinding the generic HID driver destroys the hidraw node outright, and
/// with it every descriptor onto it. Rebinding recreates it, and by then the
/// claim's rule is installed, so it is born private.
///
/// This does **not** disconnect the controller. The Bluetooth link belongs to
/// BlueZ, which owns the uhid device; `hid-generic` merely binds to it.
/// Verified on hardware: `Connected: yes` throughout, no re-pairing, and the
/// controller never powers down — which matters, because a DualSense that is
/// actually disconnected goes dark and has to be woken by hand.
///
/// Best effort by design. If the driver interface is missing or the rebind
/// fails, the caller reports startup failure instead of falling back to a
/// second device backend.
pub fn recycle_hooked_nodes(uniq: &str) -> bool {
    recycle_dirs(hooked_transport_dirs(), uniq)
}

fn recycle_dirs(dirs: Vec<PathBuf>, uniq: &str) -> bool {
    let driver = Path::new(INTERNAL_HID_DRIVER);
    if !driver.is_dir() {
        return false;
    }
    let wanted = uniq.to_ascii_lowercase();
    let mut recycled = false;
    for dir in dirs {
        if read_uniq(&dir).as_deref() != Some(wanted.as_str()) {
            continue;
        }
        let Some(id) = dir.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        // Unbind and bind are separate writes, and a failure between them
        // would leave the controller driverless until it is power cycled —
        // exactly the outcome this exists to avoid. So the bind is attempted
        // unconditionally, even if the unbind reported an error.
        let unbound = fs::write(driver.join("unbind"), id).is_ok();
        let bound = fs::write(driver.join("bind"), id).is_ok();
        recycled |= unbound && bound;
    }
    if recycled {
        // The nodes are brand new; give udev a moment to have finished with
        // them before anything tries to open them.
        udevadm_best_effort(&["settle"]);
    }
    recycled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooked_claim_is_scoped_to_the_private_uhid_transport() {
        let rule = hooked_rule_text("00:11:22:33:44:55");
        assert!(rule
            .contains("DEVPATH==\"/devices/virtual/misc/uhid/0006:4453:3542.*/hidraw/hidraw*\""));
        assert!(rule.contains("IMPORT{parent}=\"HID_UNIQ\""));
        assert!(rule.contains("ENV{HID_UNIQ}==\"00:11:22:33:44:55\""));
        assert!(rule.contains("ATTRS{uniq}==\"00:11:22:33:44:55\""));
        assert!(rule.contains("KERNEL==\"event*|js*|mouse*\""));
        assert!(rule
            .contains("DEVPATH==\"/devices/virtual/misc/uhid/0006:4453:3542.*/input/input*/*\""));
        assert!(!rule.contains("054C:0CE6"));
        assert!(!rule.contains("/sys/bus/usb"));
        assert!(rule.lines().all(|line| !line.trim_start().starts_with('+')));
        assert!(rule.contains("TAG-=\"uaccess\""));
        assert!(rule
            .lines()
            .any(|line| line.trim_start().starts_with("ENV{ID_INPUT}=\"\"")));
    }

    #[test]
    fn interrupted_updates_accept_only_the_exact_previous_claim_spelling() {
        let address = "00:11:22:33:44:55";
        assert_eq!(
            classify_hooked_rule_text(&hooked_rule_text(address), address),
            Some(HookedRuleVersion::Current)
        );
        let legacy = legacy_hooked_rule_text(address);
        assert_eq!(
            classify_hooked_rule_text(&legacy, address),
            Some(HookedRuleVersion::Legacy)
        );
        assert!(legacy.contains("0003:054C:0CE6"));

        let mut changed = legacy;
        changed.push('#');
        assert_eq!(classify_hooked_rule_text(&changed, address), None);
    }

    #[test]
    fn controller_address_comes_from_the_raw_only_hid_parent() {
        let temporary = tempfile::tempdir().unwrap();
        fs::write(
            temporary.path().join("uevent"),
            "HID_NAME=DS5Bridge Internal Transport\nHID_UNIQ=00:11:22:33:44:55\n",
        )
        .unwrap();
        assert_eq!(
            read_uniq(temporary.path()).as_deref(),
            Some("00:11:22:33:44:55")
        );
    }

    #[test]
    fn collect_nodes_includes_every_private_input_character_device() {
        let temporary = tempfile::tempdir().unwrap();
        let hid = temporary.path().join("hid");
        fs::create_dir_all(hid.join("hidraw/hidraw7")).unwrap();
        for name in ["event9", "js2", "mouse4", "power"] {
            fs::create_dir_all(hid.join("input/input3").join(name)).unwrap();
        }

        let nodes = collect_nodes(&hid);
        assert!(nodes.contains(&Node {
            path: PathBuf::from("/dev/hidraw7"),
            kind: NodeKind::Hidraw,
        }));
        for path in ["/dev/input/event9", "/dev/input/js2", "/dev/input/mouse4"] {
            assert!(nodes.contains(&Node {
                path: PathBuf::from(path),
                kind: NodeKind::Input,
            }));
        }
        assert_eq!(nodes.len(), 4, "non-device input children stay excluded");
    }

    #[test]
    fn failed_access_restore_recreates_exact_retry_markers() {
        use std::cell::Cell;

        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("first.rules");
        let second = temporary.path().join("second.rules");
        fs::write(&first, "first\n").unwrap();
        fs::write(&second, "second\n").unwrap();
        let rules = vec![
            (first.clone(), "first\n".to_string()),
            (second.clone(), "second\n".to_string()),
        ];
        let reactivated = Cell::new(false);

        let error = remove_rules_then_restore_inner(
            &rules,
            || Err(Error::Io(io::Error::other("injected udev failure"))),
            || {
                reactivated.set(true);
                Ok(())
            },
        )
        .unwrap_err();

        assert!(error.to_string().contains("injected udev failure"));
        assert!(reactivated.get(), "restored claim rules must be reloaded");
        assert_eq!(fs::read_to_string(first).unwrap(), "first\n");
        assert_eq!(fs::read_to_string(second).unwrap(), "second\n");
    }

    #[test]
    fn failed_claim_reactivation_is_reported_without_losing_markers() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("claim.rules");
        fs::write(&path, "claim\n").unwrap();

        let error = remove_rules_then_restore_inner(
            &[(path.clone(), "claim\n".to_string())],
            || Err(Error::Io(io::Error::other("restore failed"))),
            || Err(Error::Io(io::Error::other("claim reload failed"))),
        )
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("restore failed"));
        assert!(message.contains("claim reload failed"));
        assert_eq!(fs::read_to_string(path).unwrap(), "claim\n");
    }

    #[test]
    fn failed_cleanup_rollback_is_classified_for_the_supervisor() {
        let error = rollback_error(
            Error::Io(io::Error::other("claim setup failed")),
            Err(Error::Io(io::Error::other("claim rollback failed"))),
        );
        assert!(error.is_cleanup_failure());
    }

    #[test]
    fn successful_access_restore_consumes_retry_markers() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("claim.rules");
        fs::write(&path, "claim\n").unwrap();

        remove_rules_then_restore(&[(path.clone(), "claim\n".to_string())], || Ok(())).unwrap();

        assert!(!path.exists());
    }

    #[test]
    fn failed_reactivation_still_revokes_every_live_node() {
        use std::cell::RefCell;

        let nodes = vec![
            Node {
                path: PathBuf::from("/dev/hidraw1"),
                kind: NodeKind::Hidraw,
            },
            Node {
                path: PathBuf::from("/dev/input/event2"),
                kind: NodeKind::Input,
            },
        ];
        let stripped = RefCell::new(Vec::new());

        let error = reactivate_live_claim(
            &nodes,
            || Err(Error::Io(io::Error::other("reload failed"))),
            |_| Err(Error::Io(io::Error::other("refresh failed"))),
            |node| {
                stripped.borrow_mut().push(node.path.clone());
                if node.path == Path::new("/dev/hidraw1") {
                    Err(Error::Io(io::Error::other("strip failed")))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();

        assert_eq!(
            *stripped.borrow(),
            vec![nodes[0].path.clone(), nodes[1].path.clone()]
        );
        let message = error.to_string();
        assert!(message.contains("reload failed"));
        assert!(message.contains("refresh failed"));
        assert!(message.contains("strip failed"));
    }

    #[test]
    fn hooked_claim_name_is_address_scoped() {
        assert_eq!(
            hooked_rule_file_name("00:11:22:33:44:55"),
            "72-ds5bridge-claim-hooked-001122334455.rules"
        );
    }

    #[test]
    fn only_exact_controller_addresses_are_accepted() {
        assert_eq!(RULE_DIRS, ["/run/udev/rules.d"]);
        assert_eq!(
            normalize_address("00:11:22:33:44:55").unwrap(),
            "00:11:22:33:44:55"
        );
        assert!(matches!(
            normalize_address("../../etc/passwd"),
            Err(Error::InvalidAddress(_))
        ));
    }

    #[test]
    fn a_live_address_lock_prevents_claim_takeover() {
        let temporary = tempfile::tempdir().unwrap();
        let rule = temporary
            .path()
            .join(hooked_rule_file_name("00:11:22:33:44:55"));
        let first = acquire_claim_lock_inner(&rule, "00:11:22:33:44:55", false).unwrap();
        assert!(matches!(
            acquire_claim_lock_inner(&rule, "00:11:22:33:44:55", false),
            Err(Error::ActiveClaim(address)) if address == "00:11:22:33:44:55"
        ));
        drop(first);
        acquire_claim_lock_inner(&rule, "00:11:22:33:44:55", false).unwrap();
    }

    #[test]
    fn hooked_rollback_names_round_trip_only_exact_addresses() {
        let name = hooked_rule_file_name("00:11:22:33:44:55");
        assert_eq!(
            hooked_address_from_rule_name(&name).as_deref(),
            Some("00:11:22:33:44:55")
        );
        assert!(hooked_address_from_rule_name("72-ds5bridge-claim.rules").is_none());
        assert!(
            hooked_address_from_rule_name("72-ds5bridge-claim-hooked-7c66ef4c62.rules").is_none()
        );
        assert!(
            hooked_address_from_rule_name("72-ds5bridge-claim-hooked-7c66ef4c62zz.rules").is_none()
        );
    }

    #[test]
    fn hooked_claim_rule_is_accepted_by_udev_when_available() {
        let path = std::env::temp_dir().join(format!(
            "72-ds5bridge-hooked-rule-test-{}.rules",
            std::process::id()
        ));
        fs::write(&path, hooked_rule_text("00:11:22:33:44:55")).unwrap();
        let output = Command::new("udevadm")
            .args(["verify", "--no-summary", "--no-style"])
            .arg(&path)
            .output();
        let _ = fs::remove_file(&path);

        let Ok(output) = output else {
            return;
        };
        assert!(
            output.status.success(),
            "udevadm rejected generated rule: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
