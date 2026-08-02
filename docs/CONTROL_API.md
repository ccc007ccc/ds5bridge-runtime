# Control API

The control API is newline-delimited JSON over a Unix stream. The normative
machine-readable description is
[`contracts/control-api.v1.json`](../contracts/control-api.v1.json); this page
explains the operational rules that clients need.

## Connection

The socket is `<runtime-dir>/control.sock`. The runtime publishes it with mode
`0600`. The service uid and the optional uid supplied by `--control-uid` are
authorized; every other peer is disconnected before a request is read.

Each request and response occupies one UTF-8 JSON line. A request may omit
`id` to become a notification. Responses contain `version`, `id`, and exactly
one of `result` or `error`. Events contain `version`, `event` and `data`, but no
`id`.

```json
{"id":1,"method":"status","params":{}}
{"version":20,"id":1,"result":{"state":"no_controller"}}
```

Clients must reject a version they do not understand. The runtime never
accepts shell fragments, paths or commands through this socket.

## Methods

| Method | Parameters | Result |
| --- | --- | --- |
| `status` | none | Full `Status` object |
| `settings.reset` | `scope`: `input` or `audio` | Full `Status` |
| `input.poll` | `mode`: `250`, `500`, `realtime` | Full `Status` |
| `audio.set` | Optional route, haptics/mic booleans and microphone source | Full `Status` |
| `controller.tuning` | Optional raw speaker preamp override and three signed adjustments | Full `Status` |
| `controller.idle_disconnect` | `minutes` 0–60 | Full `Status` |
| `audio.buffer` | Optional `len` 16–255 | `{ "len": n }` |
| `audio.pace` | Optional `interval_us` 15000–30000 | `{ "interval_us": n }` |
| `audio.trim` | Optional master/per-channel integer millibel fields or `reset` | Full `Status` |
| `audio.test` | `mode`: `speaker`, `haptics` or `stop` | Full `Status` |
| `subscribe` | Optional `hz` 1–60 | Applied rate and cap information |
| `unsubscribe` | none | `{ "hz": 0 }` |
| `bridge.start` | none | Full `Status` |
| `bridge.stop` | none | Full `Status` plus `was_running` |

Missing optional values preserve the current setting. Numeric values are
validated or clamped at the boundary; clients should use the values returned by
`status` rather than assuming a local slider range.

## Events

Every connected client receives a `status` event when the controller/session
state changes, even without a telemetry subscription. `subscribe` additionally
enables `telemetry` events at a capped rate. Each telemetry event is a windowed
measurement, not a lifetime counter disguised as a rate.

The four status states are:

- `no_controller`: no matching hooked Bluetooth controller is present;
- `available`: a matching hidraw node exists but no native session is active;
- `bridged`: the native USB composite and mandatory audio path are active;
- `blocked`: teardown or an ownership check failed and automatic retry is
  suspended.

`status` contains settings and, when known, the hidraw path and real/virtual
  MAC addresses. `audio.test_mode` is `off`, `speaker` or `haptics`; it is
  session-only and never persisted. `telemetry.rate_hz` is the arrival rate of
  fresh Bluetooth input reports successfully forwarded to virtual USB, while
  `input.poll_mode` controls how virtual USB answers host polls. Fixed poll
  modes repeat the newest state and therefore do not cap `rate_hz`.

`telemetry.stalls_per_second` counts successfully forwarded input intervals
longer than 10 ms in the latest one-second window. It can be zero, but includes
Bluetooth arrival gaps and virtual-USB delivery waits; bridge latency
percentiles isolate processing time inside the runtime.

## Errors

`error.code` is stable; `error.message` is for humans and must not be parsed.

| Code | Meaning |
| --- | --- |
| `bad_request` | Invalid JSON shape, parameter type or range |
| `unknown_method` | Method is not in protocol 20 |
| `no_controller` | No matching hooked controller |
| `not_bridged` | An operation needs an active native session |
| `busy` | A start/stop transition is already in progress |
| `blocked` | Ownership-safe cleanup failed; retry/recovery is required |
| `internal` | Unexpected runtime or operating-system failure |

An API client should render `blocked` as an actionable downstream recovery
state, not retry `bridge.start` in a tight loop.
