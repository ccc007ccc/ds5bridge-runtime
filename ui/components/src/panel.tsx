/**
 * Every widget the two shells share.
 *
 * These are layout agnostic on purpose: each one fills the width it is given and
 * decides nothing about where it sits. The Decky panel is about 300 px wide and
 * scrolls, which is the tighter constraint, so everything here is designed for
 * one narrow column and the desktop shell arranges the same pieces into a grid.
 *
 * A shell that contains a condition about *what* to show, rather than *where*,
 * is a bug: that decision belongs here, where both shells get it.
 */

import type { CSSProperties, ReactNode } from "react";

import {
  type AudioStatus,
  type AudioTrimChannel,
  burstExplanation,
  burstShare,
  distribution,
  duration,
  linkLabel,
  percentile,
  perSecond,
  rate as formatRate,
  rateExact,
  stateAdvice,
  stateLabel,
  t,
  uptime,
  type Connection,
  type Status,
  type Telemetry,
} from "@ds5bridge/core";

import { defaultTokens, qualityColour, type Tokens } from "./tokens.js";

export interface Themed {
  tokens?: Tokens;
}

function base(tokens: Tokens): CSSProperties {
  return { color: tokens.text, fontSize: tokens.fontSize, lineHeight: 1.45 };
}

/** A titled block. The shells stack or grid these; they never restyle them. */
export function Section({
  title,
  children,
  tokens = defaultTokens,
  right,
}: Themed & { title: string; children: ReactNode; right?: ReactNode }) {
  return (
    <section
      style={{
        ...base(tokens),
        background: tokens.surface,
        border: `1px solid ${tokens.border}`,
        borderRadius: tokens.radius,
        padding: tokens.gap * 1.5,
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap,
      }}
    >
      <header
        style={{
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          color: tokens.textDim,
          fontSize: tokens.fontSize * 0.85,
          letterSpacing: 0.6,
          textTransform: "uppercase",
        }}
      >
        <span>{title}</span>
        {right}
      </header>
      {children}
    </section>
  );
}

/**
 * The switch, and what the state means.
 *
 * The switch is disabled for every state where turning it on cannot work, and
 * the reason is shown next to it rather than left for the user to discover. A
 * control that looks available and silently does nothing is the specific
 * failure this component exists to prevent.
 */
export function StatusHeader({
  status,
  busy = false,
  onToggle,
  tokens = defaultTokens,
}: Themed & {
  status: Status;
  busy?: boolean;
  onToggle: (on: boolean) => void;
}) {
  const on = status.state === "bridged";
  const canToggle = status.state === "bridged" || status.state === "available";

  return (
    <Section
      title={t("section.bridge")}
      tokens={tokens}
      right={
        status.uptime_ms !== undefined ? (
          <span data-testid="uptime">{uptime(status.uptime_ms)}</span>
        ) : undefined
      }
    >
      <div style={{ display: "flex", alignItems: "center", gap: tokens.gap }}>
        <button
          type="button"
          role="switch"
          aria-checked={on}
          aria-label={t("switch.label")}
          disabled={!canToggle || busy}
          onClick={() => onToggle(!on)}
          style={{
            width: 44,
            height: 24,
            flex: "0 0 auto",
            borderRadius: 12,
            border: `1px solid ${tokens.border}`,
            background: on ? tokens.accent : tokens.surfaceRaised,
            opacity: canToggle && !busy ? 1 : 0.45,
            cursor: canToggle && !busy ? "pointer" : "not-allowed",
            position: "relative",
            padding: 0,
          }}
        >
          <span
            style={{
              position: "absolute",
              top: 2,
              left: on ? 22 : 2,
              width: 18,
              height: 18,
              borderRadius: 9,
              background: tokens.text,
              transition: "left 120ms ease",
            }}
          />
        </button>
        <strong style={{ fontSize: tokens.fontSize * 1.15 }}>
          {stateLabel(status.state)}
        </strong>
      </div>
      <p style={{ margin: 0, color: tokens.textDim }}>{stateAdvice(status)}</p>
    </Section>
  );
}

