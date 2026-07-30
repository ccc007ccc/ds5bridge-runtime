import { useState, type CSSProperties } from "react";
import {
  FaChartLine,
  FaCogs,
  FaGamepad,
  FaTachometerAlt,
  FaVolumeUp,
} from "react-icons/fa";

import {
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  PROTOCOL_VERSION,
  stateLabel,
  t,
  type SettingsScope,
  type Status,
} from "@ds5bridge/core";

import {
  AudioSection,
  ControllerSection,
  ConnectionNotice,
  Diagnostics,
  Distribution,
  InputSection,
  LiveNumbers,
  StatusHeader,
  SystemSection,
} from "./panel.js";
import {
  BootstrapMaintenance,
  BootstrapNotice,
  type BootstrapController,
} from "./bootstrap.js";
import { defaultTokens, type Tokens } from "./tokens.js";
import type { Bridge } from "./useBridge.js";
import { ActionButton } from "./controls.js";

type Page = "overview" | "input" | "audio" | "system" | "diagnostics";

const pages = [
  ["overview", "nav.overview", FaGamepad],
  ["input", "nav.input", FaTachometerAlt],
  ["audio", "nav.audio", FaVolumeUp],
  ["system", "nav.system", FaCogs],
  ["diagnostics", "nav.diagnostics", FaChartLine],
] as const;

function inputUsesDefaults(status: Status): boolean {
  return (
    status.input.poll_mode === DEFAULT_INPUT_STATUS.poll_mode &&
    status.controller.rumble_intensity_adjustment ===
      DEFAULT_CONTROLLER_STATUS.rumble_intensity_adjustment &&
    status.controller.haptics_intensity_adjustment ===
      DEFAULT_CONTROLLER_STATUS.haptics_intensity_adjustment &&
    status.controller.trigger_intensity_adjustment ===
      DEFAULT_CONTROLLER_STATUS.trigger_intensity_adjustment &&
    status.controller.idle_disconnect_minutes ===
      DEFAULT_CONTROLLER_STATUS.idle_disconnect_minutes
  );
}

function audioUsesDefaults(status: Status): boolean {
  const audio = status.audio;
  const defaults = DEFAULT_AUDIO_STATUS;
  return (
    audio.output_route === defaults.output_route &&
    audio.haptics === defaults.haptics &&
    audio.mic === defaults.mic &&
    audio.microphone_source === defaults.microphone_source &&
    audio.speaker_hardware_gain === defaults.speaker_hardware_gain &&
    audio.buffer_len === defaults.buffer_len &&
    audio.interval_us === defaults.interval_us &&
    audio.trim.speaker_left_mb === defaults.trim.speaker_left_mb &&
    audio.trim.speaker_right_mb === defaults.trim.speaker_right_mb &&
    audio.trim.haptics_left_mb === defaults.trim.haptics_left_mb &&
    audio.trim.haptics_right_mb === defaults.trim.haptics_right_mb &&
    audio.trim.microphone_mb === defaults.trim.microphone_mb
  );
}

function RestoreDefaults({
  scope,
  disabled,
  onReset,
  tokens,
}: {
  scope: SettingsScope;
  disabled: boolean;
  onReset: () => void;
  tokens: Tokens;
}) {
  const [confirming, setConfirming] = useState(false);
  return (
    <section
      style={{
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap / 2,
        padding: tokens.gap,
        border: `1px solid ${tokens.border}`,
        borderRadius: tokens.radius,
        background: tokens.surface,
      }}
    >
      <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.84 }}>
        {t(`defaults.hint.${scope}`)}
      </span>
      {confirming ? (
        <>
          <span>{t(`defaults.confirm.${scope}`)}</span>
          <div style={{ display: "flex", flexWrap: "wrap", gap: tokens.gap / 2 }}>
            <ActionButton
              testId={`${scope}-reset-defaults-confirm`}
              disabled={disabled}
              onClick={() => {
                onReset();
                setConfirming(false);
              }}
            >
              {t("defaults.confirmAction")}
            </ActionButton>
            <ActionButton
              testId={`${scope}-reset-defaults-cancel`}
              onClick={() => setConfirming(false)}
            >
              {t("defaults.cancelAction")}
            </ActionButton>
          </div>
        </>
      ) : (
        <ActionButton
          testId={`${scope}-reset-defaults`}
          disabled={disabled}
          onClick={() => setConfirming(true)}
          style={{
            minHeight: 38,
            padding: `${tokens.gap / 2}px ${tokens.gap}px`,
            borderRadius: tokens.radius,
            border: `1px solid ${tokens.border}`,
            background: tokens.surfaceRaised,
            color: tokens.text,
          }}
        >
          {t("defaults.action")}
        </ActionButton>
      )}
    </section>
  );
}

