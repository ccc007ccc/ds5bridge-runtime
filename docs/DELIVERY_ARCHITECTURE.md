# Installation, update and kernel lifecycle architecture

## Status and scope

This is the authoritative delivery plan for DS5Bridge. It covers a fresh
installation, kernel updates, module acquisition and loading, both front ends,
recovery and uninstall. The controller and audio data paths are documented
elsewhere.

The product is **not yet installable end to end**. Exact-target metadata,
crash-loop state, host/runtime inspection, lifecycle jobs, privileged module
transactions, verified artifact acquisition/preparation/cache, exact prebuilt
install orchestration, the shared UI, the manifest-verified SteamOS Decky
bootstrap and protected production signing now exist. The embedded production
key verifies the immutable schema-2 stable index published as
`kernel-stable-index-0001`. That bootstrap index intentionally has no artifacts:
the current Stage 7 kernel bundle remains below the Stage 8 product contract and
is not installable. Protected local-build orchestration and schema-aware purge
now exist. Byte-identical deb/rpm/Arch userspace packages, their lifecycle
scripts and CI artifact verification also exist, but they have only package-level
evidence; fresh-host SteamOS acceptance and real non-SteamOS qualification still
remain. The progress table at the end of this document is part of the
architecture: an item is not treated as implemented until its acceptance test
passes.

SteamOS is the first supported platform. The core must remain
distribution-neutral so other Linux providers can be added without weakening
the SteamOS checks or duplicating security decisions in a front end.

## Non-negotiable properties

1. Neither a missing module nor DS5Bridge failure may prevent Linux from
   booting. Modules are never added to an initramfs and are not loaded through
   an unconditional `modules-load.d` entry.
2. A module is accepted only for the complete running `uname -r`, architecture,
   DS5Bridge ABI, descriptor contract and expected dependency set. Prefix,
   nearest-version and `--force` fallbacks do not exist.
3. Remote bytes are trusted through an embedded release key and signed
   metadata, not through a URL or TLS alone. Unknown keys, schemas and fields
   fail closed.
4. A local build is never started automatically. The UI explains why no
   prebuilt bundle exists and requires an explicit user action.
5. Front ends never construct a shell command, choose an arbitrary URL, provide
   a root filesystem path or call `insmod` directly.
6. Updating the UI, userspace service and kernel bundle are separate operations.
   Decky and Linux packages never carry a matrix of `.ko` files.
7. Loading or replacing a bundle is refused while a project USB/audio session
   is active. Foreign ConfigFS, USB, ALSA and module objects are not adopted or
   removed.
8. Automatic recovery is bounded. A candidate left pending across a reboot is
   quarantined by its signed manifest hash rather than retried at every boot.

## Repository and release boundary

`ds5bridge` publishes the userspace daemon, lifecycle manager, shared UI, Decky
package and normal Linux packages. It embeds the public verification key and
owns the consumer contract.

`ds5bridge-kernel` publishes source, exact target locks, reproducible build
containers, qualification tools and signed per-kernel bundles. It never ships a
Decky plugin or distribution package.

Both repositories use immutable source revisions. The main repository accepts
a kernel bundle only through the versioned consumer contract. A new kernel ABI
or descriptor revision therefore requires coordinated, reviewable changes; a
release workflow cannot silently expand compatibility.

## Process and trust boundaries

```text
Decky panel (unprivileged JS)       desktop UI (session user)
        |                                      |
        v                                      |
Decky root plugin backend                      |
  byte relay; fixed bootstrap only             |
        |                                      |
        +------------------+-------------------+
                           | newline JSON, fixed methods and typed values
                           v
  /run/ds5bridge/control.sock
  ds5bridged (always-available privileged service)
       |             |                    |
       |             |                    +-- read-only platform providers
       |             +-- verified cache and atomic lifecycle state
       +-- constrained load/build jobs and controller/audio runtime
                              |
                       OCI build worker
                rootless, pinned, network disabled
```

The daemon publishes its socket before probing a controller or accessing a
project module. Its lifecycle component therefore remains usable when the
module is absent or incompatible, so the UI still has a trusted status endpoint
and an Install or Build action. Controller/audio startup is a later internal
state, not a prerequisite for the service.

