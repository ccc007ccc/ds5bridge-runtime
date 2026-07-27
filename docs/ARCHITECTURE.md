# Architecture

A userspace bridge that takes a Bluetooth DualSense away from the rest of the
system and republishes it as a wired one, carrying input, rumble, adaptive
triggers, HD haptics, the speaker and the microphone.

This is the second architecture this project has had. The first was assembled
while the protocol was still being learned, and its audio design in particular
grew by accretion. This one is written from a module-by-module reading of the
DS5Dongle firmware — the only verified description of the DualSense wire
protocol we have — and from measurements on real hardware. The first is kept
as `ARCHITECTURE.md.v1` because several of its decisions were right and the
reasons are worth not losing.

## What problem this solves

`hid-playstation` already gives buttons, sticks, gyro, touchpad, rumble and
battery over Bluetooth. Two things are missing and cannot come from the kernel:
the controller's speaker, headset jack and microphone, carried as Opus frames
in the proprietary `0x32`/`0x36`/`0x39` reports; and HD haptics, which ride in
those same reports.

There is also a compatibility gap. Over Bluetooth the controller reports as
`0x31` (78 bytes); wired it reports as `0x01` (64 bytes). Games that read the
DualSense directly often handle only the wired format, and Steam Input's
normalisation flattens the controller into an Xbox-shaped pad, losing adaptive
triggers. Publishing a wired-looking device keeps the full feature set without
asking anything of the game.

## Native USB backend

UHID cannot create a shared USB parent or a host-side `snd-usb-audio` card. An
kernel backend is therefore developed and released from the separate
`ds5bridge-kernel` repository. It supplies only a virtual high-speed HCD/UDC
transport, including isochronous support; Bluetooth, Opus and DualSense policy
stay in this userspace repository. The repository boundary, safety model and
delivery order are in `docs/KERNEL_BACKEND.md` and `docs/ROADMAP.md`; module
implementation contracts live in the sibling `ds5bridge-kernel` repository.
The current Stage 7 module proves generic EP0, bidirectional
interrupt HID, four-channel high-speed ISO OUT and two-channel high-speed ISO IN
concurrently on one non-Sony composite fixture, including USB bandwidth,
teardown and recovery gates. Native Sony/UAC1 composition is the next integration
stage. The module is required for native USB compatibility but is never a
boot-critical dependency.

## The firmware is a specification, not a template

The firmware runs on a BL616: one core at 320 MHz, a 16 KB two-way data cache
on an 80 MHz bus, no heap in the realtime path. Almost every structural
decision in it follows from that, and copying those decisions onto a
multi-core desktop CPU reproduces the constraints without the reason.

This distinction runs through the whole document, so it is worth stating once
with examples:

| From the firmware | Kind | Here |
|---|---|---|
| `0x39` layout, tag masks, CRC seed `0xA2` | **protocol** | reproduced byte for byte |
| 10 ms frames, the `0x32` microphone handshake | **protocol** | reproduced exactly |
| One 1 ms task polling six sources | platform | blocking waits, no poll loop |
| 512-frame epochs and a 512→480 resampler | platform | 480-frame frames, no resampler |
| DSP intrinsics, hand-unrolled sample loops | platform | stock libopus, plain loops |
| Queue depths sized for SRAM | platform | depths sized for latency |
| A CPU-frequency governor | platform | nothing to govern |

The measurement that settles the second column: the firmware spent about
3.4 ms encoding and 3.2 ms decoding per 10 ms frame — roughly 66% of its core,
and memory-bound rather than compute-bound. The same work here costs 133 µs
and 53 µs at the median, 350 µs and 140 µs at p99 — under 5% of one core of
many, measured rather than assumed. Every accommodation the firmware
made for that budget is not merely unnecessary here; it is a source of bugs,
because it trades clarity for cycles nobody is short of.

## Why the firmware is single-threaded, and why we are not

The firmware has one task that, every millisecond, checks six unrelated
sources: the epoch store, two ring buffers, a mailbox, a retry timer and the
USB pump. That is not a design, it is what you write when the platform offers
no way to wait on those six things at once — its own analysis says exactly
that.

We have that way. So the shape here is not one loop that visits everything but
a set of concurrent units that each own something, wait on it, and hand work
onward through a queue with a stated discipline. Concurrency here is not for
throughput; there is throughput to spare. It is so that no unit's latency can
be inflicted on another's.

The rule that makes this tractable: **every mutable thing has exactly one
owner, and crossing an ownership boundary means going through a queue whose
discipline is written down.** Not a lock. A lock would let a slow encode delay
a controller write, which is precisely the coupling the firmware suffered from
and had to schedule its way out of.

