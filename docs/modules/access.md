# Module: access

Take the Bluetooth DualSense away from unprivileged programs so the bridge is
the only reader, and hand it back cleanly when the bridge stops.

Status: implemented as `crates/ds5-access`, verified on hardware.

## Why this is needed

Once the bridge publishes a virtual wired controller, the real Bluetooth one
must become invisible; otherwise Steam sees two controllers and the user gets
duplicated input. Hiding it also guarantees nobody else writes output reports
onto the same channel while the bridge is driving it.

## How access is granted, and therefore how it is taken

`60-steam-input.rules` and `70-uaccess.rules` tag the controller with
`uaccess`. `73-seat-late.rules` is what turns the tag into an ACL:

```
TAG=="uaccess", ENV{MAJOR}!="", RUN{builtin}+="uaccess"
```

Two properties of that mechanism drive the whole design:

* **Rule order is load-bearing.** Rule 73 evaluates the tag and queues the
  action there and then. A rule that drops the tag any later runs after the
  decision is already made and changes nothing. The claim rule is therefore
  `72-ds5bridge-claim.rules`: after the taggers, before the actor.
* **The builtin only grants.** With the tag gone it simply does not run, so it
  never revokes an ACL that already exists. Engaging must therefore strip live
  nodes directly. Releasing does not: dropping the rule and retriggering makes
  the builtin run again and re-add the ACL.

Both were established by measurement. A rule numbered 99 was written first and
had no effect, which is what revealed the ordering requirement.

## Interface

```rust
pub fn survey() -> Survey;              // inspect, no privileges, no changes
pub fn discover() -> Vec<Node>;         // current Bluetooth DualSense nodes
pub fn clear_stale() -> Result<bool>;   // remove a rule left by a crashed run
pub struct Claim;                       // engage(), release(), Drop releases
pub fn readable_by(path, uid) -> bool;  // verification, not assumption
```

`Claim::engage_for` scopes the rule to the selected controller address, writes
it, then strips every node that already exists. `Claim::reassert` applies the
same claim to fresh nodes after reconnect. `Claim::release` removes the rule and
retriggers. `Drop` calls the same release path, so an early return or a panic
cannot strand the user.

## Node discovery

BlueZ publishes Bluetooth HID through uhid, so the devices appear under
`/sys/devices/virtual/misc/uhid/0005:054C:0CE6.*`. The `0005` prefix is
`BUS_BLUETOOTH`; a cabled controller reports `0003` and is never matched, so
plugging one in still works normally while the bridge is running.

Each HID device contributes:

* one `hidraw` node, the protocol channel the bridge needs;
* several `input` nodes (`eventN`, `jsN`), which are what games read.

Nothing is hardcoded: the node numbers change on every reconnect, and multiple
controllers are handled by enumerating all matching directories.

## Portability

The module refuses to act when it cannot act safely.

| How the desktop user gets access | Handling |
|---|---|
| login ACL (systemd/elogind) | supported; revoking affects only this controller |
| membership of a device group such as `input` | supported by tightening only this controller's node modes; group membership is unchanged and the affected group is reported |
| world readable node | supported; the mode bit is cleared alongside the ACL |
| already root-only | nothing to do |

`js` nodes are world readable on this system, so clearing ACLs alone leaves them
open. The mode is checked and tightened as well, which was found by testing
rather than by reading the rules.

## Failure behaviour

| Failure | Behaviour |
|---|---|
| clean release | rule removed, retrigger, access restored without touching the controller |
| panic or early return | `Drop` releases |
| process killed, `Drop` skipped | `clear_stale()` at next start removes the rule and retriggers |
| worst case | the rule lives in `/run`, a tmpfs, so a reboot clears it |

`/etc/udev/rules.d` is used only if `/run/udev/rules.d` cannot be created, which
should not happen on a systemd system. Preferring `/run` is what makes the
module leave nothing behind for an OS update to inherit.

## Disconnect and reconnect contract

The claim belongs to the user's requested bridge lifetime, not to one set of
device nodes. When a connected controller disappears, the active virtual device
is destroyed but the address-scoped rule stays installed. This matters because
the reconnect creates new input and hidraw nodes and Steam opens hotplugged
devices immediately; releasing the rule during the gap lets Steam keep a real
Bluetooth descriptor even after permissions are revoked again.

The daemon waits passively for udev to report the controller's return and then
reasserts the existing claim before creating a fresh virtual session. It does
not issue a BlueZ `Connect` request. In normal paired mode the DualSense must be
turned on by the user and initiates its own connection; search mode is used for
pairing, not for ordinary reconnect.

An explicit bridge stop is different: it destroys the virtual device, releases
the standing claim and suppresses automatic attachment until the next explicit
start. Daemon exit also releases the claim. System suspend powers off the
Bluetooth controller, so resume follows the same passive-return path only after
the user turns the controller on.

## Verification

`engage` does not assume it worked. After stripping, every node is re-checked
and the claim reports whether each one is actually hidden; if any is still
reachable the caller is told to release rather than continue into a state where
two programs drive the controller.

## Hotplug closure

The standing rule covers nodes born after disconnect; the supervisor's
`reassert` closes the remaining live-node race before it republishes a virtual
controller. This is verified per node rather than inferred from the rule reload.
