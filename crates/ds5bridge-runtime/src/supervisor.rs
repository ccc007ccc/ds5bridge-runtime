//! Own the native USB bridge lifecycle and the reconnect-safe hooked claim.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicU16, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ds5bridge_core::telemetry::Metrics;
use ds5bridge_linux_io::access::Claim;

use crate::native::gadget::{GadgetPaths, NativeGadget};
use crate::native::session::{NativeSession, Options as NativeOptions};
use crate::native::{discover_hooked, sony_identity_token, SonyIdentityAuthorization};
use crate::{AudioOutputRoute, AudioTestMode, AudioTrim, Error, MicrophoneSource, Result, State};

struct Running {
    session: NativeSession,
    since: Instant,
}

struct StandingClaim {
    claim: Claim,
    address: String,
}

enum Phase {
    Idle,
    Starting { abort: bool },
    Active(Box<Running>),
    Stopping,
}

/// Audio controls exposed by the control plane. Native UAC is mandatory, so
/// an active bridge always has an audio path; a failed path tears the parent
/// USB device down instead of degrading to a controller-only session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioState {
    pub buffer_len: u8,
    pub interval_us: u32,
    pub output_route: AudioOutputRoute,
    pub haptics: bool,
    pub mic: bool,
    pub test_mode: AudioTestMode,
    pub microphone_source: MicrophoneSource,
    pub speaker_hardware_gain: u8,
    pub rumble_intensity_adjustment: i8,
    pub haptics_intensity_adjustment: i8,
    pub trigger_intensity_adjustment: i8,
    pub trim: AudioTrim,
}

pub struct Supervisor {
    runtime_dir: PathBuf,
    phase: Mutex<Phase>,
    metrics: Arc<Metrics>,
    output_route: AtomicU8,
    haptics_wanted: AtomicBool,
    mic_wanted: AtomicBool,
    test_mode: AtomicU8,
    microphone_source: AtomicU8,
    speaker_hardware_gain: AtomicU8,
    rumble_intensity_adjustment: AtomicI8,
    haptics_intensity_adjustment: AtomicI8,
    trigger_intensity_adjustment: AtomicI8,
    idle_disconnect_minutes: AtomicU16,
    buffer_len: AtomicU8,
    audio_interval: AtomicU32,
    hid_poll_mode: AtomicU8,
    audio_trim: Mutex<AudioTrim>,
    /// Kept after an unexpected disconnect so reconnect nodes are hidden from
    /// Steam before the next native session starts. Explicit stop releases it.
    claim: Mutex<Option<StandingClaim>>,
    /// A teardown failure is different from a disconnected controller.  It
    /// means some exact USB or ALSA object may still exist, so automatic retry
    /// must stop until an ownership-checked cleanup succeeds.
    cleanup_failure: Mutex<Option<String>>,
    /// The main loop consumes this once so an automatically recovered worker
    /// failure is still visible to the embedding plugin.
    session_failure: Mutex<Option<String>>,
    suspended: AtomicBool,
}

impl Supervisor {
    #[cfg(test)]
    pub fn new(metrics: Arc<Metrics>) -> Self {
        Self::with_runtime_dir(metrics, "/run/ds5bridge")
    }

    pub fn with_runtime_dir(metrics: Arc<Metrics>, runtime_dir: impl Into<PathBuf>) -> Self {
        Self {
            runtime_dir: runtime_dir.into(),
            phase: Mutex::new(Phase::Idle),
            metrics,
            output_route: AtomicU8::new(AudioOutputRoute::Auto.code()),
            haptics_wanted: AtomicBool::new(true),
            mic_wanted: AtomicBool::new(true),
            test_mode: AtomicU8::new(AudioTestMode::Off.code()),
            microphone_source: AtomicU8::new(MicrophoneSource::Auto.code()),
            speaker_hardware_gain: AtomicU8::new(0),
            rumble_intensity_adjustment: AtomicI8::new(0),
            haptics_intensity_adjustment: AtomicI8::new(0),
            trigger_intensity_adjustment: AtomicI8::new(0),
            idle_disconnect_minutes: AtomicU16::new(0),
            buffer_len: AtomicU8::new(ds5bridge_audio::DEFAULT_AUDIO_BUFFER_LEN),
            audio_interval: AtomicU32::new(ds5bridge_audio::DEFAULT_AUDIO_INTERVAL_US),
            hid_poll_mode: AtomicU8::new(ds5bridge_core::usb::DEFAULT_HID_POLL_MODE.code()),
            audio_trim: Mutex::new(AudioTrim::UNITY),
            claim: Mutex::new(None),
            cleanup_failure: Mutex::new(None),
            session_failure: Mutex::new(None),
            suspended: AtomicBool::new(false),
        }
    }

