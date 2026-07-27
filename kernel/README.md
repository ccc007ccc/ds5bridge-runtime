# ds5bridge kernel backend

This directory contains the optional kernel backend for ds5bridge. It is a
separate Kbuild project inside the main repository so that the privileged code
has its own build, review and release gates while the userspace protocol code
can evolve atomically with it.

The first module is a GPL module named `ds5bridge_vhci`. It registers a paired
virtual USB host/device controller and will eventually add high-speed
isochronous support. The Bluetooth protocol, Opus codec and DualSense policy
remain in userspace.

The current source is Stage 2. It registers one high-speed HCD and UDC under
project-specific names and permits a bound gadget driver to connect, so the
root hub and EP0 can be tested end to end. Stage 2 deliberately enumerates only
the fixed non-Sony HID fixture documented in
`docs/kernel/STAGE2_ENUMERATION.md`; it does not claim native HID or audio
compatibility. The controller derives from the exact Linux v6.16.12
`dummy_hcd` source recorded in `UPSTREAM.md`. Every transport feature is added
only after the preceding lifecycle and race tests pass.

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
* `kernel/UPSTREAM.md` fixes the inherited Linux source identity, licensing,
  SteamOS cross-check and maintained project delta.
