//! Carry the controller's speaker, microphone and haptics — the capability
//! Linux has no driver for and the reason this project exists.
//!
//! Four owners, none of which can delay another:
//!
//! * the PipeWire **graph** owns the virtual endpoints and touches nothing but
//!   two lock-free rings, so each ring remains single-producer/single-consumer;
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
//! through it too. A host backend being unavailable therefore degrades to
//! "no audio, everything else works" — the transmitter still carries every
//! game-driven effect.

// Denied rather than forbidden: the rings are the one module that needs
// `unsafe` (the SPSC cell contract), and they opt in explicitly and carry
// their own safety argument and tests. Everything else stays safe.
#![deny(unsafe_code)]
#![allow(clippy::needless_range_loop)]

pub mod codec;
pub mod engine;
pub mod graph;
pub mod ring;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use ds5_telemetry::Metrics;
use ds5_transport::{Message, ReportSink, Transmitter};

pub use ds5_transport::DEFAULT_AUDIO_BUFFER_LEN;
pub use engine::{Shared, SINK_FRAME_BYTES};
pub use ring::{ByteRing, MicRing, Waker};

use engine::{Command, Engine};
use ring::ByteRing as Ring;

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

/// What the daemon needs to know about how audio came up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// The selected host endpoints are live.
    Ready,
    /// The bridge works, audio does not, and this is why.
    Unavailable { reason: String },
}

/// The audio pipeline: one host backend, an encoder/decoder thread, and the
/// transmitter that every output report leaves through.
pub struct Audio {
    outbox: Sender<Message>,
    speaker: Sender<Command>,
    stop: Arc<AtomicBool>,
    engine: Option<std::thread::JoinHandle<()>>,
    transmitter: Option<std::thread::JoinHandle<()>>,
    /// Dropped last: the graph's rings outlive the threads that use them.
    graph: Option<graph::Graph>,
    availability: Availability,
}

