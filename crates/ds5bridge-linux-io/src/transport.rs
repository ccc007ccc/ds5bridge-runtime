//! The single writer to the controller.
//!
//! Everything the host sends leaves through here, because the output reports
//! are not independent. Three things are shared by every one of them:
//!
//! * the 4-bit sequence nibble in `byte[1]`;
//! * the audio packet counter, stepped by one or two depending on report id;
//! * the 63-byte set-state block, which is a persistent *level* rather than a
//!   message.
//!
//! Two writers would race on all three, and the races are silent: a duplicated
//! sequence nibble makes the controller believe a report was lost, and a stale
//! state block undoes a change the game just made. One writer makes all three
//! ordinary local variables.
//!
//! This is the one place where the firmware's design survives almost intact,
//! because its problem — one radio, several producers with incompatible
//! service requirements — is still ours. What does *not* survive is how it
//! waited (a 1 ms poll over six sources, because that platform had no way to
//! wait on them at once) or what it counted (baseband slots, which the kernel
//! now owns).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ds5bridge_core::protocol::output::{
    self, ControllerTuning, MicrophoneSource, AUDIO_MUTE, AUDIO_RT_LEN, AUDIO_STATUS_LEN,
    HAPTICS_BLOCK_LEN, MUTE_LIGHT, SET_STATE_BLOCK_LEN, SET_STATE_LEN, SPEAKER_OPUS_LEN,
};
use ds5bridge_core::telemetry::Metrics;

/// Backoff after a controller write fails.
///
/// This is deliberately not a successful-write rate limit. A real USB
/// DualSense receives every changed `0x02` report immediately, and games may
/// send a short-lived adaptive-trigger state followed less than 20 ms later by
/// another state. Coalescing those reports loses the first operation entirely.
/// Byte-identical host repeats are already suppressed by `merge_wired_output`;
/// changed state must retain USB ordering and latency.
const WRITE_RETRY_DELAY: Duration = Duration::from_millis(20);

/// Consecutive controller writes tolerated before the transmitter exits.
///
/// A busy Bluetooth queue blocks the hidraw write; it does not normally fail.
/// Repeated errors therefore mean the output path is no longer usable.  The
/// short grace window absorbs a transient kernel error while still letting the
/// native-session health gate remove a USB parent that can no longer answer
/// rumble, trigger or audio requests.
const MAX_CONSECUTIVE_WRITE_FAILURES: u32 = 8;

/// How often to refresh a handshake when explicitly requested.
///
/// The firmware re-sends unconditionally every 500 ms
/// (`MIC_STATUS_REFRESH_MS`), and copying that verbatim was a mistake: every
/// `0x32` makes the controller re-run its audio setup, and its microphone
/// indicator pulses in step, which at two a second is a visibly flashing
/// light. The firmware got away with it because its microphone defaults to
/// off, so that path almost never ran.
///
/// The normal path sends once. Retrying an unanswered request forever resets
/// speaker and haptic playback twice a second when the microphone input path
/// is unavailable. A stream that previously worked gets one recovery request
/// after silence; continuous refresh remains an explicit diagnostic option.
const HANDSHAKE_RETRY: Duration = Duration::from_millis(500);

/// How long the microphone may go quiet before the handshake is presumed lost.
///
/// Frames arrive every 10 ms, so a second of silence is a hundred missing in a
/// row: far past a hiccup, and the only remaining explanation is that the
/// controller is no longer streaming.
const MIC_SILENCE: Duration = Duration::from_millis(1000);

/// One `0x39` carries two Opus frames, and each is built from a 512-frame
/// epoch of host audio — 10.667 ms, not 10. So one report per 21.333 ms,
/// 46.875 a second, which is what 48 kHz divided by 1024 host frames gives.
///
/// 20 ms was the arithmetic answer to the wrong question: it is the duration
/// of two Opus frames as the *encoder* labels them, not the host audio they
/// were built from. Both reference implementations consume 512 host frames
/// per Opus frame; sending every 20 ms therefore hands the controller 6.67%
/// more audio than it plays.
pub const DEFAULT_AUDIO_INTERVAL_US: u32 = 21_333;
pub const MIN_AUDIO_INTERVAL_US: u32 = 15_000;
pub const MAX_AUDIO_INTERVAL_US: u32 = 30_000;
const AUDIO_INTERVAL: Duration = Duration::from_micros(DEFAULT_AUDIO_INTERVAL_US as u64);

/// How far the audio interval may bend to track the producer's clock.
///
/// The host playback producer and controller playout are independent clocks.
/// Their nominal rates still drift measurably; an earlier host path differed
/// by about 1.9 frames a second, enough to fill the queue in ten seconds,
/// which fills the queue in ten seconds and then drops a pair every few
/// seconds afterwards — a click on a timer. 2% is far more than the drift and
/// far too small to hear, because it moves the controller's buffer occupancy
/// rather than the pitch.
const PACE_TRIM: Duration = Duration::from_micros(400);

/// Pairs the queue tries to hold.
///
/// One is *not* enough, which took a measurement to see. A report consumes two
/// 512-frame host epochs, exactly 21.333 ms at 48 kHz, so a just-in-time queue
/// has no slack for producer bursts, userspace scheduling or radio
/// contention. With a target of one, the queue repeatedly ran empty.
///
/// Measured with a target of one, playing a single continuous tone: send gaps
/// of p50 19.65 ms — correct — but p99 **31.6 ms** and max 32.7 ms. Every one
/// of those is twelve milliseconds in which the controller had nothing to
/// play. Writes were 8 µs and never failed, so nothing upstream showed it:
/// the report *rate* averaged a perfect 100 frames a second while the
/// spacing was audibly wrong.
///
/// Three pairs is about 64 ms of slack. It is latency deliberately spent: a
/// player notices a dropout far more than that delay on a speaker whose
/// transport already costs more than that.
const TARGET_QUEUE: usize = 3;

/// Beyond this the oldest pairs have missed their moment.
///
/// Like the engine's backlog bound this is a *latency* bound, while still
/// accepting a bounded catch-up burst after scheduling stalls. A 170.7 ms
/// burst reaches here as sixteen epochs, or eight report pairs, back to back;
/// a bound of two discarded most of it and sounded like regular dropouts.
///
/// Twelve pairs is 256 ms, and costs nothing at an ordinary quantum: the
/// pacing below holds the queue at `TARGET_QUEUE`, so the bound only binds
/// during a burst it exists to absorb. The 170.7 ms it then holds is imposed
/// by the producer burst rather than added by the steady-state pacing.
const MAX_QUEUE: usize = 12;

