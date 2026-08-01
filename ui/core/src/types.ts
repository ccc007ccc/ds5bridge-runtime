/**
 * The wire protocol, mirrored from `crates/ds5-control/src/message.rs`.
 *
 * These types are the only description of the daemon either shell has. If a
 * field is not here no UI can show it, which is deliberate: there is one
 * definition and the Decky panel and the desktop app cannot drift apart,
 * because neither of them defines anything of its own.
 */

/** Must match `PROTOCOL_VERSION` in the daemon. */
export const PROTOCOL_VERSION = 17;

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
  /** Available even when the controller runtime or kernel bundle is absent. */
  system: LifecycleStatus;
}

export type LoadPolicy = "startup" | "controller" | "manual";
export type ModuleUpdateSource = "local" | "network";
export type SettingsScope = "input" | "audio" | "system";
export type LifecycleState =
  | "probe_failed"
  | "module_missing"
  | "module_partial"
  | "module_incompatible"
  | "module_unowned"
  | "module_loaded"
  | "security_blocked";
export type RuntimeBundleState =
  | "missing"
  | "partial"
  | "incompatible"
  | "loaded_compatible";

export interface LifecycleStatus {
  revision: number;
  module_phase: ModulePhase;
  state: LifecycleState;
  service_version: string;
  platform?: HostPlatform;
  platform_error?: string;
  load_policy: LoadPolicy;
  load_policy_choices: LoadPolicy[];
  applies_when_idle: boolean;
  developer_mode: boolean;
  minimum_implementation_stage: number;
  bundle: RuntimeBundleStatus;
  managed_state_present: boolean;
  candidates: CandidateStatuses;
  release: ReleaseStatus;
  job: LifecycleJobStatus;
  release_trust_configured: boolean;
  settings_error?: string;
  actions: LifecycleActions;
}

export type ModulePhase =
  | "absent"
  | "data_present"
  | "prepared"
  | "loaded"
  | "recovery_required"
  | "unavailable";

export type CandidateState = "missing" | "ready" | "stale" | "invalid";
export type ArtifactOrigin = "signed_release" | "explicit_local_build";

export interface CandidateStatuses {
  selected: CandidateStatus;
  last_known_good: CandidateStatus;
}

export interface CandidateStatus {
  state: CandidateState;
  manifest_sha256?: string;
  origin?: ArtifactOrigin;
  reason?: "platform_unavailable" | "candidate_target_stale" | "candidate_state_invalid" | "candidate_cache_invalid";
  detail?: string;
}

export type ReleaseState =
  | "unconfigured"
  | "not_refreshed"
  | "exact"
  | "no_exact"
  | "revoked"
  | "failed";

export interface ReleaseStatus {
  state: ReleaseState;
  generated_at?: number;
  index_sha256?: string;
  release_tag?: string;
  manifest_sha256?: string;
  reason?: string;
  detail?: string;
}

export type LifecycleJobState = "idle" | "running" | "succeeded" | "failed";
export type LifecycleJobKind =
  | "refresh_releases"
  | "install_prebuilt"
  | "build_local"
  | "update_prebuilt"
  | "update_local"
  | "load_selected"
  | "load_last_known_good"
  | "unload"
  | "remove";

export type LifecycleJobStage =
  | "probing_platform"
  | "fetching_release_index"
  | "validating_release_index"
  | "validating_snapshot"
  | "fetching_manifest"
  | "checking_cache"
  | "downloading_modules"
  | "publishing_cache"
  | "selecting_candidate"
  | "fetching_build_plan"
  | "selecting_build_target"
  | "cleaning_build_residue"
  | "checking_build_space"
  | "creating_build_workspace"
  | "downloading_source"
  | "downloading_builder"
  | "verifying_source"
  | "preparing_container"
  | "loading_builder"
  | "downloading_headers"
  | "compiling_first"
  | "compiling_second"
  | "cleaning_container"
  | "comparing_builds"
  | "cleaning_workspace"
  | "validating_candidate"
  | "recording_attempt"
  | "loading_dependencies"
  | "loading_modules"
  | "qualifying_runtime"
  | "recording_loaded"
  | "stopping_bridge"
  | "unloading_modules"
  | "recording_stopped"
  | "validating_kernel_state"
  | "validating_kernel_cache"
  | "validating_kernel_residue"
  | "removing_build_storage"
  | "removing_kernel_files"
  | "finalizing_cleanup";

export interface LifecycleJobStatus {
  id: number;
  state: LifecycleJobState;
  kind?: LifecycleJobKind;
  stage?: LifecycleJobStage;
  completed_steps: number;
  total_steps: number;
  started_at_ms?: number;
  updated_at_ms?: number;
  history: LifecycleJobStage[];
  manifest_sha256?: string;
  reason?: string;
  detail?: string;
}

export interface LifecycleJobReceipt {
  job_id: number;
  accepted: boolean;
  snapshot_revision: number;
}

