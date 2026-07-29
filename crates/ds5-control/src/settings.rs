//! Persistent daemon settings, independent of either front end.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use ds5_bridge::{AudioOutputRoute, AudioTrim, HidPollMode, MicrophoneSource, Supervisor};
use serde::{Deserialize, Serialize};

pub const SETTINGS_PATH: &str = "/var/lib/ds5bridge/settings.json";
const SETTINGS_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PersistedSettings {
    pub version: u32,
    pub poll_mode: String,
    pub output_route: String,
    pub haptics: bool,
    pub haptics_gain_percent: u16,
    pub microphone: bool,
    pub microphone_source: String,
    pub speaker_hardware_gain: u8,
    pub trigger_feedback_reduction: u8,
    pub idle_disconnect_minutes: u16,
    pub buffer_len: u8,
    pub interval_us: u32,
    pub trim: PersistedTrim,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PersistedTrim {
    pub speaker_left_mb: i16,
    pub speaker_right_mb: i16,
    pub haptics_left_mb: i16,
    pub haptics_right_mb: i16,
    pub microphone_mb: i16,
}

impl Default for PersistedSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            poll_mode: ds5_bridge::DEFAULT_HID_POLL_MODE.as_str().into(),
            output_route: AudioOutputRoute::Auto.as_str().into(),
            haptics: true,
            haptics_gain_percent: ds5_bridge::MIN_HAPTICS_GAIN_PERCENT,
            microphone: false,
            microphone_source: MicrophoneSource::Auto.as_str().into(),
            speaker_hardware_gain: 0,
            trigger_feedback_reduction: 0,
            idle_disconnect_minutes: 0,
            buffer_len: ds5_bridge::DEFAULT_AUDIO_BUFFER_LEN,
            interval_us: ds5_bridge::DEFAULT_AUDIO_INTERVAL_US,
            trim: PersistedTrim::default(),
        }
    }
}

impl From<AudioTrim> for PersistedTrim {
    fn from(value: AudioTrim) -> Self {
        Self {
            speaker_left_mb: value.speaker_left_mb,
            speaker_right_mb: value.speaker_right_mb,
            haptics_left_mb: value.haptics_left_mb,
            haptics_right_mb: value.haptics_right_mb,
            microphone_mb: value.microphone_mb,
        }
    }
}

impl From<PersistedTrim> for AudioTrim {
    fn from(value: PersistedTrim) -> Self {
        Self {
            speaker_left_mb: value.speaker_left_mb,
            speaker_right_mb: value.speaker_right_mb,
            haptics_left_mb: value.haptics_left_mb,
            haptics_right_mb: value.haptics_right_mb,
            microphone_mb: value.microphone_mb,
        }
    }
}

impl PersistedSettings {
    pub fn capture(supervisor: &Supervisor) -> Self {
        let audio = supervisor.audio_state();
        Self {
            version: SETTINGS_VERSION,
            poll_mode: supervisor.hid_poll_mode().as_str().into(),
            output_route: audio.output_route.as_str().into(),
            haptics: audio.haptics,
            haptics_gain_percent: audio.haptics_gain_percent,
            microphone: audio.mic,
            microphone_source: audio.microphone_source.as_str().into(),
            speaker_hardware_gain: audio.speaker_hardware_gain,
            trigger_feedback_reduction: audio.trigger_feedback_reduction,
            idle_disconnect_minutes: supervisor.idle_disconnect_minutes(),
            buffer_len: audio.buffer_len,
            interval_us: audio.interval_us,
            trim: audio.trim.into(),
        }
    }

