# Product specification

[简体中文](SPEC.zh-CN.md)

## Outcome

After a DualSense connects over Bluetooth and DS5Bridge starts, Linux and
applications must interact with it through the same normal interfaces used by
a cabled DualSense:

- one USB parent with Sony VID/PID `054c:0ce6`;
- `hid-playstation` for input, touchpad, gyro, battery, LEDs, rumble and
  adaptive triggers;
- `snd-usb-audio` and the installed Sony UCM profile for speaker, headset,
  haptics and microphone;
- raw HID Feature and output reports for software that talks directly to a
  DualSense.

Applications must not need a DS5Bridge-specific patch or compatibility layer.

## Required host identity

The production device exposes the measured wired DualSense composite identity,
HID report descriptor and UAC1 topology. Required controller Feature reports
are read from the connected hardware before USB enumeration. Firmware version,
calibration and other hardware information pass through unchanged. The pairing
MAC alone is deterministically derived so the real Bluetooth entry and exposed
USB identity cannot collide.

The Sony identity path is fail-closed. It opens only after the descriptor-bound
authorization, Feature cache, FunctionFS endpoints and mandatory audio/output
pipeline all succeed.

## Controller selection

Version 1 supports exactly one hooked Bluetooth DualSense per daemon instance.
Zero controllers reports `no_controller`; more than one reports `blocked` and
does not guess which controller to claim. Physical USB controllers are never
eligible as bridge input.

## HID contract

- Input report: wired ID `0x01`, 64 bytes.
- Output report: wired ID `0x02`, 48 bytes.
- Required Feature reports include calibration `0x05`, pairing `0x09` and
  firmware `0x20`; every Feature declared by the native descriptor is cached
  when supported.
- Bluetooth input is forwarded at its real arrival rate through bounded,
  drop-oldest queues. Paired reports retain order; malformed or partial reports
  never enter the queue.
- The virtual high-speed HID IN endpoint advertises a 1 ms ceiling. Runtime
  modes are fixed 250 Hz, fixed 500 Hz and realtime fresh-report delivery,
  defaulting to realtime and changing without USB re-enumeration. HID OUT
  retains the native 4 ms descriptor.
- EP0 and interrupt OUT both forward valid native output reports through the
  single controller writer.

## Audio and haptics contract

| Direction | USB plane | Controller plane |
|---|---|---|
| playback | 4-channel S16LE, 48 kHz, FL/FR/RL/RR | Opus speaker plus two-channel 3 kHz haptics in `0x39` |
| capture | 2-channel S16LE, 48 kHz | private Bluetooth microphone Opus frames decoded from the hook side channel |

The default built-in speaker/headphone and microphone choices follow controller
jack state. Runtime controls may force the built-in speaker, headset output,
built-in microphone array or headset microphone, or disable either direction.
Audible output and HD haptics are independent. UCM creates the normal
speaker/headphone/haptic and microphone/headset routes from the shared USB
parent.

Linux-only non-haptic speaker/headphone convenience routes remain available to
desktop clients but must not be registered as additional render interfaces in
the emulated controller's Windows USB Container. The four-channel haptic route
is the sole Container-associated render endpoint. This policy must match only
the DS5Bridge VHCI card and leave physical USB controllers untouched.

Audio and controller output are mandatory. Failure to open either internal PCM,
the ALSA control worker, codec engine, microphone receiver or transmitter tears
down the complete USB parent. There is no input-only or synthetic-audio mode.

## Gain contract

- Native UAC mute is honoured.
- Native UAC volume is observed but is not applied as a second PCM multiplier
  until the exact USB-control-to-Bluetooth-field mapping is qualified.
- Bridge calibration has independent speaker L/R, haptics L/R and microphone
  trims.
- Every trim defaults to `0 mB` (`0 dB`, exact `1.0x`). Unity must leave samples
  bit-exact; non-unity processing saturates rather than wrapping.
- Classic rumble, HD haptics and adaptive-trigger intensity are three independent
  signed adjustments from `-100%` to `+100%`. Each defaults to neutral `0%`,
  which preserves the game-owned value; left weakens and right strengthens.
