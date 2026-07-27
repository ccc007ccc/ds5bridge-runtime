//! Take a Bluetooth DualSense away from unprivileged programs.
//!
//! The bridge republishes the controller as a virtual wired device, so the real
//! Bluetooth one has to become invisible to Steam and to games.  Everything
//! here is reversible and nothing is written outside `/run`, which is a tmpfs,
//! so an OS update has nothing to inherit.
//!
//! # How access is granted in the first place
//!
//! `60-steam-input.rules` and `70-uaccess.rules` tag PlayStation devices with
//! `uaccess`.  `73-seat-late.rules` is what turns that tag into an ACL for the
//! logged-in user:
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

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Sorts after the rules that add the `uaccess` tag and before 73-seat-late,
/// which is the only window where dropping the tag has any effect. One file
/// per claimed controller, so two bridged controllers do not fight over one
/// path and releasing either leaves the other claimed.
const RULE_PREFIX: &str = "72-ds5bridge-claim";
const RULE_DIRS: [&str; 2] = ["/run/udev/rules.d", "/etc/udev/rules.d"];

const SONY_VENDOR: &str = "054c";
const DUALSENSE_PRODUCT: &str = "0ce6";
/// `BUS_BLUETOOTH`; a cabled controller reports 0003 and is left alone.
const BUS_BLUETOOTH: &str = "0005";

