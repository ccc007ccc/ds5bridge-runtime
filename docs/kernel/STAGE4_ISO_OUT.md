# Stage 4 ISO OUT transport contract

## Purpose

Stage 4 adds high-speed isochronous OUT transport to the paired virtual
controller. Its acceptance path carries four interleaved `S16_LE` channels at
48 kHz from a host-side ALSA playback stream into a gadget-side ALSA capture
stream. This is the packet direction used by the native DualSense speaker and
voice-coil outputs.

This stage proves the controller transport. It does not claim Sony USB
identity, native DualSense Audio Class descriptors, microphone ISO IN, explicit
feedback, or full-duplex bandwidth. Those remain later gates.

## Upstream UAC1 limitation

Linux v6.16.12 `usb_f_uac1` fixes both audio endpoint descriptors to a
200-byte `wMaxPacketSize` in `UAC1_OUT_EP_MAX_PACKET_SIZE`. ConfigFS exposes
channel mask, sample rate, sample size and request count, but does not expose
that packet limit.

The native DualSense playback endpoint requires:

```text
4 channels * 48000 frames/s * 2 bytes / 1000 intervals/s = 384 bytes/interval
native wMaxPacketSize = 392 bytes
native high-speed bInterval = 4 = one interval per 8 microframes = 1 ms
```

Consequently, the in-tree UAC1 function cannot truthfully describe or carry
the native four-channel stream. Configuring `c_chmask=0x33` changes the channel
descriptor but leaves the endpoint at 200 bytes and silently caps the host
bandwidth. It is not an acceptable Stage 4 fixture or product implementation.

The Stage 4 transport fixture therefore uses the in-tree UAC2 function with an
adaptive OUT endpoint. UAC2 calculates a sufficient packet size from the
channel count, rate and sample size, and adaptive mode avoids adding an ISO IN
feedback endpoint before Stage 5. USB isochronous packet handling is class
independent, so this exercises the same HCD/UDC data path and target packet
size. A project-owned UAC1 gadget function must reproduce the recorded native
descriptors before native Sony identity can be enabled. Passing this stage is
not evidence that UAC2 is a product substitute for that function.

## Fixed fixture

The acceptance test creates exactly one ConfigFS gadget named
`ds5bridge_stage4_test`:

| Field | Value |
|---|---|
| USB version and speed | USB 2.00, high speed |
| VID:PID | `1d6b:0106` |
| device version | `4.00` |
| manufacturer | `ds5bridge project` |
| product | `Stage 4 ISO OUT fixture` |
| serial | `stage4-fixture` |
| function | Linux ConfigFS `uac2.usb0` |
| host playback | 4 channels, `S16_LE`, 48 kHz |
| gadget capture | 4 channels, `S16_LE`, 48 kHz |
| channel mask | `0x33` (front L/R and surround L/R) |
| synchronization | adaptive OUT; no feedback endpoint |
| high-speed interval | `bInterval=4`, one packet per millisecond |
| expected payload | 384 bytes per packet |
| maximum payload | 392 bytes, one transaction per interval |
| queued gadget requests | 8 |

All mute and volume feature units are disabled in this fixture so that it has
one Audio Control interface, one Audio Streaming interface and exactly one ISO
OUT endpoint. The test rejects any unexpected ISO IN endpoint.

The fixture uses a non-Sony identity. Loading `hid-playstation`, publishing
`054c:0ce6`, and composing HID are not part of this gate.

## Endpoint and interval rules

Stage 4 advertises ISO capability only on a generic OUT endpoint. Endpoint
autoconfiguration assigns the fixture endpoint address `0x01`; the controller
does not hard-code a class driver or inspect audio descriptors. High-bandwidth
multiplier transactions are rejected until their request semantics have a
separate contract.

For high-speed ISO URBs, `urb->interval` is already expressed in 125 us
microframes. The scheduler retains the Stage 3 absolute `CLOCK_MONOTONIC`
microframe clock and applies these rules:

1. A new endpoint phase begins one interval after the first URB is submitted.
2. `urb->start_frame` reports the scheduled start as a 14-bit high-speed
   microframe value; full-speed uses an 11-bit frame value.
3. All queued URBs for one endpoint share that phase and remain FIFO ordered.
4. One due opportunity consumes at most one `iso_frame_desc[]` entry.
5. A descriptor whose service slot was missed becomes terminal with `-EXDEV`,
   zero `actual_length`, and increments `urb->error_count`.
