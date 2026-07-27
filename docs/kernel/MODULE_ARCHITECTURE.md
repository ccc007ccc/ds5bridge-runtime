# Kernel module architecture

## Scope

`ds5bridge_vhci.ko` supplies one missing Linux primitive: a paired virtual USB
2.0 high-speed host controller and gadget device controller that can carry
control, interrupt and isochronous transfers in one kernel.

It does not implement Bluetooth, DualSense packet conversion, Opus, controller
policy, update downloads or UI. Those remain restartable userspace code. A bug
there must not become a kernel crash merely because a USB backend exists.

The first supported topology is one controller, one root-hub port and high
speed only. SuperSpeed, multiple virtual ports, bulk streams and arbitrary USB
device emulation are outside the initial product requirement.

## Module set

Only one custom module is required initially:

| Module | Ownership | Function |
|---|---|---|
| `ds5bridge_vhci.ko` | this project | virtual HCD, UDC, transfer engine and periodic scheduler |

The composed DualSense reuses upstream kernel modules:

| Upstream module | Function |
|---|---|
| `libcomposite` | ConfigFS composite-device framework |
| `usb_f_hid` | HID interrupt endpoints and userspace report transport |
| `usb_f_uac1` | USB Audio Class 1 descriptors and streams |
| `u_audio` | gadget-side ALSA PCM transport |

`hid-playstation` and `snd-usb-audio` bind on the host side. They are consumers,
not dependencies of `ds5bridge_vhci.ko` itself.

The first descriptor implementation uses `usb_f_hid` and `usb_f_uac1`. A
second custom gadget-function module is allowed only if a recorded descriptor
or control-transfer diff proves that ConfigFS cannot reproduce behavior needed
by real applications. It is not created preemptively.

## Why a renamed external driver

Linux v6.16.12 `dummy_hcd` provides a sound lifecycle model for a paired HCD/UDC,
but explicitly rejects isochronous transfers. Replacing Valve's module
or patching the immutable kernel would make updates and recovery worse.

The implementation therefore derives a renamed, GPL-compatible external driver
from the exact stable `dummy_hcd` baseline, retains attribution and records its
commit and file hash in `kernel/UPSTREAM.md`. Initial changes are limited to
names, fixed topology and testable initialization. Stage 1 rejected every
connection; Stage 2 enables connection so the inherited root-hub and EP0
behavior can be verified. Stage 3 adds an explicit readiness gate because
`usb_f_hid` creates `/dev/hidgN` only after composite bind, while synchronous
feature reports must be cached before host enumeration. ISO support is then
added behind isolated transfer and scheduler functions. This makes upstream
security fixes reviewable as a diff instead of producing a new USB lifecycle
from memory.

Stage 7 is implemented. The renamed HCD and UDC retain the lifecycle and
failure injection contracts, while an absolute monotonic scheduler carries
interrupt IN/OUT and high-speed ISO OUT/IN at each endpoint's requested
interval. Unique fixed-number endpoint names prevent a composite function from
receiving an address already used by another physical endpoint. The Stage 2
descriptor/EP0 and Stage 3 HID contracts are fixed in
`docs/kernel/STAGE2_ENUMERATION.md` and `docs/kernel/STAGE3_HID.md`.

The ISO OUT and IN controller contracts are fixed in
`docs/kernel/STAGE4_ISO_OUT.md` and `docs/kernel/STAGE5_ISO_IN.md`. The in-tree
v6.16 UAC1 gadget function has a fixed 200-byte endpoint limit and cannot carry
the native 392-byte four-channel endpoint. Stages 4 and 5 therefore use
direction-specific UAC2 fixtures to prove the class-independent audio
transport, followed by the combined UAC2 plus HID fixture fixed in
`docs/kernel/STAGE6_FULL_DUPLEX.md`. This does not change the final UAC1
topology: a later project-owned
gadget function must reproduce the recorded native descriptors before Sony
identity is enabled.

The recovery contract is fixed in `docs/kernel/STAGE7_RECOVERY.md`. It keeps
policy in userspace: the module guarantees bounded transport teardown and
reprobe, while a later supervisor decides when a dead bridge process should
close the connection gate or restart.

## Target host-visible topology

The following is the final topology, not the Stage 4 through Stage 6 UAC2
transport fixtures. Sony identity and the native UAC1 composition remain gated
behind later stages.

```text
Linux USB host core
  `- ds5bridge virtual high-speed root hub, port 1
      `- 054c:0ce6 DualSense Wireless Controller
          |- interface 0: UAC1 control
          |- interface 1: 4-channel 48 kHz S16_LE playback, ISO OUT
          |- interface 2: 2-channel 48 kHz S16_LE capture, ISO IN
          `- interface 3: HID, interrupt IN and OUT

