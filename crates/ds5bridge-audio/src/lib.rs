//! Carry the controller's speaker, microphone and haptics — the capability
//! Linux has no driver for and the reason this project exists.
//!
//! Four owners, none of which can delay another:
//!
//! * the gadget-side **ALSA backend** owns the native USB PCM streams and
//!   touches nothing but two lock-free rings;
//! * the **engine** thread owns the two codec states and turns samples into
//!   frame pairs and back;
//! * the **transmitter** thread (`ds5-transport`) is the only writer to the
//!   controller, because the sequence counter, the packet counter and the
//!   set-state block are shared by every output report;
//! * the input **hot path** (the bridge crate) pushes microphone frames into
//!   one ring and stores one shared byte, and is otherwise untouched — audio
//!   must never cost input anything.
//!
//! The transmitter is started here because audio is its busiest producer, but
//! it is not an audio component: rumble, lights and adaptive triggers go
//! through it too. All of these pieces are mandatory for native USB identity;
//! startup fails if any one of them cannot be created.

// Denied rather than forbidden: the rings are the one module that needs
// `unsafe` (the SPSC cell contract), and they opt in explicitly and carry
// their own safety argument and tests. Everything else stays safe.
#![deny(unsafe_code)]
#![allow(clippy::needless_range_loop)]

pub mod alsa_backend;
pub mod codec;
pub mod engine;
pub mod gain;
pub mod ring;
pub mod uac_state;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::{Arc, Mutex};

use ds5bridge_core::telemetry::Metrics;
use ds5bridge_linux_io::transport::{AudioQueue, Doorbell, Message, ReportSink, Transmitter};

pub use ds5bridge_core::protocol::output::{
    MicrophoneSource, FEEDBACK_INTENSITY_ADJUSTMENT_STEP, MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
    MAX_SPEAKER_HARDWARE_GAIN, MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
};

pub use ds5bridge_linux_io::transport::{
    DEFAULT_AUDIO_BUFFER_LEN, DEFAULT_AUDIO_INTERVAL_US, MAX_AUDIO_BUFFER_LEN,
    MAX_AUDIO_INTERVAL_US, MIN_AUDIO_BUFFER_LEN, MIN_AUDIO_INTERVAL_US,
};
pub use engine::{Shared, SINK_FRAME_BYTES};
pub use gain::{AudioTrim, MAX_TRIM_MILLIBELS, MIN_TRIM_MILLIBELS, TRIM_STEP_MILLIBELS};
pub use ring::{ByteRing, MicRing, Waker};

use engine::{Command, Engine, MicrophoneEngine};

/// Interactive commands waiting for the single controller writer.
///
/// Encoded audio has its own preallocated drop-oldest queue, so a burst cannot
/// occupy these slots or hold rumble, trigger and light updates behind it.
const TRANSMITTER_CONTROL_CAPACITY: usize = 32;
use ring::ByteRing as Ring;

pub const MIN_HAPTICS_GAIN_PERCENT: u16 = 0;
pub const MAX_HAPTICS_GAIN_PERCENT: u16 = 200;
pub const HAPTICS_GAIN_STEP_PERCENT: u16 = 5;
pub const DEFAULT_HAPTICS_GAIN_PERCENT: u16 = 100;

pub fn feedback_adjustment_gain_percent(adjustment: i8) -> u16 {
    u16::try_from(
        100 + i16::from(adjustment.clamp(
            MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
            MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
        )),
    )
    .expect("the clamped feedback gain is non-negative")
}

/// Destination for the audible Opus block in each controller audio report.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AudioOutputRoute {
    #[default]
    Auto,
    BuiltIn,
    Headset,
    Off,
}

impl AudioOutputRoute {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::BuiltIn => "builtin",
            Self::Headset => "headset",
            Self::Off => "off",
        }
    }

    pub const fn code(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::BuiltIn => 1,
            Self::Headset => 2,
            Self::Off => 3,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Auto),
            1 => Some(Self::BuiltIn),
            2 => Some(Self::Headset),
            3 => Some(Self::Off),
            _ => None,
        }
    }
}

impl std::str::FromStr for AudioOutputRoute {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "builtin" => Ok(Self::BuiltIn),
            "headset" => Ok(Self::Headset),
            "off" => Ok(Self::Off),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Default)]
struct MicGateState {
    allowed: bool,
    host_active: bool,
    effective: Option<bool>,
}

