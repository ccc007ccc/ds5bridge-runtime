# Local kernel development

## Host requirements

The SteamOS host needs only:

* Podman;
* the `dev` distrobox for Rust userspace helper builds;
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

## Testing the controller lifecycle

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

`test-load.sh` never binds a gadget. It verifies both the disconnected
lifecycle and the default-closed `connect_ready` gate. Development artifacts
must not be configured in `modules-load.d`, initramfs or a system service.

## Testing Stage 2 enumeration

The exact fixture, descriptors and usbmon contract are defined in
`STAGE2_ENUMERATION.md`. A single-cycle smoke test is:

```sh
./scripts/kernel/test-enumeration.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64
```

The Stage 2 acceptance run uses 100 connection cycles and can retain the trace
at an explicit path:

```sh
./scripts/kernel/test-enumeration.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --cycles 100 \
  --trace-output /tmp/ds5bridge-stage2-usbmon.log
```

ConfigFS and debugfs must already be mounted. The script loads only missing
modules, creates only `ds5bridge_stage2_test`, and restores modules it loaded.
It refuses a pre-existing fixture rather than assuming ownership. Other
gadgets, including `ds5bridge_probe`, are not bound, edited or removed.

The fixture's `1d6b:0104` identity is intentional. Do not substitute
`054c:0ce6`: this test does not supply valid per-controller DualSense feature
data. UAC1 is excluded because audio is outside the Stage 2 contract.

## Testing Stage 3 HID

Build the userspace HID helper inside the development distrobox, not on the
SteamOS host:

```sh
distrobox enter dev -- bash -lc \
  'cd /home/deck/Code/Steam/ds5bridge && \
   cargo build -p ds5-gadget-hid --bin stage3-hid-test'
```

Then run a short exact-kernel smoke test:

```sh
./scripts/kernel/test-hid.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --reports 128 \
  --cycles 3
```

The acceptance run uses at least 512 reports in both directions and 100
connection cycles:

```sh
./scripts/kernel/test-hid.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --reports 512 \
  --cycles 100
```

The script writes the gadget's `UDC` first so `usb_f_hid` creates
`/dev/hidgN`, verifies that the host is still detached, preloads feature report
`0x09`, and only then writes `connect_ready=1`. Every unbind must reset the gate
to zero and remove the host USB, HID, hidraw and gadget HID nodes. The fixture
uses `1d6b:0105`; passing it proves generic HID transport, not native Sony
identity.

## Testing Stage 4 ISO OUT

The Stage 4 fixture is an adaptive UAC2 playback device used only to qualify
the class-independent ISO transport. It is not the final DualSense UAC1
function. A short smoke test is:

```sh
./scripts/kernel/test-iso-out.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 2 \
  --cycles 1
```

The mandatory development acceptance run uses 60 seconds of exact PCM and ten
bind/stream/unbind cycles:

```sh
./scripts/kernel/test-iso-out.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 60 \
  --cycles 10
```

The script identifies both ALSA cards through owned sysfs ancestry, starts host
playback before gadget capture has a clock, and compares a continuous captured
region against deterministic four-channel `S16_LE` source bytes. It temporarily
stops only the user audio units that were active and restores exactly those
units during cleanup. It does not change PipeWire configuration, the immutable
SteamOS image, `ds5bridge_probe` or a pre-existing `dummy_hcd`.

Deliberately closing the readiness gate during active playback can make
`snd-usb-audio` log `Unable to submit urb ... -19` and
`usb_set_interface failed (-19)` while it observes the forced unplug. Those
two `-ENODEV` teardown diagnostics are expected only beside that test's USB
disconnect. Any other transfer, ALSA or enumeration error fails the log audit.

## Testing Stage 5 ISO IN

The Stage 5 fixture is an asynchronous UAC2 capture device used only to qualify
the class-independent ISO IN transport. It is not the final DualSense UAC1
function. A short smoke test is:

```sh
./scripts/kernel/test-iso-in.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 2 \
  --cycles 1
```

