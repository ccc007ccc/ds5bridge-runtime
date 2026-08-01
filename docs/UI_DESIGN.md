# SteamOS Decky UI and lifecycle

[简体中文](UI_DESIGN.zh-CN.md)

This document is the information-architecture and operation-semantics contract
for the DS5Bridge Decky UI. It targets the narrow SteamOS Quick Access panel,
gamepad input and a first-time user. Daemon, candidate-cache and systemd
implementation terms must not become the navigation structure.

## Design rules

- Overview must say what the current state is and what to do next. Installation
  must not be hidden inside a category.
- Userspace, kernel modules and a bridge session are three separate lifecycles.
  They must not all be described as activation or integration.
- Use **SteamOS** for the operating system. Use `Steam Deck` only when hardware
  is specifically meant.
- Every interaction is a vertical Steam CommonUI focus row. D-pad Up/Down moves
  focus, Left/Right adjusts sliders, A activates, B returns from a child page,
  and Overview leaves B to Decky Loader.
- Normal pages show user decisions. Manifest hashes, ABI and ownership evidence
  belong in Diagnostics.
- State always includes text; colour alone is insufficient.
- Rate, stalls and latency say “No data” when the bridge is not running or has
  no samples. A synthetic zero is not a measurement.
- A primary control is never an enabled-looking no-op. Missing prerequisites
  are explained and the one valid next step is presented instead.

## Three lifecycles

### DS5Bridge userspace

The Decky ZIP contains the UI and a manifest-verified userspace payload. The
Overview **Complete DS5Bridge installation** action publishes the daemon, systemd unit,
Bluetooth hook and WirePlumber rule to fixed locations. The plugin directory is
a Loader-owned publication tree which is replaced during an overlay update, not
a stable systemd runtime path. The daemon is therefore verified from the plugin
package and published into a root-owned version directory, while the user sees
one complete DS5Bridge install or update rather than a second independently
maintained product.

Once install or update is submitted, Overview immediately retains visible
operation state and elapsed time. Success remains explicit as “DS5Bridge
{version} is ready”; the whole area or action must never disappear silently.
After closing and reopening the panel, the current installed version and daemon
state still produce the same ready conclusion even when the in-memory completion
event is gone. Failure retains its concrete reason and retries the same fixed
operation directly.

Installation contains no `.ko` and never embeds a kernel module in the plugin.
It starts only the management daemon and does not load modules, restart
Bluetooth or refresh WirePlumber. If that daemon later stops, **Restore
DS5Bridge** starts only it and does not interrupt Bluetooth. After verified
modules are loaded, **Complete first-time setup** separately confirms a
WirePlumber refresh followed by a Bluetooth restart. Every Bluetooth device
disconnects at that final step. Until that confirmation succeeds or a later
boot starts both integrations afresh, persistent readiness state blocks both
manual bridge requests and automatic attach; the setup step cannot be bypassed
outside the panel.

The plugin does not show an “Uninstall plugin” or “View system removal impact”
action. Users remove the plugin directory from Decky Loader's plugin-management
page. Current Loader releases use the same backend uninstall hook while
replacing an installed plugin version, so the hook schedules a delayed cleanup
instead of deleting host state immediately. A replacement instance cancels it;
only a true removal deletes owned module state, fixed userspace integration and
schema-validated retained state. Users select **Delete modules** when they want
only manager-owned module files, cache, downloads and build state removed for a
version change or rebuild while keeping the plugin and userspace service.

### Kernel modules

The module UI has four literal verbs:

| Action | Meaning | Result |
| --- | --- | --- |
| Install modules | Prepare and verify files for the complete current `uname -r` | Installed, stopped |
| Load modules | Load the installed files into the running kernel and qualify them | Loaded, kernel-ready |
| Stop modules | Stop bridging, then unload the modules | Installed, stopped |
| Delete modules | Stop automatically, then delete every verified module file and state item | Not installed |

Delete is one backend transaction. It never requires the user to press Stop
first. If ownership cannot be proven, deletion stops and reports the evidence.

The module page shows both preparation sources directly. It does not detach a
source chooser from the live page connection, and modules are never bundled
into the plugin:

- **Build locally** is currently enabled only on SteamOS. It fetches an
  immutable schema-3 source plan and archive, downloads or reuses a
  SHA-256-addressed prebuilt SteamOS builder, runs `podman load`, acquires exact
  Valve headers for the complete running kernel through that builder, and
  compiles twice offline. The user machine never runs `podman build` or installs
  a host toolchain. Only identical, fully verified results are installed.
  Before any large download, trusted `podman`, `setpriv`, cleanup executors and
  at least 8 GiB of `/var/tmp` space are required; validated legacy or
  interrupted residue is removed first.
- **Download from network** first checks the stable index under the configured
  metadata policy. It is selectable only for an exact architecture plus
  complete kernel-release match. No fuzzy match, downgrade or other-kernel
  artifact is allowed.