/// Turns the controller microphone stream on only while the USB host consumes
/// it. The user's switch is permission; USB capture activity is demand.
pub(crate) struct MicGate {
    outbox: SyncSender<Message>,
    transmitter_waker: Arc<Doorbell>,
    state: Mutex<MicGateState>,
}

impl MicGate {
    fn new(outbox: SyncSender<Message>, transmitter_waker: Arc<Doorbell>) -> Self {
        Self {
            outbox,
            transmitter_waker,
            state: Mutex::new(MicGateState::default()),
        }
    }

    fn set_allowed(&self, allowed: bool) {
        self.update(|state| state.allowed = allowed);
    }

    pub(crate) fn set_host_active(&self, active: bool) {
        self.update(|state| state.host_active = active);
    }

    fn update(&self, change: impl FnOnce(&mut MicGateState)) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        change(&mut state);
        let effective = state.allowed && state.host_active;
        if state.effective == Some(effective) {
            return;
        }
        state.effective = Some(effective);
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetMic(effective),
        );
        ds5bridge_core::diagnostic::record(
            "audio",
            format_args!(
                "mic_gate allowed={} host_active={} effective={}",
                state.allowed, state.host_active, effective
            ),
        );
    }
}

fn send_transmitter(
    outbox: &SyncSender<Message>,
    transmitter_waker: &Doorbell,
    message: Message,
) -> bool {
    if outbox.send(message).is_err() {
        return false;
    }
    transmitter_waker.wake();
    true
}

fn stop_transmitter(outbox: &SyncSender<Message>, transmitter_waker: &Doorbell) {
    // Shutdown must never wait for a full control queue: the stop flag is the
    // authority, and the optional message only shortens the normal path.
    let _ = outbox.try_send(Message::Stop);
    transmitter_waker.wake();
}

/// Whole report pairs needed to cover the requested wall-clock duration.
///
/// Each encoded frame consumes a 512-sample host epoch, and one Bluetooth
/// audio report carries two frames. Rounding by reports keeps the final half
/// pair from being left pending in the engine.
fn tone_frames(millis: u32) -> u32 {
    let sample_frames = u64::from(millis) * codec::SAMPLE_RATE as u64;
    let sample_frames_per_report = 1_000 * engine::EPOCH_FRAMES as u64 * 2;
    let reports = sample_frames.div_ceil(sample_frames_per_report);
    (reports * 2) as u32
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("native ALSA backend unavailable: {0}")]
    Alsa(String),
    #[error("native audio codec unavailable: {0}")]
    Codec(#[from] codec::Error),
    #[error("cannot spawn {worker}: {source}")]
    Spawn {
        worker: &'static str,
        #[source]
        source: std::io::Error,
    },
}

/// The audio pipeline: ALSA backend workers, independent speaker and microphone
/// codec workers, and the transmitter that every controller report leaves
/// through.
pub struct Audio {
    outbox: SyncSender<Message>,
    transmitter_waker: Arc<Doorbell>,
    speaker: Sender<Command>,
    mic: Arc<MicGate>,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    engine: Option<std::thread::JoinHandle<()>>,
    microphone: Option<std::thread::JoinHandle<()>>,
    transmitter: Option<std::thread::JoinHandle<()>>,
    /// Dropped last: its rings outlive the engine threads that use them.
    backend: Option<alsa_backend::AlsaBackend>,
}

