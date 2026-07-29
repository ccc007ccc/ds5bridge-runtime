# Module: audio

`ds5-audio` carries native USB playback/capture, DualSense speaker Opus, HD
haptics and microphone Opus. It has one production backend: the gadget-side
ALSA PCM created by the native USB composite.

## Topology

```text
host application
  -> snd-usb-audio playback (4ch S16LE/48 kHz)
  -> gadget-side ALSA capture
  -> PCM ring
  -> codec engine
  -> transmitter
  -> Bluetooth report 0x39
  -> speaker/headset + two haptic actuators

Bluetooth microphone Opus
  -> hook Unix datagram side channel
  -> microphone ring
  -> codec engine
  -> mono PCM ring
  -> gadget-side ALSA playback (duplicated to 2ch)
  -> snd-usb-audio capture
  -> host application
```

The plumbing card has the fixed ALSA id `DS5BridgeInt` and is marked
`ACP_IGNORE`/`PULSE_IGNORE`; only the host-side Sony USB card belongs in the
desktop audio graph.

## USB planes

| Direction | Channels | Positions | Format |
|---|---:|---|---|
| playback | 4 | FL, FR, RL, RR | S16LE, 48 kHz |
| capture | 2 | FL, FR | S16LE, 48 kHz |

Playback channels 0/1 are ordinary audio. Channels 2/3 are the left/right
haptic actuators. Microphone PCM is mono internally and duplicated into the two
raw UAC capture channels; Sony UCM selects the normal mono Mic route.

## Speaker and haptics encoding

One engine epoch consumes 512 four-channel host frames. The front pair is
converted to the controller speaker/headset Opus frame. Every sixteenth rear
sample produces 32 left/right haptic pairs, filling the 64-byte 3 kHz haptics
block. Two epochs are paired into one Bluetooth `0x39` report.

Default report cadence is 21,333 microseconds. The transmitter bends cadence
slightly around its target queue depth to follow independent host and controller
clocks. It drops audio that is already stale; it never delays current trigger,
rumble or LED state behind old sound.

## Microphone

The BlueZ hook owns the proprietary Bluetooth receive point and forwards fixed
Opus frames through an address-scoped mode-0600 Unix datagram socket. The
receiver records frames in a small SPSC ring and wakes the codec engine. Decode
failure produces concealment/silence and telemetry; it never blocks input.

The gadget-side playback PCM is configured with a period no larger than one
microphone frame and a buffer no larger than two. When the USB host was not
capturing, resume discards old speech and begins from at most the newest frame.

## Controls and gain

The internal `PCM` mixer exposes the UAC Feature Unit requests:

- capture-side controls correspond to host playback (speaker/haptics);
- playback-side controls correspond to host microphone capture.

Mute is applied immediately. The dB value is observed but not multiplied into
PCM: a cabled DualSense applies its native volume in controller firmware, and a
second software multiplier incorrectly attenuates the haptic pair.

Bridge-owned calibration is separate and explicit:

- speaker left/right;
- haptics left/right;
- microphone.

It uses integer millibels, fixed-point scaling and saturating output. Every
channel defaults to `0 mB`; this unity path does not alter samples.

## Ownership and health

The audio object owns:

- both ALSA PCM workers and the mixer-control worker;
- one Opus encoder/decoder engine thread;
- the single Bluetooth output transmitter;
- bounded speaker and microphone rings.

Every component is mandatory. Synchronous ALSA configuration must succeed
before USB identity is connected. If any worker later stops, `NativeSession`
becomes unhealthy and removes the entire USB parent. There is no best-effort
audio mode.

## Runtime controls

The daemon can change all of the following without rebuilding or re-enumerating
USB:

- audible output route: follow the jack, force the built-in speaker, force the
  headset jack, or off;
- HD haptics independently on/off and a 100-200% master gain;
- microphone permission and source: follow the jack, built-in array, headset,
  or off;
- controller speaker hardware gain and adaptive-trigger feedback reduction;
- controller buffer byte, report interval and five per-channel calibration
  trims.

Hardware gain and trigger reduction use `0` as automatic: the latest value
requested by the host remains unchanged. Nonzero settings override only their
documented controller fields in a copy of the current game state, so changing a
preference cannot erase a pending trigger, rumble, LED or mute command.
Automatic microphone routing follows the same ownership rule; a forced source
changes `MicSelect`, while automatic reveals the latest host/controller state.

A self-test tone bypasses host playback and checks codec/radio output; the rumble
self-test checks the state-output path. These are diagnostics, not alternate
application endpoints. All user controls are persisted by the daemon and shared
by both front ends.

The user microphone switch is permission, not a permanent radio stream. The
effective state is `allowed && USB capture alt 1`; a kernel UAC event wakes the
daemon and the measured event-to-successful-`0x32` path is tens of microseconds.
The controller's first 10 ms Opus frame is separate from that control latency.

Speaker and haptic channels are gated independently before encoding. Turning
audible output off does not stop HD haptics, and turning haptics off does not
mute the speaker or headset. The complete stream drains only when both are off.
Packets remain demand-driven: no active PCM means no `0x39`.
The first standard report needs two 512-frame USB epochs, about 21.33 ms of
source audio. A `0x36` can carry one epoch, but costs the same three Bluetooth
baseband slots while carrying half as much; using it continuously nearly
doubles radio airtime, while using it once leaves the following pair cadence
misaligned. The bridge therefore keeps the bandwidth-efficient `0x39` path and
does not add a software prebuffer before its first complete report.

## Tests

Unit tests cover codec sizes, epoch/haptics geometry, ring framing, backlog
bounds, mono-to-stereo microphone mapping, exact unity gain, saturation,
transmitter queue policy and control-handle wakeups. VM and hardware tests must
add full-duplex UAC traffic, active teardown, simultaneous haptics/speaker and
comparison with a cabled controller.
