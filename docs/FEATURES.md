# Runtime Features

[简体中文](FEATURES.zh-CN.md)

This document describes only behavior implemented by this repository. The
machine-readable source is
[`contracts/features.v1.json`](../contracts/features.v1.json).

## Controller and Input

- Bridge exactly one hooked Bluetooth DualSense into one native USB composite.
- Forward buttons, sticks, triggers, touchpad, gyro/accelerometer, battery,
  LEDs and supported Feature reports through the native HID surface.
- Select `250`, `500` or `realtime` USB input polling behavior.
- Keep a reconnect-safe address-scoped claim so the physical Bluetooth nodes
  are not simultaneously exposed to games.
- Optionally ask BlueZ to disconnect after 0–60 minutes of meaningful input
  inactivity; zero disables the feature.

## Feedback

- Forward ordinary rumble and adaptive-trigger state owned by the game.
- Carry two HD haptic channels in the rear channels of the four-channel audio
  stream.
- Apply independent signed rumble, haptics and trigger adjustments from
  -100% to +100% in 5% steps. Zero preserves the game-owned value.

## Audio

- Route audible output to `auto`, `builtin`, `headset` or `off`.
- Enable or disable the haptic audio channels independently.
- Permit microphone streaming and choose `auto`, `builtin`, `headset` or `off`
  as the controller microphone source.
- New and reset configurations permit the microphone and use a 48-report audio
  buffer by default; persisted user choices are retained across upgrades.
- Apply a signed master speaker gain from -24 dB to +12 dB; the raw controller
  preamp override remains a low-level automatic-zero control.
- Tune the bounded controller audio queue from 16 to 255 reports and the send
  interval from 15,000 to 30,000 microseconds.
- Apply bridge-owned speaker master, speaker-left, speaker-right, haptics-left,
  haptics-right and microphone calibration from -24 dB to +12 dB in 0.5 dB
  steps. All-zero is exact unity.
- Loop a generated "Twinkle, Twinkle, Little Star" melody through either the
  built-in speaker or HD-haptics audio path until explicitly stopped.

## State and Diagnostics

- Persist runtime settings in a versioned private JSON file supplied by the
  downstream `--state-dir`.
- Reset input and audio settings independently.
- Report `no_controller`, `available`, `bridged` and `blocked` states.
- Stream link quality, input gaps, bridge latency, stalls, transport errors,
  speaker/microphone counters, audio errors and microphone peak level at up to
  60 Hz per client.
- Write an optional bounded diagnostic log when the runtime is launched with
  `--diagnostic-log`.

## Deliberately Outside This Repository

The runtime does not provide module build/download/load/remove, a service
definition, a Decky or desktop UI, distribution packages, automatic updates,
or uninstall logic. A downstream product composes those around the contracts
without changing the runtime feature semantics.
