# Roadmap

This file records the remaining gates for the single native USB backend. It is
not a list of alternate implementations.

Packaging, installation, update, privilege and cross-distribution work is
tracked in the progress table in
[`DELIVERY_ARCHITECTURE.md`](DELIVERY_ARCHITECTURE.md). That document is the
source of truth for product delivery status.

## Repository layout

### Main repository: `ds5bridge`

Owns userspace, Decky, normal Linux packages, install/update logic and the
kernel-manager client. Its CI builds and tests userspace packages but does not
embed kernel modules.

### Kernel repository: `ds5bridge-kernel`

Owns module source, reproducible SteamOS/Arch build containers, the supported
kernel matrix, artifact manifests and release publication. A scheduled action
detects new supported SteamOS kernels, builds exact artifacts and publishes
them only after contract and VM tests pass.

Installed userspace first tries a verified exact-match artifact. If none exists,
it offers a local build using the same container recipe. A mismatch is reported;
modules are never forced into a different kernel.

## Verified through 2026-07-30

- The production path has one backend: `NativeSession`. The old UHID output
  device, synthetic audio graph, `/dev/hidgN` backend and fallback binary are
  deleted.
- The native transport carries EP0, interrupt HID and both isochronous audio
  directions. ConfigFS publishes one measured UAC1 + FunctionFS HID composite.
- Controller-derived calibration, pairing and firmware reports reach
  `hid-playstation`; only the exposed pairing MAC is derived.
- Exact-kernel VM stress passed 20/20 cycles. Every cycle carried 128 HID pairs,
  384,000 bytes of four-channel OUT and 192,000 bytes of two-channel IN, then
  unbound under load without Oops, KASAN, lockdep or leaked project topology.
- Main-repository formatting, all Rust tests, clippy with warnings denied,
  release builds, the Tauri release executable, all UI tests and Decky
  packaging pass. CI also builds and structurally verifies byte-identical deb,
  RPM and Arch userspace payloads with no kernel modules. Clean semver tags now
  repeat those gates, publish a versioned Decky ZIP and all three packages with
  release-wide checksums and GitHub build provenance. AppImage publication
  remains part of the packaging gate.
- The kernel bundle validates and two network-isolated builds are byte-identical
  for both modules, both compressed artifacts, the manifest and checksums.
- The offline `release-2026-07` signing key is isolated from publication,
  protected signing and metadata-only publishing require separate approvals,
  and GitHub immutable releases are enforced. The signed schema-2
  `kernel-stable-index-0001` bootstrap index is live and deliberately contains
  no `.ko` or installable artifact; the main repository embeds only its public
  key and a harmless signed test vector.
- On SteamOS, Sony `054c:0ce6` enumeration, native Feature reports, HID input,
  microphone PCM and four-channel speaker/haptics have passed. The current
  desktop graph contains one real USB controller card and one bridged card;
  `DS5BridgeInt` is absent from PipeWire/KDE.
- Independent left and right adaptive-trigger effects passed through the
  virtual USB output report path, and the closing effect released both sides.
- Teardown failure now reports `blocked` and suspends automatic retry; explicit
  retry must first pass exact stale-object recovery. Concurrent start/stop can
  no longer undo a user's stop request.
- Protocol 6 and the shared Decky/desktop component tree expose persistent
  polling, output/microphone routing, independent HD haptics, haptics and
  controller hardware gain, trigger-feedback reduction, audio timing and idle
  disconnect. Source-level tests cover validation, persistence and callback
  parity; hardware acceptance remains in the gates below.

## Remaining gate 1 — host lifecycle

Without suspend, reboot, pairing changes or forced Bluetooth connection:

1. repeat controlled start/stop and natural controller reconnect cycles;
2. inject daemon termination only when the user is ready for the brief device
   removal;
3. prove HID, ALSA, UCM, PipeWire and KDE object counts return to the same
   baseline every time;
4. confirm a cleanup failure stays blocked instead of creating another card.

The controller initiates every normal reconnect. The host does not force one
outside pairing/search mode.

## Remaining gate 2 — human feature acceptance

- Pending: buttons, sticks, touchpad and gyro latency.
- Passed: independent adaptive triggers.
- Pending: classic rumble and output response latency in an unmodified game.
- Passed: both haptic channels and simultaneous haptics + speaker transport.
- Pending: final controller-speaker level and stereo headset output.
- Pending: microphone quality and latency against a cabled controller.
- Pending: headset insertion/removal and UCM route switching.

## Remaining gate 3 — compatibility

Test Steam Input on and off, representative native Linux and Proton games, and
direct-access community tools against the bridged controller with the physical
USB baseline removed. Failures are fixed in DS5Bridge or documented as a real
kernel/driver limitation; community projects are not patched one by one.

## Remaining gate 4 — packaging and update flow

The Decky package now carries only the architecture-specific userspace daemon,
Bluetooth hook and fixed system assets. Its root backend verifies an exact
hash/mode/owner manifest, installs an immutable version, publishes stable
systemd/WirePlumber files with rollback and enables the daemon without starting
services or loading modules. A separately confirmed fixed activation revalidates
the installation, warns that Bluetooth devices will disconnect, restarts
Bluetooth and the daemon together and waits for its control socket. System
Remove now requires an empty project runtime, deletes only verified system
integration, restarts Bluetooth to unload the hook and retains versioned
userspace, settings and kernel cache. A separate confirmed schema-aware Purge
now validates every supported retained-state layout before deleting individual
entries and refuses unknown schemas, paths, links, owners or modes. Ordinary
Real ordinary-Linux install qualification and a fresh SteamOS acceptance run
remain before this gate can close. The ordinary package formats and lifecycle
scripts now pass package-level contract tests, but no Debian/Fedora/Arch
hardware host has been qualified; they remain theoretically compatible rather
than advertised as supported.

- Main-repository CI builds and uploads Decky and ordinary Linux package
  artifacts without `.ko` files.
- Kernel CI publishes signed per-kernel artifacts and machine-readable index
  metadata.
- Installer verifies signature, checksum, architecture, kernel release,
  vermagic and contract before loading.
- Startup health checks decide whether the installed artifact still works after
  a SteamOS update. An invalid module is not loaded automatically.
- Local compilation uses the same pinned source and container definition as CI.
- Failure offers a clear retry/build path and never makes boot depend on the
  module.

Exit condition: a fresh compatible SteamOS installation can install, update,
recover from a kernel change and uninstall without manual system modification.
