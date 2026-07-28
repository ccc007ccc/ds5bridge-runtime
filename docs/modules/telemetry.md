# Module: telemetry

Measure what the bridge is actually doing, without the measurement ever slowing
down what is being measured.

Status: implemented as `crates/ds5-telemetry`, verified on hardware.

One finding changed the design after measurement: the bucket edges originally
started at 0.5 ms, and half of every real sample landed in that bottom bucket.
Reading the raw hidraw node showed why — the link delivers reports in pairs
about 76 us apart with a 1.5-4 ms gap between pairs — so the edges now resolve
both modes, and stalls are counted separately because percentiles bury them.

## The constraint that shapes everything

The hot path runs at roughly 500 Hz and must add well under a millisecond. A UI
that polls telemetry must not be able to affect that, no matter how slowly it
polls or how many clients connect. So the hot path never locks, never
allocates, and never formats a string; it only stores into atomics.

Every number the UI shows is derived on the reader's side from those atomics.

## What is measured

**Rate.** Report arrival is timestamped in the hot path. The rate shown is
derived from real arrival times rather than the descriptor's advertised
interval, because the advertised interval is what the host asks for, not what
the controller delivers. Over Bluetooth the DualSense delivers roughly 500 Hz,
and that number moving is the first sign of a link problem.

**Interval distribution.** An average hides exactly the thing a player feels.
Two links both averaging 2 ms are not equivalent if one has a p99 of 2.1 ms and
the other 18 ms. The module keeps a histogram of inter-arrival times and reports
p50 and p99.

**Bridge latency.** A timestamp when the report is read, another after the
FunctionFS USB input write, and the difference into a second histogram. This is the number that says
whether the bridge itself is cheap, and it is the one to watch when changing
anything on the hot path.

**Counters.** Reports translated, CRC failures, malformed reports, USB write
errors, microphone frames received, output reports forwarded, stalls, speaker
frames sent, microphone frames decoded, audio errors, and the last decoded
microphone peak. There is no separate underrun or dropped-item counter: a
deliberate drop at a latency bound and a codec failure both land in
`audio_errors`.

## Structure

```rust
pub struct Metrics {
    reports:        AtomicU64,
    crc_failures:   AtomicU64,
    malformed:      AtomicU64,
    write_errors:   AtomicU64,
    last_report_ns: AtomicU64,
    interval:       Histogram,   // atomic buckets
    latency:        Histogram,   // atomic buckets
    // ...
}

pub struct Snapshot { /* plain values, taken by the reader */ }

impl Metrics {
    pub fn record_report(&self, arrival_ns: u64, latency_ns: u64);  // hot path
    pub fn snapshot(&self) -> Snapshot;                             // reader
}
```

`record_report` is a handful of relaxed atomic adds and one bucket increment.
It takes no lock and can be called from the hot path without thought.

## Why a bucketed histogram

Exact percentiles need either the full sample set or a lock. Fixed logarithmic
buckets of atomic counters give percentiles accurate enough to act on, at the
cost of one relaxed increment per sample and no synchronisation at all.

Bucket edges are chosen for what is being measured, not uniformly: intervals
cluster around 2 ms and matter most between 1 ms and 20 ms, while bridge latency
matters between a microsecond and a millisecond. Two histograms with different
edges beat one general-purpose one.

## Snapshot consistency

A snapshot is not an instant. Counters are read one after another, so a report
can land between two reads and the snapshot will be very slightly inconsistent.
That is deliberate: making it atomic would need a lock or a seqlock on the hot
path, and the cost is not worth it for numbers a human reads at 10 Hz.

What must be consistent is a *rate*, which is derived from two snapshots and a
time delta. The reader keeps the previous snapshot and differences it, so a
missed increment shows up as a slightly low rate for one sample rather than as a
wrong absolute number forever.

## Signal strength

RSSI is not in the controller's report. It comes from BlueZ, on the control
thread, at about 1 Hz, and is stored where the snapshot can pick it up. It never
touches the hot path.

BlueZ's `Device1.RSSI` property only updates during discovery, so a periodic HCI
read is the reliable source. This is an open question below.

## What is deliberately not measured

Anything requiring a string in the hot path, and anything requiring a
per-report allocation. If a diagnosis needs that level of detail it belongs in a
capture mode that is off by default and explicitly enabled, not in the always-on
path.

## Open questions

* How to read RSSI reliably. `Device1.RSSI` is stale outside discovery;
  `hcitool rssi` is deprecated; a raw HCI `Read RSSI` on the connection handle
  works but needs `CAP_NET_ADMIN` and a socket the daemon does not otherwise
  need. Whether the value is worth that dependency is a product decision.
* Whether to expose the raw histogram buckets over the control socket or only
  the derived percentiles. Raw buckets let the UI draw a distribution, which is
  far more informative than two numbers, at the cost of a larger message.