    pub fn apply(&self, supervisor: &Supervisor) -> Result<(), String> {
        if self.version != SETTINGS_VERSION {
            return Err(format!(
                "settings version {} is not supported (expected {SETTINGS_VERSION})",
                self.version
            ));
        }
        let poll_mode = self
            .poll_mode
            .parse::<HidPollMode>()
            .map_err(|_| format!("invalid poll_mode {}", self.poll_mode))?;
        let output_route = self
            .output_route
            .parse::<AudioOutputRoute>()
            .map_err(|_| format!("invalid output_route {}", self.output_route))?;
        let microphone_source = self
            .microphone_source
            .parse::<MicrophoneSource>()
            .map_err(|_| format!("invalid microphone_source {}", self.microphone_source))?;
        let trim_values = [
            self.trim.speaker_left_mb,
            self.trim.speaker_right_mb,
            self.trim.haptics_left_mb,
            self.trim.haptics_right_mb,
            self.trim.microphone_mb,
        ];

        if !(ds5_bridge::MIN_AUDIO_BUFFER_LEN..=ds5_bridge::MAX_AUDIO_BUFFER_LEN)
            .contains(&self.buffer_len)
            || !(ds5_bridge::MIN_AUDIO_INTERVAL_US..=ds5_bridge::MAX_AUDIO_INTERVAL_US)
                .contains(&self.interval_us)
            || !(ds5_bridge::MIN_HAPTICS_GAIN_PERCENT..=ds5_bridge::MAX_HAPTICS_GAIN_PERCENT)
                .contains(&self.haptics_gain_percent)
            || self.speaker_hardware_gain > ds5_bridge::MAX_SPEAKER_HARDWARE_GAIN
            || self.trigger_feedback_reduction > ds5_bridge::MAX_TRIGGER_FEEDBACK_REDUCTION
            || self.idle_disconnect_minutes > ds5_bridge::MAX_IDLE_DISCONNECT_MINUTES
            || trim_values.iter().any(|value| {
                !(ds5_bridge::MIN_TRIM_MILLIBELS..=ds5_bridge::MAX_TRIM_MILLIBELS).contains(value)
            })
        {
            return Err("one or more persisted numeric settings are out of range".into());
        }

        supervisor
            .set_hid_poll_mode(poll_mode)
            .map_err(|error| error.to_string())?;
        supervisor.set_audio(
            Some(output_route),
            Some(self.haptics),
            Some(self.microphone),
            Some(microphone_source),
        );
        supervisor.set_haptics_gain(self.haptics_gain_percent);
        supervisor
            .set_controller_tuning(self.speaker_hardware_gain, self.trigger_feedback_reduction);
        supervisor.set_idle_disconnect_minutes(self.idle_disconnect_minutes);
        supervisor.set_audio_buffer(self.buffer_len);
        supervisor.set_audio_interval(self.interval_us);
        supervisor.set_audio_trim(self.trim.into());
        Ok(())
    }
}

pub fn load(path: &Path) -> Result<Option<PersistedSettings>, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("parse {}: {error}", path.display()))
}

pub fn save(path: &Path, settings: &PersistedSettings) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("settings path {} has no parent", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("create settings directory {}: {error}", parent.display()))?;

    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let bytes =
        serde_json::to_vec_pretty(settings).map_err(|error| format!("encode settings: {error}"))?;
    let write_result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| format!("open {}: {error}", temporary.display()))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("secure {}: {error}", temporary.display()))?;
        file.write_all(&bytes)
            .map_err(|error| format!("write {}: {error}", temporary.display()))?;
        file.write_all(b"\n")
            .map_err(|error| format!("finish {}: {error}", temporary.display()))?;
        file.sync_all()
            .map_err(|error| format!("sync {}: {error}", temporary.display()))?;
        fs::rename(&temporary, path).map_err(|error| {
            format!(
                "replace {} using {}: {error}",
                path.display(),
                temporary.display()
            )
        })?;
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync settings directory {}: {error}", parent.display()))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn settings_round_trip_every_user_control() {
        let supervisor = Supervisor::new(Arc::new(ds5_telemetry::Metrics::new()));
        supervisor.set_audio(
            Some(AudioOutputRoute::Headset),
            Some(false),
            Some(true),
            Some(MicrophoneSource::BuiltIn),
        );
        supervisor.set_haptics_gain(135);
        supervisor.set_controller_tuning(6, 4);
        supervisor.set_idle_disconnect_minutes(17);
        supervisor.set_audio_buffer(123);
        supervisor.set_audio_interval(20_500);

        let captured = PersistedSettings::capture(&supervisor);
        let restored = Supervisor::new(Arc::new(ds5_telemetry::Metrics::new()));
        captured.apply(&restored).unwrap();
        assert_eq!(PersistedSettings::capture(&restored), captured);
    }

    #[test]
    fn malformed_enum_is_rejected_before_any_setting_is_applied() {
        let supervisor = Supervisor::new(Arc::new(ds5_telemetry::Metrics::new()));
        let settings = PersistedSettings {
            output_route: "somewhere".into(),
            microphone: true,
            ..PersistedSettings::default()
        };
        assert!(settings.apply(&supervisor).is_err());
        assert!(!supervisor.audio_state().mic);
    }

    #[test]
    fn out_of_range_trim_is_rejected_before_any_setting_is_applied() {
        let supervisor = Supervisor::new(Arc::new(ds5_telemetry::Metrics::new()));
        let settings = PersistedSettings {
            microphone: true,
            trim: PersistedTrim {
                speaker_left_mb: ds5_bridge::MAX_TRIM_MILLIBELS + 1,
                ..PersistedTrim::default()
            },
            ..PersistedSettings::default()
        };
        assert!(settings.apply(&supervisor).is_err());
        assert!(!supervisor.audio_state().mic);
    }

    #[test]
    fn file_storage_is_private_atomic_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let settings = PersistedSettings {
            idle_disconnect_minutes: 11,
            haptics_gain_percent: 145,
            ..PersistedSettings::default()
        };

        save(&path, &settings).unwrap();
        assert_eq!(load(&path).unwrap(), Some(settings));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
