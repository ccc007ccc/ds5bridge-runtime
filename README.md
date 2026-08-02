# DS5Bridge Runtime

[简体中文](README.zh-CN.md)

DS5Bridge Runtime is the Linux userspace data path that makes one hooked
Bluetooth DualSense appear as one native USB DualSense. It contains no user
interface, installer, package manager, kernel builder, or service manager.

```text
BlueZ + ds5bridge-bluez-hook
        +-- private raw-only UHID transport
        |
        v
ds5bridge-runtime --runtime-dir R --state-dir S
        |
        +-- hidraw / Bluetooth report translation
        +-- ConfigFS + FunctionFS native USB composite
        +-- ALSA + Opus speaker, haptics and microphone path
        +-- newline-delimited JSON control socket at R/control.sock
```

The runtime is a component for a downstream product. A SteamOS integration,
for example, may expose it through a Decky plugin; that plugin belongs in a
separate repository and is not part of this one.

## What Is Included

- `ds5bridge-core`: protocol, USB descriptors, CRC, telemetry and diagnostics.
- `ds5bridge-linux-io`: private hidraw transport, FunctionFS and temporary
  controller access claims.
- `ds5bridge-audio`: ALSA, Opus and fixed-buffer audio/haptics processing.
- `ds5bridge-runtime`: the supervisor, native session and control server.
- `ds5bridge-bluez-hook`: the independent `cdylib` injected into BlueZ.

The runtime consumes an already prepared kernel interface. It does not build,
download, load, stop or remove kernel modules. It also does not install udev,
WirePlumber, BlueZ or systemd configuration.

## Starting It

The downstream supervisor must provide absolute, private directories and start
the binary with root privileges:

```sh
ds5bridge-runtime \
  --runtime-dir /run/my-product/ds5bridge \
  --state-dir /var/lib/my-product/ds5bridge \
  --control-uid 1000
```

`--control-uid` is optional. Without it, the control socket is service-only;
the runtime never guesses a desktop user from logind, `sudo`, or environment
variables. `--no-auto`, `--mic`, `--no-mic`, `--seconds`, `--quiet` and
`--diagnostic-log` are bounded runtime/test options. See
[Downstream integration](docs/DOWNSTREAM_INTEGRATION.md).

The BlueZ process must receive the same directory as an absolute
`DS5BRIDGE_RUNTIME_DIR` environment variable when the hook is loaded. The hook
reads it once, keeps its fast path fail-open, and sends microphone frames only
to that directory.

## Contracts

Machine-readable contracts live in [`contracts/`](contracts/):

- [`features.v1.json`](contracts/features.v1.json) lists implemented runtime
  capabilities and explicitly states what is outside this repository.
- [`control-api.v1.json`](contracts/control-api.v1.json) describes protocol 19,
  methods, events and stable error classes.
- [`kernel-requirements.v1.json`](contracts/kernel-requirements.v1.json) states
  the minimum kernel objects and downstream preconditions.

## Development

The SteamOS development host is immutable. From the repository root, build and
test in the provided `dev` distrobox:

```sh
distrobox enter dev -- bash -lc '
  cargo fmt --all -- --check &&
  cargo test --workspace --all-targets --locked &&
  cargo clippy --workspace --all-targets --locked -- -D warnings &&
  cargo build --workspace --locked --release
'
```

Hardware qualification is explicit and uses the separately maintained kernel
repository. Ordinary builds and tests do not change the host or load modules.

## Documentation

- [Architecture](docs/ARCHITECTURE.md) / [架构](docs/ARCHITECTURE.zh-CN.md)
- [Features](docs/FEATURES.md) / [功能](docs/FEATURES.zh-CN.md)
- [Control API](docs/CONTROL_API.md)
- [Kernel interface](docs/KERNEL_INTERFACE.md)
- [Downstream integration](docs/DOWNSTREAM_INTEGRATION.md) /
  [下游接入](docs/DOWNSTREAM_INTEGRATION.zh-CN.md)
- [Development](docs/DEVELOPMENT.md) / [开发](docs/DEVELOPMENT.zh-CN.md)
- [Bluetooth protocol](docs/PROTOCOL.md)
- [Native USB baseline](docs/NATIVE_USB_BASELINE.md)
- [Migration audit](docs/MIGRATION_MATRIX.md)

## License

MIT. See [LICENSE](LICENSE).