/// How much the controller is asked to buffer, by default.
///
/// The firmware ships 48 and this project copied it, which was the usual
/// mistake in a new place: the firmware is a USB dongle whose radio carries
/// nothing but this link, while here the same link also carries ~650 input
/// reports a second — enabling audio measurably costs 190 Hz of them. A depth
/// sized for an uncontended link is not a depth for a contended one.
///
/// Established by listening, which is the only instrument that applies: with
/// a continuous tone and everything else held fixed, 48 stuttered, 96 was
/// better, 160 better again. Every counter on our side read identically at
/// all three, so nothing but an ear could have found it.
///
/// 96 rather than 160 because depth is latency, and the listener judged 160
/// too much of it. This is the knob with no correct setting — it trades a
/// dropout the player hears against a delay the player feels — so it is a
/// default, not a constant: `DS5_AUDIO_BUFFER_LEN` overrides it and it is
/// what the interface exposes as the audio buffer control.
pub const DEFAULT_AUDIO_BUFFER_LEN: u8 = 96;
pub const MIN_AUDIO_BUFFER_LEN: u8 = 16;
pub const MAX_AUDIO_BUFFER_LEN: u8 = u8::MAX;

/// Where reports go. `HidRaw` in production, a buffer in tests.
pub trait ReportSink: Send {
    fn send_report(&mut self, report: &[u8]) -> std::io::Result<()>;
}

impl ReportSink for crate::hidraw::HidRaw {
    fn send_report(&mut self, report: &[u8]) -> std::io::Result<()> {
        self.write_report(report)
            .map_err(|error| std::io::Error::other(error.to_string()))
    }
}

/// Two 10 ms frames and their haptics, ready for one `0x39`.
pub struct AudioPair {
    pub opus: [[u8; SPEAKER_OPUS_LEN]; 2],
    pub haptics: [[u8; HAPTICS_BLOCK_LEN]; 2],
    /// Which block id the frames carry, from the headset jack.
    pub headset: bool,
}

/// Preallocated handoff from the speaker encoder to the controller writer.
///
/// The radio write never holds this lock. The critical section is only a
/// bounded `VecDeque` move, so a blocked Bluetooth stack cannot block the
/// encoder or allocate an unbounded backlog. When full, the oldest pair has
/// already missed its playback moment and is replaced by the newest one.
pub struct AudioQueue {
    pairs: Mutex<VecDeque<AudioPair>>,
    dropped: AtomicU64,
}

impl AudioQueue {
    pub fn new() -> Self {
        Self {
            pairs: Mutex::new(VecDeque::with_capacity(MAX_QUEUE)),
            dropped: AtomicU64::new(0),
        }
    }

    /// Push the newest pair. Returns whether an older pair was evicted.
    pub fn push_latest(&self, pair: AudioPair) -> bool {
        let mut pairs = self
            .pairs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let evicted = if pairs.len() >= MAX_QUEUE {
            pairs.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        };
        pairs.push_back(pair);
        evicted
    }

    pub fn pop(&self) -> Option<AudioPair> {
        self.pairs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
    }

    pub fn len(&self) -> usize {
        self.pairs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Default for AudioQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// Sticky wakeup shared by every producer and the transmitter thread.
///
/// `Thread::unpark` is enough here: messages and audio are published before
/// ringing the doorbell, and an early wake remains as a permit for the next
/// `park_timeout`. The pre-attach bit closes the startup window before the
/// transmitter thread has published its handle.
#[derive(Default)]
pub struct Doorbell {
    thread: OnceLock<std::thread::Thread>,
    before_attach: AtomicBool,
}

impl Doorbell {
    pub fn wake(&self) {
        if let Some(thread) = self.thread.get() {
            thread.unpark();
            return;
        }
        self.before_attach.store(true, Ordering::Release);
        if let Some(thread) = self.thread.get() {
            if self.before_attach.swap(false, Ordering::AcqRel) {
                thread.unpark();
            }
        }
    }

    fn attach(&self) {
        if self.thread.set(std::thread::current()).is_ok()
            && self.before_attach.swap(false, Ordering::AcqRel)
        {
            self.thread
                .get()
                .expect("transmitter thread was just attached")
                .unpark();
        }
    }

    fn wait(&self, timeout: Duration) {
        std::thread::park_timeout(timeout);
    }
}

impl std::fmt::Debug for AudioPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioPair")
            .field("headset", &self.headset)
            .finish_non_exhaustive()
    }
}

/// What producers ask the transmitter for.
#[derive(Debug)]
pub enum Message {
    /// A wired output report from the virtual device, report id included.
    Output(Vec<u8>),
    /// Turn the controller's microphone stream on or off.
    SetMic(bool),
    /// Select the controller microphone hardware used by an active stream.
    SetMicrophoneSource(MicrophoneSource),
    /// Override the controller's hardware speaker pre-gain; zero is automatic.
    SetSpeakerHardwareGain(u8),
    /// Signed feedback adjustments; zero follows the game byte-for-byte.
    SetFeedbackIntensity {
        rumble_adjustment: i8,
        trigger_adjustment: i8,
    },
    /// The gap between audio reports, in microseconds, changed while running.
    ///
    /// 20 000 is the arithmetic answer: a 480-sample frame at 48 kHz is 10 ms,
    /// two per report, so 50 reports a second. Measured, we hit it to within
    /// 0.003% and the queue never leaves its target — and the controller still
    /// stutters. So the arithmetic answer may not be the controller's answer:
    /// the firmware paces from 512-sample epochs, which works out at 21 333 µs,
    /// and nothing in this project has ever verified which rate the speaker
    /// DAC actually runs at. This exists to settle that by ear rather than by
    /// argument.
    SetAudioInterval(u32),
    /// Send the `0x32` audio status unconditionally every 500 ms, as the
    /// firmware does, rather than only until the controller answers.
    ///
    /// This project changed the firmware's unconditional refresh into a
    /// retry-until-answered, on the theory that it was what made the
    /// microphone indicator blink. That theory was later disproved by
    /// measurement — `0x32` reached 0/s and the indicator still blinked — but
    /// the change was never re-examined for its effect on *audio*. Each
    /// `0x32` makes the controller re-run its audio setup, so a pipeline that
    /// needs periodic re-arming would degrade without it in exactly the way
    /// the user describes: everything measurable correct, playback not clean,
    /// a deeper controller buffer helping but never enough.
    ///
    /// A switch rather than a decision, because the only instrument that can
    /// settle it is an ear, and an ear needs an A and a B.
    SetKeepalive(bool),
    /// How much the controller should buffer, changed while running.
    ///
    /// This is the one audio setting with no correct value — depth trades a
    /// dropout the player hears against a delay the player feels — so it is
    /// tunable rather than chosen, and tunable *without a restart* because a
    /// restart interrupts the very thing being judged. An earlier attempt to
    /// find a good value restarted the daemon between each candidate, and the
    /// gaps between the samples were louder than the difference being tested.
    SetBufferLen(u8),
    /// Drive the motors for a fixed time, so the player can feel whether the
    /// path works without needing a game that uses it.
    RumbleTest {
        millis: u32,
        strength: u8,
    },
    Stop,
}

/// Why the transmitter woke up. Exposed so tests can assert the ordering
/// rules rather than infer them from timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    Audio,
    State,
    Handshake,
}