The daemon already requires root for the controller claim and ConfigFS. A
second root manager would add another service and API without reducing the
privileged computing base. Lifecycle code remains an internal Rust component
with a deliberately smaller API than a general package manager:

- requests contain enums, booleans and opaque job IDs only;
- release repository, asset names, cache roots, module names, dependency
  allowlists and build recipes come from installed signed/embedded data;
- each mutating request is authorized for the active local seat;
- only one lifecycle job runs at a time;
- progress and the final result are shared by all clients and retained across
  UI reconnects for the lifetime of the service; pending/load ownership and
  crash recovery are durable across service or machine restart;
- logs redact credentials and never include controller microphone data.

After installation, Decky's Python backend and Tauri's Rust shell remain byte
transports to the one socket. The Decky backend is a root child process because
its manifest carries Decky's `root` flag; the desktop shell remains the session
user. Neither transport parses product protocol. Before the service exists, the
Decky backend may expose only the fixed bundled bootstrap verbs described
below. Product settings and lifecycle actions still come from the one daemon
protocol, which keeps Decky and desktop behavior identical.

## Distribution provider model

Security, state transitions, manifest verification, cache layout and UI status
are generic Linux core code. A provider supplies facts and a build/install plan;
it cannot relax validation.

Every provider reports:

- normalized architecture and complete running kernel release;
- distribution ID/version from `/etc/os-release`;
- boot ID, kernel lockdown and Secure Boot/module-signature state;
- available init adapter and package channel;
- exact headers source, checksum and compiler/toolchain constraints;
- available rootless OCI engine and whether a local build is possible.

Initial providers are:

| Provider | Prebuilt bundles | Local build | Service integration | Status |
| --- | --- | --- | --- | --- |
| SteamOS/Neptune | exact reviewed target matrix | pinned Valve headers in the canonical container | systemd, writable `/etc` and `/var` only | first target |
| Arch-family | exact published target when qualified | installed exact headers or a locked package archive | verified package fixture; runtime unqualified | package-level only |
| Debian/Ubuntu | exact published target when qualified | exact `/lib/modules/<release>/build` headers, validated result | verified deb fixture; runtime unqualified | package-level only |
| Fedora-family | exact published target when qualified | exact kernel-devel tree, validated result | verified rpm fixture; runtime unqualified | package-level only |
| Generic Linux | none by assumption | only when an adapter proves exact headers and a supported toolchain | explicit init adapter | planned |

Unsupported providers return a reason and required facts; they never claim that
an approximate build is compatible. Supporting non-systemd systems requires a
real init adapter, but does not require changes to module verification or UI.

## Platform and compatibility states

The daemon exposes one versioned product-status document even when no
controller is connected:

```text
manager unavailable
  -> probing
     -> unsupported platform
     -> blocked by kernel lockdown / signing policy
     -> compatible bundle loaded and healthy
     -> verified compatible bundle cached, not loaded
     -> exact prebuilt bundle available
     -> no prebuilt bundle, local build available
     -> no compatible acquisition path
     -> installing / building / loading / health checking
     -> failed or quarantined
```

Status includes the running target, provider, installed/cache version, signed
index checkpoint, module load state, load policy, job progress, actionable
reason code and whether each UI action is currently allowed. Human text is
localized in the shared UI; daemon reason codes remain stable English tokens.

The UI does not infer installation state from the runtime socket. The runtime
socket can be absent because modules are missing, because no controller exists,
or because the bridge is intentionally stopped; those are different states.

## Acquisition and verification

On an explicit lifecycle refresh, the component reprobes the host and may fetch
the signed stable index with strict timeouts, response-size limits and a bounded
redirect policy. A build with an empty embedded key list still performs no
release networking. The production build now embeds `release-2026-07`, so it
can verify the published empty stable index and report that no exact installable
artifact exists. Fetching verified metadata may later be scheduled
automatically; installing or locally building is always an explicit action.

