# DS5Bridge

DS5Bridge republishes one Bluetooth DualSense as one native-looking wired
DualSense on Linux. Games and tools use the normal Sony USB interfaces instead
of a project-specific virtual-controller API:

```text
Bluetooth DualSense
  -> BlueZ + ds5-uhid-hook
  -> ds5bridged
  -> ds5bridge virtual HCD/UDC + ConfigFS
  -> Sony 054c:0ce6 USB parent
       -> hid-playstation
       -> snd-usb-audio + Sony UCM
```

The target includes buttons, sticks, touchpad, gyro, battery, LEDs, classic
rumble, adaptive triggers, both audio-driven haptic actuators, controller
speaker/headset output and microphone capture. Applications should not need a
DS5Bridge-specific patch.

## Project status

This is active hardware-development software, not a stable release. The native
USB identity, controller-derived feature reports, HID input/output and full
duplex UAC1 transport have passed the exact SteamOS-kernel VM and controlled
host qualification. Adaptive triggers and simultaneous speaker/haptic output
have also been confirmed on hardware.

Still open are broader game, Steam Input, Proton and community-tool
compatibility; headset insertion/routing; subjective microphone quality and
latency; stable userspace release qualification; fresh SteamOS installation
acceptance; and real non-SteamOS package qualification. See
[`docs/ROADMAP.md`](docs/ROADMAP.md) for the current gates.

The installation, update, privilege and cross-distribution design, including
an honest per-item implementation status, is maintained in
[`docs/DELIVERY_ARCHITECTURE.md`](docs/DELIVERY_ARCHITECTURE.md). Runtime feature
qualification and product delivery are separate gates; passing one does not
imply the other is complete.

## Downloads / 下载

Preview builds are published on the
[GitHub Releases page](https://github.com/ccc007ccc/ds5bridge/releases). SteamOS
users should download the versioned `ds5bridge-decky-*.zip`, not GitHub's
automatic source archive. Checksummed deb, RPM and Arch packages are published
for ordinary x86_64 Linux systems.

预览版统一发布在
[GitHub Releases 页面](https://github.com/ccc007ccc/ds5bridge/releases)。SteamOS
用户应下载带版本号的 `ds5bridge-decky-*.zip`，不要下载 GitHub 自动生成的源码
压缩包。Release 同时提供带校验和的 deb、RPM 和 Arch x86_64 安装包。

The signed stable kernel index intentionally has no prebuilt module yet, and
the published local-build source is still below the Stage 8 consumer gate. The
first Preview therefore validates download and installation but cannot start
the bridge yet. See [`docs/RELEASES.md`](docs/RELEASES.md) or the
[中文发布说明](docs/RELEASES.zh-CN.md).

## Repository boundary

This repository owns:

- the Bluetooth hook, report translation and reconnect-safe controller claim;
- native USB userspace composition and the audio/Opus bridge;
- `ds5bridged`, its control protocol, Decky and desktop front ends;
- ordinary Linux packaging and the verified kernel-module consumer.

The separate `ds5bridge-kernel` repository owns both exact-kernel modules,
their pinned build containers, kernel target matrix, VM qualification and
module releases. Decky and normal Linux packages do not embed `.ko` files.

## Development

Rust work is built inside the `dev` distrobox on SteamOS:

```sh
distrobox enter dev -- cargo test --workspace --locked
distrobox enter dev -- cargo clippy --workspace --locked --all-targets -- -D warnings
distrobox enter dev -- cargo build --workspace --locked --release
```

UI verification and Decky packaging use the workspace under `ui/`:

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && pnpm install --frozen-lockfile'
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && pnpm verify'
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && pnpm package'
```

`pnpm package` consumes the release `ds5bridged` and
`libds5_uhid_hook.so` built by the Rust command above, adds only fixed system
assets, generates the exact bootstrap manifest and rejects links or kernel
modules. The staged payload uses Decky Loader's real root-plugin `0755` mode;
the manifest separately binds the stricter final modes restored under
`/var/lib/ds5bridge`. CI transfers those two userspace outputs from the Rust
job into the Decky packaging job.

Ordinary x86_64 Linux package builds produce byte-identical deb, RPM and Arch
payloads and verify their package-manager scripts without installing them on
the host:

```sh
distrobox enter dev -- cargo build \
  --manifest-path ui/desktop/src-tauri/Cargo.toml --locked --release
distrobox enter dev -- python3 packaging/linux/build-packages.py \
  --source-date-epoch "$(git show -s --format=%ct HEAD)"
distrobox enter dev -- python3 packaging/linux/verify-packages.py dist/packages
```

See [`packaging/linux/README.md`](packaging/linux/README.md) for the package,
activation, removal and schema-aware purge contracts. This is package-level
evidence and theoretical cross-distribution compatibility, not a declaration
that Debian, Fedora or Arch has passed hardware qualification.

Kernel compilation must use the pinned, network-isolated builder in the kernel
repository. Do not install host headers or DKMS into SteamOS for this project.

## Safety model

- Kernel modules must exactly match the complete running `uname -r`, ABI,
  architecture, descriptor contract and signed artifact manifest.
- Modules are loaded after boot and are never initramfs- or boot-critical.
- The bridge does not force Bluetooth reconnect, pairing, suspend or reboot.
- Project runtime ownership is exact and volatile under ConfigFS and `/run`.
  Foreign objects are never adopted or removed.
- User tuning is the sole persistent runtime state, stored privately in
  `/var/lib/ds5bridge/settings.json` and replaced atomically.
- A teardown failure blocks automatic retry until ownership-checked cleanup
  succeeds, preventing duplicate USB or audio objects from accumulating.

## Documentation

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — system ownership and data
  paths
- [`docs/SPEC.md`](docs/SPEC.md) — product contract and acceptance criteria
- [`docs/KERNEL_BACKEND.md`](docs/KERNEL_BACKEND.md) — module-consumer trust
  contract
- [`docs/DELIVERY_ARCHITECTURE.md`](docs/DELIVERY_ARCHITECTURE.md) — install,
  update, privilege, packaging and distribution-provider architecture
- [`docs/NATIVE_USB_BASELINE.md`](docs/NATIVE_USB_BASELINE.md) — measured wired
  DualSense baseline
- [`docs/modules/`](docs/modules/) — focused implementation notes

## License

Main-repository code is available under the MIT License. See [`LICENSE`](LICENSE).
