# Architecture

[简体中文](ARCHITECTURE.zh-CN.md)

DS5Bridge Runtime is one privileged Linux process plus one independent BlueZ
preload library. It is intentionally not a complete end-user application.

```text
bluetoothd
  +-- libds5bridge_bluez_hook.so
        +-- creates a private raw-only UHID transport
        +-- rewrites Bluetooth reports to the runtime's wired framing
        +-- sends microphone Opus frames to <runtime-dir>/mic-*.sock

ds5bridge-runtime
  +-- claims exactly one hooked controller
  +-- reads/writes its hidraw node
  +-- creates one ConfigFS composite and FunctionFS HID transport
  +-- bridges speaker/haptics/microphone through ALSA and Opus
  +-- exposes <runtime-dir>/control.sock
  +-- persists <state-dir>/settings.json
```

## Repository Boundary

This repository owns the reusable runtime only:

| Crate | Responsibility |
| --- | --- |
| `ds5bridge-core` | Pure protocol, USB descriptor, telemetry and diagnostic primitives |
| `ds5bridge-linux-io` | hidraw, FunctionFS, controller access and single-writer transport |
| `ds5bridge-audio` | ALSA, Opus, fixed buffers and audio/haptics processing |
| `ds5bridge-runtime` | Native session, supervisor, persistence and control socket |
| `ds5bridge-bluez-hook` | Fail-open hook living inside the BlueZ process |

Downstream repositories own all system-specific product work: module delivery,
service supervision, permissions, persistent udev/WirePlumber policy, UI,
updates and uninstall behavior.

## Session Startup

The ordered startup prevents a half-created USB controller from becoming
visible:

1. Discover exactly one private DS5Bridge transport below the UHID sysfs tree.
2. Create an address-scoped volatile claim so only the runtime can open hidraw.
3. Acquire an ownership lock and recover only topology carrying the exact
   runtime marker.
4. Read required Feature reports and derive the non-colliding virtual MAC.
5. Create ConfigFS functions, mount FunctionFS and open both HID endpoints.
6. Bind the project UDC while `connect_ready` remains closed.
7. Wait for the internal `DS5BridgeInt` ALSA device and start all mandatory
   transport/audio workers.
8. Open `connect_ready`, exposing the native USB composite to the host side.

Every failure rolls back objects created by that attempt. A teardown failure
changes the supervisor to `blocked` and suspends automatic reattach until an
explicit ownership-checked recovery succeeds.

## Data Paths

Input is event-driven. The hook converts Bluetooth reports into wired-format
reports on a vendor-defined `BUS_VIRTUAL` UHID device. That descriptor is
raw-only: it registers hidraw but no joystick, touchpad, battery, LED or Sony
controller. The runtime reads hidraw and publishes fresh reports through
FunctionFS. Only the final VHCI composite uses Sony `054c:0ce6` and binds
`hid-playstation`. Fixed 250/500 Hz modes may repeat the newest state, while
`realtime` forwards each new state once.

All controller output uses one writer. Rumble, lights, adaptive triggers,
speaker packets and haptics share sequence numbers and persistent set-state, so
multiple producers never write the Bluetooth node independently. Queues are
bounded and stale audio is discarded before interactive state.

The USB audio surface is S16LE 48 kHz: four playback channels (speaker left,
speaker right, haptics left, haptics right) and two microphone capture channels.
For the built-in mono speaker, the standard DualSense UCM routes its logical
channel to raw playback channel 1 (`Channel0 1`). The runtime selects that
channel without averaging it with silent channel 0, then duplicates it only as
input to the fixed stereo Opus encoder. A connected headset retains channels 0
and 1 as true stereo.
ALSA playback/capture, speaker Opus encoding, microphone Opus decoding and the
controller transmitter execute independently. Each codec state belongs to one
worker. PCM and microphone frames use fixed-capacity SPSC rings; encoded speaker
pairs use a preallocated bounded drop-oldest queue. The input hot path does not
allocate audio buffers or wait for codec work, and a Bluetooth write never holds
the audio-queue lock.

## Process and Path Ownership

The runtime is foreground-only. It does not daemonize, fork a service, install
itself, or infer a desktop user. A downstream supervisor supplies:

- an absolute root-owned `--runtime-dir` for sockets, locks and FunctionFS;
- an absolute `--state-dir` for the private settings file;
- an optional exact `--control-uid` allowed to use the control socket;
- already loaded compatible kernel modules and BlueZ hook integration.

The runtime creates and removes only exact session objects: its ConfigFS
gadget, FunctionFS mount, ownership marker, microphone sockets, control socket
and volatile per-controller udev claim. It never removes unknown or foreign
objects.

## Threads and Performance

The runtime deliberately uses ordinary threads and bounded data-path handoffs;
there is no async executor in the data path.

| Owner | Work |
| --- | --- |
| Bluetooth input | hidraw reads and newest-state publication |
| FunctionFS input | USB interrupt IN |
| FunctionFS control | EP0 Feature/Get/Set handling |
| FunctionFS output | USB interrupt OUT |
| ALSA capture/playback/control | Internal PCM transfer and mixer state |
| Speaker codec | Channel calibration, resampling and Opus encoding |
| Microphone codec | Opus decoding and microphone calibration |
| Transmitter | The only controller writer |
| Control clients | Status/settings outside the hot path |

When several workers are runnable, the Linux scheduler may place them on
different CPU cores. The runtime does not force CPU affinity or realtime
priority: a downstream system may be running a game on the same processor, and
fixed placement can create worse contention than scheduler migration. Workers
sleep on sticky notifications when idle; none uses a microcontroller-style busy
poll loop.

Telemetry is derived from relaxed atomic snapshots. Control clients cannot
block controller or audio workers, and each subscribed client has its own
bounded writer loop.

## Stable Boundaries

- Public capabilities: [`../contracts/features.v1.json`](../contracts/features.v1.json)
- Control surface: [`CONTROL_API.md`](CONTROL_API.md)
- Kernel objects: [`KERNEL_INTERFACE.md`](KERNEL_INTERFACE.md)
- Product integration: [`DOWNSTREAM_INTEGRATION.md`](DOWNSTREAM_INTEGRATION.md)

The Bluetooth report details and measured native USB topology remain in
[`PROTOCOL.md`](PROTOCOL.md) and [`NATIVE_USB_BASELINE.md`](NATIVE_USB_BASELINE.md).
