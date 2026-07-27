//! The bridge with the uhid hook doing the hard part.
//!
//! With `ds5-uhid-hook` preloaded into `bluetoothd`, the controller already
//! appears to the system as a wired DualSense: one device, on the USB bus,
//! driven by `hid-playstation`, with input and rumble working. Everything this
//! project used to do to arrange that — publishing a second device, hiding the
//! first, deriving a MAC, pre-reading feature reports, claiming and recycling
//! nodes — is done, and better, by rewriting two fields of one `UHID_CREATE2`
//! event.
//!
//! What the hook cannot do is audio: the speaker needs Opus and a host audio
//! backend, and neither belongs inside a Bluetooth daemon. So that is all
//! this is.
//!
//! It reads the controller's `hidraw` for the jack, receives microphone Opus
//! frames from the hook's private runtime socket, and writes speaker audio:
//!
//! * the jack byte, so the encoder follows a headset being plugged in;
//! * microphone frames, which cannot pass through a native USB HID descriptor
//!   in Bluetooth form and therefore arrive over a private datagram socket;
//! * outgoing audio, which the hook stamps with a sequence number so there is
//!   still exactly one authority for that.

use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ds5_audio::Audio;
use ds5_hidraw::HidRaw;
use ds5_telemetry::Metrics;

use crate::{AudioOptions, Error, Result, POLL_SLICE};

/// Where a uhid-created HID device appears.
const UHID_ROOT: &str = "/sys/devices/virtual/misc/uhid";

/// The controller as it looks once the hook has rewritten it: a uhid device
/// on the **USB** bus.
///
/// That combination identifies exactly what we want and nothing else. A
/// genuinely cabled DualSense is a real USB device and does not appear under
/// `uhid` at all, and a Bluetooth one that the hook has not rewritten is on
/// bus `0005`. So this finds the hooked controller and only the hooked
/// controller, without having to ask BlueZ anything.
const HOOKED_PREFIX: &str = "0003:054C:0CE6.";

fn hooked_controller() -> Option<(std::path::PathBuf, String)> {
    let entries = std::fs::read_dir(UHID_ROOT).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_str()?;
        if !name.starts_with(HOOKED_PREFIX) {
            continue;
        }
        let hidraw = entry.path().join("hidraw");
        let Ok(nodes) = std::fs::read_dir(&hidraw) else {
            continue;
        };
        for node in nodes.flatten() {
            let node = node.file_name();
            if let Some(node) = node.to_str() {
                if node.starts_with("hidraw") {
                    let uevent = std::fs::read_to_string(entry.path().join("uevent")).ok()?;
                    let uniq = uevent
                        .lines()
                        .find_map(|line| line.strip_prefix("HID_UNIQ="))?
                        .to_owned();
                    return Some((std::path::Path::new("/dev").join(node), uniq));
                }
            }
        }
    }
    None
}

/// The wired input report the driver — and now `hidraw` — sees.
const WIRED_INPUT_ID: u8 = 0x01;

/// Payload byte 53 is the jack; in a wired report the payload starts at 1.
const WIRED_JACK: usize = 1 + 53;

struct MicrophoneReceiver {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
}

