# SteamOS fast local-build contract

## Product scope

The current product supports SteamOS only. One Decky action must probe, fetch,
build, validate, publish the candidate and clean temporary state. It must not
enable SteamOS developer mode, unlock the root filesystem, install a host
compiler, or ask the user to run shell commands.

The module is still built locally: the final `.ko` files are compiled on the
user's machine for the exact running `uname -r`. CI only prepares a reusable
toolchain image that contains no target kernel module.

## Canonical path

```text
probe SteamOS, exact uname -r, Valve headers identity and rootless Podman
-> fetch an immutable source plan and source archive
-> reuse or download a content-addressed SteamOS builder OCI archive
-> podman load (never podman build on the user's machine)
-> fetch and verify the exact Valve headers package through the builder
-> compile twice offline
-> compare and validate ABI, ELF, dependencies, vermagic, hashes and Stage
-> atomically publish the new candidate
-> reset Podman storage and remove the task workspace
```

Updates prepare the replacement completely before stopping the working module.
Docker Hub, user-side Buildah image assembly, host `pacman -S`, DKMS, and host
toolchain installation are not product paths.

## Immutable inputs and cleanup

The large, slow-changing builder and the small, frequently changing source are
separate immutable Releases. A source plan binds the exact builder Release,
asset name, size, SHA-256, image reference and builder-context hash. The
builder contains no kernel headers, so it can be reused across SteamOS kernel
updates. Downloads are content-addressed; Podman storage, extracted headers and
compile outputs are per-job and are removed after success or failure.

“Remove module” removes DS5Bridge candidates, source/builder/header download
caches, build receipts and interrupted residue. It does not uninstall the Decky
plugin; Decky Loader remains the only plugin uninstall entry point.

## Observable stages

The daemon is the sole task authority and reports SteamOS probing, plan/source
download, builder download/cache, builder load, headers download, both compile
passes, validation, candidate publication and cleanup. Reloading the UI restores
the same job snapshot, elapsed time and bounded log. A failure remains visible
at the failing stage with an actionable reason.

## Reserved extension points

Other distributions currently return `local_build_steamos_only` and are not
advertised as available. Future support plugs into these existing boundaries:

- `platform::Provider` and `HostPlatform` for host detection;
- `HeadersSource` / `ResolvedHeadersInput` for exact headers acquisition;
- immutable builder selection by `provider + architecture` in the source plan;
- `BuildExecutor` for a common output manifest and validation contract.

A provider may be enabled only after real-host install, protected update,
failure cleanup, load, stop, remove and uninstall qualification. It may not
bypass ABI, ELF, vermagic, reproducibility or Stage gates.

### Code locations and integration contract

| Boundary | Current location | Required future work |
| --- | --- | --- |
| Host probing | `crates/ds5-kernel-manager/src/platform.rs`: `Provider`, `HostPlatform`, `HeadersSource` | Add read-only trusted host facts; never install packages from the probe |
| Headers resolution | `platform.rs::detect_headers` and `local_build.rs::ResolvedHeadersInput` | Produce an exact full-`uname -r` input whose identity can be rechecked |
| Builder publication and selection | `LocalBuildBuilderPlan.provider`, `resolve_target`, and kernel-repository `release/local-build-plan.schema.json` | Publish a separate immutable builder and strict provider-specific validation |
| Common execution and output | `BuildRequest`, `BuildExecutor`, and the candidate publication transaction in `local_build.rs` | Reuse download, double build, comparison, manifest and candidate gates |
| Product capability gate | local-build capability and `local_build_inputs` in `crates/ds5-control/src/lifecycle.rs` | Enable only after real-host qualification replaces `local_build_steamos_only` |

Schema 3 intentionally accepts only the current SteamOS x86_64 builder. A new
provider must add a provider-specific descriptor and schema evolution; it must
not weaken SteamOS URL, file-name or trust validation into arbitrary strings.
