# Module: native USB

This module owns the userspace half of the only production output backend.

## Components

- `native/gadget.rs`: exact ConfigFS, FunctionFS and ownership lifecycle;
- `native/session.rs`: one controller-to-composite session and its workers;
- `ds5-gadget-hid::functionfs`: HID descriptors, EP0 and interrupt endpoints;
- `ds5-usb`: measured USB identity, HID descriptor and Feature-report schema;
- `ds5bridge_vhci` and `ds5bridge_gadget`: separate-repository kernel modules.

## Reference hierarchy

Physical wired DualSense captures are the USB contract. DS5Dongle is useful
only as an independent implementation of otherwise undocumented control-flow
behaviour; it is not a descriptor or scheduling baseline. In particular,
DS5Bridge does not copy its private `0xf6`-`0xf9` Feature reports (which extend
the HID report descriptor from the native 289 bytes to 321), optional serial,
BOS/keyboard interfaces, dynamic descriptors, synthetic firmware
data, output coalescing, or MCU codec limits.

Descriptor contract revision 2 changes exactly one byte from that capture: HID
interrupt IN `bInterval` is 4 instead of 6, advertising a 1 ms ceiling instead
of 4 ms. HID OUT, every audio descriptor, the 289-byte HID report descriptor,
Feature reports, strings and hardware identity stay native. The kernel exposes
live 250, 500 and 1000 Hz completion gears; changing gear does not disconnect or
re-enumerate the USB parent.

Bluetooth input is consumed at its actual arrival rate, independent of the
selected USB gear. The newest complete state is held in the kernel endpoint's
fixed 64-byte latest-state slot and returned on each selected host service
opportunity. Repeating a retained state during a Bluetooth delivery gap matches
physical controller hardware and prevents NAK gaps. Every trigger, rumble or
light output is still sent immediately in USB order. Host CPUs also use the full
Opus quality settings rather than the firmware's MCU-specific limits.

## USB audio activity

`ds5bridge_gadget` publishes `/dev/ds5bridge-uac-state`, a read-only event
device in bundle ABI 2. Each fixed eight-byte record is an initial snapshot or
an exact UAC alternate-setting change: playback active, capture active and a
monotonic generation. The daemon blocks in `poll`; the 100 ms timeout is only
a shutdown bound and adds no activation delay.

Host playback activity clears stale PCM and an unpaired Opus frame when the
USB sink returns to alt 0. Host capture activity gates the controller
microphone handshake, so microphone radio traffic exists only while the USB
host actually holds the capture interface at alt 1. PipeWire may deliberately
retain an interface after its last client exits; the bridge follows the USB
state rather than guessing desktop policy.

## Identity gate

Non-Sony identity exists only for qualification fixtures. The formal daemon
always requests Sony identity through a capability bound to the current USB and
HID descriptor hashes. A token mismatch, missing controller Feature, missing
PCM or failed worker prevents UDC connection.

## HID control compatibility

The EP0 service returns the controller-derived Feature reports declared by the
measured wired descriptor. It also accepts the native 48-byte Feature report
`0x08`. Sony's Windows controller library sends `0x08 0x02 ...` while opening a
wired DualSense and will not read calibration report `0x05` or enable controller
output if that control transfer stalls.

That command is completed locally and is never resealed onto the Bluetooth HID
control channel: in the Bluetooth protocol, the same `0x08 0x02 ...` payload
powers the controller off. Other unsupported Feature writes continue to stall.
Interrupt output report `0x02` remains the path for adaptive triggers, classic
rumble, light, mute and audio-control state.

## Ownership

The root-only ownership marker records the exact gadget root, runtime root,
gadget name, FunctionFS name and UDC. Recovery validates that marker and every
owned child before removing anything. Foreign or ambiguous objects fail closed.

## Teardown order

1. Close the project connection gate so the host removes the USB parent.
2. Close the USB-enabled gate and stop audio/microphone producers.
3. Unbind the UDC, wake FunctionFS and join bounded workers.
4. Remove the ConfigFS composite, mount and volatile internal-audio rule.
5. Settle udev.

The Supervisor separately decides whether the address-scoped hooked claim is
retained for reconnect or released for an explicit stop. If removal cannot be
proved, it exposes a blocked state and pauses automatic retry until exact stale
recovery succeeds.
