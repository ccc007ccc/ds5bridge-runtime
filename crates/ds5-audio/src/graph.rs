//! The PipeWire half: a virtual sink applications play into, and a virtual
//! source they record from.
//!
//! This file owns the one thread PipeWire runs on. Everything PipeWire hands
//! us happens in realtime process callbacks on that thread, and the only thing
//! those callbacks are allowed to do is move bytes through the SPSC rings —
//! no locks, no allocation, no syscalls beyond what the stream itself does. A
//! stalled callback here stalls the user's entire audio graph, not just the
//! controller.
//!
//! Failure is a first-class outcome: the daemon runs as root and PipeWire is a
//! session service, so "no PipeWire" is an ordinary Tuesday (headless boot,
//! misconfigured session, wrong runtime dir). The bridge must keep translating
//! input regardless, which is why `spawn` reports availability instead of
//! erroring the caller to death.

use std::sync::Arc;
use std::time::Duration;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use spa::pod::Pod;

use crate::engine::SINK_CHANNELS;
use crate::ring::{ByteRing, Waker};

/// Node names are the stable handles `pw-play --target` and the volume UI
/// key off; descriptions are what humans read in the sound panel.
///
/// The set mirrors what a real DualSense presents over USB, measured with one
/// plugged in rather than inferred from the UCM file:
///
/// | real device | channels | here |
/// |---|---|---|
/// | `HiFi__SpeakerHaptic__sink` | 4, `FL FR RL RR` | `ds5bridge_output` |
/// | `HiFi__Speaker__sink` | 1, `MONO` | `ds5bridge_speaker` |
/// | `HiFi__Mic__source` | 1, `MONO` | `ds5bridge_mic` |
///
/// The haptic-capable sink carries the higher priority, as UCM gives it 200
/// against 100, so a session manager picks it by default — which is what makes
/// a real controller show the richer device as the default one.
pub const SINK_NAME: &str = "ds5bridge_output";
pub const MONO_SINK_NAME: &str = "ds5bridge_speaker";
pub const SOURCE_NAME: &str = "ds5bridge_mic";

/// Descriptions and nicknames copied from a real controller on USB, verbatim.
///
/// An application choosing an output shows the description, and a user who has
/// used a cabled DualSense should read the same words. The node *names* stay
/// ours because they are our handles, but nothing a person sees differs.
const SINK_DESCRIPTION: &str =
    "DualSense wireless controller (PS5) Internal Mono Speaker + Haptic Feedback";
const SINK_NICK: &str = "Internal Mono Speaker + Haptic Feedback";
const MONO_SINK_DESCRIPTION: &str = "DualSense wireless controller (PS5) Internal Mono Speaker";
const MONO_SINK_NICK: &str = "Internal Mono Speaker";
const SOURCE_DESCRIPTION: &str = "DualSense wireless controller (PS5) Internal Microphone";
const SOURCE_NICK: &str = "Internal Microphone";

/// What a real controller asks for, and it is deliberately low.
///
/// All three of its user-visible nodes sit at 90, far below the laptop's own
/// speakers at 1000, so plugging a controller in never steals the default
/// output — you have to choose it. An earlier version here used 1200 and 1100,
/// which would have made a connected controller the default sound device for
/// the whole desktop. That is not what the hardware does, and not what anyone
/// wants.
const NODE_PRIORITY: &str = "90";

pub struct GraphConfig {
    /// The desktop user's runtime dir (`/run/user/<uid>`), because the daemon
    /// runs as root and PipeWire is a per-session service: without pointing
    /// the client library at the user's socket there is nothing to connect to.
    pub runtime_dir: Option<String>,
}

