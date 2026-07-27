# Module: audio

The two audio pipelines: application sound and haptics out to the controller,
microphone in from it.

Status: implemented as `crates/ds5-audio`, being restructured against this
document. What is here now works but was assembled while the protocol was
being learned; several of its shapes are inherited from a microcontroller that
had reasons we do not.

Report construction lives in `protocol.md`, send ordering in `transport.md`,
and what the host presents to applications in `device-model.md`. This document
is the middle: what happens to samples between PipeWire and those reports.

## Host endpoint

PipeWire publishes the current application-facing endpoints:

| Endpoint | Channels | Purpose |
|---|---|---|
| `ds5bridge_output` | 4 | speaker/headphones plus the two haptic channels |
| `ds5bridge_speaker` | 2 | stereo speaker/headphone audio without driving the actuators |
| `ds5bridge_mic` | 1 | controller microphone |

The discarded `snd-aloop` experiment is deliberately not part of the design.
It could provide raw PCM names, but not Sony USB identity, `snd-usb-audio`, UCM
routes or jack controls, and it polluted the desktop's audio-device list. Raw
ALSA compatibility will only return if the native USB baseline identifies a
surface that can be reproduced without pretending a loopback card is USB.

## The two pipelines

```
applications ──► PipeWire ──► ring ──► fold + decimate ──► Opus ──┐
                                                                       ├─► 0x39
                                                haptics block ─────────┘

controller ──► 0x31 audio-flagged ──► ring ──► Opus decode ──► ring ──► host source
```

They share nothing but the transmitter and the microphone-active flag. They
are separate threads because they are separate concerns, not because either is
expensive.

Measured on this machine with the `DS5_CODEC_DEBUG` instrument, under audio
and microphone together: **encode p50 133 µs, p99 ~350 µs, worst 704 µs;
decode p50 53 µs, p99 ~140 µs**, against a 10 ms budget. So encode costs
between one and seven per cent of the frame it produces, and the worst sample
seen is still under a tenth. That is the whole reason neither needs
scheduling.

The figure quoted here used to be a flat "about 200 µs" with nothing in the
tree measuring it. It was roughly right at the median and wrong by most of a
factor of two at p99, which is the tail the design actually depends on.

On the firmware these were 3.4 ms and 3.2 ms against the same budget, which is
why that design fused them into one task and scheduled them; here they are
simply concurrent.

## The frame is 10.667 ms of host audio, and everything follows from that

An Opus frame holds 480 samples and is encoded at 48 kHz, so it is natural to
call it 10 ms and feed it 480 host frames. This project did exactly that, and
it was wrong in a way that took a day to find.

**One Opus frame is built from 512 host frames.** Two independent working
implementations agree, and both say so in code rather than in prose:

| | evidence |
|---|---|
| Pico DS5Dongle | `resampler_audio.SetRates(51200, 48000)`, `Prealloc(2, 512, 480)`, `ResamplePrepare(512, 2, ...)` into `ResampleOut(..., 480, 2)` — with the commit note *"将 512 frames 重采样成 480 frames 以解决噪音问题"* |
| Ai-M61 firmware | `resample_epoch_speaker_mono`, an exact 16/15 recurrence over a 512-frame epoch |
| SAxense (haptics only) | a 64-byte block paced at `64 / (3000 * 2)` = 10.667 ms |

So 48 kHz of input yields **93.75** Opus frames a second, not 100, and one
`0x39` — which carries two — leaves every **21.333 ms**, not 20.

The haptic side carries the same ratio. The Pico resamples the actuator pair
with `SetRates(48000, 3000)`; 32 L/R pairs at 3 kHz is 10.667 ms, the same
epoch. Deriving the decimation from the 480-sample Opus frame instead gives
3.2 kHz, which is the identical 6.67% error one stage over.

### Why it was so hard to see

An earlier version of this file removed the epoch and the resampler, arguing
they were artefacts of a microcontroller that preferred a power of two. The
argument was confident and wrong, and nothing on this side of the radio could
contradict it:

* the PCM was continuous — 0 discontinuities, 0 clipped samples, 0 silent
  frames over 25 s of a sine;
* the encoder produced exactly 200 bytes at p50 133 µs;
* decoding our own output back gave 0 breaks and 0 failures;
* the send interval measured p50 20.000 ms, p99 20.4 ms;
* the queue sat pinned at its target;
* `btmon` showed exactly 50 well-formed 552-byte packets a second;
* link quality was 245/255 and the L2CAP MTU was 672.

Every one of those is a measurement of *our* correctness, and every one of
them stayed correct while the controller was being handed 6.67% more audio
than it plays. The surplus accumulates in the controller's own buffer — the
one buffer that cannot be instrumented from here — until it is flushed. That
is what "chopped into segments" was.

It also explains the single lever that had any effect. The audio-buffer-length
byte sizes the reservoir being overfilled, so raising it from 48 to 96 to 160
to 255 lengthens the interval between flushes monotonically and can never
remove one, because the fill rate is constant and positive. Raising it looked
like tuning; it was measuring the leak.

And it explains why changing the *send interval* alone did not help: pacing at
21.333 ms while each frame still carried only 10 ms of audio starves the
controller by the same 6.67% instead of drowning it. Both the interval and the
frame's contents have to move together, which is what an epoch is.


An Opus frame is 480 samples at 48 kHz; Opus has no other legal frame near it.
What was wrong was the sentence that used to follow: *"and the controller
consumes at exactly that rate"*. It does not. It consumes 480 samples per
10.667 ms of host audio, which is what the 512-frame epoch is for.

The decimation follows the epoch, not the Opus frame: 512 / 32 = **16**, every
sixteenth frame, two channels, signed 8-bit, filling the same 64-byte block at
3 kHz. Deriving it from 480 gives 15 and 3.2 kHz, and that was the same error
in the haptic path.

## Speaker path

**Channel layout.** The sink's four channels are speaker left, speaker right,
haptics left, haptics right. Channels 0 and 1 go to the Opus encoder; 2 and 3
are decimated into the haptics block.

**Mono versus stereo.** Applications always receive a stable two-channel
`FL, FR` output. The controller's built-in speaker is mono — the ALSA UCM
profile for real hardware calls it "Internal Mono Speaker" — while the 3.5 mm
jack is stereo. Byte 53 bit 0 of every input report says which is attached,
and the hot path already stores it. Both paths zero-fill `RL, RR`, so ordinary
audio never drives the two haptic actuators.

Coding two channels into a mono speaker splits a fixed 200-byte budget between
a channel that plays and one that does not. So the encoder follows the jack:
`OPUS_SET_FORCE_CHANNELS` to mono when there is no headset, stereo when there
is. It is a control-only change, not a re-creation, so it can be applied per
frame; it early-returns when nothing changed, because reconfiguring a codec
mid-stream is not free.

**Encoder configuration.** The first five rows are the firmware's verified
setup value for value. The last is ours:

| Setting | Value | Why |
|---|---|---|
| rate | 48000 | the controller's clock |
| application | restricted low-delay | forces CELT-only frames, which is what every verified capture uses |
| frame duration | 10 ms | the wire's frame |
| bitrate | 160 kbit/s | 200 bytes per 10 ms exactly |
| VBR | off | the `0x39` slot is fixed at 200 bytes |
| force channels | follows the jack | **ours, not the firmware's** — see below |

The firmware does not use `OPUS_SET_FORCE_CHANNELS` at all. Its
`init_speaker_encoder` computes the channel count up front and passes it to
`opus_encoder_init`, so changing it means creating a new encoder.

That is fine on a device that decides once at startup and wrong for us, because
here the jack can be plugged in mid-stream. Re-creating the encoder would reset
its state and drop the frame it was in the middle of; forcing channels is a
control call on a live encoder, so the switch costs nothing and loses nothing.
The wire result is identical — the TOC declares the same channel count either
way — which is what makes the substitution safe.

