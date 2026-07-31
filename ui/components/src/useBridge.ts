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
  type MicrophoneSource,
  type SettingsScope,
} from "@ds5bridge/core";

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
  /** Read the newest pushed status from UI that outlives the rendering tree. */
  currentStatus: () => Status;
  /** Read the live connection state from a modal outside the rendering tree. */
  currentConnection: () => Connection;
  /** Bypass reconnect backoff after an explicit daemon install or recovery. */
  reconnect: () => void;
  toggle: (on: boolean) => void;
  /** Refresh only host kernel, Podman and headers facts; never uses the network. */
  refreshPlatform: () => Promise<Status | undefined>;
  refreshSystem: () => Promise<Status | undefined>;
  setLoadPolicy: (policy: LoadPolicy) => void;
  setDeveloperMode: (enabled: boolean) => void;
  installKernel: () => Promise<Status | undefined>;
  buildKernel: () => Promise<Status | undefined>;
  loadKernel: () => Promise<Status | undefined>;
  unloadKernel: () => Promise<Status | undefined>;
  removeKernel: () => Promise<Status | undefined>;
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

  const smoothed = useMemo(() => new Smoothed(), []);
  const clientRef = useRef<BridgeClient | null>(null);
  const statusRef = useRef(status);
  statusRef.current = status;
  const connectionRef = useRef(connection);
  connectionRef.current = connection;
  const acceptStatus = useCallback((next: Status) => {
    // Keep imperative readers current in the same turn as a response or push.
    // React may render later, but a modal waiting for a terminal daemon job
    // must not inspect the previous snapshot in that gap.
    statusRef.current = next;
    setStatus(next);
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
          connectionRef.current = value;
          setConnection(value);
          // Numbers from a connection that has ended are stale, and leaving
          // them on screen makes a dead daemon look like a working one.
          if (value.kind !== "connected") {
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
    client.setAudio(options).then(setStatus, (error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
    });
  }, []);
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
      request.then(setStatus, (error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      });
    },
    [],
  );

  const updateControllerStatus = useCallback(
    (change: Partial<Status["controller"]>, request: Promise<Status>) => {
      setLastError(null);
      setStatus((current) => ({
        ...current,
        controller: { ...current.controller, ...change },
      }));
      request.then(setStatus, (error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      });
    },
    [],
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
    client.setInputPoll(mode).then(setStatus, (error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
    });
  }, []);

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
      client.setAudioTrim({ [channel]: value }).then(setStatus, (error: unknown) => {
        setLastError(error instanceof Error ? error.message : String(error));
      });
    },
    [],
  );

  const resetTrim = useCallback(() => {
    const client = clientRef.current;
    if (!client) return;
    client.setAudioTrim({ reset: true }).then(setStatus, (error: unknown) => {
      setLastError(error instanceof Error ? error.message : String(error));
    });
  }, []);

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
      setStatus(next);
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
  }, []);

  const reconnect = useCallback(() => {
    clientRef.current?.reconnectNow();
  }, []);

  const currentStatus = useCallback(() => statusRef.current, []);
  const currentConnection = useCallback(() => connectionRef.current, []);

  const runSystem = useCallback(async (request: (client: BridgeClient) => Promise<Status>) => {
    const client = clientRef.current;
    if (!client) return undefined;
    setBusy(true);
    setLastError(null);
    try {
      const next = await request(client);
      acceptStatus(next);
      return next;
    } catch (error: unknown) {
      setLastError(error instanceof Error ? error.message : String(error));
      // Lifecycle RPCs are synchronous: when one rejects, the daemon has
      // already committed the failed job snapshot. Read it explicitly instead
      // of depending on the next subscription tick to expose stage/reason/log.
      try {
        acceptStatus(await client.getStatus());
      } catch {
        // The original operation error remains the useful one. A dropped
        // connection is independently reflected by the connection listener.
      }
      return undefined;
    } finally {
      setBusy(false);
    }
  }, [acceptStatus]);

  const refreshSystem = useCallback(
    () => runSystem((client) => client.refreshSystem()),
    [runSystem],
  );
  const refreshPlatform = useCallback(
    () => runSystem((client) => client.refreshPlatform()),
    [runSystem],
  );
  const setLoadPolicy = useCallback(
    (policy: LoadPolicy) => runSystem((client) => client.setLoadPolicy(policy)),
    [runSystem],
  );
  const setDeveloperMode = useCallback(
    (enabled: boolean) => runSystem((client) => client.setDeveloperMode(enabled)),
    [runSystem],
  );
  const resetSettings = useCallback((scope: SettingsScope) => {
    runSystem((client) => client.resetSettings(scope));
  }, [runSystem]);
  const installKernel = useCallback(
    () => runSystem((client) => client.installKernel()),
    [runSystem],
  );
  const buildKernel = useCallback(
    () => runSystem((client) => client.buildKernel()),
    [runSystem],
  );
  const loadKernel = useCallback(
    () => runSystem((client) => client.loadKernel()),
    [runSystem],
  );
  const unloadKernel = useCallback(
    () => runSystem((client) => client.unloadKernel()),
    [runSystem],
  );
  const removeKernel = useCallback(
    () => runSystem((client) => client.removeKernel()),
    [runSystem],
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
    currentStatus,
    currentConnection,
    reconnect,
    toggle,
    refreshPlatform,
    refreshSystem,
    setLoadPolicy,
    setDeveloperMode,
    installKernel,
    buildKernel,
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