/** One label and one number, the unit of everything below. */
function Reading({
  label,
  value,
  hint,
  colour,
  tokens,
}: {
  label: string;
  value: string;
  // Spelled with `| undefined` because the workspace turns on
  // `exactOptionalPropertyTypes`: "may be absent" and "may be present and
  // undefined" are different things, and these are the latter.
  hint?: string | undefined;
  colour?: string | undefined;
  tokens: Tokens;
}) {
  return (
    <div style={{ display: "flex", flexDirection: "column", minWidth: 0 }}>
      <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.85 }}>
        {label}
      </span>
      <span
        style={{
          fontVariantNumeric: "tabular-nums",
          fontSize: tokens.fontSize * 1.25,
          color: colour ?? tokens.text,
        }}
      >
        {value}
      </span>
      {hint ? (
        <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.8 }}>
          {hint}
        </span>
      ) : null}
    </div>
  );
}

/**
 * The numbers that say whether the link is healthy.
 *
 * `rateHz` is passed separately from `telemetry` because the shells show a
 * smoothed value: at ten updates a second the raw rate flickers by twenty Hz and
 * reads as instability that is not there. The unsmoothed number stays in
 * diagnostics, where a bug report wants it.
 */
export function LiveNumbers({
  telemetry,
  rateHz,
  tokens = defaultTokens,
}: Themed & { telemetry: Telemetry | null; rateHz?: number }) {
  if (!telemetry) {
    return (
      <Section title={t("section.link")} tokens={tokens}>
        <p style={{ margin: 0, color: tokens.textDim }}>
          {t("empty.noMeasurement")}
        </p>
      </Section>
    );
  }

  const colour = qualityColour(tokens, telemetry.link);
  return (
    <Section
      title={t("section.link")}
      tokens={tokens}
      right={<span style={{ color: colour }}>{linkLabel(telemetry.link)}</span>}
    >
      <div
        style={{
          display: "grid",
          gridTemplateColumns: "repeat(auto-fit, minmax(88px, 1fr))",
          gap: tokens.gap,
        }}
      >
        <Reading
          label={t("reading.rate")}
          value={formatRate(rateHz ?? telemetry.rate_hz)}
          tokens={tokens}
        />
        <Reading
          label={t("reading.stalls")}
          value={perSecond(telemetry.stalls_per_second)}
          hint={t("reading.stallsHint")}
          colour={telemetry.stalls_per_second > 25 ? tokens.poor : undefined}
          tokens={tokens}
        />
        <Reading
          label={t("reading.gapP99")}
          value={percentile(telemetry.gap_p99_ns)}
          tokens={tokens}
        />
        <Reading
          label={t("reading.bridgeAdded")}
          value={percentile(telemetry.bridge_p99_ns)}
          hint={t("reading.p99")}
          tokens={tokens}
        />
      </div>
    </Section>
  );
}

/**
 * The arrival-interval distribution.
 *
 * Worth drawing rather than reducing to two percentiles because the real link is
 * bimodal — about half the intervals are under 100 µs, the inside of a burst,
 * and the rest are the millisecond gaps between bursts. A p50 alone describes
 * neither, and looks like a fault when it is not one.
 */
export function Distribution({
  telemetry,
  tokens = defaultTokens,
}: Themed & { telemetry: Telemetry | null }) {
  if (!telemetry) return null;
  const bars = distribution(telemetry);
  const peak = Math.max(...bars.map((bar) => bar.share), 0.0001);

  return (
    <Section title={t("section.intervals")} tokens={tokens}>
      <div
        style={{
          display: "flex",
          alignItems: "flex-end",
          gap: 2,
          height: 64,
        }}
      >
        {bars.map((bar) => {
          const label =
            bar.toNs === null
              ? t("chart.barOver", { from: duration(bar.fromNs) })
              : t("chart.barRange", {
                  from: duration(bar.fromNs),
                  to: duration(bar.toNs),
                });
          // The unbounded top bucket is where stalls land, so it is coloured as
          // a fault rather than as one more bar.
          const colour =
            bar.toNs === null && bar.count > 0 ? tokens.poor : tokens.accent;
          return (
            <div
              key={bar.fromNs}
              title={`${label}: ${bar.count}`}
              style={{
                flex: 1,
                minWidth: 2,
                height: `${Math.max(2, (bar.share / peak) * 100)}%`,
                background: colour,
                opacity: bar.count === 0 ? 0.18 : 1,
                borderRadius: 1,
              }}
            />
          );
        })}
      </div>
      <p style={{ margin: 0, color: tokens.textDim, fontSize: tokens.fontSize * 0.85 }}>
        {burstExplanation(burstShare(telemetry))}
      </p>
    </Section>
  );
}

