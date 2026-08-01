# Architecture

[简体中文](ARCHITECTURE.zh-CN.md)

DS5Bridge turns one Bluetooth DualSense into one native-looking USB composite
DualSense on Linux. Production has one backend and no fallback:

```text
Bluetooth DualSense
  -> BlueZ + ds5-uhid-hook
  -> hidden hooked HID entry (wired reports and feature access)
  -> ds5bridged NativeSession
  -> ds5bridge_vhci + ConfigFS + FunctionFS HID + UAC1
  -> one Sony 054c:0ce6 USB parent
       -> hid-playstation
       -> snd-usb-audio + Sony UCM
       -> WirePlumber keeps Linux convenience routes out of the USB Container
```

The hooked UHID device is an internal Bluetooth entry point. Games and desktop
audio clients must see only the native USB composite device.

Sony UCM splits the physical four-channel PCM into Linux-only speaker/headphone
convenience nodes plus the four-channel haptic node. A project-scoped
WirePlumber rule preserves all of those Linux routes while withholding USB
Container ancestry from the non-haptic convenience node. Windows compatibility
APIs therefore see the same single four-channel render surface they see for a
native USB DualSense instead of choosing between two endpoints in arbitrary
registry order.

## Repository boundary

The main repository owns:

- the Bluetooth hook and report translation;
- controller claims and reconnect policy;
- FunctionFS HID control/input/output;
- ConfigFS composite construction;
- Opus, haptics, speaker and microphone transport;
- the daemon, control protocol, Decky plugin and normal Linux package;
- the project-scoped WirePlumber compatibility rule;
- module selection, verification, download and local-build orchestration.

The separate `ds5bridge-kernel` repository owns the small module set, source
release builders, exact-kernel qualification matrix and optional signing
workflows. It may publish versioned prebuilt artifacts for reviewed kernels.
Main-repository packages do not embed `.ko` files; after installation they
download a verified exact match or build the same source for the currently
running kernel in the documented container environment.

## Kernel boundary

`ds5bridge_vhci` provides the project-owned virtual high-speed host/device
transport and UDC. `ds5bridge_gadget` supplies the project UAC function needed
by the composite topology. Bluetooth policy, USB descriptors, Feature reports,
Opus and all controller logic remain in userspace.

The modules are never boot-critical. An exact `uname -r`, vermagic and artifact
contract match is mandatory. A missing or incompatible module makes startup
fail with a useful error; it never selects an older userspace output backend.

## Native session startup

Startup is ordered so no partial Sony device becomes visible:

1. Discover exactly one hooked Bluetooth DualSense.
2. Install an address-scoped volatile udev claim and recycle only its hooked
   HID children, leaving the Bluetooth link connected.
3. Acquire the native ownership lock and recover only objects carrying the
   exact project marker.
4. Read and validate all required controller Feature reports. Hardware and
   firmware data are cached unchanged; only the exposed pairing MAC is derived
   to avoid identity collision.
5. Create the ConfigFS composite, open FunctionFS HID endpoints and bind the
   project UDC while its `connect_ready` gate remains closed.
6. Wait for the internal gadget-side ALSA PCM and start every mandatory audio,
   codec and controller-output worker.
7. Open `connect_ready`. Only this final step exposes Sony `054c:0ce6` to the
   host.

Any failure before step 7 tears down what was created. A first failed start also
returns the hooked controller claim. A failed reconnect retains its pre-existing
standing claim so Steam cannot open new hidden nodes before the next retry.

## Data paths

### Input

The hook exposes exact 64-byte wired-format input reports. The Bluetooth reader
and kernel each use a four-entry, drop-oldest queue so paired bursts keep their
order without allowing backpressure to grow into unbounded latency. There is no
fixed polling loop in userspace. Fixed 250/500 Hz modes repeat the newest state;
realtime forwards each fresh state once and NAKs empty host polls. Bluetooth
reading remains event-driven and is never limited to the fixed cadence.

### Output and adaptive triggers

FunctionFS control and interrupt OUT both accept native wired output reports.
They enter one transmitter, which owns the Bluetooth sequence number, persistent
set-state block, microphone handshake and audio packet counter. Interactive
state wins once eligible; stale audio is dropped rather than delaying controls.
Endpoint data I/O uses FunctionFS native AIO. A bounded wait cancels and reaps
the exact queued USB request; endpoint `poll()` is not treated as a transfer
completion signal because FunctionFS does not implement that operation.

### Speaker and HD haptics

