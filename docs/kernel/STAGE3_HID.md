# Stage 3 HID transport contract

## Purpose

Stage 3 adds correctly scheduled interrupt IN and OUT traffic to the paired
virtual controller and proves that Linux `usb_f_hid` can carry the feature
reports needed by a later native DualSense composition. It does not yet claim
Sony identity and it does not enable isochronous endpoints or USB audio.

The first gate deliberately uses a non-Sony vendor-defined HID fixture. A
transport defect must be diagnosable without `hid-playstation` probe policy,
controller-specific calibration validity or duplicate-MAC rejection obscuring
it. The Sony `054c:0ce6` gate follows only after this contract passes.

## Periodic scheduler

The controller derives a logical high-speed microframe number from monotonic
time. One microframe is 125 us. Timer callback count is never used as a clock,
so a delayed softirq cannot make USB time drift.

Each interrupt URB records an absolute next service microframe. Each endpoint
and direction also retain their next phase so an URB resubmitted from its
completion callback continues the existing schedule instead of accumulating
callback latency. The rules are:

1. `urb->interval` is interpreted in microframes for high/super speed and in
   frames for full/low speed, as required by usbcore.
2. When an endpoint interval is first observed or changes, its first
   opportunity is one interval after submission; later URBs retain its phase.
3. At most the oldest queued URB for an endpoint consumes one opportunity.
4. A gadget-side NAK consumes the opportunity and advances to the next one.
5. A late timer services one opportunity, then skips any already-missed future
   slots without changing the endpoint phase.
6. Unlink is completed immediately and never waits for a periodic deadline.
7. The hrtimer is armed at the earliest absolute deadline and can be moved
   earlier when control traffic or cancellation arrives.
8. With no host URBs queued, no transfer timer remains armed.

Stage 3 does not implement ISO packet descriptors. The same monotonic clock and
absolute-deadline primitive are retained for Stages 4 and 5.

## Fixed fixture

The acceptance test creates exactly one ConfigFS gadget named
`ds5bridge_stage3_test`:

| Field | Value |
|---|---|
| USB version and speed | USB 2.00, high speed |
| VID:PID | `1d6b:0105` |
| device version | `3.00` |
| manufacturer | `ds5bridge project` |
| product | `Stage 3 HID fixture` |
| serial | `stage3-fixture` |
| HID IN | interrupt, 64 bytes, `bInterval=4` |
| HID OUT | interrupt, 64 bytes, `bInterval=4` |

At high speed, `bInterval=4` is decoded by usbcore to eight microframes, or
one millisecond. The fixture declares 64-byte input report `0x01`, 64-byte
output report `0x02`, and feature reports `0x05`, `0x09` and `0x20` with the
same lengths required during a DualSense probe. Its 50-byte descriptor is:

```text
06 00 ff 09 01 a1 01 85 01 75 08 95 3f 09 01 81
02 85 02 95 3f 09 02 91 02 85 05 95 28 09 05 b1
02 85 09 95 13 09 09 b1 02 85 20 95 3f 09 20 b1
02 c0
```

SHA-256:

```text
020ffe88b6b45e46ad2faf068c1bbc1fc6147ed525e21fcbaa377280c8799900
```

The expected 59 host-visible device and configuration descriptor bytes hash
to:

```text
71951c43de1b24b2cccce4c88231aa46b20edb336e0658397263835b80c77f47
```

## Userspace contract

`ds5-gadget-hid` opens an already-created `/dev/hidgN`; it never creates,
binds or removes ConfigFS objects. Its operations map directly to upstream
`usb_f_hid`:

| Operation | Kernel path |
|---|---|
| write input report | `write(2)` -> interrupt IN |
| read output report | `read(2)` <- interrupt OUT |
| observe pending feature request | `poll(POLLPRI)` and `GADGET_HID_READ_GET_REPORT_ID` |
| cache or answer feature report | `GADGET_HID_WRITE_GET_REPORT` |

Feature reports are limited to 64 bytes by Linux's UAPI. Reports `0x09`,
`0x20` and `0x05` must be cached persistently after composite bind but before a
future Sony gadget becomes visible to the host. `hid-playstation` requests them
synchronously during probe; depending on a bridge event loop that starts after
enumeration creates a race against the kernel's 2500 ms fallback timeout.

The project UDC therefore exposes
`/sys/bus/platform/devices/ds5bridge-vhci-udc.0/connect_ready`. Its sequence is:

1. writing the UDC name to the ConfigFS gadget binds its functions and requests
   pullup, but the default `connect_ready=0` keeps the root-hub port detached;
2. userspace discovers the new `/dev/hidgN` and caches persistent feature
   reports;
3. writing `1` to `connect_ready` connects the port and permits enumeration;
4. writing `0`, or clearing the ConfigFS `UDC`, disconnects the port;
5. clearing `UDC` resets readiness to zero, so rebinding cannot reuse stale
   readiness without a new userspace confirmation.

Writing `1` without a pending gadget pullup request fails. This keeps the gate
an ordering primitive rather than an independent way to create a connection.

The gadget node is selected by matching the ConfigFS function's `dev`
major/minor through `/sys/class/hidg`. The host hidraw node is selected beneath
the fixture's exact USB sysfs parent. Global first-device selection is not
allowed on a machine with physical and virtual controllers present together.

## Acceptance gate

Stage 3 is accepted only when all of the following pass on the exact target
kernel:

* all Stage 1 lifecycle/failpoint and Stage 2 enumeration tests still pass;
* the fixture report and host USB descriptor hashes match this document;
* feature report `0x09`, cached after composite bind and before host connection,
  round-trips through `HIDIOCGFEATURE` after enumeration;
* at least 512 64-byte IN and 512 64-byte OUT reports pass concurrently with
  exact content and ordering;
* elapsed host-side transfer time rejects the former 125 us polling behavior
  and remains bounded for the one-millisecond interval;
* a process blocked reading `/dev/hidgN` exits after gadget unbind;
* `connect_ready=1` is rejected without a pullup request, while closing and
  reopening the gate with the composite gadget still bound disconnects and
  re-enumerates without destroying its gadget HID node or feature cache;
* repeated bind/unbind removes the host USB, HID and hidraw devices every time;
* kernel logs contain no warning, BUG, call trace, lockdep report, transfer
  error or unexpected enumeration failure;
* the project module, fixture, controller devices, root bus and dynamically
  selected gadget node leave no owned resources after teardown;
* two clean pinned-container builds produce byte-identical module artifacts.

Passing this gate establishes generic HID transport. Native Sony identity is a
separate follow-on check using real per-controller feature data and a derived,
non-duplicate virtual MAC.