ConfigFS gadget side
  |- /dev/hidgN <-> ds5bridge HID translator
  `- gadget ALSA PCM <-> ds5bridge PCM/Opus engine
```

Both functions enumerate beneath the same `usb_device`, which gives host
drivers, udev, ALSA and Proton one genuine USB parent.

## Source components

The single module is split by responsibility as implementation advances:

```text
kernel/src/
  main.c         module parameters, instance creation and teardown
  controller.c   namespaced upstream controller baseline; split as stages advance
  hcd.c          hc_driver callbacks and virtual root hub
  udc.c          usb_gadget and usb_ep operations
  ep0.c          setup/data/status control-transfer state machine
  transfer.c     request/URB matching and non-periodic copies
  periodic.c     frame clock, interrupt and ISO scheduling
  stats.c        read-only counters; no correctness dependency
kernel/include/
  ds5bridge_vhci.h
  internal.h
```

`controller.c` currently contains the inherited HCD/UDC implementation so its
delta from upstream remains reviewable. The responsibility-specific files are
introduced when their stages require material changes. They are object files
within one `.ko`, not private modules with an unstable cross-module ABI.

## Core objects

One controller instance owns:

* one `usb_hcd` and root-hub port state;
* one `usb_gadget` and endpoint array;
* host URB queues indexed by endpoint and direction;
* gadget `usb_request` queues indexed the same way;
* the EP0 transaction state;
* an absolute monotonic USB microframe clock;
* one soft hrtimer for the next due transfer;
* disconnect, stopping and callback-use state;
* counters used only for diagnostics and tests.

Endpoint numbers are matched by descriptor address, never by ConfigFS creation
order. ISO capability is advertised only on endpoints that can satisfy the
native maximum packet sizes. Endpoint enable validates speed, type, interval,
direction and maximum packet size before accepting a request.

## Locking and callback rules

One controller spinlock protects port state, endpoint configuration, transfer
queues, EP0 state and scheduler bookkeeping. The following rules are hard
invariants:

1. Host and gadget queue callbacks never sleep while holding the lock.
2. `usb_hcd_giveback_urb()` and `usb_gadget_giveback_request()` run after the
   object has been removed from protected queues and after the lock is dropped.
3. No completion callback can observe an object still owned by the scheduler.
4. No callback into a gadget driver occurs after `stopping` is visible.
5. Module exit cancels the hrtimer synchronously before unregistering either
   side of the controller.
6. Disconnect completes every queued host and gadget object exactly once with
   a deterministic shutdown status.
7. The final module reference cannot disappear while a timer or completion is
   in flight.

Lockdep, KASAN and repeated cancellation tests are release gates, not optional
debugging tools.

## HCD responsibilities

The host side implements the kernel `hc_driver` operations required by a
USB 2.0 virtual root hub:

* start/stop and bus running state;
* URB enqueue, unlink and endpoint disable;
* current frame reporting;
* root-hub status bitmap and standard port-control requests;
* reset, enable, suspend, resume and disconnect transitions.

Enqueue first links the URB to usbcore, then adds project-private scheduling
state. Unlink uses usbcore's unlink checks and lets the scheduler perform the
single giveback. A failed enqueue leaves neither link behind.

## UDC responsibilities

The gadget side implements:

* gadget driver start/stop and pullup state;
* endpoint enable/disable and halt where legal;
* request allocation, queue, dequeue and FIFO status;
* frame reporting and remote wakeup where supported;
* endpoint autoconfiguration capabilities for HID and UAC1.

An ISO endpoint cannot halt. Disabling an endpoint completes all its queued
requests before returning. A gadget pullup request records that composite bind
is complete but does not connect the virtual root hub until userspace writes
`1` to the UDC platform device's `connect_ready` attribute. Writing `0`, or
clearing the ConfigFS gadget's `UDC`, disconnects the host side; clearing `UDC`
also resets readiness so every later bind requires a fresh confirmation. Both
paths complete queued gadget requests with `-ESHUTDOWN` before dropping the
connection, so a function cannot retain requests across a disconnect.

## EP0

EP0 is an explicit setup, optional data and status state machine. Standard
requests handled by controller hardware in a physical device are handled by
the virtual controller; other requests are delivered to the bound gadget
driver. A new SETUP cancels stale queued EP0 data before invoking the gadget
callback.

Stage 2 records every fixture enumeration request and compares virtual
behavior. Stage 3 proves feature-report control requests reach `f_hid` and its
persistent userspace-populated cache without being special-cased in the HCD.

## Non-periodic transfers

Control, bulk and interrupt transport begins from the upstream dummy model:
match a host URB with the corresponding gadget request, copy no more than both
buffers and the bus budget allow, then apply USB short-packet and overflow
semantics. Scatter-gather support is retained if it is present in the imported
baseline, even though the initial DualSense path does not rely on it.

