//! The wire protocol, as types.
//!
//! Everything a control client can observe is defined here. The runtime does
//! not know whether that client is a system panel, a CLI, or a test harness;
//! keeping the wire types in one place prevents each downstream from inventing
//! a subtly different status model.

use serde::{Deserialize, Serialize};

use crate::supervisor::AudioState;
use crate::{AudioTrim, State};
use ds5bridge_core::telemetry::{LinkQuality, Snapshot};

/// Bumped when a change would confuse an older front end.
///
/// The runtime and its clients may be updated independently, so a client must
/// be able to recognise a runtime it cannot talk to rather than rendering a
/// panel full of blanks.
///
/// 20: replaced ambiguous timed tone/rumble tests with an explicit looping
/// speaker/haptics/off audio-test mode and exposed that mode in status.
/// 19: added the signed master speaker trim used by ordinary user interfaces.
/// 18: dropped `Status.system`. The runtime no longer owns kernel-module
/// delivery or system integration, so the lifecycle block a downstream product
/// used to read here is gone; downstream now supervises that itself.
pub const PROTOCOL_VERSION: u32 = 20;

// Keep the public method names in one small table. The server uses the
// constants below for dispatch and downstream contract tests compare this
// table with `contracts/control-api.v1.json`.
pub const METHOD_STATUS: &str = "status";
pub const METHOD_SETTINGS_RESET: &str = "settings.reset";
pub const METHOD_INPUT_POLL: &str = "input.poll";
pub const METHOD_AUDIO_SET: &str = "audio.set";
pub const METHOD_CONTROLLER_TUNING: &str = "controller.tuning";
pub const METHOD_CONTROLLER_IDLE_DISCONNECT: &str = "controller.idle_disconnect";
pub const METHOD_AUDIO_BUFFER: &str = "audio.buffer";
pub const METHOD_AUDIO_PACE: &str = "audio.pace";
pub const METHOD_AUDIO_TRIM: &str = "audio.trim";
pub const METHOD_AUDIO_TEST: &str = "audio.test";
pub const METHOD_SUBSCRIBE: &str = "subscribe";
pub const METHOD_UNSUBSCRIBE: &str = "unsubscribe";
pub const METHOD_BRIDGE_START: &str = "bridge.start";
pub const METHOD_BRIDGE_STOP: &str = "bridge.stop";

pub const CONTROL_METHODS: [&str; 14] = [
    METHOD_STATUS,
    METHOD_SETTINGS_RESET,
    METHOD_INPUT_POLL,
    METHOD_AUDIO_SET,
    METHOD_CONTROLLER_TUNING,
    METHOD_CONTROLLER_IDLE_DISCONNECT,
    METHOD_AUDIO_BUFFER,
    METHOD_AUDIO_PACE,
    METHOD_AUDIO_TRIM,
    METHOD_AUDIO_TEST,
    METHOD_SUBSCRIBE,
    METHOD_UNSUBSCRIBE,
    METHOD_BRIDGE_START,
    METHOD_BRIDGE_STOP,
];

/// Fastest telemetry a client can subscribe to.
///
/// Not a performance limit — the snapshot is a handful of atomic loads — but a
/// statement that no front end can turn itself into load on the daemon. 60 Hz is
/// already faster than any display this runs on refreshes.
pub const MAX_SUBSCRIBE_HZ: u32 = 60;
pub const DEFAULT_SUBSCRIBE_HZ: u32 = 10;

