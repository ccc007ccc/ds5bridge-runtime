import {
  Focusable,
  ToggleField,
} from "@decky/ui";
import { useState } from "react";
import {
  FaChartLine,
  FaCogs,
  FaDownload,
  FaGamepad,
  FaPlay,
  FaStop,
  FaSyncAlt,
  FaTachometerAlt,
  FaTools,
  FaTrashAlt,
  FaUndo,
  FaVolumeUp,
  FaWrench,
} from "react-icons/fa";

import type { BootstrapController, Bridge } from "@ds5bridge/components";
import {
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  PROTOCOL_VERSION,
  duration,
  linkLabel,
  percentile,
  perSecond,
  rate,
  rateExact,
  stateAdvice,
  stateLabel,
  t,
  uptime,
  type AudioTrimChannel,
  type LifecycleStatus,
  type SettingsScope,
} from "@ds5bridge/core";

import {
  ActionItem,
  Choice,
  NavigationItem,
  Notice,
  PageBack,
  PageSection,
  Rows,
  Slider,
  confirmAction,
} from "./common.js";

type Page = "overview" | "input" | "audio" | "calibration" | "system" | "diagnostics";

function signed(value: number): string {
  return `${value > 0 ? "+" : ""}${Math.round(value)}%`;
}

function trimValue(value: number): string {
  const db = value / 100;
  return `${db > 0 ? "+" : ""}${db.toFixed(2)} dB`;
}

function short(value: string | null | undefined): string {
  return value ? value.slice(0, 12) : "-";
}

function capabilityReason(reason: string | undefined): string | undefined {
  return reason ? t(`system.reason.${reason}`) : undefined;
}

function candidateDiagnostic(candidate: LifecycleStatus["candidates"]["selected"]): string {
  return [candidate.state, candidate.origin, candidate.manifest_sha256, candidate.reason]
    .filter(Boolean)
    .join(" ");
}

function releaseDiagnostic(release: LifecycleStatus["release"]): string {
  return [
    release.state,
    release.release_tag,
    release.manifest_sha256,
    release.index_sha256,
    release.reason,
  ]
    .filter(Boolean)
    .join(" ");
}

function inputUsesDefaults(bridge: Bridge): boolean {
  const { input, controller } = bridge.status;
  return (
    input.poll_mode === DEFAULT_INPUT_STATUS.poll_mode &&
    controller.rumble_intensity_adjustment ===
      DEFAULT_CONTROLLER_STATUS.rumble_intensity_adjustment &&
    controller.haptics_intensity_adjustment ===
      DEFAULT_CONTROLLER_STATUS.haptics_intensity_adjustment &&
    controller.trigger_intensity_adjustment ===
      DEFAULT_CONTROLLER_STATUS.trigger_intensity_adjustment &&
    controller.idle_disconnect_minutes ===
      DEFAULT_CONTROLLER_STATUS.idle_disconnect_minutes
  );
}

