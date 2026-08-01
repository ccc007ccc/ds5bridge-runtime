//! Internal ALSA transport for the native USB gadget.
//!
//! `u_audio` exposes one plumbing-only card on the gadget side.  Host USB
//! playback is ALSA capture here (four interleaved channels); controller
//! microphone audio is ALSA playback here (two interleaved channels).  The
//! desktop never consumes this card directly and a udev rule keeps it out of
//! PipeWire.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alsa::mixer::{Mixer, SelemChannelId, SelemId};
use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};

use crate::codec::{FRAME_SAMPLES, SAMPLE_RATE};
use crate::engine::SINK_CHANNELS;
use crate::ring::{ByteRing, Waker};

pub const INTERNAL_PCM: &str = "hw:DS5BridgeInt,0";

const CAPTURE_FRAMES: usize = 512;
const PLAYBACK_FRAMES: usize = 48;
// The controller microphone arrives in 10 ms Opus bursts while the virtual
// USB source consumes one millisecond at a time from an independent clock.
// ALSA's own buffer stays small; the decoded-PCM ring below is the jitter and
// clock-matching buffer.
const MIC_PERIOD_FRAMES: i64 = 48;
const MIC_ALSA_BUFFER_FRAMES: i64 = FRAME_SAMPLES as i64;
// Sixty milliseconds covers the 40-55 ms delivery gaps observed on the live
// Bluetooth path. Together with ALSA's 10 ms buffer it remains far below the
// old 341 ms default while avoiding a cycle of underrun, silence and catch-up.
const MIC_PRIME_FRAMES: usize = FRAME_SAMPLES * 6;
const MIC_TARGET_FRAMES: usize = FRAME_SAMPLES * 6;
const MIC_RATE_DEADBAND_FRAMES: usize = FRAME_SAMPLES;
// A backlog this large means the USB capture side stopped consuming. Only
// then is old speech discarded, down to the target rather than every period.
const MIC_HARD_LIMIT_FRAMES: usize = FRAME_SAMPLES * 20;
// The two 48 kHz clocks are nominally equal, so a 0.3% correction range is
// deliberately conservative. It is applied as an occasional 47/49 -> 48
// linear resample, not as audible whole-period drops or insertions.
const MIC_MAX_CORRECTION_PPM: i64 = 3_000;
const MIC_DEPTH_FILTER_SHIFT: u32 = 6;
const WAIT_MILLIS: u32 = 100;
const MIC_CHANNELS: usize = 2;
const PCM_SELEM: &str = "PCM";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AlsaConfig {
    pub device: String,
}

impl Default for AlsaConfig {
    fn default() -> Self {
        Self {
            device: INTERNAL_PCM.into(),
        }
    }
}

/// Two nonblocking ALSA workers. Dropping asks both to stop and joins them.
pub struct AlsaBackend {
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    reason: Arc<Mutex<Option<String>>>,
    capture: Option<JoinHandle<()>>,
    playback: Option<JoinHandle<()>>,
    controls: Option<JoinHandle<()>>,
}

impl AlsaBackend {
    pub fn is_healthy(&self) -> bool {
        !self.failed.load(Ordering::Acquire)
            && self
                .capture
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
            && self
                .playback
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
            && self
                .controls
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
    }