impl MicrophoneReceiver {
    fn start(
        path: PathBuf,
        shared: Arc<ds5_audio::Shared>,
        metrics: Arc<Metrics>,
    ) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let socket = bind_runtime_socket(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        socket.set_read_timeout(Some(POLL_SLICE))?;

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("ds5-microphone-input".into())
            .spawn(move || {
                let mut frame = [0u8; ds5_protocol::MIC_OPUS_FRAME_LEN + 1];
                while !thread_stop.load(Ordering::Relaxed) {
                    match socket.recv(&mut frame) {
                        Ok(ds5_protocol::MIC_OPUS_FRAME_LEN) => {
                            metrics.record_mic_frame();
                            let opus = frame[..ds5_protocol::MIC_OPUS_FRAME_LEN]
                                .try_into()
                                .expect("fixed microphone frame length");
                            if shared.mic.push(opus) {
                                shared.waker.wake();
                            }
                        }
                        Ok(_) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::TimedOut
                                    | ErrorKind::Interrupted
                            ) => {}
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            stop,
            thread: Some(thread),
            path,
        })
    }
}

impl Drop for MicrophoneReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn bind_runtime_socket(path: &Path) -> std::io::Result<UnixDatagram> {
    match UnixDatagram::bind(path) {
        Ok(socket) => Ok(socket),
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            let active = UnixDatagram::unbound()
                .and_then(|probe| probe.connect(path))
                .is_ok();
            if active {
                return Err(error);
            }
            std::fs::remove_file(path)?;
            UnixDatagram::bind(path)
        }
        Err(error) => Err(error),
    }
}

/// Audio for a controller the system already drives.
pub struct AudioBridge {
    controller: HidRaw,
    audio: Option<Audio>,
    shared: Arc<ds5_audio::Shared>,
    metrics: Arc<Metrics>,
    _microphone: Option<MicrophoneReceiver>,
}

impl AudioBridge {
    pub fn start(metrics: Arc<Metrics>, options: Option<AudioOptions>) -> Result<Self> {
        let (path, uniq) = hooked_controller().ok_or(Error::NoController)?;
        let controller = HidRaw::open(&path)?;
        let shared = Arc::new(ds5_audio::Shared::new());
        // Bind whenever the audio bridge exists, even if the microphone starts
        // disabled. Runtime toggles can then enable it without rebuilding the
        // controller or losing the hook's first frames.
        let microphone = options.as_ref().and_then(|_| {
            let path = ds5_protocol::microphone_socket_path(&uniq)?.into();
            MicrophoneReceiver::start(path, Arc::clone(&shared), Arc::clone(&metrics)).ok()
        });
        let audio = match options {
            Some(options) => match controller.try_clone() {
                Ok(writer) => {
                    let audio = Audio::start(
                        writer,
                        Arc::clone(&shared),
                        Arc::clone(&metrics),
                        options.runtime_dir,
                    );
                    audio.set_speaker(options.speaker);
                    // A missing side channel must degrade to no microphone.
                    // Otherwise an unanswered request resets speaker and
                    // haptic playback on every retry.
                    audio.set_mic(options.mic && microphone.is_some());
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

        Ok(AudioBridge {
            controller,
            audio,
            shared,
            metrics,
            _microphone: microphone,
        })
    }

    pub fn audio(&self) -> Option<&Audio> {
        self.audio.as_ref()
    }

    /// Read the controller until told to stop.
    ///
    /// Deliberately does *not* translate or forward anything: the kernel
    /// already publishes this controller. Two fields are extracted and the
    /// rest is left alone, so this costs the input path nothing it did not
    /// already cost.
    pub fn run(&mut self, stop: &AtomicBool) {
        let mut buffer = [0u8; ds5_hidraw::MAX_REPORT];
        while !stop.load(Ordering::Relaxed) {
            let length = match self.controller.read_report_within(&mut buffer, POLL_SLICE) {
                Ok(Some(length)) => length,
                Ok(None) => continue,
                // The controller went away. A disconnect, not a crash.
                Err(_) => return,
            };
            let report = &buffer[..length];
            if report.first() == Some(&WIRED_INPUT_ID) && length > WIRED_JACK {
                self.shared
                    .jack
                    .store(report[WIRED_JACK], Ordering::Relaxed);
                self.metrics.record_report(0, 0);
            }
        }
    }

    /// Give the controller back. Dropping does the same; this only makes the
    /// moment explicit.
    pub fn stop(self) {
        drop(self);
    }
}

impl AudioBridge {
    /// How long to wait for the controller to start reporting, for a caller
    /// that wants to fail fast rather than sit on a dead link.
    pub const SETTLE: Duration = Duration::from_millis(500);
}