export interface HostPlatform {
  target: { architecture: string; kernel_release: string };
  boot_id: string;
  distribution: {
    id: string;
    name: string;
    version_id?: string;
    build_id?: string;
    variant_id?: string;
    id_like: string[];
  };
  provider: "steam_os" | "arch" | "debian" | "fedora" | "generic";
  init_system: "systemd" | "open_rc" | "unknown";
  security: {
    secure_boot: "enabled" | "disabled" | "unsupported" | "unknown";
    lockdown: "none" | "integrity" | "confidentiality" | "unsupported" | "unknown";
    module_signature_enforced: "yes" | "no" | "unknown";
    unsigned_module_policy: "allowed" | "blocked" | "unknown";
  };
  build: {
    container_engine?: "podman" | "docker";
    headers:
      | {
          kind: "provider_archive";
          package: string;
          version: string;
          repository_suffix: string;
        }
      | { kind: "installed"; path: string }
      | { kind: "missing" };
    readiness:
      | "candidate_inputs_present"
      | "missing_container"
      | "missing_headers"
      | "missing_executor_tools"
      | "unsupported_architecture";
  };
}

export interface RuntimeBundleStatus {
  state: RuntimeBundleState;
  modules: RuntimeModuleStatus[];
  udc_present: boolean;
  uac_state_present: boolean;
  uac_device_present: boolean;
  ownership: RuntimeOwnershipStatus;
}

export type RuntimeOwnershipState = "missing" | "owned" | "unowned" | "stale" | "invalid";

export interface RuntimeOwnershipStatus {
  state: RuntimeOwnershipState;
  current_boot_recorded: boolean;
  manifest_sha256?: string;
  reason?:
    | "platform_unavailable"
    | "ownership_not_recorded"
    | "ownership_stale"
    | "ownership_state_invalid"
    | "ownership_cache_invalid"
    | "owned_runtime_mismatch";
  detail?: string;
}

export interface RuntimeModuleStatus {
  name: string;
  loaded: boolean;
  expected_abis: number[];
  actual_abi?: number;
  version?: string;
  compatible: boolean;
  reason?:
    | "not_loaded"
    | "abi_unavailable"
    | "abi_mismatch"
    | "version_unavailable"
    | "version_mismatch";
}

export interface ActionCapability {
  available: boolean;
  reason?: string;
}

export interface LifecycleActions {
  set_load_policy: ActionCapability;
  set_developer_mode: ActionCapability;
  refresh_platform: ActionCapability;
  refresh_releases: ActionCapability;
  install_prebuilt: ActionCapability;
  build_local: ActionCapability;
  update_prebuilt: ActionCapability;
  update_local: ActionCapability;
  load: ActionCapability;
  unload: ActionCapability;
  remove: ActionCapability;
}

const UNAVAILABLE_ACTION: ActionCapability = {
  available: false,
  reason: "status_not_probed",
};

export const DEFAULT_SYSTEM_STATUS: LifecycleStatus = {
  revision: 0,
  module_phase: "unavailable",
  state: "probe_failed",
  service_version: "",
  load_policy: "startup",
  load_policy_choices: ["startup", "controller", "manual"],
  applies_when_idle: false,
  developer_mode: false,
  minimum_implementation_stage: 8,
  bundle: {
    state: "missing",
    modules: [],
    udc_present: false,
    uac_state_present: false,
    uac_device_present: false,
    ownership: { state: "missing", current_boot_recorded: false },
  },
  managed_state_present: false,
  candidates: {
    selected: { state: "missing" },
    last_known_good: { state: "missing" },
  },
  release: { state: "unconfigured", reason: "release_key_not_configured" },
  job: {
    id: 0,
    state: "idle",
    completed_steps: 0,
    total_steps: 0,
    history: [],
  },
  release_trust_configured: false,
  actions: {
    set_load_policy: UNAVAILABLE_ACTION,
    set_developer_mode: UNAVAILABLE_ACTION,
    refresh_platform: UNAVAILABLE_ACTION,
    refresh_releases: UNAVAILABLE_ACTION,
    install_prebuilt: UNAVAILABLE_ACTION,
    build_local: UNAVAILABLE_ACTION,
    update_prebuilt: UNAVAILABLE_ACTION,
    update_local: UNAVAILABLE_ACTION,
    load: UNAVAILABLE_ACTION,
    unload: UNAVAILABLE_ACTION,
    remove: UNAVAILABLE_ACTION,
  },
};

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
  /** Signed percent adjustments; zero preserves the game's feedback. */
  rumble_intensity_adjustment: number;
  haptics_intensity_adjustment: number;
  trigger_intensity_adjustment: number;
  intensity_adjustment_min: number;
  intensity_adjustment_max: number;
  intensity_adjustment_step: number;
  /** Zero disables idle disconnection. */
  idle_disconnect_minutes: number;
  idle_disconnect_min_minutes: number;
  idle_disconnect_max_minutes: number;
  idle_disconnect_step_minutes: number;
}

export const DEFAULT_CONTROLLER_STATUS: ControllerStatus = {
  rumble_intensity_adjustment: 0,
  haptics_intensity_adjustment: 0,
  trigger_intensity_adjustment: 0,
  intensity_adjustment_min: -100,
  intensity_adjustment_max: 100,
  intensity_adjustment_step: 5,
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