export function BridgePanel({
  bridge,
  bootstrap,
  layout = "compact",
  tokens = defaultTokens,
}: {
  bridge: Bridge;
  bootstrap?: BootstrapController | undefined;
  layout?: "compact" | "wide";
  tokens?: Tokens;
}) {
  const [page, setPage] = useState<Page>("overview");
  const columns: CSSProperties =
    layout === "wide"
      ? {
          display: "grid",
          gridTemplateColumns: "repeat(auto-fit, minmax(320px, 1fr))",
          gap: tokens.gap * 1.5,
          alignItems: "start",
        }
      : { display: "flex", flexDirection: "column", gap: tokens.gap };

  return (
    <div
      style={{
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap * 1.25,
        color: tokens.text,
        minWidth: 0,
      }}
    >
      <header
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: tokens.gap,
          padding: `${tokens.gap / 2}px 2px`,
          minWidth: 0,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: tokens.gap, minWidth: 0 }}>
          <span
            aria-hidden="true"
            style={{
              width: 32,
              height: 32,
              flex: "0 0 auto",
              display: "grid",
              placeItems: "center",
              borderRadius: tokens.radius,
              color: tokens.accent,
              background: tokens.surfaceRaised,
              border: `1px solid ${tokens.border}`,
            }}
          >
            <FaGamepad size={17} />
          </span>
          <span style={{ minWidth: 0 }}>
            <strong style={{ display: "block", fontSize: tokens.fontSize * 1.2 }}>
              {t("app.title")}
            </strong>
            <span
              style={{
                display: "block",
                color: tokens.textDim,
                fontSize: tokens.fontSize * 0.8,
                overflowWrap: "anywhere",
              }}
            >
              {t("app.subtitle")}
            </span>
          </span>
        </div>
        <span
          style={{
            flex: "0 1 auto",
            color: bridge.status.state === "bridged" ? tokens.good : tokens.textDim,
            fontSize: tokens.fontSize * 0.82,
            textAlign: "right",
          }}
        >
          {stateLabel(bridge.status.state)}
        </span>
      </header>

      {bridge.connection.kind === "unreachable" && bootstrap ? (
        <BootstrapNotice bootstrap={bootstrap} tokens={tokens} />
      ) : (
        <ConnectionNotice connection={bridge.connection} tokens={tokens} />
      )}

      <nav
        role="tablist"
        aria-label={t("app.title")}
        style={{
          display: "grid",
          gridTemplateColumns: "repeat(5, minmax(0, 1fr))",
          gap: 2,
          padding: 2,
          borderRadius: tokens.radius,
          background: tokens.surfaceRaised,
          border: `1px solid ${tokens.border}`,
        }}
      >
        {pages.map(([id, label, Icon]) => {
          const selected = page === id;
          return (
            <ActionButton
              key={id}
              role="tab"
              ariaSelected={selected}
              testId={`page-${id}`}
              onClick={() => setPage(id)}
              style={{
                minWidth: 0,
                minHeight: 56,
                display: "flex",
                flexDirection: "column",
                alignItems: "center",
                justifyContent: "center",
                gap: 3,
                padding: "4px 2px",
                borderRadius: Math.max(2, tokens.radius - 2),
                border: selected ? `1px solid ${tokens.accent}` : "1px solid transparent",
                background: selected ? tokens.surface : "transparent",
                color: selected ? tokens.text : tokens.textDim,
                fontSize: tokens.fontSize * 0.74,
                lineHeight: 1.1,
                cursor: "pointer",
              }}
            >
              <Icon aria-hidden="true" size={14} />
              <span style={{ maxWidth: "100%", overflowWrap: "anywhere" }}>{t(label)}</span>
            </ActionButton>
          );
        })}
      </nav>

      {page === "overview" ? (
        <div style={columns} role="tabpanel">
          <StatusHeader
            status={bridge.status}
            busy={bridge.busy}
            onToggle={bridge.toggle}
            tokens={tokens}
          />
          <LiveNumbers
            telemetry={bridge.telemetry}
            rateHz={bridge.rateHz}
            tokens={tokens}
          />
        </div>
      ) : null}

      {page === "input" ? (
        <div style={{ display: "flex", flexDirection: "column", gap: tokens.gap }} role="tabpanel">
          <div style={columns}>
            <InputSection
              input={bridge.status.input}
              busy={bridge.busy}
              onPollMode={bridge.setPollMode}
              tokens={tokens}
            />
            <ControllerSection
              controller={bridge.status.controller}
              busy={bridge.busy}
              onRumbleIntensityAdjustment={bridge.setRumbleIntensityAdjustment}
              onHapticsIntensityAdjustment={bridge.setHapticsIntensityAdjustment}
              onTriggerIntensityAdjustment={bridge.setTriggerIntensityAdjustment}
              onIdleDisconnect={bridge.setIdleDisconnect}
              tokens={tokens}
            />
            <LiveNumbers
              telemetry={bridge.telemetry}
              rateHz={bridge.rateHz}
              tokens={tokens}
            />
          </div>
          <Distribution telemetry={bridge.telemetry} tokens={tokens} />
          <RestoreDefaults
            scope="input"
            disabled={
              bridge.busy ||
              bridge.connection.kind !== "connected" ||
              inputUsesDefaults(bridge.status)
            }
            onReset={() => bridge.resetSettings("input")}
            tokens={tokens}
          />
        </div>
      ) : null}

      {page === "audio" ? (
        <div
          role="tabpanel"
          style={{ display: "flex", flexDirection: "column", gap: tokens.gap }}
        >
          <AudioSection
            audio={bridge.status.audio}
            bridged={bridge.status.state === "bridged"}
            micLevel={bridge.telemetry?.mic_level ?? 0}
            busy={bridge.busy}
            onOutputRoute={bridge.setOutputRoute}
            onHaptics={bridge.setHaptics}
            onMic={bridge.setMic}
            onMicrophoneSource={bridge.setMicrophoneSource}
            onSpeakerHardwareGain={bridge.setSpeakerHardwareGain}
            onBuffer={bridge.setBuffer}
            onInterval={bridge.setAudioInterval}
            onTrim={bridge.setTrim}
            onResetTrim={bridge.resetTrim}
            onSelfTest={bridge.selfTest}
            testing={bridge.testing}
            tokens={tokens}
          />
          <RestoreDefaults
            scope="audio"
            disabled={
              bridge.busy ||
              bridge.connection.kind !== "connected" ||
              audioUsesDefaults(bridge.status)
            }
            onReset={() => bridge.resetSettings("audio")}
            tokens={tokens}
          />
        </div>
      ) : null}

      {page === "system" ? (
        <div
          role="tabpanel"
          style={{ display: "flex", flexDirection: "column", gap: tokens.gap }}
        >
          <SystemSection
            system={bridge.status.system}
            busy={bridge.busy}
            onRefresh={bridge.refreshSystem}
            onLoadPolicy={bridge.setLoadPolicy}
            onInstall={bridge.installKernel}
            onBuild={bridge.buildKernel}
            onLoad={bridge.loadKernel}
            onUnload={bridge.unloadKernel}
            onRemove={bridge.removeKernel}
            tokens={tokens}
          />
          <RestoreDefaults
            scope="system"
            disabled={
              bridge.busy ||
              bridge.connection.kind !== "connected" ||
              !bridge.status.system.actions.set_load_policy.available ||
              bridge.status.system.load_policy === "startup"
            }
            onReset={() => bridge.resetSettings("system")}
            tokens={tokens}
          />
          {bootstrap ? (
            <BootstrapMaintenance bootstrap={bootstrap} tokens={tokens} />
          ) : null}
        </div>
      ) : null}

      {page === "diagnostics" ? (
        <div role="tabpanel">
          <Diagnostics
            status={bridge.status}
            telemetry={bridge.telemetry}
            connection={bridge.connection}
            daemonVersion={PROTOCOL_VERSION}
            expanded
            tokens={tokens}
          />
        </div>
      ) : null}

      {bridge.lastError ? (
        <p
          role="alert"
          style={{
            margin: 0,
            padding: tokens.gap,
            color: tokens.poor,
            background: tokens.surfaceRaised,
            borderLeft: `3px solid ${tokens.poor}`,
            borderRadius: Math.max(2, tokens.radius - 2),
            overflowWrap: "anywhere",
          }}
        >
          {bridge.lastError}
        </p>
      ) : null}
    </div>
  );
}
