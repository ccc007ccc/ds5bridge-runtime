# Roadmap

[简体中文](ROADMAP.zh-CN.md)

This roadmap records evidence and remaining gates for the single native USB
backend. It does not list abandoned fallback implementations.

## Verified by 2026-07-30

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
- Kernel release authentication uses the protected `release-2026-07` public
  key and an append-only signed schema-2 index. The stable index is deliberately
  empty.
- Signed local-build source and a pinned rootless Podman build plan are
  published. The public source still reports product Stage 7, below the
  userspace Stage 8 gate.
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
4. Publish a clean signed source plan and/or immutable candidate for the same
   qualified revision.
5. Promote the exact architecture + full kernel release into a newer signed
   stable index.

Until this closes, public installers must keep activation blocked.

## Gate 2: fresh SteamOS installation

Starting from a host with no development service, plugin, module, hook, gadget
or retained state:

1. download the public Decky ZIP;
2. install through Decky Loader;
3. verify Install makes only the documented userspace changes;
4. obtain/build the exact accepted kernel bundle;
5. separately confirm Activate and its Bluetooth restart;
6. use the controller, then test Remove and schema-aware Purge;
7. prove the final host state equals the baseline except for kernel taint that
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
- Add a new exact SteamOS kernel target only after signed headers, toolchain,
  double build and runtime qualification.
- Treat Debian/Ubuntu, Fedora/RPM and Arch as theoretical/package-compatible
  until a real host completes installation and runtime qualification.

## Completion condition

A fresh supported SteamOS host can download, install, obtain an exact verified
kernel bundle, activate, survive a kernel mismatch or daemon failure, update,
remove and purge without manual system repair, while representative games and
human audio/headset tests behave close enough to a cabled DualSense.