Host USB playback reaches the gadget-side four-channel ALSA capture stream as
S16LE at 48 kHz: front left/right are ordinary audio and rear left/right are
the two haptic actuators. The engine converts 512 host frames into one Opus
frame plus one 64-byte haptics block; pairs travel in report `0x39`.

### Microphone

The hook forwards private `0x31` microphone Opus frames over an address-scoped
Unix datagram socket. The engine decodes them to mono PCM, duplicates them into
the native two-channel UAC capture plane and writes the gadget-side ALSA
playback stream with a bounded low-latency buffer.

### USB audio controls

The internal ALSA mixer mirrors UAC mute and volume requests. Mute is applied at
the PCM boundary. Reported dB values are not multiplied into PCM because a real
DualSense receives those controls in firmware; guessing a second software gain
attenuates both audio and haptics. DS5Bridge's optional per-channel calibration
is separate, defaults to exact unity and is explicit in the UI.

Audible output and HD haptics are independent gates. Classic rumble, HD haptics
and adaptive triggers also have independent signed intensity adjustments.
Rumble and recognised trigger force are applied at send time to a copy of the
newest host state; HD haptics uses a separate actuator-channel PCM gain.
Neutral `0%` leaves each game-owned path untouched. Controller speaker
hardware gain remains a separate send-time override.

## Ownership and shutdown

`Supervisor` owns the reconnect-safe controller claim. `NativeSession` owns the
gadget, FunctionFS endpoints, ALSA backend and workers. Blocking start/stop work
never runs under the phase lock.

An unexpected controller or mandatory-worker failure disconnects and destroys
the USB composite but retains the standing claim for an active reconnect. An
explicit stop destroys the composite first, then releases the claim. Runtime
objects live under ConfigFS or `/run`; no permanent SteamOS device or audio
configuration is written.

The only persistent application state is the user's global tuning file at
`/var/lib/ds5bridge/settings.json`. It is private, versioned and replaced
atomically; it contains preferences, never claimed nodes or kernel/session
state. Both front ends operate on the same daemon settings. Input and Audio
page defaults are restored by one scope-aware daemon request, so a front end
cannot leave a page half reset or overwrite settings owned by another page.
The Kernel Modules page resets its separately persisted load policy through the
same versioned control protocol.

Optional idle disconnect observes only meaningful controls (buttons, sticks,
triggers and active touch contacts), not sensor or sequence noise. On expiry the
daemon asks BlueZ to disconnect the exact active controller. It never suspends
the machine or forces a Bluetooth reconnect; the standing claim lets a normal
PS-button reconnect attach again.

If teardown cannot prove that the project USB and ALSA objects disappeared,
the Supervisor reports `blocked` and suspends automatic attachment. An explicit
retry first runs ownership-checked stale recovery; it never creates a second
composite on top of an uncertain first one.

## Threads and latency priorities

Independent owners prevent audio work from delaying controls:

| Worker | Owns |
|---|---|
| Bluetooth input | controller read handle and newest-state publication |
| FunctionFS input | USB interrupt IN endpoint |
| FunctionFS control | EP0 Feature/Get/Set handling |
| FunctionFS output | USB interrupt OUT endpoint |
| ALSA capture/playback/control | internal UAC PCM and mixer |
| audio engine | Opus encoder/decoder and channel calibration |
| transmitter | the only controller writer and all Bluetooth output state |

Priority is: USB control/input latency, adaptive triggers and state output,
haptics, speaker, then microphone. Every blocking operation has a bounded
shutdown wait, but incoming Bluetooth reports are forwarded at their actual
arrival rate rather than polled at an invented USB cadence.

## Process and privilege boundaries

`ds5bridged` is the long-lived root service that owns the hook, runtime USB
topology and kernel lifecycle. The Decky backend is also a root plugin because
Decky Loader starts entries with the reviewed `root` flag without dropping
privileges, but it is only a control/bootstrap client. Decky update and removal
both stop the plugin process, so persistent service ownership must never depend
on that process staying alive.

Decky Loader executes the root `main.py` by file location and makes only the
plugin's `py_modules` directory importable. DS5Bridge's Python bootstrap and
purge code therefore form the private `ds5bridge_backend` package there. The
Decky frontend is a Steam-native vertical page stack: Overview does not capture
B, each subpage returns with `Focusable.onCancelButton`, every interactive row
is a full-width CommonUI target, and dropdowns/sliders keep left/right
adjustment semantics. The desktop shell keeps its wider HTML layout. Both
shells share the same core status, protocol, validation and bridge hook; only
their navigation and control presentation differ.