The firmware additionally clamps bandwidth and complexity. Those were bought
with quality to fit a 320 MHz core and are deliberately not carried over.

CBR at this bitrate always produces exactly 200 bytes. Anything else means the
encoder is not configured the way the wire format requires, and sending it
would corrupt the block — so it is an error, not a case to handle.

**Haptics conversion.** Every sixteenth frame, both haptic channels, scaled
`sample * 127 / 32768` and clamped to `i8`. That is the firmware's
`haptic_pcm16_to_i8` at unity gain. Its fixed-point rounding carries no wire
meaning — nothing downstream inspects sample values — so working in float and
converting once at the end is equally correct and clearer.

**Pairing.** Two encoded frames and two haptics blocks make one `0x39`. The
first frame of a pair waits for its partner, so the pipeline holds one frame —
10 ms — of extra latency. That is the price of halving the packet rate, and
`protocol.md` explains why it is worth paying.

## Microphone path

Audio-flagged input reports carry one 71-byte Opus frame each, one byte past
the sequence. The hot path pushes them into a ring without decoding; the
decoder thread pulls, decodes to 480 mono samples, and pushes PCM to the
source.

Mono decoder, stock libopus, no patched fast path. The firmware carries a
hand-written TOC parser for a specific packet shape because `opus_packet_parse`
cost measurable microseconds on its core; here it costs nothing and the patch
would only add a way to be wrong.

**Late and missing frames.** A frame that will not decode becomes
concealment, not silence: `opus_decode` with a null packet lets the codec
extrapolate from what it has already played, which sounds like a brief smear
rather than a click. That is wired for a frame that arrives corrupt. A frame
that never arrives at all is *not* detected — doing so would mean tracking the
Bluetooth sequence number across the audio path — so a genuine gap is still a
gap. A source callback that finds the ring short fills the remainder with
silence; it must never wait, because it is PipeWire's realtime thread.

**Enabling is a handshake, not a flag.** The controller sends nothing until it
has been told the host wants audio, by a `0x32` with the microphone-active
byte set. See `transport.md` for the cadence — an edge plus a retry that stops
once the controller answers, because each `0x32` re-runs the controller's
audio setup and pulses its microphone indicator.

## Rings

Two lock-free single-producer single-consumer rings, because one end of each is
a PipeWire realtime callback that may not lock, allocate or block.

Capacity is a latency budget, not a memory one. The binding constraint is
PipeWire's quantum, which here ranges from 256 to 8192 frames: one
maximum-quantum callback delivers 17 of our frames — 170 ms of audio — in one
go. A ring smaller than one callback rejects whole callbacks, and a *backlog
bound* smaller than one callback discards most of every callback. A version
that bounded the backlog at four frames threw away 76% of the audio the moment
the graph moved to a large quantum, and it was audible.

So: capacity comfortably above one maximum quantum, and a backlog bound that
is a genuine latency limit rather than a smoothing parameter.

A full ring drops and counts. It never waits. A dropped audio frame is a
click; a blocked realtime callback is a seized audio server.

Note which end is dropped, because the two stages differ deliberately. A full
*ring* rejects the incoming push — the newest — because the producer is a
realtime callback and making it mutate the reader's end would cost a
compare-and-swap in the one place that must not have one. A full *queue* drops
the oldest, because by then the data is encoded and the oldest pair is the one
whose moment has passed. The ring is not supposed to fill at all: the engine
trims its own backlog first.

**The rule applies to every stage, not just this one.** Fixing the ring's
bound and leaving the transmitter's queue at two pairs moved the same bug one
stage downstream, where it was worse: at a forced 8192 quantum the pipeline
delivered 35 speaker frames a second of the 100 it produced and dropped 33
pairs a second. Haptics ride in the same report, so the motors stuttered with
the speaker. Every buffer between the graph and the radio has to hold one
maximum callback; the one that does not is the one that decides.