/// A running graph. Dropping it asks the PipeWire thread to quit and joins it.
pub struct Graph {
    quit: Option<pw::channel::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Graph {
    fn drop(&mut self) {
        if let Some(quit) = self.quit.take() {
            let _ = quit.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Start the graph, or say why it cannot start.
///
/// `speaker_pcm` receives what applications play (4-channel S16 interleaved);
/// `mic_pcm` supplies what they record (mono S16). The rings are the entire
/// interface — the engine on the far side neither knows nor cares that this
/// side exists.
pub fn spawn(
    config: GraphConfig,
    speaker_pcm: Arc<ByteRing>,
    mic_pcm: Arc<ByteRing>,
    waker: Arc<Waker>,
) -> Result<Graph, String> {
    if let Some(dir) = &config.runtime_dir {
        // The client library looks at PIPEWIRE_RUNTIME_DIR then
        // XDG_RUNTIME_DIR. Only fill the gap; a caller who set either knows
        // better than we do.
        if std::env::var_os("PIPEWIRE_RUNTIME_DIR").is_none()
            && std::env::var_os("XDG_RUNTIME_DIR").is_none()
        {
            std::env::set_var("PIPEWIRE_RUNTIME_DIR", dir);
        }
    }

    let (quit_tx, quit_rx) = pw::channel::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

    let thread = std::thread::Builder::new()
        .name("ds5-audio-pw".into())
        .spawn(move || run_loop(quit_rx, ready_tx, speaker_pcm, mic_pcm, waker))
        .map_err(|error| format!("cannot spawn the PipeWire thread: {error}"))?;

    // Wait for the connection verdict so the caller can report audio
    // availability truthfully instead of optimistically.
    match ready_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(())) => Ok(Graph {
            quit: Some(quit_tx),
            thread: Some(thread),
        }),
        Ok(Err(reason)) => {
            let _ = thread.join();
            Err(reason)
        }
        Err(_) => {
            // The thread is stuck dialling; ask it to stop and move on.
            let _ = quit_tx.send(());
            let _ = thread.join();
            Err("PipeWire did not answer within three seconds".into())
        }
    }
}

fn run_loop(
    quit: pw::channel::Receiver<()>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
    speaker_pcm: Arc<ByteRing>,
    mic_pcm: Arc<ByteRing>,
    waker: Arc<Waker>,
) {
    let report = |result: Result<(), String>| {
        let _ = ready.send(result);
    };

    pw::init();
    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(mainloop) => mainloop,
        Err(error) => return report(Err(format!("main loop: {error}"))),
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(context) => context,
        Err(error) => return report(Err(format!("context: {error}"))),
    };
    let core = match context.connect_rc(None) {
        Ok(core) => core,
        Err(error) => {
            return report(Err(format!(
                "cannot reach the user's PipeWire (is a session running?): {error}"
            )))
        }
    };

    // ---- the sink: applications play into this ----
    let sink_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_CLASS => "Audio/Sink",
        *pw::keys::NODE_NAME => SINK_NAME,
        *pw::keys::NODE_DESCRIPTION => SINK_DESCRIPTION,
        *pw::keys::NODE_VIRTUAL => "true",
        *pw::keys::AUDIO_CHANNELS => "4",
        *pw::keys::NODE_NICK => SINK_NICK,
        *pw::keys::PRIORITY_SESSION => NODE_PRIORITY,
        // FL, FR, RL, RR — what a real DualSense presents. Its USB descriptor
        // declares wChannelConfig 0x0033, which through the UAC1 position
        // table is exactly this, and the ALSA UCM profile binds the haptic
        // actuators to that rear pair. An earlier version declared AUX0/AUX1,
        // which is wrong twice: an application copying the real device's
        // layout finds something different, and PipeWire's channelmix treats
        // AUX channels as not-to-be-mixed-into where it will fold a stereo
        // client into RL/RR.
        "audio.position" => "FL,FR,RL,RR",
    };
    let sink_stream = match pw::stream::StreamBox::new(&core, "ds5-speaker", sink_props) {
        Ok(stream) => stream,
        Err(error) => return report(Err(format!("sink stream: {error}"))),
    };
    let mono_pcm = Arc::clone(&speaker_pcm);
    let mono_waker = Arc::clone(&waker);
    let sink_listener = sink_stream
        .add_local_listener_with_user_data((speaker_pcm, waker))
        .process(|stream, (ring, waker)| {
            if let Some(mut buffer) = stream.dequeue_buffer() {
                let datas = buffer.datas_mut();
                if let Some(data) = datas.first_mut() {
                    let valid = data.chunk().size() as usize;
                    if let Some(samples) = data.data() {
                        let take = valid.min(samples.len());
                        // A full ring drops inside push() and counts it; the
                        // callback itself never waits.
                        ring.push(&samples[..take]);
                        // Hand the engine its work now rather than letting it
                        // find out on a timer. Both calls are realtime-safe.
                        waker.wake();
                    }
                }
            }
        })
        .register();
    let _sink_listener = match sink_listener {
        Ok(listener) => listener,
        Err(error) => return report(Err(format!("sink listener: {error}"))),
    };

