# Installation and removal

[简体中文](INSTALLATION.zh-CN.md)

## Platform scope

SteamOS with Decky Loader is the primary path and the only hardware-tested
platform. Debian/Ubuntu, Fedora/RPM and Arch packages have passed reproducible
build, structure and maintainer-script tests only; they have not been installed
or run on those distributions and do not constitute a support claim.

The current public `v0.1.3` release is an Installer Preview. Installation can
be tested, but bridge activation is intentionally blocked until a product
Stage 8 kernel bundle is published.

## SteamOS and Decky

1. Download `ds5bridge-decky-VERSION.zip` from the release assets.
2. Install the exact ZIP through Decky Loader's local/manual plugin flow.
3. Open **DS5 Bridge → System**.
4. **Install** verifies the bundled manifest, hashes, owners and modes, copies
   one immutable userspace version below `/var/lib/ds5bridge/versions` and
   atomically publishes the owned systemd, Bluetooth, udev and WirePlumber
   integration.

Install does not start the daemon, restart Bluetooth or load a module.

**Activate** is a separate confirmation. It revalidates the installed version,
restarts `bluetooth.service`, starts DS5Bridge and waits for the control
socket. Restarting Bluetooth disconnects every Bluetooth device. The action is
unavailable when the signed kernel index/local-build source cannot satisfy the
embedded kernel contract.

Decky Loader runs this plugin backend as root because `plugin.json` carries
the reviewed `root` flag and API version. The persistent daemon is still a
separate systemd service: plugin update and plugin removal both terminate the
backend process and must not silently remove system integration.

## Ordinary Linux packages

Choose one x86_64 package:

```sh
sudo apt install ./ds5bridge_VERSION-1_amd64.deb
sudo dnf install ./ds5bridge-VERSION-1.x86_64.rpm
sudo pacman -U ./ds5bridge-VERSION-1-x86_64.pkg.tar.zst
```

All formats carry the same userspace payload and require a glibc ABI no newer
than 2.39. Their install scripts reload systemd metadata and enable
`ds5bridge.service` for a later boot; they do not start services, restart
Bluetooth or load modules. Upgrades preserve an administrator-disabled service.

A normal reboot is the least surprising activation path. An administrator may
instead explicitly restart Bluetooth and DS5Bridge, accepting that all
Bluetooth devices will disconnect. A userspace package never bypasses exact
kernel-bundle verification.

## Kernel acquisition

The daemon first checks a cached, signed stable index for the exact architecture
and complete `uname -r`. It verifies signatures, manifest schema, target lock,
module ABIs, dependencies, hashes, ELF metadata and vermagic before loading.

If no stable artifact exists, the UI may offer a canonical local build only
when the signed source plan contains the exact target. The build uses rootless
Podman, a pinned builder and two network-disabled compilations; both outputs
must match and pass the same consumer contract.

Secure Boot kernel-module signing is separate from Minisign release
authentication. A host that enforces signed modules needs an enrolled local or
distribution key and correctly signed `.ko` files. DS5Bridge never disables
Secure Boot, lockdown or signature enforcement.

## Remove

Use the DS5Bridge maintenance UI when possible. Remove is available only when
the daemon socket, project modules, native USB topology and runtime audio rule
are absent. It stops/disables the owned service, removes verified integration
and restarts Bluetooth so the hook leaves the service environment.

Remove retains immutable versions, settings, kernel cache, lifecycle records
and local-build receipts below `/var/lib/ds5bridge`.

Package-manager equivalents:

```sh
sudo apt remove ds5bridge
sudo dnf remove ds5bridge
sudo pacman -R ds5bridge
```

## Purge

Purge is schema-aware, not a recursive directory deletion. It validates every
allowed retained path, schema, owner, mode and file type before deleting owned
entries. Unknown schemas, extra files, links or special files fail closed.

Debian exposes a native purge transition:

```sh
sudo apt purge ds5bridge
```

RPM and Arch require a purge request before final removal:

```sh
sudo ds5bridge-purge --request
sudo dnf remove ds5bridge

sudo ds5bridge-purge --request
sudo pacman -R ds5bridge
```

If final purge fails, retained state and the request marker remain for
inspection. Reinstall the same package and retry; do not manually delete
`/var/lib/ds5bridge`.

## Troubleshooting boundaries

- Never force-load a module built for a different kernel.
- Do not place project modules in the initramfs or `modules-load.d`.
- Do not delete broad ConfigFS or `/run` paths to fix an ownership error.
- A kernel taint from a previously loaded out-of-tree module remains until
  reboot even after a clean unload; that alone is not an active module.
- Diagnostics may inspect other distributions logically, but only SteamOS
  hardware results may be described as tested.
