//! Own the bridge's lifetime, so something other than `main` can start and stop
//! it.
//!
//! Once the daemon has a control socket, "run the bridge" stops being the whole
//! program and becomes one piece of state that several clients can ask about and
//! change. This is that state, and the rules it enforces:
//!
//! * starting twice is not an error, it is a no-op — two front ends pressing the
//!   same switch must not produce two claims;
//! * stopping always releases, even if the bridge is already broken, and even
//!   if it lands in the middle of a start;
//! * a controller that disappears releases the claim by itself, because a claim
//!   outliving its controller hides a device that nothing is driving;
//! * nothing blocking ever happens under the lock. Starting a bridge involves
//!   feature-report round trips and waiting up to five seconds for the kernel
//!   to bind a driver; holding the lock through that froze every status
//!   request, every telemetry push and even shutdown for the duration.
//!
//! That last rule is why the state is a three-way `Phase` rather than an
//! `Option`: "starting" has to be representable so that a concurrent stop can
//! leave a note the starter finds when it comes back for the lock.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use ds5_access::Claim;
use ds5_telemetry::Metrics;

use crate::{AudioOptions, Bridge, Error, EventPump, Result, State};

/// How long to wait for the kernel to bind a driver to the virtual device.
///
/// Measured at well under a second in practice; five is a limit, not a budget.
const START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

struct Running {
    stop: Arc<AtomicBool>,
    hot: JoinHandle<()>,
    events: JoinHandle<EventPump>,
    real_mac: String,
    virtual_mac: String,
    since: Instant,
    audio: Option<ds5_audio::AudioHandle>,
    audio_available: bool,
    audio_reason: Option<String>,
}

enum Phase {
    Idle,
    /// A start is in flight outside the lock. `abort` is the note a concurrent
    /// stop leaves; the starter honours it when it returns.
    Starting {
        abort: bool,
    },
    Active(Running),
}

/// What the control plane needs to say about audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioState {
    /// Whether this daemon was even asked to do audio.
    pub configured: bool,
    /// How much the controller is asked to buffer.
    pub buffer_len: u8,
    /// Microseconds between audio reports.
    pub interval_us: u32,
    /// Whether the selected host audio backend came up (meaningless unless bridged).
    pub available: bool,
    /// Why it did not, when it did not.
    pub reason: Option<String>,
    pub speaker: bool,
    pub mic: bool,
}

/// The bridge, as a thing that can be switched on and off.
pub struct Supervisor {
    phase: Mutex<Phase>,
    metrics: Arc<Metrics>,
    /// `/run/user/<uid>` when audio is wanted; None runs input-only bridges.
    audio_runtime_dir: Option<Option<String>>,
    speaker_wanted: AtomicBool,
    mic_wanted: AtomicBool,
    /// The controller-side buffer depth the user has chosen. Kept here rather
    /// than in the transmitter so it survives a reconnect, like the switches.
    buffer_len: std::sync::atomic::AtomicU8,
    /// Microseconds between audio reports; 20 000 is the arithmetic answer.
    audio_interval: std::sync::atomic::AtomicU32,
    /// The udev claim, held across a bridge's whole intended lifetime rather
    /// than one session of it.
    ///
    /// A controller that disconnects gets new nodes when it comes back, and
    /// if the rule is not already installed those nodes are born with the
    /// login ACL. Steam watches udev and opens them within milliseconds, and
    /// a descriptor it already holds cannot be revoked — which is exactly how
    /// "reconnect the controller and Steam shows two again" happened. So the
    /// claim outlives the session and is released only when the user stops
    /// the bridge or the daemon exits.
    claim: Mutex<Option<Claim>>,
    /// The address the claim is scoped to, for re-asserting after a
    /// reconnect.
    claimed_address: Mutex<Option<String>>,
    /// Set by an explicit stop, cleared by an explicit start. The daemon's
    /// auto-attach loop consults this so that a user who just switched the
    /// bridge off does not get their controller re-claimed three seconds
    /// later by the retry timer — which is exactly what happened before this
    /// existed, since stopping un-hides the controller and thereby re-arms
    /// the very condition auto-attach fires on.
    suspended: AtomicBool,
}

