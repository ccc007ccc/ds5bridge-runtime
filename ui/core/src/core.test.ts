import { beforeEach, describe, expect, it } from "vitest";

import { ApiFailure, BridgeClient, type Transport } from "./client.js";
import { Smoothed, burstShare, distribution, linkStrength } from "./derive.js";
import { duration, percentile, stateAdvice, uptime } from "./format.js";
import { detectLocale, setLocale, t, tOptional } from "./i18n.js";
import enUS from "./locales/en-US.json" with { type: "json" };
import zhCN from "./locales/zh-CN.json" with { type: "json" };
import {
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  DEFAULT_SYSTEM_STATUS,
  PROTOCOL_VERSION,
  type Status,
  type Telemetry,
} from "./types.js";

/** A transport backed by an array, so the client can be driven without a socket. */
class FakeTransport implements Transport {
  sent: string[] = [];
  private lineHandler: ((line: string) => void) | null = null;
  private closeHandler: ((reason: string) => void) | null = null;
  closed = false;

  send(line: string): void {
    this.sent.push(line);
  }
  onLine(handler: (line: string) => void): void {
    this.lineHandler = handler;
  }
  onClose(handler: (reason: string) => void): void {
    this.closeHandler = handler;
  }
  close(): void {
    this.closed = true;
  }

  /** Pretend the daemon sent something. */
  deliver(value: unknown): void {
    this.lineHandler?.(JSON.stringify(value));
  }
  /** Pretend it sent something that is not a message at all. */
  deliverRaw(line: string): void {
    this.lineHandler?.(line);
  }
  hangUp(reason = "gone"): void {
    this.closeHandler?.(reason);
  }
  /** The id of the nth request this transport was asked to send. */
  idOf(index: number): number {
    return JSON.parse(this.sent[index] ?? "{}").id;
  }
  methodOf(index: number): string {
    return JSON.parse(this.sent[index] ?? "{}").method;
  }
}

class FailingSendTransport extends FakeTransport {
  override send(): void {
    throw new Error("send failed");
  }
}

function telemetry(overrides: Partial<Telemetry> = {}): Telemetry {
  return {
    rate_hz: 650,
    link: "good",
    stalls_per_second: 6,
    gap_p50_ns: 50_000,
    gap_p99_ns: 6_000_000,
    gap_max_ns: 34_000_000,
    bridge_p50_ns: 10_000,
    bridge_p99_ns: 25_000,
    bridge_max_ns: 90_000,
    reports: 1000,
    mic_frames: 0,
    output_reports: 8,
    errors: 0,
    // The shape measured on real hardware: half inside a burst, the rest gaps.
    interval_edges_ns: [
      50_000, 100_000, 250_000, 500_000, 1_000_000, 1_500_000, 2_000_000,
      2_500_000, 3_000_000, 4_000_000, 6_000_000, 10_000_000, 20_000_000,
    ],
    interval_counts: [497, 3, 0, 0, 0, 0, 184, 60, 212, 82, 7, 0, 1, 9],
    speaker_frames: 0,
    mic_decoded: 0,
    audio_errors: 0,
    mic_level: 0,
    ...overrides,
  };
}

/**
 * Set up a started client whose transport is under the test's control.
 *
 * `start()` sends `subscribe` then `status` and waits for both, so the replies
 * have to be delivered as the requests appear rather than up front.
 */
async function started(): Promise<{ client: BridgeClient; transport: FakeTransport; seen: Status[] }> {
  const transport = new FakeTransport();
  const seen: Status[] = [];
  const client = new BridgeClient(
    async () => transport,
    { onStatus: (status) => seen.push(status) },
    { hz: 10 },
  );
  const starting = client.start();
  await answerAll(transport, { hz: 10, capped: false }, { state: "available" });
  await starting;
  return { client, transport, seen };
}

/** Reply to each request in turn as it shows up. */
async function answerAll(transport: FakeTransport, ...results: unknown[]): Promise<void> {
  for (let index = 0; index < results.length; index += 1) {
    for (let spin = 0; spin < 50 && transport.sent.length <= index; spin += 1) {
      await Promise.resolve();
    }
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(index),
      result: results[index],
    });
    await Promise.resolve();
  }
}

