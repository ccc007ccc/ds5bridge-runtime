# Module: native USB

This module owns the userspace half of the only production output backend.

## Components

- `native/gadget.rs`: exact ConfigFS, FunctionFS and ownership lifecycle;
- `native/session.rs`: one controller-to-composite session and its workers;
- `ds5-gadget-hid::functionfs`: HID descriptors, EP0 and interrupt endpoints;
- `ds5-usb`: measured USB identity, HID descriptor and Feature-report schema;
- `ds5bridge_vhci` and `ds5bridge_gadget`: separate-repository kernel modules.

## Identity gate

Non-Sony identity exists only for qualification fixtures. The formal daemon
always requests Sony identity through a capability bound to the current USB and
HID descriptor hashes. A token mismatch, missing controller Feature, missing
PCM or failed worker prevents UDC connection.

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
