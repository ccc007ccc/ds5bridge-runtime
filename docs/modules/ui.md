# Module: ui

One component set, two shells: a Decky plugin panel and a Tauri desktop
application. The whole point is that a feature is written once.

Status: the shared runtime and tuning surface is implemented as `ui/core`,
`ui/components`, `ui/decky` and `ui/desktop`. Both bundles build and typecheck,
and protocol-11 client/component tests pass. The lifecycle page exposes verified
host/module facts, current-boot manager ownership, exact selected/LKG candidate
provenance, signed-release status, retained job results and loading-policy
persistence. Prebuilt install and load/unload are enabled only from daemon
capabilities. Signed prebuilt installation and the explicitly confirmed
SteamOS rootless local-build path are both wired and remain fail-closed when
their trust, target, provider or signature-policy gates are unavailable. See
"Where each shell can actually run" below for the remaining viewport acceptance
constraint.

## Why the shapes are what they are

A Decky plugin has to be React and TypeScript, because it renders inside Steam's
own interface, which is a webview. That is not a choice.

Given that, the desktop side has two options. A native toolkit renders without a
webview but duplicates every widget and every piece of view state, forever, on
every feature. Tauri is a compiled desktop application with a native window, no
browser and no HTTP server, whose rendering layer is a webview — so the
component set is shared and the two front ends cannot drift.

Tauri was chosen. The cost is a webview dependency on the desktop; the benefit
is that parity is structural rather than maintained by discipline.

## Layout

```
ui/core/        state, formatting, the control-socket client. No rendering.
ui/components/ every widget plus the shared five-page BridgePanel.
ui/decky/      Decky shell: transport and compact theme only.
ui/desktop/    Tauri shell: transport and wide theme only.
```

`BridgePanel` decides both contents and responsive arrangement. The shells pass
only `compact` or `wide`, tokens and their transport. A shell containing a
feature control is a bug: parity is structural, not a checklist.

`core/` holds the socket client, the reconnect logic, the derived values (rate
from two snapshots, percentiles from buckets) and the formatting. None of it
renders, so all of it is testable without a DOM.

## Constraints from the two hosts

The Decky Quick Access panel is about 300 px wide and scrolls vertically. That
is the tighter constraint, so components are designed for one narrow column
first and the desktop shell arranges those same components into a grid. Designing
for the desktop first and then squeezing produces components that only work wide.

Steam's UI supplies its own theme. Components must not hardcode colours that
fight it; they take them from a small token set that each shell supplies. That
token set is the only styling difference permitted between shells.

## Pages and controls

The stable-height tab bar has Overview, Input, Audio, System and Diagnostics
pages. The same five tabs render in Decky and desktop.

**Overview** has the bridge switch, state and live link readings. State text distinguishes
cases that need different actions:

| State | What the user needs to know |
|---|---|
| no controller | pair or turn on the controller |
| available | ready; the switch will take it over |
| bridged | working; this is the normal state |
| blocked | the bridge cannot proceed safely; show the daemon's exact reason |

`blocked` covers access policy, ambiguous controller selection, foreign-owned
runtime objects and failed teardown. The UI has to explain the exact reason
instead of showing a switch that silently does nothing.

**Input** has the live report numbers, arrival distribution and a segmented
250/500/realtime USB input control. The measured Bluetooth arrival rate is
shown separately so a fixed USB gear is never mistaken for radio throughput;
realtime is labelled as fresh-report delivery rather than 1000 Hz.

The live numbers that say whether the link is healthy are:

* report rate in Hz, from measured arrival times, not the advertised interval;
* interval p50 and p99, because an average hides the stutter a player feels.

The controller section below it contains adaptive-trigger feedback reduction
and idle disconnect. Zero is automatic/off respectively, and the UI states that
idle disconnect affects only this controller; the controller reconnects by the
normal user-initiated PS-button path.

**Audio** groups routes, latency and stability, calibration and self-test. It
contains audible-output routing, independent HD haptics and haptics master gain,
microphone permission and source, controller speaker hardware gain, buffer
depth, Bluetooth audio report interval, a microphone meter, five independent
channel trims and tone/rumble self-tests. Sliders update locally while dragged
and commit after 150 ms, so Decky's narrow panel does not flood the daemon.
Every trim defaults to 0 dB / 1.0x and reset restores exact unity.

**System** reports the exact distribution, running kernel, provider, Secure
Boot/lockdown-derived module policy, signed-release classification/tag/manifest
and the ABI of each loaded project module. It contains one shared
startup/controller/manual segmented control. Refresh, exact prebuilt install,
local build, load/unload and remove commands are rendered from daemon-provided
capabilities, so an unfinished or unsafe backend is visible but cannot be
invoked. A matching signed revocation disables a new selected-candidate load;
the UI never tears down an already active game session automatically.

**Diagnostics** is selectable text containing dropped reports, audio errors,
bridge latency percentiles, claimed node paths, daemon and protocol versions.
It also includes every effective controller/audio setting, including polling,
routes, switches, gains, idle timeout, buffer, interval and calibration trims.
Kernel/provider/build-readiness facts, signed release/index identifiers and
per-module ABI expectations are included in the same redacted block.

All labels, hints, choices and status text are supplied by the shared English
and Simplified Chinese locale catalogs. A control cannot exist in only one shell
or one locale because the shells render the same component tree and translation
keys.