impl Supervisor {
    pub fn new(metrics: Arc<Metrics>) -> Self {
        Self::with_audio(metrics, None)
    }

    /// `audio` is `Some(runtime_dir)` to run the engine (rumble + audio);
    /// the inner Option is the desktop user's runtime dir, if known.
    pub fn with_audio(metrics: Arc<Metrics>, audio: Option<Option<String>>) -> Self {
        Supervisor {
            phase: Mutex::new(Phase::Idle),
            metrics,
            audio_runtime_dir: audio,
            speaker_wanted: AtomicBool::new(true),
            mic_wanted: AtomicBool::new(false),
            buffer_len: std::sync::atomic::AtomicU8::new(ds5_audio::DEFAULT_AUDIO_BUFFER_LEN),
            audio_interval: std::sync::atomic::AtomicU32::new(20_000),
            claim: Mutex::new(None),
            claimed_address: Mutex::new(None),
            suspended: AtomicBool::new(false),
        }
    }

    /// Take the controller if it is not already taken; re-assert if it is.
    ///
    /// Returns whether this call is what engaged it, so a failed start can
    /// undo exactly what it did and leave a controller it could not use
    /// exactly as it found it.
    fn ensure_claim(&self) -> Result<bool> {
        let address = ds5_access::first_address();
        let mut held = self
            .claim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut claimed = self
            .claimed_address
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // A different controller than the one we hold: start over, or the
        // rule would name an address that is no longer here.
        if held.is_some() && *claimed != address {
            *held = None;
            *claimed = None;
        }
        if let Some(claim) = held.as_ref() {
            // Same controller, possibly with fresh nodes after a reconnect.
            claim.reassert(claimed.as_deref())?;
            return Ok(false);
        }

        ds5_access::clear_stale()?;
        let claim = match &address {
            Some(mac) => Claim::engage_for(mac)?,
            None => Claim::engage()?,
        };
        // With the rule installed, recreate the controller's nodes so that
        // anything holding an older descriptor loses it. Steam is the case
        // that matters: it starts at boot, long before this daemon, and a
        // descriptor it already holds is beyond the reach of any permission
        // change. The controller stays connected throughout.
        if ds5_access::recycle_nodes(address.as_deref()) {
            claim.reassert(address.as_deref())?;
        }
        *held = Some(claim);
        *claimed = address;
        Ok(true)
    }

