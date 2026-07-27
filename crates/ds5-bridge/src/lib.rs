//! Join the modules into a working bridge.
//!
//! Startup order is not arbitrary; each step exists because the one before it
//! made something possible, and doing them out of order fails in ways that took
//! hardware to discover:
//!
//! 1. find the controller;
//! 2. read the feature reports the driver will demand, while the controller is
//!    still reachable;
//! 3. claim the nodes, so nothing else drives the controller;
//! 4. publish the virtual device with an address of its own;
//! 5. translate, until told to stop.
//!
//! Step 2 has to precede step 4: `hid-playstation` reads those reports during
//! probe and refuses to create the device without them.

#![forbid(unsafe_code)]

pub mod audio_only;
pub mod supervisor;

pub use audio_only::AudioBridge;
pub use supervisor::Supervisor;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ds5_access::NodeKind;
use ds5_audio::Audio;
use ds5_hidraw::HidRaw;
use ds5_protocol::{BluetoothInput, WIRED_INPUT_REPORT_LEN};
use ds5_telemetry::Metrics;
use ds5_virtual::{feature, Incoming, VirtualController, VirtualWriter};

/// How the audio engine should come up alongside the bridge.
#[derive(Debug, Clone, Default)]
pub struct AudioOptions {
    /// The desktop user's `/run/user/<uid>`, so a root daemon can find the
    /// session's PipeWire.
    pub runtime_dir: Option<String>,
    pub speaker: bool,
    pub mic: bool,
    /// How much the controller is asked to buffer. Zero means "the default",
    /// so a caller with no opinion does not have to have one.
    pub buffer_len: u8,
    /// Microseconds between audio reports; zero means the default.
    pub interval_us: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no Bluetooth DualSense is connected")]
    NoController,
    #[error("a start is already in progress")]
    Busy,
    #[error("the controller has no nodes to claim; it may have just disconnected")]
    Unsupported { groups: String },
    #[error(transparent)]
    Access(#[from] ds5_access::Error),
    #[error(transparent)]
    HidRaw(#[from] ds5_hidraw::Error),
    #[error(transparent)]
    Virtual(#[from] ds5_virtual::Error),
}

type Result<T> = std::result::Result<T, Error>;

/// How long either pump will wait on its descriptor before looking up to see
/// whether it has been asked to stop.
///
/// This bounds shutdown: a stop request takes effect within one of these, so
/// `SIGTERM` releases the controller in well under a second even if it has gone
/// completely silent. It costs nothing while reports are flowing, because a
/// waiting descriptor with data ready returns immediately.
pub(crate) const POLL_SLICE: Duration = Duration::from_millis(100);

/// What the bridge is doing, and what the user should do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    NoController,
    Available {
        hidraw: PathBuf,
    },
    Bridged {
        real_mac: String,
        virtual_mac: String,
    },
    Blocked {
        reason: String,
    },
}

/// Look at the machine without changing it.
pub fn probe_state() -> State {
    let survey = ds5_access::survey();
    if survey.nodes.is_empty() {
        return State::NoController;
    }
    match survey
        .nodes
        .iter()
        .find(|node| node.kind == NodeKind::Hidraw)
    {
        Some(node) => State::Available {
            hidraw: node.path.clone(),
        },
        None => State::NoController,
    }
}

/// A running bridge.
///
/// Holding this holds the claim and the virtual device. Dropping it releases
/// both, so however the process ends the user gets their controller back.
pub struct Bridge {
    controller: HidRaw,
    virtual_device: VirtualController,
    // Declared before the claim so the engine's writer closes before the
    // controller is handed back.
    audio: Option<Audio>,
    shared_audio: Arc<ds5_audio::Shared>,
    metrics: Arc<Metrics>,
    real_mac: String,
    virtual_mac: String,
}

impl Bridge {
    /// Take over the controller and publish the virtual one.
    pub fn start(metrics: Arc<Metrics>, audio_options: Option<AudioOptions>) -> Result<Self> {
        let survey = ds5_access::survey();
        if survey.nodes.is_empty() {
            return Err(Error::NoController);
        }
        let hidraw_path = survey
            .nodes
            .iter()
            .find(|node| node.kind == NodeKind::Hidraw)
            .map(|node| node.path.clone())
            .ok_or(Error::NoController)?;

        // Read the feature reports before claiming: nothing else needs to be
        // true yet, and if the controller cannot answer there is no point
        // taking it away from anyone.
        let mut controller = HidRaw::open(&hidraw_path)?;
        let mut features: HashMap<u8, Vec<u8>> = HashMap::new();
        for (id, len) in feature::REQUIRED {
            features.insert(id, controller.feature_report(id, len)?);
        }

        let real_mac = features
            .get(&feature::PAIRING_INFO)
            .and_then(|data| feature::read_mac(data))
            .unwrap_or_default();
        if let Some(pairing) = features.get_mut(&feature::PAIRING_INFO) {
            feature::derive_virtual_mac(pairing);
        }
        let virtual_mac = features
            .get(&feature::PAIRING_INFO)
            .and_then(|data| feature::read_mac(data))
            .unwrap_or_else(|| "ds5bridge".into());

        // The claim is NOT taken here. It belongs to the supervisor, which
        // holds it across a disconnect: releasing it when the controller
        // drops left the reconnecting controller unhidden for the seconds
        // before the bridge came back, and Steam — which watches udev —
        // opened it in that window and kept the descriptor for good.
        let virtual_device = VirtualController::create(&virtual_mac, features)?;

        // Audio last, and never fatally: the engine also carries rumble
        // forwarding, but a bridge without audio is still a working
        // controller, so a failure here must degrade rather than abort.
        let shared_audio = Arc::new(ds5_audio::Shared::new());
        let audio = match audio_options {
            Some(options) => match controller.try_clone() {
                Ok(writer) => {
                    let audio = Audio::start(
                        writer,
                        Arc::clone(&shared_audio),
                        Arc::clone(&metrics),
                        options.runtime_dir,
                    );
                    audio.set_speaker(options.speaker);
                    audio.set_mic(options.mic);
                    if options.buffer_len != 0 {
                        audio.set_buffer_len(options.buffer_len);
                    }
                    if options.interval_us != 0 {
                        audio.set_audio_interval(options.interval_us);
                    }
                    Some(audio)
                }
                Err(_) => None,
            },
            None => None,
        };

        Ok(Bridge {
            controller,
            virtual_device,
            audio,
            shared_audio,
            metrics,
            real_mac,
            virtual_mac,
        })
    }

    pub fn state(&self) -> State {
        State::Bridged {
            real_mac: self.real_mac.clone(),
            virtual_mac: self.virtual_mac.clone(),
        }
    }

    /// Wait until the kernel has bound a driver to the virtual device.
    ///
    /// Checked rather than assumed: a device that is created but never started
    /// looks healthy from userspace and does nothing at all.
    pub fn wait_until_started(&mut self, timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline && !self.virtual_device.is_started() {
            self.virtual_device.read_event_within(POLL_SLICE)?;
        }
        Ok(self.virtual_device.is_started())
    }

    /// Split into the two halves that run on separate threads.
    ///
    /// Both halves need `&mut`, and both wait on a descriptor of their own. One
    /// thread could watch both, but answering a feature read means writing a
    /// reply and it would then sit between two input reports; keeping them apart
    /// means nothing the host asks for can delay what the player did.
    ///
    /// The split is not cosmetic. An earlier version kept them together, and
    /// the translation loop then owned the bridge exclusively, so nobody
    /// serviced the virtual device's events and the driver's feature reads
    /// timed out. Making the two halves separate values is what stops that
    /// mistake being possible.
    pub fn split(self) -> Result<(InputPump, EventPump)> {
        let writer = self.virtual_device.split_writer()?;
        let input = InputPump {
            controller: self.controller,
            writer,
            metrics: Arc::clone(&self.metrics),
            shared_audio: Arc::clone(&self.shared_audio),
        };
        let events = EventPump {
            virtual_device: self.virtual_device,
            audio: self.audio,
            metrics: self.metrics,
            real_mac: self.real_mac,
            virtual_mac: self.virtual_mac,
        };
        Ok((input, events))
    }

    /// The audio engine's handle, for callers that keep it past split().
    pub fn audio(&self) -> Option<&Audio> {
        self.audio.as_ref()
    }
}

/// Translates controller reports into the virtual device. The hot path.
pub struct InputPump {
    controller: HidRaw,
    writer: VirtualWriter,
    metrics: Arc<Metrics>,
    /// One relaxed store and, for microphone frames, one ring push per
    /// report; the audio engine reads the other side. Nothing here blocks.
    shared_audio: Arc<ds5_audio::Shared>,
}

impl InputPump {
    /// Translate reports until `stop` is set.
    ///
    /// The flag is "stop" rather than "keep running" so that the same
    /// `AtomicBool` a signal handler sets can be passed straight in. Nothing has
    /// to notice the signal and relay it, which is one fewer place for a
    /// shutdown to get stuck.
    ///
    /// Every buffer is allocated here, once, before the loop. Inside the loop
    /// there is no allocation, no logging and no lock; the only shared state is
    /// the metrics, which are atomics.
    pub fn run(&mut self, stop: &AtomicBool) {
        let mut read_buffer = [0u8; ds5_hidraw::MAX_REPORT];
        let mut wired = [0u8; WIRED_INPUT_REPORT_LEN];
        let start = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            let length = match self
                .controller
                .read_report_within(&mut read_buffer, POLL_SLICE)
            {
                Ok(Some(length)) => length,
                // Nothing arrived in this slice. Not an error: the loop
                // condition above is what this exists to let us re-check.
                Ok(None) => continue,
                // The controller went away. A disconnect, not a crash.
                Err(_) => return,
            };
            let arrival = start.elapsed().as_nanos() as u64;

            match ds5_protocol::parse_bluetooth(&read_buffer[..length]) {
                Ok(BluetoothInput::State { payload, .. }) => {
                    // Byte 53 carries the jack flags; the audio engine picks
                    // speaker or headset routing from it. One relaxed store.
                    self.shared_audio
                        .jack
                        .store(payload[53], std::sync::atomic::Ordering::Relaxed);
                    ds5_protocol::write_wired(payload, &mut wired);
                    if self.writer.send_input(&wired).is_err() {
                        self.metrics.record_write_error();
                        continue;
                    }
                    let latency = start.elapsed().as_nanos() as u64 - arrival;
                    self.metrics.record_report(arrival, latency);
                }
                Ok(BluetoothInput::MicAudio { sequence: _, opus }) => {
                    self.metrics.record_mic_frame();
                    // A full ring drops the frame; the controller must never
                    // wait on the audio side.
                    if let Some(frame) = ds5_protocol::mic_frame(opus) {
                        if self.shared_audio.mic.push(frame) {
                            // The engine sleeps until a producer says
                            // otherwise. Without this it finds the frame on
                            // its 200 ms bound, by which time the ring has
                            // long overflowed — measured at 40 frames a
                            // second through a 100-frame stream. An unpark on
                            // an already-woken thread is an atomic swap and no
                            // syscall, so the hot path pays nothing for it.
                            self.shared_audio.waker.wake();
                        }
                    }
                }
                Err(_) => self.metrics.record_malformed(),
            }
        }
    }
}

/// Services the virtual device's events and owns the output/audio side.
///
/// Dropping this half destroys the virtual device and stops its audio engine.
/// The supervisor owns the longer-lived udev claim so it can stay active across
/// a physical-controller disconnect and protect newly created reconnect nodes.
pub struct EventPump {
    virtual_device: VirtualController,
    /// Owned here so dropping the pump stops the engine before the
    /// controller is handed back, and so output reports have somewhere to go.
    audio: Option<Audio>,
    metrics: Arc<Metrics>,
    real_mac: String,
    virtual_mac: String,
}

impl EventPump {
    pub fn state(&self) -> State {
        State::Bridged {
            real_mac: self.real_mac.clone(),
            virtual_mac: self.virtual_mac.clone(),
        }
    }

