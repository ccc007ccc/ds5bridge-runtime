# Stage 2 enumeration contract

## Purpose

Stage 2 proves that the namespaced virtual controller can connect a minimal
ConfigFS gadget, carry USB 2.0 root-hub and EP0 traffic, enumerate it on its own
host side, and disconnect it repeatedly without leaking either side.

This is a controller test, not a DualSense compatibility claim. The fixture
uses Linux Foundation's test VID/PID `1d6b:0104`, contains one vendor-defined
HID interface, and contains no audio function. It must not use Sony's
`054c:0ce6` identity until a later native-identity gate supplies valid
per-controller feature data. UAC1 and isochronous endpoints remain disabled
until Stages 4 and 5.

## Fixed fixture

The test creates exactly one ConfigFS gadget named
`ds5bridge_stage2_test`. Its identity is fixed so descriptor drift is visible:

| Field | Value |
|---|---|
| USB version and speed | USB 2.00, high speed |
| VID:PID | `1d6b:0104` |
| device version | `2.00` |
| manufacturer | `ds5bridge project` |
| product | `Stage 2 enumeration fixture` |
| serial | `stage2-fixture` |
| power | bus powered, 2 mA |
| HID IN | endpoint `0x81`, interrupt, 8 bytes, interval 4 |
| HID OUT | endpoint `0x02`, interrupt, 8 bytes, interval 4 |

The 27-byte vendor-defined HID report descriptor is:

```text
06 00 ff 09 01 a1 01 15 00 26 ff 00 75 08 95 08
09 01 81 02 95 08 09 01 91 02 c0
```

Its SHA-256 is:

```text
17ab19e3c2253128a02072256dd4907d8606d9550310053eb9536ad48cad8227
```

The host-visible device and configuration descriptors are 59 bytes:

```text
12 01 00 02 00 00 00 40 6b 1d 04 01 00 02 01 02
03 01 09 02 29 00 01 01 04 80 01 09 04 00 00 02
03 00 00 05 09 21 01 01 00 01 22 1b 00 07 05 81
03 08 00 04 07 05 02 03 08 00 04
```

Their combined SHA-256, as read from the enumerated USB device's sysfs
`descriptors` binary attribute, is:

```text
8796e5626e2ea0793f4f2dd16eb1179db8085eafab426f533efcf98887ce6a83
```

The sysfs binary attribute advertises a synthetic size larger than its data on
this kernel. Tests must read it to EOF and must not use `stat` or a size-based
`wc` optimization to infer the descriptor length.

## EP0 trace contract

The first connection is captured from the project root bus's per-bus usbmon
text stream. The trace must contain successful host submissions for:

| Request | Required setup fields |
|---|---|
| device descriptor | `80 06 0100 0000` |
| configuration descriptor | `80 06 0200 0000` |
| set address | `00 05` |
| set configuration 1 | `00 09 0001 0000` |
| HID report descriptor | `81 06 2200 0000 001b` |

String descriptors, HID class requests and repeated short/full descriptor
reads are allowed. The required set is intentionally semantic rather than a
line-for-line trace: usbcore may change request repetition without changing
the device contract. Every EP0 completion captured before the fixture is
disconnected must finish with status zero.

The descriptor hashes prove what the host retained. The usbmon trace proves
that EP0 carried the defining requests instead of the test reading only the
ConfigFS source attributes.

## Test sequence and ownership

`scripts/kernel/test-enumeration.sh` performs this sequence:

1. verify the exact-kernel artifact and Stage 2-or-later metadata;
2. refuse to run if the project module or its fixed fixture already exists;
3. load only missing dependencies and the project module;
4. create the fixed HID fixture and verify its source report descriptor;
5. open usbmon for the project root bus before binding the fixture;
6. bind the gadget while the connection gate stays closed, verify that no host
   device appeared, open the gate, then verify configuration, identity and both
   host-side hashes;
7. stop and validate the trace before disconnecting;
8. unbind and rebind for the requested cycle count, checking appearance and
   disappearance every time;
9. remove only its own symlink, function, strings, configuration and gadget;
10. unload the project module and dependencies that the test itself loaded.

The script never enumerates, edits, unbinds or removes any other ConfigFS
gadget. A pre-existing `ds5bridge_stage2_test` is an ownership conflict and
causes an immediate failure. In particular, `ds5bridge_probe` is outside the
test's ownership.

Cleanup order is mandatory: clear `UDC`, wait for the host device to disappear,
remove the configuration link, remove the function, remove the configuration
and strings, remove the gadget, then unload the controller. A busy `rmmod` is a
test failure; forced module removal is never permitted.

## Acceptance gate

Stage 2 is accepted only when all of the following pass on the exact target
kernel:

* the Stage 1 lifecycle loop and all 14 initialization failpoints still pass;
* one traced enumeration satisfies the EP0 request and descriptor contracts;
* at least 100 bind/unbind cycles each create and remove the same host device;
* the UDC returns to `not attached` after every disconnect;
* the project module, platform devices, drivers, UDC, root bus and fixture leave
  no resources after teardown;
* kernel logs contain no warning, BUG, lockdep report, call trace or unexpected
  USB enumeration failure from the test interval;
* two clean builds produce byte-identical `.ko` and `.ko.zst` artifacts.

Stage 2 does not accept HID input/output transport, native Sony feature
reports, audio enumeration or isochronous data. Those remain later stage gates.