function audioUsesDefaults(bridge: Bridge): boolean {
  const audio = bridge.status.audio;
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

function Header({ bridge }: { bridge: Bridge }) {
  const tone = bridge.status.state === "bridged" ? "good" : bridge.status.state === "blocked" ? "bad" : "warn";
  return (
    <div className="ds5b-header">
      <div className="ds5b-brand">
        <div className="ds5b-brand-mark" aria-hidden="true"><FaGamepad /></div>
        <div>
          <div className="ds5b-title">{t("app.title")}</div>
          <div className="ds5b-subtitle">{t("app.subtitle")}</div>
        </div>
      </div>
      <span className={`ds5b-badge ds5b-badge--${tone}`}>
        {stateLabel(bridge.status.state)}
      </span>
    </div>
  );
}

function ConnectionState({
  bridge,
  bootstrap,
  openSystem,
}: {
  bridge: Bridge;
  bootstrap?: BootstrapController;
  openSystem: () => void;
}) {
  if (bridge.connection.kind === "connected") return null;
  if (bootstrap?.phase === "error") {
    return (
      <PageSection title={t("bootstrap.title")}>
        <Notice tone="bad">
          {t("bootstrap.error")}
          {bootstrap.error ? <code className="ds5b-code">{bootstrap.error}</code> : null}
        </Notice>
        <ActionItem
          label={t("bootstrap.retry")}
          icon={<FaSyncAlt aria-hidden="true" />}
          onClick={bootstrap.refresh}
          testId="bootstrap-retry"
        />
        <NavigationItem
          label={t("decky.integration")}
          description={t("decky.integrationDescription")}
          icon={<FaWrench aria-hidden="true" />}
          onClick={openSystem}
          testId="page-system-bootstrap"
        />
      </PageSection>
    );
  }
  const message =
    bridge.connection.kind === "connecting"
      ? t("connection.connecting")
      : bridge.connection.kind === "incompatible"
        ? t("connection.incompatible", {
            theirs: bridge.connection.theirs,
            ours: bridge.connection.ours,
          })
        : t("connection.unreachable");
  return <Notice tone={bridge.connection.kind === "incompatible" ? "bad" : "warn"}>{message}</Notice>;
}

function Overview({
  bridge,
  bootstrap,
  navigate,
}: {
  bridge: Bridge;
  bootstrap?: BootstrapController;
  navigate: (page: Page) => void;
}) {
  const telemetry = bridge.telemetry;
  const canToggle = bridge.status.state === "available" || bridge.status.state === "bridged";
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-overview">
      <Header bridge={bridge} />
      <ConnectionState bridge={bridge} {...(bootstrap ? { bootstrap } : {})} openSystem={() => navigate("system")} />
      {bridge.lastError ? <Notice tone="bad">{bridge.lastError}</Notice> : null}
      <PageSection title={t("section.bridge")}>
        <ToggleField
          label={t("switch.label")}
          description={stateAdvice(bridge.status)}
          checked={bridge.status.state === "bridged"}
          disabled={!canToggle || bridge.busy}
          onChange={bridge.toggle}
        />
        {bridge.status.uptime_ms !== undefined ? (
          <div className="ds5b-helper">{uptime(bridge.status.uptime_ms)}</div>
        ) : null}
      </PageSection>
      <PageSection title={t("section.link")}>
        {telemetry ? (
          <div className="ds5b-stats">
            <div className="ds5b-stat">
              <div className="ds5b-stat-label">{t("reading.rate")}</div>
              <div className="ds5b-stat-value">{rate(bridge.rateHz)}</div>
            </div>
            <div className="ds5b-stat">
              <div className="ds5b-stat-label">{t("section.link")}</div>
              <div className="ds5b-stat-value">{linkLabel(telemetry.link)}</div>
            </div>
            <div className="ds5b-stat">
              <div className="ds5b-stat-label">{t("reading.stalls")}</div>
              <div className="ds5b-stat-value">{perSecond(telemetry.stalls_per_second)}</div>
            </div>
            <div className="ds5b-stat">
              <div className="ds5b-stat-label">{t("reading.gapP99")}</div>
              <div className="ds5b-stat-value">{percentile(telemetry.gap_p99_ns)}</div>
            </div>
          </div>
        ) : <div className="ds5b-helper">{t("empty.noMeasurement")}</div>}
      </PageSection>
      <PageSection title={t("decky.settings")}>
        <NavigationItem
          label={t("nav.input")}
          description={t("decky.inputDescription")}
          icon={<FaTachometerAlt aria-hidden="true" />}
          onClick={() => navigate("input")}
          testId="page-input"
        />
        <NavigationItem
          label={t("nav.audio")}
          description={t("decky.audioDescription")}
          icon={<FaVolumeUp aria-hidden="true" />}
          onClick={() => navigate("audio")}
          testId="page-audio"
        />
        <NavigationItem
          label={t("nav.system")}
          description={t("decky.systemDescription")}
          icon={<FaCogs aria-hidden="true" />}
          onClick={() => navigate("system")}
          testId="page-system"
        />
        <NavigationItem
          label={t("nav.diagnostics")}
          description={t("decky.diagnosticsDescription")}
          icon={<FaChartLine aria-hidden="true" />}
          onClick={() => navigate("diagnostics")}
          testId="page-diagnostics"
        />
      </PageSection>
    </div>
  );
}

function RestoreDefaults({
  scope,
  disabled,
  bridge,
}: {
  scope: SettingsScope;
  disabled: boolean;
  bridge: Bridge;
}) {
  return (
    <ActionItem
      label={t("defaults.action")}
      description={t(`defaults.hint.${scope}`)}
      icon={<FaUndo aria-hidden="true" />}
      disabled={disabled}
      testId={`${scope}-reset-defaults`}
      onClick={() => confirmAction({
        title: t("defaults.action"),
        description: t(`defaults.confirm.${scope}`),
        confirmLabel: t("defaults.confirmAction"),
        onConfirm: () => bridge.resetSettings(scope),
      })}
    />
  );
}