#[derive(Debug, Clone, Deserialize)]
pub struct Request {
    /// Absent for a notification the client does not want answered.
    pub id: Option<u64>,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct Response {
    pub version: u32,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl Response {
    pub fn ok(id: u64, result: serde_json::Value) -> Self {
        Response {
            version: PROTOCOL_VERSION,
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn failed(id: u64, code: &str, message: impl Into<String>) -> Self {
        Response {
            version: PROTOCOL_VERSION,
            id,
            result: None,
            error: Some(ApiError {
                code: code.to_owned(),
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiError {
    /// Stable enough to branch on: `bad_request`, `unknown_method`,
    /// `no_controller`, `not_bridged`, `blocked`, `busy`, and `internal`.
    pub code: String,
    /// For a human. Never parsed.
    pub message: String,
}

/// A message the daemon sends unprompted.
///
/// Carries no `id`, which is how a client tells events from responses without
/// tracking any state.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub version: u32,
    pub event: &'static str,
    pub data: serde_json::Value,
}

impl Event {
    pub fn new(event: &'static str, data: serde_json::Value) -> Self {
        Event {
            version: PROTOCOL_VERSION,
            event,
            data,
        }
    }
}

/// What the bridge is doing and what, if anything, the user should do about it.
///
/// Changes rarely, so the UI renders its structure from this and only its
/// numbers from the telemetry stream.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    /// `no_controller` | `available` | `bridged` | `blocked`
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidraw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub real_mac: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_mac: Option<String>,
    /// Present for `blocked`: why this machine cannot be bridged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_ms: Option<u64>,
    pub input: InputStatus,
    pub controller: ControllerStatus,
    /// Native USB always exposes UAC alongside HID.
    pub audio: AudioStatus,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct InputStatus {
    pub poll_mode: &'static str,
    pub poll_mode_choices: [&'static str; 3],
}

impl InputStatus {
    pub fn from_mode(mode: crate::HidPollMode) -> Self {
        Self {
            poll_mode: mode.as_str(),
            poll_mode_choices: crate::HID_POLL_MODE_CHOICES.map(|mode| mode.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct ControllerStatus {
    /// Signed percent adjustments. Zero leaves game-owned feedback untouched.
    pub rumble_intensity_adjustment: i8,
    pub haptics_intensity_adjustment: i8,
    pub trigger_intensity_adjustment: i8,
    pub intensity_adjustment_min: i8,
    pub intensity_adjustment_max: i8,
    pub intensity_adjustment_step: i8,
    /// Zero disables automatic idle disconnection.
    pub idle_disconnect_minutes: u16,
    pub idle_disconnect_min_minutes: u16,
    pub idle_disconnect_max_minutes: u16,
    pub idle_disconnect_step_minutes: u16,
}

impl ControllerStatus {
    pub fn from_state(state: &AudioState, idle_disconnect_minutes: u16) -> Self {
        Self {
            rumble_intensity_adjustment: state.rumble_intensity_adjustment,
            haptics_intensity_adjustment: state.haptics_intensity_adjustment,
            trigger_intensity_adjustment: state.trigger_intensity_adjustment,
            intensity_adjustment_min: crate::MIN_FEEDBACK_INTENSITY_ADJUSTMENT,
            intensity_adjustment_max: crate::MAX_FEEDBACK_INTENSITY_ADJUSTMENT,
            intensity_adjustment_step: crate::FEEDBACK_INTENSITY_ADJUSTMENT_STEP,
            idle_disconnect_minutes,
            idle_disconnect_min_minutes: crate::MIN_IDLE_DISCONNECT_MINUTES,
            idle_disconnect_max_minutes: crate::MAX_IDLE_DISCONNECT_MINUTES,
            idle_disconnect_step_minutes: crate::IDLE_DISCONNECT_STEP_MINUTES,
        }
    }
}

/// Runtime choices for the mandatory native USB audio path.
#[derive(Debug, Clone, Serialize)]
pub struct AudioStatus {
    pub output_route: &'static str,
    pub output_route_choices: [&'static str; 4],
    pub haptics: bool,
    pub mic: bool,
    /// `off` | `speaker` | `haptics`; tests never persist across a session.
    pub test_mode: &'static str,
    pub microphone_source: &'static str,
    pub microphone_source_choices: [&'static str; 4],
    /// Zero leaves the latest game-owned value untouched.
    pub speaker_hardware_gain: u8,
    pub speaker_hardware_gain_max: u8,
    /// How much the controller is asked to buffer. Reported because it is the
    /// one audio setting the user is expected to tune by ear, and a front end
    /// cannot show a slider for a value it cannot read back.
    pub buffer_len: u8,
    pub buffer_len_min: u8,
    pub buffer_len_max: u8,
    /// Microseconds between audio reports. Exposed because the controller's
    /// true consumption rate has never been verified against hardware, so it
    /// is tuned by ear rather than asserted.
    pub interval_us: u32,
    pub interval_us_min: u32,
    pub interval_us_max: u32,
    /// Optional DS5Bridge calibration. These integer millibel values are not
    /// the native UAC volume controls; every zero is 0 dB / exact 1.0x.
    pub trim: AudioTrimStatus,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct AudioTrimStatus {
    pub speaker_mb: i16,
    pub speaker_left_mb: i16,
    pub speaker_right_mb: i16,
    pub haptics_left_mb: i16,
    pub haptics_right_mb: i16,
    pub microphone_mb: i16,
    pub min_mb: i16,
    pub max_mb: i16,
    pub step_mb: i16,
}

impl From<AudioTrim> for AudioTrimStatus {
    fn from(trim: AudioTrim) -> Self {
        Self {
            speaker_mb: trim.speaker_mb,
            speaker_left_mb: trim.speaker_left_mb,
            speaker_right_mb: trim.speaker_right_mb,
            haptics_left_mb: trim.haptics_left_mb,
            haptics_right_mb: trim.haptics_right_mb,
            microphone_mb: trim.microphone_mb,
            min_mb: crate::MIN_TRIM_MILLIBELS,
            max_mb: crate::MAX_TRIM_MILLIBELS,
            step_mb: crate::TRIM_STEP_MILLIBELS,
        }
    }
}

impl AudioStatus {
    pub fn from_state(state: &AudioState) -> Self {
        AudioStatus {
            output_route: state.output_route.as_str(),
            output_route_choices: ["auto", "builtin", "headset", "off"],
            haptics: state.haptics,
            mic: state.mic,
            test_mode: state.test_mode.as_str(),
            microphone_source: state.microphone_source.as_str(),
            microphone_source_choices: ["auto", "builtin", "headset", "off"],
            speaker_hardware_gain: state.speaker_hardware_gain,
            speaker_hardware_gain_max: crate::MAX_SPEAKER_HARDWARE_GAIN,
            buffer_len: state.buffer_len,
            buffer_len_min: crate::MIN_AUDIO_BUFFER_LEN,
            buffer_len_max: crate::MAX_AUDIO_BUFFER_LEN,
            interval_us: state.interval_us,
            interval_us_min: crate::MIN_AUDIO_INTERVAL_US,
            interval_us_max: crate::MAX_AUDIO_INTERVAL_US,
            trim: state.trim.into(),
        }
    }
}

impl Status {
    pub fn from_state(
        state: &State,
        uptime_ms: Option<u64>,
        input: InputStatus,
        controller: ControllerStatus,
        audio: AudioStatus,
    ) -> Self {
        let mut status = Status {
            state: "no_controller",
            hidraw: None,
            real_mac: None,
            virtual_mac: None,
            reason: None,
            uptime_ms,
            input,
            controller,
            audio,
        };
        match state {
            State::NoController => {}
            State::Available { hidraw } => {
                status.state = "available";
                status.hidraw = Some(hidraw.display().to_string());
            }
            State::Bridged {
                real_mac,
                virtual_mac,
            } => {
                status.state = "bridged";
                status.real_mac = Some(real_mac.clone());
                status.virtual_mac = Some(virtual_mac.clone());
            }
            State::Blocked { reason } => {
                status.state = "blocked";
                status.reason = Some(reason.clone());
            }
        }
        status
    }
}

/// The numbers, derived over the window between two snapshots.
///
/// Percentiles are bucket upper bounds, not interpolations, so a UI can print
/// them as "≤" without lying. The raw interval buckets ride along because they
/// are thirteen integers and they are the only way to see that this link
/// delivers in bursts; percentiles alone make a bimodal distribution look like
/// a broken one.
#[derive(Debug, Clone, Serialize)]
pub struct Telemetry {
    pub rate_hz: f64,
    /// `good` | `fair` | `poor` | `unknown`
    pub link: &'static str,
    pub stalls_per_second: f64,
    pub gap_p50_ns: Option<u64>,
    pub gap_p99_ns: Option<u64>,
    pub gap_max_ns: u64,
    pub bridge_p50_ns: Option<u64>,
    pub bridge_p99_ns: Option<u64>,
    pub bridge_max_ns: u64,
    pub reports: u64,
    pub mic_frames: u64,
    pub output_reports: u64,
    pub errors: u64,
    pub interval_edges_ns: &'static [u64],
    pub interval_counts: Vec<u64>,
    /// Windowed, like every other counter here.
    pub speaker_frames: u64,
    pub mic_decoded: u64,
    pub audio_errors: u64,
    /// Peak of the last decoded microphone frame, 0..=1. The proof-of-life
    /// meter: if this moves when the user speaks, the whole path works.
    pub mic_level: f64,
}

impl Telemetry {
    pub fn between(now: &Snapshot, earlier: &Snapshot) -> Self {
        let interval = now.interval.since(&earlier.interval);
        let latency = now.latency.since(&earlier.latency);
        Telemetry {
            rate_hz: now.rate_hz(earlier).unwrap_or(0.0),
            link: match now.link_quality(earlier) {
                LinkQuality::Good => "good",
                LinkQuality::Fair => "fair",
                LinkQuality::Poor => "poor",
                LinkQuality::Unknown => "unknown",
            },
            stalls_per_second: now.stall_rate(earlier).unwrap_or(0.0),
            gap_p50_ns: interval.quantile_ns(0.5),
            gap_p99_ns: interval.quantile_ns(0.99),
            gap_max_ns: now.interval.max_ns,
            bridge_p50_ns: latency.quantile_ns(0.5),
            bridge_p99_ns: latency.quantile_ns(0.99),
            bridge_max_ns: now.latency.max_ns,
            reports: now.reports,
            mic_frames: now.mic_frames,
            output_reports: now.output_reports,
            // Windowed like everything else in this struct. A lifetime total
            // here made one transient error at startup mark the link degraded
            // forever, because the UI's isDegraded() saw a count that could
            // only ever grow.
            errors: (now.malformed + now.write_errors + now.crc_failures)
                .saturating_sub(earlier.malformed + earlier.write_errors + earlier.crc_failures),
            interval_edges_ns: interval.edges,
            interval_counts: interval.counts.clone(),
            speaker_frames: now.speaker_frames.saturating_sub(earlier.speaker_frames),
            mic_decoded: now.mic_decoded.saturating_sub(earlier.mic_decoded),
            audio_errors: now.audio_errors.saturating_sub(earlier.audio_errors),
            mic_level: f64::from(now.mic_peak) / f64::from(i16::MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::AudioState;

    #[test]
    fn a_response_carries_either_a_result_or_an_error_never_both() {
        let ok = serde_json::to_string(&Response::ok(1, serde_json::json!({"a": 1}))).unwrap();
        assert!(ok.contains("\"result\""));
        assert!(!ok.contains("\"error\""), "absent, not null: {ok}");

        let bad = serde_json::to_string(&Response::failed(2, "blocked", "because")).unwrap();
        assert!(bad.contains("\"error\""));
        assert!(!bad.contains("\"result\""), "absent, not null: {bad}");
    }

    #[test]
    fn every_message_names_its_protocol_version() {
        // A front end packaged separately from the daemon has to be able to
        // notice it is talking to a version it does not understand.
        let response = serde_json::to_value(Response::ok(1, serde_json::Value::Null)).unwrap();
        assert_eq!(response["version"], PROTOCOL_VERSION);
        let event = serde_json::to_value(Event::new("telemetry", serde_json::Value::Null)).unwrap();
        assert_eq!(event["version"], PROTOCOL_VERSION);
    }

    #[test]
    fn an_event_has_no_id_and_a_response_always_does() {
        let event = serde_json::to_value(Event::new("status", serde_json::Value::Null)).unwrap();
        assert!(event.get("id").is_none(), "clients tell them apart by this");
        let response = serde_json::to_value(Response::ok(7, serde_json::Value::Null)).unwrap();
        assert_eq!(response["id"], 7);
    }

    #[test]
    fn status_omits_fields_that_do_not_apply() {
        let value = serde_json::to_value(Status::from_state(
            &State::NoController,
            None,
            InputStatus::from_mode(crate::DEFAULT_HID_POLL_MODE),
            ControllerStatus::from_state(&audio_state(), 0),
            AudioStatus::from_state(&audio_state()),
        ))
        .unwrap();
        assert_eq!(value["state"], "no_controller");
        assert!(value.get("real_mac").is_none());
        assert!(value.get("uptime_ms").is_none());
    }

    #[test]
    fn a_blocked_status_carries_the_reason_the_ui_must_show() {
        let state = State::Blocked {
            reason: "access is granted by membership of input".into(),
        };
        let value = serde_json::to_value(Status::from_state(
            &state,
            None,
            InputStatus::from_mode(crate::DEFAULT_HID_POLL_MODE),
            ControllerStatus::from_state(&audio_state(), 0),
            AudioStatus::from_state(&audio_state()),
        ))
        .unwrap();
        assert_eq!(value["state"], "blocked");
        assert!(value["reason"].as_str().unwrap().contains("input"));
    }

    #[test]
    fn audio_status_reflects_runtime_settings() {
        let state = AudioState {
            buffer_len: 96,
            interval_us: crate::DEFAULT_AUDIO_INTERVAL_US,
            output_route: crate::AudioOutputRoute::Headset,
            haptics: true,
            mic: true,
            test_mode: crate::AudioTestMode::Haptics,
            microphone_source: crate::MicrophoneSource::BuiltIn,
            speaker_hardware_gain: 4,
            rumble_intensity_adjustment: 25,
            haptics_intensity_adjustment: 15,
            trigger_intensity_adjustment: -30,
            trim: AudioTrim::UNITY,
        };
        let status = AudioStatus::from_state(&state);
        let controller = ControllerStatus::from_state(&state, 0);
        assert!(status.mic);
        assert_eq!(status.test_mode, "haptics");
        assert_eq!(status.output_route, "headset");
        assert_eq!(status.microphone_source, "builtin");
        assert_eq!(controller.rumble_intensity_adjustment, 25);
        assert_eq!(controller.haptics_intensity_adjustment, 15);
        assert_eq!(controller.trigger_intensity_adjustment, -30);
        assert_eq!(status.trim.speaker_mb, 0);
        assert_eq!(status.trim.speaker_left_mb, 0);
        assert_eq!(status.trim.min_mb, crate::MIN_TRIM_MILLIBELS);
        assert_eq!(status.trim.max_mb, crate::MAX_TRIM_MILLIBELS);
    }

    fn audio_state() -> AudioState {
        AudioState {
            buffer_len: crate::DEFAULT_AUDIO_BUFFER_LEN,
            interval_us: crate::DEFAULT_AUDIO_INTERVAL_US,
            output_route: crate::AudioOutputRoute::Auto,
            haptics: true,
            mic: true,
            test_mode: crate::AudioTestMode::Off,
            microphone_source: crate::MicrophoneSource::Auto,
            speaker_hardware_gain: 0,
            rumble_intensity_adjustment: 0,
            haptics_intensity_adjustment: 0,
            trigger_intensity_adjustment: 0,
            trim: AudioTrim::UNITY,
        }
    }

    #[test]
    fn a_request_without_an_id_is_still_a_request() {
        let request: Request =
            serde_json::from_str(r#"{"method":"bridge.stop"}"#).expect("should parse");
        assert_eq!(request.id, None);
        assert_eq!(request.method, "bridge.stop");
        assert!(request.params.is_null());
    }

    #[test]
    fn telemetry_reports_the_buckets_a_ui_needs_to_draw_a_distribution() {
        let metrics = ds5bridge_core::telemetry::Metrics::new();
        let first = metrics.snapshot(0);
        let mut at = 0u64;
        for index in 0..1000u64 {
            // The measured shape: a pair, then a gap.
            at += if index % 2 == 0 { 76_000 } else { 3_000_000 };
            metrics.record_report(at, 12_000);
        }
        let telemetry = Telemetry::between(&metrics.snapshot(at), &first);

        assert_eq!(
            telemetry.interval_counts.len(),
            telemetry.interval_edges_ns.len() + 1,
            "one bucket past the last edge, or the tail would be dropped"
        );
        assert_eq!(
            telemetry.interval_counts.iter().sum::<u64>(),
            999,
            "every interval between 1000 reports is accounted for"
        );
        assert!(telemetry.rate_hz > 0.0);
    }
}
