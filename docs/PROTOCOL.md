# Bluetooth protocol

[简体中文](PROTOCOL.zh-CN.md)

`crates/ds5-protocol` owns byte layouts and pure conversion rules.
`ds5-transport` owns pacing, counters and the single controller writer.
Qualified captures and executable vectors are authoritative; community
firmware is supporting evidence only where it agrees with measurements.

## Output framing

After `[report id][sequence]`, most report bodies contain tagged blocks:

```text
tag = base_id | 0x80    one block
tag = base_id | 0xC0    two adjacent blocks
```

| Base | Block |
| --- | --- |
| `0x10` | 63-byte persistent set-state |
| `0x11` | audio-control header |
| `0x12` | 64-byte haptics |
| `0x13` | 200-byte speaker Opus |
| `0x16` | 200-byte headset Opus |

`0x31` is the important exception: byte 2 is the bare `0x10`, with no
multiplicity bit or length. A syntactically valid `0x90` there is silently
ignored by the controller.

The length following a doubled tag is the length of one block, not the combined
length. Serializers derive tags from a base-id enum; they do not embed literal
tag bytes.

## Shared counters

One transmitter owns both counters for every output report.

- `byte[1] = (sequence++ & 0x0f) << 4`.
- The compact `0x32` status handshake carries no audio counter and consumes no
  audio slot.
- `0x36` writes the audio counter and then adds one.
- `0x39` adds two and writes the result because it carries two audio slots.

Counters advance only after a transmit buffer exists and the report is being
built for sending. They do not advance for allocation or queue-admission
failure.

## Canonical output reports

All sizes include four trailing little-endian CRC bytes. Output is zero-filled
before fields are written.

### `0x31`: set state, 78 bytes

```text
[0]       0x31
[1]       sequence nibble
[2]       0x10
[3..65]   63-byte set-state
[66..73]  zero
[74..77]  CRC
```

It carries rumble, triggers, LEDs, mute and volume fields. During `0x39`
streaming every changed interactive state is still sent separately as
`0x31`.

### `0x32`: audio status, 142 bytes

```text
[0]        0x32
[1]        sequence
[2]        0x91
[3]        1
[4]        0x03 active / 0x02 inactive microphone
[5..137]   zero
[138..141] CRC
```

This compact status report changes microphone streaming state but carries no
audio slot. Firmware also defines an unrelated set-state body under ID `0x32`;
DS5Bridge uses only the audio-status variant.

### `0x36`: one audio slot, 398 bytes

The captured layout combines audio header, one set-state block, one haptics
block and one Opus block. It remains parse/documentation material only. The
project deliberately has no sender because `0x39` carries twice the audio for
the same BR/EDR airtime.

### `0x39`: realtime pair, 547 bytes

```text
[0]        0x39
[1]        sequence
[2]        0x91
[3]        6
[4]        0x7f active / 0x7e inactive microphone
[5..8]     buffer length, four copies
[9]        audio counter, +2
[10]       0xd2
[11]       64
[12..139]  two haptics blocks
[140]      0xd3 speaker / 0xd6 headset
[141]      200
[142..541] two Opus frames
[542]      zero
[543..546] CRC
```

There is no set-state block. `547 + 1` HIDP byte + `4` L2CAP bytes equals
the 552-byte 3-DH3 payload limit; one more byte would spill into a longer
baseband packet.

The protocol library's zero/fallback value is the measured firmware value 48.
The product currently supplies a runtime-tunable value and defaults to 48; the
wire builder uses the explicit runtime value whenever it is nonzero.

## Set-state merge

The 63-byte state persists across reports. Important fields include rumble,
headphone/speaker/microphone volume, mute, two 11-byte trigger effects, player
LEDs and lightbar RGB. Validity bits travel with their corresponding fields.

Rumble-mode bits always pass through. If no rumble mode is selected, motor
bytes are explicitly cleared so a previous effect cannot remain active.
Classic-rumble and adaptive-trigger adjustments are applied independently to a
copy immediately before serialization. Both are signed percentages centred on
neutral `0%`. Rumble changes only the two motor bytes. Trigger adjustment
changes only documented strength fields in recognised official feedback,
weapon and vibration modes; unknown or malformed modes remain byte-exact.
HD-haptics intensity is a separate PCM gain and never changes set-state bytes.
The controller's raw speaker preamp remains an independent automatic-zero
override. User-facing signed speaker gain is applied in the audio engine and is
therefore expressed in real dB rather than exposing the undocumented 3-bit
hardware value as though it were a volume scale.

## CRC

CRC-32 is reflected polynomial `0xedb88320`, initial `0xffffffff`, final
xor, stored little-endian. Feed the seed before the report bytes:

| Seed | Direction |
| --- | --- |
| `0xa2` | output |
| `0xa3` | Bluetooth input |
| `0x53` | Feature |

Firmware reference vectors are executable tests. A correct CRC proves framing
integrity, not semantic correctness; wrong tags can still produce a valid CRC.

## Input and Feature conversion

Bluetooth state arrives as bare 78-byte `0x31` or with an `0xa1` HIDP
prefix. After ID and sequence, its 63-byte payload is the wired `0x01`
payload, so conversion is a validated header/framing change.

Sequence bit 1 identifies a microphone-audio report; its 71-byte Opus body is
sent to the audio side channel instead of HID input. State payload byte 53
contains headset, microphone, mute, USB-data and USB-power flags used for
routing.

Feature reports `0x05`, `0x09` and `0x20` preserve controller bytes after
Bluetooth CRC validation, then replace the Bluetooth CRC tail with the wired
USB zero tail. Unknown or malformed reports fail closed at the Sony identity
gate.

## Scheduling rules

There is exactly one Bluetooth writer. Interactive state is ordered and never
replaced by a later unsent change. Audio pairs may be dropped when stale.
Input forwarding does not wait for output or Opus work. Encoded audio uses a
preallocated bounded drop-oldest queue, while interactive controller commands
use a separate bounded FIFO; therefore an audio burst cannot consume control
slots or hold a trigger/light update behind it. The Bluetooth write occurs
after removing an audio pair and never holds the queue lock. A ready interactive
state may pre-empt audio once; if both remain ready, the following slot belongs
to audio before another state is accepted, preventing starvation without
coalescing distinct controller changes.