The acquisition library constructs URLs only from the embedded `owner/repo`
and signed safe asset names. It disables automatic redirects, compression and
environment proxies. Every redirect is resolved and checked before connecting;
production permits HTTPS on the default port only, with an exact allowlist for
GitHub and its release-asset hosts, and at most four hops. Global per-asset
deadlines include DNS, TLS, redirects and body reads. Index, manifest and
signature bodies have independent limits. Module bodies stream into new
mode-`0600` files while checking advertised length, actual length and SHA-256;
timeout, truncation, growth, hash failure or failure of either module removes
the whole attempted pair. Public fetch APIs return a signature-verified index
or contract-validated bundle rather than unverified metadata bytes.

For a prebuilt bundle the manager performs, in order:

1. read normalized architecture and complete running kernel release;
2. verify the stable-index Minisign signature with an embedded non-empty key;
3. reject rollback/equivocation against the durable accepted checkpoint;
4. select exactly one non-revoked architecture/release entry;
5. fetch the named manifest and signature from the embedded repository;
6. bind the signed index hash to the signed manifest;
7. validate bundle stage, descriptor revision, modules, ABIs, dependencies and
   complete vermagic;
8. stream compressed artifacts into a private staging directory while checking
   declared size and SHA-256;
9. decompress with hard output limits and verify the uncompressed size/hash;
10. inspect each module independently before either is loadable;
11. atomically publish the complete pair into a content-addressed cache;
12. recheck the accepted index and persist only that exact cache entry as the
    selected candidate.

Downloads and staging files are never executable and never accepted through a
partial cache entry. Cache directories are root-owned, non-symlink, mode 0700;
state files are mode 0600. Asset fields are safe single names, not URLs. Cache
publication uses a private `.incoming-*` directory, fsync, then
`RENAME_NOREPLACE` into the manifest SHA-256 name. An existing address is never
replaced. Its strict receipt and every uncompressed module are independently
revalidated against the current target and embedded consumer contract after a
manager restart; missing, extra, linked or changed entries fail closed.

A freshly accepted revocation prevents a matching selected or last-known-good
manifest from every new load. An already loaded bundle is reported through the
release status but is not ripped out from under an active game. Automatic safe
replacement and any future critical-revocation confirmation flow remain
separate acceptance work.

## Explicit local build

When no exact signed artifact exists, the UI may show **Build for this kernel**
only when the running provider, signature policy, desktop build user and
rootless container engine satisfy the canonical path. The confirmation binds
the action to the exact running kernel; the manager then downloads and verifies
the signed source/target plan before any builder image is acquired.

The lifecycle component then:

1. fetches a signed source/target lock and checks all declared archives;
2. builds or pulls the pinned builder image in an acquisition phase;
3. runs compilation rootless with source and headers read-only, a dedicated
   output directory, no host devices and `--network=none`;
4. performs two builds when practical and compares release artifacts;
5. applies the same ABI, dependency, vermagic, metadata and content checks as a
   downloaded bundle;
6. records `explicit-local-build` provenance and asks before first load.

A provider may use installed exact headers as a read-only input, but the output
still has to pass the full consumer contract. Host compiler installation and
DKMS are not the SteamOS fallback. A distribution package may add a DKMS
adapter later, but it is not part of the generic trust path.

Secure Boot and lockdown are checked before offering a load. If the kernel
requires a trusted module signature, an unsigned build is not presented as
usable. Key enrollment/signing support must be a separate provider with an
explicit user flow; DS5Bridge never disables Secure Boot or lockdown.

## Loading, health and rollback

Kernel loading is post-boot and non-critical. The daemon loads only the exact
verified pair from its private cache, using allowlisted dependencies and
`finit_module`; it does not copy modules into the running distribution's module
tree. Before loading, it proves that conflicting project modules and runtime
objects are absent or owned by the current healthy session.

The Linux adapter discovers `modprobe` only at a fixed system path and accepts
it only as a root-owned executable not writable by group/other. It clears the
environment, passes only contract dependency names with `--ignore-install`,
uses no force option and kills a dependency command after a bounded timeout.
Each project `.ko` is opened with `O_NOFOLLOW`; owner, mode, link count, exact
size and signed hash are checked on the same descriptor passed to
`finit_module(flags=0)`. Removal uses only non-blocking `delete_module` and
never the force-unload flag.

