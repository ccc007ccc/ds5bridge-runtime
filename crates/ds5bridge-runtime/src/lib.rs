//! Publish one hooked Bluetooth DualSense through the native USB composite
//! backend.

#![forbid(unsafe_code)]

pub mod control;
pub mod native;
pub mod supervisor;

pub use ds5bridge_audio::{
    AudioOutputRoute, AudioTestMode, AudioTrim, MicrophoneSource, DEFAULT_AUDIO_BUFFER_LEN,
    DEFAULT_AUDIO_INTERVAL_US, FEEDBACK_INTENSITY_ADJUSTMENT_STEP, MAX_AUDIO_BUFFER_LEN,
    MAX_AUDIO_INTERVAL_US, MAX_FEEDBACK_INTENSITY_ADJUSTMENT, MAX_SPEAKER_HARDWARE_GAIN,
    MAX_TRIM_MILLIBELS, MIN_AUDIO_BUFFER_LEN, MIN_AUDIO_INTERVAL_US,
    MIN_FEEDBACK_INTENSITY_ADJUSTMENT, MIN_TRIM_MILLIBELS, TRIM_STEP_MILLIBELS,
};
pub use ds5bridge_core::usb::{HidPollMode, DEFAULT_HID_POLL_MODE, HID_POLL_MODE_CHOICES};
pub use supervisor::Supervisor;

pub const MIN_IDLE_DISCONNECT_MINUTES: u16 = 0;
pub const MAX_IDLE_DISCONNECT_MINUTES: u16 = 60;
pub const IDLE_DISCONNECT_STEP_MINUTES: u16 = 1;

use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no hooked Bluetooth DualSense is connected")]
    NoController,
    #[error("{0} hooked Bluetooth DualSense controllers are connected; controller selection is required")]
    MultipleControllers(usize),
    #[error("a bridge lifecycle transition is already in progress")]
    Busy,
    #[error(transparent)]
    Access(#[from] ds5bridge_linux_io::access::Error),
    #[error(transparent)]
    Native(#[from] native::session::Error),
    #[error("native bridge cleanup failed: {0}")]
    Cleanup(String),
}

impl Error {
    /// Whether retrying automatically could stack another native USB or claim
    /// object on top of an incompletely removed one.
    pub fn is_cleanup_failure(&self) -> bool {
        matches!(self, Self::Cleanup(_))
            || matches!(self, Self::Access(error) if error.is_cleanup_failure())
            || matches!(self, Self::Native(error) if error.is_cleanup_failure())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Bound every blocking HID or side-channel operation so shutdown cannot hang.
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

/// Inspect only hooked Bluetooth controllers. Physical USB devices and
/// unhooked Bluetooth nodes are deliberately outside the production backend.
pub fn probe_state() -> State {
    let controllers = native::discover_hooked();
    match controllers.as_slice() {
        [] => State::NoController,
        [controller] => State::Available {
            hidraw: controller.hidraw_path.clone(),
        },
        many => State::Blocked {
            reason: format!(
                "{} hooked Bluetooth DualSense controllers are connected; controller selection is required",
                many.len()
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probing_never_mistakes_a_physical_usb_controller_for_the_bridge_input() {
        if native::discover_hooked().is_empty() {
            assert_eq!(probe_state(), State::NoController);
        }
    }
}