/** A labelled switch row; the same control the header uses, reusable. */
function ToggleRow({
  label,
  hint,
  on,
  disabled,
  onToggle,
  tokens,
  testId,
}: {
  label: string;
  hint?: string | undefined;
  on: boolean;
  disabled: boolean;
  onToggle: (on: boolean) => void;
  tokens: Tokens;
  testId?: string | undefined;
}) {
  return (
    <div style={{ display: "flex", alignItems: "center", gap: tokens.gap }}>
      <button
        type="button"
        role="switch"
        aria-checked={on}
        aria-label={label}
        data-testid={testId}
        disabled={disabled}
        onClick={() => onToggle(!on)}
        style={{
          width: 44,
          height: 24,
          flex: "0 0 auto",
          borderRadius: 12,
          border: `1px solid ${tokens.border}`,
          background: on ? tokens.accent : tokens.surfaceRaised,
          opacity: disabled ? 0.45 : 1,
          cursor: disabled ? "not-allowed" : "pointer",
          position: "relative",
          padding: 0,
        }}
      >
        <span
          style={{
            position: "absolute",
            top: 2,
            left: on ? 22 : 2,
            width: 18,
            height: 18,
            borderRadius: 9,
            background: tokens.text,
            transition: "left 120ms ease",
          }}
        />
      </button>
      <div style={{ display: "flex", flexDirection: "column", minWidth: 0 }}>
        <span>{label}</span>
        {hint ? (
          <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.8 }}>
            {hint}
          </span>
        ) : null}
      </div>
    </div>
  );
}

/**
 * The speaker and microphone switches, and the microphone level meter.
 *
 * The meter is not decoration: a moving bar while the user speaks proves the
 * entire path — handshake, Bluetooth frames, Opus decode and native USB
 * capture — which no status line can.
 */
