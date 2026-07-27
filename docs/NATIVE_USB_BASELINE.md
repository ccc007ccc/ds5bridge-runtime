# Native DualSense USB baseline

This document separates measured USB behavior from the Bluetooth transport
that ds5bridge adapts. Raw captures are intentionally stored under `captures/`
and excluded from Git; the repeatable collector is
`scripts/capture-dualsense-baseline.sh`.

## Safety and scope

The collector is read-only with respect to the controller and SteamOS. It
reads sysfs, udev, hidraw feature reports, ALSA/UCM and PipeWire state. It never
sends `SET_REPORT`, pairing data, firmware commands, audio, or input grabs.
Capture directories use mode `0700` because feature reports contain the
controller MAC and device-specific calibration.

Run it on SteamOS while the native USB controller is connected:

```sh
./scripts/capture-dualsense-baseline.sh
```

The script also captures a hooked Bluetooth controller when one is connected,
which makes transport differences directly comparable on the same host.

## Controllers measured on 2026-07-27

Two physical DualSense controllers were compared over native USB. They have
different hardware revisions but the same main firmware and capability
version:

| Controller MAC | Hardware info | Generation / trial | Firmware | Update version |
|---|---:|---:|---:|---:|
| `a0:fa:9c:35:29:6f` | `0x00000810` | `0x08 / 0x10` | `0x0110002a` | `0x0630` |
| `7c:66:ef:4c:62:97` | `0x00000414` | `0x04 / 0x14` | `0x0110002a` | `0x0630` |

The firmware report build date is `Jul 4 2025` on both controllers. Their
hardware revision is different; this is not a new-firmware versus old-firmware
comparison. Public protocol notes report that generation `0x04` mirrors player
LED pairs 1/5 and 2/4 in hardware. Their captured USB and HID descriptor layouts
match, but this cross-revision capture is not an exhaustive behavioral A/B test
of audio, touch, motion, LEDs, adaptive triggers or every feature report.

## USB identity and topology

Both controllers expose identical USB and HID descriptors:

| Field | Native value |
|---|---|
| VID / PID | `054c:0ce6` |
| USB version / speed | USB 2.0, high speed, 480 Mbit/s |
| Device version | `0x0100` |
| Manufacturer | `Sony Interactive Entertainment` |
| Product | `DualSense Wireless Controller` |
| USB serial string | none |
| Raw USB descriptor bytes | 245 bytes, SHA-256 `8575effbce04e66d452ef0219fce7f9eee96fc8d6dc554b5199c1676f8eeb935` |
| HID report descriptor | 289 bytes, SHA-256 `4f48767516627510521512af13c20a064877465122b7bcc7cac1f3b608d37994` |

The sysfs `descriptors` pseudo-file reports a misleading `stat` size of 65553
bytes on this kernel but reaches EOF after 245 bytes. The collector records the
bytes actually read and cross-checks them with `lsusb -v`.

The configuration has four interfaces:

| Interface | Function | Endpoint details |
|---:|---|---|
| 0 | USB Audio Control 1.0 | no endpoint |
| 1 | Audio Streaming playback | `0x01` OUT, isochronous adaptive, S16_LE, 48 kHz, 4 channels, max packet 392 bytes, 1 ms data interval |
| 2 | Audio Streaming capture | `0x82` IN, isochronous asynchronous, S16_LE, 48 kHz, 2 channels, max packet 196 bytes, 1 ms data interval |
| 3 | HID 1.11 | `0x84` IN and `0x03` OUT, interrupt, 64-byte packets |

The playback channel map is `FL, FR, RL, RR`; capture is `FL, FR`. Detailed UCM
splits and channel routing are documented in `docs/modules/device-model.md`.

## Native HID surface

`hid-playstation` creates these devices for each controller:

1. main gamepad;
2. motion sensors;
3. two-contact touchpad;
4. headset-jack switch;
5. battery power supply;
6. RGB indicator and five player LED class devices.

The native USB HID descriptor declares input report `0x01`, output report
`0x02`, and these feature report lengths (including report ID):

| IDs | Lengths |
|---|---|
| `0x05`, `0x08`, `0x09`, `0x0A`, `0x0B`, `0x0C` | 41, 48, 20, 27, 42, 42 |
| `0x20`, `0x21`, `0x22` | 64, 5, 64 |
| `0x80`-`0x85` | 64, 64, 10, 64, 64, 3 |
| `0xA0` | 2 |
| `0xE0` | 64 |
| `0xF0`, `0xF1`, `0xF2`, `0xF4`, `0xF5` | 64, 64, 16, 64, 4 |

The collector derives this table from the descriptor and attempts only
`HIDIOCGFEATURE` reads. Unsupported reports are recorded with their errno rather
than guessed or written.

Reports required by the Linux driver are device-specific and must pass through
from the connected controller:

| Report | Meaning |
|---:|---|
| `0x05` | accelerometer and gyroscope calibration |
| `0x09` | controller and host MAC information |
| `0x20` | build, hardware, firmware and feature/update versions |

Bluetooth uses the final four bytes of these reports for a CRC seeded with
`0xA3`; native USB returns four zero bytes. The UHID hook validates the
Bluetooth CRC, preserves every controller-specific field, and changes only the
trailer to USB form. In particular, report `0x20` hardware revision, firmware,
build and capability/update fields always come from the currently connected
physical Bluetooth controller; the bridge neither synthesizes nor hard-codes
them.

The same rule is applied to other feature reports only when their id is
declared by the captured native USB HID descriptor and their returned length
matches it exactly. Unknown ids, wrong lengths, failed CRCs and reports too
short to carry a CRC pass through unchanged. Captured hooked replies `0x0B`,
`0x22`, `0x81`, `0x83`, `0xF1` and `0xF2` all had valid Bluetooth `0xA3` CRC
trailers; converting them changes no body bytes.

## What the hook reproduces

For the generation `0x04` controller, switching from native USB to Bluetooth
through the hook preserves its own `0x00000414` hardware info,
`0x0110002a` firmware and `0x0630` update version. The hooked device also has
the native Sony name, `BUS_USB`, VID/PID, HID 1.11 identity, country 0, the exact
289-byte descriptor, and the same four input devices, battery and LEDs. HID
1.11 makes the resulting input version `0x8111`, matching native USB rather
than the former hooked value `0x8100`.

UHID cannot create a physical USB parent, USB Audio interfaces, isochronous
endpoints, or an `snd-usb-audio` card. Those remain explicit compatibility gaps;
the Bluetooth-private audio transport and PipeWire nodes are separate from HID
identity emulation.

## Protocol references

- <https://controllers.fandom.com/wiki/Sony_DualSense> distinguishes USB
  `0x01`/`0x02` reports from Bluetooth `0x31`, documents feature structures and
  identifies official adaptive-trigger effects as off, feedback, weapon and
  vibration.
- <https://developer.apple.com/documentation/GameController/GCDualSenseAdaptiveTrigger>
  exposes the application-level trigger model: off, positional feedback,
  weapon, vibration, multiple-position strengths/amplitudes and slope feedback.
  It is an API-semantics reference, not authority for the wire bytes.