The mandatory development acceptance run uses 60 seconds of exact PCM and ten
bind/capture/unbind cycles:

```sh
./scripts/kernel/test-iso-in.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 60 \
  --cycles 10
```

The script selects the gadget playback PCM and host capture PCM through owned
sysfs ancestry. Host capture starts the USB clock before deterministic gadget
playback begins. Two seconds of source padding isolate upstream `u_audio`'s
fixed in-flight request tail; the requested steady region is still compared
byte-for-byte on a 192-byte packet boundary and by SHA-256. Capture without a
gadget ALSA writer, cancellation, readiness-gate disconnect, re-enumeration and
complete resource removal are separate bounded checks.

Like the Stage 4 test, it stops only user audio units that were initially
active and restores exactly those units during cleanup. It does not change
PipeWire configuration, the immutable SteamOS image, `ds5bridge_probe` or a
pre-existing `dummy_hcd`.

## Testing Stage 6 full duplex

Build the HID helper in the `dev` distrobox as described for Stage 3, then run
the short composite test:

```sh
./scripts/kernel/test-full-duplex.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 3 \
  --cycles 1
```

The mandatory acceptance run uses 60 seconds of exact PCM, at least 60,000 HID
reports in each direction and ten bind/stream/unbind cycles:

```sh
./scripts/kernel/test-full-duplex.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 60 \
  --cycles 10
```

Before the normal fixture, the test binds a separate three-endpoint HID fixture.
Each endpoint requests two 1024-byte transactions per microframe, so their
aligned periodic peak exceeds the high-speed budget. Enumeration must stop
before `configured`, and the controller's read-only rejection counter must
increment exactly once. The fixture has an independent cleanup path so a
deliberate `-ENOSPC` result cannot contaminate the normal test.

The normal fixture links UAC2 before HID and verifies one USB parent with ISO
endpoints `0x01/0x81` and HID endpoints `0x02/0x82`. Four-channel host
playback, two-channel host capture and bidirectional HID then run together.
Both PCM directions are compared byte-for-byte against distinct deterministic
streams; the HID log records p50, p95, p99, maximum and fixed inter-report
histogram buckets. A sampler also rejects more than 128 queued host URBs; the
observed native fixture should remain far below that limit.

The test separately cancels each host audio direction, closes and reopens the
connection gate with the functions still bound, and checks that repeated
unbind removes every project-owned sound and HID node. As in Stages 4 and 5,
raw ALSA access requires temporarily stopping the initially active user audio
units. Cleanup restores exactly those units and never edits their configuration.

## Testing Stage 7 recovery

Stage 7 reuses the exact Stage 6 composite fixture and adds recovery cases:

```sh
./scripts/kernel/test-full-duplex.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 3 \
  --cycles 2 \
  --recovery
```

The acceptance run uses the Stage 6 duration and cycle count and includes an
RTC-backed system suspend:

```sh
./scripts/kernel/test-full-duplex.sh \
  --target steamos-3.8-neptune-616-drm-exec-x86_64 \
  --seconds 60 \
  --cycles 10 \
  --recovery \
  --system-suspend-seconds 10 \
  --confirm-system-suspend
```

The recovery mode kills gadget-side PCM and HID workers while the host keeps
streaming, reopens them, unbinds the composite while every path is active,
removes and rebinds both project platform drivers without reloading the module,
and optionally suspends the complete system with an RTC wake alarm. The fixed
contract and required cleanup evidence are in `STAGE7_RECOVERY.md`.

The confirmation flag is intentionally separate from the duration. Without
both arguments the script exits before loading the project module or changing
audio services. Run this case only on a dedicated test host after the person at
the machine has agreed to a suspend. Never use it during an active desktop
session. A DualSense connected over Bluetooth powers off when the host sleeps
and cannot be reconnected by the computer in its normal mode; after resume the
user must turn it on so it can initiate the connection. Search mode is for
pairing, not reconnect automation.

## Staged development loop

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
