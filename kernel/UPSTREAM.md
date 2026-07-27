# Upstream controller baseline

`src/controller.c` is derived from Linux's `dummy_hcd` lifecycle and transfer
model. The imported baseline is fixed by all of the following identities:

| Field | Value |
|---|---|
| repository | `https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git` |
| annotated tag | `v6.16.12` (`433ad3e3cbed7234c8a94b420c7228019951faa2`) |
| peeled commit | `d997d33eb340e2add100eac1222e107cc1396e76` |
| source path | `drivers/usb/gadget/udc/dummy_hcd.c` |
| source SHA-256 | `8226ccf4d618e8bceb825052b2b021b8e4422d6933b3e3ca532b96b1b042936d` |
| upstream SPDX | `GPL-2.0+` |

The original David Brownell and Alan Stern copyright notices and Alan Stern's
upstream maintainer attribution remain at the top of the derived source. The
linked module is distributed under GPLv2, which is compatible with both the
upstream `GPL-2.0+` file and the project's `GPL-2.0-only` glue.

## SteamOS cross-check

The target package is
`linux-neptune-616-drm-exec 6.16.12.drmexec7.valve24.5-1`. Its packaged source
URL names Valve's `6.16.12-drmexec7-valve24.5` tree, but that GitLab instance
requires authentication. The installed signed `dummy_hcd.ko.zst` was therefore
cross-checked against the stable source by compiling the exact file in the
pinned ds5bridge target builder.

Both modules report this source version:

```text
85605AE475E78C67E4DF578
```

Both also report the complete target vermagic
`6.16.12-drmexec7-valve24.5-1-neptune-616-drm-exec-gf253f5da553e SMP preempt mod_unload`.
This demonstrates that Valve built this driver from the same stable source;
the external build still uses Valve's exact headers and compiler.

## Maintained differences

The maintained Stage 7 delta is deliberately bounded:

* all `dummy`/`DUMMY` identifiers are namespaced as `ds5bridge`/`DS5BRIDGE`;
* platform driver, platform device, UDC and host-controller names are unique,
  so the signed in-tree `dummy_hcd` can remain loaded;
* module entry, exit and metadata live in `src/main.c`;
* topology is fixed to one USB 2.0 high-speed controller;
* 14 one-shot initialization failpoints cover each owned allocation and
  registration boundary so rollback is testable without kernel fault injection;
* project module version, ABI, stage and upstream commit are recorded by
  `modinfo` and the artifact manifest;
* Stage 2 removes the temporary pull-up rejection and verifies the inherited
  root-hub and EP0 behavior;
* Stage 3 schedules interrupt endpoints on absolute `CLOCK_MONOTONIC`
  microframe deadlines while preserving each endpoint and direction's phase;
* a default-closed `connect_ready` gate lets a composite function bind and
  create `/dev/hidgN` before the virtual root-hub connection becomes visible;
* disconnect explicitly returns the UDC state to `not attached`, correcting
  the inherited stale `configured` sysfs state after gadget unbind, and resets
  the connection gate for the next bind;
* closing an active connection completes queued gadget requests with
  `-ESHUTDOWN` before removing the virtual device;
* Stage 4 generalizes the absolute periodic scheduler and implements bounded
  high-speed ISO OUT packet transfer, missed-slot reporting and cancellation.
* Stage 5 enables one generic ISO IN endpoint and implements bounded short,
  empty, overflow, missed-slot and cancellation behavior in the reverse
  direction.
* Stage 6 replaces upstream's collision-prone mixture of dynamic and fixed
  endpoint names with unique fixed addresses while preserving all earlier
  fixture descriptors.
* Stage 6 implements usbcore's transactional HCD bandwidth callbacks, reports
  committed bus allocation and enforces the USB 2.0 periodic limit before a
  configuration or alternate setting is accepted.
* Stage 6 corrects the runtime high-speed payload budget to one microframe and
  qualifies ISO OUT, ISO IN and bidirectional HID on one composite parent.
* Stage 7 qualifies inherited root-hub suspend/resume and platform reprobe,
  active composite teardown and reopening gadget transports after userspace
  death without adding a kernel-owned userspace watchdog.

Only the fixed non-Sony Stage 2 through Stage 7 fixtures are permitted during
current tests. Native Sony identity and native UAC1 composition are still
absent.

## Updating the baseline

An upstream refresh is a review task, not an automated text replacement:

1. verify the new stable tag signature and record its peeled commit;
2. hash the exact `dummy_hcd.c` file and compile it against every supported
   target to compare `srcversion` where an in-tree module is available;
3. review the upstream diff first, especially locking, callback and teardown
   changes;
4. reapply only the maintained differences above and update this file;
5. run reproducible builds, every initialization failpoint, repeated
   registration/unregistration and the current stage's exact-kernel tests.

Never refresh this file from a moving branch or silently retain an old source
hash after resolving a conflict.