pub struct Transmitter<S: ReportSink> {
    sink: S,
    inbox: Receiver<Message>,
    audio: Arc<AudioQueue>,
    doorbell: Arc<Doorbell>,
    metrics: Arc<Metrics>,

    /// Shared by every report; see the module documentation.
    sequence: u8,
    packet_counter: u8,
    state: [u8; SET_STATE_BLOCK_LEN],
    tuning: ControllerTuning,
    microphone_source_pending: bool,
    mic_handshake_after_state: bool,

    audio_due: Option<Instant>,
    audio_started: bool,
    /// One ready interactive state has already taken the audio slot. The next
    /// dispatch must service that still-due audio before another state can
    /// pre-empt it.
    audio_preempted: bool,
    audio_last_sent: Option<Instant>,

    state_dirty: bool,
    state_due: Option<Instant>,

    mic_requested: bool,
    mic_active: bool,
    /// Whether the controller has been told anything at all yet. Distinct
    /// from `mic_active == false`: at startup neither side knows.
    mic_known: bool,
    handshake_due: Option<Instant>,
    /// Microphone frames seen at the last check, and when. Together these are
    /// how the transmitter tells an answered handshake from a lost one
    /// without the controller having to say anything but audio.
    mic_frames_seen: u64,
    mic_last_frame: Option<Instant>,
    /// Limit recovery to one `0x32` until a new microphone frame proves that
    /// the stream came back. Failure must remain local to the microphone.
    mic_recovery_sent: bool,

    /// How much the controller is told to buffer, in its own units.
    ///
    /// The firmware ships 48 and we copied it, but the firmware is a USB
    /// dongle with a radio of its own; here the same link is also carrying
    /// ~650 input reports a second, and enabling audio measurably costs 190 Hz
    /// of that. A buffer sized for an uncontended link may not survive a
    /// contended one.
    audio_buffer_len: u8,

    /// The gap between audio reports. `AUDIO_INTERVAL` unless told otherwise.
    audio_interval: Duration,
    /// Whether `0x32` is refreshed unconditionally; see `Message::SetKeepalive`.
    keepalive: bool,

    /// When a rumble self-test should stop. A test that outlived the daemon
    /// asking for it would leave the motors running.
    rumble_until: Option<Instant>,

    consecutive_write_failures: u32,
    transport_failed: bool,

    /// DS5_TX_DEBUG=1: one line a second on what actually reached the radio.
    debug: Option<Debug>,
}

#[derive(Default)]
struct Debug {
    since: Option<Instant>,
    audio: u32,
    state: u32,
    handshake: u32,
    /// Set-state byte 8 is the microphone-mute LED. Watching it is the only
    /// way to tell whether a blinking indicator is something we are sending.
    mute_light: std::collections::BTreeSet<u8>,
    audio_mute: std::collections::BTreeSet<u8>,
    /// Loudest haptic sample sent this second. Answers whether the actuators
    /// are being driven by audio the user never meant for them.
    haptic_peak: i8,
    /// How long the write to the controller took, and whether it failed.
    ///
    /// This is the one thing a correct report rate cannot tell you. A write
    /// that succeeds has only reached the kernel's L2CAP queue; if the radio
    /// is saturated that queue backs up, and the symptom is a write that
    /// starts taking milliseconds instead of microseconds while every counter
    /// upstream still reads perfect.
    write_ns: Vec<u64>,
    write_fail: u32,
    /// Gap between consecutive audio sends. Nominally 21.333 ms.
    send_gap_ns: Vec<u64>,
    last_send: Option<Instant>,
    /// Queue depth at each send. If our clock and the controller's differ,
    /// the depth walks instead of sitting at TARGET_QUEUE, and a periodic
    /// stutter is what the walk sounds like when it reaches an end.
    depth: Vec<usize>,
}

impl<S: ReportSink> Transmitter<S> {
    pub fn new(
        sink: S,
        inbox: Receiver<Message>,
        audio: Arc<AudioQueue>,
        doorbell: Arc<Doorbell>,
        metrics: Arc<Metrics>,
    ) -> Self {
        Transmitter {
            sink,
            inbox,
            audio,
            doorbell,
            metrics,
            sequence: 0,
            packet_counter: 0,
            state: output::DEFAULT_SET_STATE,
            tuning: ControllerTuning::default(),
            microphone_source_pending: false,
            mic_handshake_after_state: false,
            audio_due: None,
            audio_started: false,
            audio_preempted: false,
            audio_last_sent: None,
            state_dirty: false,
            state_due: None,
            mic_requested: false,
            mic_active: false,
            mic_known: false,
            handshake_due: None,
            mic_frames_seen: 0,
            mic_last_frame: None,
            mic_recovery_sent: false,
            audio_interval: AUDIO_INTERVAL,
            keepalive: false,
            rumble_until: None,
            consecutive_write_failures: 0,
            transport_failed: false,
            audio_buffer_len: std::env::var("DS5_AUDIO_BUFFER_LEN")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(DEFAULT_AUDIO_BUFFER_LEN),
            debug: std::env::var_os("DS5_TX_DEBUG").map(|_| Debug::default()),
        }
    }

    fn note(&mut self, sent: Sent) {
        let state = self.state;
        let Some(debug) = self.debug.as_mut() else {
            return;
        };
        match sent {
            Sent::Audio => debug.audio += 1,
            Sent::State => debug.state += 1,
            Sent::Handshake => debug.handshake += 1,
        }
        debug.mute_light.insert(state[MUTE_LIGHT]);
        debug.audio_mute.insert(state[AUDIO_MUTE]);

        let now = Instant::now();
        let since = *debug.since.get_or_insert(now);
        if now.duration_since(since) >= Duration::from_secs(1) {
            let stat = |samples: &mut Vec<u64>| {
                if samples.is_empty() {
                    return "-".to_string();
                }
                samples.sort_unstable();
                let at = |q: f64| samples[((samples.len() - 1) as f64 * q) as usize] / 1000;
                // The MEAN is the one that matters for a rate: a median of
                // exactly the nominal interval with a tail above it is still
                // an underfeed, and the controller's buffer drains by the
                // difference.
                let mean = samples.iter().sum::<u64>() as f64 / samples.len() as f64 / 1000.0;
                format!(
                    "mean {mean:.2}ms p50 {}us p99 {}us max {}us",
                    at(0.5),
                    at(0.99),
                    at(1.0)
                )
            };
            eprintln!(
                "[tx] 0x39 {:3}/s  0x31 {:3}/s  0x32 {:2}/s  mute_light {:02X?}  \
                 audio_mute {:02X?}  haptic_peak {:4}",
                debug.audio,
                debug.state,
                debug.handshake,
                debug.mute_light,
                debug.audio_mute,
                debug.haptic_peak
            );
            let depth = if debug.depth.is_empty() {
                "-".to_string()
            } else {
                let n = debug.depth.len() as f64;
                let mean = debug.depth.iter().sum::<usize>() as f64 / n;
                let lo = debug.depth.iter().min().copied().unwrap_or(0);
                let hi = debug.depth.iter().max().copied().unwrap_or(0);
                format!("min {lo} mean {mean:.2} max {hi}")
            };
            eprintln!(
                "[wr]  write {} fail {} | send gap {} | queue {}",
                stat(&mut debug.write_ns),
                debug.write_fail,
                stat(&mut debug.send_gap_ns),
                depth
            );
            *debug = Debug {
                since: Some(now),
                last_send: debug.last_send,
                ..Default::default()
            };
        }
    }

