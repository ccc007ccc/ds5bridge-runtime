# ds5bridge kernel backend

This directory contains the optional kernel backend for ds5bridge. It is a
separate Kbuild project inside the main repository so that the privileged code
has its own build, review and release gates while the userspace protocol code
can evolve atomically with it.

The first module is a GPL module named `ds5bridge_vhci`. It registers a paired
virtual USB host/device controller and supports high-speed isochronous OUT and
IN. The Bluetooth protocol, Opus codec and DualSense policy remain in
userspace.

The current source is Stage 7. It registers one high-speed HCD and UDC under
project-specific names, carries EP0 plus scheduled interrupt IN/OUT and ISO OUT
and IN traffic, and exposes a connection-readiness gate so userspace can prime
synchronous HID feature reports before host enumeration. The fixed non-Sony
contracts are documented in `docs/kernel/STAGE2_ENUMERATION.md`,
`docs/kernel/STAGE3_HID.md`, `docs/kernel/STAGE4_ISO_OUT.md` and
`docs/kernel/STAGE5_ISO_IN.md`, with the combined contract in
`docs/kernel/STAGE6_FULL_DUPLEX.md`. Stage 6 proves generic HID, four-channel
playback and two-channel capture transport simultaneously under transactional
USB bandwidth admission; it does not yet claim native Sony identity or native
UAC1 descriptors. Stage 7 qualifies forced userspace death, active composite
unbind, controller driver reprobe and system suspend/resume as fixed in
`docs/kernel/STAGE7_RECOVERY.md`. The controller
derives from the exact Linux v6.16.12 `dummy_hcd` source recorded in
`UPSTREAM.md`. Every transport feature is added only after the preceding
lifecycle and race tests pass.

## Build entry points

The canonical build entry point is:

```text
scripts/kernel/build-local.sh --target steamos-3.8-neptune-616-drm-exec-x86_64
```

It builds the same pinned container used by CI, installs the exact Valve
headers and toolchain recorded in `kernel/targets/targets.json`, and emits
an uncompressed module, a zstd-compressed module and a manifest under
`artifacts/kernel/<target>/`.

The module is not installed into `/usr/lib/modules` by this project. Loading
and unloading are explicit test operations until the USB transport has passed
the integration gates described in `docs/kernel/MODULE_ARCHITECTURE.md`.

## Documents

* `docs/kernel/REPOSITORY_AND_RELEASES.md` defines the source, container,
  target-lock, CI, release and runtime-update boundaries.
* `docs/kernel/MODULE_ARCHITECTURE.md` defines the kernel module layers,
  invariants and staged acceptance tests.
* `docs/kernel/LOCAL_DEVELOPMENT.md` describes the reproducible local loop and
  the safety rules for loading a module on SteamOS.
* `docs/kernel/STAGE2_ENUMERATION.md` fixes the minimal gadget identity,
  descriptor hashes, EP0 trace and cleanup acceptance contract.
* `docs/kernel/STAGE3_HID.md` fixes interrupt scheduling, feature-report,
  full-duplex HID and cancellation acceptance contracts.
* `docs/kernel/STAGE4_ISO_OUT.md` fixes four-channel ISO OUT scheduling, ALSA
  round-trip and missed-packet acceptance contracts.
* `docs/kernel/STAGE5_ISO_IN.md` fixes two-channel ISO IN scheduling, ALSA
  round-trip, short-packet and overflow acceptance contracts.
* `docs/kernel/STAGE6_FULL_DUPLEX.md` fixes the one-parent UAC2 plus HID
  topology, bandwidth transaction, timing histogram and concurrent teardown
  contract.
* `docs/kernel/STAGE7_RECOVERY.md` fixes process-death, active-unbind,
  controller-reprobe and system-suspend recovery contracts.
* `kernel/UPSTREAM.md` fixes the inherited Linux source identity, licensing,
  SteamOS cross-check and maintained project delta.
