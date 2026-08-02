//! Turning samples into frames, and frames back into samples.
//!
//! This is the middle of the audio pipeline: native USB PCM on one side, the
//! transmitter on the other, and nothing here knows about either. PCM arrives
//! in a lock-free ring and encoded pairs leave through a preallocated bounded
//! handoff; whether the far side is a controller or a test is not this module's
//! business, which is also what makes it testable without hardware.
//!
//! It does *not* write to the controller. An earlier version did, and also
//! owned the sequence counter, the set-state block and the microphone
//! handshake — four jobs, of which only two are audio. Those moved to
//! `ds5-transport`; see `docs/ARCHITECTURE.md` for why they belong
//! together, and apart from this.

use std::sync::atomic::{AtomicBool, AtomicI16, AtomicU8, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use ds5bridge_core::protocol::output::{HAPTICS_BLOCK_LEN, SPEAKER_OPUS_LEN};
use ds5bridge_core::telemetry::Metrics;
use ds5bridge_linux_io::transport::{AudioPair, AudioQueue, Doorbell};

use crate::codec::{self, MicDecoder, SpeakerEncoder, FRAME_SAMPLES};
use crate::gain::ChannelGains;
use crate::ring::{ByteRing, MicRing, Waker};
use crate::{
    AudioOutputRoute, AudioTestMode, AudioTrim, DEFAULT_HAPTICS_GAIN_PERCENT,
    MAX_HAPTICS_GAIN_PERCENT, MIN_HAPTICS_GAIN_PERCENT,
};

/// The sink's frame layout: four channels of S16 at 48 kHz.
///
/// Speaker left and right on 0 and 1, haptics left and right on 2 and 3 — the
/// same layout a real DualSense presents over USB, where the haptic pair is
/// the *rear* channel pair. See `docs/ARCHITECTURE.md`.
pub const SINK_CHANNELS: usize = 4;

/// Host frames consumed per Opus frame.
///
/// Not 480, and this cost the project a great deal. An Opus frame holds 480
/// samples and is *encoded* at 48 kHz — so a 480-frame block looks like the
/// obvious unit, and an earlier version of this file removed the firmware's
/// 512-frame epoch and its resampler on exactly that reasoning, calling them
/// artefacts of a microcontroller that preferred a power of two.
///
/// They are not artefacts. Two independent working implementations consume
/// **512** host frames per Opus frame:
///
/// * the Pico DS5Dongle: `resampler_audio.SetRates(51200, 48000)` and
///   `Prealloc(2, 512, 480)`, feeding `ResamplePrepare(512, ...)` into
///   `ResampleOut(..., 480, ...)`, with the commit note "将 512 frames 重采样成
///   480 frames 以解决噪音问题";
/// * the Ai-M61 firmware: `resample_epoch_speaker_mono`, an exact 16/15
///   recurrence over a 512-frame epoch.
///
/// So one Opus frame is 10.667 ms of *host* time, not 10 ms, and 48 kHz of
/// input yields 93.75 frames a second rather than 100. Sending 100 overfeeds
/// the controller by 6.67%: its buffer fills at that rate and is periodically
/// flushed, which is heard as continuous chopping while every measurement on
/// the host side — PCM continuity, frame size, send jitter, queue depth, the
/// packets on the air — reads perfectly correct, because the surplus lands in
/// the one buffer nobody here can see. It also explains why raising the
/// controller's buffer helped monotonically and never sufficed: a bigger
/// reservoir takes longer to overflow at a constant fill rate.
pub const EPOCH_FRAMES: usize = 512;
pub const SINK_FRAME_BYTES: usize = EPOCH_FRAMES * SINK_CHANNELS * 2;

/// Haptics ride at 3 kHz: every sixteenth frame of the 512-frame epoch, two
/// channels of `i8`, filling the 64-byte block exactly as 32 L/R pairs.
///
/// 3 kHz rather than 3.2, for the same reason the epoch is 512 rather than
/// 480. Both references say so directly: the Pico resamples the haptic pair
/// with `SetRates(48000, 3000)`, and SAxense paces a 64-byte block at
/// `64 / (3000 * 2)` = 10.667 ms. An earlier version here derived the factor
/// from the 480-sample Opus frame instead and produced 3.2 kHz — the same
/// 16/15 error as the speaker path, and audible in the actuators on its own.
const HAPTICS_DECIMATION: usize = EPOCH_FRAMES / (HAPTICS_BLOCK_LEN / 2);

/// Beyond this the oldest PCM has missed its moment.
///
/// This is a *latency* bound, but it also has to tolerate a large producer
/// burst after userspace scheduling stalls. Twenty-four epochs cover 256 ms;
/// data older than that has missed its playback moment.
///
/// A first version set this to 4 and treated everything above it as stale,
/// which discarded thirteen frames out of every seventeen the moment the graph
/// moved to a large quantum — a 76% drop rate, and audible.
const MAX_BACKLOG_FRAMES: usize = 24;

/// One pair of generated test frames per controller playback interval.
fn test_interval() -> Duration {
    Duration::from_micros(u64::from(crate::DEFAULT_AUDIO_INTERVAL_US))
}

const MELODY_QUARTER_SAMPLES: u32 = codec::SAMPLE_RATE * 3 / 10;
const MELODY_GAP_SAMPLES: u32 = codec::SAMPLE_RATE / 50;
const MELODY_ENVELOPE_SAMPLES: u32 = codec::SAMPLE_RATE / 200;

/// "Twinkle, Twinkle, Little Star", followed by one beat of silence before
/// looping. Durations are quarter-note units.
const MELODY: &[(f32, u8)] = &[
    (261.63, 1),
    (261.63, 1),
    (392.00, 1),
    (392.00, 1),
    (440.00, 1),
    (440.00, 1),
    (392.00, 2),
    (349.23, 1),
    (349.23, 1),
    (329.63, 1),
    (329.63, 1),
    (293.66, 1),
    (293.66, 1),
    (261.63, 2),
    (392.00, 1),
    (392.00, 1),
    (349.23, 1),
    (349.23, 1),
    (329.63, 1),
    (329.63, 1),
    (293.66, 2),
    (392.00, 1),
    (392.00, 1),
    (349.23, 1),
    (349.23, 1),
    (329.63, 1),
    (329.63, 1),
    (293.66, 2),
    (261.63, 1),
    (261.63, 1),
    (392.00, 1),
    (392.00, 1),
    (440.00, 1),
    (440.00, 1),
    (392.00, 2),
    (349.23, 1),
    (349.23, 1),
    (329.63, 1),
    (329.63, 1),
    (293.66, 1),
    (293.66, 1),
    (261.63, 2),
    (0.0, 1),
];

#[derive(Default)]
struct Melody {
    note: usize,
    sample: u32,
    phase: f32,
}

impl Melody {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn next(&mut self, amplitude: f32) -> i16 {
        use std::f32::consts::TAU;

        let (frequency, beats) = MELODY[self.note];
        let duration = MELODY_QUARTER_SAMPLES * u32::from(beats);
        let sounding = frequency > 0.0 && self.sample < duration.saturating_sub(MELODY_GAP_SAMPLES);
        let envelope = if sounding {
            let remaining = duration - MELODY_GAP_SAMPLES - self.sample;
            let attack = (self.sample as f32 / MELODY_ENVELOPE_SAMPLES as f32).min(1.0);
            let release = (remaining as f32 / MELODY_ENVELOPE_SAMPLES as f32).min(1.0);
            attack.min(release)
        } else {
            0.0
        };
        let value = (self.phase.sin() * amplitude * envelope) as i16;
        if sounding {
            self.phase = (self.phase + TAU * frequency / codec::SAMPLE_RATE as f32) % TAU;
        }

        self.sample += 1;
        if self.sample >= duration {
            self.note = (self.note + 1) % MELODY.len();
            self.sample = 0;
            self.phase = 0.0;
        }
        value
    }
}

/// State the input hot path shares with the audio pipeline, all lock-free.
pub struct Shared {
    /// Microphone Opus frames, pushed by the input pump.
    pub mic: MicRing,
    /// The input payload's status byte 53. Written by the hot path with one
    /// relaxed store per report; bit 0 is the headset jack.
    pub jack: AtomicU8,
    /// The microphone decoder's doorbell, rung after a push to `mic`.
    ///
    /// Without it the engine learns about microphone frames only when
    /// something else wakes it, which with nothing playing is its 200 ms
    /// shutdown bound: five wakes a second against a ring holding eight
    /// frames is forty frames a second through a hundred-frame stream. That
    /// was measured, at exactly 40/s, before this existed.
    ///
    pub mic_waker: Arc<Waker>,
    /// Microphone calibration is read by its dedicated decoder thread. A trim
    /// change is rare; every frame only pays one relaxed atomic load.
    microphone_trim_mb: AtomicI16,
}

impl Shared {
    pub fn new() -> Self {
        Shared {
            // The controller sends one microphone frame per 10 ms; eight slots
            // is 80 ms of tolerance for a scheduler hiccup on our side. It is
            // only that small because `waker` empties it promptly.
            mic: MicRing::new(8),
            jack: AtomicU8::new(0),
            mic_waker: Arc::new(Waker::default()),
            microphone_trim_mb: AtomicI16::new(0),
        }
    }

    pub fn headphones_connected(&self) -> bool {
        self.jack.load(Ordering::Relaxed) & 0x01 != 0
    }

    pub(crate) fn set_microphone_trim(&self, millibels: i16) {
        self.microphone_trim_mb.store(
            millibels.clamp(crate::MIN_TRIM_MILLIBELS, crate::MAX_TRIM_MILLIBELS),
            Ordering::Relaxed,
        );
        self.mic_waker.wake();
    }

    fn microphone_trim(&self) -> i16 {
        self.microphone_trim_mb.load(Ordering::Relaxed)
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

/// What the control plane can ask the engine to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Select where audible audio is sent; HD haptics remain independent.
    OutputRoute(AudioOutputRoute),
    /// Enable or silence the two actuator channels.
    Haptics(bool),
    /// Master actuator gain in percent, applied after per-channel trim.
    HapticsGain(u16),
    /// Follow the USB playback alternate setting without changing the user's
    /// speaker preference. Going idle discards partial old epochs.
    HostPlayback(bool),
    /// Replace the optional DS5Bridge calibration. All-zero is exact unity.
    Trim(AudioTrim),
    /// Exercise exactly one generated audio path, or stop the test.
    Test(AudioTestMode),
}

/// Encodes application audio into frame pairs.
pub struct Engine {
    audio: Arc<AudioQueue>,
    transmitter_waker: Arc<Doorbell>,
    /// Engine controls stay on their own channel so codec state never crosses
    /// into the controller-output scheduler.
    speaker_switch: Receiver<Command>,
    shared: Arc<Shared>,
    metrics: Arc<Metrics>,
    /// Application audio for the controller, four-channel interleaved S16.
    speaker_pcm: Arc<ByteRing>,

    encoder: Option<SpeakerEncoder>,

    output_route: AudioOutputRoute,
    haptics_enabled: bool,
    host_playback_active: bool,
    trim: AudioTrim,
    haptics_gain_percent: u16,
    gains: ChannelGains,
    /// Generated tests have no ALSA producer to pace them, so the engine owns
    /// both their musical position and their next report deadline.
    test_mode: AudioTestMode,
    melody: Melody,
    test_due: Option<std::time::Instant>,
    /// The first frame of a pair, waiting for its partner.
    pending: Option<([u8; SPEAKER_OPUS_LEN], [u8; HAPTICS_BLOCK_LEN])>,

    /// DS5_CODEC_DEBUG=1: what the controller actually sends, and what the
    /// codecs actually cost. Both were documented from the firmware's source
    /// rather than from this link.
    debug: Option<CodecDebug>,
}

#[derive(Default)]
struct CodecDebug {
    since: Option<std::time::Instant>,
    encode_ns: Vec<u64>,
    /// Distinct values of the byte the jack state is read from. A stable
    /// value with bit 0 clear is a jack byte with nothing plugged in; a value
    /// wandering over a low nibble would mean we were reading battery
    /// capacity one byte away.
    jack: std::collections::BTreeSet<u8>,

    // What the PCM itself looks like, before the encoder sees it. Report
    // rates being correct says nothing about the content, and a stutter with
    // a correct rate has to be a content fault.
    /// Frames popped from the ring this second. Should be 100.
    frames: u32,
    /// Frames whose speaker channels are entirely zero — a gap arriving as
    /// silence rather than as a missing frame.
    silent: u32,
    /// Joins between consecutive frames where the waveform jumps. A
    /// continuous signal steps by a little; a dropped or repeated chunk steps
    /// by a lot, and that step is what a click is.
    joins: u32,
    breaks: u32,
    worst_join: i32,
    /// Samples at or near full scale — what clipping sounds like.
    clipped: u32,
    /// Last speaker sample of the previous frame, to measure the join.
    tail: Option<i16>,

    // The same inspection again, but on the far side of the codec.
    //
    // Everything measured so far looked at the PCM going *in*. That says
    // nothing about what comes out: a stream that encodes without error can
    // still decode to something chopped, and the controller only ever sees
    // the decoded side. This closes that gap by decoding our own frames back
    // and looking at the result exactly as if it were the input.
    loopback: Option<Box<crate::codec::MicDecoder>>,
    lb_tail: Option<i16>,
    lb_joins: u32,
    lb_breaks: u32,
    lb_worst: i32,
    lb_silent: u32,
    lb_fail: u32,
}

impl CodecDebug {
    /// Look at one frame of speaker PCM the way an ear would: is it there, is
    /// it continuous with the frame before it, and is it in range?
    fn inspect(&mut self, stereo: &[i16; FRAME_SAMPLES * 2]) {
        self.frames += 1;
        let left = || stereo.iter().step_by(2);
        if left().all(|sample| *sample == 0) {
            self.silent += 1;
        }
        self.clipped += left().filter(|s| s.unsigned_abs() > 32_000).count() as u32;

        let head = stereo[0];
        if let Some(tail) = self.tail {
            // Compare the join between frames against the largest step *inside*
            // this frame. A signal that steps by more at its seam than it ever
            // does internally has a discontinuity there, whatever its content.
            let inside = left()
                .zip(left().skip(1))
                .map(|(a, b)| (*b as i32 - *a as i32).abs())
                .max()
                .unwrap_or(0);
            let join = (head as i32 - tail as i32).abs();
            self.joins += 1;
            if join > inside.max(1500) * 2 {
                self.breaks += 1;
            }
            self.worst_join = self.worst_join.max(join);
        }
        self.tail = Some(stereo[stereo.len() - 2]);
    }

    /// Decode a frame we just encoded and inspect the result the same way.
    fn inspect_encoded(&mut self, packet: &[u8]) {
        let decoder = self
            .loopback
            .get_or_insert_with(|| Box::new(crate::codec::MicDecoder::new().expect("decoder")));
        let mut pcm = [0i16; FRAME_SAMPLES];
        let samples = match decoder.decode_slice(packet, &mut pcm) {
            Ok(samples) => samples,
            Err(_) => {
                self.lb_fail += 1;
                return;
            }
        };
        let heard = &pcm[..samples];
        if heard.iter().all(|sample| *sample == 0) {
            self.lb_silent += 1;
        }
        let head = *heard.first().unwrap_or(&0);
        if let Some(tail) = self.lb_tail {
            let inside = heard
                .windows(2)
                .map(|pair| (pair[1] as i32 - pair[0] as i32).abs())
                .max()
                .unwrap_or(0);
            let join = (head as i32 - tail as i32).abs();
            self.lb_joins += 1;
            if join > inside.max(1500) * 2 {
                self.lb_breaks += 1;
            }
            self.lb_worst = self.lb_worst.max(join);
        }
        self.lb_tail = heard.last().copied();
    }

    fn flush(&mut self, now: std::time::Instant) {
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < Duration::from_secs(1) {
            return;
        }
        let stat = |samples: &mut Vec<u64>| {
            if samples.is_empty() {
                return "-".to_string();
            }
            samples.sort_unstable();
            let at = |q: f64| samples[((samples.len() - 1) as f64 * q) as usize] / 1000;
            format!("p50 {}us p99 {}us max {}us", at(0.5), at(0.99), at(1.0))
        };
        eprintln!(
            "[codec] encode {} | jack {:02X?}",
            stat(&mut self.encode_ns),
            self.jack
        );
        eprintln!(
            "[pcm]   frames {:3}/s  silent {:3}  breaks {:3}/{:<4} worst {:6}  clipped {}",
            self.frames, self.silent, self.breaks, self.joins, self.worst_join, self.clipped
        );
        eprintln!(
            "[opus]  解回来: breaks {:3}/{:<4} worst {:6}  silent {:3}  decode_fail {}",
            self.lb_breaks, self.lb_joins, self.lb_worst, self.lb_silent, self.lb_fail
        );
        *self = CodecDebug {
            since: Some(now),
            tail: self.tail,
            loopback: self.loopback.take(),
            lb_tail: self.lb_tail,
            ..Default::default()
        };
    }
}

impl Engine {
    pub fn new(
        audio: Arc<AudioQueue>,
        transmitter_waker: Arc<Doorbell>,
        speaker_switch: Receiver<Command>,
        shared: Arc<Shared>,
        metrics: Arc<Metrics>,
        speaker_pcm: Arc<ByteRing>,
    ) -> Result<Self, codec::Error> {
        Ok(Engine {
            audio,
            transmitter_waker,
            speaker_switch,
            shared,
            metrics,
            speaker_pcm,
            encoder: Some(SpeakerEncoder::new()?),
            output_route: AudioOutputRoute::Auto,
            haptics_enabled: true,
            // The engine is also used without the native gadget in unit and
            // diagnostic fixtures. A live session immediately replaces this
            // with the kernel's initial UAC snapshot before USB connects.
            host_playback_active: true,
            trim: AudioTrim::UNITY,
            haptics_gain_percent: DEFAULT_HAPTICS_GAIN_PERCENT,
            gains: ChannelGains::default(),
            test_mode: AudioTestMode::Off,
            melody: Melody::default(),
            test_due: None,
            pending: None,
            debug: std::env::var_os("DS5_CODEC_DEBUG").map(|_| CodecDebug::default()),
        })
    }

    pub fn set_output_route(&mut self, route: AudioOutputRoute) {
        self.output_route = route;
        self.pending = None;
        if route == AudioOutputRoute::Off && !self.haptics_enabled {
            self.drain_stale_pcm();
        }
    }

    pub fn set_haptics(&mut self, enabled: bool) {
        self.haptics_enabled = enabled;
        self.pending = None;
        if !enabled && self.output_route == AudioOutputRoute::Off {
            self.drain_stale_pcm();
        }
    }

    fn set_haptics_gain(&mut self, percent: u16) {
        self.haptics_gain_percent =
            percent.clamp(MIN_HAPTICS_GAIN_PERCENT, MAX_HAPTICS_GAIN_PERCENT);
        self.gains = ChannelGains::new(self.trim, self.haptics_gain_percent);
    }

    fn set_trim(&mut self, trim: AudioTrim) {
        self.trim = trim.clamped();
        self.gains = ChannelGains::new(self.trim, self.haptics_gain_percent);
    }

    fn output_headset(&self) -> Option<bool> {
        match self.output_route {
            AudioOutputRoute::Auto => Some(self.shared.headphones_connected()),
            AudioOutputRoute::BuiltIn => Some(false),
            AudioOutputRoute::Headset => Some(true),
            AudioOutputRoute::Off => None,
        }
    }

    /// Run until `stop` is set.
    ///
    /// Waits on the PCM ring rather than polling a clock. The transmitter owns
    /// the cadence at which frames reach the controller; this side only has to
    /// keep up, and it does so about fifty times faster than real time.
    pub fn run(&mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            while let Ok(command) = self.speaker_switch.try_recv() {
                match command {
                    Command::OutputRoute(route) => self.set_output_route(route),
                    Command::Haptics(enabled) => self.set_haptics(enabled),
                    Command::HapticsGain(percent) => self.set_haptics_gain(percent),
                    Command::HostPlayback(active) => {
                        self.host_playback_active = active;
                        if !active {
                            self.drain_stale_pcm();
                        }
                    }
                    Command::Trim(trim) => self.set_trim(trim),
                    Command::Test(mode) => self.set_test_mode(mode),
                }
            }
            let worked = self.pump_speaker();
            let jack = self.shared.jack.load(Ordering::Relaxed);
            if let Some(debug) = self.debug.as_mut() {
                debug.jack.insert(jack);
                debug.flush(std::time::Instant::now());
            }
            if !worked {
                // Nothing to do. The wait is bounded so a stop is noticed; it
                // is not a poll interval, and an idle engine wakes five times
                // a second rather than five hundred. A running generated test
                // is the one thing this side paces itself, so it gets a wait
                // short enough to keep its cadence.
                let bound = match self.test_due {
                    Some(due) => due.saturating_duration_since(std::time::Instant::now()),
                    None => Duration::from_millis(200),
                };
                std::thread::park_timeout(bound);
            }
        }
    }

    /// Encode whatever PCM is waiting. Returns whether anything was done.
    pub fn pump_speaker(&mut self) -> bool {
        // A generated test displaces application audio rather than mixing
        // with it: the point is to isolate one path, not hear the mixture.
        if self.test_mode != AudioTestMode::Off {
            return self.pump_test();
        }
        if self.encoder.is_none() {
            return false;
        }
        if self.output_route == AudioOutputRoute::Off && !self.haptics_enabled {
            self.drain_stale_pcm();
            return false;
        }
        if !self.host_playback_active {
            self.drain_stale_pcm();
            return false;
        }

        // Past the latency bound the oldest frames are genuinely stale: their
        // moment has gone, and playing them late is worse than not playing
        // them. A deliberate drop is not an error, so it is not counted as
        // one; the ring keeps its own tally.
        let mut stale = [0u8; SINK_FRAME_BYTES];
        while self.speaker_pcm.len() > MAX_BACKLOG_FRAMES * SINK_FRAME_BYTES {
            if !self.speaker_pcm.pop(&mut stale) {
                break;
            }
        }

        let output_headset = self.output_headset();
        let headphones = output_headset.unwrap_or(false);
        let mut frame = [0u8; SINK_FRAME_BYTES];
        let mut worked = false;

        // Bounded per pass so a burst cannot postpone speaker-control changes,
        // but generous enough that one large-quantum callback drains over a
        // handful of passes. Microphone decoding owns another worker entirely.
        for _ in 0..8 {
            if !self.speaker_pcm.pop(&mut frame) {
                break;
            }
            worked = true;

            let mut epoch = [0i16; EPOCH_FRAMES * 2];
            let mut haptics = [0u8; HAPTICS_BLOCK_LEN];
            split_channels(&frame, &mut epoch, &mut haptics, self.gains);
            gate_output_channels(
                &mut epoch,
                &mut haptics,
                output_headset.is_some(),
                self.haptics_enabled,
            );
            if output_headset == Some(false) {
                route_builtin_speaker(&mut epoch);
            }

            // 512 host frames become the 480 an Opus frame holds. Without
            // this the controller is fed 6.67% more audio than it plays.
            let mut stereo = [0i16; FRAME_SAMPLES * 2];
            resample_epoch(&epoch, &mut stereo);

            if let Some(debug) = self.debug.as_mut() {
                debug.inspect(&stereo);
            }

            let mut opus = [0u8; SPEAKER_OPUS_LEN];
            let started = self.debug.is_some().then(std::time::Instant::now);
            // The borrow is scoped to the encode so the pairing below can take
            // `&mut self` again. The jack decides the channel count, and the
            // hot path keeps it current, so this follows a headset being
            // plugged in without anything having to notice the event.
            let encoded = match self.encoder.as_mut() {
                Some(encoder) => {
                    let _ = encoder.set_stereo(headphones);
                    encoder.encode(&stereo, &mut opus)
                }
                None => return worked,
            };
            if let (Some(debug), Some(started)) = (self.debug.as_mut(), started) {
                debug.encode_ns.push(started.elapsed().as_nanos() as u64);
            }
            if encoded.is_err() {
                self.metrics.record_audio_error();
                continue;
            }
            if let Some(debug) = self.debug.as_mut() {
                debug.inspect_encoded(&opus);
            }

            self.emit(opus, haptics, headphones);
        }
        worked
    }

    fn set_test_mode(&mut self, mode: AudioTestMode) {
        if self.test_mode == mode {
            return;
        }
        self.test_mode = mode;
        self.melody.reset();
        self.test_due = (mode != AudioTestMode::Off).then(std::time::Instant::now);
        // Stop must not leave already-generated reports sounding, and normal
        // playback captured while a test ran is too old to resume afterward.
        self.audio.clear();
        self.drain_stale_pcm();
    }

    /// Generate two melody epochs per pass, matching the report pairing used
    /// by application audio. The two modes deliberately bypass the ordinary
    /// route toggles so each button can prove its physical path in isolation.
    fn pump_test(&mut self) -> bool {
        // One pair per two host epochs, the same cadence as application audio.
        let now = std::time::Instant::now();
        let due = *self.test_due.get_or_insert(now);
        if now < due {
            return false;
        }
        self.test_due = Some(due + test_interval());

        for _ in 0..2 {
            let mut epoch = [0i16; EPOCH_FRAMES * 2];
            let mut haptics = [0u8; HAPTICS_BLOCK_LEN];
            self.synthesise_test(&mut epoch, &mut haptics);
            for pair in epoch.chunks_exact_mut(2) {
                pair[0] = self.gains.speaker_left(pair[0]);
                pair[1] = self.gains.speaker_right(pair[1]);
            }
            for pair in haptics.chunks_exact_mut(2) {
                pair[0] = self.gains.haptics_left_i8(pair[0] as i8) as u8;
                pair[1] = self.gains.haptics_right_i8(pair[1] as i8) as u8;
            }
            let mut stereo = [0i16; FRAME_SAMPLES * 2];
            resample_epoch(&epoch, &mut stereo);
            if let Some(debug) = self.debug.as_mut() {
                debug.inspect(&stereo);
            }

            let mut opus = [0u8; SPEAKER_OPUS_LEN];
            let started = self.debug.is_some().then(std::time::Instant::now);
            let encoded = match self.encoder.as_mut() {
                Some(encoder) => {
                    // The speaker test always targets the built-in mono path.
                    let _ = encoder.set_stereo(false);
                    encoder.encode(&stereo, &mut opus)
                }
                None => return false,
            };
            if let (Some(debug), Some(started)) = (self.debug.as_mut(), started) {
                debug.encode_ns.push(started.elapsed().as_nanos() as u64);
            }
            if encoded.is_err() {
                self.metrics.record_audio_error();
                continue;
            }
            if let Some(debug) = self.debug.as_mut() {
                debug.inspect_encoded(&opus);
            }
            self.emit(opus, haptics, false);
        }
        true
    }

    /// Frames leave in pairs: one `0x39` carries two of them, for the same
    /// three Bluetooth baseband slots a single-frame report would cost.
    fn emit(
        &mut self,
        opus: [u8; SPEAKER_OPUS_LEN],
        haptics: [u8; HAPTICS_BLOCK_LEN],
        headset: bool,
    ) {
        match self.pending.take() {
            None => self.pending = Some((opus, haptics)),
            Some((first_opus, first_haptics)) => {
                let pair = AudioPair {
                    opus: [first_opus, opus],
                    haptics: [first_haptics, haptics],
                    headset,
                };
                if self.audio.push_latest(pair) {
                    self.metrics.record_audio_error();
                }
                self.transmitter_waker.wake();
            }
        }
    }

    /// One 512-frame epoch of the selected path. Both modes advance the same
    /// melody at the same 48 kHz timeline; the haptics path samples it at the
    /// controller's native 3 kHz block rate.
    fn synthesise_test(
        &mut self,
        stereo: &mut [i16; EPOCH_FRAMES * 2],
        haptics: &mut [u8; HAPTICS_BLOCK_LEN],
    ) {
        for index in 0..EPOCH_FRAMES {
            let amplitude = match self.test_mode {
                AudioTestMode::Speaker => 8_000.0,
                AudioTestMode::Haptics => 18_000.0,
                AudioTestMode::Off => 0.0,
            };
            let value = self.melody.next(amplitude);
            match self.test_mode {
                AudioTestMode::Speaker => {
                    stereo[index * 2] = value;
                    stereo[index * 2 + 1] = value;
                }
                AudioTestMode::Haptics if index % HAPTICS_DECIMATION == 0 => {
                    let pair = index / HAPTICS_DECIMATION * 2;
                    let value = haptic_i8(value) as u8;
                    haptics[pair] = value;
                    haptics[pair + 1] = value;
                }
                AudioTestMode::Haptics | AudioTestMode::Off => {}
            }
        }
    }

    /// Discard buffered PCM so a re-enabled speaker starts from now rather
    /// than replaying half a second of stale audio.
    fn drain_stale_pcm(&mut self) {
        let mut scratch = [0u8; SINK_FRAME_BYTES];
        while self.speaker_pcm.pop_up_to(&mut scratch) != 0 {}
        self.pending = None;
    }
}

#[derive(Default)]
struct MicrophoneDebug {
    since: Option<std::time::Instant>,
    toc: std::collections::BTreeSet<u8>,
    samples: std::collections::BTreeSet<usize>,
    decode_ns: Vec<u64>,
    dumped: bool,
}

impl MicrophoneDebug {
    fn flush(&mut self, now: std::time::Instant) {
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < Duration::from_secs(1) {
            return;
        }
        self.decode_ns.sort_unstable();
        let timing = if self.decode_ns.is_empty() {
            "-".to_string()
        } else {
            let at =
                |q: f64| self.decode_ns[((self.decode_ns.len() - 1) as f64 * q) as usize] / 1000;
            format!("p50 {}us p99 {}us max {}us", at(0.5), at(0.99), at(1.0))
        };
        eprintln!(
            "[mic-codec] toc {:02X?} samples {:?} decode {}",
            self.toc, self.samples, timing
        );
        *self = Self {
            since: Some(now),
            dumped: self.dumped,
            ..Default::default()
        };
    }
}

/// Decodes controller microphone Opus on a core independent from speaker
/// encoding and Bluetooth output.
pub(crate) struct MicrophoneEngine {
    shared: Arc<Shared>,
    metrics: Arc<Metrics>,
    mic_pcm: Arc<ByteRing>,
    decoder: MicDecoder,
    gain_mb: i16,
    gains: ChannelGains,
    debug: Option<MicrophoneDebug>,
}

impl MicrophoneEngine {
    pub(crate) fn new(
        shared: Arc<Shared>,
        metrics: Arc<Metrics>,
        mic_pcm: Arc<ByteRing>,
    ) -> Result<Self, codec::Error> {
        ds5bridge_core::diagnostic::record(
            "audio",
            format_args!("microphone_channel aux={}", codec::MIC_AUX_CHANNEL),
        );
        let gain_mb = shared.microphone_trim();
        Ok(Self {
            shared,
            metrics,
            mic_pcm,
            decoder: MicDecoder::new()?,
            gain_mb,
            gains: ChannelGains::new(
                AudioTrim {
                    microphone_mb: gain_mb,
                    ..AudioTrim::UNITY
                },
                DEFAULT_HAPTICS_GAIN_PERCENT,
            ),
            debug: std::env::var_os("DS5_CODEC_DEBUG").map(|_| MicrophoneDebug::default()),
        })
    }

    pub(crate) fn run(&mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            let worked = self.pump();
            if let Some(debug) = self.debug.as_mut() {
                debug.flush(std::time::Instant::now());
            }
            if !worked {
                std::thread::park_timeout(Duration::from_millis(200));
            }
        }
    }

    /// Decode all microphone frames currently waiting.
    pub(crate) fn pump(&mut self) -> bool {
        let gain_mb = self.shared.microphone_trim();
        if gain_mb != self.gain_mb {
            self.gain_mb = gain_mb;
            self.gains = ChannelGains::new(
                AudioTrim {
                    microphone_mb: gain_mb,
                    ..AudioTrim::UNITY
                },
                DEFAULT_HAPTICS_GAIN_PERCENT,
            );
        }

        let mut frame = [0u8; ds5bridge_core::protocol::MIC_OPUS_FRAME_LEN];
        let mut pcm = [0i16; FRAME_SAMPLES];
        let mut bytes = [0u8; FRAME_SAMPLES * 2];
        let mut worked = false;

        while self.shared.mic.pop(&mut frame) {
            worked = true;
            let started = self.debug.is_some().then(std::time::Instant::now);
            let decoded = self.decoder.decode(&frame, &mut pcm);
            if let (Some(debug), Some(started)) = (self.debug.as_mut(), started) {
                debug.decode_ns.push(started.elapsed().as_nanos() as u64);
                debug.toc.insert(frame[0]);
                if let Ok(samples) = decoded {
                    debug.samples.insert(samples);
                }
                if !debug.dumped {
                    debug.dumped = true;
                    let hex: Vec<String> =
                        frame.iter().map(|byte| format!("0x{byte:02x}")).collect();
                    eprintln!("[mic-codec] captured frame: [{}]", hex.join(", "));
                }
            }
            // A malformed or lost frame becomes Opus concealment rather than a
            // hard hole in the host stream.
            let samples = match decoded {
                Ok(samples) => Some(samples),
                Err(_) => {
                    self.metrics.record_audio_error();
                    self.decoder.conceal(&mut pcm).ok()
                }
            };
            if let Some(samples) = samples {
                for sample in &mut pcm[..samples] {
                    *sample = self.gains.microphone(*sample);
                }
                for (index, sample) in pcm[..samples].iter().enumerate() {
                    bytes[index * 2..index * 2 + 2].copy_from_slice(&sample.to_le_bytes());
                }
                self.mic_pcm.push(&bytes[..samples * 2]);
                self.metrics
                    .record_mic_decoded(codec::peak(&pcm[..samples]));
            }
        }
        worked
    }
}