describe("client", () => {
  it("subscribes and asks for status as soon as it connects", async () => {
    const { transport, seen } = await started();
    expect(transport.methodOf(0)).toBe("subscribe");
    expect(transport.methodOf(1)).toBe("status");
    // Asked for rather than waited for, so an opening panel renders at once.
    expect(seen).toHaveLength(1);
  });

  it("sends integer per-channel trim without confusing it with native volume", async () => {
    const { client, transport } = await started();
    const asked = client.setAudioTrim({ speaker_left_mb: 350, haptics_right_mb: -600 });
    await Promise.resolve();
    const request = JSON.parse(transport.sent[2] ?? "{}") as {
      method?: string;
      params?: Record<string, number>;
    };
    expect(request.method).toBe("audio.trim");
    expect(request.params).toEqual({ speaker_left_mb: 350, haptics_right_mb: -600 });
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(2),
      result: { state: "available" },
    });
    await expect(asked).resolves.toMatchObject({ state: "available" });
  });

  it("restores one settings page with one scoped protocol request", async () => {
    const { client, transport } = await started();
    const asked = client.resetSettings("audio");
    await Promise.resolve();
    const request = JSON.parse(transport.sent[2] ?? "{}") as {
      method?: string;
      params?: Record<string, string>;
    };
    expect(request).toMatchObject({
      method: "settings.reset",
      params: { scope: "audio" },
    });
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(2),
      result: { state: "available" },
    });
    await expect(asked).resolves.toMatchObject({ state: "available" });
  });

  it("changes the persistent kernel developer mode through one typed request", async () => {
    const { client, transport } = await started();
    const asked = client.setDeveloperMode(true);
    await Promise.resolve();
    const request = JSON.parse(transport.sent[2] ?? "{}") as {
      method?: string;
      params?: Record<string, boolean>;
    };
    expect(request).toMatchObject({
      method: "system.developer_mode",
      params: { enabled: true },
    });
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(2),
      result: { state: "available" },
    });
    await expect(asked).resolves.toMatchObject({ state: "available" });
  });

  it("keeps host re-probing separate from the network release refresh", async () => {
    const { client, transport } = await started();
    const reprobe = client.refreshPlatform();
    await Promise.resolve();
    expect(transport.methodOf(2)).toBe("system.refresh_platform");
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(2),
      result: { state: "available" },
    });
    await reprobe;

    const refresh = client.refreshSystem();
    await Promise.resolve();
    expect(transport.methodOf(3)).toBe("system.refresh");
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(3),
      result: { job_id: 4, accepted: true, snapshot_revision: 12 },
    });
    await expect(refresh).resolves.toEqual({
      job_id: 4,
      accepted: true,
      snapshot_revision: 12,
    });
  });

  it("submits module replacement as one source-qualified daemon job", async () => {
    const { client, transport } = await started();
    const updating = client.updateKernel("local");
    await Promise.resolve();
    expect(JSON.parse(transport.sent[2] ?? "{}")).toMatchObject({
      method: "system.update",
      params: { source: "local" },
    });
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(2),
      result: { job_id: 9, accepted: true, snapshot_revision: 20 },
    });
    await expect(updating).resolves.toEqual({
      job_id: 9,
      accepted: true,
      snapshot_revision: 20,
    });
  });

  it("routes events by whether they carry an id", async () => {
    const rates: number[] = [];
    const statuses: Status[] = [];
    const transport = new FakeTransport();
    const client = new BridgeClient(
      async () => transport,
      {
        onStatus: (status) => statuses.push(status),
        onTelemetry: (value) => rates.push(value.rate_hz),
      },
    );
    const starting = client.start();
    await answerAll(transport, {}, { state: "bridged" });
    await starting;

    transport.deliver({ version: PROTOCOL_VERSION, event: "telemetry", data: telemetry() });
    transport.deliver({
      version: PROTOCOL_VERSION,
      event: "status",
      data: { state: "bridged" },
    });

    expect(rates).toEqual([650]);
    expect(statuses.map((s) => s.state)).toEqual(["bridged", "bridged"]);
  });

  it("rejects a request with the daemon's own error code", async () => {
    const { client, transport } = await started();
    const asked = client.startBridge();
    await Promise.resolve();
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(2),
      error: { code: "blocked", message: "granted by membership of input" },
    });
    // The code, not the message, is what a UI branches on.
    await expect(asked).rejects.toBeInstanceOf(ApiFailure);
    await asked.catch((error: ApiFailure) => expect(error.code).toBe("blocked"));
  });

  it("reports a version it does not understand instead of rendering blanks", async () => {
    const connections: string[] = [];
    const transport = new FakeTransport();
    const client = new BridgeClient(
      async () => transport,
      { onConnection: (connection) => connections.push(connection.kind) },
    );
    void client.start();
    await Promise.resolve();
    transport.deliver({ version: PROTOCOL_VERSION + 99, event: "status", data: {} });

    expect(client.state.kind).toBe("incompatible");
    expect(connections).toContain("incompatible");
    expect(transport.closed).toBe(true);
    client.stop();
  });

  it("drops a message that omits the protocol version", async () => {
    const { client, transport } = await started();
    transport.deliver({ event: "status", data: { state: "bridged" } });
    expect(client.state.kind).toBe("unreachable");
    expect(transport.closed).toBe(true);
    client.stop();
  });

  it("backs off rather than retrying every second forever", async () => {
    // The socket is usually missing because the daemon is not running, which
    // can last hours with a panel open; a fixed retry would be a wakeup a
    // second, all day, on battery.
    const delays: number[] = [];
    const client = new BridgeClient(
      async () => {
        throw new Error("no such file");
      },
      {},
      {
        setTimer: (_callback, ms) => {
          delays.push(ms);
          return 0;
        },
        clearTimer: () => {},
      },
    );
    await client.start();
    // Each failed attempt schedules the next; drive a few by hand. The real
    // timer callback nulls the handle before reopening, and reproducing that
    // matters: scheduleReconnect is deliberately a no-op while a timer is
    // armed, so a test that skips the nulling would (rightly) schedule nothing.
    const internals = client as unknown as { open(): Promise<void>; timer: unknown };
    for (let index = 0; index < 3; index += 1) {
      internals.timer = null;
      await internals.open();
    }
    expect(delays[0]).toBeLessThan(delays[delays.length - 1]!);
    expect(client.state.kind).toBe("unreachable");
  });

  it("fails outstanding requests when the connection drops", async () => {
    const { client, transport } = await started();
    const asked = client.getStatus();
    await Promise.resolve();
    transport.hangUp("daemon exited");
    await expect(asked).rejects.toThrow("daemon exited");
    client.stop();
  });

  it("does not retain a request whose send failed", async () => {
    const transport = new FailingSendTransport();
    const client = new BridgeClient(async () => transport);
    const starting = client.start();
    await expect(starting).resolves.toBeUndefined();
    expect(
      (client as unknown as { pending: Map<number, unknown> }).pending.size,
    ).toBe(0);
    client.stop();
  });

  it("says the daemon is unreachable once, not once per retry", async () => {
    // A panel left open while the daemon is not running must show one steady
    // message, not flicker between "connecting" and "unreachable" every few
    // seconds for as long as it is open.
    const connections: string[] = [];
    const client = new BridgeClient(
      async () => {
        throw new Error("no such file");
      },
      { onConnection: (connection) => connections.push(connection.kind) },
      { setTimer: () => 0, clearTimer: () => {} },
    );
    await client.start();
    for (let attempt = 0; attempt < 4; attempt += 1) {
      await (client as unknown as { open(): Promise<void> }).open();
    }
    // "connecting" is not announced: it is the state a client starts in, so
    // there is nothing to tell a listener that it does not already know.
    expect(connections).toEqual(["unreachable"]);
  });

  it("survives a line that is not a message", async () => {
    const { transport, client } = await started();
    // Whatever arrives, a panel must not be taken down by it.
    expect(() => transport.deliverRaw("half a line without a brace")).not.toThrow();
    expect(() => transport.deliverRaw("")).not.toThrow();
    expect(() => transport.deliverRaw("null")).not.toThrow();
    // And the connection is still usable afterwards.
    const asked = client.getStatus();
    await Promise.resolve();
    transport.deliver({
      version: PROTOCOL_VERSION,
      id: transport.idOf(transport.sent.length - 1),
      result: { state: "available" },
    });
    await expect(asked).resolves.toMatchObject({ state: "available" });
    client.stop();
  });
});

