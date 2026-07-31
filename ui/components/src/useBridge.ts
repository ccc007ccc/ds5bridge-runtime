/**
 * The wiring both shells share: connect, subscribe, smooth, expose.
 *
 * This exists so that neither shell contains logic. A shell decides where
 * components sit and supplies a transport; everything about *what* is shown is
 * decided here or in the components, which is what keeps the Decky panel and
 * the desktop app from drifting apart.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  BridgeClient,
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  DEFAULT_SYSTEM_STATUS,
  Smoothed,
  type Connection,
  type Status,
  type Telemetry,
  type TransportFactory,
  type AudioTrimChannel,
  type AudioOutputRoute,
  type HidPollMode,
  type LoadPolicy,
  type LifecycleJobKind,
  type LifecycleJobReceipt,
  type ModuleUpdateSource,
  type MicrophoneSource,
  type SettingsScope,
} from "@ds5bridge/core";

export type CommandResult<T> =
  | { ok: true; value: T }
  | { ok: false; error: string };

export interface Bridge {
  status: Status;
  telemetry: Telemetry | null;
  connection: Connection;
  /** Smoothed for display; `telemetry.rate_hz` stays raw for diagnostics. */
  rateHz: number;
  /** True while a start or stop is in flight, so the switch can be held. */
  busy: boolean;
  /** The last command that failed, cleared by the next one. */
  lastError: string | null;
  /** A lifecycle request being submitted before its daemon job is visible. */
  lifecycleSubmitting: LifecycleJobKind | null;
  /** Bypass reconnect backoff after an explicit daemon install or recovery. */
  reconnect: () => void;
  toggle: (on: boolean) => void;
  /** Refresh only host kernel, Podman and headers facts; never uses the network. */
  refreshPlatform: () => Promise<CommandResult<Status>>;
  refreshSystem: () => Promise<CommandResult<LifecycleJobReceipt>>;
  setLoadPolicy: (policy: LoadPolicy) => void;
  setDeveloperMode: (enabled: boolean) => Promise<CommandResult<Status>>;
  installKernel: () => Promise<CommandResult<LifecycleJobReceipt>>;
  buildKernel: () => Promise<CommandResult<LifecycleJobReceipt>>;
  updateKernel: (source: ModuleUpdateSource) => Promise<CommandResult<LifecycleJobReceipt>>;
  loadKernel: () => Promise<CommandResult<LifecycleJobReceipt>>;
  unloadKernel: () => Promise<CommandResult<LifecycleJobReceipt>>;
  removeKernel: () => Promise<CommandResult<LifecycleJobReceipt>>;
  resetSettings: (scope: SettingsScope) => void;
  setOutputRoute: (route: AudioOutputRoute) => void;
  setHaptics: (on: boolean) => void;
  setRumbleIntensityAdjustment: (adjustment: number) => void;
  setHapticsIntensityAdjustment: (adjustment: number) => void;
  setMic: (on: boolean) => void;
  setMicrophoneSource: (source: MicrophoneSource) => void;
  setSpeakerHardwareGain: (gain: number) => void;
  setTriggerIntensityAdjustment: (adjustment: number) => void;
  setIdleDisconnect: (minutes: number) => void;
  /** Host-visible virtual USB HID input delivery policy. */
  setPollMode: (mode: HidPollMode) => void;
  /** Controller-side buffer depth, applied without interrupting playback. */
  setBuffer: (len: number) => void;
  /** Bluetooth audio report cadence in microseconds. */
  setAudioInterval: (intervalUs: number) => void;
  /** Optional per-channel DS5Bridge calibration, expressed in millibels. */
  setTrim: (channel: AudioTrimChannel, millibels: number) => void;
  resetTrim: () => void;
  /** A tone and/or rumble generated inside the daemon. */
  selfTest: (what: { tone: boolean; rumble: boolean }) => void;
  /** True until a self-test would have finished, so the buttons can rest. */
  testing: boolean;
}

const UNKNOWN: Status = {
  state: "no_controller",
  input: DEFAULT_INPUT_STATUS,
  controller: DEFAULT_CONTROLLER_STATUS,
  audio: DEFAULT_AUDIO_STATUS,
  system: DEFAULT_SYSTEM_STATUS,
};