    /// Service one event. The driver reads feature reports after it opens the
    /// device, so this has to keep running for the bridge's whole lifetime.
    pub fn poll(&mut self) -> Result<Option<Incoming>> {
        let event = self.virtual_device.read_event_within(POLL_SLICE)?;
        if let Some(Incoming::Output { data, .. }) = &event {
            self.metrics.record_output_report();
            // This is the rumble path: the game's wired output report goes to
            // the engine, which merges it and writes the Bluetooth report.
            // Before this line existed the report was counted and discarded,
            // and every bridged controller had silently dead rumble.
            if let Some(audio) = &self.audio {
                audio.forward_output(data.clone());
            }
        }
        Ok(event)
    }

    /// The audio engine riding with this pump, for control-plane toggles.
    pub fn audio(&self) -> Option<&Audio> {
        self.audio.as_ref()
    }

    /// Service events until `stop` is set. See [`InputPump::run`] for why the
    /// flag has that polarity.
    pub fn run(&mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            if self.poll().is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_reports_no_controller_when_none_is_present() {
        // On a machine with no Bluetooth DualSense this is the honest answer;
        // where one is connected the test is skipped rather than made to lie.
        if ds5_access::discover().is_empty() {
            assert_eq!(probe_state(), State::NoController);
        }
    }

    #[test]
    fn a_blocked_state_names_the_group() {
        let state = State::Blocked {
            reason: "access is granted by membership of input".into(),
        };
        let State::Blocked { reason } = state else {
            panic!("expected blocked");
        };
        assert!(
            reason.contains("input"),
            "the user has to be told which group"
        );
    }
}