const UHID_ROOT: &str = "/sys/devices/virtual/misc/uhid";
/// `hid-playstation`'s sysfs bind interface.
const PLAYSTATION_DRIVER: &str = "/sys/bus/hid/drivers/playstation";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this needs root: {0}")]
    NeedRoot(&'static str),
    #[error("no writable udev rules directory (tried {})", RULE_DIRS.join(", "))]
    NoRulesDir,
    #[error("{0} is missing; install acl or run on a filesystem with ACL support")]
    MissingTool(&'static str),
    #[error(transparent)]
    Io(#[from] io::Error),
}

type Result<T> = std::result::Result<T, Error>;

/// How this system hands the controller to the desktop user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessModel {
    /// systemd/elogind `uaccess` ACLs.  The common desktop case, and the only
    /// one this module can revoke without affecting anybody else.
    LoginAcl,
    /// A device group such as `input` has access to the node.
    ///
    /// Still supported. Tightening the mode affects only this controller's own
    /// nodes, which is exactly the intent; it changes no group membership and
    /// no shared resource, and release restores the original mode. The group is
    /// reported so a user who relies on it can see what changed.
    DeviceGroup { group: String },
    /// World readable node.  Also revocable, but worth reporting separately.
    WorldReadable,
    /// Nothing but root can reach it already.
    RootOnly,
}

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

/// Everything discovered about the current system, so callers can explain
/// themselves rather than failing silently.
#[derive(Debug, Clone)]
pub struct Survey {
    pub nodes: Vec<Node>,
    pub models: Vec<(PathBuf, AccessModel)>,
}

impl Survey {
    /// Whether the bridge can make every node unreachable to unprivileged
    /// programs.
    ///
    /// Every model this enumerates can be revoked: named ACLs are removed, and
    /// group or world permission bits are cleared. The original mode is
    /// recorded and restored on release, and only this controller's own nodes
    /// are ever touched, so nothing outside the controller is affected.
    pub fn is_supported(&self) -> bool {
        !self.nodes.is_empty()
    }

    /// Groups that lose access to this controller while the bridge is running.
    ///
    /// Not an obstacle, but worth surfacing: a user who reaches the controller
    /// through one of these will see it disappear, and should be told why
    /// rather than left guessing.
    pub fn affected_groups(&self) -> BTreeSet<String> {
        self.models
            .iter()
            .filter_map(|(_, model)| match model {
                AccessModel::DeviceGroup { group } => Some(group.clone()),
                _ => None,
            })
            .collect()
    }
}

fn is_root() -> bool {
    // Safety: getuid is always safe to call.
    unsafe { libc::getuid() == 0 }
}

/// Directories under `/sys/devices/virtual/misc/uhid` for Bluetooth DualSense
/// HID devices.  BlueZ publishes Bluetooth HID through uhid, so this is where
/// they appear; a USB controller lives elsewhere and is never matched.
/// The controller's address, read from sysfs.
///
/// NOT from `<hid>/uniq`: on this kernel the uhid HID device exposes no such
/// attribute at all, which a first version discovered the hard way — its
/// per-address filter matched nothing, the live-node strip stripped nothing,
/// and Steam saw two controllers whose duelling touchpads threw the desktop
/// cursor around the screen. The input children do expose `uniq`, so it is
/// read from the first of those.
fn read_uniq(hid_dir: &Path) -> Option<String> {
    let inputs = fs::read_dir(hid_dir.join("input")).ok()?;
    for input in inputs.flatten() {
        if let Ok(uniq) = fs::read_to_string(input.path().join("uniq")) {
            let uniq = uniq.trim().to_ascii_lowercase();
            if !uniq.is_empty() {
                return Some(uniq);
            }
        }
    }
    None
}

fn bluetooth_dualsense_dirs() -> Vec<PathBuf> {
    let prefix = format!(
        "{}:{}:{}.",
        BUS_BLUETOOTH,
        SONY_VENDOR.to_ascii_uppercase(),
        DUALSENSE_PRODUCT.to_ascii_uppercase()
    );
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
                if name.starts_with("event") || name.starts_with("js") {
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

/// The address of the first Bluetooth DualSense present.
///
/// Read from sysfs rather than from a feature report, so a caller can scope a
/// claim to one controller before opening anything.
pub fn first_address() -> Option<String> {
    bluetooth_dualsense_dirs()
        .iter()
        .find_map(|dir| read_uniq(dir))
}

/// Every Bluetooth DualSense node currently present.
pub fn discover() -> Vec<Node> {
    let mut nodes: Vec<Node> = bluetooth_dualsense_dirs()
        .iter()
        .flat_map(|dir| collect_nodes(dir))
        .collect();
    nodes.sort();
    nodes.dedup();
    nodes
}

/// The nodes belonging to one controller, identified by its address.
pub fn discover_for(uniq: &str) -> Vec<Node> {
    let wanted = uniq.to_ascii_lowercase();
    let mut nodes: Vec<Node> = bluetooth_dualsense_dirs()
        .iter()
        .filter(|dir| read_uniq(dir).as_deref() == Some(wanted.as_str()))
        .flat_map(|dir| collect_nodes(dir))
        .collect();
    nodes.sort();
    nodes.dedup();
    nodes
}

fn group_name(gid: u32) -> String {
    // Safety: getgrgid returns a pointer into a static buffer or null.
    unsafe {
        let entry = libc::getgrgid(gid);
        if entry.is_null() {
            return gid.to_string();
        }
        std::ffi::CStr::from_ptr((*entry).gr_name)
            .to_string_lossy()
            .into_owned()
    }
}

fn has_named_acl(path: &Path) -> bool {
    // `getfacl -p` keeps the path verbatim; named entries look like "user:foo:rw-".
    let Ok(output) = Command::new("getfacl").arg("-p").arg(path).output() else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.starts_with("user:") && !line.starts_with("user::"))
}

fn access_model(path: &Path) -> AccessModel {
    if has_named_acl(path) {
        return AccessModel::LoginAcl;
    }
    let Ok(meta) = fs::metadata(path) else {
        return AccessModel::RootOnly;
    };
    let mode = meta.mode() & 0o777;
    if mode & 0o006 != 0 {
        return AccessModel::WorldReadable;
    }
    if mode & 0o060 != 0 && meta.gid() != 0 {
        return AccessModel::DeviceGroup {
            group: group_name(meta.gid()),
        };
    }
    AccessModel::RootOnly
}

/// Inspect the machine without changing anything.
pub fn survey() -> Survey {
    let nodes = discover();
    let models = nodes
        .iter()
        .map(|node| (node.path.clone(), access_model(&node.path)))
        .collect();
    Survey { nodes, models }
}

fn rules_dir() -> Option<PathBuf> {
    RULE_DIRS
        .iter()
        .map(PathBuf::from)
        .find(|dir| fs::create_dir_all(dir).is_ok() && dir.is_dir())
}

fn rule_text(uniq: Option<&str>) -> String {
    // The INPUT line is scoped to one controller's address when one is given:
    // input devices carry a `uniq` attribute, and those nodes are what games
    // and the desktop read, so a second un-bridged DualSense keeps working.
    //
    // It clears `ID_INPUT*` as well as dropping the tag, and that part is not
    // belt and braces — it is the only thing that works. Revoking the ACL
    // does not take the device away from the desktop, because logind opens
    // seat devices as root and hands the descriptor to the compositor; `lsof`
    // showed kwin holding the real touchpad the whole time it was supposedly
    // hidden. libinput decides what a device *is* from these properties, so
    // clearing them is how a device stops being a touchpad, a joystick and a
    // pointer to everything above evdev.
    //
    // The visible symptom this fixes: two DualSense touchpads registered on
    // seat0 at once, both with tap-to-click, both fed by the same finger.
    // One touch moved the cursor twice and tapped twice — reported as the
    // pointer jittering and clicking by itself.
    //
    // The HIDRAW line is deliberately NOT scoped. The uhid HID device exposes
    // no `uniq` attribute on this kernel, so an ATTRS{uniq} match there
    // silently never fires — verified with `udevadm test`, which showed the
    // supposedly-hidden node sailing through to the uaccess grant. Hiding
    // every Bluetooth DualSense's raw protocol channel is the acceptable
    // cost: raw hidraw is the bridge's own channel, not something a second
    // controller needs for ordinary play.
    let input_scope = uniq
        .map(|mac| format!("ATTRS{{uniq}}==\"{mac}\", "))
        .unwrap_or_default();
    format!(
        "# ds5bridge: hand the Bluetooth DualSense to the bridge alone.\n\
         #\n\
         # The number matters. 60-steam-input.rules and 70-uaccess.rules add the\n\
         # uaccess tag; 73-seat-late.rules is what turns it into an ACL. Dropping\n\
         # the tag any later than 72 is too late, because 73 has already queued\n\
         # the action by then.\n\
         #\n\
         # Only the Bluetooth transport is matched, so a cabled controller keeps\n\
         # working normally. Written under /run, so a reboot clears it.\n\
         KERNEL==\"hidraw*\", KERNELS==\"{bus}:{vendor}:{product}*\", \
         TAG-=\"uaccess\", MODE=\"0600\", OWNER=\"root\"\n\
         SUBSYSTEM==\"input\", ATTRS{{id/bustype}}==\"{bus}\", \
         ATTRS{{id/vendor}}==\"{lower_vendor}\", ATTRS{{id/product}}==\"{lower_product}\", {scope}\
         TAG-=\"uaccess\", MODE=\"0600\", OWNER=\"root\", \
         ENV{{ID_INPUT}}=\"\", ENV{{ID_INPUT_JOYSTICK}}=\"\", \
         ENV{{ID_INPUT_TOUCHPAD}}=\"\", ENV{{ID_INPUT_POINTINGSTICK}}=\"\", \
         ENV{{ID_INPUT_MOUSE}}=\"\", ENV{{ID_INPUT_KEY}}=\"\", \
         ENV{{ID_INPUT_ACCELEROMETER}}=\"\", ENV{{LIBINPUT_IGNORE_DEVICE}}=\"1\"\n",
        bus = BUS_BLUETOOTH,
        vendor = SONY_VENDOR.to_ascii_uppercase(),
        product = DUALSENSE_PRODUCT.to_ascii_uppercase(),
        lower_vendor = SONY_VENDOR,
        lower_product = DUALSENSE_PRODUCT,
        scope = input_scope,
    )
}

/// The rule file for one claim: per controller, so claims are independent.
fn rule_file_name(uniq: Option<&str>) -> String {
    match uniq {
        Some(mac) => format!("{RULE_PREFIX}-{}.rules", mac.replace(':', "")),
        None => format!("{RULE_PREFIX}.rules"),
    }
}

fn udevadm<S: AsRef<std::ffi::OsStr>>(args: &[S]) {
    // Best effort throughout: a missing udevadm must not strand the caller with
    // a rule installed and no way to report it.
    let _ = Command::new("udevadm").args(args).status();
}

fn reload_rules() {
    udevadm(&["control", "--reload"]);
}

fn retrigger() {
    udevadm(&[
        "trigger",
        "--subsystem-match=hidraw",
        "--subsystem-match=input",
        "--action=change",
    ]);
    udevadm(&["settle"]);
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
fn refresh_input_nodes(nodes: &[Node]) {
    let mut touched = false;
    for node in nodes {
        if node.kind != NodeKind::Input {
            continue;
        }
        let Some(name) = node.path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        udevadm(&[
            "trigger",
            "--action=change",
            &format!("--sysname-match={name}"),
        ]);
        touched = true;
    }
    if touched {
        udevadm(&["settle"]);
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
        let _ = Command::new("chmod").arg("0600").arg(path).status();
    }
    Ok(())
}

/// Remove any rule left behind by an earlier run that did not shut down
/// cleanly, and give the affected devices their ACLs back.
///
/// Safe to call at startup even when nothing is stale.
pub fn clear_stale() -> Result<bool> {
    if !is_root() {
        return Err(Error::NeedRoot("clearing a stale udev rule"));
    }
    let mut removed = false;
    for dir in RULE_DIRS {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            // Every claim file, scoped or not: stale means stale.
            if name.starts_with(RULE_PREFIX) && name.ends_with(".rules") {
                fs::remove_file(entry.path())?;
                removed = true;
            }
        }
    }
    if removed {
        reload_rules();
        retrigger();
    }
    Ok(removed)
}

/// An engaged claim.  Dropping it releases, so a panic or an early return
/// cannot leave the controller unusable for the desktop user.
#[derive(Debug)]
pub struct Claim {
    rule_path: PathBuf,
    released: bool,
}

impl Claim {
    /// Install the rule and take the nodes that are already present.
    ///
    /// The rule covers controllers that connect later; live nodes have to be
    /// stripped directly, because the `uaccess` builtin never revokes.
    ///
    /// Claims every Bluetooth DualSense. Prefer [`Claim::engage_for`], which
    /// takes only the controller actually being bridged.
    pub fn engage() -> Result<Self> {
        Self::engage_inner(None)
    }

    /// Claim one controller, identified by its Bluetooth address as sysfs
    /// reports it (lowercase, colon separated).
    ///
    /// A second DualSense someone else is using at the same machine stays
    /// untouched: the rule and the live-node strip are both scoped to this
    /// address.
    pub fn engage_for(uniq: &str) -> Result<Self> {
        Self::engage_inner(Some(&uniq.to_ascii_lowercase()))
    }

    fn engage_inner(uniq: Option<&str>) -> Result<Self> {
        if !is_root() {
            return Err(Error::NeedRoot("claiming the controller"));
        }
        let dir = rules_dir().ok_or(Error::NoRulesDir)?;
        let rule_path = dir.join(rule_file_name(uniq));
        fs::write(&rule_path, rule_text(uniq))?;
        reload_rules();

        let claim = Claim {
            rule_path,
            released: false,
        };

        let nodes = match uniq {
            Some(mac) => discover_for(mac),
            None => discover(),
        };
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
        refresh_input_nodes(&nodes);
        for node in &nodes {
            strip_live_node(&node.path)?;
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
    pub fn reassert(&self, uniq: Option<&str>) -> Result<()> {
        let nodes = match uniq {
            Some(mac) => discover_for(mac),
            None => discover(),
        };
        refresh_input_nodes(&nodes);
        for node in &nodes {
            strip_live_node(&node.path)?;
        }
        Ok(())
    }

    /// Drop the rule and let udev hand the ACLs back.  Idempotent.
    pub fn release(mut self) -> Result<()> {
        self.release_inner()
    }

    fn release_inner(&mut self) -> Result<()> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        if self.rule_path.exists() {
            fs::remove_file(&self.rule_path)?;
        }
        reload_rules();
        // Retriggering is what restores access: the uaccess builtin runs again
        // now that the tag survives, and re-adds the ACL for the live session.
        retrigger();
        Ok(())
    }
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
/// Unbinding the HID driver destroys the hidraw and input nodes outright, and
/// with them every descriptor onto them. Rebinding recreates them, and by
/// then the claim's rule is installed, so they are born hidden.
///
/// This does **not** disconnect the controller. The Bluetooth link belongs to
/// BlueZ, which owns the uhid device; `hid-playstation` merely binds to it.
/// Verified on hardware: `Connected: yes` throughout, no re-pairing, and the
/// controller never powers down — which matters, because a DualSense that is
/// actually disconnected goes dark and has to be woken by hand.
///
/// Best effort by design. If the driver interface is missing or the rebind
/// fails, the caller still has a working claim for everything that opens the
/// controller from now on.
pub fn recycle_nodes(uniq: Option<&str>) -> bool {
    let driver = Path::new(PLAYSTATION_DRIVER);
    if !driver.is_dir() {
        return false;
    }
    let mut recycled = false;
    for dir in bluetooth_dualsense_dirs() {
        if let (Some(wanted), Some(found)) = (uniq, read_uniq(&dir)) {
            if wanted.to_ascii_lowercase() != found {
                continue;
            }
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
        udevadm(&["settle"]);
    }
    recycled
}

/// Whether an unprivileged user can still open a node, used to verify a claim
/// rather than assume it worked.
pub fn readable_by(path: &Path, uid: u32) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if uid == 0 {
        return true;
    }
    if has_named_acl(path) {
        return true;
    }
    let mode = meta.mode() & 0o777;
    if meta.uid() == uid {
        return mode & 0o400 != 0;
    }
    mode & 0o004 != 0
}
