# DS5Bridge

[简体中文](README.zh-CN.md)

DS5Bridge makes one Bluetooth DualSense appear to Linux as one native wired
DualSense. Games use the normal Sony USB interfaces instead of a project-only
controller API:

```text
Bluetooth DualSense
  -> BlueZ + ds5-uhid-hook
  -> ds5bridged
  -> ds5bridge virtual HCD/UDC + ConfigFS
  -> Sony 054c:0ce6 USB composite device
       -> hid-playstation
       -> snd-usb-audio + Sony UCM
```

The target covers buttons, sticks, touchpad, gyro, battery, LEDs, rumble,
adaptive triggers, speaker/headset output, two audio-driven haptic channels and
microphone input without patching individual games.

## Current status

The latest public release is an **Installer Preview**, not an operational
bridge release. The Decky ZIP and deb/RPM/Arch packages can be downloaded and
their installation paths can be tested, but activation remains fail-closed:

- the signed stable kernel index contains no prebuilt bundle;
- the published local-build source reports product Stage 7;
- userspace requires a qualified Stage 8 bundle.

SteamOS is the only platform on which controller hardware has been exercised.
The Debian, RPM and Arch packages pass reproducible build and package-contract
tests, but they have not been installed, run or hardware-tested on those
distributions.

The native descriptor, HID, audio and teardown paths have substantial SteamOS
qualification. Remaining product gates include repeated clean installation and
reconnect, representative Steam Input/native/Proton software, headset routing
and human audio/microphone acceptance. See [the roadmap](docs/ROADMAP.md).

## Downloads

Use the [GitHub Releases page](https://github.com/ccc007ccc/ds5bridge/releases).
SteamOS users need the versioned `ds5bridge-decky-*.zip`, not GitHub's
automatic source archive. The same release contains deb, RPM and Arch x86_64
packages, `packages.json` and `SHA256SUMS`.

Installation and removal behavior is documented in
[Installation](docs/INSTALLATION.md). Release asset names and integrity checks
are in [Releases](docs/RELEASES.md).

## Repository boundary

This repository owns userspace:

- Bluetooth claiming, the UHID hook and report conversion;
- the native USB session, Opus/audio bridge and lifecycle supervisor;
- `ds5bridged`, its control protocol, Decky and desktop front ends;
- ordinary Linux packaging and the verified kernel-bundle consumer.

The separate
[`ds5bridge-kernel`](https://github.com/ccc007ccc/ds5bridge-kernel)
repository owns both kernel modules, pinned target builders, qualification and
signed kernel releases. No Decky ZIP or ordinary Linux package may contain a
`.ko` file.

## Safety model

- A module must match the complete `uname -r`, architecture, ABI, descriptor
  contract and verified manifest.
- Modules load after boot and are never placed in the initramfs or made
  boot-critical.
- Decky installation starts only the management daemon; it does not restart
  Bluetooth or WirePlumber and does not load modules. Ordinary Linux packages
  still only enable the service for a later boot.
- First-time setup is offered only after module load and separately confirms a
  WirePlumber refresh plus Bluetooth restart, which disconnects every Bluetooth
  device.
- Runtime and cleanup operate only on exact project-owned objects. Ambiguous or
  foreign ConfigFS, UDC, udev or state objects fail closed.
- A failed teardown blocks automatic retry until exact recovery succeeds.

## Development

SteamOS is the runtime host, not the compiler environment. Rust and UI work is
built in the `dev` distrobox:

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge && \
   cargo fmt --all -- --check && \
   cargo test --workspace --locked && \
   cargo clippy --workspace --locked --all-targets -- -D warnings && \
   cargo build --workspace --locked --release'

distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && \
   pnpm install --frozen-lockfile && pnpm verify && pnpm package'
```

Kernel compilation uses only the pinned builder in `ds5bridge-kernel`; do not
install host kernel headers, GCC or DKMS for this project. See
[Development](docs/DEVELOPMENT.md).

## Documentation

- [Documentation index](docs/README.md)
- [Product contract](docs/SPEC.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Bluetooth protocol](docs/PROTOCOL.md)
- [Measured native USB baseline](docs/NATIVE_USB_BASELINE.md)
- [Installation and lifecycle](docs/INSTALLATION.md)
- [Development and verification](docs/DEVELOPMENT.md)
- [Releases](docs/RELEASES.md)
- [Roadmap](docs/ROADMAP.md)

## License

Main-repository code is available under the [MIT License](LICENSE).
