# Kernel repository, build and release architecture

## Decision

The kernel backend lives in `kernel/` in the ds5bridge monorepo. It is an
independently buildable and releasable subtree, not a second Git repository.
This keeps the userspace/kernel ABI and the bridge implementation in one
atomic change while the privileged source still receives separate CI and
release gates. If the project later needs independent maintainers or release
permissions, the subtree can be split without redesigning the artifact format.

The backend is optional. No kernel module is a dependency of boot, the Decky
loader, Bluetooth input, or the existing userspace fallback.

## Repository layout

```text
kernel/
  Kbuild, Makefile             standalone external-module build
  src/, include/               GPL-only kernel source
  targets/*.json               reviewed, exact SteamOS build inputs
tools/kernel-builder/
  Containerfile               pinned compiler and headers image
  pacman.conf                  Valve repositories and signature policy
  build-module.sh              network-isolated canonical build
scripts/kernel/
  build-local.sh               local and CI entry point
  verify-artifact.sh           offline artifact validation
  test-load.sh                 explicit matching-host smoke test
  test-enumeration.sh          Stage 2 EP0 and lifecycle qualification
  test-hid.sh                  Stage 3 HID transport qualification
  test-iso-out.sh              Stage 4 ISO OUT transport qualification
  test-iso-in.sh               Stage 5 ISO IN transport qualification
  test-full-duplex.sh          Stage 6 composite transport qualification
docs/kernel/
  REPOSITORY_AND_RELEASES.md   this document
  MODULE_ARCHITECTURE.md       driver design and implementation gates
  LOCAL_DEVELOPMENT.md         local build and test procedure
  STAGE2_ENUMERATION.md        fixed EP0 enumeration contract
  STAGE3_HID.md                fixed interrupt HID contract
  STAGE4_ISO_OUT.md            fixed four-channel ISO OUT contract
  STAGE5_ISO_IN.md             fixed two-channel ISO IN contract
  STAGE6_FULL_DUPLEX.md        fixed audio plus HID bandwidth contract
.github/workflows/
  kernel-ci.yml                unprivileged compile/reproducibility CI
```

Discovery, qualification and release workflows are intentionally not enabled
until their corresponding gates exist. A workflow that can publish executable
kernel code must not be added merely as an empty scaffold.

## Four immutable identities

Do not collapse these versions into one number:

| Identity | Purpose | Change rule |
|---|---|---|
| module version | source release, exposed by `modinfo` | semantic change to the module |
| module control ABI | contract consumed by the loader | incompatible userspace/kernel contract |
| full kernel release | exact load target from `uname -r` | every Valve kernel build |
| target lock hash | compiler, headers, keyring and base-image inputs | any build-input change |

An artifact lookup is always by architecture plus the complete kernel release.
There is no "closest", prefix or force-load fallback.

## Reviewed target locks

`kernel/targets/*.json` is the source of truth. Each target records:

* exact kernel and headers package names and versions;
* the complete `uname -r` expected in `vermagic`;
* SHA-256 of the headers archive;
* exact GCC, binutils, make and pahole package versions;
* a platform-specific OCI base manifest digest;
* a pinned Holo keyring URL and SHA-256.

The current base is a historical Arch image from the same package-layout era
as Valve's GCC 15 toolchain. A current rolling Arch image cannot be used: its
GCC runtime is split into different packages and cannot be safely downgraded
to the SteamOS compiler. This is a verified build constraint, not cosmetic
pinning.

Valve repository databases and packages are signature-checked with the Holo
keyring. The bootstrapping keyring archive and target headers archive receive
an additional pinned SHA-256 check.

## Canonical build

Both CI and local development call `scripts/kernel/build-local.sh`. The script:

1. resolves one reviewed target from JSON;
2. builds or selects its target-specific builder image;
3. mounts the repository read-only and a fresh output directory writable;
4. disables networking for the compilation container;
5. builds at a fixed in-container path with fixed Kbuild identity values;
6. checks name, license, version and complete `vermagic`;
7. emits `.ko`, `.ko.zst`, `manifest.json` and `SHA256SUMS`;
8. verifies the emitted files again outside the build container.

The container runtime's kernel is irrelevant to compilation. The target build
tree under `/usr/lib/modules/<release>/build` is what selects the ABI. A
container cannot validate module loading; that requires a VM or host running
the exact target kernel.

Release builds must have `source.dirty=false`. Local dirty builds are permitted
and clearly marked in the manifest.

The builder image also carries a hash of `Containerfile`, `build-module.sh` and
`pacman.conf`. `--no-image-build` validates this builder-context hash in
addition to the target-lock hash. A source change to an embedded builder tool
therefore cannot silently reuse an old image; the same hash is recorded in and
verified against the artifact manifest.

## Action architecture

The workflows have separate trust and permission levels.

### 1. Discovery