impl Audio {
    /// Bring up the transmitter and the engine, and try to bring up the graph.
    ///
    /// `writer` is wherever reports should go — in production a second
    /// handle on the controller's hidraw node, in tests a buffer. This crate
    /// deliberately does not know which: audio has no business knowing how
    /// the controller is reached.
    ///
    /// Backend failure still leaves a working transmitter, because rumble
    /// must not depend on host audio availability.
    pub fn start<S: ReportSink + 'static>(
        writer: S,
        shared: Arc<Shared>,
        metrics: Arc<Metrics>,
        runtime_dir: Option<String>,
    ) -> Self {
        // Sized against PipeWire's LARGEST *permitted* quantum. `clock.quantum` here is 512 and
        // `clock.max-quantum` is 8192; any client may ask for a bigger buffer
        // and move the whole graph. At 8192 the four-channel sink delivers one
        // 64 KiB chunk, and a ring smaller than one chunk rejects every chunk
        // whole. Capacity is memory, not latency — the engine drains at
        // roughly fifty times real time, so depth here never adds delay.
        let speaker_pcm = Arc::new(Ring::new(256 * 1024));
        let mic_pcm = Arc::new(Ring::new(64 * 1024));

        // One doorbell, two producers: the PipeWire graph and the input
        // hot path, which already holds `shared`. It exists before either thread,
        // so a wake that arrives before the engine is attached is a no-op
        // rather than a panic.
        let waker = Arc::clone(&shared.waker);
        let graph_result = graph::spawn(
            graph::GraphConfig { runtime_dir },
            Arc::clone(&speaker_pcm),
            Arc::clone(&mic_pcm),
            Arc::clone(&waker),
        );
        let (graph, availability) = match graph_result {
            Ok(graph) => (Some(graph), Availability::Ready),
            Err(reason) => (None, Availability::Unavailable { reason }),
        };

        let (outbox, inbox) = std::sync::mpsc::channel();
        let (speaker, speaker_rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));

        let transmitter = {
            let stop = Arc::clone(&stop);
            let transmitter = Transmitter::new(writer, inbox, Arc::clone(&metrics));
            std::thread::Builder::new()
                .name("ds5-transmit".into())
                .spawn(move || transmitter.run(&stop))
                .ok()
        };

        let engine = {
            let stop = Arc::clone(&stop);
            let mut engine = Engine::new(
                outbox.clone(),
                speaker_rx,
                shared,
                metrics,
                speaker_pcm,
                mic_pcm,
            );
            std::thread::Builder::new()
                .name("ds5-audio".into())
                .spawn(move || engine.run(&stop))
                .ok()
        };

        if let Some(handle) = &engine {
            waker.attach(handle.thread().clone());
        }

        let availability = if transmitter.is_some() && engine.is_some() {
            availability
        } else {
            Availability::Unavailable {
                reason: "an audio thread could not be spawned".into(),
            }
        };

        Audio {
            outbox,
            speaker,
            stop,
            engine,
            transmitter,
            graph,
            availability,
        }
    }

    pub fn availability(&self) -> &Availability {
        &self.availability
    }

    /// Hand a wired output report (rumble, lightbar, triggers) to the
    /// transmitter.
    pub fn forward_output(&self, report: Vec<u8>) {
        let _ = self.outbox.send(Message::Output(report));
    }

    pub fn set_mic(&self, enabled: bool) {
        let _ = self.outbox.send(Message::SetMic(enabled));
    }

    pub fn set_speaker(&self, enabled: bool) {
        self.command(Command::Speaker(enabled));
    }

    /// Play a self-test tone for `millis`, generated inside the daemon.
    pub fn play_test_tone(&self, millis: u32) {
        self.command(Command::Tone {
            frames: tone_frames(millis),
        });
    }

    /// Drive the motors for `millis`, so the player can feel the path.
    pub fn rumble_test(&self, millis: u32, strength: u8) {
        let _ = self.outbox.send(Message::RumbleTest { millis, strength });
    }

    /// How much the controller is asked to buffer. Takes effect on the next
    /// audio report, with no restart.
    pub fn set_buffer_len(&self, len: u8) {
        let _ = self.outbox.send(Message::SetBufferLen(len));
    }

    /// The gap between audio reports, in microseconds. Tuned by ear because
    /// the controller's true consumption rate has never been verified.
    pub fn set_audio_interval(&self, micros: u32) {
        let _ = self.outbox.send(Message::SetAudioInterval(micros));
    }

    /// Refresh the audio status on the firmware's cadence, or only on demand.
    pub fn set_keepalive(&self, on: bool) {
        let _ = self.outbox.send(Message::SetKeepalive(on));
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
            speaker: self.speaker.clone(),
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
        let _ = self.outbox.send(Message::Stop);
        for thread in [self.engine.take(), self.transmitter.take()]
            .into_iter()
            .flatten()
        {
            let _ = thread.join();
        }
        // Only now tear the graph down: its callbacks share rings with the
        // engine that has just stopped.
        self.graph.take();
    }
}

/// Control-plane access to a running pipeline.
#[derive(Clone)]
pub struct AudioHandle {
    outbox: Sender<Message>,
    speaker: Sender<Command>,
}

impl AudioHandle {
    pub fn set_mic(&self, enabled: bool) {
        let _ = self.outbox.send(Message::SetMic(enabled));
    }

    pub fn set_speaker(&self, enabled: bool) {
        let _ = self.speaker.send(Command::Speaker(enabled));
    }

    pub fn play_test_tone(&self, millis: u32) {
        let _ = self.speaker.send(Command::Tone {
            frames: tone_frames(millis),
        });
    }

    pub fn rumble_test(&self, millis: u32, strength: u8) {
        let _ = self.outbox.send(Message::RumbleTest { millis, strength });
    }

    pub fn set_buffer_len(&self, len: u8) {
        let _ = self.outbox.send(Message::SetBufferLen(len));
    }

    pub fn set_audio_interval(&self, micros: u32) {
        let _ = self.outbox.send(Message::SetAudioInterval(micros));
    }

    pub fn set_keepalive(&self, on: bool) {
        let _ = self.outbox.send(Message::SetKeepalive(on));
    }
}

#[cfg(test)]
mod tests {
    use super::tone_frames;

    #[test]
    fn a_sixty_second_tone_is_not_capped_or_left_as_a_half_pair() {
        assert_eq!(tone_frames(0), 0);
        assert_eq!(tone_frames(60_000), 5_626);
        assert_eq!(tone_frames(60_000) % 2, 0);
    }
}
