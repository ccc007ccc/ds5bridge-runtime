//! Measure the bridge without slowing down what is being measured.
//!
//! The hot path delivers about 650 distinct reports a second — measured, not
//! assumed — and must add well under a millisecond. Nothing here may block it,
//! so recording is a handful of relaxed atomic operations and every derived
//! number is computed on the reader's side.
//!
//! A UI polling at 10 Hz, or ten UIs polling at 10 Hz, cannot affect the
//! controller. That property is the whole design constraint.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};

/// Fixed logarithmic buckets of atomic counters.
///
/// Exact percentiles need either the whole sample set or a lock. Buckets give
/// percentiles accurate to their own width for one relaxed increment per sample
/// and no synchronisation at all, which is the right trade for numbers a human
/// reads a few times a second.
#[derive(Debug)]
pub struct Histogram {
    /// Upper edge of each bucket, in nanoseconds. The last bucket is unbounded.
    edges: &'static [u64],
    counts: Vec<AtomicU64>,
    sum: AtomicU64,
    max: AtomicU64,
}

/// Report intervals, bucketed where a measurement showed they actually fall.
///
/// The first version of this table started at 0.5 ms because 2 ms was the
/// expected Bluetooth cadence. Against a real controller half of every sample
/// landed in that bottom bucket, which said only "faster than 0.5 ms" and hid
/// what was going on. Reading the raw hidraw node directly explained it: the
/// link delivers reports in **pairs**.
///
/// Re-measured off `/dev/hidraw4` over six seconds with the microphone off —
/// 322 bursts a second, 2.02 reports per burst, no two consecutive reports
/// byte-identical:
///
/// * inside a burst: median **14.8 µs**, p90 34 µs;
/// * between bursts: median **2.84 ms**.
///
/// So 650 Hz of distinct states is real, and it arrives as ~322 bursts a
/// second. An earlier version of this comment said the pair arrives "about
/// 76 µs apart", which was the *overall* median — a figure that lands between
/// the two modes and describes neither.
///
/// The buckets below resolve the mode that matters. The gaps between bursts
/// are what link quality is read from, and they spread across the
/// millisecond edges. The burst interior is five times finer than the bottom
/// edge, so all of it lands in the first bucket: that bucket means "inside a
/// burst" and is not diagnostic. Splitting it further would cost counters and
/// wire bytes for a number nothing acts on.
pub const INTERVAL_EDGES_NS: &[u64] = &[
    50_000,     // 0.05 ms  inside a burst; about half of all samples
    100_000,    // 0.1
    250_000,    // 0.25
    500_000,    // 0.5
    1_000_000,  // 1
    1_500_000,  // 1.5      the gap between bursts starts here
    2_000_000,  // 2
    2_500_000,  // 2.5
    3_000_000,  // 3
    4_000_000,  // 4
    6_000_000,  // 6
    10_000_000, // 10       a stall; see STALL_THRESHOLD_NS
    20_000_000, // 20       beyond here the user feels it
];

/// A gap this long is counted as a stall rather than as a slow report.
///
/// At 650 Hz, 10 ms is six reports' worth of missing input — long enough to
/// show up as a stick jump rather than as smooth motion. Percentiles bury these:
/// a link dropping 1% of its bursts still reports a healthy p50 and an excellent
/// mean, so they are counted separately and shown in their own right.
pub const STALL_THRESHOLD_NS: u64 = 10_000_000;

/// Bridge latency is the cost this program adds, which should be microseconds.
pub const LATENCY_EDGES_NS: &[u64] = &[
    1_000,     // 1 us
    5_000,     // 5
    10_000,    // 10
    25_000,    // 25
    50_000,    // 50
    100_000,   // 100
    250_000,   // 250
    500_000,   // 500
    1_000_000, // 1 ms   the budget; anything past here is a regression
];

impl Histogram {
    pub fn new(edges: &'static [u64]) -> Self {
        Histogram {
            edges,
            // One extra bucket for everything above the last edge.
            counts: (0..=edges.len()).map(|_| AtomicU64::new(0)).collect(),
            sum: AtomicU64::new(0),
            max: AtomicU64::new(0),
        }
    }

