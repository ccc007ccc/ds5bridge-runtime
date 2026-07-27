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
//! It reads the controller's `hidraw` for two things and writes it for one:
//!
//! * the jack byte, so the encoder follows a headset being plugged in;
//! * microphone frames, which the hook deliberately passes through in their
//!   Bluetooth form — the driver ignores them because it believes it is
//!   driving USB, and `hidraw` delivers them anyway;
//! * outgoing audio, which the hook stamps with a sequence number so there is
//!   still exactly one authority for that.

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

fn hooked_hidraw() -> Option<std::path::PathBuf> {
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
                    return Some(std::path::Path::new("/dev").join(node));
                }
            }
        }
    }
    None
}

/// The wired input report the driver — and now `hidraw` — sees.
const WIRED_INPUT_ID: u8 = 0x01;
/// A Bluetooth report that reached us untranslated, which by the hook's rules
/// means microphone audio.
const BT_INPUT_ID: u8 = 0x31;
const MIC_AUDIO_FLAG: u8 = 0x02;

/// Payload byte 53 is the jack; in a wired report the payload starts at 1.
const WIRED_JACK: usize = 1 + 53;

/// Audio for a controller the system already drives.
pub struct AudioBridge {
    controller: HidRaw,
    audio: Option<Audio>,
    shared: Arc<ds5_audio::Shared>,
    metrics: Arc<Metrics>,
}

impl AudioBridge {
    pub fn start(metrics: Arc<Metrics>, options: Option<AudioOptions>) -> Result<Self> {
        let path = hooked_hidraw().ok_or(Error::NoController)?;
        let controller = HidRaw::open(&path)?;
        let shared = Arc::new(ds5_audio::Shared::new());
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

        Ok(AudioBridge {
            controller,
            audio,
            shared,
            metrics,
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
            match report.first() {
                Some(&WIRED_INPUT_ID) if length > WIRED_JACK => {
                    self.shared
                        .jack
                        .store(report[WIRED_JACK], Ordering::Relaxed);
                    self.metrics.record_report(0, 0);
                }
                Some(&BT_INPUT_ID) if length > 1 && report[1] & MIC_AUDIO_FLAG != 0 => {
                    self.metrics.record_mic_frame();
                    if let Some(frame) = ds5_protocol::mic_frame(&report[2..]) {
                        if self.shared.mic.push(frame) {
                            self.shared.waker.wake();
                        }
                    }
                }
                _ => {}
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