impl Audio {
    /// Bring up the codec, single controller writer and gadget-side ALSA PCM.
    /// Nothing is published until this complete mandatory pipeline succeeds.
    pub fn start_alsa<S: ReportSink + 'static>(
        writer: S,
        shared: Arc<Shared>,
        metrics: Arc<Metrics>,
        device: impl Into<String>,
    ) -> Result<Self, StartError> {
        // Capacity is burst allowance, not configured latency. The engine
        // consumes fixed codec epochs while ALSA may hand it larger chunks.
        let speaker_pcm = Arc::new(Ring::new(256 * 1024));
        let mic_pcm = Arc::new(Ring::new(64 * 1024));

        let (outbox, inbox) = std::sync::mpsc::sync_channel(TRANSMITTER_CONTROL_CAPACITY);
        let audio_queue = Arc::new(AudioQueue::new());
        let transmitter_waker = Arc::new(Doorbell::default());
        let mic = Arc::new(MicGate::new(outbox.clone(), Arc::clone(&transmitter_waker)));

        // Speaker PCM and microphone Opus wake different codec workers. They
        // are intentionally independent so neither direction can delay the
        // other under scheduler or codec load.
        let speaker_waker = Arc::new(Waker::default());
        let backend = alsa_backend::spawn(
            alsa_backend::AlsaConfig {
                device: device.into(),
            },
            Arc::clone(&speaker_pcm),
            Arc::clone(&mic_pcm),
            Arc::clone(&speaker_waker),
        )
        .map_err(StartError::Alsa)?;

        let (speaker, speaker_rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));

        // Codec construction is part of the synchronous identity gate.  A
        // live engine thread with a missing encoder or decoder would look
        // healthy while silently dropping one half of the native audio
        // contract.
        let mut engine_worker = Engine::new(
            Arc::clone(&audio_queue),
            Arc::clone(&transmitter_waker),
            speaker_rx,
            Arc::clone(&shared),
            Arc::clone(&metrics),
            speaker_pcm,
        )?;
        let mut microphone_worker =
            MicrophoneEngine::new(Arc::clone(&shared), Arc::clone(&metrics), mic_pcm)?;

        let transmitter = {
            let stop = Arc::clone(&stop);
            let transmitter = Transmitter::new(
                writer,
                inbox,
                audio_queue,
                Arc::clone(&transmitter_waker),
                Arc::clone(&metrics),
            );
            std::thread::Builder::new()
                .name("ds5-transmit".into())
                .spawn(move || transmitter.run(&stop))
                .map_err(|source| StartError::Spawn {
                    worker: "controller output transmitter",
                    source,
                })?
        };

        let engine = {
            let engine_stop = Arc::clone(&stop);
            match std::thread::Builder::new()
                .name("ds5bridge-speaker-codec".into())
                .spawn(move || engine_worker.run(&engine_stop))
            {
                Ok(thread) => thread,
                Err(source) => {
                    stop.store(true, Ordering::Release);
                    stop_transmitter(&outbox, &transmitter_waker);
                    let _ = transmitter.join();
                    return Err(StartError::Spawn {
                        worker: "speaker codec engine",
                        source,
                    });
                }
            }
        };

        speaker_waker.attach(engine.thread().clone());

        let microphone = {
            let microphone_stop = Arc::clone(&stop);
            match std::thread::Builder::new()
                .name("ds5bridge-microphone-codec".into())
                .spawn(move || microphone_worker.run(&microphone_stop))
            {
                Ok(thread) => thread,
                Err(source) => {
                    stop.store(true, Ordering::Release);
                    engine.thread().unpark();
                    stop_transmitter(&outbox, &transmitter_waker);
                    let _ = engine.join();
                    let _ = transmitter.join();
                    return Err(StartError::Spawn {
                        worker: "microphone codec engine",
                        source,
                    });
                }
            }
        };
        shared.mic_waker.attach(microphone.thread().clone());

        Ok(Audio {
            outbox,
            transmitter_waker,
            speaker,
            mic,
            shared,
            stop,
            engine: Some(engine),
            microphone: Some(microphone),
            transmitter: Some(transmitter),
            backend: Some(backend),
        })
    }

    /// Whether the mandatory gadget-side PCM workers are still servicing both
    /// directions.
    pub fn host_healthy(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(alsa_backend::AlsaBackend::is_healthy)
    }

    pub fn host_failure(&self) -> Option<String> {
        self.backend
            .as_ref()
            .and_then(alsa_backend::AlsaBackend::failure_reason)
    }

    /// Whether the codec and controller-output workers are still alive.
    pub fn workers_healthy(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
            && self
                .microphone
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
            && self
                .transmitter
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
    }

    /// Whether the complete audio and output pipeline is still alive.
    ///
    /// Native USB identity depends on more than the ALSA endpoints: the codec
    /// engine and the single controller writer are equally mandatory.  A
    /// finished worker must therefore close the parent USB device instead of
    /// leaving a controller that enumerates but silently drops audio or output
    /// reports.
    pub fn is_healthy(&self) -> bool {
        self.workers_healthy() && self.host_healthy()
    }

    pub fn failure_reason(&self) -> Option<String> {
        if self
            .engine
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
        {
            return Some("speaker codec engine stopped unexpectedly".into());
        }
        if self
            .microphone
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
        {
            return Some("microphone codec engine stopped unexpectedly".into());
        }
        if self
            .transmitter
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
        {
            return Some("controller output transmitter stopped unexpectedly".into());
        }
        if !self.host_healthy() {
            return Some(
                self.host_failure()
                    .unwrap_or_else(|| "audio host backend stopped unexpectedly".into()),
            );
        }
        None
    }

    /// Hand a wired output report (rumble, lightbar, triggers) to the
    /// transmitter.
    pub fn forward_output(&self, report: Vec<u8>) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::Output(report),
        );
    }

    pub fn set_mic(&self, enabled: bool) {
        self.mic.set_allowed(enabled);
    }

    pub fn set_host_mic_active(&self, active: bool) {
        self.mic.set_host_active(active);
    }

    pub fn set_host_playback_active(&self, active: bool) {
        self.command(Command::HostPlayback(active));
    }

    pub fn set_output_route(&self, route: AudioOutputRoute) {
        self.command(Command::OutputRoute(route));
    }

    pub fn set_haptics(&self, enabled: bool) {
        self.command(Command::Haptics(enabled));
    }

    pub fn set_haptics_gain(&self, percent: u16) {
        self.command(Command::HapticsGain(percent));
    }

    pub fn set_microphone_source(&self, source: MicrophoneSource) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetMicrophoneSource(source),
        );
    }

    pub fn set_speaker_hardware_gain(&self, gain: u8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetSpeakerHardwareGain(gain),
        );
    }

    pub fn set_feedback_intensity(&self, rumble_adjustment: i8, trigger_adjustment: i8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetFeedbackIntensity {
                rumble_adjustment,
                trigger_adjustment,
            },
        );
    }

    /// Set the optional bridge-side calibration. Unity is bit-exact and is the
    /// default; this never represents the host's native UAC volume control.
    pub fn set_trim(&self, trim: AudioTrim) {
        let trim = trim.clamped();
        self.shared.set_microphone_trim(trim.microphone_mb);
        self.command(Command::Trim(trim));
    }

    /// Play a self-test tone for `millis`, generated inside the daemon.
    pub fn play_test_tone(&self, millis: u32) {
        self.command(Command::Tone {
            frames: tone_frames(millis),
        });
    }

    /// Drive the motors for `millis`, so the player can feel the path.
    pub fn rumble_test(&self, millis: u32, strength: u8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::RumbleTest { millis, strength },
        );
    }

    /// How much the controller is asked to buffer. Takes effect on the next
    /// audio report, with no restart.
    pub fn set_buffer_len(&self, len: u8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetBufferLen(len),
        );
    }

    /// The gap between audio reports, in microseconds. Tuned by ear because
    /// the controller's true consumption rate has never been verified.
    pub fn set_audio_interval(&self, micros: u32) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetAudioInterval(micros),
        );
    }

    /// Refresh the audio status on the firmware's cadence, or only on demand.
    pub fn set_keepalive(&self, on: bool) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetKeepalive(on),
        );
    }

    fn command(&self, command: Command) {
        let _ = self.speaker.send(command);
        if let Some(handle) = &self.engine {
            handle.thread().unpark();
        }
    }

    /// A cloneable handle for the control plane. A send to a stopped pipeline
    /// is silently dropped, which for a toggle on a bridge that is going away
    /// is the right outcome.
    pub fn handle(&self) -> AudioHandle {
        AudioHandle {
            outbox: self.outbox.clone(),
            transmitter_waker: Arc::clone(&self.transmitter_waker),
            speaker: self.speaker.clone(),
            mic: Arc::clone(&self.mic),
            shared: Arc::clone(&self.shared),
            engine: self.engine.as_ref().map(|handle| handle.thread().clone()),
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Waking the engine matters: it parks when there is no work, and a
        // stop flag alone would leave it asleep until its bound expired.
        if let Some(handle) = &self.engine {
            handle.thread().unpark();
        }
        if let Some(handle) = &self.microphone {
            handle.thread().unpark();
        }
        stop_transmitter(&self.outbox, &self.transmitter_waker);
        for thread in [
            self.engine.take(),
            self.microphone.take(),
            self.transmitter.take(),
        ]
        .into_iter()
        .flatten()
        {
            let _ = thread.join();
        }
        // Only now tear ALSA down: its workers share rings with the engine.
        self.backend.take();
    }
}