    pub fn failure_reason(&self) -> Option<String> {
        self.reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for AlsaBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for thread in [
            self.capture.take(),
            self.playback.take(),
            self.controls.take(),
        ]
        .into_iter()
        .flatten()
        {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GainSetting {
    millibels: i32,
    enabled: bool,
}

#[derive(Debug)]
struct GainControl {
    packed: AtomicI64,
}

impl GainControl {
    fn new(setting: GainSetting) -> Self {
        Self {
            packed: AtomicI64::new(Self::pack(setting)),
        }
    }

    fn store(&self, setting: GainSetting) {
        self.packed.store(Self::pack(setting), Ordering::Release);
    }

    fn load(&self) -> GainSetting {
        let packed = self.packed.load(Ordering::Acquire);
        GainSetting {
            millibels: (packed >> 1) as i32,
            enabled: packed & 1 != 0,
        }
    }

    fn pack(setting: GainSetting) -> i64 {
        (i64::from(setting.millibels) << 1) | i64::from(setting.enabled)
    }
}

#[derive(Debug)]
struct AudioControls {
    speaker: GainControl,
    microphone: GainControl,
}

impl AudioControls {
    fn new(speaker: GainSetting, microphone: GainSetting) -> Self {
        Self {
            speaker: GainControl::new(speaker),
            microphone: GainControl::new(microphone),
        }
    }
}

fn mixer_device_for_pcm(device: &str) -> String {
    for prefix in ["hw:", "plughw:"] {
        if let Some(card_and_device) = device.strip_prefix(prefix) {
            if let Some((card, _)) = card_and_device.split_once(',') {
                return format!("hw:{card}");
            }
        }
    }
    device.to_owned()
}

fn read_control_settings(mixer: &Mixer) -> Result<(GainSetting, GainSetting), String> {
    let id = SelemId::new(PCM_SELEM, 0);
    let pcm = mixer
        .find_selem(&id)
        .ok_or_else(|| format!("missing {PCM_SELEM} mixer element"))?;
    let channel = SelemChannelId::mono();

    if !pcm.has_capture_volume() || !pcm.has_capture_switch() {
        return Err("PCM mixer element is missing capture volume or switch".into());
    }
    if !pcm.has_playback_volume() || !pcm.has_playback_switch() {
        return Err("PCM mixer element is missing playback volume or switch".into());
    }

    // Host playback is gadget-side ALSA capture. Host microphone capture is
    // gadget-side ALSA playback; u_audio deliberately names controls from the
    // gadget-side direction.
    let speaker = GainSetting {
        millibels: i32::try_from(
            pcm.get_capture_vol_db(channel)
                .map_err(|error| format!("read PCM Capture Volume: {error}"))?
                .0,
        )
        .map_err(|_| "PCM Capture Volume is outside the supported dB range")?,
        enabled: pcm
            .get_capture_switch(channel)
            .map_err(|error| format!("read PCM Capture Switch: {error}"))?
            != 0,
    };
    let microphone = GainSetting {
        millibels: i32::try_from(
            pcm.get_playback_vol_db(channel)
                .map_err(|error| format!("read PCM Playback Volume: {error}"))?
                .0,
        )
        .map_err(|_| "PCM Playback Volume is outside the supported dB range")?,
        enabled: pcm
            .get_playback_switch(channel)
            .map_err(|error| format!("read PCM Playback Switch: {error}"))?
            != 0,
    };
    Ok((speaker, microphone))
}

fn refresh_control_settings(mixer: &Mixer, controls: &AudioControls) -> Result<(), String> {
    let (speaker, microphone) = read_control_settings(mixer)?;
    controls.speaker.store(speaker);
    controls.microphone.store(microphone);
    Ok(())
}

fn open_controls(device: &str) -> Result<(Mixer, Arc<AudioControls>), String> {
    let device = mixer_device_for_pcm(device);
    let mixer = Mixer::new(&device, true)
        .map_err(|error| format!("cannot open {device} mixer: {error}"))?;
    let (speaker, microphone) = read_control_settings(&mixer)?;
    Ok((mixer, Arc::new(AudioControls::new(speaker, microphone))))
}

fn configure(device: &str, direction: Direction, channels: u32) -> Result<PCM, String> {
    ds5bridge_protocol::diagnostic::record(
        "alsa",
        format_args!("configure_begin device={device} direction={direction:?} channels={channels}"),
    );
    let pcm = PCM::new(device, direction, true)
        .map_err(|error| format!("cannot open {device} {direction:?}: {error}"))?;
    let mut microphone_timing = None;
    {
        let params = HwParams::any(&pcm).map_err(|error| format!("{device} hw params: {error}"))?;
        params
            .set_access(Access::RWInterleaved)
            .map_err(|error| format!("{device} interleaved access: {error}"))?;
        params
            .set_format(Format::S16LE)
            .map_err(|error| format!("{device} S16_LE: {error}"))?;
        params
            .set_channels(channels)
            .map_err(|error| format!("{device} {channels} channels: {error}"))?;
        let rate = params
            .set_rate_near(SAMPLE_RATE, ValueOr::Nearest)
            .map_err(|error| format!("{device} {SAMPLE_RATE} Hz: {error}"))?;
        if rate != SAMPLE_RATE {
            return Err(format!(
                "{device} selected {rate} Hz, native transport requires {SAMPLE_RATE} Hz"
            ));
        }
        if direction == Direction::Playback {
            let period = params
                .set_period_size_near(MIC_PERIOD_FRAMES, ValueOr::Nearest)
                .map_err(|error| {
                    format!("{device} {MIC_PERIOD_FRAMES}-frame microphone period: {error}")
                })?;
            let buffer = params
                .set_buffer_size_near(MIC_ALSA_BUFFER_FRAMES)
                .map_err(|error| {
                    format!("{device} {MIC_ALSA_BUFFER_FRAMES}-frame microphone buffer: {error}")
                })?;
            // Never silently regress to the hundreds-of-milliseconds ALSA
            // defaults that this explicit configuration is meant to remove.
            if period > FRAME_SAMPLES as i64 || buffer > (FRAME_SAMPLES * 2) as i64 {
                return Err(format!(
                    "{device} selected microphone period={period} buffer={buffer}; maximum accepted is period={} buffer={}",
                    FRAME_SAMPLES,
                    FRAME_SAMPLES * 2
                ));
            }
            microphone_timing = Some(period);
        }
        pcm.hw_params(&params)
            .map_err(|error| format!("{device} apply hw params: {error}"))?;
    }
    if let Some(period) = microphone_timing {
        let params = pcm
            .sw_params_current()
            .map_err(|error| format!("{device} microphone sw params: {error}"))?;
        params
            .set_avail_min(period)
            .map_err(|error| format!("{device} microphone avail_min={period}: {error}"))?;
        params
            .set_start_threshold(period)
            .map_err(|error| format!("{device} microphone start_threshold={period}: {error}"))?;
        pcm.sw_params(&params)
            .map_err(|error| format!("{device} apply microphone sw params: {error}"))?;
    }
    pcm.prepare()
        .map_err(|error| format!("{device} prepare: {error}"))?;
    ds5bridge_protocol::diagnostic::record(
        "alsa",
        format_args!(
            "configure_complete device={device} direction={direction:?} channels={channels}"
        ),
    );
    Ok(pcm)
}

fn record_failure(
    failed: &AtomicBool,
    reason: &Mutex<Option<String>>,
    stop: &AtomicBool,
    worker: &str,
    result: Result<(), String>,
) {
    if stop.load(Ordering::Acquire) {
        return;
    }
    let message = match result {
        Ok(()) => format!("{worker} stopped unexpectedly"),
        Err(error) => format!("{worker}: {error}"),
    };
    *reason
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(message);
    failed.store(true, Ordering::Release);
}

pub(crate) fn spawn(
    config: AlsaConfig,
    speaker_pcm: Arc<ByteRing>,
    mic_pcm: Arc<ByteRing>,
    waker: Arc<Waker>,
) -> Result<AlsaBackend, String> {
    // Open and configure synchronously. A caller may expose Sony identity only
    // after this returns, so optimistic worker startup is not sufficient.
    let capture_pcm = configure(&config.device, Direction::Capture, SINK_CHANNELS as u32)?;
    let playback_pcm = configure(&config.device, Direction::Playback, MIC_CHANNELS as u32)?;
    let (mixer, controls_state) = open_controls(&config.device)?;
    ds5bridge_protocol::diagnostic::record(
        "alsa",
        format_args!("backend_open device={}", config.device),
    );

    let stop = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicBool::new(false));
    let reason = Arc::new(Mutex::new(None));

    let capture = {
        let thread_stop = Arc::clone(&stop);
        let thread_failed = Arc::clone(&failed);
        let thread_reason = Arc::clone(&reason);
        let thread_controls = Arc::clone(&controls_state);
        std::thread::Builder::new()
            .name("ds5-audio-alsa-capture".into())
            .spawn(move || {
                let result = run_capture(
                    capture_pcm,
                    speaker_pcm,
                    waker,
                    &thread_controls.speaker,
                    &thread_stop,
                );
                record_failure(
                    &thread_failed,
                    &thread_reason,
                    &thread_stop,
                    "ALSA capture",
                    result,
                );
            })
            .map_err(|error| format!("cannot spawn ALSA capture worker: {error}"))?
    };

    let playback = {
        let thread_stop = Arc::clone(&stop);
        let thread_failed = Arc::clone(&failed);
        let thread_reason = Arc::clone(&reason);
        let thread_controls = Arc::clone(&controls_state);
        match std::thread::Builder::new()
            .name("ds5-audio-alsa-playback".into())
            .spawn(move || {
                let result = run_playback(
                    playback_pcm,
                    mic_pcm,
                    &thread_controls.microphone,
                    &thread_stop,
                );
                record_failure(
                    &thread_failed,
                    &thread_reason,
                    &thread_stop,
                    "ALSA playback",
                    result,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                stop.store(true, Ordering::Release);
                let _ = capture.join();
                return Err(format!("cannot spawn ALSA playback worker: {error}"));
            }
        }
    };

    let controls = {
        let thread_stop = Arc::clone(&stop);
        let thread_failed = Arc::clone(&failed);
        let thread_reason = Arc::clone(&reason);
        match std::thread::Builder::new()
            .name("ds5-audio-alsa-controls".into())
            .spawn(move || {
                let result = run_controls(mixer, controls_state, &thread_stop);
                record_failure(
                    &thread_failed,
                    &thread_reason,
                    &thread_stop,
                    "ALSA controls",
                    result,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                stop.store(true, Ordering::Release);
                let _ = capture.join();
                let _ = playback.join();
                return Err(format!("cannot spawn ALSA controls worker: {error}"));
            }
        }
    };

    Ok(AlsaBackend {
        stop,
        failed,
        reason,
        capture: Some(capture),
        playback: Some(playback),
        controls: Some(controls),
    })
}

fn run_controls(
    mixer: Mixer,
    controls: Arc<AudioControls>,
    stop: &AtomicBool,
) -> Result<(), String> {
    ds5bridge_protocol::diagnostic::record("alsa", "controls_worker_start");
    while !stop.load(Ordering::Acquire) {
        mixer
            .wait(Some(WAIT_MILLIS))
            .map_err(|error| format!("wait for mixer event: {error}"))?;
        if stop.load(Ordering::Acquire) {
            break;
        }
        let events = mixer
            .handle_events()
            .map_err(|error| format!("handle mixer event: {error}"))?;
        if events > 0 {
            refresh_control_settings(&mixer, &controls)?;
            ds5bridge_protocol::diagnostic::record(
                "alsa",
                format_args!("controls_changed events={events}"),
            );
        }
    }
    ds5bridge_protocol::diagnostic::record("alsa", "controls_worker_stop");
    Ok(())
}

fn recover(pcm: &PCM, error: alsa::Error) -> Result<(), String> {
    pcm.try_recover(error, true)
        .map_err(|error| format!("PCM recovery failed: {error}"))
}

fn wait_or_recover(pcm: &PCM, operation: &str) -> Result<(), String> {
    match pcm.wait(Some(WAIT_MILLIS)) {
        Ok(_) => Ok(()),
        Err(error) => recover(pcm, error).map_err(|error| format!("{operation}: {error}")),
    }
}

fn samples_to_le_bytes(samples: &[i16], bytes: &mut [u8]) {
    debug_assert!(bytes.len() >= samples.len() * 2);
    for (sample, output) in samples.iter().zip(bytes.chunks_exact_mut(2)) {
        output.copy_from_slice(&sample.to_le_bytes());
    }
}

/// Apply only the UAC mute switch at the PCM boundary.
///
/// A physical DualSense receives Feature Unit volume requests directly and
/// applies them in its own audio firmware; `snd-usb-audio` does not rescale the
/// four-channel stream.  The gadget-side mixer exposes the same requests to us,
/// but treating its dB value as a software multiplier is not equivalent: it
/// attenuates the two haptics channels before the controller sees them and can
/// duplicate gain that belongs in the controller's Bluetooth state.
///
/// Keep the observed dB value in `GainSetting` for the control-proxy path, but
/// leave samples bit-exact until that USB-to-Bluetooth mapping is qualified.
fn apply_mute(samples: &mut [i16], setting: GainSetting) {
    if !setting.enabled {
        samples.fill(0);
    }
}

fn run_capture(
    pcm: PCM,
    speaker_pcm: Arc<ByteRing>,
    waker: Arc<Waker>,
    controls: &GainControl,
    stop: &AtomicBool,
) -> Result<(), String> {
    let io = pcm
        .io_i16()
        .map_err(|error| format!("create S16 capture I/O: {error}"))?;
    let mut samples = [0i16; CAPTURE_FRAMES * SINK_CHANNELS];
    let mut bytes = [0u8; CAPTURE_FRAMES * SINK_CHANNELS * 2];
    let mut since = Instant::now();
    let mut window_frames = 0usize;
    let mut stream_active = false;
    ds5bridge_protocol::diagnostic::record("alsa", "speaker_capture_worker_start");

    while !stop.load(Ordering::Acquire) {
        match io.readi(&mut samples) {
            Ok(0) => {
                wait_or_recover(&pcm, "wait for capture")?;
            }
            Ok(frames) => {
                if !stream_active {
                    ds5bridge_protocol::diagnostic::record(
                        "alsa",
                        format_args!("speaker_capture_started first_frames={frames}"),
                    );
                    stream_active = true;
                }
                window_frames += frames;
                let sample_count = frames * SINK_CHANNELS;
                let byte_count = sample_count * 2;
                apply_mute(&mut samples[..sample_count], controls.load());
                samples_to_le_bytes(&samples[..sample_count], &mut bytes[..byte_count]);
                speaker_pcm.push(&bytes[..byte_count]);
                waker.wake();
            }
            Err(error) if error.errno() == libc::EAGAIN => {
                wait_or_recover(&pcm, "wait for capture")?;
            }
            Err(error) => recover(&pcm, error)?,
        }
        if since.elapsed() >= Duration::from_secs(1) {
            ds5bridge_protocol::diagnostic::record(
                "alsa",
                format_args!(
                    "speaker_capture_window frames={} ring_bytes={}",
                    window_frames,
                    speaker_pcm.len()
                ),
            );
            window_frames = 0;
            since = Instant::now();
        }
    }
    ds5bridge_protocol::diagnostic::record("alsa", "speaker_capture_worker_stop");
    Ok(())
}

fn mono_sample(mono: &[u8], frame: usize) -> i32 {
    let offset = frame * 2;
    i32::from(i16::from_le_bytes([mono[offset], mono[offset + 1]]))
}

/// Convert a nearby number of mono source frames into one 48-frame stereo
/// USB period. Equal-sized periods remain bit-exact; 47/49-frame periods use
/// endpoint-preserving linear interpolation for the clock correction.
fn resample_mono_to_stereo(mono: &[u8], input_frames: usize, stereo: &mut [i16]) {
    let output_frames = stereo.len() / MIC_CHANNELS;
    debug_assert!(input_frames > 1);
    debug_assert!(mono.len() >= input_frames * 2);
    debug_assert_eq!(stereo.len() % MIC_CHANNELS, 0);

    if input_frames == output_frames {
        for (frame, output) in stereo.chunks_exact_mut(MIC_CHANNELS).enumerate() {
            output.fill(mono_sample(mono, frame) as i16);
        }
        return;
    }

    let denominator = output_frames - 1;
    for (frame, output) in stereo.chunks_exact_mut(MIC_CHANNELS).enumerate() {
        let position = frame * (input_frames - 1);
        let left = position / denominator;
        let fraction = position % denominator;
        let right = (left + 1).min(input_frames - 1);
        let a = mono_sample(mono, left);
        let b = mono_sample(mono, right);
        let numerator = a * (denominator - fraction) as i32 + b * fraction as i32;
        let rounded = if numerator >= 0 {
            (numerator + denominator as i32 / 2) / denominator as i32
        } else {
            (numerator - denominator as i32 / 2) / denominator as i32
        };
        output.fill(rounded.clamp(i16::MIN as i32, i16::MAX as i32) as i16);
    }
}

fn fade_in_period(stereo: &mut [i16]) {
    let frames = stereo.len() / MIC_CHANNELS;
    for (index, output) in stereo.chunks_exact_mut(MIC_CHANNELS).enumerate() {
        let numerator = (index + 1) as i32;
        for sample in output {
            *sample = (i32::from(*sample) * numerator / frames as i32) as i16;
        }
    }
}

/// Drop speech only after the USB capture side has genuinely stopped. Normal
/// 10/20/30 ms Bluetooth bursts are valid future audio and must remain queued.
fn trim_excessive_microphone_backlog(mic_pcm: &ByteRing, scratch: &mut [u8]) -> usize {
    let available_frames = mic_pcm.len() / 2;
    if available_frames <= MIC_HARD_LIMIT_FRAMES {
        return 0;
    }
    let discard_frames = (available_frames - MIC_TARGET_FRAMES) / PLAYBACK_FRAMES * PLAYBACK_FRAMES;
    let discard = discard_frames * 2;
    let mut discarded = 0;
    while discarded < discard {
        let take = (discard - discarded).min(scratch.len());
        let popped = mic_pcm.pop_up_to(&mut scratch[..take]);
        discarded += popped;
        if popped < take {
            break;
        }
    }
    discarded
}

#[derive(Debug)]
struct MicRateMatcher {
    filtered_depth_q8: i64,
    adjustment_accumulator: i64,
    correction_ppm: i64,
}

impl MicRateMatcher {
    fn new(depth_frames: usize) -> Self {
        Self {
            filtered_depth_q8: depth_frames as i64 * 256,
            adjustment_accumulator: 0,
            correction_ppm: 0,
        }
    }

    fn reset(&mut self, depth_frames: usize) {
        self.filtered_depth_q8 = depth_frames as i64 * 256;
        self.adjustment_accumulator = 0;
        self.correction_ppm = 0;
    }

    /// Number of source frames to consume for the next 48-frame USB period.
    /// The filtered queue depth removes the normal 100 Hz packet sawtooth from
    /// the rate decision; the accumulator turns a ppm correction into sparse
    /// one-sample adjustments.
    fn input_frames(&mut self, depth_frames: usize) -> usize {
        let observed_q8 = depth_frames as i64 * 256;
        self.filtered_depth_q8 += (observed_q8 - self.filtered_depth_q8) >> MIC_DEPTH_FILTER_SHIFT;
        let filtered = self.filtered_depth_q8 / 256;
        let error = filtered - MIC_TARGET_FRAMES as i64;
        let deadband = MIC_RATE_DEADBAND_FRAMES as i64;
        self.correction_ppm = if error > deadband {
            ((error - deadband) * MIC_MAX_CORRECTION_PPM / MIC_TARGET_FRAMES as i64)
                .min(MIC_MAX_CORRECTION_PPM)
        } else if error < -deadband {
            ((error + deadband) * MIC_MAX_CORRECTION_PPM / MIC_TARGET_FRAMES as i64)
                .max(-MIC_MAX_CORRECTION_PPM)
        } else {
            0
        };

        self.adjustment_accumulator += self.correction_ppm * PLAYBACK_FRAMES as i64;
        if self.adjustment_accumulator >= 1_000_000 {
            self.adjustment_accumulator -= 1_000_000;
            PLAYBACK_FRAMES + 1
        } else if self.adjustment_accumulator <= -1_000_000 {
            self.adjustment_accumulator += 1_000_000;
            PLAYBACK_FRAMES - 1
        } else {
            PLAYBACK_FRAMES
        }
    }

    fn correction_ppm(&self) -> i64 {
        self.correction_ppm
    }
}

fn run_playback(
    pcm: PCM,
    mic_pcm: Arc<ByteRing>,
    controls: &GainControl,
    stop: &AtomicBool,
) -> Result<(), String> {
    let io = pcm
        .io_i16()
        .map_err(|error| format!("create S16 playback I/O: {error}"))?;
    let mut mono = [0u8; (PLAYBACK_FRAMES + 1) * 2];
    let mut stereo = [0i16; PLAYBACK_FRAMES * MIC_CHANNELS];
    let mut stale = [0u8; FRAME_SAMPLES * 2];
    let mut offset = PLAYBACK_FRAMES;
    let mut primed = false;
    let mut fade_in = false;
    let mut rate_matcher = MicRateMatcher::new(0);
    let mut since = Instant::now();
    let mut window_frames = 0usize;
    let mut window_source_frames = 0usize;
    let mut window_zero_frames = 0usize;
    let mut window_discarded = 0usize;
    ds5bridge_protocol::diagnostic::record("alsa", "microphone_playback_worker_start");

    while !stop.load(Ordering::Acquire) {
        if offset == PLAYBACK_FRAMES {
            let discarded = trim_excessive_microphone_backlog(&mic_pcm, &mut stale);
            window_discarded += discarded;
            let depth_frames = mic_pcm.len() / 2;
            if discarded > 0 {
                // A deliberate jump to current speech gets a fresh clock
                // estimate and a one-period fade instead of inheriting the
                // old queue error or exposing the cut as a click.
                rate_matcher.reset(depth_frames);
                fade_in = true;
            }
            if !primed && depth_frames >= MIC_PRIME_FRAMES {
                primed = true;
                fade_in = true;
                rate_matcher.reset(depth_frames);
            }

            if primed {
                let input_frames = rate_matcher.input_frames(depth_frames);
                let input_bytes = input_frames * 2;
                if mic_pcm.pop(&mut mono[..input_bytes]) {
                    resample_mono_to_stereo(&mono[..input_bytes], input_frames, &mut stereo);
                    window_source_frames += input_frames;
                    if fade_in {
                        fade_in_period(&mut stereo);
                        fade_in = false;
                    }
                } else {
                    // A genuine underrun is allowed to become silence, but it
                    // must re-prime before speech resumes instead of toggling
                    // between one live period and one zero period.
                    primed = false;
                    fade_in = false;
                    rate_matcher.reset(0);
                    stereo.fill(0);
                    window_zero_frames += PLAYBACK_FRAMES;
                }
            } else {
                stereo.fill(0);
                window_zero_frames += PLAYBACK_FRAMES;
            }
            apply_mute(&mut stereo, controls.load());
            offset = 0;
        }

        match io.writei(&stereo[offset * MIC_CHANNELS..]) {
            Ok(0) => {
                wait_or_recover(&pcm, "wait for playback")?;
            }
            Ok(frames) => {
                offset += frames;
                window_frames += frames;
            }
            Err(error) if error.errno() == libc::EAGAIN => {
                wait_or_recover(&pcm, "wait for playback")?;
            }
            Err(error) => recover(&pcm, error)?,
        }
        if since.elapsed() >= Duration::from_secs(1) {
            ds5bridge_protocol::diagnostic::record(
                "alsa",
                format_args!(
                    "microphone_playback_window frames={} source_frames={} zero_frames={} ring_bytes={} discarded_bytes={} correction_ppm={}",
                    window_frames,
                    window_source_frames,
                    window_zero_frames,
                    mic_pcm.len(),
                    window_discarded,
                    rate_matcher.correction_ppm()
                ),
            );
            window_frames = 0;
            window_source_frames = 0;
            window_zero_frames = 0;
            window_discarded = 0;
            since = Instant::now();
        }
    }
    ds5bridge_protocol::diagnostic::record("alsa", "microphone_playback_worker_stop");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_mono_is_duplicated_into_native_stereo() {
        let mono = [0x34, 0x12, 0x00, 0x80, 0xff, 0x7f];
        let mut stereo = [0i16; 6];
        resample_mono_to_stereo(&mono, 3, &mut stereo);
        assert_eq!(
            stereo,
            [0x1234, 0x1234, i16::MIN, i16::MIN, i16::MAX, i16::MAX]
        );
    }

    #[test]
    fn capture_samples_keep_little_endian_interleaving() {
        let samples = [0x1234, -2, i16::MIN, i16::MAX];
        let mut bytes = [0u8; 8];
        samples_to_le_bytes(&samples, &mut bytes);
        assert_eq!(bytes, [0x34, 0x12, 0xfe, 0xff, 0x00, 0x80, 0xff, 0x7f]);
    }

    #[test]
    fn enabled_audio_is_bit_exact_and_mute_is_silent() {
        let original = [i16::MIN, -1234, 0, 1234, i16::MAX];
        let mut samples = original;
        apply_mute(
            &mut samples,
            GainSetting {
                millibels: 0,
                enabled: true,
            },
        );
        assert_eq!(samples, original);

        apply_mute(
            &mut samples,
            GainSetting {
                millibels: 0,
                enabled: false,
            },
        );
        assert_eq!(samples, [0; 5]);
    }

    #[test]
    fn playback_volume_does_not_rescale_speaker_or_haptics_pcm() {
        let original = [10_000, -10_000, 1, -1];
        let mut samples = original;
        apply_mute(
            &mut samples,
            GainSetting {
                millibels: -10_000,
                enabled: true,
            },
        );
        assert_eq!(samples, original);
    }

    #[test]
    fn capture_volume_does_not_rescale_controller_microphone_pcm() {
        let original = [1, -1, 1_000, -1_000, i16::MAX, i16::MIN];
        let mut samples = original;
        apply_mute(
            &mut samples,
            GainSetting {
                millibels: 4_800,
                enabled: true,
            },
        );
        assert_eq!(samples, original);
    }

    #[test]
    fn pcm_device_is_reduced_to_its_control_card() {
        assert_eq!(mixer_device_for_pcm("hw:DS5BridgeInt,0"), "hw:DS5BridgeInt");
        assert_eq!(mixer_device_for_pcm("default"), "default");
    }

    #[test]
    fn normal_bluetooth_bursts_are_not_discarded() {
        let ring = ByteRing::new(16 * 1024);
        for value in [0x11, 0x22, 0x33, 0x44] {
            assert!(ring.push(&[value; FRAME_SAMPLES * 2]));
        }
        let before = ring.len();
        let mut stale = [0u8; FRAME_SAMPLES * 2];

        assert_eq!(trim_excessive_microphone_backlog(&ring, &mut stale), 0);
        assert_eq!(ring.len(), before);
    }

    #[test]
    fn stopped_usb_capture_discards_back_to_the_jitter_target() {
        let ring = ByteRing::new(64 * 1024);
        for value in 0..24u8 {
            assert!(ring.push(&[value; FRAME_SAMPLES * 2]));
        }
        let mut stale = [0u8; FRAME_SAMPLES * 2];

        assert_eq!(
            trim_excessive_microphone_backlog(&ring, &mut stale),
            (FRAME_SAMPLES * 24 - MIC_TARGET_FRAMES) * 2
        );
        assert_eq!(ring.len(), MIC_TARGET_FRAMES * 2);
    }

    #[test]
    fn rate_matcher_changes_only_sparse_source_samples() {
        let mut high = MicRateMatcher::new(MIC_TARGET_FRAMES * 2);
        let mut low = MicRateMatcher::new(MIC_TARGET_FRAMES / 2);
        let high_total: usize = (0..1_000)
            .map(|_| high.input_frames(MIC_TARGET_FRAMES * 2))
            .sum();
        let low_total: usize = (0..1_000)
            .map(|_| low.input_frames(MIC_TARGET_FRAMES / 2))
            .sum();

        assert!(high_total > PLAYBACK_FRAMES * 1_000);
        assert!(low_total < PLAYBACK_FRAMES * 1_000);
        assert!(high_total <= (PLAYBACK_FRAMES + 1) * 1_000);
        assert!(low_total >= (PLAYBACK_FRAMES - 1) * 1_000);
    }

    #[test]
    fn one_sample_clock_adjustment_preserves_period_endpoints() {
        let mut mono = [0u8; (PLAYBACK_FRAMES + 1) * 2];
        for frame in 0..=PLAYBACK_FRAMES {
            let sample = (frame as i16 * 100).to_le_bytes();
            mono[frame * 2..frame * 2 + 2].copy_from_slice(&sample);
        }
        let mut stereo = [0i16; PLAYBACK_FRAMES * MIC_CHANNELS];
        resample_mono_to_stereo(&mono, PLAYBACK_FRAMES + 1, &mut stereo);

        assert_eq!(&stereo[..2], &[0, 0]);
        assert_eq!(
            &stereo[stereo.len() - 2..],
            &[PLAYBACK_FRAMES as i16 * 100; 2]
        );
    }
}
