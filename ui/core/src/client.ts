/**
 * The control-socket client, with no assumption about how bytes get anywhere.
 *
 * The two shells reach the daemon by different routes — the desktop app through
 * Tauri's Rust side, the Decky panel through its Python backend — but neither of
 * those routes involves any knowledge of the protocol. So the transport is an
 * interface with four methods and everything else lives here, once.
 *
 * Nothing in this file renders, so all of it is testable without a DOM.
 */

import {
  PROTOCOL_VERSION,
  isEvent,
  type ApiError,
  type Connection,
  type DaemonEvent,
  type Response,
  type Status,
  type Telemetry,
  type AudioTrimUpdate,
  type AudioOutputRoute,
  type HidPollMode,
  type LoadPolicy,
  type LifecycleJobReceipt,
  type ModuleUpdateSource,
  type SettingsScope,
  type MicrophoneSource,
} from "./types.js";

/** A byte pipe to the daemon. Line-oriented, because the protocol is. */
export interface Transport {
  send(line: string): void | Promise<void>;
  /** Called for each complete line received. */
  onLine(handler: (line: string) => void): void;
  /** Called once, when the connection ends for any reason. */
  onClose(handler: (reason: string) => void): void;
  close(): void;
}

export type TransportFactory = () => Promise<Transport>;