function InputPage({ bridge, onBack }: { bridge: Bridge; onBack: () => void }) {
  const controller = bridge.status.controller;
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-input-content">
      <PageBack onBack={onBack} />
      <PageSection title={t("section.input")}>
        <Choice
          label={t("input.polling")}
          description={t("input.pollingHint")}
          value={bridge.status.input.poll_mode}
          choices={bridge.status.input.poll_mode_choices}
          choiceLabel={(mode) => mode === "realtime" ? t("input.realtime") : `${mode} Hz`}
          onChange={bridge.setPollMode}
          disabled={bridge.busy}
          testId="input-poll-mode"
        />
      </PageSection>
      <PageSection title={t("controller.response")}>
        <Slider
          label={t("controller.rumbleIntensity")}
          description={t("controller.rumbleIntensityHint")}
          value={controller.rumble_intensity_adjustment}
          min={controller.intensity_adjustment_min}
          max={controller.intensity_adjustment_max}
          step={controller.intensity_adjustment_step}
          resetValue={0}
          format={signed}
          onCommit={bridge.setRumbleIntensityAdjustment}
          disabled={bridge.busy}
          testId="controller-rumble-intensity"
        />
        <Slider
          label={t("controller.hapticsIntensity")}
          description={t("controller.hapticsIntensityHint")}
          value={controller.haptics_intensity_adjustment}
          min={controller.intensity_adjustment_min}
          max={controller.intensity_adjustment_max}
          step={controller.intensity_adjustment_step}
          resetValue={0}
          format={signed}
          onCommit={bridge.setHapticsIntensityAdjustment}
          disabled={bridge.busy}
          testId="controller-haptics-intensity"
        />
        <Slider
          label={t("controller.triggerIntensity")}
          description={t("controller.triggerIntensityHint")}
          value={controller.trigger_intensity_adjustment}
          min={controller.intensity_adjustment_min}
          max={controller.intensity_adjustment_max}
          step={controller.intensity_adjustment_step}
          resetValue={0}
          format={signed}
          onCommit={bridge.setTriggerIntensityAdjustment}
          disabled={bridge.busy}
          testId="controller-trigger-intensity"
        />
      </PageSection>
      <PageSection title={t("controller.power")}>
        <Slider
          label={t("controller.idleDisconnect")}
          description={t("controller.idleDisconnectHint")}
          value={controller.idle_disconnect_minutes}
          min={controller.idle_disconnect_min_minutes}
          max={controller.idle_disconnect_max_minutes}
          step={controller.idle_disconnect_step_minutes}
          resetValue={0}
          format={(value) => value === 0 ? t("value.off") : t("controller.idleMinutes", { value })}
          onCommit={bridge.setIdleDisconnect}
          disabled={bridge.busy}
          testId="controller-idle-disconnect"
        />
      </PageSection>
      <PageSection>
        <RestoreDefaults
          scope="input"
          disabled={bridge.busy || bridge.connection.kind !== "connected" || inputUsesDefaults(bridge)}
          bridge={bridge}
        />
      </PageSection>
    </div>
  );
}

