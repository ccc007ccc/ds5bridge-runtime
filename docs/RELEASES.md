# Releases

[中文说明](RELEASES.zh-CN.md)

Download published builds from the
[GitHub Releases page](https://github.com/ccc007ccc/ds5bridge/releases). Do not
use GitHub's automatic “Source code” archives as a Decky plugin.

## Which file to download

| Environment | Release asset |
| --- | --- |
| SteamOS with Decky Loader | `ds5bridge-decky-VERSION.zip` |
| Debian or Ubuntu x86_64 | `ds5bridge_VERSION-1_amd64.deb` |
| Fedora or another compatible RPM system x86_64 | `ds5bridge-VERSION-1.x86_64.rpm` |
| Arch Linux x86_64 | `ds5bridge-VERSION-1-x86_64.pkg.tar.zst` |

SteamOS is the primary target. The ordinary Linux packages pass reproducible
package-contract tests, but they have not been installed, run or hardware-tested
on Debian/Ubuntu, Fedora/RPM or Arch hosts.

## SteamOS preview installation

1. Download the versioned Decky ZIP from the release assets.
2. Install that ZIP through Decky Loader's local/manual plugin installation
   flow, then open **DS5 Bridge**. Overview shows the one valid next step.
3. **Install DS5Bridge** verifies and copies the bundled userspace, then starts
   only its management daemon. It does not restart Bluetooth or WirePlumber and
   does not load a kernel module.
4. **Install modules** then offers a current-kernel local build or an exact
   network download. The current stable index has no matching prebuilt module,
   and the published local-build source reports Stage 7 while this userspace
   requires Stage 8. Source verification rejects it before container setup or
   compilation; the project must publish genuinely accepted Stage 8 source.
5. Once accepted Stage 8 source or artifacts exist, Overview advances to
   **Load modules**. After loading, **Complete first-time setup** refreshes the
   current SteamOS user's WirePlumber policy and restarts Bluetooth, which
   disconnects every Bluetooth device. Reconnect the DualSense afterward.
6. Bridge control appears only after userspace, modules and both service
   integrations are actually ready. These remain distinct actions.

These releases are installer/package Previews, not operational bridge releases.
They exist so a clean GitHub download, Decky bootstrap, package install and
removal can be tested without pretending the kernel gate is complete.

## Ordinary Linux installation

```sh
sudo apt install ./ds5bridge_VERSION-1_amd64.deb
sudo dnf install ./ds5bridge-VERSION-1.x86_64.rpm
sudo pacman -U ./ds5bridge-VERSION-1-x86_64.pkg.tar.zst
```

Installing a package enables the service for a later boot but does not start or
restart services, restart Bluetooth, or load modules during installation.

## Integrity and provenance

Each release includes one `SHA256SUMS` covering the Decky ZIP, all three Linux
packages and `packages.json`:

```sh
sha256sum --check SHA256SUMS
```

GitHub also records build provenance for every listed asset. With GitHub CLI:

```sh
gh attestation verify ds5bridge-decky-VERSION.zip \
  --repo ccc007ccc/ds5bridge
```

The main repository rejects `.ko` files from source, CI artifacts and release
assets. Kernel modules come only from the separately qualified exact-kernel
release workflow or the explicit current-kernel local build.
The main release workflow also refuses to package a userspace release until the
stable index plus the exact local-build plan and source tag referenced by its
embedded contract are reachable from GitHub. Publish those immutable kernel
assets first; a missing source release must not become a clickable but broken
user path. Project metadata signatures are optional and disabled by default;
checksums, exact target identity, ABI, ELF, vermagic and product Stage remain
mandatory.
