# Stage 5 ISO IN transport contract

## Purpose

Stage 5 adds high-speed isochronous IN transport to the paired virtual
controller. Its acceptance path carries two interleaved `S16_LE` channels at
48 kHz from a gadget-side ALSA playback stream into a host-side ALSA capture
stream. This is the packet direction used by the native DualSense microphone
and headset-microphone input.

This stage proves the controller transport. It does not claim Sony USB
identity, native DualSense Audio Class descriptors, full-duplex bandwidth or
Bluetooth/Opus integration. Those remain later gates.

## Fixed fixture

The acceptance test creates exactly one ConfigFS gadget named
`ds5bridge_stage5_test`:

| Field | Value |
|---|---|
| USB version and speed | USB 2.00, high speed |
| VID:PID | `1d6b:0107` |
| device version | `5.00` |
| manufacturer | `ds5bridge project` |
| product | `Stage 5 ISO IN fixture` |
| serial | `stage5-fixture` |
| function | Linux ConfigFS `uac2.usb0` |
| gadget playback | 2 channels, `S16_LE`, 48 kHz |
| host capture | 2 channels, `S16_LE`, 48 kHz |
| channel mask | `0x3` (front L/R) |
| synchronization | asynchronous IN |
| high-speed interval | `bInterval=4`, one packet per millisecond |
| steady payload | 192 bytes per packet |
| maximum payload | 196 bytes, one transaction per interval |
| queued gadget requests | 8 |

All mute and volume feature units are disabled, and the UAC2 capture direction
is disabled. The fixture therefore has one Audio Control interface, one Audio
Streaming interface and exactly one ISO IN endpoint. The test rejects any
unexpected ISO OUT or feedback endpoint.

The 196-byte maximum is intentional. UAC2 provisions one extra stereo sample
frame for asynchronous clock variation, while a nominal 48 kHz interval
carries 48 frames, or 192 bytes. This matches the native DualSense ISO IN
maximum and nominal payload without claiming that UAC2 is its product
descriptor set.

## Endpoint and interval rules

Stage 5 advertises ISO capability on one generic IN endpoint. Endpoint
autoconfiguration assigns address `0x81`; the controller does not inspect the
audio class descriptors. High-bandwidth multiplier transactions remain
rejected.

ISO IN uses the same absolute `CLOCK_MONOTONIC` high-speed microframe scheduler
and 14-bit `start_frame` rules as ISO OUT. For every due packet:

1. expired packet descriptors become terminal with `-EXDEV`, zero
   `actual_length`, and increment `urb->error_count`;
2. at most the newest due packet is serviced, so late callbacks never replay a
   burst of old microphone packets;
3. no queued gadget request produces a missed packet with `-EXDEV`; it is not
   NAKed or moved to a later interval;
4. a gadget request no larger than the host packet descriptor is copied and
   returned as a successful packet, including valid zero-length and short
   packets;
5. if a gadget request is larger than the host packet descriptor, only the
   safe prefix is copied and both the packet and request complete with
   `-EOVERFLOW`;
6. `urb->actual_length` is the sum of copied packet prefixes, while each packet
   retains its own status and actual length;
7. the host URB completes with aggregate status zero after all packet
   descriptors are terminal, unless unlink or disconnect supplies the
   aggregate shutdown status;
8. one service opportunity completes at most one gadget request and one host
   packet descriptor;
9. the endpoint phase advances from its prior absolute value and does not
   drift with callback latency.

The gadget request callback runs only after the request is removed from the
protected queue and the controller lock is dropped. A callback may requeue the
same `u_audio` request for a future interval. Disable, unbind and readiness-gate
closure complete all remaining requests exactly once with `-ESHUTDOWN`.

## ALSA and exact-content contract

The test identifies both cards through owned sysfs ancestry. It never selects
the first `UAC2Gadget`, a global ALSA card number or a product-name match alone.
The gadget node must be playback and the host node must be capture; both must
accept exactly two-channel 48 kHz `S16_LE` for the test.

Host capture selects the streaming alternate setting and starts the USB clock
before gadget playback begins. The deterministic gadget source is two seconds
longer than the region under verification. This padding is required because
upstream `u_audio` reports ALSA playback progress when samples enter its fixed
queue of USB requests, before the final requests have reached the host. The
test still compares the requested 60-second steady region byte-for-byte, on a
192-byte packet boundary and by SHA-256. It does not ignore, repair or
resynchronize any error inside that region.

When no gadget ALSA writer is open, upstream `u_audio` continues cycling its
bounded preallocated requests. Their contents are an upstream buffering
detail, so the test requires host capture to finish at real-time rate and exact
length but does not prescribe silence or stale-data policy. The kernel
controller must not synthesize PCM.

## Acceptance gate

Stage 5 is accepted only when all of the following pass on the exact target
kernel:

* all Stage 1 lifecycle/failpoint, Stage 2 enumeration, Stage 3 HID and Stage 4
  ISO OUT tests still pass;
* the fixture enumerates at high speed with one ISO IN endpoint, address
  `0x81`, `bInterval=4`, two channels and a 196-byte maximum packet;
* at least 60 seconds of two-channel 48 kHz `S16_LE` steady-state data
  round-trips with exact content and packet alignment;
* host capture without an open gadget ALSA writer completes at real-time rate
  with exact requested length;
* killing capture and clearing its streaming alternate setting drain host URBs
  within a fixed timeout;
* closing the readiness gate during active capture terminates the host stream,
  completes gadget requests with `-ESHUTDOWN`, and permits clean re-enumeration;
* repeated bind, capture and unbind cycles remove both owned ALSA cards every
  time;
* no packet timing drift, catch-up burst, unbounded request queue or duplicate
  completion is observed;
* kernel logs contain no warning, BUG, call trace, lockdep report, ALSA xrun or
  unexpected transfer/enumeration error;
* the project module, fixture, controller devices, root bus and owned sound
  nodes leave no resources after teardown;
* the protected `ds5bridge_probe` gadget and pre-existing `dummy_hcd` remain
  unchanged;
* two clean pinned-container builds produce byte-identical artifacts.

The one-hour stress gate remains a release requirement. A 60-second exact run
and ten bind/capture/unbind cycles are the mandatory development acceptance
run for each Stage 5 change.
