# Module: ui

One component set, two shells: a Decky plugin panel and a Tauri desktop
application. The whole point is that a feature is written once.

Status: implemented as `ui/core`, `ui/components`, `ui/decky` and `ui/desktop`.
Both bundles build and typecheck, all UI tests pass, and the Decky zip is
produced. Neither shell has been run against a daemon on this machine -- see
"Where each shell can actually run" below.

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
ui/components/ every widget. Layout agnostic, no host assumptions.
ui/decky/      Decky shell: one narrow column.
ui/desktop/    Tauri shell: the same components in a wider grid.
```

The shells decide arrangement and nothing else. A shell that contains a
condition about *what* to show, rather than *where*, is a bug: that decision
belongs in `components/` or `core/` where both shells get it.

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

## What the UI shows

Ordered by how often someone looks at it.

**Header** — a single switch, and the state. The state text must distinguish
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

**Live** — the numbers that say whether the link is healthy:

* report rate in Hz, from measured arrival times, not the advertised interval;
* interval p50 and p99, because an average hides the stutter a player feels;
* signal strength in dBm with a coarse bar;
* battery percent and charging state.

**Audio** — speaker and microphone switches, buffer tuning, a microphone level
meter, and an advanced five-channel calibration panel. The calibration is named
as bridge-side trim rather than native volume: each channel defaults to 0 dB /
1.0x and reset restores all five to unity. The meter is also the proof that the
Opus path is alive, which is worth more than a status line.

**Diagnostics**, collapsed — dropped reports, CRC failures, audio underruns,
bridge latency percentiles, claimed node paths, daemon and protocol versions.
This is what a user pastes into a bug report, so it should be selectable text,
not a chart.

## Update model

`status` changes rarely and drives structure. Telemetry streams at about 10 Hz
and drives numbers only. Rendering them through separate subscriptions means a
rate that updates ten times a second never causes the panel's structure to
re-render.

Numbers that update at 10 Hz should not jitter distractingly. Values are
smoothed for display and the underlying number is available in diagnostics; a
rate that flickers between 498 and 502 reads as instability that is not there.

## Testing

A snapshot test renders every component in both shells. A change that breaks one
shell is caught in CI rather than on a device, which matters because the Decky
side is the one nobody tests until it is packaged.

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

**Starting the daemon from the GUI: no.** Both shells attach to a daemon someone
else started and say plainly when there is none. Starting it would mean
privilege escalation from a GUI, and a front end that can silently acquire root
is a much larger thing than a panel with a switch. The Decky backend is the
exception only in that Decky already runs it as root, and it still does not
start the daemon.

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