Project metadata signatures default to disabled and can be required by a
strict contract. SHA-256 binding, schema, ABI, ELF, dependency, full vermagic
and product-Stage checks are mandatory in both modes.
If the project has not published the plan or source assets named by the
contract, the error identifies unpublished project assets rather than sending
the user to repair Podman, headers, or a host compiler.

Both sources feed the same verification, load, stop and delete path.

Other distributions are not shown as build sources and report
`local_build_steamos_only`. Platform detection, headers input and builder
provider seams remain in the kernel manager; UI support is enabled only after
a provider passes real-host end-to-end qualification.

### Bridge session

**Bridge controller** controls only the current DualSense session. It installs
nothing and loads no module. It is enabled only when the daemon is running, the
modules are loaded, the current BlueZ and WirePlumber instances have consumed
the installed integration, and exactly one Bluetooth DualSense is available. A
failed request returns the control to the real state and exposes the reason.

## Navigation

```text
DS5Bridge
└── Overview
    ├── Feedback & input
    ├── Audio & microphone
    ├── Kernel modules
    └── Diagnostics
```

Navigation is one level deep. Audio calibration is an advanced group within
Audio & microphone rather than a second child page.

## Overview

Overview contains, in order:

1. **Overall state**: not installed, service recovery required, modules
   required, load required, setup completion required, waiting for controller,
   ready, bridging or blocked.
2. **One primary action** selected from the state. While running it shows the
   operation, elapsed time and a non-repeatable submitted state; completion
   retains an explicit result alongside the next action.
3. **Bridge control**, interactive only when its prerequisites hold.
4. **Live summary**, shown only while bridging with real samples.
5. **Configuration navigation**: four full-width rows.

Primary-action state machine:

```text
userspace missing       -> Complete DS5Bridge installation
recorded install damaged -> Repair DS5Bridge (stop old daemon, setup becomes pending)
installed, daemon down  -> Restart DS5Bridge (no Bluetooth restart)
daemon up, modules not ready -> Open Kernel Modules
modules installed       -> Open Kernel Modules
modules loaded, setup pending -> Complete first-time setup (WirePlumber, then Bluetooth)
setup active, no pad    -> Wait for Bluetooth DualSense
controller available    -> Start bridge
bridging                -> Stop bridge
blocked                 -> Show reason / open Diagnostics
```

## Feedback & input

The common feedback controls come first and remain independent:

1. classic rumble, `-100%` through `+100%`, with `0%` passthrough;
2. HD haptics, same range, affecting only rear voice-coil PCM;
3. adaptive triggers, same range, affecting only recognised official force;
4. USB input report mode;
5. idle disconnect;
6. one atomic Restore defaults action for this page.

## Audio & microphone

This page owns output route, HD-haptics gate, microphone, microphone source,
speaker hardware gain, buffer and transmit interval. Per-channel trim and self
test form an Advanced calibration group lower on the same page. Restore
defaults is one atomic page operation.

## Kernel modules

The top of the page states in plain language:

- SteamOS version and complete kernel release;
- module state: not installed, installed/stopped, loaded, incompatible, foreign
  or security-blocked;
- installed source: local build or network release;
- load timing.

A visible developer qualification gate comes first, followed only by actions
valid for the current state: local build, network check/download, Load, Stop,
or Delete. The module page also keeps one **Re-detect** action so a user who has
just installed Podman or matching headers can refresh host prerequisites
without abusing the network-download check. Exact release-index lookup is a
visible task on this page and is not promoted to Overview. No exact package is
a successful check result, not a generic failure.

### Task progress

Build, download, load, stop and delete store a daemon-owned task snapshot.
Closing and reopening the page resumes the same display. CommonUI
`ProgressBarWithInfo` and text show at least:

- operation name;
- current real stage;
- completed stage count and total stage count;
- elapsed time;
- recent bounded semantic log;
- final result, or a failure reason and actionable next step.

Progress is completed-stage progress; it does not invent byte progress or a
remaining-time estimate. Container-image preparation and both isolated module
compiles are distinct stages.

## Diagnostics

Diagnostics retains the full evidence: protocol and versions, daemon
connection, complete kernel, index metadata policy, candidate source, manifest,
module ABI/version/ownership, task history, raw errors, controller addresses
and raw telemetry. It is read-only and contains no routine install or delete
actions.

## Official Decky capability baseline

Implementation follows current Decky Loader and `@decky/ui`:

- Loader uses `Focusable` for plugin focus and cancellation;
- Loader's plugin-management page owns plugin-directory removal. Because Loader
  also runs the backend uninstall hook while replacing a plugin version, the
  hook schedules cancellable delayed cleanup and a replacement `_main` cancels
  it;
- `PanelSection`, `PanelSectionRow`, `Field`, `ToggleField`, `DropdownItem` and
  `SliderField` provide native vertical controls;
- lifecycle and install confirmations stay inline on the current page, so a
  detached modal cannot outlive and disconnect its owning panel;
- `ProgressBarWithInfo` and `SteamSpinner` represent staged and waiting work;
- targets are at least 48 logical px, copy wraps, and no action relies on hover
  or mouse input.