    pub fn take_session_failure(&self) -> Option<String> {
        self.session_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn cleanup_failure(&self) -> Option<String> {
        self.cleanup_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn block_on_cleanup(&self, reason: impl Into<String>) {
        *self
            .cleanup_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(reason.into());
        self.suspended.store(true, Ordering::Relaxed);
    }

    fn clear_cleanup_failure(&self) {
        self.cleanup_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }

    fn block_if_cleanup_failure(&self, error: &Error) {
        if error.is_cleanup_failure() {
            self.block_on_cleanup(error.to_string());
        }
    }

    /// Retry only the stale objects whose ownership marker and topology match
    /// this build. This is deliberately explicit: auto-attach is suspended as
    /// soon as cleanup fails, so a timer can never call this in a loop.
    fn recover_after_cleanup_failure(&self) -> Result<()> {
        if self.cleanup_failure().is_none() {
            return Ok(());
        }
        match NativeGadget::recover_stale(GadgetPaths::new(&self.runtime_dir)) {
            Ok(()) => {
                self.clear_cleanup_failure();
                Ok(())
            }
            Err(error) => {
                let error = Error::Cleanup(format!("cleanup retry failed: {error}"));
                self.block_on_cleanup(error.to_string());
                Err(error)
            }
        }
    }

    fn selected_address() -> Result<String> {
        let controllers = discover_hooked();
        match controllers.as_slice() {
            [] => Err(Error::NoController),
            [controller] => Ok(controller.address.clone()),
            many => Err(Error::MultipleControllers(many.len())),
        }
    }

    /// Ensure the address-scoped hook claim exists. Returns its address and
    /// whether this call created it, so a failed first start can roll it back
    /// while a reconnect failure keeps the older standing claim intact.
    fn ensure_claim(&self) -> Result<(String, bool)> {
        let address = Self::selected_address()?;
        let mut held = self
            .claim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if held
            .as_ref()
            .is_some_and(|standing| standing.address == address)
        {
            held.as_ref()
                .expect("the matching standing claim exists")
                .claim
                .reassert()?;
            return Ok((address, false));
        }

        if let Some(mut old) = held.take() {
            if let Err(error) = old.claim.try_release() {
                *held = Some(old);
                return Err(Error::Cleanup(format!(
                    "release previous controller claim: {error}"
                )));
            }
        }

        let claim = Claim::engage_hooked_for(&address)?;
        *held = Some(StandingClaim {
            claim,
            address: address.clone(),
        });
        Ok((address, true))
    }

    fn release_claim(&self) -> Result<bool> {
        let mut held = self
            .claim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(mut standing) = held.take() else {
            return Ok(false);
        };
        if let Err(error) = standing.claim.try_release() {
            *held = Some(standing);
            return Err(error.into());
        }
        Ok(true)
    }

    pub fn set_audio(
        &self,
        output_route: Option<AudioOutputRoute>,
        haptics: Option<bool>,
        mic: Option<bool>,
        microphone_source: Option<MicrophoneSource>,
    ) {
        if let Some(value) = output_route {
            self.output_route.store(value.code(), Ordering::Relaxed);
        }
        if let Some(value) = haptics {
            self.haptics_wanted.store(value, Ordering::Relaxed);
        }
        if let Some(value) = mic {
            self.mic_wanted.store(value, Ordering::Relaxed);
        }
        if let Some(value) = microphone_source {
            self.microphone_source
                .store(value.code(), Ordering::Relaxed);
        }
        if let Phase::Active(running) = &*self.lock() {
            running
                .session
                .set_audio(output_route, haptics, mic, microphone_source);
        }
        ds5bridge_core::diagnostic::record(
            "supervisor",
            format_args!(
                "audio_set output_route={:?} haptics={:?} mic={:?} mic_source={:?} effective_output_route={} effective_haptics={} effective_mic={} effective_mic_source={}",
                output_route,
                haptics,
                mic,
                microphone_source,
                self.audio_output_route().as_str(),
                self.haptics_wanted.load(Ordering::Relaxed),
                self.mic_wanted.load(Ordering::Relaxed),
                self.microphone_source().as_str()
            ),
        );
    }

    pub fn audio_output_route(&self) -> AudioOutputRoute {
        AudioOutputRoute::from_code(self.output_route.load(Ordering::Relaxed))
            .expect("the supervisor stores only valid audio output routes")
    }

    pub fn microphone_source(&self) -> MicrophoneSource {
        MicrophoneSource::from_code(self.microphone_source.load(Ordering::Relaxed))
            .expect("the supervisor stores only valid microphone sources")
    }

    pub fn set_controller_tuning(
        &self,
        speaker_gain: u8,
        rumble_adjustment: i8,
        haptics_adjustment: i8,
        trigger_adjustment: i8,
    ) {
        let speaker_gain = speaker_gain.min(ds5bridge_audio::MAX_SPEAKER_HARDWARE_GAIN);
        let rumble_adjustment = rumble_adjustment.clamp(
            ds5bridge_audio::MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
            ds5bridge_audio::MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
        );
        let haptics_adjustment = haptics_adjustment.clamp(
            ds5bridge_audio::MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
            ds5bridge_audio::MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
        );
        let trigger_adjustment = trigger_adjustment.clamp(
            ds5bridge_audio::MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
            ds5bridge_audio::MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
        );
        self.speaker_hardware_gain
            .store(speaker_gain, Ordering::Relaxed);
        self.rumble_intensity_adjustment
            .store(rumble_adjustment, Ordering::Relaxed);
        self.haptics_intensity_adjustment
            .store(haptics_adjustment, Ordering::Relaxed);
        self.trigger_intensity_adjustment
            .store(trigger_adjustment, Ordering::Relaxed);
        if let Phase::Active(running) = &*self.lock() {
            running.session.set_controller_tuning(
                speaker_gain,
                rumble_adjustment,
                haptics_adjustment,
                trigger_adjustment,
            );
        }
    }

    pub fn set_idle_disconnect_minutes(&self, minutes: u16) {
        self.idle_disconnect_minutes.store(
            minutes.min(crate::MAX_IDLE_DISCONNECT_MINUTES),
            Ordering::Relaxed,
        );
    }

    pub fn idle_disconnect_minutes(&self) -> u16 {
        self.idle_disconnect_minutes.load(Ordering::Relaxed)
    }

    /// Address of the active controller once the configured input-idle period
    /// has elapsed. This is read-only: the daemon owns the BlueZ disconnect so
    /// the session can fail and follow the ordinary reconnect-safe teardown.
    pub fn idle_disconnect_due(&self) -> Option<String> {
        let minutes = self.idle_disconnect_minutes();
        if minutes == 0 {
            return None;
        }
        let timeout = std::time::Duration::from_secs(u64::from(minutes) * 60);
        let phase = self.lock();
        let Phase::Active(running) = &*phase else {
            return None;
        };
        (running.session.idle_for() >= timeout).then(|| running.session.real_mac().to_owned())
    }

    pub fn set_audio_test_mode(&self, mode: AudioTestMode) -> bool {
        let phase = self.lock();
        let Phase::Active(running) = &*phase else {
            if mode == AudioTestMode::Off {
                self.test_mode.store(mode.code(), Ordering::Relaxed);
                return true;
            }
            return false;
        };
        running.session.set_audio_test_mode(mode);
        self.test_mode.store(mode.code(), Ordering::Relaxed);
        true
    }

    pub fn set_audio_buffer(&self, len: u8) {
        self.buffer_len.store(len, Ordering::Relaxed);
        if let Phase::Active(running) = &*self.lock() {
            running.session.set_audio_buffer(len);
        }
    }

    pub fn audio_buffer(&self) -> u8 {
        self.buffer_len.load(Ordering::Relaxed)
    }

    pub fn set_audio_interval(&self, micros: u32) {
        let micros = micros.clamp(
            ds5bridge_audio::MIN_AUDIO_INTERVAL_US,
            ds5bridge_audio::MAX_AUDIO_INTERVAL_US,
        );
        self.audio_interval.store(micros, Ordering::Relaxed);
        if let Phase::Active(running) = &*self.lock() {
            running.session.set_audio_interval(micros);
        }
    }

    pub fn audio_interval(&self) -> u32 {
        self.audio_interval.load(Ordering::Relaxed)
    }

    pub fn set_hid_poll_mode(&self, mode: ds5bridge_core::usb::HidPollMode) -> Result<()> {
        if let Phase::Active(running) = &*self.lock() {
            running.session.set_hid_poll_mode(mode)?;
        }
        self.hid_poll_mode.store(mode.code(), Ordering::Relaxed);
        ds5bridge_core::diagnostic::record("supervisor", format_args!("hid_poll_set mode={mode}"));
        Ok(())
    }

    pub fn hid_poll_mode(&self) -> ds5bridge_core::usb::HidPollMode {
        ds5bridge_core::usb::HidPollMode::from_code(self.hid_poll_mode.load(Ordering::Relaxed))
            .expect("the supervisor stores only valid HID poll modes")
    }

    pub fn set_audio_trim(&self, trim: AudioTrim) {
        let trim = trim.clamped();
        *self
            .audio_trim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = trim;
        if let Phase::Active(running) = &*self.lock() {
            running.session.set_audio_trim(trim);
        }
    }

    pub fn audio_trim(&self) -> AudioTrim {
        *self
            .audio_trim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn audio_state(&self) -> AudioState {
        AudioState {
            buffer_len: self.buffer_len.load(Ordering::Relaxed),
            interval_us: self.audio_interval.load(Ordering::Relaxed),
            output_route: self.audio_output_route(),
            haptics: self.haptics_wanted.load(Ordering::Relaxed),
            mic: self.mic_wanted.load(Ordering::Relaxed),
            test_mode: AudioTestMode::from_code(self.test_mode.load(Ordering::Relaxed))
                .expect("the supervisor stores only valid audio test modes"),
            microphone_source: self.microphone_source(),
            speaker_hardware_gain: self.speaker_hardware_gain.load(Ordering::Relaxed),
            rumble_intensity_adjustment: self.rumble_intensity_adjustment.load(Ordering::Relaxed),
            haptics_intensity_adjustment: self.haptics_intensity_adjustment.load(Ordering::Relaxed),
            trigger_intensity_adjustment: self.trigger_intensity_adjustment.load(Ordering::Relaxed),
            trim: self.audio_trim(),
        }
    }

    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended.load(Ordering::Relaxed)
    }

    pub fn start(&self) -> Result<State> {
        ds5bridge_core::diagnostic::record("supervisor", "start_requested");
        // Finish any session whose mandatory worker already ended before
        // deciding whether this call is idempotent or starts a new one.
        self.reap();
        {
            let mut phase = self.lock();
            match &*phase {
                Phase::Active(running) => {
                    ds5bridge_core::diagnostic::record("supervisor", "start_idempotent_active");
                    return Ok(Self::running_state(running));
                }
                Phase::Starting { .. } | Phase::Stopping => {
                    ds5bridge_core::diagnostic::record("supervisor", "start_rejected_busy");
                    return Err(Error::Busy);
                }
                Phase::Idle => {
                    // Linearize an explicit start against stop. Once this lock
                    // is released, a concurrent stop may set suspension and
                    // the abort flag; no later startup step is allowed to undo
                    // that user choice.
                    self.suspended.store(false, Ordering::Relaxed);
                    self.test_mode
                        .store(AudioTestMode::Off.code(), Ordering::Relaxed);
                    *phase = Phase::Starting { abort: false };
                }
            }
        }

        if let Err(error) = self.recover_after_cleanup_failure() {
            *self.lock() = Phase::Idle;
            return Err(error);
        }
        let (address, engaged) = match self.ensure_claim() {
            Ok(value) => value,
            Err(error) => {
                ds5bridge_core::diagnostic::record(
                    "supervisor",
                    format_args!("claim_error error={error}"),
                );
                let mut phase = self.lock();
                let aborted = matches!(&*phase, Phase::Starting { abort: true });
                *phase = Phase::Idle;
                drop(phase);
                if aborted {
                    if let Err(release) = self.release_claim() {
                        let cleanup = Error::Cleanup(format!(
                            "start failed: {error}; release claim: {release}"
                        ));
                        self.block_on_cleanup(cleanup.to_string());
                        return Err(cleanup);
                    }
                }
                self.block_if_cleanup_failure(&error);
                return Err(error);
            }
        };
        ds5bridge_core::diagnostic::record(
            "supervisor",
            format_args!("claim_ready address={address} newly_engaged={engaged}"),
        );
        let built = self.build(&address);

        let mut phase = self.lock();
        let aborted = matches!(&*phase, Phase::Starting { abort: true });
        match built {
            Ok(running) if !aborted => {
                let state = Self::running_state(&running);
                ds5bridge_core::diagnostic::record(
                    "supervisor",
                    format_args!("start_complete state={state:?}"),
                );
                self.clear_cleanup_failure();
                *phase = Phase::Active(Box::new(running));
                Ok(state)
            }
            Ok(running) => {
                ds5bridge_core::diagnostic::record("supervisor", "start_aborted_during_build");
                *phase = Phase::Stopping;
                drop(phase);
                let cleanup = Self::release_after_cleanup(Self::teardown(running), || {
                    self.release_claim().map(|_| ())
                });
                if let Err(error) = &cleanup {
                    self.block_on_cleanup(error.to_string());
                } else {
                    self.clear_cleanup_failure();
                }
                *self.lock() = Phase::Idle;
                cleanup?;
                Ok(crate::probe_state())
            }
            Err(error) => {
                ds5bridge_core::diagnostic::record(
                    "supervisor",
                    format_args!("build_error error={error}"),
                );
                *phase = Phase::Idle;
                drop(phase);
                // If session rollback itself failed, the native USB parent or
                // one of its ALSA objects may still be visible. Keep the
                // hooked source claimed until exact recovery proves those
                // objects are gone; releasing it here can expose two
                // controllers and two sound cards at once.
                if (engaged || aborted) && !error.is_cleanup_failure() {
                    if let Err(release) = self.release_claim() {
                        let cleanup = Error::Cleanup(format!(
                            "start failed: {error}; release claim: {release}"
                        ));
                        self.block_on_cleanup(cleanup.to_string());
                        return Err(cleanup);
                    }
                }
                self.block_if_cleanup_failure(&error);
                Err(error)
            }
        }
    }

    fn build(&self, address: &str) -> Result<Running> {
        let options = NativeOptions {
            output_route: self.audio_output_route(),
            haptics: self.haptics_wanted.load(Ordering::Relaxed),
            microphone: self.mic_wanted.load(Ordering::Relaxed),
            microphone_source: self.microphone_source(),
            speaker_hardware_gain: self.speaker_hardware_gain.load(Ordering::Relaxed),
            rumble_intensity_adjustment: self.rumble_intensity_adjustment.load(Ordering::Relaxed),
            haptics_intensity_adjustment: self.haptics_intensity_adjustment.load(Ordering::Relaxed),
            trigger_intensity_adjustment: self.trigger_intensity_adjustment.load(Ordering::Relaxed),
            buffer_len: self.buffer_len.load(Ordering::Relaxed),
            interval_us: self.audio_interval.load(Ordering::Relaxed),
            hid_poll_mode: self.hid_poll_mode(),
            trim: self.audio_trim(),
        };
        ds5bridge_core::diagnostic::record(
            "supervisor",
            format_args!(
                "build address={address} output_route={} haptics={} mic={} mic_source={} speaker_hardware_gain={} rumble_intensity_adjustment={} haptics_intensity_adjustment={} trigger_intensity_adjustment={} buffer_len={} interval_us={} hid_poll_mode={} trim={:?}",
                options.output_route.as_str(),
                options.haptics,
                options.microphone,
                options.microphone_source.as_str(),
                options.speaker_hardware_gain,
                options.rumble_intensity_adjustment,
                options.haptics_intensity_adjustment,
                options.trigger_intensity_adjustment,
                options.buffer_len,
                options.interval_us,
                options.hid_poll_mode,
                options.trim
            ),
        );
        let authorization = SonyIdentityAuthorization::parse(&sony_identity_token())
            .expect("the production Sony identity token is generated by this build");
        let held = self
            .claim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let standing = held
            .as_ref()
            .filter(|standing| standing.address == address)
            .ok_or_else(|| Error::Cleanup("standing controller claim disappeared".into()))?;
        let session = NativeSession::start_sony_claimed(
            Arc::clone(&self.metrics),
            options,
            authorization,
            address,
            &standing.claim,
            &self.runtime_dir,
        )?;
        Ok(Running {
            session,
            since: Instant::now(),
        })
    }

    fn running_state(running: &Running) -> State {
        State::Bridged {
            real_mac: running.session.real_mac().into(),
            virtual_mac: running.session.virtual_mac().into(),
        }
    }

    fn teardown(running: impl Into<Box<Running>>) -> Result<()> {
        let running = *running.into();
        running.session.shutdown().map_err(Error::Cleanup)
    }

    /// A source claim may be released only after the native parent is proven
    /// absent.  This ordering is the duplicate-device safety boundary.
    fn release_after_cleanup<T>(
        cleanup: Result<()>,
        release: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        cleanup?;
        release()
    }

    /// Explicit stop destroys the native USB parent and then releases the
    /// hooked Bluetooth claim. No fallback device is created.
    pub fn stop(&self) -> Result<bool> {
        ds5bridge_core::diagnostic::record("supervisor", "stop_requested");
        self.suspended.store(true, Ordering::Relaxed);
        self.test_mode
            .store(AudioTestMode::Off.code(), Ordering::Relaxed);
        let mut phase = self.lock();
        match std::mem::replace(&mut *phase, Phase::Stopping) {
            Phase::Active(running) => {
                drop(phase);
                let cleanup = Self::release_after_cleanup(Self::teardown(running), || {
                    self.release_claim().map(|_| ())
                });
                if let Err(error) = &cleanup {
                    self.block_on_cleanup(error.to_string());
                } else {
                    self.clear_cleanup_failure();
                }
                *self.lock() = Phase::Idle;
                cleanup?;
                ds5bridge_core::diagnostic::record("supervisor", "stop_complete_active");
                Ok(true)
            }
            Phase::Starting { .. } => {
                *phase = Phase::Starting { abort: true };
                ds5bridge_core::diagnostic::record("supervisor", "stop_marked_start_abort");
                Ok(true)
            }
            Phase::Stopping => {
                *phase = Phase::Stopping;
                ds5bridge_core::diagnostic::record("supervisor", "stop_rejected_busy");
                Err(Error::Busy)
            }
            Phase::Idle => {
                drop(phase);
                let result =
                    Self::release_after_cleanup(self.recover_after_cleanup_failure(), || {
                        self.release_claim()
                    });
                if let Err(error) = &result {
                    self.block_on_cleanup(error.to_string());
                } else {
                    self.clear_cleanup_failure();
                }
                *self.lock() = Phase::Idle;
                if result.is_ok() {
                    ds5bridge_core::diagnostic::record("supervisor", "stop_complete_idle");
                }
                result
            }
        }
    }

    /// Tear down an unhealthy session while retaining the standing claim for
    /// the controller's next active reconnect.
    pub fn reap(&self) -> bool {
        let mut phase = self.lock();
        let dead = matches!(
            &*phase,
            Phase::Active(running) if !running.session.is_healthy()
        );
        if !dead {
            return false;
        }
        self.test_mode
            .store(AudioTestMode::Off.code(), Ordering::Relaxed);
        let Phase::Active(running) = std::mem::replace(&mut *phase, Phase::Stopping) else {
            unreachable!("the dead phase was active")
        };
        drop(phase);
        let mut failure = running
            .session
            .failure_reason()
            .unwrap_or_else(|| "native session became unhealthy without a worker reason".into());
        if let Err(error) = Self::teardown(running) {
            failure = format!("{failure}; cleanup failed: {error}");
            self.block_on_cleanup(failure.clone());
        }
        ds5bridge_core::diagnostic::record(
            "supervisor",
            format_args!("session_failure reason={failure}"),
        );
        *self
            .session_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(failure);
        *self.lock() = Phase::Idle;
        true
    }

    pub fn state(&self) -> State {
        self.reap();
        let phase = self.lock();
        if let Some(reason) = self.cleanup_failure() {
            return State::Blocked { reason };
        }
        match &*phase {
            Phase::Active(running) => Self::running_state(running),
            Phase::Starting { .. } | Phase::Stopping | Phase::Idle => crate::probe_state(),
        }
    }

    pub fn uptime(&self) -> Option<std::time::Duration> {
        match &*self.lock() {
            Phase::Active(running) => Some(running.since.elapsed()),
            _ => None,
        }
    }

    pub fn is_bridged(&self) -> bool {
        matches!(&*self.lock(), Phase::Active(_) | Phase::Starting { .. })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_defaults_use_the_requested_low_latency_profile() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        assert_eq!(
            supervisor.audio_interval(),
            ds5bridge_audio::DEFAULT_AUDIO_INTERVAL_US
        );
        let audio = supervisor.audio_state();
        assert_eq!(audio.buffer_len, 48);
        assert!(audio.mic);
        assert_eq!(audio.test_mode, AudioTestMode::Off);
    }

    #[test]
    fn stopping_something_that_never_started_is_not_an_error() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        assert!(!supervisor.stop().unwrap());
        assert!(!supervisor.stop().unwrap());
        assert!(!supervisor.is_bridged());
        assert_eq!(supervisor.uptime(), None);
    }

    #[test]
    fn hid_poll_mode_defaults_to_realtime_and_changes_without_a_session() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        assert_eq!(
            supervisor.hid_poll_mode(),
            ds5bridge_core::usb::HidPollMode::Realtime
        );
        supervisor
            .set_hid_poll_mode(ds5bridge_core::usb::HidPollMode::Fixed500)
            .unwrap();
        assert_eq!(
            supervisor.hid_poll_mode(),
            ds5bridge_core::usb::HidPollMode::Fixed500
        );
    }

