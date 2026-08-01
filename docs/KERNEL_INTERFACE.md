# Kernel Interface

This is the minimum interface consumed by the runtime. The authoritative
machine-readable copy is
[`contracts/kernel-requirements.v1.json`](../contracts/kernel-requirements.v1.json).
The kernel repository remains the authority for module source, ABI revisions,
kernel-version matching, qualification and release artifacts.

## What the Runtime Expects

Before `ds5bridge-runtime` starts, the downstream integration must load:

```text
ds5bridge_vhci
ds5bridge_gadget
```

The normal dependency set includes `libcomposite`, `u_audio` and `usb_f_fs`.
The runtime does not call `modprobe`, `insmod`, `rmmod`, a package manager or a
kernel builder. A missing or incompatible object is reported as a startup
failure; no older module is selected automatically.

The following objects must exist for a real session:

| Object | Purpose |
| --- | --- |
| `/sys/kernel/config/usb_gadget` | Mounted ConfigFS root |
| `/sys/class/udc/ds5bridge-vhci-udc.0` | Project UDC |
| `/sys/bus/platform/devices/ds5bridge-vhci-udc.0/connect_ready` | Final exposure gate |
| `/sys/module/ds5bridge_vhci/parameters/hid_poll_mode` | Live input mode |
| `/sys/devices/platform/ds5bridge-vhci-hcd.0` | Host-side USB tree |
| `/sys/kernel/debug/ds5bridge_vhci/events` | Optional diagnostic ring |

The kernel must provide ConfigFS, FunctionFS, a USB gadget UDC, hidraw, UHID and
USB Audio Class support. The runtime creates the following owned topology:

```text
ConfigFS gadget:        ds5bridge_native
FunctionFS function:   ffs.ds5hid
Audio function:        ds5uac1.usb0
FunctionFS mount:      <runtime-dir>/functionfs/ds5hid
Internal ALSA card id: DS5BridgeInt
```

## USB and Audio Contract

The host-visible native identity is Sony `054c:0ce6`. The composite contains
UAC1 control, four-channel S16LE 48 kHz playback, two-channel S16LE 48 kHz
capture, and HID interrupt input/output. The exact descriptor bytes and report
hashes are compiled into `ds5bridge-core`; the measured topology is recorded in
[`NATIVE_USB_BASELINE.md`](NATIVE_USB_BASELINE.md).

`DS5BridgeInt` is transport plumbing, not a desktop audio device. A downstream
udev rule should set `ENV{ACP_IGNORE}="1"` and `ENV{PULSE_IGNORE}="1"` for that
card. A separate WirePlumber rule should keep the intended host routes while
preventing a convenience route from advertising a second USB device. The
runtime deliberately does not install either persistent policy.

## Runtime-Owned Paths

The downstream chooses the root directory; the runtime appends fixed names:

```text
<runtime-dir>/control.sock
<runtime-dir>/native.lock
<runtime-dir>/functionfs/ds5hid/
<runtime-dir>/mic-<address>.sock
<state-dir>/settings.json
```

All runtime directories must be root-owned and not group/other-writable. The
control socket is `0600`; the settings file is atomically replaced and `0600`.
The runtime removes only objects carrying its exact ownership marker or exact
address-scoped claim. Foreign ConfigFS, FunctionFS, UDC, ALSA and udev objects
cause a fail-closed error.

## Downstream Responsibilities

The downstream system product must:

1. Select and verify modules for the complete running kernel before starting
   the runtime.
2. Make BlueZ publish the hooked UHID device and set
   `DS5BRIDGE_RUNTIME_DIR` in the BlueZ hook process.
3. Provide the persistent audio/udev/WirePlumber policy described above.
4. Supervise the foreground process and expose its control socket to the UI or
   CLI without bypassing peer authorization.
5. Decide how upgrades and uninstall stop the runtime and remove the modules.

No distribution-specific build provider or package format is defined here.
That seam is intentionally left for a SteamOS product first and other Linux
products later.