describe("derive", () => {
  it("turns buckets into bars that account for every sample", () => {
    const bars = distribution(telemetry());
    expect(bars).toHaveLength(14);
    expect(bars[0]).toMatchObject({ fromNs: 0, toNs: 50_000, count: 497 });
    // The last bar is unbounded, which is where the stalls live.
    expect(bars[13]?.toNs).toBeNull();
    expect(bars.reduce((sum, bar) => sum + bar.share, 0)).toBeCloseTo(1, 6);
  });

  it("measures how much of the traffic arrives inside a burst", () => {
    // This is the number that explains why 650 Hz and a 50 us p50 are both true.
    expect(burstShare(telemetry())).toBeCloseTo(500 / 1055, 3);
    const even = telemetry({ interval_counts: [0, 0, 0, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0] });
    expect(burstShare(even)).toBe(0);
  });

  it("eases a value without making it climb from zero", () => {
    const smoothed = new Smoothed(0.5);
    // A panel opening must show the rate, not an animation up to it.
    expect(smoothed.push(650)).toBe(650);
    expect(smoothed.push(600)).toBe(625);
    smoothed.reset();
    expect(smoothed.push(120)).toBe(120);
  });

  it("ignores a value that is not a number", () => {
    const smoothed = new Smoothed();
    smoothed.push(500);
    expect(smoothed.push(Number.NaN)).toBe(500);
  });

  it("ranks link quality for a bar", () => {
    expect(linkStrength("good")).toBeGreaterThan(linkStrength("fair"));
    expect(linkStrength("poor")).toBeGreaterThan(linkStrength("unknown"));
  });
});

