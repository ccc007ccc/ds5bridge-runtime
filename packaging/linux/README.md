# Ordinary Linux packages

[简体中文](README.zh-CN.md)

DS5Bridge builds one x86_64 userspace payload as Debian, RPM and Arch package
formats. These packages are currently package-contract artifacts, not a claim
that Debian, Fedora or Arch has passed end-to-end hardware qualification. CI
checks their structure and lifecycle logic without installing them on another
distribution.

Tagged Preview releases publish the three packages, `packages.json`, one
release-wide `SHA256SUMS` and GitHub build provenance. They are direct package
downloads, not signed Debian/RPM/Arch repositories; repository metadata and
package-manager trust integration remain a separate distribution gate.

## Contract

All three formats contain byte-identical copies of:

- `ds5bridged`, the Tauri desktop executable and the schema-aware purge helper;
- the BlueZ preload hook;
- fixed systemd, Bluetooth, udev and WirePlumber integration;
- the desktop entry, icon and license.

They target x86_64 and a maximum required glibc symbol version of 2.39. The
build rejects a source ELF that requires a newer glibc ABI. Neither the source
repository nor any generated ordinary package contains a kernel module.
Modules still come from a separately verified exact-kernel release or an
explicit canonical local build.

On first installation, maintainer scripts reload systemd metadata and enable
`ds5bridge.service` for a later boot. They never start or restart a service,
restart Bluetooth, or load/unload a module. Upgrades preserve a service that
the administrator disabled. Final removal stops and disables only the owned
DS5Bridge service and reloads systemd metadata.

## Build and verification

The release userspace binaries and desktop frontend must already exist. Local
Rust and UI builds are run inside the `dev` distrobox:

```sh
distrobox enter dev -- cargo build --workspace --locked --release
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge/ui && pnpm install --frozen-lockfile && pnpm verify'
distrobox enter dev -- cargo build \
  --manifest-path ui/desktop/src-tauri/Cargo.toml \
  --locked --release
distrobox enter dev -- python3 packaging/linux/build-packages.py \
  --source-date-epoch "$(git show -s --format=%ct HEAD)"
distrobox enter dev -- python3 packaging/linux/verify-packages.py dist/packages
```

The verifier parses all three real package formats and rejects unexpected
files, directories, owners, modes, links, special files, dependencies,
maintainer actions, glibc requirements, checksums or index fields. It also
proves that the three payloads are byte-identical and contain no `.ko` file.
Contract tests build each format twice from the same inputs and require
byte-for-byte reproducible packages.

## Installation and activation

The corresponding package-manager commands are:

```sh
sudo apt install ./ds5bridge_VERSION-1_amd64.deb
sudo dnf install ./ds5bridge-VERSION-1.x86_64.rpm
sudo pacman -U ./ds5bridge-VERSION-1-x86_64.pkg.tar.zst
```

A normal reboot is the simplest supported way to activate the newly installed
Bluetooth drop-in and enabled daemon. An administrator may instead explicitly
restart `bluetooth.service` and `ds5bridge.service`, but doing so disconnects
every Bluetooth device. In either case, the daemon still accepts only an exact,
verified kernel bundle; installing a userspace package cannot bypass that
contract.

## Remove versus purge

Normal removal retains `/var/lib/ds5bridge`, including settings, lifecycle
state, verified cache and local-build receipts:

```sh
sudo apt remove ds5bridge
sudo dnf remove ds5bridge
sudo pacman -R ds5bridge
```

Before a purge, stop the bridge and remove/unload the project kernel bundle
through the lifecycle UI. The purge helper refuses to proceed while fixed
integration, the daemon socket, either project module, the native USB topology
or the runtime audio rule remains.

Debian has a native purge transition, so its `postrm purge` embeds and runs the
canonical helper even after package-owned files have been removed:

```sh
sudo apt purge ds5bridge
```

RPM and Arch have no equivalent package-manager transition. Request purge
before final removal; this takes the shared bootstrap lock, validates the
current retained-state schema without deleting it, then records the root-owned
mode-`0600` marker `/var/lib/ds5bridge/.purge-request`:

```sh
sudo ds5bridge-purge --request
sudo dnf remove ds5bridge

sudo ds5bridge-purge --request
sudo pacman -R ds5bridge
```

Their final-removal script contains the same canonical schema-aware helper and
runs it only when that marker exists. Unknown schemas, extra paths, unsafe
owners or modes, links and special files fail closed before retained-state
deletion begins. A failed RPM/Arch post-removal purge leaves the retained state
and marker intact; reinstall the same package to inspect and retry rather than
deleting `/var/lib/ds5bridge` manually.