The native readiness probe then waits at most two seconds for udev/sysfs
settling. Every loaded project module must expose the exact ABI and module
version from the already validated bundle. The project UDC and UAC misc class
must resolve to directories, and `/dev/ds5bridge-uac-state` must be a real
character device whose major/minor matches the kernel's misc-class `dev`
attribute. The status API and the transaction health callback use this same
probe model. This phase deliberately does not require a controller: per-session
HID/audio health remains the supervisor's responsibility after a controller is
attached.

Immutable cache bytes are revalidated when the service starts, on an explicit
refresh and after a lifecycle transaction changes ownership. The daemon retains
only that verified manifest snapshot; its frequent controller-attach check reads
the small ABI/version attributes and device identities, never rehashing or
reparsing `.ko` files in the input path.

Candidate resolution is policy-isolated. Startup asks only for the exact
last-known-good content address. A manual or controller-event load asks only for
the exact explicitly selected address. Both paths bind the complete target and
manifest hash; selection additionally binds whether the cache came from a
signed release or an explicit local build. A resolver never lists the cache,
chooses by modification time or silently substitutes the other record.
Because hashing can take time, a recorded-load job checks the state twice: it
opens and verifies the content address first, then reauthorizes the exact source
under the transaction-wide state lock immediately before pending state and any
kernel operation. Selection changes therefore invalidate stale UI requests
rather than racing them. The same locked boundary persists prior-boot recovery
before deciding whether a candidate is still eligible.

The durable attempt sequence is:

```text
verified candidate
  -> persist pending {boot_id, release, manifest hash}
  -> load in contract order
  -> check module ABI parameters and project device nodes
  -> qualify the module backend before allowing a controller session
     -> success: atomically mark last-known-good and current-boot ownership
     -> failure: stop owned runtime and unload owned modules
        -> cleanup success: quarantine hash
        -> cleanup failure: retain pending ownership and report restart required
```

If a pending attempt is found under a different boot ID, that exact candidate
is quarantined as a possible crash source. The known-good bundle is not blindly
loaded if it targets another running kernel or has since been revoked.
Current-boot loaded ownership is persisted separately from historical
last-known-good state. A daemon restart in the same boot may recover only that
exact owned bundle. The read-only recovery path matches the complete kernel and
boot IDs, then revalidates the immutable cache entry named by that ownership
record; matching module names or ABI values in sysfs are never sufficient for
adoption. On a later boot the stale loaded marker is cleared because the kernel
can no longer contain those module instances, while last-known-good remains
eligible for the normal target and revocation checks.

Unloading is allowed only after the bridge has quiesced all HID and isochronous
audio activity, removed its native USB device and passed ownership checks. A
busy or foreign reference yields `restart required`/`busy`, never a forced
unload.

## Loading policies

The setting describes when the **module bundle** is loaded; the daemon's control
service remains available so status and recovery always work.

- `startup` (default): a post-boot system service loads an already cached,
  verified, exact known-good bundle and performs health checks. The boot path
  never downloads or builds and the service is not required for boot success.
- `controller`: the daemon waits for a supported Bluetooth DualSense event, then
  tries the exact selected candidate once for that controller connection and
  candidate hash, then starts the bridge. A failure never becomes a polling
  retry loop; reconnect, candidate change or an explicit UI action is required.
  This saves the loaded module footprint but adds module initialization and USB
  enumeration delay to the first connection.
- `manual`: only an explicit UI action loads the bundle. This is intended for
  development and recovery. It does not disable normal bridge auto-attach after
  an exact manager-owned bundle has been loaded; the bridge switch and module
  load policy are independent controls.

Changing away from `startup` does not tear down an active game session. It is
applied at the next safe stop. The UI reports `applies when idle` when needed.

## Packaging and bootstrap

