# Local kernel development

## Host requirements

The SteamOS host needs only:

* Podman;
* `jq`, `git`, `modinfo`, `sha256sum` and `zstd`;
* enough storage for the target builder image;
* root access only for an explicit load test.

Do not disable SteamOS read-only mode and do not install GCC, headers or DKMS
on the host. The current target's compiler and prepared headers live entirely
inside the pinned builder image.

## Build

Run from the repository root:

```sh
./scripts/kernel/build-local.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64
```

The first run downloads the fixed base image and Valve packages. Later source
iterations can skip the image build:

```sh
./scripts/kernel/build-local.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --no-image-build
```

`--no-image-build` succeeds only when both the reviewed target lock and all
files embedded in the builder image match. A change to the Containerfile,
package configuration or in-image build script requires one normal image build.

Artifacts appear below `artifacts/kernel/<target>/`. That directory is ignored
by Git. `manifest.json` records dirty source explicitly; a dirty artifact is
never releasable.

The compile container has no network and sees the repository read-only. It
copies only `kernel/` to a fixed disposable build path. This keeps Kbuild output
out of the source tree and makes debug paths reproducible.

## Offline verification

The build entry point runs verification automatically. It can be repeated:

```sh
./scripts/kernel/verify-artifact.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64
```

Verification checks all file hashes, zstd integrity, module name, version,
license and complete target `vermagic`. It does not load the module.

For a reproducibility check, build twice with separate output roots and compare
both `.ko` and `.ko.zst` byte for byte. Compile CI performs this on every
kernel-related change.

## Loading the Stage 1 controller

Only load an artifact when `uname -r` exactly equals the target release. The
guarded registration test is:

```sh
./scripts/kernel/test-load.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64
```

The script revalidates the artifact, rejects a different running kernel,
checks module loading policy, prompts through normal `sudo`, loads `udc-core`
only if it is missing, then loads the project module. It verifies the ABI, one
HCD, one UDC, one root bus, an unattached UDC and an empty root port before
unloading. It also checks that the module, platform devices, platform drivers,
UDC and root bus all disappear, and restores an initially unloaded `udc-core`.
An exit trap attempts cleanup if a post-load assertion fails.

Run repeated controller registration and every deterministic initialization
failure path with:

```sh
./scripts/kernel/test-load.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --cycles 1000 \
  --fault-injection
```

`init_fail_step` is a read-only, load-time test parameter. Each nonzero value
from 1 through the `ds5bridge_init_failpoints` module metadata forces exactly
one owned allocation or registration boundary to fail. A failure test passes
only when `insmod` fails and no project module, driver, device or UDC remains.
This deterministic mechanism is required because the production SteamOS
kernel does not enable `CONFIG_FAULT_INJECTION`.

Loading any out-of-tree development module taints the running kernel for
diagnostic purposes. An unsigned module also records a verification warning on
this system. Unloading does not clear those taint bits; a reboot does. This is
expected during development and is another reason qualification logs must
record whether a failure happened before or after a test module was loaded.

Stage 1 registers a virtual root hub and UDC but deliberately refuses gadget
pull-up, so no device can enumerate. It must not be configured in
`modules-load.d`, initramfs or a system service.

## Development loop after Stage 1

Every test begins and ends from a known disconnected state:

```text
build in pinned container
  -> offline artifact verification
  -> boot matching VM or select matching test host
  -> load module manually
  -> execute the current stage's test
  -> unbind and remove ConfigFS objects
  -> unload module
  -> inspect kernel log, lockdep, KASAN and leaked references
```

If `rmmod` reports busy, stop and diagnose the held reference. Do not force
unload. If the module wedges the USB core or a completion path, reboot the test
environment and preserve the previous boot's journal before retrying.

## Same environment in Actions

Set `CONTAINER_ENGINE=docker` to exercise the GitHub runner path locally if
Docker is installed. Podman and Docker consume the same Containerfile, target
lock and build entrypoint. The resulting module bytes, not the container engine
image ID, are the reproducibility criterion.

Compile CI does not load modules because its runner kernel does not match the
target. Load, enumeration and ISO tests belong to the exact-kernel QEMU or
dedicated SteamOS qualification job.

## When adding a target

Never copy an existing entry and change only the visible kernel version. A new
target requires:

1. verified Valve repository and headers package signatures;
2. headers archive SHA-256;
3. the build-directory name extracted from that archive as full release;
4. compiler version from the target kernel build metadata;
5. exact matching compiler and binutils packages;
6. a base image from a compatible Arch package-layout era;
7. a clean double build and matching-kernel load test.

If any input is unavailable, the correct runtime behavior is userspace
fallback, not a forced build with approximate headers.
