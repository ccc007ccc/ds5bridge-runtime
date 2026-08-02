//! Persistent runtime feature settings at a downstream-provided path.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use crate::{AudioOutputRoute, AudioTrim, HidPollMode, MicrophoneSource, Supervisor};
use serde::{Deserialize, Serialize};

const SETTINGS_VERSION: u32 = 2;
const LEGACY_SETTINGS_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PersistedSettings {
    #[serde(default = "legacy_settings_version")]
    pub version: u32,
    pub poll_mode: String,
    pub output_route: String,
    pub haptics: bool,
    pub microphone: bool,
    pub microphone_source: String,
    pub speaker_hardware_gain: u8,
    pub rumble_intensity_adjustment: i8,
    pub haptics_intensity_adjustment: i8,
    pub trigger_intensity_adjustment: i8,
    #[serde(skip_serializing_if = "Option::is_none")]
    haptics_gain_percent: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger_feedback_reduction: Option<u8>,
    pub idle_disconnect_minutes: u16,
    pub buffer_len: u8,
    pub interval_us: u32,
    pub trim: PersistedTrim,
}

const fn legacy_settings_version() -> u32 {
    LEGACY_SETTINGS_VERSION
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PersistedTrim {
    pub speaker_mb: i16,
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
            poll_mode: crate::DEFAULT_HID_POLL_MODE.as_str().into(),
            output_route: AudioOutputRoute::Auto.as_str().into(),
            haptics: true,
            microphone: true,
            microphone_source: MicrophoneSource::Auto.as_str().into(),
            speaker_hardware_gain: 0,
            rumble_intensity_adjustment: 0,
            haptics_intensity_adjustment: 0,
            trigger_intensity_adjustment: 0,
            haptics_gain_percent: None,
            trigger_feedback_reduction: None,
            idle_disconnect_minutes: 0,
            buffer_len: crate::DEFAULT_AUDIO_BUFFER_LEN,
            interval_us: crate::DEFAULT_AUDIO_INTERVAL_US,
            trim: PersistedTrim::default(),
        }
    }
}

impl From<AudioTrim> for PersistedTrim {
    fn from(value: AudioTrim) -> Self {
        Self {
            speaker_mb: value.speaker_mb,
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
            speaker_mb: value.speaker_mb,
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
            microphone: audio.mic,
            microphone_source: audio.microphone_source.as_str().into(),
            speaker_hardware_gain: audio.speaker_hardware_gain,
            rumble_intensity_adjustment: audio.rumble_intensity_adjustment,
            haptics_intensity_adjustment: audio.haptics_intensity_adjustment,
            trigger_intensity_adjustment: audio.trigger_intensity_adjustment,
            haptics_gain_percent: None,
            trigger_feedback_reduction: None,
            idle_disconnect_minutes: supervisor.idle_disconnect_minutes(),
            buffer_len: audio.buffer_len,
            interval_us: audio.interval_us,
            trim: audio.trim.into(),
        }
    }

