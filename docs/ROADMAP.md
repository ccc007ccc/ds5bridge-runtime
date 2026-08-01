# Roadmap

[简体中文](ROADMAP.zh-CN.md)

This roadmap records evidence and remaining gates for the single native USB
backend. It does not list abandoned fallback implementations.

## Verified by 2026-07-31

- Production uses one `NativeSession`: measured UAC1, FunctionFS HID and the
  project virtual HCD/UDC under one Sony USB parent.
- Controller-derived calibration, pairing and firmware reports reach
  `hid-playstation`; only the exposed pairing identity is derived.
- HID input/output, adaptive triggers, four-channel speaker/haptics, microphone
  transport, Sony UCM and controlled teardown have passed substantial SteamOS
  qualification.
- Lifecycle ownership is fail-closed. Failed teardown enters `blocked`;
  retry must first prove exact stale recovery.
- Settings, load policies, candidate/LKG/quarantine records and schema-aware
  purge are versioned and tested.
- Kernel release metadata has an explicit `disabled|required` signature policy.
  Default publication is checksum-bound and does not require Minisign; strict
  publication retains the protected `release-2026-07` key. The stable index is
  deliberately empty.
- The schema-3 local-build plan separates clean source from an independently
  released, SHA-256-bound prebuilt SteamOS builder. The user machine only runs
  `podman load`, then acquires exact Valve headers for the running kernel; it
  does not assemble a toolchain image. The public source still reports product
  Stage 7, below the userspace Stage 8 gate.
- Decky, deb, RPM and Arch Preview assets are released with checksums and GitHub
  provenance. Packages and ZIPs contain no kernel module.
- Ordinary packages build reproducibly and share one exact payload. They have
  not been installed or hardware-tested outside SteamOS.
- The controller UAC teardown race has a source fix in VHCI `0.10.2`; clean
  exact-target builds are reproducible. Runtime stress qualification of that
  fix remains open.
- FunctionFS HID endpoint waits now use cancellable native AIO, and the audio
  engine retains a producer wake that arrives before thread attachment. Focused
  Rust tests pass; exact host-stall runtime qualification remains open.

## Gate 1: qualified kernel delivery

1. Run exact-target active-UAC teardown stress for VHCI `0.10.2`.
2. Confirm no request UAF/leak, lockup, Oops or stale USB/audio object.
3. Complete the Stage 8 product gates instead of changing the stage number by
   assertion.
4. Publish an immutable schema-3 source plan and/or candidate for the same
   qualified revision, always with `SHA256SUMS` and optionally with strict
   Minisign metadata.
5. Promote the exact architecture + full kernel release into a newer
   checksum-bound stable index; strict signing remains an optional policy.

Until this closes, default production mode must keep Stage 7 module installation
and bridge startup blocked. Only an explicitly enabled and continuously marked
developer mode may lower the minimum product stage to 7 for the qualification
work below; no other compatibility or integrity check is relaxed.

## Gate 2: fresh SteamOS installation

Starting from a host with no development service, plugin, module, hook, gadget
or retained state:

1. download the public Decky ZIP;
2. install through Decky Loader;
3. verify **Complete DS5Bridge installation** makes only the documented userspace changes and
   starts only the management daemon;
4. build for the complete current kernel or download an exact accepted bundle,
   then load it explicitly without an early Bluetooth restart;
5. confirm **Complete first-time setup** refreshes WirePlumber and Bluetooth
   only after module load, then reconnect the controller;
6. use the controller, then test Stop and the schema-aware **Delete modules**
   transaction;
7. verify the cancellable delayed Decky cleanup: replacement startup preserves
   host integration, while a true removal deletes only verified owned state;
8. prove the final host state equals the baseline except for kernel taint that
   can clear only at reboot.

## Gate 3: human feature acceptance

- Buttons, sticks, touchpad and gyro latency.
- Classic rumble and output response in an unmodified game.
- Both haptic channels together with speaker audio.
- Controller speaker level and stereo headset output.
- Built-in and headset microphone quality and latency.
- Headset insertion/removal and UCM route switching.
- Repeated natural reconnect without host-forced connection.

## Gate 4: application compatibility

Test with the physical USB baseline removed:

- Steam Input enabled and disabled;
- representative native Linux games;
- representative Proton games;
- direct-access community tools and haptics software.

Fix failures in DS5Bridge or document a real kernel/driver limitation. Do not
patch community programs one by one to recognize a project-specific identity.

## Gate 5: remaining engineering risks

- Replace or prove a hard bound for the engine-to-transmitter
  `std::sync::mpsc` inbox.
- Retain a natural-enumeration raw UAC `GET_RES` trace.
- Resolve or continue to guard the documented `g_audio_setup()` failure-path
  pointer concern.
- Keep end-user current-kernel builds bound to a rechecked headers identity and
  byte-identical double build. Stable candidates still require separate
  exact-target runtime qualification for the same bytes.
- Treat Debian/Ubuntu, Fedora/RPM and Arch as theoretical/package-compatible
  until a real host completes installation and runtime qualification.

## Completion condition

A fresh supported SteamOS host can download, install userspace, prepare and load
an exact verified current-kernel bundle, bridge, survive a kernel mismatch or
daemon failure, update, delete modules and remove all documented integration
without manual system repair, while representative games and human
audio/headset tests behave close enough to a cabled DualSense.