function AudioPage({
  bridge,
  onBack,
  openCalibration,
}: {
  bridge: Bridge;
  onBack: () => void;
  openCalibration: () => void;
}) {
  const audio = bridge.status.audio;
  const active = bridge.status.state === "bridged";
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-audio-content">
      <PageBack onBack={onBack} />
      {!active ? <Notice>{t("audio.idle")}</Notice> : null}
      <PageSection title={t("audio.routing")}>
        <Choice
          label={t("audio.outputRoute")}
          description={t("audio.outputRouteHint")}
          value={audio.output_route}
          choices={audio.output_route_choices}
          choiceLabel={(route) => t(`audio.outputRouteChoice.${route}`)}
          onChange={bridge.setOutputRoute}
          disabled={bridge.busy}
          testId="audio-output-route"
        />
        <ToggleField
          label={t("audio.haptics")}
          description={t("audio.hapticsHint")}
          checked={audio.haptics}
          disabled={bridge.busy}
          onChange={bridge.setHaptics}
        />
        <ToggleField
          label={t("audio.mic")}
          description={t("audio.micHint")}
          checked={audio.mic}
          disabled={bridge.busy}
          onChange={bridge.setMic}
        />
        <Choice
          label={t("audio.microphoneSource")}
          description={t("audio.microphoneSourceHint")}
          value={audio.microphone_source}
          choices={audio.microphone_source_choices}
          choiceLabel={(source) => t(`audio.microphoneSourceChoice.${source}`)}
          onChange={bridge.setMicrophoneSource}
          disabled={bridge.busy}
          testId="audio-microphone-source"
        />
        {active && audio.mic && audio.microphone_source !== "off" ? (
          <div>
            <div className="ds5b-helper">{t("audio.level")}</div>
            <div className="ds5b-meter" data-testid="mic-meter">
              <span style={{ width: `${Math.round(Math.min(1, bridge.telemetry?.mic_level ?? 0) * 100)}%` }} />
            </div>
          </div>
        ) : null}
      </PageSection>
      <PageSection title={t("audio.hardware")}>
        <Slider
          label={t("audio.speakerHardwareGain")}
          description={t("audio.speakerHardwareGainHint")}
          value={audio.speaker_hardware_gain}
          min={0}
          max={audio.speaker_hardware_gain_max}
          step={1}
          resetValue={0}
          format={(value) => value === 0 ? t("value.automatic") : t("audio.hardwareGainLevel", { value, max: audio.speaker_hardware_gain_max })}
          onCommit={bridge.setSpeakerHardwareGain}
          disabled={bridge.busy}
          testId="audio-speaker-hardware-gain"
        />
      </PageSection>
      <PageSection title={t("audio.timing")}>
        <Slider
          label={t("audio.buffer")}
          description={t("audio.bufferHint")}
          value={audio.buffer_len}
          min={audio.buffer_len_min}
          max={audio.buffer_len_max}
          step={1}
          resetValue={DEFAULT_AUDIO_STATUS.buffer_len}
          format={(value) => t("audio.bufferUnit", { value })}
          onCommit={bridge.setBuffer}
          disabled={bridge.busy}
          testId="audio-buffer"
        />
        <Slider
          label={t("audio.interval")}
          description={t("audio.intervalHint")}
          value={audio.interval_us}
          min={audio.interval_us_min}
          max={audio.interval_us_max}
          step={1}
          resetValue={DEFAULT_AUDIO_STATUS.interval_us}
          format={(value) => t("audio.intervalUnit", { value: (value / 1000).toFixed(3) })}
          onCommit={bridge.setAudioInterval}
          disabled={bridge.busy}
          testId="audio-interval"
        />
        <NavigationItem
          label={t("audio.trim")}
          description={t("audio.trimHint")}
          icon={<FaWrench aria-hidden="true" />}
          onClick={openCalibration}
          testId="page-calibration"
        />
      </PageSection>
      <PageSection title={t("audio.test")}>
        <div className="ds5b-helper">{t("audio.testHint")}</div>
        {([
          ["audio-test-tone", "audio.testTone", { tone: true, rumble: false }],
          ["audio-test-rumble", "audio.testRumble", { tone: false, rumble: true }],
          ["audio-test-both", "audio.testBoth", { tone: true, rumble: true }],
        ] as const).map(([testId, label, what]) => (
          <ActionItem
            key={testId}
            label={bridge.testing ? t("audio.testRunning") : t(label)}
            icon={<FaPlay aria-hidden="true" />}
            disabled={bridge.busy || !active || bridge.testing}
            onClick={() => bridge.selfTest({ ...what })}
            testId={testId}
          />
        ))}
      </PageSection>
      <PageSection>
        <RestoreDefaults
          scope="audio"
          disabled={bridge.busy || bridge.connection.kind !== "connected" || audioUsesDefaults(bridge)}
          bridge={bridge}
        />
      </PageSection>
    </div>
  );
}

const trimChannels: Array<[AudioTrimChannel, string]> = [
  ["speaker_left_mb", "audio.trimSpeakerLeft"],
  ["speaker_right_mb", "audio.trimSpeakerRight"],
  ["haptics_left_mb", "audio.trimHapticsLeft"],
  ["haptics_right_mb", "audio.trimHapticsRight"],
  ["microphone_mb", "audio.trimMicrophone"],
];

