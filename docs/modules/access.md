# Module: access

`ds5-access` prevents Steam, games and the compositor from consuming the
hooked Bluetooth entry while DS5Bridge exposes the native USB parent.

## Scope

The production claim matches one controller address below BlueZ's UHID tree:

```text
/sys/devices/virtual/misc/uhid/0003:054C:0CE6.*
```

`0003` alone is not sufficient because a cabled controller also reports USB.
Every rule additionally requires UHID ancestry and the selected address. A
physical USB controller and the native virtual host tree cannot match.

## Why a rule and live-node stripping are both required

Steam and logind rules add `uaccess`; `73-seat-late.rules` turns that tag into a
desktop-user ACL. The project rule is numbered 72 so it can remove the tag
before that action is selected. The uaccess builtin only grants permissions and
does not revoke an ACL already present, so engaging also strips each live node
directly.

The compositor may already receive seat devices through a root descriptor. For
input nodes the rule therefore clears `ID_INPUT*` and sets
`LIBINPUT_IGNORE_DEVICE=1`, preventing the hidden touchpad/joystick from
remaining active in KDE.

## Claim lifecycle

`Claim::engage_hooked_for(address)`:

1. validates the normalized Bluetooth address;
2. takes a nonblocking per-address process lock;
3. atomically writes a new rule, or adopts an exact orphaned rule only after
   proving that no live process holds its lock;
4. reloads udev and refreshes only matching hooked input nodes;
5. removes ACLs and tightens modes on the current hidraw/input nodes.

`reassert` applies the same operation to nodes recreated during reconnect.
`try_release` removes the exact rule, reloads udev, retriggers the nodes and
restores desktop access. If release fails, the handle retains ownership so the
transaction can be retried.

## Existing descriptors

Permission changes cannot revoke a descriptor Steam opened earlier. After the
claim is installed, DS5Bridge unbinds and rebinds `hid-playstation` only for the
hooked UHID device. This destroys its child nodes and every old descriptor while
leaving BlueZ's Bluetooth connection and controller power state intact. The
replacement nodes are born under the active claim.

## Reconnect

The Supervisor holds the address-scoped claim across an unexpected controller
disconnect. The controller must initiate its normal paired reconnect; the
daemon does not issue active BlueZ connect requests. When new nodes appear, the
claim is reasserted before a new native USB session is built. Explicit stop is
the only normal path that releases the standing claim and suspends auto-attach.

## Safety

- Rules exist only under `/run`; no persistent SteamOS rule is installed.
- Atomic creation and full-content validation prevent adopting a partial or
  foreign rule.
- The per-address lock prevents a second daemon from treating a standing
  reconnect claim as stale; the kernel releases that lock automatically when
  its owner exits or is killed.
- Symlinks, unexpected ownership/modes and ambiguous names fail closed.
- Stale cleanup removes only exact project-generated rules.

## Failure behaviour

Early errors roll a newly created claim back. Panic/normal drop retries release.
SIGKILL can leave volatile state, which the next root-owned recovery validates
and removes. A failed reconnect build retains an already-standing claim for the
next retry; a failed first build returns the controller to the desktop.
