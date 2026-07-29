# Module: control

The one API both front ends speak. A Unix domain socket carrying
newline-delimited JSON.

Status: implemented as `crates/ds5-control`, verified on hardware with two
concurrent clients.

## Why one socket and not two APIs

The Decky plugin and the desktop application need identical functionality. If
each had its own path into the daemon, the two would drift and every feature
would be implemented twice. Instead there is a single socket protocol; the
desktop application connects to it directly, and Decky's Python backend forwards
bytes without interpreting them.

That forwarding is the entire Decky backend. It adds no logic, so there is
nothing in it that can disagree with the desktop side.

## Transport

`/run/ds5bridge/control.sock`, `SOCK_STREAM`, mode `0600`, owned by the active
desktop-session uid. If no unambiguous desktop session can be found, it remains
root-owned instead of widening access.

The system service creates the root-owned parent as mode `0755` even though the
daemon runs with `UMask=0077`. This keeps the socket pathname traversable by the
selected desktop uid without widening the socket itself; the directory is
preserved on service stop so systemd cannot erase evidence from a failed
ownership-aware teardown.

`/run` because the daemon already writes its udev rule there and neither should
survive a reboot. Orderly shutdown removes the socket; a kill may leave a stale
name, which the next bind validates and removes. Clients still prove liveness by
connecting rather than treating pathname existence as a running daemon.

## Message shape

One JSON object per line, in both directions. Newline-delimited rather than
length-prefixed because it stays debuggable with `socat` and the messages are
small; the hot path never touches this socket, so the parsing cost is irrelevant.

### Requests

```json
{"id": 1, "method": "status"}
{"id": 2, "method": "subscribe", "params": {"hz": 10}}
{"id": 3, "method": "bridge.start"}
{"id": 4, "method": "bridge.stop"}
{"id": 5, "method": "audio.set", "params": {"output_route": "auto", "haptics": true, "mic": false, "microphone_source": "auto"}}
{"id": 6, "method": "input.poll", "params": {"mode": "realtime"}}
{"id": 7, "method": "audio.buffer", "params": {"len": 96}}
{"id": 8, "method": "audio.pace", "params": {"interval_us": 21333}}
{"id": 9, "method": "audio.trim", "params": {"haptics_left_mb": 0}}
{"id": 10, "method": "audio.haptics_gain", "params": {"percent": 125}}
{"id": 11, "method": "controller.tuning", "params": {"speaker_hardware_gain": 0, "trigger_feedback_reduction": 0}}
{"id": 12, "method": "controller.idle_disconnect", "params": {"minutes": 0}}
{"id": 13, "method": "system.load_policy", "params": {"policy": "controller"}}
{"id": 14, "method": "system.refresh"}
{"id": 15, "method": "system.install"}
{"id": 16, "method": "system.load"}
{"id": 17, "method": "system.unload"}
```

### Responses and events

```json
{"id": 1, "result": { ...status... }}
{"event": "telemetry", "data": { ...snapshot... }}
{"id": 3, "error": {"code": "no_controller", "message": "..."}}
```

A response always carries the `id` it answers. Events never do, so a client can
tell them apart without tracking state.

## Subscription rather than polling

A client subscribes once and the daemon pushes telemetry at the requested rate,
capped server-side. Polling would mean a request per sample per client and a
round trip of latency in a number that is already a snapshot.

The cap matters: a client asking for 1000 Hz gets the cap, not 1000 Hz, and is
told so. Nothing a front end does may turn into load on the daemon.

## Status is not telemetry

`status` answers "what is the bridge doing and what should the user do about
it" and changes rarely. Telemetry answers "what are the numbers right now" and
changes constantly. Keeping them separate means the UI can render its structure
from `status` and only re-render numbers from the stream.

Status distinguishes states that need different actions from the user:

| State | Meaning |
|---|---|
| `no_controller` | nothing paired or connected |
| `available` | controller present, bridge not running |
| `bridged` | virtual device published, translation running |
| `blocked` | cannot proceed safely, with the exact reason |

Status also carries the effective input delivery mode and its accepted choices,
plus every runtime controller and audio setting with the daemon-accepted bounds.
`input.poll` accepts only `250`, `500` or `realtime`; an invalid value or failed
kernel write leaves the previous setting unchanged. Output and microphone
routes, independent haptics, haptics gain, controller hardware gain, trigger
feedback reduction, idle disconnect, buffer, report pace and five calibration
trims all apply to an active session without USB re-enumeration.