    fn release_claim(&self) {
        *self
            .claim
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .claimed_address
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Flip the audio switches. Takes effect immediately when bridged, and is
    /// remembered for the next bridge either way.
    pub fn set_audio(&self, speaker: Option<bool>, mic: Option<bool>) {
        if let Some(value) = speaker {
            self.speaker_wanted.store(value, Ordering::Relaxed);
        }
        if let Some(value) = mic {
            self.mic_wanted.store(value, Ordering::Relaxed);
        }
        if let Phase::Active(running) = &*self.lock() {
            if let Some(audio) = &running.audio {
                if let Some(value) = speaker {
                    audio.set_speaker(value);
                }
                if let Some(value) = mic {
                    audio.set_mic(value);
                }
            }
        }
    }

    /// Run a self-test the player can hear and feel.
    ///
    /// The tone is synthesised inside the daemon rather than played through
    /// the host backend, so it exercises the encoder, transmitter and radio
    /// while leaving the graph out. A tone that is clean when a played file is
    /// not says the fault is upstream of us.
    pub fn self_test(&self, tone_ms: Option<u32>, rumble_ms: Option<u32>, strength: u8) -> bool {
        let Phase::Active(running) = &*self.lock() else {
            return false;
        };
        let Some(audio) = &running.audio else {
            return false;
        };
        if let Some(ms) = tone_ms {
            audio.play_test_tone(ms);
        }
        if let Some(ms) = rumble_ms {
            audio.rumble_test(ms, strength);
        }
        true
    }

    /// How much the controller is asked to buffer, changed without a restart.
    ///
    /// Remembered even when nothing is bridged, so the setting survives a
    /// reconnect the way the audio switches do.
    pub fn set_audio_buffer(&self, len: u8) {
        self.buffer_len.store(len, Ordering::Relaxed);
        if let Phase::Active(running) = &*self.lock() {
            if let Some(audio) = &running.audio {
                audio.set_buffer_len(len);
            }
        }
    }

    pub fn audio_buffer(&self) -> u8 {
        self.buffer_len.load(Ordering::Relaxed)
    }

    /// Microseconds between audio reports, changed without a restart.
    pub fn set_audio_interval(&self, micros: u32) {
        let micros = micros.clamp(15_000, 30_000);
        self.audio_interval.store(micros, Ordering::Relaxed);
        if let Phase::Active(running) = &*self.lock() {
            if let Some(audio) = &running.audio {
                audio.set_audio_interval(micros);
            }
        }
    }

    pub fn audio_interval(&self) -> u32 {
        self.audio_interval.load(Ordering::Relaxed)
    }

    /// The audio story as the UI should tell it.
    pub fn audio_state(&self) -> AudioState {
        let (available, reason) = match &*self.lock() {
            Phase::Active(running) => (running.audio_available, running.audio_reason.clone()),
            _ => (false, None),
        };
        AudioState {
            configured: self.audio_runtime_dir.is_some(),
            buffer_len: self.buffer_len.load(Ordering::Relaxed),
            interval_us: self.audio_interval.load(Ordering::Relaxed),
            available,
            reason,
            speaker: self.speaker_wanted.load(Ordering::Relaxed),
            mic: self.mic_wanted.load(Ordering::Relaxed),
        }
    }

    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    /// Whether an explicit stop has suspended automatic attachment.
    pub fn is_suspended(&self) -> bool {
        self.suspended.load(Ordering::Relaxed)
    }

    /// Start bridging, or do nothing if it is already running.
    pub fn start(&self) -> Result<State> {
        {
            let mut phase = self.lock();
            Self::reap_locked(&mut phase);
            match &*phase {
                Phase::Active(running) => {
                    return Ok(State::Bridged {
                        real_mac: running.real_mac.clone(),
                        virtual_mac: running.virtual_mac.clone(),
                    });
                }
                // Honest rather than blocking: waiting here would hold the
                // caller (and its client connection) for seconds, and the
                // in-flight start will publish its result through status.
                Phase::Starting { .. } => return Err(Error::Busy),
                Phase::Idle => *phase = Phase::Starting { abort: false },
            }
        }
        // The user has asked for the bridge; that overrides any earlier stop.
        self.suspended.store(false, Ordering::Relaxed);

        // Everything blocking happens here, with the phase lock released:
        // the udev claim, feature reads, uhid creation, waiting for the
        // driver to bind.
        let engaged = match self.ensure_claim() {
            Ok(engaged) => engaged,
            Err(error) => {
                *self.lock() = Phase::Idle;
                return Err(error);
            }
        };
        let built = self.build();
        if built.is_err() && engaged {
            // We took a controller we could not use; give it straight back.
            self.release_claim();
        }

        let mut phase = self.lock();
        let aborted = matches!(&*phase, Phase::Starting { abort: true });
        match built {
            Ok(running) => {
                if aborted {
                    // A stop arrived while we were starting. The stop already
                    // returned, so finish its work: tear down what was built
                    // and report the resulting un-bridged state.
                    *phase = Phase::Idle;
                    drop(phase);
                    Self::teardown(running);
                    self.release_claim();
                    return Ok(crate::probe_state());
                }
                let state = State::Bridged {
                    real_mac: running.real_mac.clone(),
                    virtual_mac: running.virtual_mac.clone(),
                };
                *phase = Phase::Active(running);
                Ok(state)
            }
            Err(error) => {
                *phase = Phase::Idle;
                Err(error)
            }
        }
    }

    /// The blocking part of a start. Called with the lock NOT held.
    fn build(&self) -> Result<Running> {
        let audio_options = self
            .audio_runtime_dir
            .clone()
            .map(|runtime_dir| AudioOptions {
                runtime_dir,
                speaker: self.speaker_wanted.load(Ordering::Relaxed),
                mic: self.mic_wanted.load(Ordering::Relaxed),
                buffer_len: self.buffer_len.load(Ordering::Relaxed),
                interval_us: self.audio_interval.load(Ordering::Relaxed),
            });
        let mut bridge = Bridge::start(Arc::clone(&self.metrics), audio_options)?;
        let State::Bridged {
            real_mac,
            virtual_mac,
        } = bridge.state()
        else {
            unreachable!("a started bridge is bridged");
        };

        // A device the kernel never bound is not a bridge, and dropping here
        // releases the claim rather than leaving a hidden controller behind.
        if !bridge.wait_until_started(START_TIMEOUT)? {
            return Err(Error::Virtual(ds5_virtual::Error::NeverStarted));
        }

        let (mut input, mut events) = bridge.split()?;
        let audio = events.audio().map(|audio| audio.handle());
        let (audio_available, audio_reason) = match events.audio().map(|a| a.availability()) {
            Some(ds5_audio::Availability::Ready) => (true, None),
            Some(ds5_audio::Availability::Unavailable { reason }) => (false, Some(reason.clone())),
            None => (false, None),
        };
        let stop = Arc::new(AtomicBool::new(false));

        let events_stop = Arc::clone(&stop);
        let events_thread = std::thread::spawn(move || {
            events.run(&events_stop);
            events
        });
        let hot_stop = Arc::clone(&stop);
        let hot = std::thread::spawn(move || input.run(&hot_stop));

        Ok(Running {
            stop,
            hot,
            events: events_thread,
            real_mac,
            virtual_mac,
            since: Instant::now(),
            audio,
            audio_available,
            audio_reason,
        })
    }

    fn teardown(running: Running) {
        running.stop.store(true, Ordering::Relaxed);
        // Both pumps wait in bounded slices, so neither join can hang.
        let _ = running.hot.join();
        // Dropping the event pump destroys the virtual device and releases
        // the claim.
        drop(running.events.join());
    }

    /// Stop bridging and hand the controller back. Idempotent.
    ///
    /// Also suspends automatic attachment until the next explicit start: a
    /// stop is a statement of intent, not a momentary condition, and the
    /// auto-attach timer must not overrule it seconds later.
    ///
    /// Returns whether there was anything to stop (a running bridge or a
    /// start in flight).
    pub fn stop(&self) -> bool {
        self.suspended.store(true, Ordering::Relaxed);
        let mut phase = self.lock();
        match std::mem::replace(&mut *phase, Phase::Idle) {
            Phase::Active(running) => {
                // Torn down under the lock, deliberately: it takes at most a
                // couple of bounded slices, and no client may observe a state
                // where the bridge is "stopped" but the claim still held.
                Self::teardown(running);
                drop(phase);
                self.release_claim();
                true
            }
            Phase::Starting { .. } => {
                // The starter owns the resources; leave it the note.
                *phase = Phase::Starting { abort: true };
                true
            }
            Phase::Idle => {
                // No session, but a standing claim may still be held from a
                // controller that disconnected. An explicit stop means the
                // user wants their controller back either way.
                drop(phase);
                self.release_claim();
                false
            }
        }
    }

    /// Tear down the session if either pump has ended on its own.
    ///
    /// The input pump returns when the controller stops answering; the event
    /// pump returns if uhid fails. Either way the virtual session is dead. The
    /// address-scoped claim intentionally remains installed so a returning
    /// controller is hidden before Steam can open its new nodes.
    pub fn reap(&self) -> bool {
        let mut phase = self.lock();
        Self::reap_locked(&mut phase)
    }

    fn reap_locked(phase: &mut Phase) -> bool {
        let dead = matches!(
            &*phase,
            Phase::Active(running)
                if running.hot.is_finished() || running.events.is_finished()
        );
        if dead {
            if let Phase::Active(running) = std::mem::replace(phase, Phase::Idle) {
                Self::teardown(running);
            }
            // The claim is deliberately NOT released: the controller has gone
            // but we intend to take it again the moment it returns, and the
            // rule has to already be in place when its new nodes are created.
        }
        dead
    }

    /// What the bridge is doing, without changing anything the caller can see.
    pub fn state(&self) -> State {
        {
            let mut phase = self.lock();
            Self::reap_locked(&mut phase);
            match &*phase {
                Phase::Active(running) => {
                    return State::Bridged {
                        real_mac: running.real_mac.clone(),
                        virtual_mac: running.virtual_mac.clone(),
                    };
                }
                // A start in flight reports like the probe: it either becomes
                // Bridged within seconds or fails back to this.
                Phase::Starting { .. } | Phase::Idle => {}
            }
        }
        crate::probe_state()
    }

    /// How long the current bridge has been up.
    pub fn uptime(&self) -> Option<std::time::Duration> {
        match &*self.lock() {
            Phase::Active(running) => Some(running.since.elapsed()),
            _ => None,
        }
    }

    pub fn is_bridged(&self) -> bool {
        matches!(&*self.lock(), Phase::Active(_) | Phase::Starting { .. })
    }

    /// A poisoned lock means a thread panicked while holding it, which for this
    /// state means "the bridge may be half torn down". Recovering the value is
    /// still the right move: refusing to look would leave the claim in place,
    /// and the claim is the thing that must never be stranded.
    fn lock(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_something_that_never_started_is_not_an_error() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        assert!(!supervisor.stop(), "nothing was running");
        assert!(!supervisor.stop(), "and still nothing is");
        assert!(!supervisor.is_bridged());
        assert_eq!(supervisor.uptime(), None);
    }

    #[test]
    fn state_falls_back_to_probing_when_not_bridged() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        // Whatever the machine looks like, an unstarted supervisor must not
        // claim to be bridging.
        assert!(!matches!(supervisor.state(), State::Bridged { .. }));
    }