/// Compress a 512-frame epoch of stereo into the 480 samples an Opus frame
/// holds — the 16/15 conversion both reference implementations perform.
///
/// The recurrence is the firmware's (`resample_epoch_speaker_mono`), ported
/// rather than reinvented: for output frame `n` the source position is
/// `n * 512 / 480`, and carrying `frac` avoids a divide per sample. `frac +
/// 512` always lands in `[512, 991]`, so the source advances by exactly one or
/// two frames and the branch is exhaustive. Rounding is symmetric, matching
/// the firmware's `+/- 240` before the divide, so the two produce the same
/// bytes for the same input.
///
/// The firmware additionally swaps left and right here (`channel ^ 1`), which
/// is a correction for its own USB channel order and is deliberately not
/// carried over: our sink already delivers FL then FR.
fn resample_epoch(src: &[i16; EPOCH_FRAMES * 2], dst: &mut [i16; FRAME_SAMPLES * 2]) {
    let mut source = 0usize;
    let mut frac = 0usize;
    for out in 0..FRAME_SAMPLES {
        for channel in 0..2 {
            let a = src[source * 2 + channel] as i32;
            // The last output frame can point at the final source frame, so
            // the successor is clamped rather than read past the end.
            let next = (source + 1).min(EPOCH_FRAMES - 1);
            let b = src[next * 2 + channel] as i32;
            let mut delta = (b - a) * frac as i32;
            delta += if delta >= 0 {
                FRAME_SAMPLES as i32 / 2
            } else {
                -(FRAME_SAMPLES as i32 / 2)
            };
            dst[out * 2 + channel] =
                (a + delta / FRAME_SAMPLES as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
        frac += EPOCH_FRAMES;
        if frac >= 2 * FRAME_SAMPLES {
            source += 2;
            frac -= 2 * FRAME_SAMPLES;
        } else {
            source += 1;
            frac -= FRAME_SAMPLES;
        }
    }
}

/// Split one interleaved 4-channel frame into the stereo speaker pair and the
/// decimated haptics block.
///
/// Haptics decimate to 3 kHz signed 8-bit, scaled `sample * 127 / 32768` —
/// the firmware's `haptic_pcm16_to_i8` at unity gain. Its fixed-point rounding
/// carries no wire meaning, because nothing downstream inspects sample values.
fn split_channels(
    frame: &[u8; SINK_FRAME_BYTES],
    stereo: &mut [i16; EPOCH_FRAMES * 2],
    haptics: &mut [u8; HAPTICS_BLOCK_LEN],
    gains: ChannelGains,
) {
    for index in 0..EPOCH_FRAMES {
        let base = index * SINK_CHANNELS * 2;
        let sample = |channel: usize| {
            i16::from_le_bytes([frame[base + channel * 2], frame[base + channel * 2 + 1]])
        };
        stereo[index * 2] = gains.speaker_left(sample(0));
        stereo[index * 2 + 1] = gains.speaker_right(sample(1));

        if index % HAPTICS_DECIMATION == 0 {
            let pair = (index / HAPTICS_DECIMATION) * 2;
            if pair + 1 < HAPTICS_BLOCK_LEN {
                haptics[pair] = haptic_i8(gains.haptics_left(sample(2))) as u8;
                haptics[pair + 1] = haptic_i8(gains.haptics_right(sample(3))) as u8;
            }
        }
    }
}

fn haptic_i8(sample: i16) -> i8 {
    ((sample as i32 * 127) / 32768).clamp(-128, 127) as i8
}

fn gate_output_channels(
    audible: &mut [i16],
    haptics: &mut [u8],
    audible_enabled: bool,
    haptics_enabled: bool,
) {
    if !audible_enabled {
        audible.fill(0);
    }
    if !haptics_enabled {
        haptics.fill(0);
    }
}

/// Match the native DualSense UCM route for the built-in mono speaker.
///
/// Linux maps the mono stream to raw playback channel 1 (`Channel0 1`) and
/// leaves channel 0 silent. Letting a stereo Opus encoder force those two
/// channels to mono averages signal with silence and loses 6.02 dB. Duplicating
/// the controller's actual speaker channel preserves its amplitude without
/// applying gain. Headset playback never passes through this function.
fn route_builtin_speaker(stereo: &mut [i16]) {
    debug_assert_eq!(stereo.len() % 2, 0);
    for frame in stereo.chunks_exact_mut(2) {
        frame[0] = frame[1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn engine() -> (
        Engine,
        Arc<AudioQueue>,
        Arc<Shared>,
        Arc<ByteRing>,
        Arc<ByteRing>,
    ) {
        let (_switch_tx, switch_rx) = mpsc::channel();
        let audio = Arc::new(AudioQueue::new());
        let transmitter_waker = Arc::new(Doorbell::default());
        let shared = Arc::new(Shared::new());
        // Sized as production sizes them: one maximum-quantum callback is a
        // single 64 KiB chunk, and a ring smaller than one chunk rejects every
        // chunk whole. A test double smaller than the real thing tests a
        // system nobody runs.
        let speaker = Arc::new(ByteRing::new(256 * 1024));
        let mic = Arc::new(ByteRing::new(64 * 1024));
        let engine = Engine::new(
            Arc::clone(&audio),
            transmitter_waker,
            switch_rx,
            Arc::clone(&shared),
            Arc::new(Metrics::new()),
            Arc::clone(&speaker),
        )
        .expect("test codecs must initialize");
        (engine, audio, shared, speaker, mic)
    }

    fn tone_frame() -> [u8; SINK_FRAME_BYTES] {
        let mut frame = [0u8; SINK_FRAME_BYTES];
        for index in 0..FRAME_SAMPLES {
            let value = if index % 2 == 0 { 9000i16 } else { -9000 };
            let base = index * SINK_CHANNELS * 2;
            frame[base..base + 2].copy_from_slice(&value.to_le_bytes());
            frame[base + 2..base + 4].copy_from_slice(&value.to_le_bytes());
        }
        frame
    }

    #[test]
    fn frames_leave_in_pairs_and_never_alone() {
        // One 0x39 carries two 10 ms frames. A single frame must wait for its
        // partner rather than being sent in a report of its own.
        let (mut engine, outbox, _, speaker, _) = engine();
        assert!(speaker.push(&tone_frame()));
        engine.pump_speaker();
        assert!(outbox.is_empty(), "one frame is not a pair");

        assert!(speaker.push(&tone_frame()));
        engine.pump_speaker();
        assert!(outbox.pop().is_some());
    }

    #[test]
    fn the_jack_chooses_the_destination_of_every_pair() {
        let (mut engine, outbox, shared, speaker, _) = engine();
        shared.jack.store(0x01, Ordering::Relaxed); // headphones present
        for _ in 0..2 {
            speaker.push(&tone_frame());
        }
        engine.pump_speaker();
        let pair = outbox.pop().expect("expected a pair");
        assert!(pair.headset, "a plugged headset routes to the jack");
    }

    #[test]
    fn audible_output_and_haptics_are_gated_independently() {
        let mut audible = [100i16, -100];
        let mut haptics = [0x11u8, 0x22];
        gate_output_channels(&mut audible, &mut haptics, false, true);
        assert_eq!(audible, [0, 0]);
        assert_eq!(haptics, [0x11, 0x22]);

        let mut audible = [100i16, -100];
        let mut haptics = [0x11u8, 0x22];
        gate_output_channels(&mut audible, &mut haptics, true, false);
        assert_eq!(audible, [100, -100]);
        assert_eq!(haptics, [0, 0]);
    }

    #[test]
    fn one_large_pcm_burst_is_never_treated_as_backlog() {
        // A 170.7 ms burst is sixteen epochs. A bound below that discards most
        // of a valid catch-up burst after a scheduling stall.
        const BURST_FRAMES: usize = 8192 * SINK_CHANNELS * 2 / SINK_FRAME_BYTES;
        // A compile-time check: this relationship must never regress, and a
        // const block says so at build time rather than at test time.
        const {
            assert!(
                MAX_BACKLOG_FRAMES > BURST_FRAMES,
                "the backlog bound must exceed one accepted PCM burst"
            )
        };

        let (mut engine, outbox, _, speaker, _) = engine();
        let frame = tone_frame();
        for _ in 0..BURST_FRAMES {
            assert!(speaker.push(&frame));
        }
        for _ in 0..8 {
            engine.pump_speaker();
        }
        let pairs = outbox.len();
        assert!(
            pairs >= BURST_FRAMES / 2 - 1,
            "one burst produced only {pairs} pairs from {BURST_FRAMES} frames"
        );
    }

    #[test]
    fn a_genuine_backlog_is_trimmed_rather_than_played_late() {
        let (mut engine, _outbox, _, speaker, _) = engine();
        let frame = tone_frame();
        for _ in 0..(MAX_BACKLOG_FRAMES * 3) {
            speaker.push(&frame);
        }
        engine.pump_speaker();
        assert!(
            speaker.len() <= (MAX_BACKLOG_FRAMES + 1) * SINK_FRAME_BYTES,
            "backlog was not trimmed: {} frames left",
            speaker.len() / SINK_FRAME_BYTES
        );
    }

    #[test]
    fn haptics_decimation_fills_the_block_exactly() {
        let mut frame = [0u8; SINK_FRAME_BYTES];
        for index in 0..EPOCH_FRAMES {
            let base = index * SINK_CHANNELS * 2;
            frame[base + 4..base + 6].copy_from_slice(&i16::MAX.to_le_bytes());
            frame[base + 6..base + 8].copy_from_slice(&(-16384i16).to_le_bytes());
        }
        let mut stereo = [0i16; EPOCH_FRAMES * 2];
        let mut haptics = [0u8; HAPTICS_BLOCK_LEN];
        split_channels(&frame, &mut stereo, &mut haptics, ChannelGains::default());

        // 512, not 480. Both reference implementations build the 64-byte block
        // from a 512-frame epoch, which puts the actuators at 3 kHz; deriving
        // the factor from the 480-sample Opus frame gives 3.2 kHz and is the
        // same 16/15 error as the speaker path.
        assert_eq!(HAPTICS_DECIMATION, 16, "512 frames into 32 pairs");
        assert_eq!(haptics[0] as i8, 126, "32767 * 127 / 32768");
        assert_eq!(haptics[1] as i8, -63);
        assert_eq!(
            haptics[HAPTICS_BLOCK_LEN - 2] as i8,
            126,
            "the last pair too"
        );
        assert_eq!(haptics[HAPTICS_BLOCK_LEN - 1] as i8, -63);
    }

    #[test]
    fn channel_trim_follows_the_native_fl_fr_rl_rr_layout() {
        let mut frame = [0u8; SINK_FRAME_BYTES];
        for index in 0..EPOCH_FRAMES {
            let base = index * SINK_CHANNELS * 2;
            for (channel, sample) in [1_000i16, 1_000, 16_384, 16_384].into_iter().enumerate() {
                frame[base + channel * 2..base + channel * 2 + 2]
                    .copy_from_slice(&sample.to_le_bytes());
            }
        }
        let gains: ChannelGains = AudioTrim {
            speaker_mb: 0,
            speaker_left_mb: 600,
            speaker_right_mb: 0,
            haptics_left_mb: 0,
            haptics_right_mb: -600,
            microphone_mb: 0,
        }
        .into();
        let mut stereo = [0i16; EPOCH_FRAMES * 2];
        let mut haptics = [0u8; HAPTICS_BLOCK_LEN];
        split_channels(&frame, &mut stereo, &mut haptics, gains);

        assert!(
            (1_990..=2_000).contains(&stereo[0]),
            "FL gets only its +6 dB trim"
        );
        assert_eq!(stereo[1], 1_000, "FR remains at unity");
        assert_eq!(haptics[0] as i8, 63, "RL remains at unity");
        assert!(
            (30..=32).contains(&(haptics[1] as i8)),
            "RR gets only its -6 dB trim"
        );
    }

    #[test]
    fn builtin_speaker_selects_the_native_mono_channel_without_attenuation() {
        let mut stereo = [0i16; EPOCH_FRAMES * 2];
        for frame in stereo.chunks_exact_mut(2) {
            frame[0] = 12_000;
            frame[1] = 4_000;
        }

        route_builtin_speaker(&mut stereo);

        assert!(stereo.chunks_exact(2).all(|frame| frame == [4_000, 4_000]));
    }

    #[test]
    fn an_epoch_of_host_audio_becomes_one_opus_frame() {
        // 512 host frames in, 480 samples out — the conversion both reference
        // implementations perform and this project removed. Getting the count
        // wrong is not a rounding error: it is 6.67% more audio per second
        // than the controller plays.
        let mut epoch = [0i16; EPOCH_FRAMES * 2];
        for index in 0..EPOCH_FRAMES {
            // A ramp, so interpolation is checkable rather than just present.
            let value = (index as i32 * 60) as i16;
            epoch[index * 2] = value;
            epoch[index * 2 + 1] = -value;
        }
        let mut out = [0i16; FRAME_SAMPLES * 2];
        resample_epoch(&epoch, &mut out);

        assert_eq!(out[0], 0, "the first output frame is the first input one");
        assert_eq!(out[1], 0);
        // Output n samples source position n * 512 / 480; at the end that is
        // the last input frame, clamped.
        let last = out[(FRAME_SAMPLES - 1) * 2] as i32;
        let expected = ((FRAME_SAMPLES - 1) * EPOCH_FRAMES / FRAME_SAMPLES) as i32 * 60;
        assert!(
            (last - expected).abs() <= 60,
            "last output {last} should track source position {expected}"
        );
        // Monotone in, monotone out: interpolation must not fold the ramp.
        for pair in out.chunks_exact(2).collect::<Vec<_>>().windows(2) {
            assert!(pair[1][0] >= pair[0][0], "left channel must stay monotone");
        }
    }

    #[test]
    fn mic_frames_decode_into_the_source_ring() {
        let (_engine, _outbox, shared, _, mic_pcm) = engine();
        let mut microphone = MicrophoneEngine::new(
            Arc::clone(&shared),
            Arc::new(Metrics::new()),
            Arc::clone(&mic_pcm),
        )
        .unwrap();
        let mut frame = [0u8; ds5bridge_core::protocol::MIC_OPUS_FRAME_LEN];
        frame.copy_from_slice(&crate::codec::tests_support::CAPTURED_MIC_FRAME);
        shared.mic.push(&frame);
        microphone.pump();

        let mut pcm = [0u8; FRAME_SAMPLES * 2];
        assert!(mic_pcm.pop(&mut pcm), "one decoded frame must be waiting");
        let peak = pcm
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs())
            .max()
            .unwrap();
        assert!(peak > 100, "the capture is speech, got peak {peak}");
    }

    #[test]
    fn an_existing_microphone_worker_observes_a_trim_change() {
        fn decoded_peak(trim_mb: Option<i16>) -> u16 {
            let shared = Arc::new(Shared::new());
            let mic_pcm = Arc::new(ByteRing::new(64 * 1024));
            let mut microphone = MicrophoneEngine::new(
                Arc::clone(&shared),
                Arc::new(Metrics::new()),
                Arc::clone(&mic_pcm),
            )
            .unwrap();

            // Change the shared value after constructing the worker. This is
            // the production ordering when the control plane updates trim
            // while the dedicated decoder thread is already running.
            if let Some(trim_mb) = trim_mb {
                shared.set_microphone_trim(trim_mb);
            }

            let mut frame = [0u8; ds5bridge_core::protocol::MIC_OPUS_FRAME_LEN];
            frame.copy_from_slice(&crate::codec::tests_support::CAPTURED_MIC_FRAME);
            assert!(shared.mic.push(&frame));
            assert!(microphone.pump());

            let mut pcm = [0u8; FRAME_SAMPLES * 2];
            assert!(mic_pcm.pop(&mut pcm));
            pcm.chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs())
                .max()
                .unwrap()
        }

        let unity = u32::from(decoded_peak(None));
        let minus_six_db = u32::from(decoded_peak(Some(-600)));
        assert!(unity > 100, "the fixture must contain measurable speech");
        assert!(
            minus_six_db * 100 >= unity * 49 && minus_six_db * 100 <= unity * 51,
            "-6 dB should be about half amplitude: unity={unity}, trimmed={minus_six_db}"
        );
    }

    #[test]
    fn a_corrupt_frame_becomes_concealment_rather_than_a_hole() {
        // A hole in the stream is a click. The codec can extrapolate from what
        // it has already played, so a frame that will not decode should still
        // produce ten milliseconds of something.
        let (_engine, _outbox, shared, _, mic_pcm) = engine();
        let mut microphone = MicrophoneEngine::new(
            Arc::clone(&shared),
            Arc::new(Metrics::new()),
            Arc::clone(&mic_pcm),
        )
        .unwrap();
        let mut good = [0u8; ds5bridge_core::protocol::MIC_OPUS_FRAME_LEN];
        good.copy_from_slice(&crate::codec::tests_support::CAPTURED_MIC_FRAME);
        shared.mic.push(&good);
        microphone.pump();
        let mut scratch = [0u8; FRAME_SAMPLES * 2];
        assert!(mic_pcm.pop(&mut scratch), "the good frame decoded");

        // A TOC that cannot describe a 10 ms frame at this rate.
        let mut corrupt = [0xFFu8; ds5bridge_core::protocol::MIC_OPUS_FRAME_LEN];
        corrupt[0] = 0x00;
        shared.mic.push(&corrupt);
        microphone.pump();
        assert!(
            mic_pcm.pop(&mut scratch),
            "a frame that will not decode must still yield audio"
        );
    }

    #[test]
    fn speaker_and_haptics_tests_are_isolated() {
        let (mut engine, _, _, _, _) = engine();
        let mut speaker = [0i16; EPOCH_FRAMES * 2];
        let mut haptics = [0u8; HAPTICS_BLOCK_LEN];

        engine.set_test_mode(AudioTestMode::Speaker);
        engine.synthesise_test(&mut speaker, &mut haptics);
        assert!(speaker.iter().any(|sample| *sample != 0));
        assert!(haptics.iter().all(|sample| *sample == 0));

        speaker.fill(0);
        haptics.fill(0);
        engine.set_test_mode(AudioTestMode::Haptics);
        engine.synthesise_test(&mut speaker, &mut haptics);
        assert!(speaker.iter().all(|sample| *sample == 0));
        assert!(haptics.iter().any(|sample| *sample != 0));
    }

    #[test]
    fn little_star_returns_to_its_first_note() {
        let mut melody = Melody::default();
        let loop_samples = MELODY
            .iter()
            .map(|(_, beats)| MELODY_QUARTER_SAMPLES * u32::from(*beats))
            .sum::<u32>();
        for _ in 0..loop_samples {
            melody.next(8_000.0);
        }
        assert_eq!(melody.note, 0);
        assert_eq!(melody.sample, 0);
        assert_eq!(melody.phase, 0.0);
    }

    #[test]
    fn stopping_a_test_discards_generated_and_stale_audio() {
        let (mut engine, outbox, _, speaker, _) = engine();
        engine.set_test_mode(AudioTestMode::Speaker);
        engine.pending = Some(([0x11; SPEAKER_OPUS_LEN], [0x22; HAPTICS_BLOCK_LEN]));
        assert!(speaker.push(&tone_frame()));
        outbox.push_latest(AudioPair {
            opus: [[0x33; SPEAKER_OPUS_LEN]; 2],
            haptics: [[0x44; HAPTICS_BLOCK_LEN]; 2],
            headset: false,
        });

        engine.set_test_mode(AudioTestMode::Off);

        assert!(engine.pending.is_none());
        assert_eq!(speaker.len(), 0);
        assert!(outbox.is_empty());
        assert!(!engine.pump_speaker());
    }

    #[test]
    fn an_idle_engine_does_no_work() {
        let (mut engine, outbox, shared, _, mic_pcm) = engine();
        let mut microphone =
            MicrophoneEngine::new(shared, Arc::new(Metrics::new()), mic_pcm).unwrap();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(10) {
            assert!(!engine.pump_speaker());
            assert!(!microphone.pump());
        }
        assert!(outbox.is_empty());
    }

    #[test]
    fn disabling_all_playback_discards_what_was_buffered() {
        let (mut engine, outbox, _, speaker, _) = engine();
        for _ in 0..6 {
            speaker.push(&tone_frame());
        }
        engine.set_output_route(AudioOutputRoute::Off);
        engine.set_haptics(false);
        engine.pump_speaker();
        assert_eq!(speaker.len(), 0, "stale audio must not resume later");
        assert!(outbox.is_empty());
    }

    #[test]
    fn host_playback_idle_discards_pcm_and_partial_pairs() {
        let (mut engine, outbox, _, speaker, _) = engine();
        engine.host_playback_active = true;
        assert!(speaker.push(&tone_frame()));
        engine.pump_speaker();
        assert!(engine.pending.is_some());

        assert!(speaker.push(&tone_frame()));
        engine.host_playback_active = false;
        engine.pump_speaker();

        assert!(engine.pending.is_none());
        assert_eq!(speaker.len(), 0);
        assert!(outbox.is_empty());
    }

    #[test]
    fn host_playback_idle_discards_a_partial_alsa_period() {
        let (mut engine, outbox, _, speaker, _) = engine();
        assert!(speaker.push(&[0x55; 1408]));

        engine.host_playback_active = false;
        engine.pump_speaker();

        assert_eq!(speaker.len(), 0);
        assert!(outbox.is_empty());
    }
}
