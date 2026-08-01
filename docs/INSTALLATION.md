# Installation and removal

[简体中文](INSTALLATION.zh-CN.md)

## Platform scope

SteamOS with Decky Loader is the primary path and the only hardware-tested
platform. Debian/Ubuntu, Fedora/RPM and Arch packages have passed reproducible
build, structure and maintainer-script tests only; they have not been installed
or run on those distributions and do not constitute a support claim.

The current `v0.1.10` release is a Stage 7 test candidate. Its off-by-default
developer mode lets that candidate use the normal install, local-build,
validation, and load path. Production mode still accepts only Stage 8 or later.

## SteamOS and Decky

1. Download `ds5bridge-decky-VERSION.zip` from the release assets.
2. Install the exact ZIP through Decky Loader's local/manual plugin flow.
3. Open **DS5 Bridge**; Overview presents **Complete DS5Bridge installation**.
4. Installation verifies the bundled manifest, hashes, owners and modes, copies
   one immutable userspace version below `/var/lib/ds5bridge/versions` and
   atomically publishes the owned systemd, Bluetooth and WirePlumber
   integration. It then starts only the DS5Bridge management daemon and waits
   for its control socket.

Install does not restart Bluetooth or WirePlumber and does not load a module.
If the management daemon later stops, **Restore management service** starts only that
service; it does not interrupt Bluetooth.

If a release is still recorded but one of its fixed system files or enablement
links is missing or no longer matches, Overview shows **Repair DS5Bridge installation**
instead of pretending this is a first install. Repair stops an old bridge and
daemon when necessary, republishes the verified integration, starts the daemon
again and returns setup to pending. It still does not restart Bluetooth or
WirePlumber by itself.

Overview next shows the real module phase and one primary action that opens
**Kernel Modules**. Local build, network check, load, stop, and delete appear
there according to that phase. Only after the verified bundle is loaded does
**Complete first-time setup** appear. That fixed, confirmed action first restarts
the current SteamOS user's
`wireplumber.service`, then restarts `bluetooth.service`; desktop audio routing
refreshes briefly and every Bluetooth device disconnects. DS5Bridge records the
systemd instance IDs present when userspace was installed and considers setup
complete only when both services have subsequently started. Reopening the panel
or rebooting therefore restores the real state instead of relying on a UI flag.
Install and update also publish
`/var/lib/ds5bridge/integration-readiness.json` as pending first. During that
same boot the daemon rejects both manual and automatic bridging until the two
service refreshes are verified, so a new daemon cannot start against a
Bluetooth process that still carries the previous hook. Reconnect the
DualSense after completion; the daemon can then bridge it under the selected
load policy. Before either manual or automatic bridging, the daemon also
compares the published systemd, Bluetooth and WirePlumber files with the
current immutable version, so damaged integration fails closed until repair.

To participate in Stage 7 qualification, open **Kernel Modules → Developer
mode**, read the warning, and explicitly confirm. The daemon persists that
choice and changes only the minimum product stage from 8 to 7. ABI, complete
kernel release, headers identity, hashes, ELF metadata, dependencies, vermagic,
and byte-for-byte double-build checks remain unchanged. The mode stays visible
on Overview, Kernel Modules, and Diagnostics. Delete modules
before turning it off so a Stage 7 runtime, cache, or local build cannot become
residue that production mode refuses to manage.

Decky Loader runs this plugin backend as root because `plugin.json` carries
the reviewed `root` flag and API version. The persistent daemon is still a
separate systemd service: plugin update and plugin removal both terminate the
backend process and invoke the same backend uninstall hook. DS5Bridge therefore
uses a delayed, root-owned cleanup job instead of deleting anything inside the
hook itself. A replacement plugin cancels that job when it starts; if the
plugin directory does not return during the grace period, the job asks the
verified daemon to delete its owned module state, removes the fixed systemd,
Bluetooth and WirePlumber integration, and purges only schema-validated
DS5Bridge state. Unsafe or foreign state fails closed and is recorded in the
journal. The plugin exposes no self-uninstall action: use Decky Loader's plugin
management page.