function CalibrationPage({ bridge, onBack }: { bridge: Bridge; onBack: () => void }) {
  const trim = bridge.status.audio.trim;
  const atUnity = trimChannels.every(([channel]) => trim[channel] === 0);
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-calibration-content">
      <PageBack onBack={onBack} />
      <Notice>{t("audio.trimHint")}</Notice>
      <PageSection title={t("audio.trim")}>
        {trimChannels.map(([channel, label]) => (
          <Slider
            key={channel}
            label={t(label)}
            description={t("audio.trimValue", {
              decibels: trimValue(trim[channel]).replace(" dB", ""),
              linear: (10 ** (trim[channel] / 2000)).toFixed(2),
            })}
            value={trim[channel]}
            min={trim.min_mb}
            max={trim.max_mb}
            step={trim.step_mb}
            resetValue={0}
            format={trimValue}
            onCommit={(value) => bridge.setTrim(channel, value)}
            disabled={bridge.busy}
            testId={`audio-trim-${channel}`}
          />
        ))}
        <ActionItem
          label={t("audio.trimReset")}
          icon={<FaUndo aria-hidden="true" />}
          disabled={bridge.busy || atUnity}
          onClick={bridge.resetTrim}
          testId="audio-trim-reset"
        />
      </PageSection>
    </div>
  );
}

function SystemSummary({ system }: { system: LifecycleStatus }) {
  const platform = system.platform;
  return (
    <Rows rows={[
      [t("diagnostics.systemState"), t(`system.state.${system.state}`)],
      [t("system.distribution"), platform ? `${platform.distribution.name}${platform.distribution.version_id ? ` ${platform.distribution.version_id}` : ""}` : t("system.unavailable")],
      [t("system.kernel"), platform?.target.kernel_release ?? t("system.unavailable")],
      [t("system.security"), platform ? t(`system.unsigned.${platform.security.unsigned_module_policy}`) : t("system.unavailable")],
      [t("system.release"), t(`system.releaseState.${system.release.state}`)],
      [t("system.ownership"), t(`system.ownershipState.${system.bundle.ownership.state}`)],
      [t("system.candidate.selected"), t(`system.candidateState.${system.candidates.selected.state}`)],
      [t("system.candidate.lastKnownGood"), t(`system.candidateState.${system.candidates.last_known_good.state}`)],
      [t("system.job.label"), t(`system.job.state.${system.job.state}`)],
    ]} />
  );
}

function KernelActions({ bridge }: { bridge: Bridge }) {
  const system = bridge.status.system;
  const operationBusy = bridge.busy || system.job.state === "running";
  const loaded = system.bundle.ownership.current_boot_recorded;
  const actions = [
    ["system-refresh", t("system.action.refresh"), FaSyncAlt, system.actions.refresh_platform, bridge.refreshSystem, undefined],
    ["system-install", t("system.action.install"), FaDownload, system.actions.install_prebuilt, bridge.installKernel, undefined],
    ["system-build", t("system.action.build"), FaTools, system.actions.build_local, bridge.buildKernel, "build"],
    ["system-load", loaded ? t("system.action.unload") : t("system.action.load"), loaded ? FaStop : FaPlay, loaded ? system.actions.unload : system.actions.load, loaded ? bridge.unloadKernel : bridge.loadKernel, undefined],
    ["system-remove", t("system.action.remove"), FaTrashAlt, system.actions.remove, bridge.removeKernel, "remove"],
  ] as const;
  return (
    <>
      {actions.map(([testId, label, Icon, capability, run, confirm]) => (
        <ActionItem
          key={testId}
          label={label}
          description={capabilityReason(capability.reason)}
          icon={<Icon aria-hidden="true" />}
          disabled={operationBusy || !capability.available}
          destructive={confirm === "remove"}
          testId={testId}
          onClick={() => confirm
            ? confirmAction({
                title: label,
                description: t(`system.confirm.${confirm}`),
                confirmLabel: t("system.confirmAction"),
                destructive: confirm === "remove",
                onConfirm: run,
              })
            : run()}
        />
      ))}
    </>
  );
}

function confirmationList(intro: string, keys: string[]) {
  return (
    <div>
      <p>{intro}</p>
      <ul>{keys.map((key) => <li key={key}>{t(key)}</li>)}</ul>
    </div>
  );
}