export function AudioSection({
  audio,
  bridged,
  micLevel = 0,
  busy = false,
  onSpeaker,
  onMic,
  onBuffer,
  onTrim,
  onResetTrim,
  onSelfTest,
  testing = false,
  tokens = defaultTokens,
}: Themed & {
  audio: AudioStatus;
  bridged: boolean;
  micLevel?: number;
  busy?: boolean;
  onSpeaker: (on: boolean) => void;
  onMic: (on: boolean) => void;
  onBuffer?: (len: number) => void;
  onTrim?: (channel: AudioTrimChannel, millibels: number) => void;
  onResetTrim?: () => void;
  onSelfTest?: (what: { tone: boolean; rumble: boolean }) => void;
  testing?: boolean;
}) {
  return (
    <Section title={t("section.audio")} tokens={tokens}>
      {!bridged ? (
        <p style={{ margin: 0, color: tokens.textDim }}>{t("audio.idle")}</p>
      ) : null}
      <ToggleRow
        label={t("audio.speaker")}
        hint={t("audio.speakerHint")}
        on={audio.speaker}
        disabled={busy}
        onToggle={onSpeaker}
        tokens={tokens}
        testId="audio-speaker"
      />
      <ToggleRow
        label={t("audio.mic")}
        hint={t("audio.micHint")}
        on={audio.mic}
        disabled={busy}
        onToggle={onMic}
        tokens={tokens}
        testId="audio-mic"
      />
      {onBuffer ? (
        <label
          style={{ display: "flex", flexDirection: "column", gap: tokens.gap / 2 }}
        >
          <span style={{ display: "flex", justifyContent: "space-between" }}>
            <span>{t("audio.buffer")}</span>
            <span style={{ color: tokens.textDim }}>
              {t("audio.bufferUnit", { value: audio.buffer_len })}
            </span>
          </span>
          <input
            type="range"
            min={16}
            max={255}
            step={1}
            value={audio.buffer_len}
            disabled={busy}
            data-testid="audio-buffer"
            onChange={(event) => onBuffer(Number(event.target.value))}
            style={{ width: "100%" }}
          />
          <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.85 }}>
            {t("audio.bufferHint")}
          </span>
        </label>
      ) : null}
      {onTrim ? (
        <details data-testid="audio-trim">
          <summary style={{ cursor: "pointer" }}>{t("audio.trim")}</summary>
          <div
            style={{
              display: "flex",
              flexDirection: "column",
              gap: tokens.gap,
              marginTop: tokens.gap,
            }}
          >
            <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.85 }}>
              {t("audio.trimHint")}
            </span>
            {(
              [
                ["speaker_left_mb", "audio.trimSpeakerLeft"],
                ["speaker_right_mb", "audio.trimSpeakerRight"],
                ["haptics_left_mb", "audio.trimHapticsLeft"],
                ["haptics_right_mb", "audio.trimHapticsRight"],
                ["microphone_mb", "audio.trimMicrophone"],
              ] as const
            ).map(([channel, label]) => {
              const millibels = audio.trim[channel];
              const decibels = millibels / 100;
              const linear = 10 ** (millibels / 2_000);
              return (
                <label
                  key={channel}
                  style={{ display: "flex", flexDirection: "column", gap: tokens.gap / 3 }}
                >
                  <span style={{ display: "flex", justifyContent: "space-between" }}>
                    <span>{t(label)}</span>
                    <span style={{ color: tokens.textDim }}>
                      {decibels > 0 ? "+" : ""}
                      {decibels.toFixed(2)} dB · {linear.toFixed(2)}×
                    </span>
                  </span>
                  <input
                    type="range"
                    min={audio.trim.min_mb}
                    max={audio.trim.max_mb}
                    step={audio.trim.step_mb}
                    value={millibels}
                    disabled={busy}
                    data-testid={`audio-trim-${channel}`}
                    onChange={(event) => onTrim(channel, Number(event.target.value))}
                    style={{ width: "100%" }}
                  />
                </label>
              );
            })}
            {onResetTrim ? (
              <button
                type="button"
                data-testid="audio-trim-reset"
                disabled={
                  busy ||
                  (audio.trim.speaker_left_mb === 0 &&
                    audio.trim.speaker_right_mb === 0 &&
                    audio.trim.haptics_left_mb === 0 &&
                    audio.trim.haptics_right_mb === 0 &&
                    audio.trim.microphone_mb === 0)
                }
                onClick={onResetTrim}
                style={{
                  padding: `${tokens.gap / 2}px ${tokens.gap}px`,
                  borderRadius: tokens.radius,
                  border: `1px solid ${tokens.surfaceRaised}`,
                  background: tokens.surfaceRaised,
                  color: tokens.text,
                }}
              >
                {t("audio.trimReset")}
              </button>
            ) : null}
          </div>
        </details>
      ) : null}
      {onSelfTest ? (
        <div style={{ display: "flex", flexDirection: "column", gap: tokens.gap / 2 }}>
          <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.85 }}>
            {t("audio.testHint")}
          </span>
          <div style={{ display: "flex", gap: tokens.gap, flexWrap: "wrap" }}>
            {(
              [
                ["audio-test-tone", "audio.testTone", { tone: true, rumble: false }],
                ["audio-test-rumble", "audio.testRumble", { tone: false, rumble: true }],
                ["audio-test-both", "audio.testBoth", { tone: true, rumble: true }],
              ] as const
            ).map(([testId, key, what]) => (
              <button
                key={testId}
                type="button"
                data-testid={testId}
                disabled={busy || !bridged || testing}
                onClick={() => onSelfTest({ ...what })}
                style={{
                  flex: "1 1 auto",
                  padding: `${tokens.gap / 2}px ${tokens.gap}px`,
                  borderRadius: tokens.radius,
                  border: `1px solid ${tokens.surfaceRaised}`,
                  background: tokens.surfaceRaised,
                  color: tokens.text,
                  fontSize: tokens.fontSize * 0.9,
                  cursor: bridged && !testing ? "pointer" : "default",
                }}
              >
                {testing ? t("audio.testRunning") : t(key)}
              </button>
            ))}
          </div>
        </div>
      ) : null}
      {bridged && audio.mic ? (
        <div style={{ display: "flex", alignItems: "center", gap: tokens.gap }}>
          <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.85 }}>
            {t("audio.level")}
          </span>
          <div
            data-testid="mic-meter"
            style={{
              flex: 1,
              height: 6,
              borderRadius: 3,
              background: tokens.surfaceRaised,
              overflow: "hidden",
            }}
          >
            <div
              style={{
                width: `${Math.round(Math.min(1, micLevel) * 100)}%`,
                height: "100%",
                background: micLevel > 0.02 ? tokens.good : tokens.textDim,
                transition: "width 80ms linear",
              }}
            />
          </div>
        </div>
      ) : null}
    </Section>
  );
}

