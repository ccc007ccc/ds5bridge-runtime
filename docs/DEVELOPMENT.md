# Development and verification

[简体中文](DEVELOPMENT.zh-CN.md)

## Environment rule

SteamOS is the runtime host. Do not install a general compiler toolchain,
kernel headers or DKMS into the host for DS5Bridge.

- Rust, UI, Tauri and package builds run in `distrobox enter dev`.
- Kernel modules build only in the pinned `ds5bridge-kernel` container.
- Host commands are for read-only inspection or an explicitly authorized
  runtime test.

No normal test suspends, hibernates, reboots, powers off Bluetooth, pairs a
controller or forces a reconnect.

## Rust workspace

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge && \
   cargo fmt --all -- --check && \
   cargo test --workspace --all-targets --locked && \
   cargo clippy --workspace --all-targets --locked -- -D warnings && \
   cargo build --workspace --locked --release'
```

The workspace uses Rust 1.85 and denies Clippy warnings. Keep protocol parsing
and serialization pure where possible; I/O ownership belongs in access,
transport, native-session or lifecycle layers.

## UI and Decky

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && \
   pnpm install --frozen-lockfile && \
   pnpm verify && \
   pnpm package'
```

`pnpm verify` builds, type-checks and tests every applicable package.
TypeScript enables unused-local and unused-parameter checks. The Decky
packager verifies API version, root flag, fixed payload manifest, modes and
hashes, and recursively rejects links and `.ko` files.

The desktop and Decky shells share `@ds5bridge/core` and
`@ds5bridge/components`; do not implement a second protocol or settings model
inside a shell.

Decky Loader imports the plugin-root `main.py` by file location and adds only
`DECKY_PLUGIN_DIR/py_modules` to Python's module path. Backend helpers therefore
live in the `ds5bridge_backend` package under that directory; a root-level
helper import is invalid even if it works from a developer shell. The Python
tests and staged-payload verifier reproduce this Loader import boundary with
bytecode writes disabled, and the ZIP audit rejects Python caches.

Browser focus is not Steam gamepad focus. The desktop keeps the shared HTML
panel, while Decky owns a presentation-only vertical page stack built from
CommonUI `Field`, `ToggleField`, `DropdownItem` and `SliderField`. Both use the
same `Bridge` hook and core types. Lifecycle confirmations stay inside the
current page and must not hand a live controller to a detached modal. Overview
must
not capture B; every subpage uses `Focusable.onCancelButton` to return to its
parent. Never add a horizontal row of independent focus targets to Decky: use a
dropdown, slider or full-width vertical action instead. Tests must cover
startup, B navigation and left/right signed-slider bounds.

## Tauri and ordinary packages

```sh
distrobox enter dev -- cargo build \
  --manifest-path /home/deck/Code/Steam/ds5bridge/ui/desktop/src-tauri/Cargo.toml \
  --locked --release

distrobox enter dev -- python3 packaging/linux/build-packages.py \
  --source-date-epoch "$(git show -s --format=%ct HEAD)"
distrobox enter dev -- python3 packaging/linux/verify-packages.py dist/packages
distrobox enter dev -- python3 -m unittest \
  packaging/linux/tests/test_package_contract.py
```

Build the three formats twice into separate directories for a release and
compare every package plus `packages.json`. Verification parses the real
package formats, maintainer scripts, dependencies, owners, modes, glibc symbol
ceiling and payload hashes.

## Kernel integration

The main repository contains only the consumer contract. From the sibling
kernel repository:

```sh
./scripts/kernel/build-local.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64
```

Compilation occurs with networking disabled after the pinned builder exists.
Normal builds do not load modules. Loading or native-composite qualification
requires the complete target `uname -r`, explicit authorization and a host
that may safely lose the temporary virtual controller.

## Safe diagnostics

Useful repository tools:

| Tool | Purpose |
| --- | --- |
| `scripts/capture-dualsense-baseline.sh` | Read-only USB/Bluetooth descriptor and Feature baseline |
| `scripts/run-host-diagnostic.sh` | Bounded host state and log collection |
| `scripts/qualify-native-bluetooth.sh` | Explicit live native-session qualification |
| `scripts/reproduce-kernel-freeze.sh` | Controlled diagnostic reproduction; never a routine test |
| `scripts/verify-release-tag.py` | Version/tag/release-input contract |
| `packaging/linux/verify-packages.py` | Real package structure and payload verification |

Windows inspection helpers under `tools/` are retained for native descriptor,
HID, audio and plugin comparison. They are evidence tools, not Linux runtime
dependencies.

Raw captures and diagnostics may contain controller identifiers, calibration,
paths and logs. Store them outside Git with private permissions. Never commit
release private keys, passwords, `.ko` output, package build trees or captured
device identities.

## Change checklist

1. Read the product and ownership contracts before changing lifecycle code.
2. Preserve user changes in a dirty worktree.
3. Add focused tests for parsing, state transitions and failure rollback.
4. Run Rust and UI gates in distrobox.
5. Run package or kernel reproducibility checks when their inputs changed.
6. Verify documentation links and both languages.
7. Keep hardware claims narrower than the evidence: SteamOS results do not
   prove another distribution.