    /// Record one sample. Called from the hot path.
    pub fn record(&self, value_ns: u64) {
        let index = self
            .edges
            .iter()
            .position(|&edge| value_ns <= edge)
            .unwrap_or(self.edges.len());
        self.counts[index].fetch_add(1, Ordering::Relaxed);
        self.sum.fetch_add(value_ns, Ordering::Relaxed);
        self.max.fetch_max(value_ns, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> HistogramSnapshot {
        HistogramSnapshot {
            edges: self.edges,
            counts: self
                .counts
                .iter()
                .map(|c| c.load(Ordering::Relaxed))
                .collect(),
            sum_ns: self.sum.load(Ordering::Relaxed),
            max_ns: self.max.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramSnapshot {
    pub edges: &'static [u64],
    pub counts: Vec<u64>,
    pub sum_ns: u64,
    pub max_ns: u64,
}

impl HistogramSnapshot {
    pub fn total(&self) -> u64 {
        self.counts.iter().sum()
    }

    pub fn mean_ns(&self) -> Option<u64> {
        let total = self.total();
        (total > 0).then(|| self.sum_ns / total)
    }

    /// The upper edge of the bucket containing the requested quantile.
    ///
    /// Reported as an upper bound rather than an interpolated value, because
    /// interpolating inside a bucket invents precision the data does not have.
    /// `None` means the sample landed above the last edge.
    pub fn quantile_ns(&self, quantile: f64) -> Option<u64> {
        let total = self.total();
        if total == 0 {
            return None;
        }
        let target = (total as f64 * quantile).ceil() as u64;
        let mut seen = 0u64;
        for (index, count) in self.counts.iter().enumerate() {
            seen += count;
            if seen >= target {
                return self.edges.get(index).copied();
            }
        }
        None
    }

    /// Difference two snapshots to get the distribution over a window.
    ///
    /// Rates and percentiles that mean "recently" rather than "since start" are
    /// what a user actually wants, and differencing is how a reader gets them
    /// without the hot path having to reset anything.
    pub fn since(&self, earlier: &HistogramSnapshot) -> HistogramSnapshot {
        HistogramSnapshot {
            edges: self.edges,
            counts: self
                .counts
                .iter()
                .zip(&earlier.counts)
                .map(|(now, before)| now.saturating_sub(*before))
                .collect(),
            sum_ns: self.sum_ns.saturating_sub(earlier.sum_ns),
            // A max cannot be differenced; the window's max is unknown, so
            // report the running one rather than a wrong number.
            max_ns: self.max_ns,
        }
    }
}

/// Everything the bridge counts.
#[derive(Debug)]
pub struct Metrics {
    reports: AtomicU64,
    crc_failures: AtomicU64,
    malformed: AtomicU64,
    write_errors: AtomicU64,
    mic_frames: AtomicU64,
    output_reports: AtomicU64,
    stalls: AtomicU64,
    speaker_frames: AtomicU64,
    mic_decoded: AtomicU64,
    audio_errors: AtomicU64,
    /// Peak amplitude of the last decoded microphone frame, 0..=32767. A
    /// plain last-value store: the UI reads it a few times a second and any
    /// frame's peak is as good as any other's at that rate.
    mic_peak: AtomicU64,
    last_report_ns: AtomicU64,
    pub interval: Histogram,
    pub latency: Histogram,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        Metrics {
            reports: AtomicU64::new(0),
            crc_failures: AtomicU64::new(0),
            malformed: AtomicU64::new(0),
            write_errors: AtomicU64::new(0),
            mic_frames: AtomicU64::new(0),
            output_reports: AtomicU64::new(0),
            stalls: AtomicU64::new(0),
            speaker_frames: AtomicU64::new(0),
            mic_decoded: AtomicU64::new(0),
            audio_errors: AtomicU64::new(0),
            mic_peak: AtomicU64::new(0),
            last_report_ns: AtomicU64::new(0),
            interval: Histogram::new(INTERVAL_EDGES_NS),
            latency: Histogram::new(LATENCY_EDGES_NS),
        }
    }

    /// Record one translated report. The whole of the hot path's bookkeeping.
    ///
    /// `arrival_ns` is a monotonic timestamp taken when the report was read;
    /// `latency_ns` is the time from that until the virtual device had it.
    pub fn record_report(&self, arrival_ns: u64, latency_ns: u64) {
        self.reports.fetch_add(1, Ordering::Relaxed);
        self.latency.record(latency_ns);

        let previous = self.last_report_ns.swap(arrival_ns, Ordering::Relaxed);
        // The first report has no predecessor, and a clock that appears to go
        // backwards would produce a nonsense interval rather than an error.
        if previous != 0 && arrival_ns > previous {
            let interval_ns = arrival_ns - previous;
            self.interval.record(interval_ns);
            if interval_ns > STALL_THRESHOLD_NS {
                self.stalls.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn record_crc_failure(&self) {
        self.crc_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_malformed(&self) {
        self.malformed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_write_error(&self) {
        self.write_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_mic_frame(&self) {
        self.mic_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_output_report(&self) {
        self.output_reports.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_speaker_frame(&self) {
        self.speaker_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_mic_decoded(&self, peak: u16) {
        self.mic_decoded.fetch_add(1, Ordering::Relaxed);
        self.mic_peak.store(peak as u64, Ordering::Relaxed);
    }

    pub fn record_audio_error(&self) {
        self.audio_errors.fetch_add(1, Ordering::Relaxed);
    }

    /// Take a snapshot. Called by the control thread, never the hot path.
    ///
    /// Not an instant: counters are read one after another, so a report landing
    /// mid-read makes the snapshot very slightly inconsistent. Making it atomic
    /// would need synchronisation on the hot path, which is not worth it for
    /// numbers a human reads. Rates are derived by differencing two snapshots,
    /// where a missed increment shows up as one slightly low sample rather than
    /// a permanently wrong total.
    pub fn snapshot(&self, at_ns: u64) -> Snapshot {
        Snapshot {
            at_ns,
            reports: self.reports.load(Ordering::Relaxed),
            crc_failures: self.crc_failures.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            write_errors: self.write_errors.load(Ordering::Relaxed),
            mic_frames: self.mic_frames.load(Ordering::Relaxed),
            output_reports: self.output_reports.load(Ordering::Relaxed),
            stalls: self.stalls.load(Ordering::Relaxed),
            speaker_frames: self.speaker_frames.load(Ordering::Relaxed),
            mic_decoded: self.mic_decoded.load(Ordering::Relaxed),
            audio_errors: self.audio_errors.load(Ordering::Relaxed),
            mic_peak: self.mic_peak.load(Ordering::Relaxed) as u16,
            interval: self.interval.snapshot(),
            latency: self.latency.snapshot(),
        }
    }
}

/// How the radio link is behaving, as something a UI can show without having to
/// interpret a histogram.
///
/// Deliberately derived from stalls rather than from RSSI. Signal strength is
/// available over D-Bus, but it answers "how loud is the radio", and a strong
/// signal in a congested 2.4 GHz band still drops bursts. Stalls answer "did the
/// input arrive on time", which is the only thing the player actually feels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkQuality {
    /// No interruption a player could notice.
    Good,
    /// Occasional stalls; playable, but visible in fast motion.
    Fair,
    /// Frequent stalls. Interference, distance, or a busy adapter.
    Poor,
    /// Not enough of a window to judge yet.
    Unknown,
}

/// Stalls per second at which the link stops being called good, then fair.
///
/// Calibrated against a measured baseline rather than picked: a controller a
/// metre from the adapter on an otherwise idle Steam Deck produced about six
/// stalls a second, so a threshold below that would call healthy hardware
/// broken. These say "noticeably worse than this machine's normal".
const FAIR_STALLS_PER_SECOND: f64 = 10.0;
const POOR_STALLS_PER_SECOND: f64 = 25.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub at_ns: u64,
    pub reports: u64,
    pub crc_failures: u64,
    pub malformed: u64,
    pub write_errors: u64,
    pub mic_frames: u64,
    pub output_reports: u64,
    pub stalls: u64,
    pub speaker_frames: u64,
    pub mic_decoded: u64,
    pub audio_errors: u64,
    pub mic_peak: u16,
    pub interval: HistogramSnapshot,
    pub latency: HistogramSnapshot,
}

impl Snapshot {
    /// Reports per second over the window between two snapshots.
    ///
    /// This is the number the UI shows as poll rate, and it is measured from
    /// real arrival times rather than the interval the descriptor advertises.
    pub fn rate_hz(&self, earlier: &Snapshot) -> Option<f64> {
        let elapsed = self.at_ns.checked_sub(earlier.at_ns)?;
        if elapsed == 0 {
            return None;
        }
        let delta = self.reports.saturating_sub(earlier.reports);
        Some(delta as f64 * 1e9 / elapsed as f64)
    }

    /// Stalls per second over the window between two snapshots.
    pub fn stall_rate(&self, earlier: &Snapshot) -> Option<f64> {
        let elapsed = self.at_ns.checked_sub(earlier.at_ns)?;
        if elapsed == 0 {
            return None;
        }
        let delta = self.stalls.saturating_sub(earlier.stalls);
        Some(delta as f64 * 1e9 / elapsed as f64)
    }

    /// Classify the link over the window between two snapshots.
    ///
    /// Lives here rather than in either front end so the plugin and the desktop
    /// app cannot drift into disagreeing about what "good" means.
    pub fn link_quality(&self, earlier: &Snapshot) -> LinkQuality {
        // A window too short to contain a stall would call any link good.
        let elapsed = self.at_ns.saturating_sub(earlier.at_ns);
        if elapsed < 500_000_000 || self.reports == earlier.reports {
            return LinkQuality::Unknown;
        }
        match self.stall_rate(earlier) {
            Some(rate) if rate >= POOR_STALLS_PER_SECOND => LinkQuality::Poor,
            Some(rate) if rate >= FAIR_STALLS_PER_SECOND => LinkQuality::Fair,
            Some(_) => LinkQuality::Good,
            None => LinkQuality::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_lands_in_the_bucket_that_contains_it() {
        let histogram = Histogram::new(INTERVAL_EDGES_NS);
        histogram.record(2_000_000);
        let snapshot = histogram.snapshot();
        // 2 ms is exactly an edge, and edges are inclusive upper bounds.
        assert_eq!(snapshot.quantile_ns(0.5), Some(2_000_000));
        assert_eq!(snapshot.total(), 1);
    }

    #[test]
    fn percentiles_are_within_a_bucket_of_the_truth() {
        let histogram = Histogram::new(INTERVAL_EDGES_NS);
        // 99 samples at 2 ms and one far out, so p50 is 2 ms and p99 is not.
        for _ in 0..99 {
            histogram.record(2_000_000);
        }
        histogram.record(15_000_000);
        let snapshot = histogram.snapshot();

        assert_eq!(snapshot.quantile_ns(0.5), Some(2_000_000));
        let p99 = snapshot.quantile_ns(0.99).unwrap();
        assert!(p99 >= 2_000_000, "p99 {p99} should not undershoot");
        assert_eq!(
            snapshot.max_ns, 15_000_000,
            "max is exact, unlike quantiles"
        );
    }

    #[test]
    fn a_sample_past_the_last_edge_is_counted_not_dropped() {
        let histogram = Histogram::new(LATENCY_EDGES_NS);
        histogram.record(60_000_000);
        let snapshot = histogram.snapshot();
        assert_eq!(snapshot.total(), 1);
        // Above every edge, so no bounded answer exists; the max still tells
        // the truth.
        assert_eq!(snapshot.quantile_ns(0.99), None);
        assert_eq!(snapshot.max_ns, 60_000_000);
    }

    #[test]
    fn an_empty_histogram_reports_nothing_rather_than_zero() {
        let snapshot = Histogram::new(LATENCY_EDGES_NS).snapshot();
        assert_eq!(snapshot.quantile_ns(0.5), None);
        assert_eq!(snapshot.mean_ns(), None);
    }

    #[test]
    fn a_burst_and_a_gap_land_in_different_buckets() {
        // The measured shape of a real link: two reports 76 us apart, then a
        // 3 ms gap. Before the edges were widened both collapsed into one
        // bucket and the distribution was unreadable.
        let histogram = Histogram::new(INTERVAL_EDGES_NS);
        histogram.record(76_000);
        histogram.record(3_000_000);
        let snapshot = histogram.snapshot();
        assert_eq!(snapshot.quantile_ns(0.01), Some(100_000), "inside a burst");
        assert_eq!(
            snapshot.quantile_ns(0.99),
            Some(3_000_000),
            "between bursts"
        );
    }

    #[test]
    fn a_stall_is_counted_but_a_slow_report_is_not() {
        let metrics = Metrics::new();
        let mut at = 0u64;
        for _ in 0..100 {
            at += 2_000_000; // healthy
            metrics.record_report(at, 10_000);
        }
        assert_eq!(metrics.snapshot(at).stalls, 0);

        at += STALL_THRESHOLD_NS; // exactly the threshold is not yet a stall
        metrics.record_report(at, 10_000);
        assert_eq!(metrics.snapshot(at).stalls, 0);

        at += STALL_THRESHOLD_NS + 1;
        metrics.record_report(at, 10_000);
        assert_eq!(metrics.snapshot(at).stalls, 1);
    }

    #[test]
    fn link_quality_tracks_stalls_rather_than_rate() {
        let metrics = Metrics::new();
        let mut at = 0u64;
        let empty = metrics.snapshot(0);
        // Two seconds of a clean 500 Hz link.
        for _ in 0..1000 {
            at += 2_000_000;
            metrics.record_report(at, 10_000);
        }
        let clean = metrics.snapshot(at);
        assert_eq!(clean.link_quality(&empty), LinkQuality::Good);

        // Same report rate, but now a stall every 30 reports: the rate barely
        // moves and the quality must still fall.
        let before = metrics.snapshot(at);
        for index in 0..1000 {
            at += if index % 30 == 0 {
                20_000_000
            } else {
                2_000_000
            };
            metrics.record_report(at, 10_000);
        }
        let noisy = metrics.snapshot(at);
        assert!(noisy.stall_rate(&before).unwrap() > 0.0);
        assert_ne!(noisy.link_quality(&before), LinkQuality::Good);
    }

    #[test]
    fn too_short_a_window_admits_it_does_not_know() {
        let metrics = Metrics::new();
        metrics.record_report(1_000_000, 10_000);
        let first = metrics.snapshot(0);
        metrics.record_report(3_000_000, 10_000);
        let second = metrics.snapshot(100_000_000); // 0.1 s
        assert_eq!(second.link_quality(&first), LinkQuality::Unknown);
    }

    #[test]
    fn a_link_with_no_reports_is_unknown_not_good() {
        let metrics = Metrics::new();
        let first = metrics.snapshot(0);
        let second = metrics.snapshot(5_000_000_000);
        assert_eq!(second.link_quality(&first), LinkQuality::Unknown);
    }

    #[test]
    fn rate_is_measured_from_the_window_not_since_start() {
        let metrics = Metrics::new();
        for index in 0..1000u64 {
            metrics.record_report(index * 2_000_000, 20_000);
        }
        let first = metrics.snapshot(0);
        for index in 1000..1500u64 {
            metrics.record_report(index * 2_000_000, 20_000);
        }
        // One second later, 500 more reports: 500 Hz.
        let second = metrics.snapshot(1_000_000_000);
        let rate = second.rate_hz(&first).unwrap();
        assert!((rate - 500.0).abs() < 0.001, "got {rate}");
    }

    #[test]
    fn the_first_report_does_not_invent_an_interval() {
        let metrics = Metrics::new();
        metrics.record_report(5_000_000, 1_000);
        assert_eq!(metrics.snapshot(0).interval.total(), 0);
        metrics.record_report(7_000_000, 1_000);
        assert_eq!(metrics.snapshot(0).interval.total(), 1);
    }

    #[test]
    fn a_clock_going_backwards_is_ignored_rather_than_wrapping() {
        let metrics = Metrics::new();
        metrics.record_report(10_000_000, 1_000);
        metrics.record_report(5_000_000, 1_000);
        assert_eq!(
            metrics.snapshot(0).interval.total(),
            0,
            "a negative interval must not become a huge unsigned one"
        );
    }

    #[test]
    fn differencing_gives_the_windows_distribution() {
        let histogram = Histogram::new(INTERVAL_EDGES_NS);
        for _ in 0..10 {
            histogram.record(2_000_000);
        }
        let first = histogram.snapshot();
        for _ in 0..5 {
            histogram.record(10_000_000);
        }
        let window = histogram.snapshot().since(&first);
        assert_eq!(window.total(), 5);
        assert_eq!(window.quantile_ns(0.5), Some(10_000_000));
    }

    #[test]
    fn recording_is_safe_from_several_threads() {
        use std::sync::Arc;
        let metrics = Arc::new(Metrics::new());
        let handles: Vec<_> = (0..4)
            .map(|thread| {
                let metrics = Arc::clone(&metrics);
                std::thread::spawn(move || {
                    for index in 0..1000u64 {
                        metrics.record_report((thread * 1_000_000 + index) * 2_000_000, 10_000);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(metrics.snapshot(0).reports, 4000);
    }
}