    /// Run until told to stop or every sender is gone.
    ///
    /// Waits on the earliest deadline and is woken by either control traffic or
    /// a newly encoded pair. The audio queue is independent from the controller
    /// write, so radio backpressure never extends into the codec thread.
    pub fn run(mut self, stop: &AtomicBool) {
        self.doorbell.attach();
        while !stop.load(Ordering::Relaxed) {
            match self.inbox.try_recv() {
                Ok(Message::Stop) | Err(TryRecvError::Disconnected) => break,
                Ok(message) => {
                    self.accept(message);
                    self.dispatch_after_message();
                    if self.transport_failed {
                        break;
                    }
                    continue;
                }
                Err(TryRecvError::Empty) => {}
            }

            self.dispatch();
            if self.transport_failed {
                break;
            }

            let now = Instant::now();
            let wait = self
                .next_deadline()
                .map(|deadline| deadline.saturating_duration_since(now))
                .unwrap_or(Duration::from_millis(200));
            self.doorbell.wait(wait);
        }
        // Leaving the microphone enabled past our lifetime would have the
        // controller streaming audio at a bridge that no longer exists.
        if self.mic_active && !self.transport_failed {
            self.mic_active = false;
            self.send_handshake();
        }
    }

    /// Service one accepted control message without accepting a later state
    /// over the top of it.
    ///
    /// Usually this sends one report. When an earlier interactive state has
    /// already pre-empted due audio, fairness sends that audio first and this
    /// loop immediately follows with the newly accepted state. Thus audio
    /// cannot starve, while distinct trigger/rumble/light changes are not
    /// coalesced merely because they arrived faster than the audio cadence.
    fn dispatch_after_message(&mut self) {
        let mut sent = self.dispatch();
        while sent.is_some() && self.state_dirty && !self.transport_failed {
            sent = self.dispatch();
        }
    }

    fn accept(&mut self, message: Message) {
        match message {
            Message::Output(report) => {
                // Only the wired set-state report means anything here.
                if report.first() == Some(&0x02)
                    && output::merge_wired_output(&mut self.state, &report[1..])
                {
                    // Dispatch follows every accepted message. Do not add a
                    // success-path deadline here: DAVE sends an adaptive
                    // trigger state and a following state about 12 ms apart,
                    // and the old 20 ms gate replaced the first with the
                    // second before either reached Bluetooth.
                    self.state_dirty = true;
                }
            }
            Message::SetMicrophoneSource(source) => {
                if self.tuning.microphone_source != source {
                    self.tuning.microphone_source = source;
                    self.state_dirty = true;
                    self.microphone_source_pending = true;
                    self.refresh_microphone();
                    self.defer_mic_handshake_until_source_state();
                }
            }
            Message::SetSpeakerHardwareGain(gain) => {
                let gain = gain.min(output::MAX_SPEAKER_HARDWARE_GAIN);
                if self.tuning.speaker_hardware_gain != gain {
                    self.tuning.speaker_hardware_gain = gain;
                    self.state_dirty = true;
                }
            }
            Message::SetFeedbackIntensity {
                rumble_adjustment,
                trigger_adjustment,
            } => {
                let rumble_adjustment = rumble_adjustment.clamp(
                    output::MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
                    output::MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
                );
                let trigger_adjustment = trigger_adjustment.clamp(
                    output::MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
                    output::MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
                );
                if self.tuning.rumble_intensity_adjustment != rumble_adjustment
                    || self.tuning.trigger_intensity_adjustment != trigger_adjustment
                {
                    self.tuning.rumble_intensity_adjustment = rumble_adjustment;
                    self.tuning.trigger_intensity_adjustment = trigger_adjustment;
                    self.state_dirty = true;
                }
            }
            Message::SetKeepalive(on) => {
                self.keepalive = on;
                if on && self.mic_active {
                    self.handshake_due = Some(Instant::now() + HANDSHAKE_RETRY);
                } else if !on {
                    self.handshake_due = None;
                }
            }
            Message::SetBufferLen(len) => self.audio_buffer_len = len,
            Message::SetAudioInterval(micros) => {
                self.audio_interval = Duration::from_micros(
                    micros.clamp(MIN_AUDIO_INTERVAL_US, MAX_AUDIO_INTERVAL_US) as u64,
                );
            }
            Message::RumbleTest { millis, strength } => {
                // Straight into the state block, because rumble *is* state.
                self.state[output::FLAGS0] |=
                    output::ENABLE_RUMBLE_EMULATION | output::USE_RUMBLE_NOT_HAPTICS;
                self.state[output::RUMBLE_LEFT] = strength;
                self.state[output::RUMBLE_RIGHT] = strength;
                self.state_dirty = true;
                self.rumble_until =
                    Some(Instant::now() + Duration::from_millis(millis.min(5_000) as u64));
            }
            Message::SetMic(active) => {
                ds5bridge_core::diagnostic::record(
                    "transport",
                    format_args!(
                        "mic_set requested={} previous={} source={} known={}",
                        active,
                        self.mic_requested,
                        self.tuning.microphone_source.as_str(),
                        self.mic_known
                    ),
                );
                self.mic_requested = active;
                self.refresh_microphone();
                self.defer_mic_handshake_until_source_state();
            }
            Message::Stop => unreachable!("handled by run()"),
        }
    }

    fn refresh_microphone(&mut self) {
        let active = self.mic_requested && self.tuning.microphone_source != MicrophoneSource::Off;
        if self.mic_known && self.mic_active == active {
            return;
        }
        self.mic_active = active;
        self.mic_last_frame = None;
        // Take the baseline at the request, not after dispatch. Otherwise
        // frames left over from the previous stream can cancel a new request.
        self.mic_frames_seen = self.metrics.snapshot(0).mic_frames;
        self.mic_recovery_sent = false;
        self.handshake_due = Some(Instant::now());
    }

    fn defer_mic_handshake_until_source_state(&mut self) {
        if self.microphone_source_pending && self.handshake_due.take().is_some() {
            self.mic_handshake_after_state = true;
        }
    }

