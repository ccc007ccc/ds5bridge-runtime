# ds5bridge delivery roadmap

## Product outcome

A paired DualSense connects to Linux over Bluetooth and is republished through
the normal Linux USB stack as one wired DualSense-compatible parent. Existing
games, Proton layers and community tools must consume it through the same HID,
ALSA and USB-facing interfaces they use for a physical `054c:0ce6` controller.
The bridge must carry buttons, sticks, touchpad, motion sensors, battery, LEDs,
rumble, adaptive triggers, both haptic actuator channels, speaker/headset audio
and microphone audio.

The project does not patch games, Proton or one compatibility plugin at a time.
It also does not make SteamOS mutable by installing host headers, compilers or
DKMS. Kernel work is built in a pinned container and loaded after boot as a
non-critical backend.

## Non-negotiable lifecycle rules

* One physical Bluetooth controller maps to one virtual USB parent. Reconnects
  must not accumulate HID nodes, ALSA cards, PipeWire objects or KDE entries.
* Native Sony identity is exposed only after controller-specific feature reports
  and every userspace worker needed during driver probe are ready.
* A Bluetooth disconnect closes the virtual connection gate and removes the
  virtual parent before releasing controller ownership.
* A normal paired DualSense initiates its own Bluetooth connection when the user
  turns it on. The computer must not pretend it can actively reconnect it;
  search mode is pairing-only.
* Suspend powers off the Bluetooth controller. Resume waits for the user to turn
  it on, then creates a fresh bridge session. Host suspend is never an automatic
  developer test or a health-check side effect.
* Every shutdown path is bounded and idempotent. A failed native backend falls
  back to the existing userspace device instead of leaving the controller
  inaccessible.
* Kernel modules are never forced into a mismatched kernel, initramfs or
  boot-critical service. No `--force-vermagic`, forced unload or automatic
  compile during login is permitted.

## Repository boundary

| Repository | Owns | Publishes |
|---|---|---|
| `ds5bridge-kernel` | virtual HCD/UDC source, target locks, pinned builder, kernel qualification tools and stage documents | signed exact-`uname -r` module artifacts, signed stable/candidate index and signed local-build source bundles |
| `ds5bridge` | Bluetooth/Opus bridge, USB gadget composition, Decky plugin, Linux packages, module manager, public keys and ABI consumer contract | Decky and Linux packages without `.ko` files |

Decky and normal Linux packages use the same kernel backend. Installation first
tries the signed exact-kernel artifact from `ds5bridge-kernel`; if none exists,
the UI can offer an explicit build using that repository's signed source bundle
and fixed Podman environment. The main package never embeds a matrix of kernel
objects.

The interface between repositories is a signed manifest plus a small versioned
control ABI. Cross-repository commits are not assumed to be atomic. The main
repository raises its minimum implementation stage only after the corresponding
kernel artifact is qualified and published stable.

## Current qualification baseline

The userspace bridge already has the measured Bluetooth audio path, wired-format
HID hook and controller-specific feature-report conversion. The native USB
baseline records both physical hardware revisions, exact USB/HID descriptors,
feature lengths and Linux child devices.

Kernel Stages 0 through 6 are committed. The Stage 7 candidate is module version
`0.8.0`, ABI `1`; it adds process-death recovery, active composite unbind,
HCD/UDC reprobe and suspend/resume transport recovery. Its fixed 60-second,
10-cycle full-duplex run passed 23,040,000 playback bytes, 11,520,000 capture
bytes and 63,000 reports in each HID direction with bounded URBs. This remains a
generic non-Sony UAC2 fixture until the Stage 8 identity gate.

Current repository state:

| Item | Status | Rollback point |
|---|---|---|
| close Kernel Stage 7 | complete | main repository `076110f` |
| split `ds5bridge-kernel` and reproduce module bytes | complete | kernel repository `d0a2402` |
| remove kernel build ownership from the main repository | complete in the current change | restore from `076110f` |
| consumer verifier and failed-attempt state core | in progress | remote trust remains disabled until a production key exists |
| native Sony/UAC1 composite and end-to-end bridge | pending | Stage 8 |

## Execution order

### 1. Close Kernel Stage 7

* make whole-system suspend require a second explicit confirmation argument;
* record that suspend qualification does not prove Bluetooth reconnection;
* run formatting, static checks, unit tests and a clean reproducible container
  build without touching the current desktop, audio graph or Bluetooth link;
* commit the complete Stage 7 candidate as one rollback point.

Acceptance: the dirty tree contains no unexplained files, every non-disruptive
check passes, and no project module, ConfigFS fixture, test process or test audio
device remains loaded.

### 2. Split the kernel repository

* create `ds5bridge-kernel` from the accepted Stage 7 tree;
* move the kernel source, builder, target locks, stage documents and all
  exact-kernel qualification scripts together;
* give it a repository-local HID qualification helper so builds never depend on
  a moving `ds5bridge` checkout;
