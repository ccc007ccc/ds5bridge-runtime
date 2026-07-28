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

use alsa::mixer::{Mixer, SelemChannelId, SelemId};
use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};

use crate::codec::{FRAME_SAMPLES, SAMPLE_RATE};
use crate::engine::SINK_CHANNELS;
use crate::ring::{ByteRing, Waker};

pub const INTERNAL_PCM: &str = "hw:DS5BridgeInt,0";

const CAPTURE_FRAMES: usize = 512;
const PLAYBACK_FRAMES: usize = 48;
// The controller microphone arrives in 10 ms Opus frames. Leaving ALSA to
// choose its defaults gave u_audio a 16,384-frame playback buffer: 341 ms of
// queued microphone audio before the host could see it. One Opus frame of
// buffering absorbs the packetised producer without hiding speech behind a
// third of a second of stale samples.
const MIC_PERIOD_FRAMES: i64 = 48;
const MIC_BUFFER_FRAMES: i64 = FRAME_SAMPLES as i64;
const MIC_PERIOD_BYTES: usize = PLAYBACK_FRAMES * 2;
const MAX_MIC_BACKLOG_BYTES: usize = FRAME_SAMPLES * 2;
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
                .set_buffer_size_near(MIC_BUFFER_FRAMES)
                .map_err(|error| {
                    format!("{device} {MIC_BUFFER_FRAMES}-frame microphone buffer: {error}")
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

pub fn spawn(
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
    while !stop.load(Ordering::Acquire) {
        mixer
            .wait(Some(WAIT_MILLIS))
            .map_err(|error| format!("wait for mixer event: {error}"))?;
        if stop.load(Ordering::Acquire) {
            break;
        }
        mixer
            .handle_events()
            .map_err(|error| format!("handle mixer event: {error}"))?;
        refresh_control_settings(&mixer, &controls)?;
    }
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

    while !stop.load(Ordering::Acquire) {
        match io.readi(&mut samples) {
            Ok(0) => {
                wait_or_recover(&pcm, "wait for capture")?;
            }
            Ok(frames) => {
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
    }
    Ok(())
}

fn mono_bytes_to_stereo(mono: &[u8], stereo: &mut [i16]) {
    debug_assert_eq!(mono.len(), stereo.len());
    for (input, output) in mono.chunks_exact(2).zip(stereo.chunks_exact_mut(2)) {
        let sample = i16::from_le_bytes([input[0], input[1]]);
        output.fill(sample);
    }
}

fn trim_microphone_backlog(mic_pcm: &ByteRing, scratch: &mut [u8]) -> usize {
    let available = mic_pcm.len();
    let discard =
        available.saturating_sub(MAX_MIC_BACKLOG_BYTES) / MIC_PERIOD_BYTES * MIC_PERIOD_BYTES;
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

fn run_playback(
    pcm: PCM,
    mic_pcm: Arc<ByteRing>,
    controls: &GainControl,
    stop: &AtomicBool,
) -> Result<(), String> {
    let io = pcm
        .io_i16()
        .map_err(|error| format!("create S16 playback I/O: {error}"))?;
    let mut mono = [0u8; PLAYBACK_FRAMES * 2];
    let mut stereo = [0i16; PLAYBACK_FRAMES * MIC_CHANNELS];
    let mut stale = [0u8; MAX_MIC_BACKLOG_BYTES];
    let mut offset = PLAYBACK_FRAMES;

    while !stop.load(Ordering::Acquire) {
        if offset == PLAYBACK_FRAMES {
            // The USB host may leave its capture alternate setting idle while
            // the controller keeps producing microphone frames. Resume from
            // at most the newest 10 ms instead of replaying up to 64 KiB of
            // speech that accumulated before recording began.
            trim_microphone_backlog(&mic_pcm, &mut stale);
            let copied = mic_pcm.pop_up_to(&mut mono);
            mono[copied..].fill(0);
            mono_bytes_to_stereo(&mono, &mut stereo);
            apply_mute(&mut stereo, controls.load());
            offset = 0;
        }

        match io.writei(&stereo[offset * MIC_CHANNELS..]) {
            Ok(0) => {
                wait_or_recover(&pcm, "wait for playback")?;
            }
            Ok(frames) => offset += frames,
            Err(error) if error.errno() == libc::EAGAIN => {
                wait_or_recover(&pcm, "wait for playback")?;
            }
            Err(error) => recover(&pcm, error)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_mono_is_duplicated_into_native_stereo() {
        let mono = [0x34, 0x12, 0x00, 0x80, 0xff, 0x7f];
        let mut stereo = [0i16; 6];
        mono_bytes_to_stereo(&mono, &mut stereo);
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
    fn native_microphone_discards_old_frames_before_capture_resumes() {
        let ring = ByteRing::new(4096);
        for value in [0x11, 0x22, 0x33] {
            assert!(ring.push(&[value; MAX_MIC_BACKLOG_BYTES]));
        }
        let mut stale = [0u8; MAX_MIC_BACKLOG_BYTES];

        assert_eq!(
            trim_microphone_backlog(&ring, &mut stale),
            MAX_MIC_BACKLOG_BYTES * 2
        );
        assert_eq!(ring.len(), MAX_MIC_BACKLOG_BYTES);

        let mut newest = [0u8; MIC_PERIOD_BYTES];
        assert_eq!(ring.pop_up_to(&mut newest), MIC_PERIOD_BYTES);
        assert_eq!(newest, [0x33; MIC_PERIOD_BYTES]);
    }
}