describe("format", () => {
  // These assert translated text, so they must say which language they are
  // asserting. The module default comes from `detectLocale()`, which reads the
  // machine's language: on a Chinese desktop these read "50 微秒" and failed,
  // which is a fault in the test rather than in the formatter.
  beforeEach(() => {
    setLocale("en-US");
  });

  it("uses the precision the measurement has", () => {
    expect(duration(50_000)).toBe("50 µs");
    expect(duration(1_500_000)).toBe("1.50 ms");
    expect(duration(900)).toBe("900 ns");
  });

  it("marks a percentile as the bucket bound it is", () => {
    // The daemon reports bucket upper edges, so a bare number would claim
    // precision the histogram does not have.
    expect(percentile(2_000_000)).toBe("≤ 2.00 ms");
    expect(percentile(null)).toBe("over");
  });

  it("explains a blocked system instead of leaving a dead switch", () => {
    const advice = stateAdvice({
      state: "blocked",
      reason: "access is granted by membership of input",
      input: DEFAULT_INPUT_STATUS,
      controller: DEFAULT_CONTROLLER_STATUS,
      audio: DEFAULT_AUDIO_STATUS,
      system: DEFAULT_SYSTEM_STATUS,
    });
    expect(advice).toContain("input");
  });

  it("formats uptime at a scale a human reads", () => {
    expect(uptime(45_000)).toBe("45s");
    expect(uptime(125_000)).toBe("2m 5s");
    expect(uptime(3_725_000)).toBe("1h 2m");
    expect(uptime(undefined)).toBe("");
  });
});