## Update model

`status` changes rarely and drives structure. Telemetry streams at about 10 Hz
and drives numbers only. Rendering them through separate subscriptions means a
rate that updates ten times a second never causes the panel's structure to
re-render.

Numbers that update at 10 Hz should not jitter distractingly. Values are
smoothed for display and the underlying number is available in diagnostics; a
rate that flickers between 498 and 502 reads as instability that is not there.

## Testing

A shared-panel test renders compact and wide layouts, navigates every page and
asserts that both expose the same polling, controller, route, gain, audio,
calibration, self-test, lifecycle and diagnostic controls. Callback tests verify
each enabled control issues the matching protocol-11 method. Component snapshots
still cover both token sets, and English/Chinese lifecycle facts and action
states are tested from the same component.

`core/` is tested without a DOM: given two snapshots and a time delta, the
derived rate is exact; given buckets, the percentile is within the bucket width.

## Development workflow

```
pnpm dev        desktop shell, hot reload, against a daemon from target/debug
pnpm verify     typecheck, tests, both bundles
pnpm package    Decky zip; only needed to ship
```

Iteration happens on the desktop shell because it reloads instantly. The Decky
bundle is built when shipping, not while working. This is the workflow the
project exists to protect: reinstalling a plugin to test a one-line change is the
thing that makes people stop improving the UI.

## Where each shell can actually run

This turned out to matter more than expected, and it was found by trying rather
than assumed.

**SteamOS: the Decky plugin, not the desktop app.** SteamOS ships no
`webkit2gtk-4.1` and its `/usr` is a read-only image, so the desktop shell
cannot run there at all and cannot be made to. That is not a gap to close; it is
the reason the Decky plugin exists, and the architecture already assumed it.
Shipping the desktop app to SteamOS would mean a Flatpak carrying its own
webkit.

**The dev container cannot run it either.** GTK resolves icons through a
sandboxed SVG loader that starts `bwrap`, and nested user namespaces are not
available inside rootless Podman, so the process dies before the webview is
created. Verification of the desktop shell therefore stops at "builds and
typechecks" on this machine; it needs an ordinary desktop Linux to go further.

## Decisions the implementation closed

**Silently starting or installing the daemon from the GUI: no.** Both runtime
shells attach to the installed system service and say plainly when it is absent.
The Decky manifest declares API version 1 and the `root` flag because current
Decky Loader otherwise drops the plugin child to the host user. The fixed
first-run bootstrap is intentionally root-only, and the root relay can still
reach a control socket that remained root-owned because no desktop session was
available at daemon startup. Packaging tests pin both manifest requirements. A
packaged bootstrap exposes an explicit, confirmed Install action and accepts no
caller-selected command, URL or filesystem path. The shared two-step panel
lists the fixed version directory, systemd/Bluetooth files and WirePlumber rule
before confirmation. Installation only enables the service for a later boot
and reloads systemd metadata; it does not start/restart Bluetooth or the daemon
and cannot load a kernel module. A separate second confirmation is required to
activate without reboot: it names the fixed Bluetooth and daemon units, warns
that every Bluetooth device will disconnect, revalidates the installed files
and competing preload state, then restarts those two units and waits for the
control socket. The daemon's saved startup policy may load only its exact
manager-owned kernel bundle after that explicit activation.
The System page keeps the same fixed bootstrap status available even while the
daemon is connected. Its separately confirmed Remove action is enabled only
when the backend proves that the bridge, project modules, native USB gadget and
audio runtime are all absent. Removal stops the daemon, deletes only the exact
verified unit/drop-in/enablement/WirePlumber files, reloads systemd and restarts
Bluetooth so the hook is unloaded. It retains `/var/lib/ds5bridge`, including
versioned userspace, settings, manager state and verified kernel cache; purge is
a different operation and is not performed by Remove. Once system integration,
the daemon and project runtime are absent, a second independent confirmation
can invoke the fixed Purge verb. The backend first validates the entire
supported `/var/lib/ds5bridge` schema tree and exposes any refusal reason; only
then does it unlink each planned file and remove each planned directory. Unknown
schemas, extra entries, symbolic/hard links and unsafe owners or modes disable
the action. A recorded rootless Podman subtree is cleaned as its exact receipt
uid/gid, while Purge itself never restarts services, touches Bluetooth or
loads/unloads modules.
Decky's normal byte-forwarding backend still does not start services on panel
load, and its unload callback never stops the independent daemon because Decky
also invokes that callback during plugin updates.

**Drawing the distribution from raw buckets: yes.** Thirteen integers at 10 Hz
is nothing, and the buckets turned out to be the only way to show that the link
delivers in bursts. Two percentiles make a bimodal distribution look broken:
650 Hz alongside a 50 microsecond median gap reads as a contradiction until the
shape is visible, so the panel draws it and says in words why both numbers are
true.

**Shared packages ship built JavaScript.** `core` and `components` emit to
`dist` and the Decky bundle consumes that. Rollup's TypeScript plugin only
transforms files inside the plugin's own `tsconfig`, so handing it sources fails
at the first cross-package import. Tests and `pnpm dev` alias back to `src`, so
neither needs a build step and a change in a shared component is still visible
immediately -- which is the workflow this whole layout exists to protect.