    #[test]
    fn an_explicit_stop_suspends_auto_attachment_until_a_start() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        assert!(!supervisor.is_suspended());
        supervisor.stop().unwrap();
        assert!(supervisor.is_suspended());
        let _ = supervisor.start();
        assert!(!supervisor.is_suspended());
    }

    #[test]
    fn a_concurrent_start_is_refused() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        *supervisor.phase.lock().unwrap() = Phase::Starting { abort: false };
        assert!(matches!(supervisor.start(), Err(Error::Busy)));
    }

    #[test]
    fn a_stop_during_start_leaves_an_abort_note() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        *supervisor.phase.lock().unwrap() = Phase::Starting { abort: false };
        assert!(supervisor.stop().unwrap());
        assert!(matches!(
            &*supervisor.phase.lock().unwrap(),
            Phase::Starting { abort: true }
        ));
        assert!(supervisor.is_suspended());
    }

    #[test]
    fn cleanup_failure_is_visible_and_suspends_auto_attach() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        supervisor.block_on_cleanup("project USB objects did not disappear");

        assert!(supervisor.is_suspended());
        assert_eq!(
            supervisor.state(),
            State::Blocked {
                reason: "project USB objects did not disappear".into()
            }
        );
    }

    #[test]
    fn failed_start_cleanup_blocks_automatic_retry() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        let error = Error::Native(crate::native::session::Error::Cleanup(
            "FunctionFS mount survived rollback".into(),
        ));

        supervisor.block_if_cleanup_failure(&error);

        assert!(supervisor.is_suspended());
        assert!(matches!(supervisor.state(), State::Blocked { .. }));
    }

    #[test]
    fn a_source_claim_is_not_released_after_failed_native_cleanup() {
        let released = std::cell::Cell::new(false);
        let result = Supervisor::release_after_cleanup(
            Err(Error::Cleanup("USB parent still present".into())),
            || {
                released.set(true);
                Ok(())
            },
        );

        assert!(matches!(result, Err(Error::Cleanup(_))));
        assert!(!released.get());
    }

    #[test]
    fn a_source_claim_is_released_after_successful_native_cleanup() {
        let released = std::cell::Cell::new(false);
        Supervisor::release_after_cleanup(Ok(()), || {
            released.set(true);
            Ok(())
        })
        .unwrap();

        assert!(released.get());
    }
}
