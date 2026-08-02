//! One controller-to-native-composite session.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ds5bridge_audio::{Audio, AudioHandle, AudioOutputRoute, MicrophoneSource};
use ds5bridge_core::telemetry::Metrics;
use ds5bridge_core::usb::{HidControlState, HidReportType};
use ds5bridge_linux_io::gadget::functionfs::{Error as FunctionFsError, Event};
use ds5bridge_linux_io::hidraw::{Error as HidRawError, HidRaw};

use super::gadget::{GadgetPaths, HidTransport, NativeGadget};
use super::microphone::MicrophoneReceiver;
use super::{discover_hooked, ControllerFeatures, HookedController, SonyIdentityAuthorization};
use crate::POLL_SLICE;

const START_TIMEOUT: Duration = Duration::from_secs(5);
const OUTPUT_DISABLED_SLICE: Duration = Duration::from_millis(5);
const WIRED_INPUT_LENGTH: usize = 64;
const WIRED_OUTPUT_LENGTH: usize = 48;
const WIRED_OUTPUT_COMPAT_LENGTH: usize = 64;
const WIRED_INPUT_ID: u8 = 0x01;
const WIRED_OUTPUT_ID: u8 = 0x02;
const WIRED_JACK_OFFSET: usize = 54;
const UAC_STATE_DEVICE: &str = "/dev/ds5bridge-uac-state";
const INPUT_QUEUE_DEPTH: usize = 4;
const INPUT_EIO_RETRY_LIMIT: u8 = 4;
const INPUT_EIO_RETRY_DELAY: Duration = Duration::from_millis(2);
const STICK_ACTIVITY_DEADZONE: u8 = 20;
const TRIGGER_ACTIVITY_DEADZONE: u8 = 8;

struct ActivityClock {
    started: Instant,
    last_ns: AtomicU64,
}