Normal Linux packages install userspace binaries, udev/WirePlumber rules, the
daemon service and desktop UI. Installation authorization remains the package
manager's responsibility; lifecycle requests after installation still use the
daemon's active-seat authorization contract. The deb, RPM and Arch formats are
built from one exact x86_64 payload, declare a glibc 2.39 baseline and reject
source ELFs requiring a newer symbol version. Their first-install scripts reload
systemd metadata and enable the daemon for a later boot, while upgrades preserve
an administrator-disabled service. They do not start or restart a service,
restart Bluetooth, or load/unload a module. Final package-manager removal stops
and disables only `ds5bridge.service`, removes package-owned integration and
retains `/var/lib/ds5bridge` by default.

Debian's native purge transition embeds and invokes the canonical schema-aware
helper from `postrm purge`. RPM and Arch require an explicit root-owned
mode-`0600` `/var/lib/ds5bridge/.purge-request` marker before final removal;
the request takes the shared bootstrap lock and validates retained state before
creating the marker. Their final-removal scripts embed the identical helper and
invoke it only when that marker exists. The helper still refuses fixed
integration, an accepting daemon, project modules/runtime, unknown schemas,
extra paths, links, special files and unsafe ownership or modes before any
retained-state deletion begins.
CI parses all three real package formats, validates exact payload metadata,
dependencies, scripts, checksums and index fields, proves their payload bytes
are identical, requires reproducible package bytes for fixed inputs and rejects
`.ko` files. This is package-level logic evidence, not cross-distribution
runtime qualification.

The Decky zip contains the same architecture-specific userspace binaries and
shared UI, never kernel modules. On SteamOS, its first-run Install button uses a
fixed, bundled bootstrap operation to place versioned userspace files under a
writable DS5Bridge-owned directory and install the post-boot daemon service. The
bootstrap accepts no URL/path arguments and verifies its packaged file manifest.
These fixed bootstrap verbs are the only privileged Decky operations available
independently of the daemon control protocol.

The schema-1 payload is an exact allowlist: `ds5bridged`, the BlueZ preload
hook, the daemon unit, the Bluetooth drop-in and the project WirePlumber rule.
The bootstrap binds their paths, sizes, SHA-256 values, modes, architecture and
release ID; rejects links, hard-linked packaged files, extra content, unsafe
owners/modes and a direct `LD_PRELOAD` assignment in another safe Bluetooth
drop-in; and copies through a private staging directory before publishing one
immutable release. Existing system targets must either be absent or carry the
exact DS5Bridge ownership marker.

Decky Loader normalizes an installed plugin tree recursively to mode `0755`.
The bootstrap therefore requires that exact Loader-side mode for every
packaged payload file, while the manifest's per-file mode is the destination
contract. Copying into the immutable version directory uses `O_EXCL`, then
explicitly restores and verifies `0755` for the daemon and `0644` for the hook,
manifest and fixed system assets. Package-tree normalization can therefore not
silently make the installed system files executable.

The Decky privilege model is pinned to audited Loader behavior, not inferred
from desktop Linux. As of Decky Loader commit
`3e4302e2e58f39d6289d95a64edbb931f3831668`, `plugin_loader.service` runs as
root at `multi-user.target`; a plugin child explicitly drops to the host user
unless `plugin.json` contains the `root` flag. DS5Bridge declares that flag and
Decky API version 1, and packaging tests reject losing either requirement.
Decky owns root-plugin files as root, but the plugin backend is still a Loader
child: Loader restart, update, disable or uninstall can terminate it. It is
therefore never the daemon or module-autoload owner.

The SteamOS bootstrap installs root-owned, versioned binaries below
`/var/lib/ds5bridge/versions/`, atomically points
`/var/lib/ds5bridge/current` at the selected release, installs stable unit and
Bluetooth drop-in files under `/etc/systemd/system/`, and installs the audio
rule under `/etc/xdg/wireplumber/wireplumber.conf.d/`. It never makes systemd
execute a deck-writable plugin or `homebrew/services` path. A fixed
`multi-user.target.wants` link enables the service, but bootstrap runs only
`systemctl daemon-reload`: it does not start/restart the daemon or Bluetooth and
does not load a kernel module. The two-step UI therefore reports that reboot or
the separate explicit activation action is required. Activation revalidates the
package, installed immutable release, stable files, enablement and competing
Bluetooth preload state under the same bootstrap lock, then runs only the fixed
`systemctl restart bluetooth.service ds5bridge.service` transaction and waits
for the control socket. Its second confirmation states that every Bluetooth
device will disconnect and that the daemon may load only the exact
manager-owned kernel bundle allowed by the saved startup policy. A different
userspace release is not selected while the daemon socket is live, avoiding a
new daemon/old Bluetooth-hook mixture if one process restarts before activation.