The ordinary quantum hides this. At 512 frames a callback is 10.7 ms — one of
our frames — and a two-pair queue is ample, which is why playing a test tone
looked fine while a real application asking for a large buffer stuttered
badly. Testing at the default quantum tests the case that was never broken.

## The doorbell

The engine sleeps until a producer wakes it. Two producers do: the PipeWire
process callback after pushing PCM, and the input hot path after pushing a
microphone frame. Both share one `Waker`, because both are waking the same
thread for the same reason.

The microphone half was missing at first, and the shape of the failure is
worth keeping. Nothing woke the engine for microphone frames, so it found
them on its 200 ms shutdown bound — five wakes a second against a ring holding
eight frames, which is forty frames a second through a hundred-frame stream.
That is exactly what it measured: 40/s, with nothing playing. Sixty per cent
of the microphone was being discarded in ordinary use, and the arithmetic
predicted the measured number to the frame.

A wake must be safe from a realtime callback and from a hot path with a
microsecond budget. `Thread::unpark` is both — an atomic swap and, only if the
target is actually parked, a futex wake — and its permit is sticky, so a wake
arriving before the wait is not lost.

## Two clocks

Ours is `CLOCK_MONOTONIC`; PipeWire's is the graph's. They are nominally the
same rate and are not, measured here at about 1.9 frames per second of drift —
enough to fill the queue in ten seconds and then drop a frame every few
seconds afterwards, which is a click on a timer.

Rate-matching rather than free-running fixes it: the send interval bends
slightly toward whatever holds the queue at its target depth, bounded at 2%.
That is far more than the drift and far too small to hear, because it moves
the controller's buffer occupancy rather than the pitch.

## What must not be carried from the firmware

Recorded because each of these was already ported once, or nearly:

| Firmware | Why it exists there | Here |
|---|---|---|
| 512-frame epochs, 512→480 resampler | controller consumption rate and haptics geometry | retained: 512-frame epochs, decimate by 16 |
| DSP intrinsics and hand-unrolled sample loops | no cheap float path | stock libopus, plain loops |
| Static codec state, size asserts, cache placement | no heap in the realtime path | ordinary allocation |
| Queue depths of 2 and 32 | SRAM budgets | depths from latency |
| The D4 Opus fast path patch | microseconds mattered | stock libopus |
| Word-aligned copy tricks, alias types | E907 unaligned-access penalty | a plain copy |
| The dead pre-epoch pipeline behind `unused` | kept for A/B | do not port |
| A 1 ms codec task polling for work | no way to wait on two queues | wait on the ring |

The last row is the one that survived into this project and should not have:
it was the direct ancestor of an audio thread that woke 500 times a second
whether or not there was any audio. Both threads now wait — the engine on its
doorbell, the transmitter on its earliest deadline — and an idle pipeline
wakes about five times a second, on the shutdown bound alone.

## Failure

| Failure | Behaviour |
|---|---|
| PipeWire unreachable | audio off, everything else works, status says why |
| encode produces the wrong size | count, drop the frame, continue |
| decode fails | count, conceal, continue |
| microphone frame never arrives | not detected; the gap is silence |
| ring full | reject the incoming push — the *newest* — and count it |
| transmitter queue full | drop the *oldest* pair, count it |
| controller has no headset | mono, automatically, from the jack bit |

## Open questions

* Whether a frame that never arrives is worth detecting. Concealing a corrupt
  frame is wired and costs nothing; concealing a *missing* one needs the
  Bluetooth sequence number carried through the audio path, and how often that
  happens has not been measured.
* Whether the haptics decimation should filter rather than pick every
  sixteenth sample. The firmware picks, and the actuators are heavily
  band-limited anyway, but nobody has listened for aliasing.
* Whether the encoder should be re-created rather than reconfigured on a jack
  change. Reconfiguring is cheaper and appears seamless; a re-creation would
  reset the codec's history, which may or may not be audible at the moment of
  plugging in.
