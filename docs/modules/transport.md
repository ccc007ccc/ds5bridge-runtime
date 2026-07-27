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
| state | `0x31`, the merged set-state block | level, not event; latest wins, coalesced |
| handshake | `0x32`, microphone active flag | edge, plus a keepalive |

**Audio is worthless late.** A pair that missed its moment should be dropped,
not played behind. The queue *targets* one pair — 20 ms — and the pacing below
holds it there.

The hard bound is twelve pairs, 240 ms, and it is a burst allowance rather
than a latency target. PipeWire may deliver a whole maximum quantum in one
callback: 8192 frames is 170 ms of audio arriving at once and then nothing for
170 ms. A bound below that throws away the tail of every burst, which is
exactly what a two-pair bound did — measured at a forced 8192 quantum, 35
speaker frames a second reached the controller of the 100 produced, with 33
pairs a second dropped, and the haptics that ride in the same report stuttered
with them.

The firmware chose 2 because of SRAM. Copying that number looked like taking
its reasoning and was really taking its constraint: on a host, the producer's
callback can be larger than the whole queue.

| | pairs | audio held | why |
|---|---|---|---|
| target | 1 | 20 ms | latency the player feels between action and sound |
| bound | 12 | 240 ms | one maximum-quantum callback, plus margin |

**State is a level.** `hid-playstation` re-sends its output report on every
change, which during a rumble effect is continuous. Only the newest merged
block is ever correct, so changes coalesce into the next slot. An
implementation that sent one report per change flooded a link already carrying
audio and made both the rumble and the speaker stutter — measured on hardware,
then fixed.

The firmware's gate: a `0x31` may leave at most every **20 ms**, and the timer
re-arms only on a *successful* send (`CONFIG_M61_DS5_USB_OUTPUT_MIN_INTERVAL_MS`).
Re-arming on failure would silently halve the rate whenever the link hiccuped.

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

## Fairness

The rule, from `m61_bt_tx_scheduler.c`, and the one part of the scheduler that
is entirely platform-independent:

> At most **three** consecutive realtime sends before a pending, eligible
> state report pre-empts. The burst counter is charged even on a dropped send,
> and cleared only by a *successful* state transmission.

Charging on drop is what stops a failing audio path from starving state
forever; clearing only on success is what stops a failing state path from
being starved by audio.

Stated as an invariant a test can check:

> If a state report is pending and eligible, no more than three audio reports
> may be transmitted before it.

## What the kernel does that the firmware had to

The firmware counted baseband slots because it owned the radio. We write to a
hidraw descriptor and the kernel owns the L2CAP queue, the ACL scheduling and
the retries. So:

* we do **not** do slot fairness, packet-type selection, or retry accounting;
* we **do** choose which report to build, in what order, and how often;
* we **do** care about packet *size*, because it decides slot cost — see
  `protocol.md` on why `0x39` is worth 552 bytes exactly.

The practical consequence: our equivalent of the scheduler's burst limit is a
send-ordering decision, not a timing one. Getting it wrong shows up as a
rumble that lags rather than as a missed slot.

## Waiting

The transmitter blocks on the earliest of three things:

* an encoded pair arriving on the audio queue;
* the state slot opening, when a state change is pending;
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

Audio leaves at the rate the controller consumes it: one `0x39` per 20 ms,
carrying two 10 ms frames. Two clocks are involved and they are not the same
clock — ours is `CLOCK_MONOTONIC`, PipeWire's is the graph's — so a fixed
interval lets them drift. Measured at about 1.9 frames per second on this
machine, which fills the queue in ten seconds and then drops a frame every few
seconds thereafter: an audible click on a timer.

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

* The `0x36` fallback path exists for links whose negotiated MTU cannot carry
  a `0x39`, but nothing currently reads the MTU. The firmware checked it
  explicitly and returned `-EMSGSIZE`. What a Linux hidraw write does with an
  oversized report on a small-MTU link is untested.
* Whether the burst limit is observable at all now that the kernel owns
  scheduling. It costs almost nothing to implement and the firmware's reason
  for it is sound, but a measurement showing it matters would be better than
  an argument.
