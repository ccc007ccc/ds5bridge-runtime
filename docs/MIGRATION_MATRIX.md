# Runtime Pruning Audit

This is the final audit of the split from the legacy `ds5bridge` product
repository (`v0.1.11`, commit `9386921`) to this `ds5bridge-runtime` component.
It is historical evidence, not a work queue.

## Result

The runtime workspace contains five crates:

```text
ds5bridge-core       pure protocol, USB, telemetry and diagnostics
ds5bridge-linux-io   hidraw, transport, FunctionFS and access claims
ds5bridge-audio      ALSA, Opus and fixed-buffer audio processing
ds5bridge-runtime    native session, supervisor and control API
ds5bridge-bluez-hook independent BlueZ preload library
```

The workspace has no UI, Decky code, Tauri shell, distribution packaging,
systemd unit, kernel manager, kernel source, `.ko` artifact or installer.

## Ownership Decisions

| Legacy area | Final decision | Replacement |
| --- | --- | --- |
| protocol, USB, telemetry, diagnostics | merged | `ds5bridge-core` |
| hidraw, transport, gadget HID, access | merged | `ds5bridge-linux-io` |
| audio and codec path | renamed, retained | `ds5bridge-audio` |
| bridge/session/control code | merged and pruned | `ds5bridge-runtime` |
| UHID preload hook | renamed, independent | `ds5bridge-bluez-hook` |
| kernel manager/build/download/load/remove | deleted | downstream + kernel repository |
| Decky/desktop UI and frontend contracts | deleted | downstream product |
| systemd/udev/WirePlumber installers | deleted | downstream product |
| deb/rpm/Arch packaging | deleted | downstream product |
| kernel/module index, signing, promotion and revocation workflows | deleted | kernel repository |
| runtime source CI and archive release | retained, simplified | this repository |

## Runtime Boundary

The runtime consumes two already loaded modules (`ds5bridge_vhci` and
`ds5bridge_gadget`) and a BlueZ hook. It owns only live session objects and a
private settings file. It never decides which kernel artifact to install and
never removes a downstream-owned integration.

The public boundaries are now recorded in:

- `contracts/features.v1.json`
- `contracts/control-api.v1.json`
- `contracts/kernel-requirements.v1.json`
- `docs/DOWNSTREAM_INTEGRATION.md`

## Verification

The refactor was checked in the `dev` distrobox with workspace formatting,
tests, Clippy and release compilation. Contract tests ensure that the JSON
method list matches the actual runtime dispatch surface. Hardware qualification
remains an explicit downstream/kernel-repository activity and is not silently
claimed by this component.