function Integration({ bootstrap }: { bootstrap?: BootstrapController }) {
  if (!bootstrap) return null;
  const status = bootstrap.status;
  const busy = ["checking", "installing", "activating", "removing", "purging"].includes(bootstrap.phase);
  if (bootstrap.phase === "error") {
    return (
      <>
        <Notice tone="bad">
          {t("bootstrap.error")}
          {bootstrap.error ? <code className="ds5b-code">{bootstrap.error}</code> : null}
        </Notice>
        <ActionItem label={t("bootstrap.retry")} icon={<FaSyncAlt />} onClick={bootstrap.refresh} testId="bootstrap-maintenance-retry" />
      </>
    );
  }
  if (!status) {
    return <Notice>{t("bootstrap.checking")}</Notice>;
  }
  const installAction = status.installed && status.update_available ? "update" : "install";
  return (
    <>
      <Notice tone={status.installed ? "good" : "warn"}>
        {status.installed
          ? t("bootstrap.maintenance.installed", { release: short(status.current_release) })
          : status.removed && status.retained_state
            ? t("bootstrap.maintenance.removed")
            : status.purged
              ? t("bootstrap.maintenance.purged")
              : t("bootstrap.maintenance.notInstalled")}
        <div>{t("bootstrap.package", { version: status.package_version })}</div>
      </Notice>
      {(!status.installed || status.update_available) ? (
        <ActionItem
          label={t(`bootstrap.action.${installAction}`)}
          icon={<FaDownload />}
          disabled={busy}
          testId="bootstrap-install"
          onClick={() => confirmAction({
            title: t(`bootstrap.action.${installAction}`),
            description: confirmationList(t("bootstrap.confirm"), [
              "bootstrap.change.versioned",
              "bootstrap.change.service",
              "bootstrap.change.audio",
              "bootstrap.change.noStart",
            ]),
            confirmLabel: t(`bootstrap.action.confirm.${installAction}`),
            onConfirm: bootstrap.install,
          })}
        />
      ) : null}
      {status.installed && (status.activation_required || !status.daemon_running) ? (
        <ActionItem
          label={t("bootstrap.action.activate")}
          description={t("bootstrap.activation")}
          icon={<FaPlay />}
          disabled={busy}
          testId="bootstrap-activate"
          onClick={() => confirmAction({
            title: t("bootstrap.action.activate"),
            description: confirmationList(t("bootstrap.activationConfirm"), [
              "bootstrap.activationChange.bluetooth",
              "bootstrap.activationChange.service",
              "bootstrap.activationChange.module",
            ]),
            confirmLabel: t("bootstrap.action.confirm.activate"),
            destructive: true,
            onConfirm: bootstrap.activate,
          })}
        />
      ) : null}
      {status.installed ? (
        <ActionItem
          label={t("bootstrap.action.remove")}
          description={status.remove_blocked_reason ? t(`bootstrap.maintenance.blocked.${status.remove_blocked_reason}`) : undefined}
          icon={<FaTrashAlt />}
          disabled={busy || !status.remove_available}
          destructive
          testId="bootstrap-remove"
          onClick={() => confirmAction({
            title: t("bootstrap.action.remove"),
            description: confirmationList(t("bootstrap.maintenance.confirm"), [
              "bootstrap.maintenance.change.daemon",
              "bootstrap.maintenance.change.files",
              "bootstrap.maintenance.change.bluetooth",
              "bootstrap.maintenance.change.retain",
            ]),
            confirmLabel: t("bootstrap.action.confirm.remove"),
            destructive: true,
            onConfirm: bootstrap.remove,
          })}
        />
      ) : null}
      {status.retained_state ? (
        <ActionItem
          label={t("bootstrap.action.purge")}
          description={status.purge_blocked_reason ? t(`bootstrap.maintenance.purgeBlocked.${status.purge_blocked_reason}`) : undefined}
          icon={<FaTrashAlt />}
          disabled={busy || !status.purge_available}
          destructive
          testId="bootstrap-purge"
          onClick={() => confirmAction({
            title: t("bootstrap.action.purge"),
            description: confirmationList(t("bootstrap.maintenance.purgeConfirm"), [
              "bootstrap.maintenance.purgeChange.versions",
              "bootstrap.maintenance.purgeChange.settings",
              "bootstrap.maintenance.purgeChange.kernel",
              "bootstrap.maintenance.purgeChange.safety",
            ]),
            confirmLabel: t("bootstrap.action.confirm.purge"),
            destructive: true,
            onConfirm: bootstrap.purge,
          })}
        />
      ) : null}
      {status.retained_data.length ? (
        <div className="ds5b-helper">{t("bootstrap.maintenance.retainedData", { data: status.retained_data.join(", ") })}</div>
      ) : null}
      {status.purge_error ? <code className="ds5b-code">{status.purge_error}</code> : null}
      {[...status.runtime_residue, ...status.integration_residue].map((path) => (
        <code className="ds5b-code" key={path}>{path}</code>
      ))}
      <ActionItem
        label={t("bootstrap.maintenance.refresh")}
        icon={<FaSyncAlt />}
        disabled={busy}
        onClick={bootstrap.refresh}
        testId="bootstrap-maintenance-refresh"
      />
    </>
  );
}

