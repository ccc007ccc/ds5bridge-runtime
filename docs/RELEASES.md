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
   flow, then open **DS5 Bridge → System**.
3. **Install** verifies and copies the bundled userspace. It does not start the
   daemon, restart Bluetooth or load a kernel module.
4. The signed stable kernel index currently contains no prebuilt module, and
   the published local-build source is Stage 7 while this userspace requires
   Stage 8. The System page must keep bridge activation blocked.
5. Once an accepted Stage 8 source or artifact is published, **Activate** will
   be a separate confirmation. It restarts Bluetooth and therefore disconnects
   every Bluetooth device before starting DS5Bridge.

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
assets. Kernel modules come only from the separately verified exact-kernel
workflow or the explicit canonical local build.