describe("reconnection", () => {
  it("closes a transport it has given up on", async () => {
    // Found by running the desktop shell: a transport holds host-side event
    // subscriptions, and merely forgetting it leaves them attached. The next
    // connection then shares event names with the dead one, whose close notice
    // tears down the healthy connection -- a loop indistinguishable from a
    // daemon that will not accept clients.
    const { client, transport } = await started();
    transport.hangUp("daemon exited");
    expect(transport.closed).toBe(true);
    client.stop();
  });

  it("never leaves two transports live at once", async () => {
    const opened: FakeTransport[] = [];
    const client = new BridgeClient(
      async () => {
        const transport = new FakeTransport();
        opened.push(transport);
        return transport;
      },
      {},
      { setTimer: () => 0, clearTimer: () => {} },
    );
    void client.start();
    await Promise.resolve();
    await Promise.resolve();
    // A second attempt while the first is still open must release the first.
    // Not awaited: `open` does not resolve until the handshake is answered,
    // and what is under test happens before the first request is sent.
    void (client as unknown as { open(): Promise<void> }).open();
    for (let spin = 0; spin < 20 && opened.length < 2; spin += 1) {
      await Promise.resolve();
    }
    expect(opened.length).toBeGreaterThan(1);
    expect(opened.slice(0, -1).every((t) => t.closed)).toBe(true);
    client.stop();
  });

  it("ignores a replaced transport closing after the new one is healthy", async () => {
    const opened: FakeTransport[] = [];
    const client = new BridgeClient(
      async () => {
        const transport = new FakeTransport();
        opened.push(transport);
        return transport;
      },
      {},
      { setTimer: () => 0, clearTimer: () => {} },
    );

    const firstStart = client.start();
    for (let spin = 0; spin < 20 && opened.length < 1; spin += 1) await Promise.resolve();
    await answerAll(opened[0]!, {}, { state: "available" });
    await firstStart;

    const replacing = (client as unknown as { open(): Promise<void> }).open();
    for (let spin = 0; spin < 20 && opened.length < 2; spin += 1) await Promise.resolve();
    await answerAll(opened[1]!, {}, { state: "bridged" });
    await replacing;

    opened[0]!.hangUp("old reader finally exited");
    expect(client.state.kind).toBe("connected");
    expect(opened[1]!.closed).toBe(false);
    client.stop();
  });

  it("force-replaces a transport that still looks connected after a daemon update", async () => {
    const opened: FakeTransport[] = [];
    const client = new BridgeClient(async () => {
      const transport = new FakeTransport();
      opened.push(transport);
      return transport;
    });

    const starting = client.start();
    for (let spin = 0; spin < 20 && opened.length < 1; spin += 1) await Promise.resolve();
    await answerAll(opened[0]!, {}, { state: "available" });
    await starting;
    expect(client.state.kind).toBe("connected");

    client.reconnectNow();
    for (let spin = 0; spin < 20 && opened.length < 2; spin += 1) await Promise.resolve();
    expect(opened[0]!.closed).toBe(true);
    await answerAll(opened[1]!, {}, { state: "available" });
    for (let spin = 0; spin < 20 && client.state.kind !== "connected"; spin += 1) {
      await Promise.resolve();
    }
    expect(client.state.kind).toBe("connected");
    expect(opened[1]!.closed).toBe(false);
    client.stop();
  });

  it("closes a connection that finishes opening after the client stopped", async () => {
    let finish: ((transport: FakeTransport) => void) | undefined;
    const transport = new FakeTransport();
    const client = new BridgeClient(
      () => new Promise<FakeTransport>((resolve) => (finish = resolve)),
    );

    const starting = client.start();
    await Promise.resolve();
    client.stop();
    finish?.(transport);
    await starting;

    expect(transport.closed).toBe(true);
    expect((client as unknown as { transport: Transport | null }).transport).toBeNull();
  });
});

