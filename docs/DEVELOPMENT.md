# Development and Verification

[简体中文](DEVELOPMENT.zh-CN.md)

## Environment Rule

SteamOS is the runtime host and is immutable. Do not install compilers, kernel
headers, package tooling or analysis utilities into the host for this project.
Build and test in the `dev` distrobox:

```sh
distrobox enter dev -- bash -lc '
  cd /home/deck/Code/Steam/ds5bridge-runtime &&
  cargo fmt --all -- --check &&
  cargo test --workspace --all-targets --locked &&
  cargo clippy --workspace --all-targets --locked -- -D warnings &&
  cargo build --workspace --locked --release
'
```

Host commands are limited to read-only inspection or an explicitly authorized
hardware qualification. Ordinary tests never pair/disconnect a controller,
load modules, restart BlueZ, mount FunctionFS, suspend, reboot or power off the
machine.

## Workspace Rules

The dependency direction is intentionally small. Arrows below mean "depends
on":

```text
ds5bridge-linux-io   -> ds5bridge-core
ds5bridge-audio      -> ds5bridge-core + ds5bridge-linux-io
ds5bridge-runtime    -> ds5bridge-core + ds5bridge-linux-io + ds5bridge-audio
ds5bridge-bluez-hook -> ds5bridge-core
```

Keep protocol/descriptor logic pure in `core`; keep unsafe Linux syscall
boundaries in `linux-io`; keep codec and fixed-buffer work in `audio`; keep
session/process orchestration in `runtime`. The hook remains a standalone
`cdylib` and must not link the runtime or audio crates.

Do not add an async runtime, provider framework, installer abstraction or a new
crate unless a measured boundary requires it. Preserve the single controller
writer, fixed-capacity queues and allocation-free steady-state audio path.

## Contracts

Changes to public behavior must update the matching JSON contract and human
documentation in the same commit:

- `contracts/features.v1.json`
- `contracts/control-api.v1.json`
- `contracts/kernel-requirements.v1.json`

Contract tests run as part of `cargo test`. The production runtime never reads
these JSON files.

## Diagnostics

The repository keeps read-only capture and explicit qualification tools:

| Tool | Purpose |
| --- | --- |
| `scripts/capture-dualsense-baseline.sh` | Capture USB/HID/audio baseline data |
| `scripts/dump-hid-features.pl` | Read Feature reports described by a HID descriptor |
| `scripts/qualify-native-bluetooth.sh` | Explicit end-to-end hardware qualification using a sibling kernel repository |
| `ds5-diag-collector` | Bounded kernel diagnostic-ring capture |
| `ds5-native-host-check` | Host-side native HID enumeration and report check |
| `ds5-native-qualify` | One bounded native session or stale-session recovery |

Windows helpers under `tools/` are protocol evidence tools, not runtime
dependencies. Captures may contain controller identifiers and calibration;
store them outside Git with private permissions.

## Change Checklist

1. Preserve unrelated changes in a dirty worktree.
2. Keep module delivery, service management and UI out of this repository.
3. Add focused tests for parsing, ownership and rollback changes.
4. Run the full workspace gates in `dev`.
5. Validate all contract JSON and documentation links.
6. Run hardware qualification only when the user explicitly authorizes it.
7. Stop once behavior, contracts, CI and tests agree; do not chase speculative
   micro-optimizations.