impl ActivityClock {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last_ns: AtomicU64::new(0),
        }
    }

    fn observe(&self, report: &[u8]) {
        if input_has_user_activity(report) {
            self.last_ns
                .store(self.started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }

    fn idle_for(&self) -> Duration {
        let now = self.started.elapsed();
        now.saturating_sub(Duration::from_nanos(self.last_ns.load(Ordering::Relaxed)))
    }
}

fn input_has_user_activity(report: &[u8]) -> bool {
    if report.len() != WIRED_INPUT_LENGTH || report.first() != Some(&WIRED_INPUT_ID) {
        return false;
    }

    let stick_active = report[1..=4]
        .iter()
        .any(|value| value.abs_diff(128) > STICK_ACTIVITY_DEADZONE);
    let trigger_active =
        report[5] > TRIGGER_ACTIVITY_DEADZONE || report[6] > TRIGGER_ACTIVITY_DEADZONE;
    let buttons_active = report[8] != 0x08 || report[9] != 0 || report[10] & 0xF7 != 0;
    let touch_active = report[33] & 0x80 == 0 || report[37] & 0x80 == 0;

    stick_active || trigger_active || buttons_active || touch_active
}

/// Normalize userspace hidraw writes to the native DualSense output size.
///
/// The measured USB report descriptor declares report `0x02` as 48 bytes,
/// and `hid-playstation` writes that exact size. Some applications instead
/// write a full 64-byte interrupt packet. Physical DualSense firmware accepts
/// the zero-padded form, so the virtual device must preserve that compatibility
/// without exposing the padding to the transport merge.
fn canonical_wired_output(report: &[u8]) -> Option<[u8; WIRED_OUTPUT_LENGTH]> {
    if !(WIRED_OUTPUT_LENGTH..=WIRED_OUTPUT_COMPAT_LENGTH).contains(&report.len())
        || report.first() != Some(&WIRED_OUTPUT_ID)
    {
        return None;
    }

    let mut canonical = [0u8; WIRED_OUTPUT_LENGTH];
    canonical.copy_from_slice(&report[..WIRED_OUTPUT_LENGTH]);
    Some(canonical)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Options {
    pub output_route: AudioOutputRoute,
    pub haptics: bool,
    pub microphone: bool,
    pub microphone_source: MicrophoneSource,
    pub speaker_hardware_gain: u8,
    pub rumble_intensity_adjustment: i8,
    pub haptics_intensity_adjustment: i8,
    pub trigger_intensity_adjustment: i8,
    pub buffer_len: u8,
    pub interval_us: u32,
    pub hid_poll_mode: ds5bridge_core::usb::HidPollMode,
    pub trim: ds5bridge_audio::AudioTrim,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            output_route: AudioOutputRoute::Auto,
            haptics: true,
            microphone: true,
            microphone_source: MicrophoneSource::Auto,
            speaker_hardware_gain: 0,
            rumble_intensity_adjustment: 0,
            haptics_intensity_adjustment: 0,
            trigger_intensity_adjustment: 0,
            buffer_len: ds5bridge_audio::DEFAULT_AUDIO_BUFFER_LEN,
            interval_us: ds5bridge_audio::DEFAULT_AUDIO_INTERVAL_US,
            hid_poll_mode: ds5bridge_core::usb::DEFAULT_HID_POLL_MODE,
            trim: ds5bridge_audio::AudioTrim::UNITY,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no hooked Bluetooth DualSense is connected")]
    NoController,
    #[error("{0} hooked Bluetooth DualSense controllers are connected; controller selection is required")]
    MultipleControllers(usize),
    #[error("cannot safely recycle the hooked HID nodes without disconnecting Bluetooth")]
    RecycleFailed,
    #[error("hooked controller {0} did not recreate its HID node")]
    ControllerDidNotReturn(String),
    #[error("feature MAC {feature} does not match hooked controller {hooked}")]
    IdentityMismatch { hooked: String, feature: String },
    #[error("standing claim is for {claimed}, but the connected controller is {connected}")]
    ClaimAddressMismatch { claimed: String, connected: String },
    #[error(transparent)]
    Access(#[from] ds5bridge_linux_io::access::Error),
    #[error(transparent)]
    HidRaw(#[from] ds5bridge_linux_io::hidraw::Error),
    #[error(transparent)]
    Features(#[from] super::FeatureError),
    #[error(transparent)]
    Gadget(#[from] super::gadget::Error),
    #[error("microphone side channel: {0}")]
    Microphone(#[source] std::io::Error),
    #[error("native ALSA backend unavailable: {0}")]
    Audio(String),
    #[error("cannot spawn {worker}: {source}")]
    Spawn {
        worker: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("mandatory worker failed before the USB connection gate opened: {0}")]
    WorkerFailed(String),
    #[error("native session cleanup failed: {0}")]
    Cleanup(String),
}

impl Error {
    pub(crate) fn is_cleanup_failure(&self) -> bool {
        matches!(self, Self::Cleanup(_))
            || matches!(self, Self::Gadget(error) if error.is_cleanup_failure())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

struct WorkerFailure {
    failed: AtomicBool,
    reason: Mutex<Option<String>>,
}

#[derive(Clone, Copy)]
struct InputFrame {
    report: [u8; WIRED_INPUT_LENGTH],
    arrival_ns: u64,
}

struct InputState {
    frames: VecDeque<InputFrame>,
}

struct InputMailbox {
    state: Mutex<InputState>,
    updated: Condvar,
}

impl InputMailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(InputState {
                frames: VecDeque::with_capacity(INPUT_QUEUE_DEPTH),
            }),
            updated: Condvar::new(),
        }
    }

    /// Returns `None` for malformed input and whether an old frame had to be
    /// discarded for a valid report. Keeping the newest bounded burst avoids
    /// both Bluetooth pair coalescing and unbounded latency under backpressure.
    fn publish(&self, candidate: &[u8], arrival_ns: u64) -> Option<bool> {
        let mut report = [0u8; WIRED_INPUT_LENGTH];
        if !update_latest_input(&mut report, candidate) {
            return None;
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dropped = state.frames.len() == INPUT_QUEUE_DEPTH;
        if dropped {
            state.frames.pop_front();
        }
        state.frames.push_back(InputFrame { report, arrival_ns });
        self.updated.notify_one();
        Some(dropped)
    }

    fn wait(&self, timeout: Duration) -> Option<InputFrame> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (mut state, _) = self
            .updated
            .wait_timeout_while(state, timeout, |state| state.frames.is_empty())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.frames.pop_front()
    }
}

impl WorkerFailure {
    fn new() -> Self {
        Self {
            failed: AtomicBool::new(false),
            reason: Mutex::new(None),
        }
    }

    fn record(&self, worker: &str, result: std::result::Result<(), String>, stop: &AtomicBool) {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let reason = match result {
            Ok(()) => format!("{worker} stopped unexpectedly"),
            Err(error) => format!("{worker}: {error}"),
        };
        *self
            .reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(reason);
        self.failed.store(true, Ordering::Release);
    }

    fn reason(&self) -> Option<String> {
        self.reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

pub struct NativeSession {
    stop: Arc<AtomicBool>,
    usb_enabled: Arc<AtomicBool>,
    failure: Arc<WorkerFailure>,
    workers: Vec<(&'static str, JoinHandle<()>)>,
    pending_transport: Option<HidTransport>,
    audio: Option<Audio>,
    microphone: Option<MicrophoneReceiver>,
    gadget: Option<NativeGadget>,
    claim: Option<ds5bridge_linux_io::access::Claim>,
    real_mac: String,
    virtual_mac: String,
    unavailable_features: Vec<u8>,
    activity: Arc<ActivityClock>,
}

struct PreparedSession {
    controller: HidRaw,
    writer: HidRaw,
    control_state: HidControlState,
    shared: Arc<ds5bridge_audio::Shared>,
    microphone: MicrophoneReceiver,
    gadget: NativeGadget,
    transport: HidTransport,
    real_mac: String,
    virtual_mac: String,
    unavailable_features: Vec<u8>,
}

impl NativeSession {
    /// Recover only objects proven to belong to a dead native session.
    ///
    /// Acquiring the native ownership lock happens before stale claim cleanup,
    /// so this cannot disturb a live session.
    pub fn recover_stale(runtime_dir: &Path) -> Result<()> {
        let _ownership = NativeGadget::acquire(GadgetPaths::new(runtime_dir))?;
        ds5bridge_linux_io::access::clear_stale_hooked()?;
        Ok(())
    }

    pub fn start_non_sony(
        metrics: Arc<Metrics>,
        options: Options,
        runtime_dir: &Path,
    ) -> Result<Self> {
        Self::start(metrics, options, None, None, runtime_dir)
    }

    pub fn start_sony(
        metrics: Arc<Metrics>,
        options: Options,
        authorization: SonyIdentityAuthorization,
        runtime_dir: &Path,
    ) -> Result<Self> {
        Self::start(metrics, options, Some(authorization), None, runtime_dir)
    }

    /// Start a production Sony-identity session while the supervisor retains
    /// the address-scoped claim across controller reconnects.
    pub(crate) fn start_sony_claimed(
        metrics: Arc<Metrics>,
        options: Options,
        authorization: SonyIdentityAuthorization,
        claimed_address: &str,
        claim: &ds5bridge_linux_io::access::Claim,
        runtime_dir: &Path,
    ) -> Result<Self> {
        Self::start(
            metrics,
            options,
            Some(authorization),
            Some((claimed_address, claim)),
            runtime_dir,
        )
    }

    fn start(
        metrics: Arc<Metrics>,
        options: Options,
        authorization: Option<SonyIdentityAuthorization>,
        external_claim: Option<(&str, &ds5bridge_linux_io::access::Claim)>,
        runtime_dir: &Path,
    ) -> Result<Self> {
        ds5bridge_core::diagnostic::record(
            "native",
            format_args!(
                "start output_route={} haptics={} mic={} buffer_len={} interval_us={} hid_poll_mode={} sony_identity={} external_claim={}",
                options.output_route.as_str(),
                options.haptics,
                options.microphone,
                options.buffer_len,
                options.interval_us,
                options.hid_poll_mode,
                authorization.is_some(),
                external_claim.is_some()
            ),
        );
        // This lock is the first mutation boundary. A concurrent or older live
        // session is rejected before its claim or controller nodes are touched;
        // a dead owner's exact objects are recovered while the lock is held.
        let ownership = NativeGadget::acquire(GadgetPaths::new(runtime_dir))?;
        let initial = exactly_one(discover_hooked())?;
        ds5bridge_core::diagnostic::record(
            "native",
            format_args!(
                "controller_selected address={} hidraw={}",
                initial.address,
                initial.hidraw_path.display()
            ),
        );

        let mut owned_claim = None;
        let prepared = {
            let active_claim = match external_claim {
                Some((claimed_address, claim)) => {
                    if claimed_address != initial.address {
                        return Err(Error::ClaimAddressMismatch {
                            claimed: claimed_address.into(),
                            connected: initial.address,
                        });
                    }
                    claim
                }
                None => {
                    owned_claim = Some(ds5bridge_linux_io::access::Claim::engage_hooked_for(
                        &initial.address,
                    )?);
                    owned_claim
                        .as_ref()
                        .expect("the standalone session just created its claim")
                }
            };

            (|| -> Result<PreparedSession> {
                if !ds5bridge_linux_io::access::recycle_hooked_nodes(&initial.address) {
                    return Err(Error::RecycleFailed);
                }
                active_claim.reassert()?;

                let controller_info = wait_for_controller(&initial.address, START_TIMEOUT)
                    .ok_or_else(|| Error::ControllerDidNotReturn(initial.address.clone()))?;
                let mut controller = HidRaw::open(&controller_info.hidraw_path)?;
                let features = ControllerFeatures::read(&mut controller)?;
                if features.real_mac() != controller_info.address {
                    return Err(Error::IdentityMismatch {
                        hooked: controller_info.address,
                        feature: features.real_mac().into(),
                    });
                }

                let real_mac = features.real_mac().to_owned();
                let virtual_mac = features.virtual_mac().to_owned();
                let unavailable_features = features.unavailable().keys().copied().collect();
                ds5bridge_core::diagnostic::record(
                    "native",
                    format_args!(
                        "features real_mac={} virtual_mac={} unavailable={:?}",
                        features.real_mac(),
                        features.virtual_mac(),
                        features.unavailable().keys().collect::<Vec<_>>()
                    ),
                );
                let control_state = features.control_state().clone();
                let shared = Arc::new(ds5bridge_audio::Shared::new());
                let microphone_path = ds5bridge_core::protocol::microphone_socket_path(
                    runtime_dir,
                    &controller_info.address,
                )
                .ok_or_else(|| Error::IdentityMismatch {
                    hooked: controller_info.address.clone(),
                    feature: features.real_mac().into(),
                })?;
                let microphone = MicrophoneReceiver::start(
                    microphone_path,
                    Arc::clone(&shared),
                    Arc::clone(&metrics),
                )
                .map_err(Error::Microphone)?;
                let writer = controller.try_clone()?;
                let (gadget, transport) = match authorization.as_ref() {
                    Some(authorization) => {
                        NativeGadget::create_sony_owned(ownership, authorization)?
                    }
                    None => NativeGadget::create_non_sony_owned(ownership)?,
                };
                ds5bridge_core::diagnostic::record("native", "gadget_created_disconnected");

                Ok(PreparedSession {
                    controller,
                    writer,
                    control_state,
                    shared,
                    microphone,
                    gadget,
                    transport,
                    real_mac,
                    virtual_mac,
                    unavailable_features,
                })
            })()
        };
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return Err(rollback_standalone_claim(error, owned_claim)),
        };
        let PreparedSession {
            controller,
            writer,
            control_state,
            shared,
            microphone,
            gadget,
            transport,
            real_mac,
            virtual_mac,
            unavailable_features,
        } = prepared;
        let activity = Arc::new(ActivityClock::new());
        let mut session = Self {
            stop: Arc::new(AtomicBool::new(false)),
            usb_enabled: Arc::new(AtomicBool::new(false)),
            failure: Arc::new(WorkerFailure::new()),
            workers: Vec::new(),
            pending_transport: Some(transport),
            audio: None,
            microphone: Some(microphone),
            gadget: Some(gadget),
            claim: owned_claim,
            real_mac,
            virtual_mac,
            unavailable_features,
            activity,
        };
        let startup = (|| -> Result<()> {
            session
                .gadget
                .as_ref()
                .expect("session owns the gadget")
                .set_hid_poll_mode(options.hid_poll_mode)?;
            ds5bridge_core::diagnostic::record(
                "native",
                format_args!("hid_poll_configured mode={}", options.hid_poll_mode),
            );
            session
                .gadget
                .as_ref()
                .expect("session owns the gadget")
                .wait_for_internal_pcm(START_TIMEOUT)?;
            ds5bridge_core::diagnostic::record("native", "internal_pcm_ready");
            let audio = Audio::start_alsa(
                writer,
                Arc::clone(&shared),
                Arc::clone(&metrics),
                ds5bridge_audio::alsa_backend::INTERNAL_PCM,
            )
            .map_err(|error| Error::Audio(error.to_string()))?;
            session.audio = Some(audio);
            ds5bridge_core::diagnostic::record("native", "audio_pipeline_started");
            let audio = session
                .audio
                .as_ref()
                .expect("the native ALSA backend was just installed");
            if !audio.is_healthy() {
                return Err(Error::Audio(audio.failure_reason().unwrap_or_else(|| {
                    "an audio worker stopped during startup".into()
                })));
            }
            audio.set_output_route(options.output_route);
            audio.set_haptics(options.haptics);
            audio.set_haptics_gain(ds5bridge_audio::feedback_adjustment_gain_percent(
                options.haptics_intensity_adjustment,
            ));
            audio.set_microphone_source(options.microphone_source);
            audio.set_mic(options.microphone);
            audio.set_speaker_hardware_gain(options.speaker_hardware_gain);
            audio.set_feedback_intensity(
                options.rumble_intensity_adjustment,
                options.trigger_intensity_adjustment,
            );
            audio.set_trim(options.trim);
            audio.set_buffer_len(options.buffer_len);
            audio.set_audio_interval(options.interval_us.clamp(
                ds5bridge_audio::MIN_AUDIO_INTERVAL_US,
                ds5bridge_audio::MAX_AUDIO_INTERVAL_US,
            ));
            ds5bridge_core::diagnostic::record(
                "native",
                format_args!(
                    "audio_configured output_route={} haptics={} mic={} mic_source={} speaker_hardware_gain={} rumble_intensity_adjustment={} haptics_intensity_adjustment={} trigger_intensity_adjustment={} buffer_len={} interval_us={}",
                    options.output_route.as_str(),
                    options.haptics,
                    options.microphone,
                    options.microphone_source.as_str(),
                    options.speaker_hardware_gain,
                    options.rumble_intensity_adjustment,
                    options.haptics_intensity_adjustment,
                    options.trigger_intensity_adjustment,
                    options.buffer_len,
                    options.interval_us.clamp(
                        ds5bridge_audio::MIN_AUDIO_INTERVAL_US,
                        ds5bridge_audio::MAX_AUDIO_INTERVAL_US
                    )
                ),
            );
            let transport = session
                .pending_transport
                .take()
                .expect("transport remains owned until workers start");
            session.spawn_workers(controller, transport, control_state, shared, metrics)?;
            ds5bridge_core::diagnostic::record("native", "workers_started");

            if !session.is_healthy() {
                return Err(Error::WorkerFailed(
                    session
                        .failure_reason()
                        .unwrap_or_else(|| "a mandatory worker stopped unexpectedly".into()),
                ));
            }
            session
                .gadget
                .as_mut()
                .expect("session owns the gadget")
                .connect()?;
            ds5bridge_core::diagnostic::record("native", "usb_connected");
            Ok(())
        })();

        match startup {
            Ok(()) => {
                ds5bridge_core::diagnostic::record("native", "start_complete");
                Ok(session)
            }
            Err(error) => {
                ds5bridge_core::diagnostic::record(
                    "native",
                    format_args!("startup_error error={error}"),
                );
                let startup_reason = error.to_string();
                match session.shutdown_inner() {
                    Ok(()) => Err(error),
                    Err(cleanup) => Err(Error::Cleanup(format!(
                        "startup failed: {startup_reason}; rollback failed: {cleanup}"
                    ))),
                }
            }
        }
    }

    fn spawn_workers(
        &mut self,
        controller: HidRaw,
        transport: HidTransport,
        control_state: HidControlState,
        shared: Arc<ds5bridge_audio::Shared>,
        metrics: Arc<Metrics>,
    ) -> Result<()> {
        let handle = self
            .audio
            .as_ref()
            .expect("audio was validated before workers")
            .handle();
        let HidTransport {
            control,
            input,
            output,
        } = transport;
        let control_handle = handle.clone();
        let control_enabled = Arc::clone(&self.usb_enabled);
        let input_enabled = Arc::clone(&self.usb_enabled);
        let output_enabled = Arc::clone(&self.usb_enabled);
        let input_reader_metrics = Arc::clone(&metrics);
        let input_writer_metrics = Arc::clone(&metrics);
        let input_mailbox = Arc::new(InputMailbox::new());
        let input_reader_mailbox = Arc::clone(&input_mailbox);
        let input_started = Instant::now();
        let input_activity = Arc::clone(&self.activity);
        let uac_handle = handle.clone();

        self.spawn("FunctionFS control", move |stop| {
            run_control(
                control,
                control_state,
                control_handle,
                control_enabled,
                stop,
            )
        })?;
        self.spawn("Bluetooth input", move |stop| {
            run_input_reader(
                controller,
                input_reader_mailbox,
                shared,
                input_reader_metrics,
                input_started,
                input_activity,
                stop,
            )
        })?;
        self.spawn("USB input", move |stop| {
            run_input_writer(
                input,
                input_mailbox,
                input_writer_metrics,
                input_enabled,
                input_started,
                stop,
            )
        })?;
        self.spawn("HID output", move |stop| {
            run_output(output, handle, metrics, output_enabled, stop)
        })?;
        self.spawn("UAC state", move |stop| run_uac_state(uac_handle, stop))?;
        Ok(())
    }

    fn spawn<F>(&mut self, name: &'static str, run: F) -> Result<()>
    where
        F: FnOnce(&AtomicBool) -> std::result::Result<(), String> + Send + 'static,
    {
        let stop = Arc::clone(&self.stop);
        let failure = Arc::clone(&self.failure);
        let worker = std::thread::Builder::new()
            .name(format!(
                "ds5-native-{}",
                name.to_ascii_lowercase().replace(' ', "-")
            ))
            .spawn(move || {
                ds5bridge_core::diagnostic::record("worker", format_args!("start name={name}"));
                let result = run(&stop);
                match &result {
                    Ok(()) => ds5bridge_core::diagnostic::record(
                        "worker",
                        format_args!("stop name={name} result=ok"),
                    ),
                    Err(error) => ds5bridge_core::diagnostic::record(
                        "worker",
                        format_args!("stop name={name} error={error}"),
                    ),
                }
                failure.record(name, result, &stop);
            })
            .map_err(|source| Error::Spawn {
                worker: name,
                source,
            })?;
        self.workers.push((name, worker));
        Ok(())
    }

    pub fn real_mac(&self) -> &str {
        &self.real_mac
    }

    pub fn virtual_mac(&self) -> &str {
        &self.virtual_mac
    }

    pub fn unavailable_features(&self) -> &[u8] {
        &self.unavailable_features
    }

    pub fn idle_for(&self) -> Duration {
        self.activity.idle_for()
    }

    pub fn set_audio(
        &self,
        output_route: Option<AudioOutputRoute>,
        haptics: Option<bool>,
        microphone: Option<bool>,
        microphone_source: Option<MicrophoneSource>,
    ) {
        let Some(audio) = self.audio.as_ref() else {
            return;
        };
        if let Some(route) = output_route {
            audio.set_output_route(route);
        }
        if let Some(enabled) = haptics {
            audio.set_haptics(enabled);
        }
        if let Some(source) = microphone_source {
            audio.set_microphone_source(source);
        }
        if let Some(enabled) = microphone {
            audio.set_mic(enabled);
        }
    }

    pub fn set_controller_tuning(
        &self,
        speaker_hardware_gain: u8,
        rumble_adjustment: i8,
        haptics_adjustment: i8,
        trigger_adjustment: i8,
    ) {
        if let Some(audio) = self.audio.as_ref() {
            audio.set_speaker_hardware_gain(speaker_hardware_gain);
            audio.set_haptics_gain(ds5bridge_audio::feedback_adjustment_gain_percent(
                haptics_adjustment,
            ));
            audio.set_feedback_intensity(rumble_adjustment, trigger_adjustment);
        }
    }

    pub fn set_audio_buffer(&self, len: u8) {
        if let Some(audio) = self.audio.as_ref() {
            audio.set_buffer_len(len);
        }
    }

    pub fn set_audio_interval(&self, micros: u32) {
        if let Some(audio) = self.audio.as_ref() {
            audio.set_audio_interval(micros.clamp(
                ds5bridge_audio::MIN_AUDIO_INTERVAL_US,
                ds5bridge_audio::MAX_AUDIO_INTERVAL_US,
            ));
        }
    }

    pub fn set_audio_trim(&self, trim: ds5bridge_audio::AudioTrim) {
        if let Some(audio) = self.audio.as_ref() {
            audio.set_trim(trim);
        }
    }

    pub fn set_hid_poll_mode(&self, mode: ds5bridge_core::usb::HidPollMode) -> Result<()> {
        self.gadget
            .as_ref()
            .ok_or_else(|| Error::WorkerFailed("native gadget is not available".into()))?
            .set_hid_poll_mode(mode)?;
        ds5bridge_core::diagnostic::record("native", format_args!("hid_poll_changed mode={mode}"));
        Ok(())
    }

    pub fn set_audio_test_mode(&self, mode: ds5bridge_audio::AudioTestMode) {
        let Some(audio) = self.audio.as_ref() else {
            return;
        };
        audio.set_test_mode(mode);
    }

    pub fn is_healthy(&self) -> bool {
        !self.failure.failed.load(Ordering::Acquire)
            && self.workers.iter().all(|(_, worker)| !worker.is_finished())
            && self.audio.as_ref().is_some_and(Audio::is_healthy)
            && self
                .microphone
                .as_ref()
                .is_some_and(MicrophoneReceiver::is_healthy)
    }

    pub fn failure_reason(&self) -> Option<String> {
        self.failure
            .reason()
            .or_else(|| self.audio.as_ref().and_then(Audio::failure_reason))
            .or_else(|| {
                self.microphone
                    .as_ref()
                    .and_then(MicrophoneReceiver::failure_reason)
            })
    }

    pub fn shutdown(mut self) -> std::result::Result<(), String> {
        self.shutdown_inner()
    }

    fn shutdown_inner(&mut self) -> std::result::Result<(), String> {
        if self.workers.is_empty()
            && self.pending_transport.is_none()
            && self.audio.is_none()
            && self.microphone.is_none()
            && self.gadget.is_none()
            && self.claim.is_none()
        {
            return Ok(());
        }
        let mut failures = Vec::new();
        ds5bridge_core::diagnostic::record("native", "shutdown_begin");

        if let Some(gadget) = self.gadget.as_mut() {
            if let Err(error) = gadget.disconnect() {
                failures.push(error.to_string());
            }
        }
        self.usb_enabled.store(false, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        self.audio.take();
        self.microphone.take();
        self.pending_transport.take();
        if let Some(gadget) = self.gadget.as_mut() {
            if let Err(error) = gadget.unbind() {
                failures.push(error.to_string());
            }
        }
        for (name, worker) in self.workers.drain(..) {
            if worker.join().is_err() {
                failures.push(format!("{name} panicked"));
            }
        }
        if let Some(gadget) = self.gadget.take() {
            if let Err(error) = gadget.shutdown() {
                failures.push(error.to_string());
            }
        }
        if let Some(mut claim) = self.claim.take() {
            if let Err(error) = claim.try_release() {
                failures.push(format!("release controller claim: {error}"));
                self.claim = Some(claim);
            }
        }
        if failures.is_empty() {
            ds5bridge_core::diagnostic::record("native", "shutdown_complete");
            Ok(())
        } else {
            ds5bridge_core::diagnostic::record(
                "native",
                format_args!("shutdown_error failures={}", failures.join(" | ")),
            );
            Err(failures.join("; "))
        }
    }
}

fn rollback_standalone_claim(
    error: Error,
    mut claim: Option<ds5bridge_linux_io::access::Claim>,
) -> Error {
    let Some(claim) = claim.as_mut() else {
        return error;
    };
    match claim.try_release() {
        Ok(()) => error,
        Err(cleanup) => Error::Cleanup(format!(
            "startup failed: {error}; release standalone controller claim: {cleanup}"
        )),
    }
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        let _ = self.shutdown_inner();
    }
}

fn run_uac_state(audio: AudioHandle, stop: &AtomicBool) -> std::result::Result<(), String> {
    let mut reader = ds5bridge_audio::uac_state::UacStateReader::open(Path::new(UAC_STATE_DEVICE))
        .map_err(|error| format!("open {UAC_STATE_DEVICE}: {error}"))?;
    while !stop.load(Ordering::Acquire) {
        let Some(state) = reader
            .next_within(POLL_SLICE)
            .map_err(|error| format!("read {UAC_STATE_DEVICE}: {error}"))?
        else {
            continue;
        };
        audio.set_host_playback_active(state.playback_active);
        audio.set_host_mic_active(state.capture_active);
        ds5bridge_core::diagnostic::record(
            "uac",
            format_args!(
                "state generation={} playback_active={} capture_active={}",
                state.generation, state.playback_active, state.capture_active
            ),
        );
    }
    audio.set_host_playback_active(false);
    audio.set_host_mic_active(false);
    Ok(())
}

fn exactly_one(mut controllers: Vec<HookedController>) -> Result<HookedController> {
    match controllers.len() {
        0 => Err(Error::NoController),
        1 => Ok(controllers.remove(0)),
        count => Err(Error::MultipleControllers(count)),
    }
}

fn wait_for_controller(address: &str, timeout: Duration) -> Option<HookedController> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(controller) = discover_hooked()
            .into_iter()
            .find(|controller| controller.address == address)
        {
            return Some(controller);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

fn run_control(
    mut control: ds5bridge_linux_io::gadget::functionfs::FunctionFsHid,
    mut state: HidControlState,
    audio: AudioHandle,
    usb_enabled: Arc<AtomicBool>,
    stop: &AtomicBool,
) -> std::result::Result<(), String> {
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        match control.service_next_within(&mut state, POLL_SLICE) {
            Ok(Some(result)) => {
                ds5bridge_core::diagnostic::record(
                    "functionfs",
                    format_args!(
                        "event={:?} received_report={}",
                        result.event,
                        result.received_report.is_some()
                    ),
                );
                match result.event {
                    Event::Enable | Event::Resume => usb_enabled.store(true, Ordering::Release),
                    Event::Disable | Event::Suspend | Event::Unbind => {
                        usb_enabled.store(false, Ordering::Release)
                    }
                    Event::Bind | Event::Setup(_) => {}
                }
                if let Some(report) = result.received_report {
                    if report.report_type == HidReportType::Output
                        && report.report_id == WIRED_OUTPUT_ID
                    {
                        if let Some(canonical) = canonical_wired_output(&report.data) {
                            ds5bridge_core::diagnostic::record(
                                "functionfs",
                                format_args!(
                                    "wired_output report_id={} length={} canonical_length={}",
                                    report.report_id,
                                    report.data.len(),
                                    canonical.len()
                                ),
                            );
                            audio.forward_output(canonical.to_vec());
                        }
                    } else if report.report_type == HidReportType::Feature
                        && report.report_id == 0x08
                        && report.data.len() == 48
                    {
                        // USB feature 0x08/command 0x02 is accepted by a wired
                        // DualSense during application probing. Forwarding the
                        // same command over Bluetooth powers the controller
                        // off, so successful local consumption is intentional.
                        ds5bridge_core::diagnostic::record(
                            "functionfs",
                            format_args!(
                                "feature_consumed report_id={} command={}",
                                report.report_id,
                                report.data.get(1).copied().unwrap_or_default()
                            ),
                        );
                    }
                }
                if result.event == Event::Unbind {
                    break Ok(());
                }
            }
            Ok(None) => continue,
            Err(FunctionFsError::Ep0(error))
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ESHUTDOWN | libc::ENODEV | libc::ENOTCONN)
                ) =>
            {
                break Ok(());
            }
            Err(error) => break Err(error.to_string()),
        }
    };
    usb_enabled.store(false, Ordering::Release);
    result
}

fn run_input_reader(
    mut controller: HidRaw,
    mailbox: Arc<InputMailbox>,
    shared: Arc<ds5bridge_audio::Shared>,
    metrics: Arc<Metrics>,
    started: Instant,
    activity: Arc<ActivityClock>,
    stop: &AtomicBool,
) -> std::result::Result<(), String> {
    let mut report = [0u8; ds5bridge_linux_io::hidraw::MAX_REPORT];
    let mut window_reports = 0u64;
    let mut window_malformed = 0u64;
    let mut window_dropped = 0u64;
    let mut consecutive_eio = 0u8;
    let mut since = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let length = match controller.read_report_within(&mut report, POLL_SLICE) {
            Ok(Some(length)) => {
                if consecutive_eio != 0 {
                    ds5bridge_core::diagnostic::record(
                        "hid",
                        format_args!("bluetooth_input_recovered eio_count={consecutive_eio}"),
                    );
                    consecutive_eio = 0;
                }
                length
            }
            Ok(None) => continue,
            Err(error) if retry_input_eio(&mut consecutive_eio, &error) => {
                ds5bridge_core::diagnostic::record(
                    "hid",
                    format_args!("bluetooth_input_eio retry={consecutive_eio}"),
                );
                std::thread::sleep(INPUT_EIO_RETRY_DELAY);
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        let arrival = started.elapsed().as_nanos() as u64;
        activity.observe(&report[..length]);
        match mailbox.publish(&report[..length], arrival) {
            Some(dropped) => window_dropped += u64::from(dropped),
            None => {
                metrics.record_malformed();
                window_malformed += 1;
                continue;
            }
        }
        window_reports += 1;
        shared
            .jack
            .store(report[WIRED_JACK_OFFSET], Ordering::Relaxed);
        if since.elapsed() >= Duration::from_secs(1) {
            ds5bridge_core::diagnostic::record(
                "hid",
                format_args!(
                    "bluetooth_input_window reports={} malformed={} dropped_oldest={} last_length={}",
                    window_reports, window_malformed, window_dropped, length
                ),
            );
            window_reports = 0;
            window_malformed = 0;
            window_dropped = 0;
            since = Instant::now();
        }
    }
    Ok(())
}

fn retry_input_eio(consecutive: &mut u8, error: &HidRawError) -> bool {
    if !matches!(
        error,
        HidRawError::Io(source) if source.raw_os_error() == Some(libc::EIO)
    ) || *consecutive >= INPUT_EIO_RETRY_LIMIT
    {
        return false;
    }
    *consecutive += 1;
    true
}

fn run_input_writer(
    mut endpoint: ds5bridge_linux_io::gadget::functionfs::FunctionFsInput,
    mailbox: Arc<InputMailbox>,
    metrics: Arc<Metrics>,
    usb_enabled: Arc<AtomicBool>,
    started: Instant,
    stop: &AtomicBool,
) -> std::result::Result<(), String> {
    let mut window_reports = 0u64;
    let mut window_timeouts = 0u64;
    let mut since = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let Some(frame) = mailbox.wait(POLL_SLICE) else {
            continue;
        };
        if !usb_enabled.load(Ordering::Acquire) {
            continue;
        }

        // A host may stop polling interrupt IN before teardown reaches the UDC
        // unbind. Never let that turn worker shutdown into an unbounded join;
        // the mailbox is bounded and drops oldest first, so a timed-out write
        // can be discarded without allowing latency to grow indefinitely.
        match endpoint.write_report_within(&frame.report, POLL_SLICE) {
            Ok(Some(())) => window_reports += 1,
            Ok(None) => {
                window_timeouts += 1;
                continue;
            }
            Err(FunctionFsError::Disconnected)
                if stop.load(Ordering::Acquire) || !usb_enabled.load(Ordering::Acquire) =>
            {
                continue;
            }
            Err(FunctionFsError::Endpoint(error))
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EINPROGRESS | libc::EAGAIN | libc::EINTR)
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.to_string()),
        }
        let latency = started.elapsed().as_nanos() as u64 - frame.arrival_ns;
        metrics.record_report(frame.arrival_ns, latency);
        if since.elapsed() >= Duration::from_secs(1) {
            ds5bridge_core::diagnostic::record(
                "hid",
                format_args!(
                    "usb_input_window reports={} write_timeouts={} last_latency_ns={}",
                    window_reports, window_timeouts, latency
                ),
            );
            window_reports = 0;
            window_timeouts = 0;
            since = Instant::now();
        }
    }
    Ok(())
}

fn update_latest_input(latest: &mut [u8; WIRED_INPUT_LENGTH], candidate: &[u8]) -> bool {
    if candidate.len() != WIRED_INPUT_LENGTH || candidate.first() != Some(&WIRED_INPUT_ID) {
        return false;
    }
    latest.copy_from_slice(candidate);
    true
}

fn run_output(
    mut endpoint: ds5bridge_linux_io::gadget::functionfs::FunctionFsOutput,
    audio: AudioHandle,
    metrics: Arc<Metrics>,
    usb_enabled: Arc<AtomicBool>,
    stop: &AtomicBool,
) -> std::result::Result<(), String> {
    let mut report = [0u8; 64];
    while !stop.load(Ordering::Acquire) {
        if !usb_enabled.load(Ordering::Acquire) {
            // This path only exists between bind/enable transitions.  A
            // 100 ms sleep delayed the first trigger or rumble report after
            // enumeration/resume even though the endpoint itself was ready.
            std::thread::sleep(OUTPUT_DISABLED_SLICE);
            continue;
        }
        let length = match endpoint.read_report_within(&mut report, POLL_SLICE) {
            Ok(Some(length)) => length,
            Ok(None) => continue,
            Err(FunctionFsError::Disconnected)
                if stop.load(Ordering::Acquire) || !usb_enabled.load(Ordering::Acquire) =>
            {
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        if let Some(canonical) = canonical_wired_output(&report[..length]) {
            metrics.record_output_report();
            ds5bridge_core::diagnostic::record(
                "hid",
                format_args!(
                    "usb_output length={} report_id={} canonical_length={}",
                    length,
                    canonical[0],
                    canonical.len()
                ),
            );
            audio.forward_output(canonical.to_vec());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_input_retries_only_a_bounded_eio_burst() {
        let eio = HidRawError::Io(std::io::Error::from_raw_os_error(libc::EIO));
        let gone = HidRawError::Io(std::io::Error::from_raw_os_error(libc::ENODEV));
        let mut consecutive = 0;

        for expected in 1..=INPUT_EIO_RETRY_LIMIT {
            assert!(retry_input_eio(&mut consecutive, &eio));
            assert_eq!(consecutive, expected);
        }
        assert!(!retry_input_eio(&mut consecutive, &eio));
        assert!(!retry_input_eio(&mut consecutive, &gone));
    }

    #[test]
    fn native_audio_defaults_use_the_transport_epoch_cadence() {
        assert_eq!(
            Options::default().interval_us,
            ds5bridge_audio::DEFAULT_AUDIO_INTERVAL_US
        );
    }

    fn controller(address: &str) -> HookedController {
        HookedController {
            sysfs_path: "/sys/test".into(),
            hidraw_path: "/dev/hidraw-test".into(),
            address: address.into(),
        }
    }

    #[test]
    fn ambiguous_controller_selection_fails_closed() {
        assert!(matches!(exactly_one(Vec::new()), Err(Error::NoController)));
        assert!(matches!(
            exactly_one(vec![
                controller("00:00:00:00:00:01"),
                controller("00:00:00:00:00:02")
            ]),
            Err(Error::MultipleControllers(2))
        ));
    }

    #[test]
    fn one_controller_is_selected_without_rewriting_its_address() {
        let selected = exactly_one(vec![controller("00:11:22:33:44:55")]).unwrap();
        assert_eq!(selected.address, "00:11:22:33:44:55");
    }

    fn neutral_input() -> [u8; WIRED_INPUT_LENGTH] {
        let mut report = [0u8; WIRED_INPUT_LENGTH];
        report[0] = WIRED_INPUT_ID;
        report[1..=4].fill(128);
        report[8] = 0x08;
        report[33] = 0x80;
        report[37] = 0x80;
        report
    }

    #[test]
    fn sensor_noise_and_sequence_changes_do_not_count_as_user_activity() {
        let mut report = neutral_input();
        report[7] = 99;
        report[16..=31].fill(0x7F);
        assert!(!input_has_user_activity(&report));
    }

    #[test]
    fn controls_and_active_touch_count_as_user_activity() {
        let mut report = neutral_input();
        report[1] = 160;
        assert!(input_has_user_activity(&report));

        report = neutral_input();
        report[9] = 0x10;
        assert!(input_has_user_activity(&report));

        report = neutral_input();
        report[33] = 0x01;
        assert!(input_has_user_activity(&report));
    }

    #[test]
    fn small_stick_and_trigger_noise_stays_inside_the_idle_deadzone() {
        let mut report = neutral_input();
        report[1] = 128 - STICK_ACTIVITY_DEADZONE;
        report[4] = 128 + STICK_ACTIVITY_DEADZONE;
        report[5] = TRIGGER_ACTIVITY_DEADZONE;
        assert!(!input_has_user_activity(&report));
    }

    #[test]
    fn wired_output_accepts_the_native_descriptor_length() {
        let mut report = [0u8; WIRED_OUTPUT_LENGTH];
        report[0] = WIRED_OUTPUT_ID;
        report[1] = 0x0c;
        report[11] = 0x25;

        assert_eq!(canonical_wired_output(&report), Some(report));
    }

    #[test]
    fn wired_output_trims_a_physical_controller_compatible_packet() {
        let mut report = [0u8; WIRED_OUTPUT_COMPAT_LENGTH];
        report[0] = WIRED_OUTPUT_ID;
        report[1] = 0x0c;
        report[11] = 0x25;
        report[WIRED_OUTPUT_LENGTH..].fill(0xa5);

        let canonical = canonical_wired_output(&report).unwrap();
        assert_eq!(canonical[0], WIRED_OUTPUT_ID);
        assert_eq!(canonical[1], 0x0c);
        assert_eq!(canonical[11], 0x25);
        assert_eq!(canonical.len(), WIRED_OUTPUT_LENGTH);
    }

    #[test]
    fn wired_output_rejects_wrong_ids_and_lengths() {
        let mut wrong_id = [0u8; WIRED_OUTPUT_LENGTH];
        wrong_id[0] = 0x31;

        assert!(canonical_wired_output(&wrong_id).is_none());
        assert!(canonical_wired_output(&[WIRED_OUTPUT_ID; WIRED_OUTPUT_LENGTH - 1]).is_none());
        assert!(
            canonical_wired_output(&[WIRED_OUTPUT_ID; WIRED_OUTPUT_COMPAT_LENGTH + 1]).is_none()
        );
    }

    #[test]
    fn newest_complete_input_state_replaces_older_state() {
        let mut latest = [0u8; WIRED_INPUT_LENGTH];
        let mut first = [0u8; WIRED_INPUT_LENGTH];
        first[0] = WIRED_INPUT_ID;
        first[10] = 0x11;
        let mut second = first;
        second[10] = 0x22;

        assert!(update_latest_input(&mut latest, &first));
        assert!(update_latest_input(&mut latest, &second));
        assert_eq!(latest[10], 0x22);
    }

    #[test]
    fn malformed_input_does_not_replace_last_good_state() {
        let mut latest = [0x5Au8; WIRED_INPUT_LENGTH];
        let mut wrong_id = [0u8; WIRED_INPUT_LENGTH];
        wrong_id[0] = 0x31;

        assert!(!update_latest_input(&mut latest, &[WIRED_INPUT_ID; 12]));
        assert!(!update_latest_input(&mut latest, &wrong_id));
        assert_eq!(latest, [0x5A; WIRED_INPUT_LENGTH]);
    }

    #[test]
    fn input_mailbox_preserves_a_bluetooth_report_burst_in_order() {
        let mailbox = InputMailbox::new();
        let mut first = [0u8; WIRED_INPUT_LENGTH];
        first[0] = WIRED_INPUT_ID;
        first[10] = 0x11;
        let mut second = first;
        second[10] = 0x22;

        assert_eq!(mailbox.publish(&first, 10), Some(false));
        assert_eq!(mailbox.publish(&second, 20), Some(false));

        let frame = mailbox.wait(Duration::ZERO).unwrap();
        assert_eq!(frame.report[10], 0x11);
        assert_eq!(frame.arrival_ns, 10);
        let frame = mailbox.wait(Duration::ZERO).unwrap();
        assert_eq!(frame.report[10], 0x22);
        assert_eq!(frame.arrival_ns, 20);
        assert!(mailbox.wait(Duration::ZERO).is_none());
    }

    #[test]
    fn input_mailbox_drops_the_oldest_frame_when_its_latency_bound_is_full() {
        let mailbox = InputMailbox::new();
        for sequence in 0..=INPUT_QUEUE_DEPTH {
            let mut report = [0u8; WIRED_INPUT_LENGTH];
            report[0] = WIRED_INPUT_ID;
            report[10] = sequence as u8;
            assert_eq!(
                mailbox.publish(&report, sequence as u64),
                Some(sequence == INPUT_QUEUE_DEPTH)
            );
        }

        for expected in 1..=INPUT_QUEUE_DEPTH {
            let frame = mailbox.wait(Duration::ZERO).unwrap();
            assert_eq!(frame.report[10], expected as u8);
        }
        assert!(mailbox.wait(Duration::ZERO).is_none());
    }
}