The desktop Tauri shell is unprivileged. Both front ends use the same
newline-delimited, versioned Unix-socket protocol. The daemon performs every
authorization, ownership and state check; a UI button is not a trust boundary.

The panel exposes only fixed status, install, daemon-start and setup-completion
verbs. It accepts no shell fragments or arbitrary paths. Install writes an
immutable version under `/var/lib/ds5bridge/versions`, verifies the exact
manifest, atomically publishes owned integration and starts only the management
daemon. It does not restart Bluetooth, refresh WirePlumber or load modules.

The bootstrap records the current boot ID plus the active BlueZ and WirePlumber
systemd invocation IDs in schema-validated
`/var/lib/ds5bridge/integration-activation.json`, and publishes the separately
validated `/var/lib/ds5bridge/integration-readiness.json` as pending. After the daemon has
loaded and qualified the kernel bundle, setup completion restarts the current
SteamOS user's WirePlumber service and then Bluetooth. Setup is active only when
both current invocation IDs differ from the recorded installation baseline and
readiness has been confirmed, or when both are active in a later boot. Both the
explicit bridge entry point and the automatic attach loop enforce this gate, so
a userspace update cannot bridge through a Bluetooth process that still carries
the previous hook. They also compare the fixed systemd, Bluetooth and
WirePlumber files with the current immutable version, so missing or changed
integration fails closed and Overview can direct the user to repair. Thus
reloads and reboots recover real state without trusting an in-memory UI flag.
Bootstrap and every daemon kernel
lifecycle transaction also share `/var/lib/ds5bridge/.bootstrap.lock`.
Userspace update and service refresh therefore fail before stopping the daemon
while a build, load, stop or delete transaction is active; long work cannot be
cut off midway. Decky Loader uses the same backend uninstall hook while
replacing a plugin version, so the hook publishes an independent delayed cleanup
job rather than mutating host state synchronously. The replacement plugin
cancels the job from `_main`; the job also refuses to proceed if the plugin
directory has returned. Only a true removal survives the grace period, after
which the job uses fixed protocol methods and the installed immutable tree to
remove owned modules, integration and schema-validated state. The explicit
**Delete modules** transaction remains narrower: it removes manager-owned
modules and their build state while retaining userspace integration and normal
settings. Loader alone removes the plugin directory.

## Kernel acquisition and rollback

The embedded consumer contract pins the release repository, accepted schemas,
metadata-signature policy, optional public keys, bundle name, descriptor
revision, module ABIs, load order and minimum product stage.

```text
request bridge
  -> classify distribution and the complete running kernel
  -> fetch and verify the stable index under the configured metadata policy
  -> select exact architecture + complete uname -r
  -> verify manifest, hashes, ELF metadata, dependencies and optional signatures
  -> otherwise resolve a current-kernel local build from the source plan
       SteamOS: reuse or download the prebuilt builder and fetch exact Valve headers
       other Linux: currently return local_build_steamos_only
  -> podman load the builder, build twice offline and validate the same contract
  -> persist pending attempt
  -> load in fixed order and run health checks
       success: record current ownership and last-known-good
       failure: unload, quarantine exact manifest, keep bridge unavailable
```

The cache and lifecycle records live below `/var/lib/ds5bridge/kernel`.
Unknown state schemas fail closed. A pending attempt left across boot
quarantines that exact manifest rather than retrying a potentially crashing
bundle forever. Stable index entries are append-only by full architecture and
kernel release; revocation is expressed by a newer index. Project metadata
signatures default to disabled, while strict deployments can require the
retained Minisign trust chain. Hash, ABI, Stage, vermagic and ownership checks
do not become optional with metadata signing disabled.

SteamOS is the only currently enabled local-build provider. Debian/Ubuntu, RPM
and Arch still share read-only host probing and userspace package contracts,
but the capability layer returns `local_build_steamos_only`. Future providers
plug into `platform::Provider`, `HeadersSource` / `ResolvedHeadersInput`, source
plan builder selection by `provider + architecture`, and the common
`BuildExecutor`; they may not duplicate or bypass ABI, ELF, vermagic,
reproducibility or Stage validation.

## Required validation

Promotion requires all of the following:

- workspace tests, clippy, release build and UI verification;
- exact-target-kernel qualification with HID, four-channel OUT, two-channel IN
  and teardown under load;
- repeated host start/stop with no accumulating HID, ALSA, UCM, PipeWire or KDE
  objects;
- native Feature reports and hardware information visible through
  `hid-playstation`;
- game/Proton direct DualSense compatibility without project-specific patches;
- human checks for input latency, adaptive triggers, haptics, speaker, headset
  routing and microphone quality/latency.
