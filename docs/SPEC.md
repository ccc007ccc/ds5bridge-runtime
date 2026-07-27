# Specification

What gets built, in what order, and how each part is known to be correct. The
architecture document says why; the module documents say how; this says what.

This is the second specification. The first (`SPEC.md.v1`) built the bridge
from nothing and is complete — every stage in it shipped. This one is a
restructuring of what that produced, driven by a module-by-module reading of
the DS5Dongle firmware and by measurements the first spec could not have made
because the thing did not exist yet.

## What the restructuring is for

Three findings, each measured on hardware, each pointing at the same root:

**The audio architecture inherited a microcontroller's shape.** A 1 ms polling
task became a 2 ms polling thread; SRAM-sized queues became latency bugs;
512-frame epochs became a resampler nobody needs. The firmware had reasons for
all of it and we have none of them.

**The wire protocol was under-used.** Sending `0x36` at 100 packets a second
where the firmware sends `0x39` at 50 cost about 80 Hz of input rate and
doubled the stall rate under load, for identical audio.

**The device model does not match the hardware it imitates.** Wrong channel
positions, one sink where there are two, no route model, and the internal
speaker addressed as channel 0 when it is channel 1.

## Decisions closed here

| Question | Decision | Reason |
|---|---|---|
| `0x36` or `0x39` | `0x39`; the `0x36` builder is deleted | same three baseband slots, twice the audio; measured +80 Hz input rate and stalls back to baseline. It was kept for a while as "an MTU fallback", but nothing ever selected it and 552 bytes fits inside L2CAP's default 672, so it was a dead abstraction. The layout stays documented in `protocol.md` |
| Epoch length | 480 frames, decimate by 15 | 512 and its resampler are artefacts of a power-of-two decimation on a divider-less core |
| Speaker channels | follow the jack bit, mono by default | the built-in speaker is mono; coding two channels wastes half a fixed 200-byte budget |
| Audio buffer length byte | 48 | what the firmware ships; 64 is an unreachable fallback we mistook for the value |
| `0x31` rate limit | 20 ms, re-armed on success only | the firmware's `USB_OUTPUT_MIN_INTERVAL_MS`; re-arming on failure halves the rate whenever the link hiccups |
| `0x32` keepalive | retry every 500 ms *until answered*, not unconditionally | the firmware's `MIC_STATUS_REFRESH_MS` copied verbatim made the microphone indicator flash twice a second, because each `0x32` re-runs the controller's audio setup; the firmware got away with it only because its microphone defaults off. Audio frames arriving *are* the answer |
| Buffer bounds | every stage holds one maximum quantum | a bound below it discards the tail of every callback; measured at 8192, a two-pair transmitter queue passed 35 speaker frames a second of 100 |
| Transmitter ownership | one thread owns the write handle, both counters and the state block | they are shared by every report; two writers race silently |
| Idle wakeups | five a second, from shutdown bounds only | the 2 ms thread was inherited from a platform with no way to wait. "Zero" was the wrong target: each audio thread still needs a bounded wait so a stop can be noticed and its claim released. Measured at 5.0/s per thread over 15 s idle, against 500/s before |
| Sinks | two — 4-channel and stereo — plus one mono source | matches what UCM exposes for real hardware, within what pipewire-rs can express |
| Device routes | not attempted | a client stream can never carry `EnumRoute`; reaching it is ~1000 lines of unsafe FFI for a UI affordance the protocol does not need |
| Sample rate | fixed at 48 kHz | the controller's Opus clock; conversion belongs in PipeWire |
| Buffer depth | user-adjustable | it is a latency-versus-robustness choice only the user can make |

## Deliberately not doing

**Slot scheduling.** The kernel owns the L2CAP queue. We choose what to build
and when; it chooses when the radio speaks.

**Porting the firmware's execution model.** Its scheduler solved "one core,
six event sources, no common blocking primitive". We keep its *service
disciplines* — audio is worthless late, state is a level, three-deep burst
fairness — and none of its mechanism.

**A CPU governor, fixed-point maths, cache placement, patched libopus.** All
of it exists because of a 320 MHz core with a 16 KB cache.

**Verifying incoming CRCs.** Noted as an open question in `protocol.md`; the
cost at 650 Hz is unmeasured and the firmware does not do it either.

## Order

Each stage leaves the tree working. Nothing is a flag day, and every stage has
an acceptance condition that is a measurement rather than a judgement.

### Stage A — protocol completion