export interface ClientOptions {
  /** Telemetry rate to ask for. The daemon caps it and says so. */
  hz?: number;
  setTimer?: (callback: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface Listeners {
  onStatus?: (status: Status) => void;
  onTelemetry?: (telemetry: Telemetry) => void;
  onConnection?: (connection: Connection) => void;
}

/**
 * Reconnect delays in milliseconds.
 *
 * Backing off matters more here than in most clients: the usual reason the
 * socket is missing is that the daemon is not running, which can be the case for
 * hours while a panel sits open. A fixed one-second retry would be a wakeup
 * every second, all day, on a handheld running on battery.
 */
const RECONNECT_MS = [250, 500, 1000, 2000, 5000, 10000] as const;

export class BridgeClient {
  private transport: Transport | null = null;
  private nextId = 1;
  private pending = new Map<
    number,
    { resolve: (value: unknown) => void; reject: (error: Error) => void }
  >();
  private attempt = 0;
  private closed = false;
  private timer: unknown = null;
  private connection: Connection = { kind: "connecting" };
  private generation = 0;

  private readonly hz: number;
  private readonly setTimer: (callback: () => void, ms: number) => unknown;
  private readonly clearTimer: (handle: unknown) => void;

  constructor(
    private readonly connect: TransportFactory,
    private readonly listeners: Listeners = {},
    options: ClientOptions = {},
  ) {
    this.hz = options.hz ?? 10;
    this.setTimer =
      options.setTimer ?? ((callback, ms) => setTimeout(callback, ms));
    this.clearTimer = options.clearTimer ?? ((handle) => clearTimeout(handle as number));
  }

  /** Current view of the daemon, including "cannot reach it". */
  get state(): Connection {
    return this.connection;
  }

  async start(): Promise<void> {
    this.closed = false;
    await this.open();
  }

  stop(): void {
    this.closed = true;
    this.generation += 1;
    if (this.timer !== null) {
      this.clearTimer(this.timer);
      this.timer = null;
    }
    this.failPending("client stopped");
    this.transport?.close();
    this.transport = null;
  }

  /**
   * Replace the connection immediately after an explicit service recovery.
   *
   * Normal failures keep the battery-friendly backoff above.  An install or a
   * user-confirmed service start is different: the daemon process may have
   * changed while the old Decky transport still looks connected.  In that
   * case a retry that only runs when `transport === null` can never recover.
   * Explicit recovery therefore creates a new connection generation, rejects
   * requests owned by the old daemon, and closes the old transport first.
   */
  reconnectNow(): void {
    if (this.closed) return;
    if (this.timer !== null) {
      this.clearTimer(this.timer);
      this.timer = null;
    }
    // Invalidate a connect() promise that may still be resolving as well as a
    // transport whose host-side event subscription survived the daemon restart.
    this.generation += 1;
    const stale = this.transport;
    this.transport = null;
    this.failPending("reconnecting after service restart");
    stale?.close();
    this.attempt = 0;
    void this.open();
  }

  async request<T>(method: string, params?: unknown): Promise<T> {
    const transport = this.transport;
    if (!transport) throw new Error("not connected");
    const id = this.nextId++;
    const message: Record<string, unknown> = { id, method };
    if (params !== undefined) message["params"] = params;

    const answered = new Promise<unknown>((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
    });
    try {
      await transport.send(JSON.stringify(message) + "\n");
    } catch (error) {
      this.pending.delete(id);
      this.dropped(transport, describe(error));
      throw error;
    }
    return (await answered) as T;
  }

  startBridge(): Promise<Status> {
    return this.request<Status>("bridge.start");
  }

  stopBridge(): Promise<Status & { was_running: boolean }> {
    return this.request<Status & { was_running: boolean }>("bridge.stop");
  }

  getStatus(): Promise<Status> {
    return this.request<Status>("status");
  }

  refreshPlatform(): Promise<Status> {
    return this.request<Status>("system.refresh_platform");
  }

  refreshSystem(): Promise<LifecycleJobReceipt> {
    return this.request<LifecycleJobReceipt>("system.refresh");
  }

  setLoadPolicy(policy: LoadPolicy): Promise<Status> {
    return this.request<Status>("system.load_policy", { policy });
  }

  setDeveloperMode(enabled: boolean): Promise<Status> {
    return this.request<Status>("system.developer_mode", { enabled });
  }

  /** Restore one complete configuration page in a single daemon transaction. */
  resetSettings(scope: SettingsScope): Promise<Status> {
    return this.request<Status>("settings.reset", { scope });
  }

  installKernel(): Promise<LifecycleJobReceipt> {
    return this.request<LifecycleJobReceipt>("system.install");
  }

  buildKernel(): Promise<LifecycleJobReceipt> {
    return this.request<LifecycleJobReceipt>("system.build_local");
  }

  updateKernel(source: ModuleUpdateSource): Promise<LifecycleJobReceipt> {
    return this.request<LifecycleJobReceipt>("system.update", { source });
  }

  loadKernel(): Promise<LifecycleJobReceipt> {
    return this.request<LifecycleJobReceipt>("system.load");
  }

  unloadKernel(): Promise<LifecycleJobReceipt> {
    return this.request<LifecycleJobReceipt>("system.unload");
  }

  removeKernel(): Promise<LifecycleJobReceipt> {
    return this.request<LifecycleJobReceipt>("system.remove");
  }

  setInputPoll(mode: HidPollMode): Promise<Status> {
    return this.request<Status>("input.poll", { mode });
  }

  setAudio(options: {
    output_route?: AudioOutputRoute;
    haptics?: boolean;
    mic?: boolean;
    microphone_source?: MicrophoneSource;
  }): Promise<Status> {
    return this.request<Status>("audio.set", options);
  }

  setControllerTuning(options: {
    speaker_hardware_gain?: number;
    rumble_intensity_adjustment?: number;
    haptics_intensity_adjustment?: number;
    trigger_intensity_adjustment?: number;
  }): Promise<Status> {
    return this.request<Status>("controller.tuning", options);
  }

  setIdleDisconnect(minutes: number): Promise<Status> {
    return this.request<Status>("controller.idle_disconnect", { minutes });
  }

  /** Change the controller-side buffer depth while the audio keeps playing. */
  setAudioBuffer(len: number): Promise<{ len: number }> {
    return this.request<{ len: number }>("audio.buffer", { len });
  }

  setAudioPace(intervalUs: number): Promise<{ interval_us: number }> {
    return this.request<{ interval_us: number }>("audio.pace", {
      interval_us: intervalUs,
    });
  }

  /** Set bridge-owned calibration; this does not replace native UAC volume. */
  setAudioTrim(options: AudioTrimUpdate): Promise<Status> {
    return this.request<Status>("audio.trim", options);
  }

  /**
   * Play a tone and/or run the motors, both driven from inside the daemon.
   *
   * The tone is synthesised after native USB playback capture, so it exercises
   * the encoder, transmitter and radio while leaving host playback out.
   */
  selfTest(options: {
    tone?: boolean;
    rumble?: boolean;
    tone_ms?: number;
    rumble_ms?: number;
    strength?: number;
  }): Promise<{ tone_ms: number | null; rumble_ms: number | null }> {
    return this.request("audio.test", options);
  }

  private async open(): Promise<void> {
    if (this.closed) return;
    const generation = ++this.generation;
    // Only the first attempt says "connecting". A retry loop that flipped
    // between "connecting" and "cannot reach the daemon" every few seconds
    // would make a panel alternate between two messages that mean the same
    // thing, which reads as something going wrong repeatedly rather than as
    // one thing still being wrong.
    if (this.attempt === 0) this.announce({ kind: "connecting" });
    // Anything still open is released before a new one is made, so a stale
    // transport can never outlive its replacement.
    const stale = this.transport;
    this.transport = null;
    stale?.close();

    let transport: Transport;
    try {
      transport = await this.connect();
    } catch (error) {
      if (this.closed || generation !== this.generation) return;
      this.announce({ kind: "unreachable", message: describe(error) });
      this.scheduleReconnect();
      return;
    }

    if (this.closed || generation !== this.generation) {
      transport.close();
      return;
    }

    this.transport = transport;
    transport.onLine((line) => this.receive(transport, line));
    transport.onClose((reason) => this.dropped(transport, reason));

    try {
      await this.request("subscribe", { hz: this.hz });
      // Asked for explicitly rather than waiting for the pushed one, so a panel
      // that opens while nothing is changing still renders immediately.
      const status = await this.request<Status>("status");
      this.listeners.onStatus?.(status);
      this.attempt = 0;
      this.announce({ kind: "connected" });
    } catch (error) {
      if (this.closed || generation !== this.generation || this.transport !== transport) {
        return;
      }
      this.announce({ kind: "unreachable", message: describe(error) });
      this.dropped(transport, describe(error));
    }
  }

  private receive(source: Transport, line: string): void {
    if (this.transport !== source) return;
    const trimmed = line.trim();
    if (!trimmed) return;
    let message: Response | DaemonEvent;
    try {
      message = JSON.parse(trimmed) as Response | DaemonEvent;
    } catch {
      // A line that is not JSON is the daemon's problem, not something to
      // crash a panel over.
      return;
    }
    // `JSON.parse` happily returns `null`, `7` or `"x"`, none of which have the
    // fields read below. Checked rather than assumed, because the alternative
    // is a panel that dies on one stray byte.
    if (message === null || typeof message !== "object") return;

    if (typeof message.version !== "number") {
      this.dropped(source, "the daemon sent a message without a protocol version");
      return;
    }
    if (message.version !== PROTOCOL_VERSION) {
      // Reported rather than tolerated: the two halves ship separately, so a
      // mismatch is a real situation with a real fix, and rendering a panel of
      // blanks would hide it.
      this.announce({
        kind: "incompatible",
        theirs: message.version,
        ours: PROTOCOL_VERSION,
      });
      this.dropped(source, `protocol version ${message.version} is not supported`);
      return;
    }

    if (isEvent(message)) {
      if (message.event === "status") {
        this.listeners.onStatus?.(message.data as Status);
      } else if (message.event === "telemetry") {
        this.listeners.onTelemetry?.(message.data as Telemetry);
      }
      return;
    }

    const waiting = this.pending.get(message.id);
    if (!waiting) return;
    this.pending.delete(message.id);
    if (message.error) {
      waiting.reject(new ApiFailure(message.error));
    } else {
      waiting.resolve(message.result);
    }
  }

  private dropped(source: Transport, reason: string): void {
    // A transport replaced by a newer connection may report its close later.
    // That close belongs to the old generation and must not tear down the
    // currently healthy pipe.
    if (this.transport !== source) return;
    // Closed, not just forgotten. A transport holds host-side subscriptions —
    // Tauri event listeners, Decky event handlers — and dropping the reference
    // without releasing them leaves them attached. The next connection then
    // shares its event names with the dead one, so the dead one's close notice
    // tears down a healthy connection, which reconnects, which happens again:
    // a loop that looks exactly like a daemon refusing connections.
    const gone = source;
    this.transport = null;
    gone?.close();
    this.failPending(reason);
    if (this.closed) return;
    if (this.connection.kind !== "incompatible") {
      this.announce({ kind: "unreachable", message: reason });
    }
    this.scheduleReconnect();
  }

  private failPending(reason: string): void {
    for (const waiting of this.pending.values()) {
      waiting.reject(new Error(reason));
    }
    this.pending.clear();
  }

  private scheduleReconnect(): void {
    if (this.closed) return;
    // Idempotent, because one failure can arrive twice: the transport's close
    // handler fires, and the open() that was awaiting the handshake rejects
    // and reports the same death. Without this guard each arrival armed its
    // own timer, only the second was tracked, and the orphaned chain retried
    // forever — closing healthy connections it mistook for stale ones.
    if (this.timer !== null) return;
    const index = Math.min(this.attempt, RECONNECT_MS.length - 1);
    const delay = RECONNECT_MS[index] ?? 10000;
    this.attempt += 1;
    this.timer = this.setTimer(() => {
      this.timer = null;
      void this.open();
    }, delay);
  }

  private announce(connection: Connection): void {
    // Compared by value so a reconnect loop does not re-render a panel every
    // few seconds with the state it already had.
    if (JSON.stringify(connection) === JSON.stringify(this.connection)) return;
    this.connection = connection;
    this.listeners.onConnection?.(connection);
  }
}

/** An error the daemon reported, keeping its code so the UI can branch on it. */
export class ApiFailure extends Error {
  readonly code: string;
  constructor(error: ApiError) {
    super(error.message);
    this.name = "ApiFailure";
    this.code = error.code;
  }
}

function describe(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

/** The reconnect schedule, exported so a UI can explain the wait. */
export const reconnectSchedule: readonly number[] = RECONNECT_MS;