export function useBridge(
  connect: TransportFactory,
  options: { hz?: number } = {},
): Bridge {
  const [status, setStatus] = useState<Status>(UNKNOWN);
  const [telemetry, setTelemetry] = useState<Telemetry | null>(null);
  const [connection, setConnection] = useState<Connection>({ kind: "connecting" });
  const [rateHz, setRateHz] = useState(0);
  const [busy, setBusy] = useState(false);
  const [lastError, setLastError] = useState<string | null>(null);
  const [lifecycleSubmitting, setLifecycleSubmitting] =
    useState<LifecycleJobKind | null>(null);

  const smoothed = useMemo(() => new Smoothed(), []);
  const clientRef = useRef<BridgeClient | null>(null);
  const statusRef = useRef(status);
  const acceptedLifecycleRevision = useRef(0);
  statusRef.current = status;
  const acceptStatus = useCallback((next: Status) => {
    const current = statusRef.current;
    const accepted = next.system.revision < acceptedLifecycleRevision.current
      ? { ...next, system: current.system }
      : next;
    if (accepted.system === next.system) {
      acceptedLifecycleRevision.current = next.system.revision;
    }
    // Keep imperative readers current in the same turn as a response or push.
    // React may render later, while another response can already arrive.
    statusRef.current = accepted;
    setStatus(accepted);
  }, []);

  useEffect(() => {
    const client = new BridgeClient(
      connect,
      {
        onStatus: acceptStatus,
        onTelemetry: (value) => {
          setTelemetry(value);
          setRateHz(smoothed.push(value.rate_hz));
        },
        onConnection: (value) => {
          setConnection(value);
          // Numbers from a connection that has ended are stale, and leaving
          // them on screen makes a dead daemon look like a working one.
          if (value.kind !== "connected") {
            // Lifecycle revisions are monotonic only for one daemon process.
            // A userspace update restarts the daemon at a lower revision, so a
            // new connection generation must establish its own ordering base.
            acceptedLifecycleRevision.current = 0;
            setTelemetry(null);
            smoothed.reset();
            setRateHz(0);
          }
        },
      },
      options.hz === undefined ? {} : { hz: options.hz },
    );
    clientRef.current = client;
    void client.start();
    return () => {
      client.stop();
      clientRef.current = null;
    };
    // The transport factory and rate are fixed for a shell's lifetime;
    // rebuilding the client on every render would reconnect continuously.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const setAudio = useCallback((options: {
    output_route?: AudioOutputRoute;
    haptics?: boolean;
    mic?: boolean;
    microphone_source?: MicrophoneSource;
  }) => {
    const client = clientRef.current;
    if (!client) return;
    client.setAudio(options).then(acceptStatus, (error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
    });
  }, [acceptStatus]);
  const setOutputRoute = useCallback(
    (output_route: AudioOutputRoute) => setAudio({ output_route }),
    [setAudio],
  );
  const setHaptics = useCallback(
    (haptics: boolean) => setAudio({ haptics }),
    [setAudio],
  );
  const setMic = useCallback((on: boolean) => setAudio({ mic: on }), [setAudio]);
  const setMicrophoneSource = useCallback(
    (microphone_source: MicrophoneSource) => setAudio({ microphone_source }),
    [setAudio],
  );

  const updateAudioStatus = useCallback(
    (change: Partial<Status["audio"]>, request: Promise<Status>) => {
      setLastError(null);
      setStatus((current) => ({
        ...current,
        audio: { ...current.audio, ...change },
      }));
      request.then(acceptStatus, (error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      });
    },
    [acceptStatus],
  );

  const updateControllerStatus = useCallback(
    (change: Partial<Status["controller"]>, request: Promise<Status>) => {
      setLastError(null);
      setStatus((current) => ({
        ...current,
        controller: { ...current.controller, ...change },
      }));
      request.then(acceptStatus, (error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      });
    },
    [acceptStatus],
  );

  const setRumbleIntensityAdjustment = useCallback(
    (adjustment: number) => {
      const client = clientRef.current;
      if (!client) return;
      updateControllerStatus(
        { rumble_intensity_adjustment: adjustment },
        client.setControllerTuning({ rumble_intensity_adjustment: adjustment }),
      );
    },
    [updateControllerStatus],
  );

  const setHapticsIntensityAdjustment = useCallback(
    (adjustment: number) => {
      const client = clientRef.current;
      if (!client) return;
      updateControllerStatus(
        { haptics_intensity_adjustment: adjustment },
        client.setControllerTuning({ haptics_intensity_adjustment: adjustment }),
      );
    },
    [updateControllerStatus],
  );

  const setSpeakerHardwareGain = useCallback(
    (gain: number) => {
      const client = clientRef.current;
      if (!client) return;
      updateAudioStatus(
        { speaker_hardware_gain: gain },
        client.setControllerTuning({ speaker_hardware_gain: gain }),
      );
    },
    [updateAudioStatus],
  );

  const setTriggerIntensityAdjustment = useCallback(
    (adjustment: number) => {
      const client = clientRef.current;
      if (!client) return;
      updateControllerStatus(
        { trigger_intensity_adjustment: adjustment },
        client.setControllerTuning({ trigger_intensity_adjustment: adjustment }),
      );
    },
    [updateControllerStatus],
  );

  const setIdleDisconnect = useCallback(
    (minutes: number) => {
      const client = clientRef.current;
      if (!client) return;
      updateControllerStatus(
        { idle_disconnect_minutes: minutes },
        client.setIdleDisconnect(minutes),
      );
    },
    [updateControllerStatus],
  );

  const setPollMode = useCallback((mode: HidPollMode) => {
    const client = clientRef.current;
    if (!client) return;
    setLastError(null);
    setStatus((current) => ({
      ...current,
      input: { ...current.input, poll_mode: mode },
    }));
    client.setInputPoll(mode).then(acceptStatus, (error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
    });
  }, [acceptStatus]);

  // Applied optimistically so the slider tracks the finger. The daemon clamps
  // and echoes the value back; if it disagrees, the pushed status corrects it.
  const setBuffer = useCallback((len: number) => {
    const client = clientRef.current;
    if (!client) return;
    setStatus((current) =>
      current?.audio
        ? { ...current, audio: { ...current.audio, buffer_len: len } }
        : current,
    );
    client.setAudioBuffer(len).catch((error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
    });
  }, []);

  const setAudioInterval = useCallback((intervalUs: number) => {
    const client = clientRef.current;
    if (!client) return;
    const value = Math.round(intervalUs);
    setStatus((current) => ({
      ...current,
      audio: { ...current.audio, interval_us: value },
    }));
    client.setAudioPace(value).then(
      ({ interval_us }) => {
        setStatus((current) => ({
          ...current,
          audio: { ...current.audio, interval_us },
        }));
      },
      (error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      },
    );
  }, []);

  const setTrim = useCallback(
    (channel: AudioTrimChannel, millibels: number) => {
      const client = clientRef.current;
      if (!client) return;
      const value = Math.round(millibels);
      setStatus((current) =>
        current.audio
          ? {
              ...current,
              audio: {
                ...current.audio,
                trim: { ...current.audio.trim, [channel]: value },
              },
            }
          : current,
      );
      client.setAudioTrim({ [channel]: value }).then(acceptStatus, (error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      });
    },
    [acceptStatus],
  );

  const resetTrim = useCallback(() => {
    const client = clientRef.current;
    if (!client) return;
    client.setAudioTrim({ reset: true }).then(acceptStatus, (error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
    });
  }, [acceptStatus]);

  const [testing, setTesting] = useState(false);
  const selfTest = useCallback((what: { tone: boolean; rumble: boolean }) => {
    const client = clientRef.current;
    if (!client) return;
    const toneMs = what.tone ? 4000 : 0;
    const rumbleMs = what.rumble ? 1500 : 0;
    setTesting(true);
    client
      .selfTest({
        tone: what.tone,
        rumble: what.rumble,
        tone_ms: toneMs,
        rumble_ms: rumbleMs,
      })
      .catch((error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      })
      // Re-enabled when the test would have finished rather than when the
      // request returns: the request returns immediately, the sound does not.
      .finally(() => {
        window.setTimeout(
          () => setTesting(false),
          Math.max(toneMs, rumbleMs) + 200,
        );
      });
  }, []);

  const toggle = useCallback((on: boolean) => {
    const client = clientRef.current;
    if (!client) return;
    setBusy(true);
    setLastError(null);
    const done = (next: Status) => {
      // Applied straight away rather than waiting for the pushed status, so the
      // switch does not sit visibly behind the thing it just did.
      acceptStatus(next);
      setBusy(false);
    };
    const failed = (error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
      setBusy(false);
    };
    if (on) {
      client.startBridge().then(done, failed);
    } else {
      client.stopBridge().then(done, failed);
    }
  }, [acceptStatus]);

  const reconnect = useCallback(() => {
    clientRef.current?.reconnectNow();
  }, []);

  const runStatusCommand = useCallback(async (
    request: (client: BridgeClient) => Promise<Status>,
  ): Promise<CommandResult<Status>> => {
    const client = clientRef.current;
    if (!client) {
      const error = "bridge daemon connection is not available";
      setLastError(error);
      return { ok: false, error };
    }
    setBusy(true);
    setLastError(null);
    try {
      const next = await request(client);
      acceptStatus(next);
      return { ok: true, value: next };
    } catch (error: unknown) {
      const message = error instanceof Error ? error.message : String(error);
      setLastError(message);
      // Read once after a rejected setting so daemon-side validation details
      // are reflected without waiting for the next subscription tick.
      try {
        acceptStatus(await client.getStatus());
      } catch {
        // The original operation error remains the useful one. A dropped
        // connection is independently reflected by the connection listener.
      }
      return { ok: false, error: message };
    } finally {
      setBusy(false);
    }
  }, [acceptStatus]);

  const runLifecycleCommand = useCallback(async (
    kind: LifecycleJobKind,
    request: (client: BridgeClient) => Promise<LifecycleJobReceipt>,
  ): Promise<CommandResult<LifecycleJobReceipt>> => {
    const client = clientRef.current;
    if (!client) {
      const error = "bridge daemon connection is not available";
      setLastError(error);
      return { ok: false, error };
    }
    setLifecycleSubmitting(kind);
    setLastError(null);
    try {
      const receipt = await request(client);
      if (!receipt.accepted) {
        throw new Error(`daemon did not accept lifecycle job ${receipt.job_id}`);
      }
      // The command response is intentionally only a receipt. Read the
      // canonical snapshot immediately so the task card appears without
      // waiting for the next subscription interval.
      try {
        acceptStatus(await client.getStatus());
      } catch {
        // The accepted daemon job continues independently. Reconnection will
        // restore its snapshot; do not turn an accepted task into a fake
        // operation failure merely because this UI connection ended.
      }
      return { ok: true, value: receipt };
    } catch (error: unknown) {
      const message = error instanceof Error ? error.message : String(error);
      setLastError(message);
      try {
        acceptStatus(await client.getStatus());
      } catch {
        // Connection state is reported independently by the client listener.
      }
      return { ok: false, error: message };
    } finally {
      setLifecycleSubmitting(null);
    }
  }, [acceptStatus]);

  const refreshSystem = useCallback(
    () => runLifecycleCommand("refresh_releases", (client) => client.refreshSystem()),
    [runLifecycleCommand],
  );
  const refreshPlatform = useCallback(
    () => runStatusCommand((client) => client.refreshPlatform()),
    [runStatusCommand],
  );
  const setLoadPolicy = useCallback(
    (policy: LoadPolicy) => void runStatusCommand((client) => client.setLoadPolicy(policy)),
    [runStatusCommand],
  );
  const setDeveloperMode = useCallback(
    (enabled: boolean) => runStatusCommand((client) => client.setDeveloperMode(enabled)),
    [runStatusCommand],
  );
  const resetSettings = useCallback((scope: SettingsScope) => {
    void runStatusCommand((client) => client.resetSettings(scope));
  }, [runStatusCommand]);
  const installKernel = useCallback(
    () => runLifecycleCommand("install_prebuilt", (client) => client.installKernel()),
    [runLifecycleCommand],
  );
  const buildKernel = useCallback(
    () => runLifecycleCommand("build_local", (client) => client.buildKernel()),
    [runLifecycleCommand],
  );
  const updateKernel = useCallback(
    (source: ModuleUpdateSource) => runLifecycleCommand(
      source === "local" ? "update_local" : "update_prebuilt",
      (client) => client.updateKernel(source),
    ),
    [runLifecycleCommand],
  );
  const loadKernel = useCallback(
    () => runLifecycleCommand("load_selected", (client) => client.loadKernel()),
    [runLifecycleCommand],
  );
  const unloadKernel = useCallback(
    () => runLifecycleCommand("unload", (client) => client.unloadKernel()),
    [runLifecycleCommand],
  );
  const removeKernel = useCallback(
    () => runLifecycleCommand("remove", (client) => client.removeKernel()),
    [runLifecycleCommand],
  );

  return {
    setBuffer,
    setAudioInterval,
    setPollMode,
    setTrim,
    resetTrim,
    selfTest,
    testing,
    status,
    telemetry,
    connection,
    rateHz,
    busy,
    lastError,
    lifecycleSubmitting,
    reconnect,
    toggle,
    refreshPlatform,
    refreshSystem,
    setLoadPolicy,
    setDeveloperMode,
    installKernel,
    buildKernel,
    updateKernel,
    loadKernel,
    unloadKernel,
    removeKernel,
    resetSettings,
    setOutputRoute,
    setHaptics,
    setRumbleIntensityAdjustment,
    setHapticsIntensityAdjustment,
    setMic,
    setMicrophoneSource,
    setSpeakerHardwareGain,
    setTriggerIntensityAdjustment,
    setIdleDisconnect,
  };
}
