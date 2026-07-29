/**
 * The wire protocol, mirrored from `crates/ds5-control/src/message.rs`.
 *
 * These types are the only description of the daemon either shell has. If a
 * field is not here no UI can show it, which is deliberate: there is one
 * definition and the Decky panel and the desktop app cannot drift apart,
 * because neither of them defines anything of its own.
 */

/** Must match `PROTOCOL_VERSION` in the daemon. */
export const PROTOCOL_VERSION = 6;

export type BridgeState =
  | "no_controller"
  | "available"
  | "bridged"
  | "blocked";

export interface Status {
  state: BridgeState;
  hidraw?: string;
  real_mac?: string;
  virtual_mac?: string;
  /** Present for `blocked`: why this machine cannot be bridged. */
  reason?: string;
  uptime_ms?: number;
  input: InputStatus;
  controller: ControllerStatus;
  /** Native USB always exposes UAC alongside HID. */
  audio: AudioStatus;
}

export type HidPollMode = "250" | "500" | "realtime";

export interface InputStatus {
  poll_mode: HidPollMode;
  poll_mode_choices: HidPollMode[];
}

export const DEFAULT_INPUT_STATUS: InputStatus = {
  poll_mode: "realtime",
  poll_mode_choices: ["250", "500", "realtime"],
};

export interface ControllerStatus {
  /** Zero preserves the latest value requested by the game. */
  trigger_feedback_reduction: number;
  trigger_feedback_reduction_max: number;
  /** Zero disables idle disconnection. */
  idle_disconnect_minutes: number;
  idle_disconnect_min_minutes: number;
  idle_disconnect_max_minutes: number;
  idle_disconnect_step_minutes: number;
}

export const DEFAULT_CONTROLLER_STATUS: ControllerStatus = {
  trigger_feedback_reduction: 0,
  trigger_feedback_reduction_max: 10,
  idle_disconnect_minutes: 0,
  idle_disconnect_min_minutes: 0,
  idle_disconnect_max_minutes: 60,
  idle_disconnect_step_minutes: 1,
};

/** Runtime choices for the mandatory native USB audio path. */
export interface AudioStatus {
  /**
   * How much the controller is asked to buffer, 16..255.
   *
   * The one audio setting with no correct value: depth trades a dropout the
   * player hears against a delay the player feels, so it is tuned by ear and
   * applied without restarting the bridge — a restart interrupts the very
   * thing being judged.
   */
  buffer_len: number;
  buffer_len_min: number;
  buffer_len_max: number;
  output_route: AudioOutputRoute;
  output_route_choices: AudioOutputRoute[];
  haptics: boolean;
  haptics_gain_percent: number;
  haptics_gain_min_percent: number;
  haptics_gain_max_percent: number;
  haptics_gain_step_percent: number;
  mic: boolean;
  microphone_source: MicrophoneSource;
  microphone_source_choices: MicrophoneSource[];
  /** Zero lets the game's latest value pass through unchanged. */
  speaker_hardware_gain: number;
  speaker_hardware_gain_max: number;
  interval_us: number;
  interval_us_min: number;
  interval_us_max: number;
  /** Optional DS5Bridge calibration; zero mB is exact 0 dB / 1.0x. */
  trim: AudioTrimStatus;
}

export type AudioOutputRoute = "auto" | "builtin" | "headset" | "off";
export type MicrophoneSource = "auto" | "builtin" | "headset" | "off";

/** 1 millibel (mB) is 0.01 dB. */
export interface AudioTrimStatus {
  speaker_left_mb: number;
  speaker_right_mb: number;
  haptics_left_mb: number;
  haptics_right_mb: number;
  microphone_mb: number;
  min_mb: number;
  max_mb: number;
  step_mb: number;
}

/** Placeholder until the daemon's first status arrives. */
export const DEFAULT_AUDIO_STATUS: AudioStatus = {
  buffer_len: 96,
  buffer_len_min: 16,
  buffer_len_max: 255,
  interval_us: 21_333,
  interval_us_min: 15_000,
  interval_us_max: 30_000,
  output_route: "auto",
  output_route_choices: ["auto", "builtin", "headset", "off"],
  haptics: true,
  haptics_gain_percent: 100,
  haptics_gain_min_percent: 100,
  haptics_gain_max_percent: 200,
  haptics_gain_step_percent: 5,
  mic: false,
  microphone_source: "auto",
  microphone_source_choices: ["auto", "builtin", "headset", "off"],
  speaker_hardware_gain: 0,
  speaker_hardware_gain_max: 7,
  trim: {
    speaker_left_mb: 0,
    speaker_right_mb: 0,
    haptics_left_mb: 0,
    haptics_right_mb: 0,
    microphone_mb: 0,
    min_mb: -2_400,
    max_mb: 1_200,
    step_mb: 50,
  },
};

export type AudioTrimChannel =
  | "speaker_left_mb"
  | "speaker_right_mb"
  | "haptics_left_mb"
  | "haptics_right_mb"
  | "microphone_mb";

export type AudioTrimUpdate = Partial<Record<AudioTrimChannel, number>> & {
  reset?: boolean;
};

export type LinkQuality = "good" | "fair" | "poor" | "unknown";

export interface Telemetry {
  rate_hz: number;
  link: LinkQuality;
  stalls_per_second: number;
  /** Bucket upper bounds, so they are read as "at most", never interpolated. */
  gap_p50_ns: number | null;
  gap_p99_ns: number | null;
  gap_max_ns: number;
  bridge_p50_ns: number | null;
  bridge_p99_ns: number | null;
  bridge_max_ns: number;
  reports: number;
  mic_frames: number;
  output_reports: number;
  errors: number;
  interval_edges_ns: number[];
  /** One longer than the edges: the last bucket is everything above them. */
  interval_counts: number[];
  speaker_frames: number;
  mic_decoded: number;
  audio_errors: number;
  /** Peak of the last decoded microphone frame, 0..=1. */
  mic_level: number;
}

export interface ApiError {
  /** `no_controller` | `blocked` | `bad_request` | `unknown_method` | `internal` */
  code: string;
  message: string;
}

export interface Response {
  version: number;
  id: number;
  result?: unknown;
  error?: ApiError;
}

export interface DaemonEvent {
  version: number;
  event: "status" | "telemetry";
  data: unknown;
}

/** A response carries an id; an event never does. That is how they are told apart. */
export function isEvent(message: Response | DaemonEvent): message is DaemonEvent {
  return (message as DaemonEvent).event !== undefined;
}

/**
 * How the daemon looks to the UI, including states the daemon itself cannot
 * report because they are about not being able to reach it.
 */
export type Connection =
  | { kind: "connecting" }
  | { kind: "connected" }
  /** The daemon is not running, or its socket is not reachable. */
  | { kind: "unreachable"; message: string }
  /**
   * Reachable but speaking a version this build does not understand. Kept
   * distinct from `unreachable` because the fix is different: one is "start the
   * daemon", the other is "update one of the two halves".
   */
  | { kind: "incompatible"; theirs: number; ours: number };