The shared System page also exposes a separately confirmed fixed Remove verb.
The backend reports its capability rather than letting the panel infer safety:
removal is disabled while either project module, the project UDC/UAC device,
native gadget/host object or internal-audio runtime rule remains. It deliberately
ignores the reserved read-only `ds5bridge_probe` module. After revalidating the
package, current immutable release, stable files and enablement under the same
bootstrap lock, Remove stops `ds5bridge.service`, proves the control socket is
no longer accepting and project runtime is gone, safely clears only a stale
control socket/empty runtime directory, removes the exact managed unit,
Bluetooth drop-in, wants link and WirePlumber rule, reloads systemd, then
restarts only `bluetooth.service` so BlueZ unloads the hook. Every connected
Bluetooth device therefore disconnects, as stated by the second confirmation.

Removal is transactional. If stable publication removal, systemd reload or the
Bluetooth restart fails, the exact former files and link are restored without
overwriting concurrent foreign changes, systemd is reloaded again, Bluetooth is
restarted if it had already been touched, and a previously accepting daemon is
started again. The immutable versions, `current` link, settings, manager state
and verified kernel cache below `/var/lib/ds5bridge` are retained. Schema-aware
Purge is a separate fixed backend verb and separate UI confirmation. It is
available only after all fixed system integration is absent, the daemon is not
accepting connections and every project runtime object is gone. Before deleting
anything, its shared Python helper validates the complete retained tree:
schema-1 immutable userspace releases and `current` link, settings version 1,
lifecycle schema 1, kernel-manager state schema 5, cache receipt schema 1,
bounded download staging and receipt-bearing local-build workspaces. Missing or
unknown fields/schemas, extra paths, symbolic or hard links, special files and
unexpected owners or modes block the whole plan. Execution unlinks validated
files and removes validated directories individually; neither the state root
nor a recognized root-owned subtree is passed to an unconditional recursive
delete.

A failed rootless local build can retain provider-owned Podman storage. Each
new workspace records schema 1 plus the exact build uid/gid in a root-owned
mode-`0600` receipt before the build starts. Purge treats only the fixed
`oci-user` child as opaque and invokes the same trusted `setpriv` plus
`rm --recursive --force --one-file-system -- <exact-path>` boundary used by the
builder, as that recorded user with supplementary groups cleared. Root never
recursively deletes this user-owned tree. Purge does not call systemd, restart
Bluetooth, or load/unload a module.

The service keeps a private `UMask=0077`, while systemd creates and preserves
`/run/ds5bridge` explicitly as root-owned mode `0755`. The active desktop uid
can therefore traverse to its mode-`0600` control socket, but cannot create or
replace runtime objects; preserving the directory also avoids systemd hiding a
failed ownership-aware teardown by recursively deleting its evidence.

Publishing the stable files, `current` link or systemd reload is one rollback
boundary. A failure restores the former current release, files and enablement,
then reloads the restored unit state. A fully verified but inactive new version
may remain below `versions/`; it cannot execute without the restored `current`
link. The always-available service is not required for boot success and applies
the selected module policy internally after activation: startup by default,
controller event or manual. Opening the Decky panel does not start or load
anything by itself.

Decky uses the same backend uninstall callback while replacing a plugin during
an update and while actually removing it. That callback therefore closes only
the socket relay and never removes the independent system service; on a
graceful Loader update it first lets an in-flight fixed bootstrap publication
finish. System removal and schema-aware Purge are separate explicitly confirmed
bootstrap actions. A routine Decky update therefore cannot tear down an active
game session or delete retained state.