Interrupt transfers obey their requested interval. They are not treated as
bulk traffic merely because doing so makes an early HID test pass.

## High-speed periodic scheduler

The scheduler has a logical 125 us high-speed microframe clock derived from
`CLOCK_MONOTONIC`, not from the number of timer callbacks. Delayed execution
therefore cannot make virtual USB time drift. The soft hrtimer is armed to the
next pending deadline rather than waking permanently at 8 kHz when idle.

The native DualSense uses `bInterval=4`, which places its audio data opportunity
once every eight high-speed microframes, or 1 ms. The implementation still uses
general USB interval arithmetic so host drivers can submit normal multi-packet
ISO URBs.

For every due ISO packet the scheduler:

1. locates the corresponding `urb->iso_frame_desc[]` entry;
2. consumes at most one packet opportunity and the endpoint packet limit;
3. pairs it with queued gadget data in the matching direction;
4. records per-packet `actual_length` and status;
5. never retries or NAKs a missed ISO opportunity;
6. completes the URB only after all of its packet descriptors are terminal;
7. completes gadget requests according to their own buffer boundary.

The exact no-data and overrun statuses are selected by comparison with Linux
UAC expectations and tests, not guessed in advance. Playback, capture and
full-duplex tests must all remain bounded when either userspace side stalls.

The first bandwidth model supports the native endpoints explicitly: 392-byte
ISO OUT and 196-byte ISO IN every millisecond, plus two 64-byte HID interrupt
endpoints. Bus accounting still includes endpoint interval and packet limits so
an invalid ConfigFS composition fails rather than silently overcommitting.

## Userspace control contract

The lifecycle skeleton exposes a read-only module ABI parameter. Future stable
control uses a small versioned interface for instance creation, health and
statistics. Debugfs is never a product API. Kernel pointers, internal queue
shape and kernel-version-specific enums do not cross the boundary.

The initial instance count remains one. Multi-controller support requires an
explicit ABI and lifetime design rather than a mutable module parameter added
after release.

## Teardown order

Userspace and the loader must tear down in this order:

1. stop accepting new bridge work;
2. unbind the ConfigFS gadget from the UDC;
3. close gadget HID and ALSA handles;
4. remove ConfigFS functions and gadget objects;
5. disconnect and unregister the virtual UDC/HCD instance;
6. cancel timers and drain every completion;
7. unload `ds5bridge_vhci` only after its reference count reaches zero.

`rmmod` returning busy is a safe failure. Forcing unload is never supported.

## Implementation stages

Each stage is a separate reviewable change. A later stage does not start until
the current acceptance tests pass.

| Stage | Implementation | Required acceptance |
|---:|---|---|
| 0 | lifecycle skeleton and pinned build | exact compile, byte reproducibility, 1,000 load/unload cycles on matching VM |
| 1 | renamed upstream HCD/UDC baseline, disconnected | register/unregister loop, fault injection at every allocation, no leaked devices |
| 2 | root hub and EP0 enumeration | fixed descriptor/control trace comparison, 100 bind/disconnect cycles, no owned resources after stop |
| 3 | interrupt IN/OUT | HID enumeration, feature reports, sustained input/output, cancellation races |
| 4 | ISO OUT | 4-channel 48 kHz playback, missed-slot behavior, one-hour stress |
| 5 | ISO IN | 2-channel 48 kHz capture, overrun behavior, one-hour stress |
| 6 | full duplex and bandwidth | playback+capture+HID together, timing histogram, no unbounded queues |
| 7 | suspend/resume and fault recovery | process death, gadget unbind, controller disconnect, sleep/wake, repeated teardown |
| 8 | ds5bridge integration | native identity diff, ALSA/UCM, Proton and game compatibility matrix |
| 9 | updater and stable release | signed exact-target install, quarantine, fallback and simulated bad-update recovery |

Stage 7 is the latest implemented module stage. It retains the generic HID plus
four-channel high-speed ISO OUT and two-channel high-speed ISO IN concurrently
on one fixed non-Sony composite parent, with transactional bandwidth admission,
timing histograms and bounded cancellation, then qualifies userspace death,
active unbind, controller reprobe and suspend/resume recovery. Native Sony identity and the
project-owned UAC1 function remain gated by later stages.

## Test environments

Compilation is tested in the pinned container. Kernel behavior is tested in:

1. a development kernel with KASAN, lockdep and fault injection;
2. QEMU booting the exact Valve release for load and USB integration;
3. a SteamOS test installation for ALSA, UCM, PipeWire and suspend/resume;
4. physical DualSense hardware for the Bluetooth/PCM end-to-end path.

The production machine is never the first environment to execute a new HCD or
UDC lifetime change.
