/**
 * The wire protocol, mirrored from `crates/ds5-control/src/message.rs`.
 *
 * These types are the only description of the daemon either shell has. If a
 * field is not here no UI can show it, which is deliberate: there is one
 * definition and the Decky panel and the desktop app cannot drift apart,
 * because neither of them defines anything of its own.
 */

/** Must match `PROTOCOL_VERSION` in the daemon. */
export const PROTOCOL_VERSION = 1;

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
  /** Absent when the daemon was not asked to do audio at all. */
  audio?: AudioStatus;
}

/**
 * The audio story: `available` is about the machine, `speaker`/`mic` are the
 * user's choices, `reason` explains an unavailable machine.
 */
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
  available: boolean;
  reason?: string;
  speaker: boolean;
  mic: boolean;
}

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