6. A due packet with no queued gadget request is also terminal with `-EXDEV`;
   it is never NAKed, retried or shifted into a later interval.
7. A successful packet records its own copied length and status, and adds that
   length to `urb->actual_length`.
8. The host URB is returned with status zero only after all packet descriptors
   are terminal. Per-packet ISO errors remain in the descriptors and
   `error_count`, as expected by usbcore.
9. Unlink and disconnect override the aggregate completion status and return
   the URB promptly without waiting for its next periodic deadline.
10. A late callback never sends several old audio packets as a burst. It marks
   old slots missed and services no more than the newest due packet.
11. The periodic phase advances from its prior absolute value, so callback and
    userspace latency cannot make USB time drift.

Only ISO OUT is accepted in Stage 4. An ISO IN URB is rejected until Stage 5
defines its empty-packet, request and capture semantics.

## Gadget request rules

The gadget endpoint receives one USB packet into the oldest queued
`usb_request`. A successful packet is a request boundary even when shorter than
`req->length`, matching `u_audio`'s one-request-per-interval model. Completion
removes the request under the controller lock and invokes
`usb_gadget_giveback_request()` after dropping the lock.

If the host descriptor exceeds the remaining request buffer, the controller
copies only the safe prefix and completes the gadget request with
`-EOVERFLOW`. Descriptor length and endpoint maximum packet size are validated
before scheduling, so this path is a defensive boundary rather than a normal
audio flow.

No gadget request exists when an alternate setting is inactive. Starting host
playback activates the streaming interface and `u_audio` queues requests before
the first packet deadline. An inactive or stalled gadget ALSA reader does not
remove those requests: `u_audio` continues draining USB into its circular PCM
buffer, and the host stream must remain bounded.

## ALSA device selection

The test never uses a global card number or the first matching name.

The host card is selected only when its sound device has the fixture's exact
USB sysfs device as an ancestor. The gadget card is selected from the ALSA card
created by the owned `uac2.usb0` function and is required to be absent before
the fixture is bound. Both selected PCM devices must advertise exactly
`S16_LE`, four channels and 48 kHz through their hardware interfaces.

The gadget UAC capture PCM has no clock until the host selects its streaming
alternate setting. The exact-content test therefore starts a saved,
deterministic host pattern, waits until ISO URBs are active, and then starts
gadget `arecord`. The captured prefix is located uniquely within the longer
source and the entire continuous region is compared byte-for-byte and by
SHA-256. Conversion, resampling and PipeWire are not in this transport test.

## Acceptance gate

Stage 4 is accepted only when all of the following pass on the exact target
kernel:

* all Stage 1 lifecycle/failpoint, Stage 2 enumeration and Stage 3 HID tests
  still pass;
* the fixture enumerates at high speed with one ISO OUT endpoint, endpoint
  address `0x01`, `bInterval=4`, four channels and a sufficient maximum packet;
* host and gadget hardware PCM nodes are selected through owned sysfs identity,
  never by incidental card number;
* at least 60 seconds of four-channel 48 kHz `S16_LE` data round-trips with
  exact length and content;
* host playback without an open gadget ALSA reader completes at real-time rate
  instead of blocking on a missing userspace consumer;
* killing playback and clearing the streaming alternate setting complete
  pending work within a fixed timeout;
* closing the readiness gate during active playback terminates the host stream
  and completes queued gadget requests with `-ESHUTDOWN`; host URBs drain
  before the same bound gadget re-enumerates and streams again;
* repeated bind, stream and unbind cycles remove both host and gadget ALSA
  cards every time;
* packet timing does not accumulate drift and does not show catch-up bursts;
* kernel logs contain no warning, BUG, call trace, lockdep report, ALSA xrun,
  unexpected transfer error or unexpected USB enumeration failure; the forced
  active disconnect may produce only `snd-usb-audio`'s two `-ENODEV` teardown
  diagnostics documented in `LOCAL_DEVELOPMENT.md`;
* the project module, fixture, controller devices, root bus and owned sound
  nodes leave no resources after teardown;
* the protected `ds5bridge_probe` gadget and the pre-existing `dummy_hcd`
  module remain byte-for-byte/configuration-equivalent to their initial state;
* two clean pinned-container builds produce byte-identical module artifacts.

The one-hour stress gate from the module architecture remains a release gate.
A shorter 60-second run is the mandatory development acceptance run for each
Stage 4 change; release CI or an attended SteamOS test extends the same fixture
to one hour.