* reproduce the module and compare its bytes and manifest to the pre-split
  Stage 7 artifact;
* only after that comparison, remove kernel-owned files and kernel CI from the
  main repository.

Acceptance: both repositories build independently; the kernel repository owns
every `.ko` workflow; the main repository owns no module source or target matrix.

### 3. Implement the module-consumer contract

* add the versioned contract file, signed-index parser and embedded public key;
* resolve artifacts by architecture and complete `uname -r` only;
* verify manifest signature, hashes, module name, ABI, stage and `vermagic`
  before `finit_module`;
* persist pending-attempt, last-known-good and quarantine state outside the
  immutable OS;
* keep download, local build and load as separate state-machine operations;
* test corrupt downloads, unknown keys, wrong kernels, incompatible ABI,
  interrupted install, failed health check and simulated failed boot attempt.

Acceptance: no invalid artifact reaches `finit_module`; one failed pending
artifact is not retried automatically on the next boot; userspace fallback
remains available throughout.

### 4. Build the native composite fixture

* replace the generic fixture with the measured single-configuration USB 2.0
  high-speed topology: UAC1 control, four-channel adaptive ISO OUT, two-channel
  asynchronous ISO IN and bidirectional 64-byte HID;
* reproduce the exact 289-byte native HID report descriptor and USB strings;
* preload controller-derived feature reports `0x05`, `0x09`, `0x20` and service
  all declared feature requests before opening `connect_ready`;
* keep a non-Sony test identity until descriptor, control-transfer and cleanup
  traces match the physical baseline; enable `054c:0ce6` only at that gate;
* verify that hardware revision, firmware, calibration and MAC-related fields
  come from the connected controller rather than constants.

Acceptance: `hid-playstation` probes without timeout or synthetic hardware
data, one USB parent creates the same child-device classes as native USB, and a
failed probe removes all of them.

### 5. Join Bluetooth to virtual USB

* feed Bluetooth input report `0x31` into native USB input report `0x01` while
  preserving touch, gyro, accelerometer, battery and headset state;
* translate virtual USB output report `0x02` into the single-writer Bluetooth
  state path for LEDs, rumble and adaptive triggers;
* connect the four-channel gadget playback stream to the existing Opus sender,
  preserving the two haptic channels and speaker/headset routing;
* connect decoded controller microphone frames to the two-channel USB capture
  stream with the native clock and packet sizes;
* enforce the order: claim physical device, prime features and workers, bind
  composite, open gate; reverse it on every failure and disconnect.

Acceptance: with the physical USB controller absent, raw HID, ALSA and existing
compatibility clients can drive every required feature through the Bluetooth
controller without code changes.

### 6. Qualify audio presentation and lifecycle

* verify one ALSA card per connected bridge and the native card/PCM names;
* let the normal `snd-usb-audio` and installed Sony UCM rules create the expected
  haptic/speaker/headset playback choices and microphone source;
* ensure the old synthetic PipeWire graph is disabled while native USB audio is
  active, so KDE and PipeWire never retain duplicate devices;
* exercise daemon crash, controller power-off, repeated reconnect, headset
  insertion/removal and audio-service restart;
* measure continuous four-channel output plus microphone input and HID under
  Bluetooth load, including Opus latency, drops, URB depth and audible stalls.

Acceptance: ten reconnect cycles return to the same object count, no stale KDE
or PipeWire entries remain, and a 60-second simultaneous haptics, speaker,
microphone and HID run has no unexplained gap.

### 7. Package and release

* build Decky and normal Linux packages in the main repository without `.ko`;
* implement candidate/stable kernel indexes, protected signing and revocation in
  `ds5bridge-kernel`;
* add target discovery that proposes reviewed lock changes but cannot publish;
* add exact-kernel QEMU and dedicated SteamOS qualification before promotion;
* support cached prebuilt install and explicit same-container local build.

Acceptance: a SteamOS kernel update selects only an exact qualified artifact or
cleanly falls back; a bad/corrupt/revoked artifact cannot create a boot loop.

### 8. Compatibility matrix and final review

Test native Linux HID/ALSA clients, Steam Input on and off, representative native
Linux games, Proton games and existing DualSense compatibility projects without
patching any of them. Compare their device discovery and feature calls against a
physical USB controller.

After implementation and targeted stage acceptance are complete, perform one
whole-program code review. The review focuses on ownership, races, privilege
boundaries, artifact verification and especially audio-card registration,
unregistration and abnormal-exit cleanup. A global review is not repeated after
every stage.

## Human-required gates

Work proceeds without disturbing the active machine until a test genuinely
needs physical input. The user is required for controller power-on after a
disconnect/suspend, headset insertion, listening and microphone checks, and
game-specific confirmation. Whole-system suspend, reboot and display-power tests
always require contemporaneous confirmation; they are never inferred from this
roadmap.