`0x39` is built and tested; the tag-generation rule is not. Replace literal
tag bytes with `base_id | multiplicity`, and make the audio buffer length a
named constant rather than a literal.

*Correct when:* every tag byte in the crate is produced by the rule, the three
firmware CRC vectors still pass, and `547 + 1 + 4 == 552` is asserted.

### Stage B — extract the transmitter

Take the single-writer role out of the audio engine into its own unit owning
the write handle, the sequence, the packet counter and the set-state block.
Rumble, lights and triggers stop being an audio concern.

Implement the three disciplines: audio bounded and drop-oldest; state
coalesced behind a 20 ms gate re-armed on success; handshake on edge plus a
500 ms keepalive.

*Correct when:* a test drives sixty state updates a second and observes at
most one report per 20 ms slot; a test with a pending state report observes no
more than three consecutive audio reports before it; the counters do not
advance for a report whose write fails.

### Stage C — stop polling

Replace the 2 ms tick with waits: the transmitter sleeps until its earliest
deadline and is woken early by the encoder; the encoder waits on the ring and
is woken by the PipeWire callback.

The wake must be safe from a realtime callback — no lock, no allocation — and
must not be lost if it arrives before the wait. `Thread::unpark` has both
properties because its permit is sticky; a condvar has neither.

The wake must reach the engine from *both* its producers. The PipeWire
callback was wired first; the microphone was not, and an engine woken only by
its 200 ms bound passed exactly forty of every hundred microphone frames — the
ring holds eight, five wakes a second.

*Correct when:* an idle bridge with no audio wakes only on controller traffic
plus its shutdown bounds, measured by `/proc/<pid>/status` voluntary context
switches; and the frame-cadence tests still pass unchanged.

*Measured:* 5.0 wakes/s each for `ds5-audio` and `ds5-transmit` over 15 s
idle, against 500/s for the 2 ms tick. Microphone throughput with nothing
playing: 40/s before the doorbell, 100/s after.

### Stage D — audio pipeline

Remove what the firmware's shape left behind: the epoch/resampler geometry, the
integer sample maths, the backlog bound that discards a callback. Fold to mono
from the jack bit. Pair frames for `0x39`.

*Correct when:* one maximum-quantum callback (8192 frames) loses no frames; a
tone played for sixty seconds at a forced 8192 quantum shows a ring depth that
oscillates rather than grows; `speaker_frames` holds at 100/s with zero drops.

*Measured:* at a forced 8192 quantum, sixty seconds — speaker 101.2/s, drops
0.1/s, microphone 100.0/s. Before: speaker 35.6/s, drops 33.1/s, microphone
47.6/s. The bound that was wrong had moved from the ring to the transmitter's
queue; and the microphone, which nothing woke the engine for, was passing
40/s even with nothing playing at all.

### Stage E — device model

Two sinks with the hardware's channel positions, one mono source, priorities
matching UCM's. Route state derived from byte 53 rather than left implicit.

*Correct when:* `wpctl status` shows two controller sinks and one source; the
4-channel sink reports positions FL, FR, RL, RR; the haptic sink is chosen by
default; plugging a headset switches the encoder to stereo with no client
action.

### Stage F — interface

Buffer depth and the observed sample rate in both front ends, with the
existing i18n discipline: keys in `core`, English and Simplified Chinese key
sets identical, no string in a component.

*Correct when:* changing the buffer depth takes effect without restarting the
bridge; the locale test still proves the two key sets match; the Chinese panel
contains no stray Latin words.

## Standing rules during implementation

**Reflect before adding.** Most of what this spec removes was added by
someone — often me — who was solving a real problem with the wrong mechanism.

**Measure rather than assert.** Every number in this document has a
measurement behind it. Add none that do not.

**Verify rather than assume.** A report the controller ignores is
indistinguishable from one it accepts. Test against the firmware's bytes.

**Fail toward a working controller.** Every stage must leave a user whose
audio is broken with input, rumble and triggers intact.

**No dead abstraction.** The `0x36` path stayed only because an MTU fallback
was thought to be a real case. It was not — no code ever selected it, and the
firmware's own sender is marked `unused` with no call sites — so the builder
and its tests are gone. The two properties they checked that are not specific
to `0x36` (the microphone byte riding in every audio report, and the headset
jack changing only the block id) were ported onto `0x39` rather than dropped.

**Do not port a constraint you do not have.** The single largest source of
error in this project.