function SystemPage({
  bridge,
  bootstrap,
  onBack,
}: {
  bridge: Bridge;
  bootstrap?: BootstrapController;
  onBack: () => void;
}) {
  const system = bridge.status.system;
  const operationBusy = bridge.busy || system.job.state === "running";
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-system-content">
      <PageBack onBack={onBack} />
      {bridge.lastError ? <Notice tone="bad">{bridge.lastError}</Notice> : null}
      {system.platform_error || system.settings_error ? (
        <Notice tone="bad">{system.platform_error ?? system.settings_error}</Notice>
      ) : null}
      <PageSection title={t("section.system")}>
        <SystemSummary system={system} />
      </PageSection>
      <PageSection title={t("system.modules")}>
        {system.bundle.modules.length ? (
          <Rows rows={system.bundle.modules.map((module) => [
            module.name,
            `${module.loaded ? "loaded" : "missing"} ${t("system.abi", { actual: module.actual_abi ?? "-", expected: module.expected_abis.join("/") })}`,
          ])} />
        ) : <div className="ds5b-helper">{t("system.modulesUnknown")}</div>}
        {system.bundle.ownership.reason ? (
          <Notice tone="bad">{t(`system.ownershipReason.${system.bundle.ownership.reason}`)}</Notice>
        ) : null}
      </PageSection>
      <PageSection title={t("system.loadingPolicy")}>
        <Choice
          label={t("system.loadingPolicy")}
          {...(system.applies_when_idle ? { description: t("system.appliesWhenIdle") } : {})}
          value={system.load_policy}
          choices={system.load_policy_choices}
          choiceLabel={(policy) => t(`system.policy.${policy}`)}
          onChange={bridge.setLoadPolicy}
          disabled={operationBusy || !system.actions.set_load_policy.available}
          testId="system-load-policy"
        />
      </PageSection>
      <PageSection title={t("decky.kernelActions")}>
        <KernelActions bridge={bridge} />
        <RestoreDefaults
          scope="system"
          disabled={operationBusy || bridge.connection.kind !== "connected" || !system.actions.set_load_policy.available || system.load_policy === "startup"}
          bridge={bridge}
        />
      </PageSection>
      <PageSection title={t("bootstrap.maintenance.title")}>
        <Integration {...(bootstrap ? { bootstrap } : {})} />
      </PageSection>
    </div>
  );
}