An AppImage cannot silently install a root service. Its Install button invokes
the packaged bootstrap through the platform authorization adapter and shows the
exact changes before authorization. Distribution packages remain preferred.

Userspace updates follow their package channel: Decky updates the plugin;
deb/rpm/Arch packages use their package manager. The UI may check and report an
available userspace release but does not replace privileged executables itself.
Kernel metadata refresh and kernel-bundle installation remain daemon lifecycle
jobs.

## GitHub workflow architecture

The kernel repository has four separate workflows:

1. **Discovery** runs on a schedule and manually. Provider scripts identify new
   exact kernels and produce or update a reviewable target-lock pull request.
   Discovery never publishes a module.
2. **Build** validates every reviewed lock, builds twice in the canonical
   container with the compile phase offline, compares outputs and uploads
   unsigned short-lived CI artifacts.
3. **Qualification** boots the exact target kernel and exercises load/unload,
   HID, control, full-duplex audio and failure cleanup. Stable eligibility is a
   recorded result tied to source revision and artifact hashes.
4. **Release** is manual/tagged and protected. It rebuilds from the clean tag,
   requires build and qualification gates, signs manifests and a new stable
   index with the protected key, then publishes immutable release assets. Pull
   request artifacts are never promoted by a signing job.

The main repository CI tests Rust and both shared front ends on every change. It
also builds the Tauri executable, constructs deb/RPM/Arch artifacts, verifies
their common contract and uploads them with `packages.json` and `SHA256SUMS`.
Its tag-only release workflow independently repeats those gates from clean
source, checks every shipped version against the canonical tag, rebuilds the
Decky and distribution packages, compares two ordinary-package builds, emits a
release-wide checksum file and GitHub build provenance, then publishes a
Preview Release. Kernel objects are rejected from every main-repository source,
package and release asset.

Actions are pinned by commit SHA and have minimum permissions. Signing secrets
exist only in a protected release environment; fork/PR workflows cannot read
them. Scheduled discovery gets read-only contents plus the narrow permission
needed to open its target-lock PR.

## UI contract

Decky and desktop render the same shared components and translations. The
lifecycle area is grouped separately from controller and audio tuning:

- **System**: provider, running kernel, manager/userspace version and update
  status;
- **Kernel module**: installed/loaded/health state, signed source, Install,
  Build locally, Retry and Remove actions as allowed by status;
- **Startup**: `startup`, `controller` and `manual` segmented choice;
- **Job details**: deterministic phases, progress, cancellation when safe and a
  persistent failure reason;
- **Advanced diagnostics**: Secure Boot/lockdown, cache/manifest identifiers,
  container/header readiness and exportable redacted logs.

Destructive or expensive actions require confirmation. Buttons are disabled
from manager-provided capabilities, not optimistic front-end guesses. Chinese
and English must have identical keys and controls; layout tests cover both.

## Acceptance gates

A fresh-install release is complete only when all of these pass:

1. On supported SteamOS with an exact prebuilt, installing either Decky or the
   normal package reaches a healthy native USB device without a terminal.
2. With no prebuilt, both front ends explain the mismatch and offer the same
   explicit local build; cancelling makes no persistent system change.
3. After a SteamOS kernel update, an old module is never loaded. A newly
   available exact module is fetched/installed and a failed candidate is
   quarantined without affecting boot.
4. Offline boot with a valid known-good cache works; offline boot without one
   remains healthy and reports what is missing.
5. A corrupt download, bad signature, rollback index, wrong vermagic, Secure
   Boot rejection, failed health check and simulated crash each fail closed.
6. Start, controller-event and manual policies behave as documented across
   reboot and controller reconnect.
7. Decky and desktop expose the same actions and Chinese/English content.
8. The explicit DS5Bridge system Remove action is available only after project
   USB/audio/module runtime is empty, then removes only the verified system
   integration and stale control socket; purge additionally removes cache/state.
   A Decky panel update/removal never impersonates either action, and no foreign
   object moves.
9. At least one non-SteamOS provider passes the same manager contract before
   generic Linux support is advertised as stable.

## Correction progress

Status values are `done`, `partial`, `in progress`, `not started` and `blocked`.
They describe tested code in the repositories, not intent.