describe("i18n", () => {
  function leafKeys(value: unknown, prefix = ""): string[] {
    if (typeof value === "string") return [prefix];
    if (!value || typeof value !== "object") return [];
    return Object.entries(value).flatMap(([key, child]) =>
      leafKeys(child, prefix ? `${prefix}.${key}` : key),
    );
  }

  it("keeps the English and Simplified Chinese key sets identical", () => {
    expect(leafKeys(zhCN).sort()).toEqual(leafKeys(enUS).sort());
  });

  it("keeps every translated value non-empty", () => {
    for (const key of leafKeys(zhCN)) {
      const value = key
        .split(".")
        .reduce<unknown>(
          (current, segment) =>
            current && typeof current === "object"
              ? (current as Record<string, unknown>)[segment]
              : undefined,
          zhCN,
        );
      expect(typeof value).toBe("string");
      expect(String(value).trim().length).toBeGreaterThan(0);
    }
  });

  it("has a key for every state and link quality the daemon can report", () => {
    // A state the daemon can send but the panel cannot name would render as a
    // raw key in front of a user.
    for (const state of ["no_controller", "available", "bridged", "blocked"]) {
      expect(t(`state.label.${state}`)).not.toBe(`state.label.${state}`);
      expect(t(`state.advice.${state}`)).not.toBe(`state.advice.${state}`);
    }
    for (const link of ["good", "fair", "poor", "unknown"]) {
      expect(t(`link.${link}`)).not.toBe(`link.${link}`);
    }
  });

  it("interpolates values into a translated string", () => {
    setLocale("zh-CN");
    expect(t("connection.incompatible", { theirs: 4, ours: 1 })).toContain("4");
    expect(t("connection.incompatible", { theirs: 4, ours: 1 })).not.toContain("{");
    setLocale("en-US");
  });

  it("translates the numbers as well as the labels", () => {
    setLocale("zh-CN");
    expect(duration(1_500_000)).toBe("1.50 毫秒");
    expect(duration(50_000)).toBe("50 微秒");
    expect(uptime(125_000)).toBe("2 分 5 秒");
    expect(percentile(null)).toBe("超出");
    setLocale("en-US");
    expect(duration(1_500_000)).toBe("1.50 ms");
  });

  it("falls back to English rather than showing a blank", () => {
    setLocale("zh-CN");
    // A key present in neither returns itself, which is obviously broken on
    // screen; a blank would look like a value that happens to be empty.
    expect(t("nothing.like.this")).toBe("nothing.like.this");
    setLocale("en-US");
  });

  it("allows extensible daemon reasons to probe translations without logging a missing UI key", () => {
    expect(tOptional("system.reason.local_build_failed")).toMatch(/local kernel build/i);
    expect(tOptional("system.reason.reason_from_a_newer_daemon")).toBeUndefined();
  });

  it("recognises the language Steam reports, which is not a BCP 47 tag", () => {
    const original = globalThis.navigator;
    Object.defineProperty(globalThis, "navigator", {
      value: { language: "en-US" },
      configurable: true,
    });
    (globalThis as { window?: unknown }).window = {
      LocalizationManager: { m_rgLocalesToUse: ["schinese"] },
      navigator: { language: "en-US" },
    };
    expect(detectLocale()).toBe("zh-CN");
    delete (globalThis as { window?: unknown }).window;
    Object.defineProperty(globalThis, "navigator", {
      value: original,
      configurable: true,
    });
  });
});

describe("reconnect timer", () => {
  it("arms one timer even when a single death is reported twice", async () => {
    // One failure arrives twice: the transport's close handler fires, and the
    // open() awaiting the handshake rejects and reports the same death. Two
    // timers meant two reconnect chains forever: doubled wakeups, and the
    // orphan chain closing healthy connections as "stale".
    const timers: number[] = [];
    const transport = new FakeTransport();
    const client = new BridgeClient(
      async () => transport,
      {},
      {
        setTimer: (_callback, ms) => {
          timers.push(ms);
          return timers.length;
        },
        clearTimer: () => {},
      },
    );
    void client.start();
    await Promise.resolve();
    await Promise.resolve();

    // The daemon dies mid-handshake: close first, then the request rejects.
    transport.hangUp("daemon crashed");
    for (let spin = 0; spin < 10; spin += 1) await Promise.resolve();

    expect(timers.length).toBe(1);
    client.stop();
  });

  it("bypasses an old backoff after the service was explicitly restored", async () => {
    let attempts = 0;
    let cleared = 0;
    const client = new BridgeClient(
      async () => {
        attempts += 1;
        throw new Error("daemon missing");
      },
      {},
      {
        setTimer: () => 1,
        clearTimer: () => {
          cleared += 1;
        },
      },
    );

    await client.start();
    expect(attempts).toBe(1);

    client.reconnectNow();
    for (let spin = 0; spin < 10 && attempts < 2; spin += 1) await Promise.resolve();

    expect(cleared).toBe(1);
    expect(attempts).toBe(2);
    client.stop();
  });
});