/**
 * What someone pastes into a bug report.
 *
 * Selectable text rather than a chart, collapsed by default because it is the
 * one thing here nobody looks at until something is wrong.
 */
export function Diagnostics({
  status,
  telemetry,
  connection,
  daemonVersion,
  tokens = defaultTokens,
}: Themed & {
  status: Status;
  telemetry: Telemetry | null;
  connection: Connection;
  daemonVersion: number;
}) {
  const rows: [string, string][] = [
    [t("diagnostics.state"), status.state],
    [t("diagnostics.connection"), connection.kind],
    [t("diagnostics.protocol"), String(daemonVersion)],
  ];
  if (status.hidraw) rows.push([t("diagnostics.hidraw"), status.hidraw]);
  if (status.real_mac) rows.push([t("diagnostics.controller"), status.real_mac]);
  if (status.virtual_mac) {
    rows.push([t("diagnostics.virtualDevice"), status.virtual_mac]);
  }
  if (telemetry) {
    rows.push(
      [t("diagnostics.rate"), rateExact(telemetry.rate_hz)],
      [t("diagnostics.gapP50"), percentile(telemetry.gap_p50_ns)],
      [t("diagnostics.gapP99"), percentile(telemetry.gap_p99_ns)],
      [t("diagnostics.gapMax"), duration(telemetry.gap_max_ns)],
      [t("diagnostics.bridgeP50"), percentile(telemetry.bridge_p50_ns)],
      [t("diagnostics.bridgeP99"), percentile(telemetry.bridge_p99_ns)],
      [t("diagnostics.bridgeMax"), duration(telemetry.bridge_max_ns)],
      [t("diagnostics.stalls"), perSecond(telemetry.stalls_per_second, 2)],
      [t("diagnostics.reports"), String(telemetry.reports)],
      [t("diagnostics.micFrames"), String(telemetry.mic_frames)],
      [t("diagnostics.outputReports"), String(telemetry.output_reports)],
      [t("diagnostics.speakerFrames"), String(telemetry.speaker_frames)],
      [t("diagnostics.micDecoded"), String(telemetry.mic_decoded)],
      [t("diagnostics.audioErrors"), String(telemetry.audio_errors)],
      [t("diagnostics.errors"), String(telemetry.errors)],
    );
  }

  return (
    <details style={{ ...base(tokens) }}>
      <summary style={{ cursor: "pointer", color: tokens.textDim }}>
        {t("section.diagnostics")}
      </summary>
      <pre
        data-testid="diagnostics"
        style={{
          margin: `${tokens.gap}px 0 0`,
          padding: tokens.gap,
          background: tokens.surfaceRaised,
          border: `1px solid ${tokens.border}`,
          borderRadius: tokens.radius,
          fontSize: tokens.fontSize * 0.85,
          whiteSpace: "pre-wrap",
          userSelect: "text",
        }}
      >
        {rows.map(([key, value]) => `${key.padEnd(16)}${value}`).join("\n")}
      </pre>
    </details>
  );
}

/**
 * Shown only when the daemon cannot be reached or cannot be understood.
 *
 * The two cases are kept apart because the fix is different: one is "start the
 * daemon", the other is "one of these two halves needs updating".
 */
export function ConnectionNotice({
  connection,
  tokens = defaultTokens,
}: Themed & { connection: Connection }) {
  if (connection.kind === "connected") return null;

  const message =
    connection.kind === "connecting"
      ? t("connection.connecting")
      : connection.kind === "incompatible"
        ? t("connection.incompatible", {
            theirs: connection.theirs,
            ours: connection.ours,
          })
        : t("connection.unreachable");

  return (
    <div
      role="status"
      style={{
        ...base(tokens),
        background: tokens.surfaceRaised,
        border: `1px solid ${connection.kind === "incompatible" ? tokens.poor : tokens.border}`,
        borderRadius: tokens.radius,
        padding: tokens.gap * 1.5,
        color: tokens.textDim,
      }}
    >
      {message}
    </div>
  );
}