    #[test]
    fn an_explicit_stop_suspends_auto_attachment_until_a_start() {
        // The daemon's retry loop consults this; without it, stopping the
        // bridge un-hid the controller, which re-armed the very condition the
        // retry loop attaches on, and the controller was re-claimed within
        // seconds of the user switching it off.
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        assert!(!supervisor.is_suspended(), "fresh supervisors auto-attach");
        supervisor.stop();
        assert!(supervisor.is_suspended(), "stop is intent, not a moment");
        // A failing start still counts as explicit intent to run.
        let _ = supervisor.start();
        assert!(!supervisor.is_suspended());
    }

    #[test]
    fn a_concurrent_start_is_refused_rather_than_queued() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        *supervisor.phase.lock().unwrap() = Phase::Starting { abort: false };
        assert!(matches!(supervisor.start(), Err(Error::Busy)));
        assert!(supervisor.is_bridged(), "starting counts as bridged-ish");
    }

    #[test]
    fn a_stop_during_a_start_leaves_the_abort_note() {
        let supervisor = Supervisor::new(Arc::new(Metrics::new()));
        *supervisor.phase.lock().unwrap() = Phase::Starting { abort: false };
        assert!(supervisor.stop(), "there was something to stop");
        assert!(matches!(
            &*supervisor.phase.lock().unwrap(),
            Phase::Starting { abort: true }
        ));
    }
}