    let sink_pod_bytes = format_pod(SINK_CHANNELS as u32);
    let Some(sink_pod) = Pod::from_bytes(&sink_pod_bytes) else {
        return report(Err("sink format pod".into()));
    };
    if let Err(error) = sink_stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut [sink_pod],
    ) {
        return report(Err(format!("sink connect: {error}")));
    }

    // ---- the mono sink: the speaker without the actuators ----
    //
    // A real controller offers this as a separate device, and an application
    // that only wants sound should not have to know the haptic pair exists.
    // It feeds the same ring: both callbacks run on this one PipeWire thread,
    // so the ring stays single-producer, and each mono sample is widened into
    // the four-channel frame the engine expects with the rear pair silent.
    let mono_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_CLASS => "Audio/Sink",
        *pw::keys::NODE_NAME => MONO_SINK_NAME,
        *pw::keys::NODE_DESCRIPTION => MONO_SINK_DESCRIPTION,
        *pw::keys::NODE_VIRTUAL => "true",
        *pw::keys::AUDIO_CHANNELS => "1",
        *pw::keys::NODE_NICK => MONO_SINK_NICK,
        *pw::keys::PRIORITY_SESSION => NODE_PRIORITY,
        "audio.position" => "MONO",
    };
    let mono_stream = match pw::stream::StreamBox::new(&core, "ds5-speaker-mono", mono_props) {
        Ok(stream) => stream,
        Err(error) => return report(Err(format!("mono sink stream: {error}"))),
    };
    let mono_listener = mono_stream
        .add_local_listener_with_user_data((mono_pcm, mono_waker))
        .process(|stream, (ring, waker)| {
            if let Some(mut buffer) = stream.dequeue_buffer() {
                let datas = buffer.datas_mut();
                if let Some(data) = datas.first_mut() {
                    let valid = data.chunk().size() as usize;
                    if let Some(samples) = data.data() {
                        let take = valid.min(samples.len()) / 2 * 2;
                        // Widen mono into the four-channel frame: the speaker
                        // pair carries the sample, the actuators stay silent.
                        let mut frame = [0u8; 8];
                        for pair in samples[..take].chunks_exact(2) {
                            frame[0..2].copy_from_slice(pair);
                            frame[2..4].copy_from_slice(pair);
                            ring.push(&frame);
                        }
                        waker.wake();
                    }
                }
            }
        })
        .register();
    let _mono_listener = match mono_listener {
        Ok(listener) => listener,
        Err(error) => return report(Err(format!("mono sink listener: {error}"))),
    };

    let mono_pod_bytes = format_pod(1);
    let Some(mono_pod) = Pod::from_bytes(&mono_pod_bytes) else {
        return report(Err("mono sink format pod".into()));
    };
    if let Err(error) = mono_stream.connect(
        spa::utils::Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut [mono_pod],
    ) {
        return report(Err(format!("mono sink connect: {error}")));
    }

    // ---- the source: applications record from this ----
    let source_props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_CLASS => "Audio/Source",
        *pw::keys::NODE_NAME => SOURCE_NAME,
        *pw::keys::NODE_DESCRIPTION => SOURCE_DESCRIPTION,
        *pw::keys::NODE_VIRTUAL => "true",
        *pw::keys::AUDIO_CHANNELS => "1",
        *pw::keys::NODE_NICK => SOURCE_NICK,
        *pw::keys::PRIORITY_SESSION => NODE_PRIORITY,
        "audio.position" => "MONO",
    };
    let source_stream = match pw::stream::StreamBox::new(&core, "ds5-mic", source_props) {
        Ok(stream) => stream,
        Err(error) => return report(Err(format!("source stream: {error}"))),
    };
    let source_listener = source_stream
        .add_local_listener_with_user_data(mic_pcm)
        .process(|stream, ring| {
            if let Some(mut buffer) = stream.dequeue_buffer() {
                let requested_frames = buffer.requested() as usize;
                let datas = buffer.datas_mut();
                if let Some(data) = datas.first_mut() {
                    let capacity = data.data().map(|slice| slice.len()).unwrap_or(0);
                    // Mono S16: two bytes per frame. A requested() of zero
                    // means the server left it to us; fill the buffer.
                    let want = if requested_frames > 0 {
                        (requested_frames * 2).min(capacity)
                    } else {
                        capacity
                    };
                    if let Some(samples) = data.data() {
                        let got = ring.pop_up_to(&mut samples[..want]);
                        // Late microphone audio becomes silence, never a
                        // stalled consumer.
                        samples[got..want].fill(0);
                    }
                    let chunk = data.chunk_mut();
                    *chunk.offset_mut() = 0;
                    *chunk.stride_mut() = 2;
                    *chunk.size_mut() = want as u32;
                }
            }
        })
        .register();
    let _source_listener = match source_listener {
        Ok(listener) => listener,
        Err(error) => return report(Err(format!("source listener: {error}"))),
    };

    let source_pod_bytes = format_pod(1);
    let Some(source_pod) = Pod::from_bytes(&source_pod_bytes) else {
        return report(Err("source format pod".into()));
    };
    if let Err(error) = source_stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut [source_pod],
    ) {
        return report(Err(format!("source connect: {error}")));
    }

    // Quit rides the loop itself, so it works from any thread.
    let mainloop_quit = mainloop.clone();
    let _receiver = quit.attach(mainloop.loop_(), move |_| mainloop_quit.quit());

    report(Ok(()));
    mainloop.run();
}

/// The S16 48 kHz format pod, for `channels` channels.
fn format_pod(channels: u32) -> Vec<u8> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::S16LE);
    info.set_rate(crate::codec::SAMPLE_RATE);
    info.set_channels(channels);
    let mut position = [0u32; 64];
    if channels == 1 {
        position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    } else {
        position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
        position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
        // The haptic actuators are the rear pair on real hardware.
        position[2] = spa::sys::SPA_AUDIO_CHANNEL_RL;
        position[3] = spa::sys::SPA_AUDIO_CHANNEL_RR;
    }
    info.set_position(position);

    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        }),
    )
    .expect("serialising a static format cannot fail")
    .0
    .into_inner()
}
