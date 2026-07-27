# Stage 7 failure and power recovery contract

## Purpose

Stage 7 proves that the Stage 6 composite transport has bounded lifecycle
behavior when userspace, ConfigFS, the paired controller or the system power
state changes unexpectedly. It does not put process supervision or restart
policy into the kernel. It establishes the primitives that the Stage 8 bridge
and later module manager may use safely.

The fixture remains the non-Sony `1d6b:0108` UAC2 plus HID composition fixed in
`STAGE6_FULL_DUPLEX.md`. Passing recovery tests does not enable Sony identity or
claim native UAC1 compatibility.

## Userspace process death

With both host PCM directions and HID active, the test force-kills both gadget
PCM workers and a privileged HID worker. The USB parent remains configured and
the host PCM processes remain alive. Host URB ownership must stay bounded.

`usb_f_hid` may retain one OUT report that was delivered before the dead reader
closed. A replacement worker first drains the bounded stale queue until the
node is idle. Fresh gadget PCM workers and a fresh HID worker then open the
same nodes and complete traffic without rebinding the gadget. Closing the host
processes must retire every audio URB. The kernel module does not infer whether
a worker exit was intentional; the userspace supervisor owns the later
close-gate or restart decision.

## Active composite unbind

The test clears the ConfigFS gadget's `UDC` while host playback, host capture,
gadget playback, gadget capture and HID are all blocked in I/O. The operation
must:

* reset `connect_ready` to zero;
* remove the single host USB parent and its ALSA and HID children;
* remove the gadget ALSA and HID nodes;
* return every blocked process within ten seconds;
* leave no queued host ISO URB or gadget request;
* permit the unchanged functions to bind and carry a short full-duplex test.

No forced module unload or process leak is accepted as cleanup.

The in-tree ConfigFS gadget core may log exactly one
`End Point Request ERROR: -108` while the active unbind completes a request
with `-ESHUTDOWN`. It is expected only beside this deliberate unbind. The same
message elsewhere, a different endpoint error, or more than one occurrence
fails the log audit.

## Controller driver reprobe

With the composite unbound, the test removes the project UDC platform driver,
then the project HCD platform driver. The UDC class device, control attribute
and virtual USB root bus must disappear. The platform devices and module remain
owned by the test.

The test binds HCD first and UDC second. Exactly one new root bus and one
detached UDC must appear, with a closed connection gate. The unchanged
ConfigFS fixture must then bind, enumerate and carry PCM plus HID before a
normal unbind. This exercises controller removal and probe independently of
module initialization failpoints.

## System suspend and resume

The acceptance test uses `rtcwake -m mem` with a bounded RTC alarm while the
composite is bound but idle. On resume, the same module and platform devices
must expose exactly one root bus and one UDC. The gate remains open, the USB
parent reaches `configured`, its descriptor contract is unchanged, and a
short full-duplex PCM plus HID test succeeds.

An environment without reliable RTC wake may omit this case from developer
smoke runs, but it cannot qualify Stage 7 for a stable target. QEMU may cover
driver reprobe; real SteamOS hardware must cover the final sleep/wake gate.

The test entry point requires both `--system-suspend-seconds N` and the separate
`--confirm-system-suspend` acknowledgement. This is a disruptive host-power
test and is never run automatically by compile CI, a package installer, Decky,
or a normal bridge health check.

This gate covers only the virtual USB controller and composite-device recovery.
Host suspend disconnects Bluetooth and powers off a connected DualSense. A
normal paired controller can reconnect only by being turned on and initiating
the connection; the computer cannot actively reconnect it unless the controller
is in pairing/search mode. End-to-end Bluetooth recovery is therefore a later
userspace lifecycle test that explicitly waits for the physical controller to
return. It is not implied by this Stage 7 result.

## Acceptance gate

Stage 7 is accepted only when all earlier stage gates and all of the following
pass on the exact target kernel:

* forced gadget PCM and HID process death followed by node reopen;
* bounded host URBs while gadget workers are absent;
* active composite unbind with every blocked process returned;
* clean bind and transport after active unbind;
* UDC and HCD platform-driver remove/reprobe without module reload;
* RTC-backed system suspend/resume and post-resume transport;
* repeated normal bind/stream/unbind after every recovery case;
* no warning, BUG, call trace, lockdep report, ALSA xrun or unexpected USB
  transfer error;
* no project module, platform driver binding, root bus, ConfigFS object, sound
  card, HID node, process or URB after final teardown;
* unchanged pre-existing `dummy_hcd`, `ds5bridge_probe` and user audio service
  state.