Idle disconnect asks the normal BlueZ command client (`bluetoothctl`) to
disconnect only the active controller's exact Bluetooth address. It is an
optional runtime dependency: when unavailable or unsuccessful the daemon
reports the failure and leaves host power state and every other Bluetooth
device untouched.

The values are global daemon settings, not front-end preferences. They are
persisted atomically in `/var/lib/ds5bridge/settings.json` with mode `0600`, so
Decky and the desktop application read and change the same state and a daemon
restart restores it. An unsupported or malformed file is preserved and rejected
rather than partially applied.

The system status includes the last verified signed-release classification,
stable-index checkpoint, exact release tag/manifest hash when present, the
selected and last-known-good cache provenance, and the retained lifecycle job
result. `system.refresh` always reprobes the host. It fetches signed release
metadata only when the embedded contract contains a production public key;
with the current empty key list it performs no network request and reports that
remote installation is disabled. `system.install` accepts no URL, tag, asset
name or path from the client. It can install only the exact in-memory verified
snapshot for the complete running kernel, rechecks the durable index checkpoint
before final selection and returns `release_key_not_configured` while production
trust is absent.

`blocked` covers any condition where guessing would be unsafe: ambiguous
controller selection, an access policy the bridge will not override, a foreign
owned object, or cleanup that could not prove the previous USB/audio objects
were removed. The UI shows the daemon's exact reason instead of offering a
switch that silently fails.

## Concurrency

Multiple clients are allowed and expected: the Decky panel and the desktop
application may both be open. Each has its own subscription rate. Commands are
serialised by the daemon; the last writer wins and every client sees the result
through the next status message, so the two front ends cannot disagree about
what state the bridge is in.

## Authentication

None beyond filesystem permissions. Anything that can open the socket is already
running as a user the system trusts with the controller. Adding a token would
protect nothing and would have to be shared with both front ends.

## Versioning

Every response carries a protocol version. A front end that sees a version it
does not understand says so plainly rather than rendering a broken panel; this
matters because the Decky plugin and the daemon are packaged separately and can
be updated independently.

Protocol version 10 adds signed-release status plus serialized release refresh
and exact prebuilt-install jobs. Version 9 added selected/LKG candidate
provenance, lifecycle job state and serialized module load/unload methods. It
retains the version 5
definition of `realtime` as fresh-report delivery rather than a claimed 1000 Hz
radio rate and the version 6 controller/audio tuning surface. This is an
intentional compatibility break: an older UI reports the mismatch instead of
silently omitting controls or presenting stale state.

## Decisions the implementation closed

**Who owns the socket.** Neither `wheel` nor a new group: the socket is mode
`0600` owned by the *uid* of the desktop session, found from `SUDO_UID` or from
`/run/user/<uid>`. A dedicated group would have to be created at install time,
which is exactly the kind of persistent change the access design avoids, and
`wheel` is broader than the one account that actually sits at the machine. If no
session is found the socket stays root-only, which is the right failure: a
socket open to more people than expected is worse than one that needs `sudo`.

**Raw buckets or only percentiles.** Both. The interval histogram is fourteen
integers — thirteen edges plus the unbounded top bucket — which is nothing at
10 Hz, and it turned out to be the only way to see
that this link delivers in bursts — percentiles alone make a bimodal
distribution look like a broken one.

**What window the telemetry describes.** A fixed one-second sliding window, not
"since the last event I sent". The first implementation differenced against the
previous event, which tied the averaging window to the subscription rate: a
30 Hz client averaged over 33 ms, its rate swung between 300 and 700 Hz, and its
link quality could never be decided because the window was shorter than the
minimum needed to judge one. Asking more often made the numbers worse, which is
backwards. Now every client sees the same second of history however often it
asks, and asking more often only makes the picture smoother.

## Shutdown

`SIGINT`, `SIGTERM` and `SIGHUP` are handled, and the handler is installed
*before* anything is claimed. This is not tidiness. `systemctl stop` sends
`SIGTERM`, whose default action terminates a process without running a single
destructor, and an early build did exactly that: it left the udev rule in place
and the user's controller invisible to every unprivileged program on the
machine, with nothing on screen to explain why. Measured shutdown from signal to
released controller is under 300 ms.

The same flag the signal handler sets is the flag both pumps read, so nothing
has to notice the signal and relay it — one fewer place for a shutdown to get
stuck. Each pump waits on its descriptor in bounded slices rather than blocking
indefinitely, which is what makes joining them safe even from a controller that
has gone completely silent.