/// Control-plane access to a running pipeline.
#[derive(Clone)]
pub struct AudioHandle {
    outbox: SyncSender<Message>,
    transmitter_waker: Arc<Doorbell>,
    speaker: Sender<Command>,
    mic: Arc<MicGate>,
    shared: Arc<Shared>,
    engine: Option<std::thread::Thread>,
}

impl AudioHandle {
    pub fn forward_output(&self, report: Vec<u8>) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::Output(report),
        );
    }

    pub fn set_mic(&self, enabled: bool) {
        self.mic.set_allowed(enabled);
    }

    pub fn set_host_mic_active(&self, active: bool) {
        self.mic.set_host_active(active);
    }

    pub fn set_host_playback_active(&self, active: bool) {
        self.command(Command::HostPlayback(active));
    }

    pub fn set_output_route(&self, route: AudioOutputRoute) {
        self.command(Command::OutputRoute(route));
    }

    pub fn set_haptics(&self, enabled: bool) {
        self.command(Command::Haptics(enabled));
    }

    pub fn set_haptics_gain(&self, percent: u16) {
        self.command(Command::HapticsGain(percent));
    }

    pub fn set_microphone_source(&self, source: MicrophoneSource) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetMicrophoneSource(source),
        );
    }

    pub fn set_speaker_hardware_gain(&self, gain: u8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetSpeakerHardwareGain(gain),
        );
    }

    pub fn set_feedback_intensity(&self, rumble_adjustment: i8, trigger_adjustment: i8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetFeedbackIntensity {
                rumble_adjustment,
                trigger_adjustment,
            },
        );
    }

    pub fn set_trim(&self, trim: AudioTrim) {
        let trim = trim.clamped();
        self.shared.set_microphone_trim(trim.microphone_mb);
        self.command(Command::Trim(trim));
    }

    pub fn play_test_tone(&self, millis: u32) {
        self.command(Command::Tone {
            frames: tone_frames(millis),
        });
    }

    pub fn rumble_test(&self, millis: u32, strength: u8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::RumbleTest { millis, strength },
        );
    }

    pub fn set_buffer_len(&self, len: u8) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetBufferLen(len),
        );
    }

    pub fn set_audio_interval(&self, micros: u32) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetAudioInterval(micros),
        );
    }

    pub fn set_keepalive(&self, on: bool) {
        send_transmitter(
            &self.outbox,
            &self.transmitter_waker,
            Message::SetKeepalive(on),
        );
    }

    fn command(&self, command: Command) {
        if self.speaker.send(command).is_ok() {
            if let Some(engine) = &self.engine {
                engine.unpark();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, TrySendError};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use ds5bridge_linux_io::transport::{Doorbell, Message};

    use super::{
        tone_frames, AudioHandle, AudioOutputRoute, Command, TRANSMITTER_CONTROL_CAPACITY,
    };

    #[test]
    fn a_sixty_second_tone_is_not_capped_or_left_as_a_half_pair() {
        assert_eq!(tone_frames(0), 0);
        assert_eq!(tone_frames(60_000), 5_626);
        assert_eq!(tone_frames(60_000) % 2, 0);
    }

    #[test]
    fn controller_control_inbox_has_a_hard_memory_bound() {
        let (outbox, _inbox) = mpsc::sync_channel(TRANSMITTER_CONTROL_CAPACITY);
        for _ in 0..TRANSMITTER_CONTROL_CAPACITY {
            outbox
                .try_send(Message::SetMic(false))
                .expect("the advertised capacity must be usable");
        }
        assert!(matches!(
            outbox.try_send(Message::SetMic(false)),
            Err(TrySendError::Full(Message::SetMic(false)))
        ));
    }

    #[test]
    fn shutdown_never_blocks_on_a_full_control_inbox() {
        let (outbox, _inbox) = mpsc::sync_channel(TRANSMITTER_CONTROL_CAPACITY);
        for _ in 0..TRANSMITTER_CONTROL_CAPACITY {
            outbox.try_send(Message::SetMic(false)).unwrap();
        }
        let started = Instant::now();
        super::stop_transmitter(&outbox, &Doorbell::default());
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn control_handle_wakes_an_idle_audio_engine() {
        let (outbox, _inbox) = mpsc::sync_channel(TRANSMITTER_CONTROL_CAPACITY);
        let (speaker, commands) = mpsc::channel();
        let transmitter_waker = Arc::new(Doorbell::default());
        // Consume any unrelated permit before measuring this handle's wake.
        std::thread::park_timeout(Duration::ZERO);
        let handle = AudioHandle {
            mic: Arc::new(super::MicGate::new(
                outbox.clone(),
                Arc::clone(&transmitter_waker),
            )),
            outbox,
            transmitter_waker,
            speaker,
            shared: Arc::new(super::Shared::new()),
            engine: Some(std::thread::current()),
        };

        handle.set_output_route(AudioOutputRoute::Off);
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::OutputRoute(AudioOutputRoute::Off))
        ));
        let started = Instant::now();
        std::thread::park_timeout(Duration::from_secs(1));
        assert!(started.elapsed() < Duration::from_millis(100));
    }
}