```
                    ┌─────────────────────────────────────────┐
   Bluetooth        │  input pump                             │
   controller ─────►│    owns: controller read, uhid write    │──► uhid
   (hidraw)         │    the hot path; nothing else here      │    (games)
                    └────────┬────────────────────────────────┘
                             │ mic frames (SPSC ring), jack byte (atomic)
                    ┌────────▼────────────────────────────────┐
                    │  engine   owns: BOTH Opus codec states  │──┐
                    │   one thread, two directions            │  │ mono PCM
                    └────────▲────────────────────────────────┘  │
                             │ 4-channel PCM (SPSC ring)          │
                    ┌────────┴────────────────────────────────┐  │
   applications ───►│  graph        owns: sink + source       │◄─┘
   (PipeWire)       │               streams, RT callbacks     │
                    └─────────────────────────────────────────┘
                             │ encoded pairs (bounded, drop-oldest)
   uhid output ────►┌────────▼────────────────────────────────┐
   (rumble, LEDs,   │  transmitter                            │──► Bluetooth
    triggers)       │    owns: controller write, sequence,    │    controller
                    │          packet counter, state block    │
                    └─────────────────────────────────────────┘
```

Six units counting the control-socket threads, which are not drawn. Five of
them do one thing. The sixth, the transmitter, is where the difficulty lives.

Encode and decode share one thread — `ds5-audio` — rather than getting one
each. They are opposite directions of the same codec concern, neither is
anywhere near expensive enough to need its own core (see the measured table
below), and one thread means one doorbell and one place that owns both codec
states. An earlier version of this document drew them as two units; the code
never had them.

## The units

### Input pump — the hot path

Waits on the controller's hidraw descriptor, parses each report, writes the
wired form into uhid. Measured at 25–50 µs p99 added latency against a
controller delivering ~650 distinct reports a second — 322 bursts a second of
just over two reports each, about 15 µs apart inside a burst and 2.84 ms
between them. Distinct is meant literally: over six seconds of capture, no two
consecutive reports were byte-identical.

It owns the controller's read handle and the uhid write handle; nothing else
may touch them. It allocates nothing, takes no lock and logs nothing. Its only
outward effects are two lock-free stores: microphone frames into a ring, and
the status byte into an atomic.

Nothing about audio may ever appear on this path. A dropped audio frame is a
click; a delayed input report is a controller that feels broken.

### Graph — PipeWire

Owns the sink and source streams and runs PipeWire's realtime callbacks. Those
callbacks may not lock, allocate or block, so they do one thing: move bytes
through an SPSC ring. A full ring drops and counts; it never waits.

The device model this presents is not a design choice — it is a reconstruction
of what a real DualSense produces on Linux, and is specified separately in
`modules/device-model.md`. The short version: a real controller yields one
ALSA card whose UCM profile splits a 4-channel plane into six user-visible
devices, and the host has no card and no UCM, so it must synthesise the *end
result* of that chain rather than its input.

### Encoder and decoder

Each owns one libopus state and nothing else. They are separate units from the
transmitter for one reason: on the firmware, encode and transmit shared a
core, so a 3.4 ms encode was 3.4 ms the radio went unserviced, and the
scheduler existed partly to manage that. Here they are simply concurrent and
the coupling becomes a queue.

Stock libopus, float input, no patched fast paths, no static state sizing.

### Transmitter — the only writer

Everything the host sends to the controller leaves through here, because the
output reports are not independent:

* one 4-bit sequence nibble is shared by every report id;
* an audio packet counter is shared by the audio-carrying reports;
* the 63-byte set-state block is a persistent level that reports carry, and
  only its newest value is ever correct.

Two writers would race on all three. One writer makes them local variables.

## What the transmitter must guarantee

The firmware's scheduler arbitrated one radio between three producers with
incompatible service requirements. We inherit the requirements even though the
kernel now owns the L2CAP queue and the baseband slots.

**Audio is worthless late.** A pair of 10 ms frames that misses its moment is
dropped, not queued. The queue *targets* one pair — 20 ms — and the rate
matching below holds it there. The hard bound is twelve pairs, 240 ms, and it
is not a latency target but a burst allowance: PipeWire may hand over a whole
maximum quantum at once, 170 ms of audio in one callback, and a bound below
that discards the tail of every burst. Chosen for latency at the target and
for the graph's cadence at the limit; never for memory.

**State is a level, not an event.** `hid-playstation` re-sends its output
report on every change, which during a rumble effect is constantly. Only the
newest merged block is correct, so changes coalesce into the next slot.
Sending one report per change floods a link already carrying audio and makes
both the rumble and the speaker stutter — measured, then fixed.

**Neither may starve the other.** The firmware's rule, which is
platform-agnostic and worth keeping: at most three consecutive realtime sends
before a pending state report pre-empts, the burst counter cleared only by a
successful state transmission. The slot arithmetic underneath it is not ours
to do.

**Airtime is the scarce resource, and it is quantised.** BR/EDR rounds every
packet to 1, 3 or 5 baseband slots, and while the central transmits the
peripheral cannot. A `0x36` (403 ACL bytes) and a `0x39` (552) occupy the same
three slots, so pairing frames into `0x39` halves the airtime audio costs for
identical sound.

Measured, switching `0x36` → `0x39`:

| | `0x36` | `0x39` |
|---|---|---|
| input rate, microphone only | 460 Hz | 571 Hz |
| input rate, everything at once | 422 Hz | 502 Hz |
| stalls under full load | 11.8/s | 6.8/s — the idle baseline |

552 is exactly the 3-DH3 payload limit. One byte more spills to five slots and
undoes the whole benefit; a test fails if the arithmetic ever stops working
out.

## Waiting, not polling

The firmware polled because it had to. Here every unit blocks on the thing it
is waiting for:

| Unit | Waits on |
|---|---|
| input pump | the controller descriptor, 100 ms slice |
| event pump | the uhid descriptor, same slice |
| graph | PipeWire's own loop |
| encoder | the PCM ring, woken by the graph callback |
| transmitter | the earliest of: an encoded pair, the state slot opening, a handshake |
| control clients | the socket, with a read timeout |

The 100 ms slices are a shutdown bound, not a poll interval: a controller that
has gone silent must still let its thread be joined, because the udev claim is
released on that path, and a stranded claim leaves the user's controller
invisible with nothing on screen to explain it.

**Idle cost is an acceptance test.** An idle bridge with no audio should wake
only when the controller sends something. The implementation this document
replaced woke 500 times a second regardless — inherited directly from the
firmware's 1 ms codec task, and a defect rather than a design. It is now about
five a second, from the shutdown bounds alone.

## Failure is a first-class outcome

| Failure | Behaviour |
|---|---|
| PipeWire unavailable | input, rumble and triggers still work; status says why |
| encode or decode error | count, drop the frame, continue |
| queue full | drop the oldest, count; never block a producer |
| controller disconnects | destroy the virtual session, retain the address-scoped claim, wait for the controller to initiate its return, then re-assert and rebuild |
| daemon killed | the kernel destroys the uhid device; `/run` is tmpfs |

The first row is the important one. Audio is why this project exists, but a
user whose session has no PipeWire should still get a working controller.

## Taking the controller away

Two mechanisms, because there are two kinds of consumer and neither mechanism
reaches both. Specified in `modules/access.md`; the summary:

* **Programs that open the device** are stopped by revoking the ACL. This
  covers Steam and games.
* **The compositor** is not, because logind opens seat devices as root and
  passes the descriptor to it — permissions never enter that path. libinput is
  stopped by clearing `ID_INPUT*`, which is what tells it the device is a
  touchpad at all.

Neither reaches a descriptor that is *already* open, because Unix checks
permission at `open` and never again. For that there is a third mechanism:
unbinding and rebinding the HID driver destroys the nodes and every descriptor
onto them. The Bluetooth link belongs to BlueZ and is untouched, so the
controller neither disconnects nor needs waking.

The ordering is not obvious and matters: install the rule, *then* recycle the
nodes, so the new ones are born hidden.

## Where the numbers live

Nothing in this document is a target. Each figure has a measurement behind it,
and the ones that constrain the design are:

| Quantity | Value | Where it binds |
|---|---|---|
| input reports | ~650 Hz, as 322 bursts/s of 2.02 reports | telemetry buckets, hot-path budget |
| inside a burst | median 14.8 µs, p90 34 µs | the bottom histogram bucket is "inside a burst" and nothing finer |
| between bursts | median 2.84 ms | what link quality is actually read from |
| bridge-added latency | 25–50 µs p99 | the budget everything else is measured against |
| Opus encode | p50 133 µs, p99 350 µs, worst 704 µs | why encode need not be scheduled |
| Opus decode | p50 53 µs, p99 140 µs | why the microphone costs nothing |
| microphone frame | TOC `0xD4` — CELT superwideband, stereo, 10 ms | every frame on the link; the fixture that said `0xB0` was a firmware benchmark input |
| controller write | 4–7 µs, 51 µs worst | why the transmitter is not the bottleneck |
| PipeWire quantum | 256–8192 frames | ring capacity, backlog bounds |
| one max quantum | 17 frames, 170 ms of audio | every buffer between the graph and the radio must hold one |
| a queue bound below it | 35 speaker frames/s of 100, 33 pairs/s dropped | measured at a forced 8192 quantum, and audible on speaker *and* motors |
| engine wakes when idle | 5/s | why a microphone ring of 8 frames passed exactly 40/s until a doorbell was added |
| `0x39` on the wire | 552 bytes = exactly 3 slots | why frames are paired |

## Standing rules

Carried from the first architecture, all of them earned:

**Reflect before adding.** Every module here replaced something simpler that
turned out to be wrong. Prefer deleting a mechanism to adding one beside it.

**Measure rather than assert.** "That should be fast enough" has been wrong
three times in this project.

**Verify rather than assume.** A report the controller ignores looks identical
to one it accepts: no error, no log, nothing happening. Test against the
firmware's bytes, not against our own encoder.

**Fail toward a working controller.** Every error path ends with the user able
to use their controller, even if nothing else works.

**No dead abstraction.** If nothing calls it, delete it.

**Do not port a constraint you do not have.** The largest single source of
error in this project has been reproducing the firmware's shape without its
reasons.