## SteamOS kernel modules

Overview shows the current module phase and opens the Kernel Modules page.
Clicking **Install modules** or **Update modules** expands two sources in place,
without a detached modal:

- **Build and install locally** removes managed build residue, checks for at
  least 8 GiB free under `/var/tmp`, then performs two rootless-Podman builds
  for the complete current `uname -r`;
- **Network download** is selectable only when the index has an exact
  architecture and complete-kernel-release match.

For an existing bundle, one daemon-owned task builds or downloads and fully
validates the replacement first. Only after the new candidate is published does
it stop and unload the current modules. The UI does not chain a delete request
to a second task, and a preparation failure leaves the old runtime usable.

**Stop modules** stops bridging and unloads modules while retaining files.
**Delete modules** stops and unloads automatically, then schema-aware cleans
module files, caches, downloads, local builds and module-manager state. It does
not delete the Decky plugin or ordinary user settings. Decky Loader always owns
plugin removal and performs the broader host cleanup only after a true removal,
not during an update.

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

A normal reboot is the least surprising startup path. An administrator may
instead explicitly restart Bluetooth and DS5Bridge, accepting that all
Bluetooth devices will disconnect. A userspace package never bypasses exact
kernel-bundle verification.

## Kernel acquisition

The daemon checks the stable index for the exact architecture and complete
`uname -r`. Project metadata signatures are disabled by default and remain an
optional strict contract setting. SHA-256 binding, manifest schema, product
Stage, module ABIs, dependencies, ELF metadata and full vermagic are always
validated before a bundle can enter the cache or be loaded.

Local build plans bind DS5Bridge source and one reviewed builder per CPU
architecture; they do not enumerate kernel versions. Each click derives a
runtime target from the current machine:

- SteamOS reads the running kernel's `pkgbase`, installed package version and
  repository suffix, then downloads the exact Valve headers inside the
  temporary rootless container without modifying the host;
- other Linux distributions use the canonical installed build tree for
  `/lib/modules/$(uname -r)/build`. If it is missing, DS5Bridge stops before
  downloading source and asks the user to install matching headers with the
  distribution package manager. Before mounting it, DS5Bridge walks the
  participating tree: files and directories must be system-owned,
  non-writable by group/other and readable by the rootless builder; symlinks
  must remain inside the read-only mount.

Typical header commands are `sudo apt install linux-headers-$(uname -r)` on
Debian/Ubuntu and `sudo dnf install kernel-devel-$(uname -r)` on Fedora. Arch
users install the headers package corresponding to their exact kernel package.
The compiler, Make, binutils, pahole, kmod, GCC and LLVM/Lld live in the
temporary container. Compilation runs twice offline; the outputs must be byte
identical and pass the same consumer contract.

The system daemon may start before the graphical login exists. If no rootless
build account is available at that instant, it waits for the first seated
non-root desktop user and enables local build automatically; restarting the
service after login is not required, and the selected identity never changes
within that daemon process. Podman is always launched with `cgroupfs` after the
privilege drop, so the build does not depend on that user's systemd/DBus
session or require lingering.

Secure Boot kernel-module signing is separate from optional Minisign metadata
authentication. Local `.ko` output is unsigned by default. A host that enforces
signed modules needs an enrolled local or distribution key and correctly signed
modules; DS5Bridge never disables Secure Boot, lockdown or signature
enforcement. There is intentionally no user-facing “sign modules” switch until
the project has a complete private-key provisioning, enrollment and signature
verification workflow; a boolean without that workflow would not make a module
trusted. The current public kernel source still reports product Stage 7.
Production mode rejects it during **Verify kernel source**, before Podman image
preparation or either compilation. After the user explicitly enables developer
mode, that same source continues through the normal double build, cache
validation, and load path. Developer mode changes only the minimum accepted
product stage; it never rewrites Stage 7 as Stage 8.

## Ordinary-package Remove

This section applies to deb/rpm/Arch package managers, not a Decky plugin
button. Remove is available only when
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