A scheduled, read-only job checks every supported Valve stream, including
stable, beta and preview repositories. It verifies repository signatures,
lists new Neptune kernel/header pairs and downloads a new headers archive only
to derive its exact build directory and SHA-256.

Discovery does not edit the default branch and does not publish modules. It
opens an issue or pull request containing a proposed target-lock entry. A
maintainer reviews the branch, package flavor, compiler and full release before
merge. This prevents a compromised or malformed repository update from
becoming automatically loadable code.

The discovery job needs only `contents: read` and either `issues: write` or
`pull-requests: write`. It has no release or package permission.

### 2. Compile CI

`kernel-ci.yml` runs for changes to kernel source, target locks, builder tools
or the workflow. It has `contents: read` only and performs:

* JSON and shell validation;
* formatting and compilation of the Stage 6 HID timing helper;
* one clean build per reviewed target;
* an immediate second build in the same image;
* byte-for-byte comparison of `.ko` and `.ko.zst`;
* manifest, checksum, module metadata and `vermagic` validation;
* upload of an unsigned CI artifact.

Compilation success is not a qualification result and cannot create a GitHub
Release.

### 3. Kernel qualification

Qualification boots the exact Valve kernel and initramfs in QEMU or runs on a
dedicated SteamOS device. It must test, in order:

* repeated load/unload;
* controller registration and teardown;
* USB enumeration and descriptor hashes;
* HID feature-report round trips;
* isochronous playback, capture and full-duplex stress;
* forced userspace death, disconnect and request cancellation;
* suspend/resume where the target platform supports it.

Each kernel implementation stage defines the subset required at that stage in
`MODULE_ARCHITECTURE.md`. A target cannot become stable from compile CI alone.

Qualification has no release signing key. A self-hosted runner must be scoped
to this repository and may not execute unreviewed pull-request code with root
access.

### 4. Signed release

Release is a manually approved protected environment. It accepts only a clean
commit and qualification result for the same source revision, target lock hash
and artifact hash. It publishes:

```text
ds5bridge_vhci.ko.zst
manifest.json
manifest.json.minisig
SHA256SUMS
provenance.intoto.jsonl
```

The loader embeds the public verification key. The private key is available
only to the protected signing job, not compile or discovery CI. GitHub artifact
attestation is useful additional provenance but does not replace the small
offline signature the loader can verify before granting kernel execution.

Release channels are `candidate` and `stable`. A candidate is never selected
by a normal installation. Stable promotion changes signed metadata; it does
not rebuild the `.ko`.

## Builder retention

Valve repositories are rolling and may remove historical packages. When a new
target is accepted, CI must preserve its target-specific builder OCI image in
GHCR under an immutable digest and record that digest in release provenance.
The tag is a convenience only. Local reproduction pulls the recorded digest,
not `latest`.

Original package names, versions, signatures and hashes remain in the target
lock even after the repository rotates. Repository retention policy must exempt
builder images referenced by a supported stable module.

## Runtime update state machine

Boot never waits for the network or a compiler. A privileged module manager and
an unprivileged UI have different responsibilities.

```text
bridge requested
  -> read architecture and complete uname -r
  -> reject a quarantined artifact for this exact kernel
  -> validate a cached signed manifest and hashes
  -> validate module name, ABI and vermagic
  -> load and run the stage-appropriate health check
       success: start the USB backend
       failure: teardown, quarantine hash, use userspace fallback
  -> check for updates later in the background
```

The cache lives outside the immutable OS:

```text
/var/lib/ds5bridge/kernel/
  cache/<kernel-release>/<artifact-hash>/...
  state/last-known-good.json
  state/pending-attempt.json
  state/quarantine.json
```

Before `finit_module`, the manager persists a pending attempt containing boot
ID, full kernel release and artifact hash. It clears the record only after the
module and USB backend pass health checks. If the next boot finds an uncleared
attempt, that exact artifact is quarantined and is not retried automatically.
This limits a load-time kernel crash to one attempted boot instead of a loop.

An old module merely present on disk has no effect. A mismatched module is not
attempted. The manager never uses force-vermagic, never inserts from an
unverified download and never writes `/usr/lib/modules`.

## SteamOS update behavior

The running old kernel keeps its already-loaded module until reboot. A SteamOS
update installs a new kernel but does not cause an in-place module swap. On the
next boot the full release changes, so the old artifact is ignored and the
bridge starts in fallback mode unless an exact stable artifact is cached.

Downloading a prebuilt module is preferred. Local compilation is an explicit
user action and runs in the same pinned container. It must never install a host
compiler, headers or DKMS into SteamOS. DKMS may later be packaged for normal
mutable Linux distributions, but it is not the SteamOS product path.

## Release gates that remain closed

No automatic discovery, qualification, signing or boot-time loading is enabled
at the lifecycle-skeleton stage. Those gates open only when the corresponding
implementation and tests exist. This is a safety property of the repository,
not unfinished release automation to work around.