| ID | Deliverable | Status | Evidence / next condition |
| --- | --- | --- | --- |
| D01 | Separate main/kernel repository boundary | done | CI rejects kernel objects in main; pinned kernel builder exists |
| D02 | Authoritative delivery and threat-model document | done | this document |
| D03 | Exact target/ABI/manifest/index validation | done | `ds5-kernel-manager` unit tests |
| D04 | Atomic selection/pending/LKG/quarantine/index/ownership state | done | schema-5 locked state, exact-candidate and boot-recovery tests |
| D05 | Non-empty production signing key | done | offline `release-2026-07` key, embedded public key, signed production vector and protected rotation/compromise procedure |
| D06 | Generic platform and provider probe | done | typed read-only probe plus SteamOS/Debian/Fedora/generic fixture tests |
| D07 | Always-available lifecycle service and protocol | done | protocol-11 socket/status/release/candidate/job/ownership/policy tests run without project modules or a controller |
| D08 | Bounded signed metadata/artifact fetch | done | fixed-origin HTTPS plus end-to-end checkpoint/manifest/private-staging/cache/final-selection orchestration; rollback, interruption, tampering and hostile HTTP tests pass |
| D09 | Safe decompression and independent module inspection | done | bounded zstd, dual-hash, ELF `.modinfo`, immutable atomic cache and restart revalidation tests pass |
| D10 | Privileged load, health, unload and rollback | partial | serialized daemon jobs now call the locked same-fd Linux transactions, exact native-readiness probe and non-forced rollback/unload; exact-kernel hardware acceptance and cross-restart job history pending |
| D11 | Startup/controller/manual policy | partial | startup uses only LKG once, controller uses the selected hash once per connection, manual never auto-loads, every attach requires current-boot ownership, and accepted revocations block matching new loads; reboot/reconnect acceptance pending |
| D12 | Explicit canonical local-build job | done | protected signed source/plan release, exact SteamOS target selection, bounded safe extraction, rootless Podman acquisition plus offline dual build, reproducibility comparison and normal Stage/ABI/vermagic/cache validation tests; the currently published Stage 7 source is deliberately rejected by the Stage 8 consumer |
| D13 | Shared lifecycle UI in Chinese and English | partial | both shells show signed-release/index state, candidate provenance and retained jobs from one protocol-11 component tree; local build and shared Chinese/English two-step first-run actions are wired, while final viewport acceptance remains pending |
| D14 | SteamOS Decky bootstrap/install/uninstall | partial | exact manifest/owner/link checks, Loader-normalized package modes plus exact installed modes, versioned atomic install, stable publication/rollback, separately confirmed fixed activation, transactional Remove and schema-aware Purge with rootless-workspace UID receipts pass backend/UI/ZIP tests; fresh SteamOS acceptance remains |
| D15 | Ordinary Linux packages and authorization | partial | reproducible x86_64 deb/rpm/Arch packages with byte-identical payloads, first-install/upgrade/remove and schema-aware purge scripts, dependency fixtures, checksums/index and `.ko` rejection pass package-level tests; clean distribution installs/removes and authorization UX remain unqualified |
| D16 | Scheduled target discovery | not started | reviewable target-lock PR, no auto-publish |
| D17 | Protected signed kernel release/index | done | separate protected sign/publish environments, qualification-gated candidate path and immutable signed `kernel-stable-index-0001` bootstrap release |
| D18 | Main userspace/package releases | done | clean semver tags rebuild/test Decky and deb/RPM/Arch assets, reject `.ko`, attest every asset and publish release-wide checksums as a GitHub Preview Release |
| D19 | Secure Boot/lockdown behavior | partial | typed detection and blocked status exist; signed-load and fail-closed acceptance pending |
| D20 | Cross-distribution provider contract | partial | shared probe/provider classification plus explicit Debian/Fedora/Arch package and dependency fixtures pass logic tests; build adapters and a second runtime-qualified provider remain pending |

Implementation proceeds by these IDs. A commit that changes a status must add
or update the corresponding automated evidence; otherwise the status stays
unchanged.
