# Native DualSense USB baseline

[简体中文](NATIVE_USB_BASELINE.zh-CN.md)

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

| Controller | Hardware info | Generation / trial | Firmware | Update version |
|---|---:|---:|---:|---:|
| A | `0x00000810` | `0x08 / 0x10` | `0x0110002a` | `0x0630` |
| B | `0x00000414` | `0x04 / 0x14` | `0x0110002a` | `0x0630` |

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

The sysfs `descriptors` pseudo-file reports a fixed `stat` size of 65553 bytes
on this kernel but a sequential read reaches EOF after 245 bytes. Tools such as
GNU `wc -c` may trust `st_size` and therefore print 65553 without reading the
file. The collector uses `dd` to record the bytes actually read and
cross-checks them with `lsusb -v`.

`crates/ds5-usb` keeps those bytes as an executable userspace contract. Its
tests verify both capture hashes, descriptor boundaries, interface order,
endpoint parameters and the native short capture Feature Unit before any code
is allowed to select Sony identity.

The configuration has four interfaces:

| Interface | Function | Endpoint details |
|---:|---|---|
| 0 | USB Audio Control 1.0 | no endpoint |
| 1 | Audio Streaming playback | `0x01` OUT, isochronous adaptive, S16_LE, 48 kHz, 4 channels, max packet 392 bytes, 1 ms data interval |
| 2 | Audio Streaming capture | `0x82` IN, isochronous asynchronous, S16_LE, 48 kHz, 2 channels, max packet 196 bytes, 1 ms data interval |
| 3 | HID 1.11 | `0x84` IN and `0x03` OUT, interrupt, 64-byte packets |

The playback channel map is `FL, FR, RL, RR`; capture is `FL, FR`. UCM
splits and channel routing are documented in [Architecture](ARCHITECTURE.md).

## Native audio controls

The host-side ALSA capture records both raw UAC ranges and the controls that
Linux exposes to applications:

| Feature Unit | Host control | Raw range (1/256 dB) | ALSA range |
|---:|---|---:|---:|
| 2 | playback volume | `-25600..0` | `0..100`, `-100..0 dB` |
| 2 | playback mute | inverted boolean switch | off/on |
| 5 | headset capture volume | `0..12288` | `0..101`, `0..48 dB` |
| 5 | headset capture mute | inverted boolean switch | off/on |

Linux v6.16.12 exposes a UAC1 volume maximum as
`DIV_ROUND_UP(max - min, res)`. The playback surface is consistent with a
resolution of `256`; the only integer resolution that maps the captured
capture range to `0..101` is `122`. The native composite uses those values to
match the native ALSA surface.

This is a derivation from recorded ALSA state, not a direct observation of the
raw capture `GET_RES` response. `tools/read-dualsense-uac1.c` can read standard
descriptors without changing the device, but Linux correctly returns `EBUSY`
when it attempts to claim an audio interface already owned by
`snd-usb-audio`. The driver was not unbound for data collection. A raw usbmon
`GET_RES` payload remains to be retained during a future natural enumeration.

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

## What the private hook and native backend reproduce

For the generation `0x04` controller, switching from native USB to Bluetooth
through the hook preserves its own `0x00000414` hardware info,
`0x0110002a` firmware and `0x0630` update version. Earlier qualification builds
temporarily gave the hooked UHID source the complete Sony USB identity to prove
the translated reports and Feature data against `hid-playstation`. Production
does not expose that source: it now uses a project-private `BUS_VIRTUAL`
identity and a 207-byte vendor-defined descriptor that registers hidraw only.
It creates no input children, battery, LEDs or second Sony DualSense.

UHID by itself cannot create a USB parent, USB Audio interfaces, isochronous
endpoints or an `snd-usb-audio` card. The native composite closes that gap by
placing the measured UAC1 function and FunctionFS HID interface under the
project HCD/UDC. On 2026-07-28 its token-gated Sony session reproduced the exact
USB and HID hashes, `iSerial=0`, normal `hid-playstation` feature probing, the
four input children, battery, six LEDs, one host USB audio card and the Sony UCM
profile's two playback choices plus microphone. The hooked controller's
`0x00000414` hardware, `0x0110002a` firmware and derived virtual MAC were visible
through that USB parent. This final VHCI composite is the only device allowed
to publish Sony `054c:0ce6`.

This is qualification evidence, not a release claim. Games, Proton and
community tools, physical headset insertion and human listening/haptics checks
remain separate acceptance gates.

## Protocol references

- <https://controllers.fandom.com/wiki/Sony_DualSense> distinguishes USB
  `0x01`/`0x02` reports from Bluetooth `0x31`, documents feature structures and
  identifies official adaptive-trigger effects as off, feedback, weapon and
  vibration.
- <https://developer.apple.com/documentation/GameController/GCDualSenseAdaptiveTrigger>
  exposes the application-level trigger model: off, positional feedback,
  weapon, vibration, multiple-position strengths/amplitudes and slope feedback.
  It is an API-semantics reference, not authority for the wire bytes.
