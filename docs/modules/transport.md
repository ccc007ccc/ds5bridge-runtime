# Module: transport

The single writer to the controller: what leaves, in what order, at what rate.

Status: implemented as `crates/ds5-transport` (`Transmitter`), which owns the
write handle, the sequence nibble, the packet counter and the set-state block.
It lives outside `ds5-audio` because it is not an audio concern — rumble,
lights and triggers go through it too, and its hardest problem is the
interaction between them.

## Why there is exactly one writer

Three things are shared by every output report:

* the 4-bit sequence nibble in `byte[1]`;
* the audio packet counter, stepped by one or two depending on report id;
* the 63-byte set-state block, which is a persistent level rather than a
  message.

Two writers would race on all three, and the races are silent: a duplicated
sequence nibble makes the controller think a report was lost, and a stale
state block undoes a change the game just made. One writer makes all three
local variables and the problem disappears.

This is also the one place in the architecture where the firmware's design
survives almost intact, because its constraint — one radio, several producers
with incompatible service requirements — is still ours. What does *not* survive
is how it waited (a 1 ms poll over six sources) and what it counted (baseband
slots, which the kernel now owns).

## The producers and their service requirements

| Producer | Payload | Discipline |
|---|---|---|
| audio | `0x39`, a pair of 10 ms frames | worthless late; bounded queue, drop oldest |
| state | `0x31`, the merged set-state block | unchanged repeats dropped; changed USB reports sent immediately |
| handshake | `0x32`, microphone active flag | edge, plus a keepalive |

**Audio is worthless late.** A pair that missed its moment should be dropped,
not played behind. The first complete pair is sent immediately; there is no
startup prebuffer. Once a burst exists, pacing bends toward a target of three
pairs — about 64 ms — so producer and controller clocks cannot drift apart.

The hard bound is twelve pairs, 256 ms, and it is a burst allowance rather
than a latency target. A delayed producer can catch up with several 512-frame
epochs at once; a bound of two previously discarded most of such bursts and
made the haptics that share `0x39` stutter with the speaker.

The firmware chose 2 because of SRAM. Copying that number looked like taking
its reasoning and was really taking its constraint: a desktop producer burst
can be larger than the firmware's whole queue.

| | pairs | audio held | why |
|---|---|---|---|
| target | 3 | about 64 ms | scheduling and radio slack at ordinary quantum |
| bound | 12 | about 256 ms | finite catch-up burst, plus margin |

**State is persistent, but changed reports are ordered operations.** The merge
retains fields that a partial USB report does not mark valid, and it rejects a
byte-identical repeat after the first application. That removes redundant
`hid-playstation` writes without changing timing visible to a game.

The former implementation copied the firmware's 20 ms
`CONFIG_M61_DS5_USB_OUTPUT_MIN_INTERVAL_MS` gate. That is not valid for this
bridge. DAVE was measured writing an adaptive-trigger state and a following
state about 12 ms apart; the gate replaced the first state with the second
before either reached Bluetooth. Four valid USB `0x02` reports became two
Bluetooth `0x31` reports, both with zeroed trigger effects. A cabled controller
receives both and works.

There is therefore no success-path state timer. Every report that actually
changes the merged block is dispatched before the transmitter accepts the next
message. The 20 ms duration remains only as failure backoff, preventing a dead
hidraw link from becoming a busy retry loop.

**The handshake is an edge with a retry, not a keepalive.** A `0x32` is sent
when the microphone state is unknown or has changed, and then re-sent every
**500 ms** *until the controller answers*. It answers in the only way it can:
by starting to send audio-flagged reports. The retry stops the moment frames
arrive and re-arms only if they stop for a full second.

This one took two attempts to get right, in opposite directions.

The firmware refreshes unconditionally every 500 ms
(`CONFIG_M61_DS5_MIC_STATUS_REFRESH_MS`), and copying that verbatim was wrong:
**every `0x32` makes the controller re-run its audio setup, and its microphone
indicator pulses in step**. At two a second that is a visibly flashing light,
which is precisely what a user reported. The firmware gets away with it only
because its microphone defaults to off, so the path almost never runs.

Removing it outright was also wrong, for the reason it exists: a handshake
dropped by a marginal link would never be retried and the microphone would
silently never start.

Retry-until-answered keeps the property and drops the cost. Measured under
full load — audio, microphone and rumble together — `0x32` runs at **0/s**
once the stream is up, against 2/s for the unconditional version.

## Interactive priority

The firmware allowed a three-report realtime burst before state pre-emption.
That is the wrong trade-off for a host bridge whose first requirement is low
latency for USB output commands: when trigger or classic-rumble state and audio
are both ready, state goes first.

Byte-identical driver updates are suppressed by the state merge, while every
changed update is sent immediately. Sending state does not move the audio
deadline, so the already-ready audio pair leaves on the immediately following
dispatch. Tests assert that priority and the short-lived adaptive-trigger
transition directly.

## What the kernel does that the firmware had to

The firmware counted baseband slots because it owned the radio. We write to a
hidraw descriptor and the kernel owns the L2CAP queue, the ACL scheduling and
the retries. So:

* we do **not** do slot fairness, packet-type selection, or retry accounting;
* we **do** choose which report to build, in what order, and how often;
* we **do** care about packet *size*, because it decides slot cost — see
  `protocol.md` on why `0x39` is worth 552 bytes exactly.

The practical consequence: our scheduler policy is a send-ordering decision,
not baseband arithmetic. Getting it wrong shows up as a rumble that lags rather
than as a missed slot.

## Waiting

The transmitter blocks on the earliest of three things:

* an encoded pair arriving on the audio queue;
* a failed state write becoming eligible for retry;
* the handshake timer.

It computes a deadline from its own state and sleeps until then, and the
encoder wakes it early when a pair lands. It does not poll. The firmware's
1 ms loop existed because that platform had no way to wait on those three at
once; we do.

An earlier version instead woke every 2 ms whether or not there was anything
to do — 500 wakeups a second on a battery-powered handheld for nothing,
inherited from the firmware's codec task. It is gone: `Transmitter::run`
blocks in `recv_timeout` until its earliest deadline, with a 200 ms bound that
is a shutdown guarantee rather than a poll interval.

## Pacing

Audio leaves at the rate its host epochs produce it: one `0x39` per 21.333 ms,
carrying two Opus frames built from two 512-frame epochs. That is 46.875
reports, or 93.75 encoded frames, per second. Sending at 20 ms overfeeds the
controller by about 6.67%, eventually filling and flushing a buffer that is
invisible to the host. The host playback producer and controller playout use
independent clocks, so even the correct fixed interval lets them drift. A prior
host path measured about 1.9 frames per second of difference, enough to fill the
queue in ten seconds and then produce an audible periodic drop.

The interval therefore bends slightly toward whatever holds the queue at its
target depth. The correction is bounded at 2%, far more than the drift and far
too small to hear; it changes the controller's buffer occupancy, not the pitch
of the audio.

## Errors

| Failure | Behaviour |
|---|---|
| write returns an error | count it, do not advance the counters, retry the next slot |
| audio queue full | drop the oldest pair, count it |
| state pending while blocked | keep the newest, send when the slot opens |
| controller gone | the write fails; the bridge tears down and releases the claim |

Nothing here retries in a loop. A controller that has gone away should be
noticed by the input pump, which is already waiting on it.

## Open questions

* How to report a negotiated MTU too small for `0x39`. There is intentionally
  no `0x36` fallback builder: both known implementations use `0x39`, and the
  smaller report costs the same three baseband slots while carrying half the
  audio. What Linux hidraw returns for this failure still needs a controlled
  small-MTU test.