function DiagnosticsPage({ bridge, onBack }: { bridge: Bridge; onBack: () => void }) {
  const { status, telemetry, connection } = bridge;
  const system = status.system;
  const rows: Array<[string, string]> = [
    [t("diagnostics.state"), status.state],
    [t("diagnostics.systemState"), system.state],
    [t("diagnostics.connection"), connection.kind],
    [t("diagnostics.protocol"), String(PROTOCOL_VERSION)],
    [t("diagnostics.loadPolicy"), system.load_policy],
    [t("diagnostics.release"), releaseDiagnostic(system.release)],
    [t("diagnostics.moduleOwnership"), system.bundle.ownership.state],
    [t("diagnostics.selectedCandidate"), candidateDiagnostic(system.candidates.selected)],
    [t("diagnostics.knownGoodCandidate"), candidateDiagnostic(system.candidates.last_known_good)],
    [t("diagnostics.kernelJob"), [
      `id=${system.job.id}`,
      system.job.state,
      system.job.kind,
      system.job.manifest_sha256,
      system.job.reason,
    ].filter(Boolean).join(" ")],
    [t("diagnostics.pollMode"), status.input.poll_mode === "realtime" ? t("input.realtime") : `${status.input.poll_mode} Hz`],
    [t("diagnostics.rumbleIntensity"), signed(status.controller.rumble_intensity_adjustment)],
    [t("diagnostics.hapticsIntensity"), signed(status.controller.haptics_intensity_adjustment)],
    [t("diagnostics.triggerIntensity"), signed(status.controller.trigger_intensity_adjustment)],
    [t("diagnostics.idleDisconnect"), `${status.controller.idle_disconnect_minutes} min`],
    [t("diagnostics.outputRoute"), status.audio.output_route],
    [t("diagnostics.haptics"), String(status.audio.haptics)],
    [t("diagnostics.microphone"), String(status.audio.mic)],
    [t("diagnostics.microphoneSource"), status.audio.microphone_source],
    [t("diagnostics.speakerHardwareGain"), String(status.audio.speaker_hardware_gain)],
    [t("diagnostics.audioBuffer"), String(status.audio.buffer_len)],
    [t("diagnostics.audioInterval"), `${status.audio.interval_us} us`],
  ];
  if (system.bundle.ownership.manifest_sha256) {
    rows.push([t("diagnostics.moduleManifest"), system.bundle.ownership.manifest_sha256]);
  }
  if (system.bundle.ownership.detail) {
    rows.push([t("diagnostics.moduleOwnershipDetail"), system.bundle.ownership.detail]);
  }
  if (system.candidates.selected.detail) {
    rows.push([t("diagnostics.selectedCandidateDetail"), system.candidates.selected.detail]);
  }
  if (system.candidates.last_known_good.detail) {
    rows.push([t("diagnostics.knownGoodCandidateDetail"), system.candidates.last_known_good.detail]);
  }
  if (system.job.detail) rows.push([t("diagnostics.kernelJobDetail"), system.job.detail]);
  if (system.release.detail) rows.push([t("diagnostics.releaseDetail"), system.release.detail]);
  if (system.platform) {
    rows.push(
      [t("diagnostics.provider"), system.platform.provider],
      [t("diagnostics.kernel"), system.platform.target.kernel_release],
      [t("diagnostics.architecture"), system.platform.target.architecture],
      [t("diagnostics.unsignedPolicy"), system.platform.security.unsigned_module_policy],
      [t("diagnostics.buildReadiness"), system.platform.build.readiness],
    );
  }
  for (const module of system.bundle.modules) {
    rows.push([
      module.name,
      [
        module.loaded ? "loaded" : "missing",
        module.version,
        `abi=${module.actual_abi ?? "-"}`,
        `expected=${module.expected_abis.join("/")}`,
        module.reason,
      ].filter(Boolean).join(" "),
    ]);
  }
  if (status.hidraw) rows.push([t("diagnostics.hidraw"), status.hidraw]);
  if (status.real_mac) rows.push([t("diagnostics.controller"), status.real_mac]);
  if (status.virtual_mac) rows.push([t("diagnostics.virtualDevice"), status.virtual_mac]);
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
      [t("diagnostics.errors"), String(telemetry.errors)],
      [t("diagnostics.speakerFrames"), String(telemetry.speaker_frames)],
      [t("diagnostics.micDecoded"), String(telemetry.mic_decoded)],
      [t("diagnostics.audioErrors"), String(telemetry.audio_errors)],
    );
  }
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-diagnostics-content">
      <PageBack onBack={onBack} />
      <PageSection title={t("section.diagnostics")}>
        <Rows rows={rows} />
      </PageSection>
    </div>
  );
}

function Subpage({ children, onBack }: { children: React.ReactNode; onBack: () => void }) {
  return (
    <Focusable
      flow-children="column"
      onCancelButton={(event) => {
        event.stopPropagation();
        onBack();
      }}
    >
      {children}
    </Focusable>
  );
}

export function DeckyPanel({
  bridge,
  bootstrap,
}: {
  bridge: Bridge;
  bootstrap?: BootstrapController;
}) {
  const [page, setPage] = useState<Page>("overview");
  if (page === "overview") {
    return <Overview bridge={bridge} {...(bootstrap ? { bootstrap } : {})} navigate={setPage} />;
  }
  const parent = page === "calibration" ? "audio" : "overview";
  const back = () => setPage(parent);
  return (
    <Subpage onBack={back}>
      {page === "input" ? <InputPage bridge={bridge} onBack={back} /> : null}
      {page === "audio" ? <AudioPage bridge={bridge} onBack={back} openCalibration={() => setPage("calibration")} /> : null}
      {page === "calibration" ? <CalibrationPage bridge={bridge} onBack={back} /> : null}
      {page === "system" ? <SystemPage bridge={bridge} {...(bootstrap ? { bootstrap } : {})} onBack={back} /> : null}
      {page === "diagnostics" ? <DiagnosticsPage bridge={bridge} onBack={back} /> : null}
    </Subpage>
  );
}
