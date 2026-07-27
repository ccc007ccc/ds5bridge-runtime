# Stage 6 full-duplex and bandwidth contract

## Purpose

Stage 6 proves that one ds5bridge virtual USB device can carry the complete
periodic transport needed by the later DualSense composition at the same time:

* four-channel, 48 kHz, S16_LE ISO OUT;
* two-channel, 48 kHz, S16_LE ISO IN;
* 64-byte interrupt IN and OUT HID reports;
* synchronous HID feature reports during enumeration.

The fixture remains non-Sony.  This stage qualifies transport, scheduling and
teardown without making `hid-playstation` probe policy or per-controller Sony
feature data part of the failure surface.  Native identity and native UAC1
descriptors remain Stage 8 work.

## Fixed composite fixture

The acceptance test creates exactly one ConfigFS gadget named
`ds5bridge_stage6_test` and links UAC2 before HID.  Linking audio first reserves
the only ISO-capable generic endpoint in each direction; HID then uses separate
interrupt-capable endpoints.

| Field | Value |
|---|---|
| USB version and speed | USB 2.00, high speed |
| VID:PID | `1d6b:0108` |
| device version | `6.00` |
| manufacturer | `ds5bridge project` |
| product | `Stage 6 full-duplex fixture` |
| serial | `stage6-fixture` |
| audio playback | ISO OUT, adaptive, 4 channels, 48 kHz, S16_LE |
| audio capture | ISO IN, asynchronous, 2 channels, 48 kHz, S16_LE |
| HID | interrupt IN and OUT, 64 bytes, `bInterval=4` |

The fixed host endpoint addresses are ISO OUT `0x01`, ISO IN `0x81`, HID OUT
`0x02` and HID IN `0x82`.  Reusing an address across functions is a hard
enumeration failure, even if `lsusb` can print both descriptors.

The audio function uses these ConfigFS values:

```text
c_chmask=0x33  c_srate=48000  c_ssize=2  c_hs_bint=4  c_sync=adaptive
p_chmask=0x03  p_srate=48000  p_ssize=2  p_hs_bint=4
req_number=8
```

The host-visible maximum packet sizes are 392 bytes OUT and 196 bytes IN.
Both audio endpoints and both HID endpoints have a one-millisecond service
interval at high speed.  They must be children of one USB device and one
project-owned root-hub port.  Separate virtual USB parents are a failure even
if ALSA and hidraw nodes exist.

## Bandwidth admission

Stage 6 implements usbcore's HCD bandwidth transaction rather than deciding
capacity when an URB happens to arrive:

1. `add_endpoint()` and `drop_endpoint()` update a proposed 32-entry schedule,
   indexed by endpoint number and direction.
2. Periodic cost is calculated with `usb_calc_bus_time()`, including direction,
   transfer type, maximum packet size and high-bandwidth multiplier.
3. The service cost is divided by the descriptor interval to obtain average
   nanoseconds per high-speed microframe or full-speed frame for usbcore's
   utilization report.
4. The current controller has no endpoint phase allocator, so admission also
   treats every periodic endpoint as potentially due in the same slot.  This
   conservative aligned peak must fit rather than accepting an average that
   could overrun one unlucky microframe.
5. `check_bandwidth()` rejects a high-speed aligned peak above 100 us per
   125 us microframe, the USB 2.0 80 percent periodic limit, with `-ENOSPC`.
6. A successful check atomically commits the proposal and updates usbcore's
   bus bandwidth and periodic-request counters.
7. `reset_bandwidth()` restores the last committed proposal after a failed
   configuration or alternate-setting change.

The HCD platform device exposes a read-only `bandwidth_rejections` diagnostic
counter so qualification can prove that the rejection branch ran.  It is a
test statistic, not a loader or product control ABI.

This transaction is important for UAC: its streaming endpoints appear and
disappear through alternate settings.  A runtime byte counter alone cannot
roll back a failed `SET_INTERFACE` operation.

The native Stage 6 schedule reserves the bus for these four endpoints before
either ALSA stream starts.  The runtime scheduler then services at most one
opportunity per endpoint at its absolute monotonic deadline.  The high-speed
payload budget is one microframe (`13 * 512` bytes), not the former eight-frame
amount on every 125 us timer callback.

## Concurrent data contract

The long test runs all four periodic paths together.  The two PCM directions
use different deterministic AES-CTR byte streams so cross-direction leakage is
detectable.  After start-up padding is removed:

* every byte of 60 seconds of four-channel host-to-gadget PCM must be exact and
  continuous;
* every byte of 60 seconds of two-channel gadget-to-host PCM must be exact and
  continuous;
* at least 60,000 reports in each HID direction must retain exact content and
  order;
* feature report `0x09`, cached before `connect_ready=1`, must still round-trip;
* the host URB list must remain bounded while all streams are active.

The HID helper records every inter-report gap and prints fixed buckets at
0.5, 0.75, 1.25, 2, 5 and 10 ms plus p50, p95, p99 and maximum.  Aggregate
elapsed time still rejects accidental 125 us polling.  A p99 above 20 ms or a
single gap above 250 ms fails the test; the histogram remains in the test log
for comparing kernels without becoming a product ABI.

## Cancellation and teardown

Stopping one host audio direction must not stop the other audio direction or
HID.  Closing `connect_ready` while all paths are active must remove the one
host USB parent and terminate blocked host I/O.  The gadget ALSA and HID nodes
remain alive because their composite functions are still bound.  Reopening the
gate must enumerate those same functions again without retaining host URBs from
the previous connection.

Clearing the gadget's `UDC` completes all gadget requests, returns a blocked
gadget HID reader with a disconnect result, removes the gadget ALSA and HID
nodes, resets connection readiness and leaves the pre-existing
`dummy_hcd` and `ds5bridge_probe` state unchanged.  The test removes only
modules that it loaded itself and restores exactly the user audio units that
were active before the run.

## Acceptance gate

Stage 6 is accepted only when all of the following pass on the exact target
kernel:

* Stage 1 load/unload and all 14 initialization failpoints;
* Stage 2 enumeration, Stage 3 HID, Stage 4 ISO OUT and Stage 5 ISO IN;
* one composite parent with exactly two ISO and two interrupt endpoints;
* a deliberately overcommitted `1d6b:0109` fixture with three high-bandwidth
  HID IN endpoints, each requesting two 1024-byte transactions per
  microframe, is rejected with `-ENOSPC`, never reaches `configured` and
  increments `bandwidth_rejections` exactly once;
* the 60-second exact full-duplex PCM and HID timing test;
* directional cancellation while the unrelated paths continue;
* connection-gate close/reopen and repeated bind/stream/unbind cycles;
* no warning, BUG, call trace, lockdep report, ALSA xrun or unexpected USB
  transfer error;
* no project-owned module, platform device, root bus, ConfigFS object, sound
  card, HID node or URB after teardown;
* two clean pinned-container builds with byte-identical `.ko` and `.ko.zst`
  output.

Passing this gate establishes the combined virtual USB transport.  It does not
claim Bluetooth PCM forwarding, Opus performance, native Sony enumeration,
UCM policy, suspend/resume recovery or automatic installation.