    pub fn apply(&self, supervisor: &Supervisor) -> Result<(), String> {
        if ![LEGACY_SETTINGS_VERSION, SETTINGS_VERSION].contains(&self.version) {
            return Err(format!(
                "settings version {} is not supported (expected {LEGACY_SETTINGS_VERSION} or {SETTINGS_VERSION})",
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
            self.trim.speaker_mb,
            self.trim.speaker_left_mb,
            self.trim.speaker_right_mb,
            self.trim.haptics_left_mb,
            self.trim.haptics_right_mb,
            self.trim.microphone_mb,
        ];

        let (rumble_adjustment, haptics_adjustment, trigger_adjustment) =
            self.feedback_adjustments()?;

        if !(crate::MIN_AUDIO_BUFFER_LEN..=crate::MAX_AUDIO_BUFFER_LEN).contains(&self.buffer_len)
            || !(crate::MIN_AUDIO_INTERVAL_US..=crate::MAX_AUDIO_INTERVAL_US)
                .contains(&self.interval_us)
            || self.speaker_hardware_gain > crate::MAX_SPEAKER_HARDWARE_GAIN
            || self.idle_disconnect_minutes > crate::MAX_IDLE_DISCONNECT_MINUTES
            || trim_values.iter().any(|value| {
                !(crate::MIN_TRIM_MILLIBELS..=crate::MAX_TRIM_MILLIBELS).contains(value)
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
        supervisor.set_controller_tuning(
            self.speaker_hardware_gain,
            rumble_adjustment,
            haptics_adjustment,
            trigger_adjustment,
        );
        supervisor.set_idle_disconnect_minutes(self.idle_disconnect_minutes);
        supervisor.set_audio_buffer(self.buffer_len);
        supervisor.set_audio_interval(self.interval_us);
        supervisor.set_audio_trim(self.trim.into());
        Ok(())
    }

    fn feedback_adjustments(&self) -> Result<(i8, i8, i8), String> {
        if self.version == LEGACY_SETTINGS_VERSION {
            let haptics_gain = self.haptics_gain_percent.unwrap_or(100);
            let trigger_reduction = self.trigger_feedback_reduction.unwrap_or(0);
            if !(100..=200).contains(&haptics_gain) || trigger_reduction > 10 {
                return Err("one or more legacy feedback settings are out of range".into());
            }
            return Ok((
                0,
                (haptics_gain - 100) as i8,
                -(trigger_reduction as i8 * 10),
            ));
        }
        if self.haptics_gain_percent.is_some() || self.trigger_feedback_reduction.is_some() {
            return Err("version 2 settings contain legacy feedback fields".into());
        }
        let range =
            crate::MIN_FEEDBACK_INTENSITY_ADJUSTMENT..=crate::MAX_FEEDBACK_INTENSITY_ADJUSTMENT;
        if !range.contains(&self.rumble_intensity_adjustment)
            || !range.contains(&self.haptics_intensity_adjustment)
            || !range.contains(&self.trigger_intensity_adjustment)
        {
            return Err("one or more feedback settings are out of range".into());
        }
        Ok((
            self.rumble_intensity_adjustment,
            self.haptics_intensity_adjustment,
            self.trigger_intensity_adjustment,
        ))
    }
}

/// Restore the settings shown on the Input page in one daemon request.
///
/// The speaker gain belongs to the Audio page, so it is deliberately preserved
/// while input polling, all three feedback adjustments and idle timeout return
/// to the documented defaults.
pub fn reset_input(supervisor: &Supervisor) -> crate::Result<()> {
    supervisor.set_hid_poll_mode(crate::DEFAULT_HID_POLL_MODE)?;
    let audio = supervisor.audio_state();
    supervisor.set_controller_tuning(audio.speaker_hardware_gain, 0, 0, 0);
    supervisor.set_idle_disconnect_minutes(0);
    Ok(())
}

/// Restore every Audio-page setting without changing controller-page tuning.
pub fn reset_audio(supervisor: &Supervisor) {
    let audio = supervisor.audio_state();
    supervisor.set_audio(
        Some(AudioOutputRoute::Auto),
        Some(true),
        Some(true),
        Some(MicrophoneSource::Auto),
    );
    supervisor.set_controller_tuning(
        0,
        audio.rumble_intensity_adjustment,
        audio.haptics_intensity_adjustment,
        audio.trigger_intensity_adjustment,
    );
    supervisor.set_audio_buffer(crate::DEFAULT_AUDIO_BUFFER_LEN);
    supervisor.set_audio_interval(crate::DEFAULT_AUDIO_INTERVAL_US);
    supervisor.set_audio_trim(AudioTrim::UNITY);
    supervisor.set_audio_test_mode(crate::AudioTestMode::Off);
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
        let supervisor = Supervisor::new(Arc::new(ds5bridge_core::telemetry::Metrics::new()));
        supervisor.set_audio(
            Some(AudioOutputRoute::Headset),
            Some(false),
            Some(true),
            Some(MicrophoneSource::BuiltIn),
        );
        supervisor.set_controller_tuning(6, 35, 20, -40);
        supervisor.set_idle_disconnect_minutes(17);
        supervisor.set_audio_buffer(123);
        supervisor.set_audio_interval(20_500);
        supervisor.set_audio_trim(AudioTrim {
            speaker_mb: -450,
            microphone_mb: 300,
            ..AudioTrim::UNITY
        });

        let captured = PersistedSettings::capture(&supervisor);
        let restored = Supervisor::new(Arc::new(ds5bridge_core::telemetry::Metrics::new()));
        captured.apply(&restored).unwrap();
        assert_eq!(PersistedSettings::capture(&restored), captured);
    }

    #[test]
    fn malformed_enum_is_rejected_before_any_setting_is_applied() {
        let supervisor = Supervisor::new(Arc::new(ds5bridge_core::telemetry::Metrics::new()));
        let settings = PersistedSettings {
            output_route: "somewhere".into(),
            microphone: true,
            ..PersistedSettings::default()
        };
        assert!(settings.apply(&supervisor).is_err());
        assert!(supervisor.audio_state().mic);
    }

    #[test]
    fn out_of_range_trim_is_rejected_before_any_setting_is_applied() {
        let supervisor = Supervisor::new(Arc::new(ds5bridge_core::telemetry::Metrics::new()));
        let settings = PersistedSettings {
            microphone: true,
            trim: PersistedTrim {
                speaker_left_mb: crate::MAX_TRIM_MILLIBELS + 1,
                ..PersistedTrim::default()
            },
            ..PersistedSettings::default()
        };
        assert!(settings.apply(&supervisor).is_err());
        assert!(supervisor.audio_state().mic);
    }

    #[test]
    fn input_reset_is_scoped_and_preserves_audio_only_settings() {
        let supervisor = Supervisor::new(Arc::new(ds5bridge_core::telemetry::Metrics::new()));
        supervisor
            .set_hid_poll_mode(crate::HidPollMode::Fixed500)
            .unwrap();
        supervisor.set_controller_tuning(6, 35, 20, -40);
        supervisor.set_idle_disconnect_minutes(17);

        reset_input(&supervisor).unwrap();

        assert_eq!(supervisor.hid_poll_mode(), crate::DEFAULT_HID_POLL_MODE);
        assert_eq!(supervisor.audio_state().speaker_hardware_gain, 6);
        assert_eq!(supervisor.audio_state().rumble_intensity_adjustment, 0);
        assert_eq!(supervisor.audio_state().haptics_intensity_adjustment, 0);
        assert_eq!(supervisor.audio_state().trigger_intensity_adjustment, 0);
        assert_eq!(supervisor.idle_disconnect_minutes(), 0);
    }

    #[test]
    fn audio_reset_is_scoped_and_restores_every_audio_default() {
        let supervisor = Supervisor::new(Arc::new(ds5bridge_core::telemetry::Metrics::new()));
        let changed = PersistedSettings {
            output_route: "headset".into(),
            haptics: false,
            microphone: false,
            microphone_source: "builtin".into(),
            speaker_hardware_gain: 6,
            rumble_intensity_adjustment: 45,
            haptics_intensity_adjustment: 20,
            trigger_intensity_adjustment: -40,
            buffer_len: 123,
            interval_us: 20_500,
            trim: PersistedTrim {
                speaker_mb: -600,
                speaker_left_mb: 300,
                microphone_mb: -600,
                ..PersistedTrim::default()
            },
            ..PersistedSettings::default()
        };
        changed.apply(&supervisor).unwrap();

        reset_audio(&supervisor);

        let restored = PersistedSettings::capture(&supervisor);
        let defaults = PersistedSettings::default();
        assert_eq!(restored.output_route, defaults.output_route);
        assert_eq!(restored.haptics, defaults.haptics);
        assert_eq!(restored.microphone, defaults.microphone);
        assert_eq!(restored.microphone_source, defaults.microphone_source);
        assert_eq!(
            restored.speaker_hardware_gain,
            defaults.speaker_hardware_gain
        );
        assert_eq!(restored.buffer_len, defaults.buffer_len);
        assert_eq!(restored.interval_us, defaults.interval_us);
        assert_eq!(restored.trim, defaults.trim);
        assert_eq!(restored.rumble_intensity_adjustment, 45);
        assert_eq!(restored.haptics_intensity_adjustment, 20);
        assert_eq!(restored.trigger_intensity_adjustment, -40);
    }

    #[test]
    fn file_storage_is_private_atomic_and_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let settings = PersistedSettings {
            idle_disconnect_minutes: 11,
            rumble_intensity_adjustment: 45,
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

    #[test]
    fn version_one_feedback_settings_migrate_without_changing_their_effect() {
        let legacy: PersistedSettings = serde_json::from_str(
            r#"{
                "version": 1,
                "haptics_gain_percent": 145,
                "trigger_feedback_reduction": 4
            }"#,
        )
        .unwrap();
        let supervisor = Supervisor::new(Arc::new(ds5bridge_core::telemetry::Metrics::new()));

        legacy.apply(&supervisor).unwrap();

        let migrated = PersistedSettings::capture(&supervisor);
        assert_eq!(migrated.version, 2);
        assert_eq!(migrated.rumble_intensity_adjustment, 0);
        assert_eq!(migrated.haptics_intensity_adjustment, 45);
        assert_eq!(migrated.trigger_intensity_adjustment, -40);
        let encoded = serde_json::to_value(migrated).unwrap();
        assert!(encoded.get("haptics_gain_percent").is_none());
        assert!(encoded.get("trigger_feedback_reduction").is_none());
    }
}