    /// The earliest moment anything could need to be sent.
    fn next_deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        let audio = (!self.audio.is_empty()).then(|| self.audio_due.unwrap_or(now));
        let state = self.state_dirty.then(|| self.state_due.unwrap_or(now));
        let handshake = self.handshake_due;
        let rumble = self.rumble_until;
        [audio, state, handshake, rumble]
            .into_iter()
            .flatten()
            .min()
    }

    /// Send at most one report, prioritising interactive state once eligible.
    pub fn dispatch(&mut self) -> Option<Sent> {
        let now = Instant::now();
        if !self.audio_started && !self.audio.is_empty() {
            self.audio_started = true;
            self.audio_due = Some(now);
        }
        let state_ready = self.state_dirty && self.state_due.is_none_or(|due| now >= due);
        let audio_ready = self.audio_started
            && !self.audio.is_empty()
            && self.audio_due.is_none_or(|due| now >= due);

        // Never let a stale microphone counter cancel a handshake that is due
        // now. Send the request first; only later dispatches may interpret new
        // microphone audio as its answer.
        if self.handshake_due.is_none_or(|due| now < due) {
            self.observe_microphone(now);
        }
        self.expire_rumble_test(now);

        let handshake_ready = self.handshake_due.is_some_and(|due| now >= due);

        // The handshake is rare and gates a whole stream, so it goes first.
        if handshake_ready {
            self.send_handshake();
            self.note(Sent::Handshake);
            return Some(Sent::Handshake);
        }

        // Trigger and classic-rumble state gets the first slot when both paths
        // become ready together. It may pre-empt only once: a continuous game
        // output stream must not starve the independent audio queue.
        if state_ready && (!audio_ready || !self.audio_preempted) {
            self.send_state(now);
            self.audio_preempted = audio_ready && !self.state_dirty;
            self.note(Sent::State);
            return Some(Sent::State);
        }
        if audio_ready {
            self.send_audio(now);
            self.audio_preempted = false;
            self.note(Sent::Audio);
            return Some(Sent::Audio);
        }
        None
    }

    /// End a rumble self-test when its time is up.
    ///
    /// Checked here rather than trusted to a caller, because the motors keep
    /// running until something says otherwise: a test whose requester went
    /// away must still stop.
    fn expire_rumble_test(&mut self, now: Instant) {
        let Some(until) = self.rumble_until else {
            return;
        };
        if now < until {
            return;
        }
        self.rumble_until = None;
        self.state[output::RUMBLE_LEFT] = 0;
        self.state[output::RUMBLE_RIGHT] = 0;
        self.state_dirty = true;
    }

    /// Watch for the controller answering, and re-arm the retry if it stops.
    fn observe_microphone(&mut self, now: Instant) {
        if !self.mic_active {
            return;
        }
        let frames = self.metrics.snapshot(0).mic_frames;
        if frames != self.mic_frames_seen {
            self.mic_frames_seen = frames;
            self.mic_last_frame = Some(now);
            self.mic_recovery_sent = false;
            // Answered. Stop asking — unless we are deliberately refreshing on
            // the firmware's cadence, in which case answering changes nothing.
            if !self.keepalive {
                self.handshake_due = None;
            }
            return;
        }
        // Silent for long enough that the stream is not merely hiccuping.
        let Some(silent_since) = self.mic_last_frame else {
            return;
        };
        if now.duration_since(silent_since) >= MIC_SILENCE
            && self.handshake_due.is_none()
            && !self.mic_recovery_sent
        {
            self.handshake_due = Some(now);
            self.mic_recovery_sent = true;
            self.mic_last_frame = None;
        }
    }

    fn send_audio(&mut self, now: Instant) {
        let Some(pair) = self.audio.pop() else {
            return;
        };

        if let Some(debug) = self.debug.as_mut() {
            let peak = pair
                .haptics
                .iter()
                .flatten()
                .map(|byte| (*byte as i8).saturating_abs())
                .max()
                .unwrap_or(0);
            debug.haptic_peak = debug.haptic_peak.max(peak);
        }

        let mut report = [0u8; AUDIO_RT_LEN];
        output::build_audio_rt(
            [&pair.haptics[0], &pair.haptics[1]],
            [&pair.opus[0], &pair.opus[1]],
            pair.headset,
            self.mic_active,
            self.audio_buffer_len,
            self.packet_counter.wrapping_add(2),
            self.sequence,
            &mut report,
        );

        let started = self.debug.is_some().then(Instant::now);
        let sent = self.sink.send_report(&report);
        if let (Some(debug), Some(started)) = (self.debug.as_mut(), started) {
            debug.write_ns.push(started.elapsed().as_nanos() as u64);
            if sent.is_err() {
                debug.write_fail += 1;
            }
            if let Some(last) = debug.last_send {
                debug
                    .send_gap_ns
                    .push(started.duration_since(last).as_nanos() as u64);
            }
            debug.last_send = Some(started);
            debug.depth.push(self.audio.len());
        }
        if sent.is_ok() {
            if self
                .audio_last_sent
                .is_none_or(|last| now.duration_since(last) > self.audio_interval * 4)
            {
                ds5bridge_core::diagnostic::record(
                    "transport",
                    format_args!(
                        "audio_stream_started queued_after_send={} buffer_len={} packet_counter={} sequence={}",
                        self.audio.len(), self.audio_buffer_len, self.packet_counter, self.sequence
                    ),
                );
            }
            self.audio_last_sent = Some(now);
            self.note_write_success();
            // Counters advance only for a report that actually left, so a
            // failed write does not burn a sequence number the controller
            // would then see as a gap.
            self.packet_counter = self.packet_counter.wrapping_add(2);
            self.sequence = self.sequence.wrapping_add(1);
            self.metrics.record_speaker_frame();
            self.metrics.record_speaker_frame();
        } else {
            self.note_write_failure();
            self.metrics.record_audio_error();
        }

        if self.audio.is_empty() {
            self.audio_started = false;
            self.audio_due = None;
            return;
        }

        // Rate-match rather than free-run: the interval bends toward whatever
        // holds the queue at its target, so our clock and the producer's
        // cannot drift apart indefinitely.
        let base = self.audio_due.unwrap_or(now);
        // A long gap means the stream just started or stalled; restart the
        // cadence from here rather than chasing moments that have passed.
        let base = if now.duration_since(base) > self.audio_interval * 4 {
            now
        } else {
            base
        };
        self.audio_due = Some(
            base + match self.audio.len().cmp(&TARGET_QUEUE) {
                std::cmp::Ordering::Greater => self.audio_interval - PACE_TRIM,
                std::cmp::Ordering::Less => self.audio_interval + PACE_TRIM,
                std::cmp::Ordering::Equal => self.audio_interval,
            },
        );
    }

    fn send_state(&mut self, now: Instant) {
        let mut effective = self.state;
        output::apply_controller_tuning(&mut effective, self.tuning);
        let mut report = [0u8; SET_STATE_LEN];
        output::build_set_state(&effective, self.sequence, &mut report);
        if self.sink.send_report(&report).is_ok() {
            self.note_write_success();
            self.sequence = self.sequence.wrapping_add(1);
            self.state_dirty = false;
            self.state_due = None;
            if self.microphone_source_pending {
                self.microphone_source_pending = false;
                if self.mic_handshake_after_state {
                    self.mic_handshake_after_state = false;
                    self.handshake_due = Some(Instant::now());
                }
            }
        } else {
            self.note_write_failure();
            self.metrics.record_write_error();
            // Keep the newest state owed, but do not turn a dead hidraw link
            // into an unbounded zero-timeout retry loop.
            self.state_due = Some(now + WRITE_RETRY_DELAY);
        }
    }

    fn send_handshake(&mut self) {
        let mut report = [0u8; AUDIO_STATUS_LEN];
        output::build_audio_status(self.mic_active, self.sequence, &mut report);
        if self.sink.send_report(&report).is_ok() {
            self.note_write_success();
            self.sequence = self.sequence.wrapping_add(1);
            self.mic_known = true;
            let now = Instant::now();
            self.handshake_due = (self.mic_active && self.keepalive).then(|| now + HANDSHAKE_RETRY);
            ds5bridge_core::diagnostic::record(
                "transport",
                format_args!(
                    "mic_handshake_ok active={} packet_counter={} sequence={}",
                    self.mic_active, self.packet_counter, self.sequence
                ),
            );
        } else {
            self.note_write_failure();
            self.metrics.record_audio_error();
            // Retry on the next pass rather than losing the handshake.
            self.handshake_due = Some(Instant::now() + WRITE_RETRY_DELAY);
            ds5bridge_core::diagnostic::record(
                "transport",
                format_args!(
                    "mic_handshake_error active={} consecutive_failures={}",
                    self.mic_active, self.consecutive_write_failures
                ),
            );
        }
    }

    fn note_write_success(&mut self) {
        self.consecutive_write_failures = 0;
    }

    fn note_write_failure(&mut self) {
        self.consecutive_write_failures = self.consecutive_write_failures.saturating_add(1);
        if self.consecutive_write_failures >= MAX_CONSECUTIVE_WRITE_FAILURES {
            self.transport_failed = true;
            ds5bridge_core::diagnostic::record(
                "transport",
                format_args!(
                    "transport_failed consecutive_write_failures={}",
                    self.consecutive_write_failures
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ds5bridge_core::protocol::crc;
    use std::sync::mpsc;

    struct Capture(mpsc::Sender<Vec<u8>>);
    impl ReportSink for Capture {
        fn send_report(&mut self, report: &[u8]) -> std::io::Result<()> {
            let _ = self.0.send(report.to_vec());
            Ok(())
        }
    }

    struct Broken;
    impl ReportSink for Broken {
        fn send_report(&mut self, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::other("link down"))
        }
    }

    fn pair() -> AudioPair {
        AudioPair {
            opus: [[0x33; SPEAKER_OPUS_LEN], [0x44; SPEAKER_OPUS_LEN]],
            haptics: [[0x11; HAPTICS_BLOCK_LEN], [0x22; HAPTICS_BLOCK_LEN]],
            headset: false,
        }
    }

    fn rumble(value: u8) -> Vec<u8> {
        let mut wired = vec![0u8; 63];
        wired[0] = 0x02;
        wired[1] = 0x03; // rumble emulation + use rumble
        wired[3] = value;
        wired
    }

    fn adaptive_triggers(mode: u8) -> Vec<u8> {
        let mut wired = vec![0u8; 48];
        wired[0] = 0x02;
        wired[1] = 0x0C; // allow right + left trigger FFB
        wired[11] = mode; // state offset 10, right trigger effect mode
        wired[22] = mode; // state offset 21, left trigger effect mode
        wired
    }

    fn transmitter() -> (
        Transmitter<Capture>,
        mpsc::Sender<Message>,
        mpsc::Receiver<Vec<u8>>,
    ) {
        let (tx, rx) = mpsc::channel();
        let (reports_tx, reports_rx) = mpsc::channel();
        (
            test_transmitter(Capture(reports_tx), rx, Arc::new(Metrics::new())),
            tx,
            reports_rx,
        )
    }

    fn test_transmitter<S: ReportSink>(
        sink: S,
        inbox: Receiver<Message>,
        metrics: Arc<Metrics>,
    ) -> Transmitter<S> {
        Transmitter::new(
            sink,
            inbox,
            Arc::new(AudioQueue::new()),
            Arc::new(Doorbell::default()),
            metrics,
        )
    }

    #[test]
    fn a_wake_before_the_transmitter_attaches_is_not_lost() {
        std::thread::park_timeout(Duration::ZERO);
        let doorbell = Doorbell::default();
        doorbell.wake();
        doorbell.attach();
        let started = Instant::now();
        doorbell.wait(Duration::from_secs(1));
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn changed_state_updates_are_forwarded_one_for_one() {
        // The merge filters identical reports. Every report that really
        // changes controller state must retain USB ordering and latency.
        let (mut t, _tx, reports) = transmitter();
        for value in 1..=64 {
            t.accept(Message::Output(rumble(value)));
            assert_eq!(t.dispatch(), Some(Sent::State));
            let report = reports.try_recv().expect("one 0x31 per change");
            assert_eq!(report[3 + 2], value);
            assert!(crc::verify(&report));
        }
        assert!(reports.try_recv().is_err());
    }

    #[test]
    fn a_short_lived_adaptive_trigger_state_is_not_coalesced() {
        // DAVE emits this transition about 12 ms apart. The former 20 ms
        // success gate sent only the cleared state, so the effect never
        // reached the physical controller.
        let (mut t, _tx, reports) = transmitter();
        t.accept(Message::Output(adaptive_triggers(0x05)));
        assert_eq!(t.dispatch(), Some(Sent::State));
        let enabled = reports.try_recv().expect("trigger enable 0x31");

        t.accept(Message::Output(adaptive_triggers(0x00)));
        assert_eq!(t.dispatch(), Some(Sent::State));
        let cleared = reports.try_recv().expect("trigger clear 0x31");

        assert_eq!(enabled[3 + 10], 0x05);
        assert_eq!(enabled[3 + 21], 0x05);
        assert_eq!(cleared[3 + 10], 0x00);
        assert_eq!(cleared[3 + 21], 0x00);
        assert!(crc::verify(&enabled));
        assert!(crc::verify(&cleared));
    }

    #[test]
    fn controller_tuning_is_applied_live_and_auto_reveals_game_state() {
        let (mut t, _tx, reports) = transmitter();
        t.accept(Message::SetSpeakerHardwareGain(99));
        t.accept(Message::Output(rumble(100)));
        t.accept(Message::SetFeedbackIntensity {
            rumble_adjustment: 100,
            trigger_adjustment: 0,
        });
        assert_eq!(t.dispatch(), Some(Sent::State));
        let overridden = reports.try_recv().expect("tuning 0x31");
        assert_eq!(overridden[3 + 37] & 0x07, 7);
        assert_eq!(overridden[3 + 2], 200);
        assert!(crc::verify(&overridden));

        t.accept(Message::SetSpeakerHardwareGain(0));
        t.accept(Message::SetFeedbackIntensity {
            rumble_adjustment: 0,
            trigger_adjustment: 0,
        });
        assert_eq!(t.dispatch(), Some(Sent::State));
        let automatic = reports.try_recv().expect("automatic 0x31");
        assert_eq!(
            automatic[3 + 37] & 0x07,
            output::DEFAULT_SET_STATE[37] & 0x07
        );
        assert_eq!(automatic[3 + 2], 100);
    }

    #[test]
    fn ready_trigger_or_rumble_state_preempts_audio() {
        let (mut t, _tx, reports) = transmitter();
        t.accept(Message::Output(rumble(0x99)));
        for _ in 0..10 {
            t.audio.push_latest(pair());
        }

        t.audio_due = None;
        t.state_due = None;
        assert_eq!(t.dispatch(), Some(Sent::State));
        assert_eq!(reports.try_recv().map(|report| report[0]), Ok(0x31));

        // Sending state opens no artificial audio delay: the already-ready
        // pair leaves on the immediately following dispatch.
        assert_eq!(t.dispatch(), Some(Sent::Audio));
        assert_eq!(reports.try_recv().map(|report| report[0]), Ok(0x39));
    }

    #[test]
    fn continuous_controller_state_cannot_starve_audio_or_coalesce_changes() {
        let (mut t, _tx, reports) = transmitter();
        for _ in 0..4 {
            t.audio.push_latest(pair());
        }

        t.accept(Message::Output(rumble(0x41)));
        t.dispatch_after_message();
        let first = reports.try_recv().expect("the first state pre-empts audio");
        assert_eq!(first[0], 0x31);
        assert_eq!(first[3 + 2], 0x41);

        t.accept(Message::Output(rumble(0x42)));
        t.dispatch_after_message();
        let audio = reports
            .try_recv()
            .expect("the already-due audio gets the next slot");
        let second = reports
            .try_recv()
            .expect("the accepted state follows before another is read");
        assert_eq!(audio[0], 0x39);
        assert_eq!(second[0], 0x31);
        assert_eq!(second[3 + 2], 0x42);
        assert!(reports.try_recv().is_err());
    }

    #[test]
    fn a_stale_pair_is_dropped_rather_than_queued() {
        let (t, _tx, _reports) = transmitter();
        for _ in 0..(MAX_QUEUE * 3) {
            t.audio.push_latest(pair());
        }
        assert_eq!(t.audio.len(), MAX_QUEUE, "the queue is a latency bound");
        assert_eq!(t.audio.dropped(), (MAX_QUEUE * 2) as u64);
    }

    #[test]
    fn an_audio_burst_cannot_hold_the_next_control_message() {
        let (mut t, tx, reports) = transmitter();
        for _ in 0..(MAX_QUEUE * 3) {
            t.audio.push_latest(pair());
        }
        tx.send(Message::Output(rumble(0x77))).unwrap();

        let control = t.inbox.try_recv().expect("control has its own queue");
        t.accept(control);
        assert_eq!(t.dispatch(), Some(Sent::State));
        let report = reports
            .try_recv()
            .expect("the following state must be preserved");
        assert_eq!(report[0], 0x31);
        assert_eq!(report[3 + 2], 0x77);

        assert_eq!(t.dispatch(), Some(Sent::Audio));
        assert_eq!(reports.try_recv().map(|report| report[0]), Ok(0x39));
    }

    #[test]
    fn one_large_pcm_burst_fits_in_the_queue() {
        // 8192 host frames are sixteen 512-frame epochs — eight report pairs.
        const BURST_EPOCHS: usize = 8192 / 512;
        let burst = BURST_EPOCHS.div_ceil(2);
        assert!(
            MAX_QUEUE >= burst,
            "the queue ({MAX_QUEUE} pairs) must hold one accepted burst ({burst} pairs)"
        );

        let (t, _tx, _reports) = transmitter();
        for _ in 0..burst {
            t.audio.push_latest(pair());
        }
        assert_eq!(t.audio.len(), burst, "a whole burst must survive intact");
    }

    #[test]
    fn audio_starts_with_the_first_complete_report() {
        let (mut t, _tx, reports) = transmitter();
        t.audio.push_latest(pair());
        assert_eq!(t.dispatch(), Some(Sent::Audio));
        assert!(t.audio.is_empty());
        assert_eq!(reports.try_recv().map(|report| report[0]), Ok(0x39));
    }

    #[test]
    fn a_failed_write_does_not_burn_a_sequence_number() {
        // The firmware allocates its transmit buffer before building, so a
        // failure never advances the counters. A gap in the sequence makes
        // the controller believe a report was lost.
        let (tx, rx) = mpsc::channel();
        let mut t = test_transmitter(Broken, rx, Arc::new(Metrics::new()));
        drop(tx);
        t.accept(Message::Output(rumble(1)));
        t.dispatch();
        assert_eq!(t.sequence, 0, "nothing left, so nothing was consumed");
        assert!(t.state_dirty, "and the change is still owed");
        assert!(
            t.next_deadline().is_some_and(|due| due > Instant::now()),
            "a dead link must be retried on a bounded cadence, not busy-looped"
        );
        assert_eq!(
            t.dispatch(),
            None,
            "the failed state write is not retried in the same slot"
        );
    }

    #[test]
    fn persistent_state_write_failure_marks_the_transmitter_dead() {
        let (tx, rx) = mpsc::channel();
        let mut t = test_transmitter(Broken, rx, Arc::new(Metrics::new()));
        drop(tx);
        t.accept(Message::Output(rumble(1)));

        for attempt in 1..=MAX_CONSECUTIVE_WRITE_FAILURES {
            t.state_due = Some(Instant::now() - Duration::from_millis(1));
            assert_eq!(t.dispatch(), Some(Sent::State));
            assert_eq!(t.consecutive_write_failures, attempt);
        }

        assert!(
            t.transport_failed,
            "a native parent must not remain healthy after its output path dies"
        );
    }

    #[test]
    fn one_success_clears_the_persistent_failure_window() {
        struct Flaky {
            remaining_failures: u32,
        }
        impl ReportSink for Flaky {
            fn send_report(&mut self, _: &[u8]) -> std::io::Result<()> {
                if self.remaining_failures == 0 {
                    Ok(())
                } else {
                    self.remaining_failures -= 1;
                    Err(std::io::Error::other("temporary failure"))
                }
            }
        }

        let (tx, rx) = mpsc::channel();
        let mut t = test_transmitter(
            Flaky {
                remaining_failures: MAX_CONSECUTIVE_WRITE_FAILURES - 1,
            },
            rx,
            Arc::new(Metrics::new()),
        );
        drop(tx);
        t.accept(Message::Output(rumble(1)));

        for _ in 0..MAX_CONSECUTIVE_WRITE_FAILURES {
            t.state_due = Some(Instant::now() - Duration::from_millis(1));
            t.dispatch();
        }

        assert_eq!(t.consecutive_write_failures, 0);
        assert!(!t.transport_failed);
        assert!(!t.state_dirty, "the successful retry delivered the state");
    }

    #[test]
    fn enabling_the_microphone_sends_one_handshake() {
        let (mut t, _tx, reports) = transmitter();
        t.accept(Message::SetMic(true));
        t.dispatch();
        let first = reports.try_recv().expect("0x32");
        assert_eq!(first[0], 0x32);
        assert_eq!(first[3], 1, "compact audio-status block");
        assert_eq!(first[4], 0x03, "microphone active");
        assert!(first[5..138].iter().all(|byte| *byte == 0));
        assert!(crc::verify(&first));

        assert!(
            t.handshake_due.is_none(),
            "an unanswered request must not reset all audio forever"
        );
        t.accept(Message::SetMic(false));
        t.dispatch();
        let off = reports.try_recv().expect("0x32 off");
        assert_eq!(off[4], 0x02);
        assert!(
            t.handshake_due.is_none(),
            "an inactive microphone needs no keepalive"
        );
    }

    #[test]
    fn microphone_source_off_suspends_and_restoring_it_resumes_a_requested_stream() {
        let (mut t, _tx, reports) = transmitter();
        t.accept(Message::SetMic(true));
        assert_eq!(t.dispatch(), Some(Sent::Handshake));
        assert_eq!(reports.try_recv().unwrap()[4], 0x03);

        t.accept(Message::SetMicrophoneSource(MicrophoneSource::Off));
        assert_eq!(t.dispatch(), Some(Sent::State));
        let off_state = reports.try_recv().unwrap();
        assert_eq!(off_state[3 + 7] & 0x03, MicrophoneSource::Off as u8);
        assert_eq!(t.dispatch(), Some(Sent::Handshake));
        assert_eq!(reports.try_recv().unwrap()[4], 0x02);

        t.accept(Message::SetMicrophoneSource(MicrophoneSource::Auto));
        assert_eq!(t.dispatch(), Some(Sent::State));
        let automatic_state = reports.try_recv().unwrap();
        assert_eq!(
            automatic_state[3 + 7],
            output::DEFAULT_SET_STATE[7],
            "automatic reveals the game-owned state"
        );
        assert_eq!(t.dispatch(), Some(Sent::Handshake));
        assert_eq!(reports.try_recv().unwrap()[4], 0x03);
    }

    #[test]
    fn restarting_the_microphone_cannot_be_cancelled_by_old_frames() {
        let (tx, rx) = mpsc::channel();
        let metrics = Arc::new(Metrics::new());
        let (reports_tx, reports) = mpsc::channel();
        let mut t = test_transmitter(Capture(reports_tx), rx, Arc::clone(&metrics));
        drop(tx);

        t.accept(Message::SetMic(true));
        t.dispatch();
        let _ = reports.try_recv();
        metrics.record_mic_frame();
        t.dispatch();

        t.accept(Message::SetMic(false));
        t.dispatch();
        let _ = reports.try_recv();

        // This is a frame already in flight from the old stream. It must not
        // make the new enable request appear answered before it leaves.
        metrics.record_mic_frame();
        t.accept(Message::SetMic(true));
        assert_eq!(t.dispatch(), Some(Sent::Handshake));
        let on = reports.try_recv().expect("fresh 0x32 on");
        assert_eq!(on[0], 0x32);
        assert_eq!(on[4], 0x03);
    }

    #[test]
    fn an_answered_handshake_is_not_repeated() {
        // Every 0x32 makes the controller re-run its audio setup, and its
        // microphone indicator pulses in step. Repeating one twice a second
        // for as long as the microphone is on is a visibly flashing light,
        // which is what copying the firmware's unconditional keepalive did.
        let (tx, rx) = mpsc::channel();
        let metrics = Arc::new(Metrics::new());
        let (reports_tx, reports) = mpsc::channel();
        let mut t = test_transmitter(Capture(reports_tx), rx, Arc::clone(&metrics));
        drop(tx);

        t.accept(Message::SetMic(true));
        t.dispatch();
        assert_eq!(reports.try_recv().map(|r| r[0]), Ok(0x32));
        assert!(
            t.handshake_due.is_none(),
            "the initial request is deliberately one-shot"
        );

        // The controller answers the only way it can: by sending audio.
        metrics.record_mic_frame();
        t.dispatch();
        assert!(t.handshake_due.is_none(), "answered, so stop asking");
        assert!(reports.try_recv().is_err(), "and nothing more goes out");
    }

    #[test]
    fn a_microphone_that_falls_silent_gets_asked_again() {
        // The retry exists for a handshake lost to a marginal link. Dropping
        // it entirely would mean a microphone that silently never starts.
        let (tx, rx) = mpsc::channel();
        let metrics = Arc::new(Metrics::new());
        let (reports_tx, reports) = mpsc::channel();
        let mut t = test_transmitter(Capture(reports_tx), rx, Arc::clone(&metrics));
        drop(tx);

        t.accept(Message::SetMic(true));
        t.dispatch();
        let _ = reports.try_recv();
        metrics.record_mic_frame();
        t.dispatch();
        assert!(t.handshake_due.is_none());

        // Frames stop. After the silence window the handshake is presumed lost.
        t.mic_last_frame = Some(Instant::now() - MIC_SILENCE - Duration::from_millis(10));
        t.dispatch();
        assert_eq!(
            reports.try_recv().map(|r| r[0]),
            Ok(0x32),
            "a stream that stopped is asked for again"
        );
        assert!(
            t.handshake_due.is_none(),
            "recovery is one-shot until another frame arrives"
        );
    }

    #[test]
    fn explicit_keepalive_still_refreshes_the_microphone() {
        let (mut t, _tx, reports) = transmitter();
        t.accept(Message::SetMic(true));
        t.accept(Message::SetKeepalive(true));
        t.dispatch();
        let _ = reports.try_recv();
        assert!(t.handshake_due.is_some());
    }

    #[test]
    fn an_idle_transmitter_has_nothing_to_do() {
        // Nothing queued, nothing dirty, microphone off: no deadline at all,
        // so the run loop blocks rather than spinning.
        let (mut t, _tx, reports) = transmitter();
        assert!(t.next_deadline().is_none());
        assert_eq!(t.dispatch(), None);
        assert!(reports.try_recv().is_err());
    }

    #[test]
    fn audio_carries_the_microphone_flag_and_the_right_block() {
        let (mut t, _tx, reports) = transmitter();
        t.accept(Message::SetMic(true));
        t.dispatch();
        let _ = reports.try_recv();

        let mut headset = pair();
        headset.headset = true;
        t.audio.push_latest(headset);
        t.audio_due = None;
        t.handshake_due = None;
        t.dispatch();

        let report = reports.try_recv().expect("0x39");
        assert_eq!(report[0], 0x39);
        assert_eq!(report.len(), AUDIO_RT_LEN);
        assert_eq!(report[9], 2, "the handshake consumes no audio slot");
        assert_eq!(report[4], 0x7F, "microphone active, 0x39 spelling");
        assert_eq!(report[140], 0xD6, "headset block, doubled");
        assert!(crc::verify(&report));
    }
}