- Classic rumble scales only the two rumble bytes, HD haptics scales only the
  rear actuator PCM channels, and adaptive-trigger intensity scales only the
  documented force fields of recognised official effects. Unknown trigger
  effects remain byte-exact.
- Controller speaker hardware gain defaults to automatic `0` and modifies only
  its controller field at send time.

## Scheduling contract

Latency priority is:

1. Bluetooth input to USB interrupt IN and USB control handling;
2. adaptive triggers, classic rumble, LEDs and other state output;
3. haptic audio;
4. speaker audio;
5. microphone capture.

Input must never wait for Opus, ALSA or controller output. One transmitter owns
all Bluetooth writes. Byte-identical state repeats are discarded, but every
real USB state change is sent immediately and in order; a later report must not
replace an unsent adaptive-trigger or rumble operation. Audio pairs that have
missed their time are dropped; interactive state is never queued behind stale
sound.

Default controller audio cadence is `21,333 us` per two-frame `0x39` report and
the default controller buffer byte is `96`. Both remain runtime-tunable for
hardware qualification. Latency-sensitive buffers must be bounded and may
accept only a finite producer catch-up burst. Any unbounded handoff is a
release-blocking risk until measured or replaced.

Every tuning control applies to the active session and persists across daemon
restarts. Changing it must not re-enumerate the USB parent or discard unrelated
host output state.

## Lifecycle contract

- Claims and gadget objects are volatile under `/run` and ConfigFS.
- Claim installation precedes hooked HID-node recycling; Bluetooth itself is
  not disconnected and the controller is not powered off.
- Unexpected disconnect tears down USB while retaining the address-scoped
  claim for the controller's active reconnect.
- Explicit stop tears down USB first and then returns the hooked controller.
- A teardown failure reports `blocked` and disables automatic retry until exact
  ownership-checked stale recovery succeeds.
- A foreign or ambiguous ConfigFS, FunctionFS, udev or ownership object is not
  adopted or deleted.
- Missing, mismatched or unhealthy kernel modules produce a direct error. No
  older output backend is selected.
- Idle disconnect is optional and disabled by default. It ignores sensor noise,
  disconnects only the exact active Bluetooth controller and never suspends the
  host or initiates a reconnect.
- `/var/lib/ds5bridge/settings.json` is the only persistent runtime preference
  file. It is versioned, private and atomically replaced; malformed settings are
  rejected as a whole.
- Settings schema 2 stores the three signed feedback adjustments separately.
  Schema 1 haptics gain migrates only to HD haptics, trigger reduction migrates
  to a negative adaptive-trigger adjustment, and classic rumble remains zero.
- Restoring defaults is page-scoped and daemon-owned. Input and Audio each use
  one control request that restores every setting displayed on that page while
  preserving other pages; Kernel Modules restores only the kernel load policy.

## SteamOS and Linux packaging

Decky and ordinary Linux packages are built from this repository. Kernel
modules come from the separate `ds5bridge-kernel` exact-target release workflow
or are built from the same source for the complete running kernel. Local source
plans bind reviewed builders per architecture rather than pre-registering
kernel versions. Every accepted bundle requires an exact kernel release,
architecture, contract, SHA-256, ABI, dependency, ELF, full-vermagic and product
Stage match; project metadata signatures follow the explicit optional policy
and default to disabled. Local `.ko` output is unsigned, and a host that
enforces trusted module signatures blocks loading rather than weakening its
policy. Failure leaves the system unchanged except for recoverable
project-owned runtime state. deb, RPM and Arch package structure and lifecycle
logic are verified in CI; that package-level evidence does not by itself
qualify another distribution as supported.

## Acceptance criteria

The product is not complete until all are true on SteamOS hardware:

- repeated start/stop and reconnect create exactly one controller USB parent
  and one user-visible controller sound card, with no accumulating KDE entries;
- buttons, sticks, touchpad and gyro have no perceptible bridge delay;
- adaptive triggers and both rumble paths work in unmodified games;
- both haptic channels, controller speaker and stereo headset output work;
- microphone quality and latency are close enough to a cabled controller for
  normal capture;
- direct-access Proton/community software detects the device without a
  DS5Bridge-specific modification;
- kernel mismatch, daemon crash and partial startup recover without making
  SteamOS unbootable or leaving unrelated devices changed.
