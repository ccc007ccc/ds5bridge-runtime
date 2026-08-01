import {
  Focusable,
  ProgressBarWithInfo,
  SteamSpinner,
  ToggleField,
} from "@decky/ui";
import { useEffect, useRef, useState } from "react";
import {
  FaChartLine,
  FaChevronDown,
  FaChevronUp,
  FaCogs,
  FaDownload,
  FaGamepad,
  FaPlay,
  FaStop,
  FaSyncAlt,
  FaTachometerAlt,
  FaTrashAlt,
  FaUndo,
  FaVolumeUp,
} from "react-icons/fa";

import {
  bootstrapCompletionMessage,
  bootstrapInstallAction,
  bootstrapOperationMessage,
  retryBootstrapOperation,
  type BootstrapController,
  type Bridge,
} from "@ds5bridge/components";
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
  tOptional,
  uptime,
  type AudioTrimChannel,
  type LifecycleJobStatus,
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
} from "./common.js";

type Page = "overview" | "input" | "audio" | "system" | "diagnostics";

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
  return reason ? tOptional(`system.reason.${reason}`) ?? reason : undefined;
}

function ownershipReason(system: LifecycleStatus): string | undefined {
  return system.bundle.ownership.reason
    ? t(`system.ownershipReason.${system.bundle.ownership.reason}`)
    : undefined;
}

function moduleRuntimeBlockMessage(system: LifecycleStatus): string {
  return (
    ownershipReason(system) ??
    capabilityReason(system.actions.load.reason) ??
    t("system.reason.module_runtime_not_empty")
  );
}

function candidateDiagnostic(candidate: LifecycleStatus["candidates"]["selected"]): string {
  const origin = candidate.origin ? t(`system.origin.${candidate.origin}`) : undefined;
  return [candidate.state, origin, candidate.manifest_sha256, candidate.reason]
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
  const connected = bridge.connection.kind === "connected";
  const tone = !connected
    ? bridge.connection.kind === "incompatible" ? "bad" : "warn"
    : bridge.status.state === "bridged" ? "good" : bridge.status.state === "blocked" ? "bad" : "warn";
  const label = connected
    ? stateLabel(bridge.status.state)
    : t(`connection.badge.${bridge.connection.kind}`);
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
        {label}
      </span>
    </div>
  );
}

function ConnectionState({ bridge, bootstrap }: { bridge: Bridge; bootstrap?: BootstrapController }) {
  if (bridge.connection.kind === "connected") return null;
  const bootstrapExplainsConnection = bootstrap && (
    bootstrap.phase === "error" ||
    bootstrap.phase === "checking" ||
    bootstrap.phase === "installing" ||
    bootstrap.phase === "starting" ||
    bootstrap.phase === "completing" ||
    !bootstrap.status?.installed ||
    bootstrap.status.daemon_start_required ||
    !bootstrap.status.daemon_running
  );
  if (bootstrapExplainsConnection) return null;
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

function bootstrapReadyForKernel(bootstrap: BootstrapController | undefined): boolean {
  return !bootstrap || (
    bootstrap.phase === "ready" &&
    bootstrap.status?.installed === true &&
    !bootstrap.status.update_available &&
    bootstrap.status.daemon_running &&
    !bootstrap.status.daemon_start_required
  );
}

function BootstrapOperationProgress({ bootstrap }: { bootstrap: BootstrapController }) {
  const operation = bootstrap.operation;
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (operation?.state !== "running") return undefined;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [operation?.state, operation?.startedAtMs]);
  if (operation?.state !== "running") return null;
  return (
    <Notice testId="bootstrap-progress">
      <SteamSpinner background="transparent" /> {bootstrapOperationMessage(operation)}
      <div className="ds5b-helper">{elapsed(operation.startedAtMs, now)}</div>
    </Notice>
  );
}

function BootstrapReadyNotice({ bootstrap }: { bootstrap: BootstrapController }) {
  const status = bootstrap.status;
  if (!status) return null;
  const operation = bootstrap.operation;
  return (
    <Notice tone="good" testId="bootstrap-ready">
      {operation?.state === "succeeded"
        ? bootstrapCompletionMessage(operation)
        : t("bootstrap.ready", { version: status.package_version })}
    </Notice>
  );
}

function BootstrapPrimary({
  bootstrap,
  kernelReady,
  bridgeActive,
  kernelOperationRunning,
}: {
  bootstrap?: BootstrapController;
  kernelReady: boolean;
  bridgeActive: boolean;
  kernelOperationRunning: boolean;
}) {
  const [confirmation, setConfirmation] = useState<"install" | "setup" | null>(null);
  useEffect(() => {
    if (bootstrap?.phase === "ready") setConfirmation(null);
  }, [bootstrap?.phase]);
  if (!bootstrap) return null;
  if (bootstrap.phase === "checking" || bootstrap.phase === "idle") {
    return (
      <PageSection title={t("bootstrap.title")}>
        <Notice><SteamSpinner background="transparent" /> {t("bootstrap.checking")}</Notice>
      </PageSection>
    );
  }
  if (bootstrap.phase === "error") {
    return (
      <PageSection title={t("bootstrap.title")}>
        <Notice tone="bad">
          {t("bootstrap.error")}
          {bootstrap.error ? <code className="ds5b-code">{bootstrap.error}</code> : null}
        </Notice>
        <ActionItem
          label={bootstrap.operation?.state === "failed"
            ? t("bootstrap.retryOperation")
            : t("bootstrap.retry")}
          icon={<FaSyncAlt aria-hidden="true" />}
          onClick={() => retryBootstrapOperation(bootstrap)}
          testId="bootstrap-retry"
        />
      </PageSection>
    );
  }
  const status = bootstrap.status;
  if (!status) return null;
  const busy =
    bootstrap.phase === "installing" ||
    bootstrap.phase === "starting" ||
    bootstrap.phase === "completing";
  const actionBlocked = busy || kernelOperationRunning;
  if (!status.installed || status.update_available) {
    const action = bootstrapInstallAction(status);
    const changes = [
      "bootstrap.change.versioned",
      "bootstrap.change.service",
      "bootstrap.change.audio",
      "bootstrap.change.startsService",
      ...(action === "update" ? [
        "bootstrap.change.updateStopsBridge",
        "bootstrap.change.updateRequiresSetup",
      ] : []),
      ...(action === "repair" ? [
        "bootstrap.change.repairStopsBridge",
        "bootstrap.change.repairRequiresSetup",
      ] : []),
    ];
    return (
      <PageSection title={t("bootstrap.title")}>
        {bootstrap.operation?.state === "running" ? (
          <BootstrapOperationProgress bootstrap={bootstrap} />
        ) : null}
        <Notice tone={action === "install" ? "bad" : "warn"}>
          {action === "repair"
            ? t("bootstrap.damaged", { release: short(status.current_release) })
            : status.installed
            ? t("bootstrap.installed")
            : t("bootstrap.missing")}
          <div>{t("bootstrap.package", { version: status.package_version })}</div>
        </Notice>
        {confirmation === "install" ? (
          <>
            <Notice>
              {t("bootstrap.confirm")}
              <ul>{changes.map((key) => <li key={key}>{t(key)}</li>)}</ul>
            </Notice>
            <ActionItem
              label={busy
                ? bootstrap.operation
                  ? bootstrapOperationMessage(bootstrap.operation)
                  : t(`bootstrap.progress.${action}`, { version: status.package_version })
                : t(`bootstrap.action.confirm.${action}`)}
              icon={action === "install"
                ? <FaDownload aria-hidden="true" />
                : <FaSyncAlt aria-hidden="true" />}
              disabled={actionBlocked}
              testId="bootstrap-confirm"
              onClick={bootstrap.install}
            />
            <ActionItem
              label={t("bootstrap.action.cancel")}
              disabled={busy}
              testId="bootstrap-cancel"
              onClick={() => setConfirmation(null)}
            />
          </>
        ) : (
          <ActionItem
            label={t(`bootstrap.action.${action}`)}
            description={t(
              action === "repair"
                ? "bootstrap.overview.repairHint"
                : action === "update"
                  ? "bootstrap.overview.updateHint"
                  : "bootstrap.overview.installHint",
            )}
            icon={action === "install"
              ? <FaDownload aria-hidden="true" />
              : <FaSyncAlt aria-hidden="true" />}
            disabled={actionBlocked}
            testId={`bootstrap-${action}`}
            onClick={() => setConfirmation("install")}
          />
        )}
      </PageSection>
    );
  }
  if (status.daemon_start_required || !status.daemon_running) {
    return (
      <PageSection title={t("bootstrap.title")}>
        {bootstrap.operation?.state === "running" ? (
          <BootstrapOperationProgress bootstrap={bootstrap} />
        ) : null}
        <Notice>{t("bootstrap.recovery")}</Notice>
        <ActionItem
          label={busy && bootstrap.operation
            ? bootstrapOperationMessage(bootstrap.operation)
            : t("bootstrap.action.start")}
          description={t("bootstrap.overview.startHint")}
          icon={<FaPlay aria-hidden="true" />}
          disabled={actionBlocked}
          testId="bootstrap-start"
          onClick={bootstrap.start}
        />
      </PageSection>
    );
  }
  if (kernelReady && status.integration_activation_required) {
    return (
      <PageSection title={t("bootstrap.setup.title")}>
        {bootstrap.operation?.state === "succeeded" ? (
          <BootstrapReadyNotice bootstrap={bootstrap} />
        ) : null}
        {bootstrap.operation?.state === "running" ? (
          <BootstrapOperationProgress bootstrap={bootstrap} />
        ) : null}
        <Notice tone="warn">{t("bootstrap.setup.required")}</Notice>
        {confirmation === "setup" ? (
          <>
            <Notice tone="bad">
              {t("bootstrap.setup.confirm")}
              <ul>{[
                "bootstrap.setup.change.wireplumber",
                "bootstrap.setup.change.bluetooth",
                "bootstrap.setup.change.reconnect",
              ].map((key) => <li key={key}>{t(key)}</li>)}</ul>
            </Notice>
            <ActionItem
              label={busy
                ? bootstrap.operation
                  ? bootstrapOperationMessage(bootstrap.operation)
                  : t("bootstrap.progress.completeSetup", { version: status.package_version })
                : t("bootstrap.action.confirm.completeSetup")}
              icon={<FaSyncAlt aria-hidden="true" />}
              disabled={actionBlocked}
              destructive
              testId="bootstrap-setup-confirm"
              onClick={bootstrap.completeSetup}
            />
            <ActionItem
              label={t("bootstrap.action.cancel")}
              disabled={busy}
              testId="bootstrap-setup-cancel"
              onClick={() => setConfirmation(null)}
            />
          </>
        ) : (
          <ActionItem
            label={t("bootstrap.action.completeSetup")}
            description={t("bootstrap.overview.setupHint")}
            icon={<FaSyncAlt aria-hidden="true" />}
            disabled={actionBlocked}
            testId="bootstrap-complete-setup"
            onClick={() => setConfirmation("setup")}
          />
        )}
      </PageSection>
    );
  }
  if (kernelReady && status.integration_active && status.setup_completed && !bridgeActive) {
    return (
      <PageSection title={t("bootstrap.setup.title")}>
        <BootstrapReadyNotice bootstrap={bootstrap} />
        <Notice tone="good">{t("bootstrap.setup.completed")}</Notice>
      </PageSection>
    );
  }
  return (
    <PageSection title={t("bootstrap.title")}>
      <BootstrapReadyNotice bootstrap={bootstrap} />
    </PageSection>
  );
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
  const telemetry = bridge.status.state === "bridged" && (bridge.telemetry?.reports ?? 0) > 0
    ? bridge.telemetry
    : null;
  const system = bridge.status.system;
  const modulesLoaded = system.module_phase === "loaded";
  const userspaceReady = bootstrapReadyForKernel(bootstrap);
  const integrationReady = userspaceReady && (
    !bootstrap || bootstrap.status?.integration_active === true
  );
  const operationBusy =
    bridge.connection.kind !== "connected" ||
    bridge.busy ||
    bridge.lifecycleSubmitting !== null ||
    system.job.state === "running";
  const canToggle = bridge.status.state === "available" || bridge.status.state === "bridged";
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-overview">
      <Header bridge={bridge} />
      <BootstrapPrimary
        {...(bootstrap ? { bootstrap } : {})}
        kernelReady={modulesLoaded}
        bridgeActive={bridge.status.state === "bridged"}
        kernelOperationRunning={
          bridge.lifecycleSubmitting !== null || system.job.state === "running"
        }
      />
      <ConnectionState bridge={bridge} {...(bootstrap ? { bootstrap } : {})} />
      {system.developer_mode ? (
        <Notice tone="warn" testId="overview-developer-mode">
          {t("system.developer.active", { stage: system.minimum_implementation_stage })}
        </Notice>
      ) : null}
      {bridge.lastError ? <Notice tone="bad">{bridge.lastError}</Notice> : null}
      {system.job.state !== "idle" ? <JobProgress job={system.job} /> : null}
      {userspaceReady && !modulesLoaded ? (
        <PageSection title={t("nav.system")}>
          <Notice tone={system.module_phase === "recovery_required" ? "bad" : "warn"}>
            {t(`system.phase.${system.module_phase}`)}
          </Notice>
          <NavigationItem
            label={t("system.action.manageModules")}
            description={t("system.action.manageModulesHint")}
            icon={<FaCogs aria-hidden="true" />}
            onClick={() => navigate("system")}
            testId="overview-open-modules"
          />
        </PageSection>
      ) : null}
      {modulesLoaded && integrationReady ? <PageSection title={t("section.bridge")}>
          <ToggleField
            label={t("switch.label")}
            description={stateAdvice(bridge.status)}
            checked={bridge.status.state === "bridged"}
            disabled={!canToggle || operationBusy}
            onChange={bridge.toggle}
          />
        {!canToggle ? (
          <div className="ds5b-helper">{stateAdvice(bridge.status)}</div>
        ) : null}
        {bridge.status.uptime_ms !== undefined ? (
          <div className="ds5b-helper">{uptime(bridge.status.uptime_ms)}</div>
        ) : null}
      </PageSection> : null}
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
  const [confirming, setConfirming] = useState(false);
  if (confirming) {
    return (
      <>
        <Notice>{t(`defaults.confirm.${scope}`)}</Notice>
        <ActionItem
          label={t("defaults.confirmAction")}
          icon={<FaUndo aria-hidden="true" />}
          disabled={disabled}
          testId={`${scope}-reset-defaults-confirm`}
          onClick={() => {
            bridge.resetSettings(scope);
            setConfirming(false);
          }}
        />
        <ActionItem
          label={t("defaults.cancelAction")}
          testId={`${scope}-reset-defaults-cancel`}
          onClick={() => setConfirming(false)}
        />
      </>
    );
  }
  return (
    <ActionItem
      label={t("defaults.action")}
      description={t(`defaults.hint.${scope}`)}
      icon={<FaUndo aria-hidden="true" />}
      disabled={disabled}
      testId={`${scope}-reset-defaults`}
      onClick={() => setConfirming(true)}
    />
  );
}

function InputPage({ bridge, onBack }: { bridge: Bridge; onBack: () => void }) {
  const controller = bridge.status.controller;
  const controlsDisabled = bridge.busy || bridge.connection.kind !== "connected";
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-input-content">
      <PageBack onBack={onBack} />
      <ConnectionState bridge={bridge} />
      {bridge.lastError ? <Notice tone="bad">{bridge.lastError}</Notice> : null}
      <PageSection title={t("section.input")}>
        <Choice
          label={t("input.polling")}
          description={t("input.pollingHint")}
          value={bridge.status.input.poll_mode}
          choices={bridge.status.input.poll_mode_choices}
          choiceLabel={(mode) => mode === "realtime" ? t("input.realtime") : `${mode} Hz`}
          onChange={bridge.setPollMode}
          disabled={controlsDisabled}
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
          disabled={controlsDisabled}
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
          disabled={controlsDisabled}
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
          disabled={controlsDisabled}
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
          disabled={controlsDisabled}
          testId="controller-idle-disconnect"
        />
      </PageSection>
      <PageSection>
        <RestoreDefaults
          scope="input"
          disabled={controlsDisabled || inputUsesDefaults(bridge)}
          bridge={bridge}
        />
      </PageSection>
    </div>
  );
}

function AudioPage({
  bridge,
  onBack,
}: {
  bridge: Bridge;
  onBack: () => void;
}) {
  const audio = bridge.status.audio;
  const active = bridge.status.state === "bridged";
  const controlsDisabled = bridge.busy || bridge.connection.kind !== "connected";
  const atUnity = trimChannels.every(([channel]) => audio.trim[channel] === 0);
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-audio-content">
      <PageBack onBack={onBack} />
      <ConnectionState bridge={bridge} />
      {bridge.lastError ? <Notice tone="bad">{bridge.lastError}</Notice> : null}
      {!active ? <Notice>{t("audio.idle")}</Notice> : null}
      <PageSection title={t("audio.routing")}>
        <Choice
          label={t("audio.outputRoute")}
          description={t("audio.outputRouteHint")}
          value={audio.output_route}
          choices={audio.output_route_choices}
          choiceLabel={(route) => t(`audio.outputRouteChoice.${route}`)}
          onChange={bridge.setOutputRoute}
          disabled={controlsDisabled}
          testId="audio-output-route"
        />
        <ToggleField
          label={t("audio.haptics")}
          description={t("audio.hapticsHint")}
          checked={audio.haptics}
          disabled={controlsDisabled}
          onChange={bridge.setHaptics}
        />
        <ToggleField
          label={t("audio.mic")}
          description={t("audio.micHint")}
          checked={audio.mic}
          disabled={controlsDisabled}
          onChange={bridge.setMic}
        />
        <Choice
          label={t("audio.microphoneSource")}
          description={t("audio.microphoneSourceHint")}
          value={audio.microphone_source}
          choices={audio.microphone_source_choices}
          choiceLabel={(source) => t(`audio.microphoneSourceChoice.${source}`)}
          onChange={bridge.setMicrophoneSource}
          disabled={controlsDisabled}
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
          disabled={controlsDisabled}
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
          disabled={controlsDisabled}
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
          disabled={controlsDisabled}
          testId="audio-interval"
        />
      </PageSection>
      <PageSection title={t("audio.trim")}>
        <Notice>{t("audio.trimHint")}</Notice>
        {trimChannels.map(([channel, label]) => (
          <Slider
            key={channel}
            label={t(label)}
            description={t("audio.trimValue", {
              decibels: trimValue(audio.trim[channel]).replace(" dB", ""),
              linear: (10 ** (audio.trim[channel] / 2000)).toFixed(2),
            })}
            value={audio.trim[channel]}
            min={audio.trim.min_mb}
            max={audio.trim.max_mb}
            step={audio.trim.step_mb}
            resetValue={0}
            format={trimValue}
            onCommit={(value) => bridge.setTrim(channel, value)}
            disabled={controlsDisabled}
            testId={`audio-trim-${channel}`}
          />
        ))}
        <ActionItem
          label={t("audio.trimReset")}
          icon={<FaUndo aria-hidden="true" />}
          disabled={controlsDisabled || atUnity}
          onClick={bridge.resetTrim}
          testId="audio-trim-reset"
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
            disabled={controlsDisabled || !active || bridge.testing}
            onClick={() => bridge.selfTest({ ...what })}
            testId={testId}
          />
        ))}
      </PageSection>
      <PageSection>
        <RestoreDefaults
          scope="audio"
          disabled={controlsDisabled || audioUsesDefaults(bridge)}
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

function elapsed(startedAtMs: number | undefined, now: number): string {
  if (startedAtMs === undefined) return "";
  return t("system.job.elapsed", { seconds: Math.max(0, Math.floor((now - startedAtMs) / 1000)) });
}

function JobProgress({ job }: { job: LifecycleJobStatus }) {
  return (
    <PageSection title={job.kind ? t(`system.job.kind.${job.kind}`) : t("system.job.label")}>
      <JobProgressBody job={job} />
    </PageSection>
  );
}

function JobProgressBody({
  job,
  compact = false,
}: {
  job: LifecycleJobStatus;
  compact?: boolean;
}) {
  const [now, setNow] = useState(() => Date.now());
  const [detailsOpen, setDetailsOpen] = useState(false);
  useEffect(() => {
    if (job.state !== "running") return undefined;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [job.state]);
  useEffect(() => setDetailsOpen(false), [job.id]);
  const percent = job.total_steps > 0
    ? Math.round((job.completed_steps / job.total_steps) * 100)
    : 0;
  const stage = job.stage ? t(`system.job.stage.${job.stage}`) : t("system.job.preparing");
  const elapsedText = elapsed(
    job.started_at_ms,
    job.state === "running" ? now : (job.updated_at_ms ?? now),
  );
  const showCapacityDetail =
    job.reason === "local_build_insufficient_space" && Boolean(job.detail);
  return (
    <div className="ds5b-progress" data-testid="system-job-progress" role="status">
      {job.state === "running" ? (
        <ProgressBarWithInfo
          bottomSeparator="none"
          focusable={false}
          nProgress={percent}
          sOperationText={stage}
          sTimeRemaining={elapsed(job.started_at_ms, now)}
        />
      ) : (
        <Notice tone={job.state === "failed" ? "bad" : "good"}>
          {t(`system.job.state.${job.state}`)}: {stage}
        </Notice>
      )}
      <div className="ds5b-helper">
        {t("system.job.steps", { completed: job.completed_steps, total: job.total_steps })}
        {elapsedText ? ` · ${elapsedText}` : ""}
      </div>
      {job.state === "succeeded" && job.manifest_sha256 ? (
        <div className="ds5b-helper" title={job.manifest_sha256}>
          {t("system.job.resultManifest", { manifest: short(job.manifest_sha256) })}
        </div>
      ) : null}
      {!compact && (job.history.length > 0 || job.detail) ? (
        <ActionItem
          label={t(detailsOpen ? "system.job.hideDetails" : "system.job.showDetails")}
          description={t("system.job.detailsHint")}
          icon={detailsOpen
            ? <FaChevronUp aria-hidden="true" />
            : <FaChevronDown aria-hidden="true" />}
          onClick={() => setDetailsOpen((open) => !open)}
          testId="system-job-details"
        />
      ) : null}
      {!compact && detailsOpen && job.history.length ? (
        <ol className="ds5b-progress-history">
          {job.history.map((entry, index) => (
            <li key={`${entry}-${index}`}>{t(`system.job.stage.${entry}`)}</li>
          ))}
        </ol>
      ) : null}
      {job.reason ? <Notice tone="bad">{capabilityReason(job.reason) ?? job.reason}</Notice> : null}
      {showCapacityDetail ? <code className="ds5b-code">{job.detail}</code> : null}
      {!showCapacityDetail && !compact && detailsOpen && job.detail ? (
        <code className="ds5b-code">{job.detail}</code>
      ) : null}
    </div>
  );
}

function SystemSummary({ system }: { system: LifecycleStatus }) {
  const platform = system.platform;
  const source = system.candidates.selected.origin
    ? t(`system.origin.${system.candidates.selected.origin}`)
    : t("system.unavailable");
  return (
    <Rows rows={[
      [t("system.distribution"), platform ? `${platform.distribution.name}${platform.distribution.version_id ? ` ${platform.distribution.version_id}` : ""}` : t("system.unavailable")],
      [t("system.kernel"), platform?.target.kernel_release ?? t("system.unavailable")],
      [t("system.developer.acceptedStage"), `Stage ${system.minimum_implementation_stage}+`],
      [t("system.moduleStatus.label"), t(`system.phaseLabel.${system.module_phase}`)],
      [t("system.installedSource"), source],
    ]} />
  );
}

function KernelActions({
  bridge,
  onDiagnostics,
}: {
  bridge: Bridge;
  onDiagnostics: () => void;
}) {
  const system = bridge.status.system;
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const [sourceChoice, setSourceChoice] = useState<"install" | "update" | null>(null);
  const operationBusy =
    bridge.connection.kind !== "connected" ||
    bridge.busy ||
    bridge.lifecycleSubmitting !== null ||
    system.job.state === "running";
  const exactDownload = system.release.state === "exact";
  const showDelete = system.module_phase !== "absent" || system.managed_state_present;
  useEffect(() => {
    if (!showDelete) setConfirmingDelete(false);
  }, [showDelete]);
  useEffect(() => {
    if (sourceChoice === "install" && system.module_phase !== "absent") {
      setSourceChoice(null);
    } else if (sourceChoice === "update" && system.module_phase === "absent") {
      setSourceChoice(null);
    }
  }, [sourceChoice, system.module_phase]);

  const deleteControls = showDelete ? (
    confirmingDelete ? (
      <>
        <Notice tone="bad" testId="system-delete-confirmation">
          {t("system.confirm.remove")}
        </Notice>
        <ActionItem
          label={t("system.action.confirmDeleteModules")}
          icon={<FaTrashAlt aria-hidden="true" />}
          disabled={operationBusy || !system.actions.remove.available}
          destructive
          testId="system-delete-modules-confirm"
          onClick={() => {
            void bridge.removeKernel().then((result) => {
              if (result.ok) setConfirmingDelete(false);
            });
          }}
        />
        <ActionItem
          label={t("system.cancelAction")}
          disabled={operationBusy}
          testId="system-delete-modules-cancel"
          onClick={() => setConfirmingDelete(false)}
        />
      </>
    ) : (
      <ActionItem
        label={t("system.action.deleteModules")}
        description={capabilityReason(system.actions.remove.reason) ?? t("system.action.deleteModulesHint")}
        icon={<FaTrashAlt aria-hidden="true" />}
        disabled={operationBusy || !system.actions.remove.available}
        destructive
        testId="system-delete-modules"
        onClick={() => setConfirmingDelete(true)}
      />
    )
  ) : null;

  const sourceControls = sourceChoice ? (
    <div data-testid={`system-${sourceChoice}-source-choice`}>
      <Notice>
        {t(`system.installSource.${sourceChoice}Description`)}
      </Notice>
      <ActionItem
        label={t(sourceChoice === "update"
          ? "system.installSource.localUpdate"
          : "system.installSource.local")}
        description={capabilityReason(
          sourceChoice === "update"
            ? system.actions.update_local.reason
            : system.actions.build_local.reason,
        ) ?? t(sourceChoice === "update"
          ? "system.installSource.localUpdateHint"
          : "system.installSource.localHint")}
        icon={<FaCogs aria-hidden="true" />}
        disabled={operationBusy || !(sourceChoice === "update"
          ? system.actions.update_local.available
          : system.actions.build_local.available)}
        testId={sourceChoice === "update" ? "system-update-local" : "system-build-local"}
        onClick={() => {
          const command = sourceChoice === "update"
            ? bridge.updateKernel("local")
            : bridge.buildKernel();
          void command.then((result) => {
            if (result.ok) setSourceChoice(null);
          });
        }}
      />
      {exactDownload ? (
        <>
          <Notice tone="good">{t("system.installSource.exactFound")}</Notice>
          <ActionItem
            label={t(sourceChoice === "update"
              ? "system.installSource.networkUpdate"
              : "system.installSource.network")}
            description={capabilityReason(
              sourceChoice === "update"
                ? system.actions.update_prebuilt.reason
                : system.actions.install_prebuilt.reason,
            ) ?? t(sourceChoice === "update"
              ? "system.installSource.networkUpdateHint"
              : "system.installSource.networkHint")}
            icon={<FaDownload aria-hidden="true" />}
            disabled={operationBusy || !(sourceChoice === "update"
              ? system.actions.update_prebuilt.available
              : system.actions.install_prebuilt.available)}
            testId={sourceChoice === "update"
              ? "system-update-prebuilt"
              : "system-install-prebuilt"}
            onClick={() => {
              const command = sourceChoice === "update"
                ? bridge.updateKernel("network")
                : bridge.installKernel();
              void command.then((result) => {
                if (result.ok) setSourceChoice(null);
              });
            }}
          />
        </>
      ) : (
        <ActionItem
          label={t("system.installSource.check")}
          description={capabilityReason(system.actions.refresh_releases.reason) ?? t("system.installSource.networkHint")}
          icon={<FaDownload aria-hidden="true" />}
          disabled={operationBusy || !system.actions.refresh_releases.available}
          testId="system-check-downloads"
          onClick={() => void bridge.refreshSystem()}
        />
      )}
      {system.release.state === "no_exact" ? (
        <Notice testId="system-no-exact">{t("system.installSource.noExact")}</Notice>
      ) : null}
      {system.release.state === "failed" ? (
        <Notice tone="bad">
          {capabilityReason(system.release.reason) ?? t("system.installSource.checkFailed")}
        </Notice>
      ) : null}
      <ActionItem
        label={t("system.installSource.close")}
        disabled={operationBusy}
        testId="system-source-choice-cancel"
        onClick={() => setSourceChoice(null)}
      />
    </div>
  ) : null;

  const updateControls = sourceChoice === "update" ? sourceControls : (
    <ActionItem
      label={t("system.action.updateModules")}
      description={t("system.action.updateModulesHint")}
      icon={<FaSyncAlt aria-hidden="true" />}
      disabled={operationBusy}
      testId="system-update-modules"
      onClick={() => setSourceChoice("update")}
    />
  );

  return (
    <>
      {bridge.lifecycleSubmitting ? (
        <Notice testId="system-submitting">
          <SteamSpinner background="transparent" /> {t("system.job.submitting")}
        </Notice>
      ) : null}
      {system.module_phase === "absent" ? (
        <>
          <Notice>{t("system.phase.absent")}</Notice>
          {sourceChoice === "install" ? sourceControls : (
            <ActionItem
              label={t("system.action.installModules")}
              description={t("system.action.installModulesHint")}
              icon={<FaDownload aria-hidden="true" />}
              disabled={operationBusy}
              testId="system-install-modules"
              onClick={() => setSourceChoice("install")}
            />
          )}
        </>
      ) : null}
      {system.module_phase === "data_present" ? (
        <>
          <Notice>{t("system.phase.data_present")}</Notice>
          <ActionItem
            label={t("system.action.revalidate")}
            description={t("system.action.revalidateHint")}
            icon={<FaSyncAlt aria-hidden="true" />}
            disabled={operationBusy || !system.actions.refresh_platform.available}
            testId="system-revalidate"
            onClick={() => void bridge.refreshPlatform()}
          />
          {updateControls}
          {deleteControls}
        </>
      ) : null}
      {system.module_phase === "prepared" ? (
        <>
          <Notice tone="good">{t("system.phase.prepared")}</Notice>
          <ActionItem
            label={t("system.action.loadModules")}
            description={capabilityReason(system.actions.load.reason) ?? t("system.action.loadModulesHint")}
            icon={<FaPlay aria-hidden="true" />}
            disabled={operationBusy || !system.actions.load.available}
            testId="system-load-modules"
            onClick={() => void bridge.loadKernel()}
          />
          {updateControls}
          {deleteControls}
        </>
      ) : null}
      {system.module_phase === "loaded" ? (
        <>
          <Notice tone="good">{t("system.phase.loaded")}</Notice>
          <ActionItem
            label={t("system.action.stopModules")}
            description={capabilityReason(system.actions.unload.reason) ?? t("system.action.stopModulesHint")}
            icon={<FaStop aria-hidden="true" />}
            disabled={operationBusy || !system.actions.unload.available}
            testId="system-stop-modules"
            onClick={() => void bridge.unloadKernel()}
          />
          {updateControls}
          {deleteControls}
        </>
      ) : null}
      {system.module_phase === "recovery_required" ? (
        <>
        <Notice tone="bad" testId="system-runtime-blocked">
          {t("system.recovery.runtimeBlocked")} {moduleRuntimeBlockMessage(system)} {t("system.recovery.useDiagnostics")}
        </Notice>
          {system.actions.unload.available ? (
            <ActionItem
              label={t("system.action.stopModules")}
              icon={<FaStop aria-hidden="true" />}
              disabled={operationBusy}
              testId="system-recovery-stop"
              onClick={() => void bridge.unloadKernel()}
            />
          ) : null}
          {system.actions.remove.available ? deleteControls : null}
          <ActionItem
            label={t("system.action.openDiagnostics")}
            description={t("system.recovery.openDiagnosticsHint")}
            icon={<FaChartLine aria-hidden="true" />}
            onClick={onDiagnostics}
            testId="system-open-diagnostics"
          />
        </>
      ) : null}
      {system.module_phase === "unavailable" ? (
        <Notice tone="bad">{t("system.phase.unavailable")}</Notice>
      ) : null}
      <ActionItem
        label={t("system.action.refresh")}
        description={t("system.action.refreshHint")}
        icon={<FaSyncAlt aria-hidden="true" />}
        disabled={operationBusy || !system.actions.refresh_platform.available}
        testId="system-refresh"
        onClick={() => void bridge.refreshPlatform()}
      />
    </>
  );
}

function SystemPage({
  bridge,
  bootstrap,
  onBack,
  onDiagnostics,
}: {
  bridge: Bridge;
  bootstrap?: BootstrapController;
  onBack: () => void;
  onDiagnostics: () => void;
}) {
  const system = bridge.status.system;
  const userspaceReady = bootstrapReadyForKernel(bootstrap);
  const [confirmingDeveloper, setConfirmingDeveloper] = useState(false);
  const [savingDeveloper, setSavingDeveloper] = useState(false);
  const operationBusy =
    bridge.connection.kind !== "connected" ||
    bridge.busy ||
    savingDeveloper ||
    bridge.lifecycleSubmitting !== null ||
    system.job.state === "running";
  useEffect(() => {
    if (system.developer_mode) setConfirmingDeveloper(false);
  }, [system.developer_mode]);

  const saveDeveloperMode = async (enabled: boolean) => {
    setSavingDeveloper(true);
    const result = await bridge.setDeveloperMode(enabled);
    setSavingDeveloper(false);
    if (result.ok) setConfirmingDeveloper(false);
  };
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-system-content">
      <PageBack onBack={onBack} />
      <ConnectionState bridge={bridge} />
      {bridge.lastError ? <Notice tone="bad">{bridge.lastError}</Notice> : null}
      {system.platform_error || system.settings_error ? (
        <Notice tone="bad">{system.platform_error ?? system.settings_error}</Notice>
      ) : null}
      <PageSection title={t("section.system")}>
        <SystemSummary system={system} />
      </PageSection>
      {system.job.state !== "idle" ? <JobProgress job={system.job} /> : null}
      {system.bundle.ownership.reason ? (
        <PageSection><Notice tone="bad">{t(`system.ownershipReason.${system.bundle.ownership.reason}`)}</Notice></PageSection>
      ) : null}
      <PageSection title={t("system.developer.title")}>
        {system.developer_mode ? (
          <Notice tone="warn" testId="system-developer-warning">
            {t("system.developer.active", { stage: system.minimum_implementation_stage })}
          </Notice>
        ) : null}
        <div data-testid="system-developer-mode">
          <ToggleField
            label={t("system.developer.label")}
            description={system.developer_mode
              ? capabilityReason(system.actions.set_developer_mode.reason) ?? t("system.developer.enabledHint")
              : t("system.developer.disabledHint")}
            checked={system.developer_mode}
            disabled={
              !userspaceReady || operationBusy || !system.actions.set_developer_mode.available
            }
            onChange={(enabled) => {
              if (!enabled) {
                void saveDeveloperMode(false);
                return;
              }
              setConfirmingDeveloper(true);
            }}
          />
        </div>
        {confirmingDeveloper ? (
          <>
            <Notice tone="bad" testId="system-developer-confirmation">
              {t("system.developer.confirm", { stage: 7 })}
            </Notice>
            <ActionItem
              label={savingDeveloper ? t("system.developer.saving") : t("system.developer.enable")}
              disabled={operationBusy}
              testId="system-developer-confirm"
              onClick={() => void saveDeveloperMode(true)}
            />
            <ActionItem
              label={t("system.cancelAction")}
              disabled={savingDeveloper}
              testId="system-developer-cancel"
              onClick={() => setConfirmingDeveloper(false)}
            />
          </>
        ) : null}
      </PageSection>
      <PageSection title={t("decky.kernelActions")}>
        {userspaceReady ? (
          <KernelActions bridge={bridge} onDiagnostics={onDiagnostics} />
        ) : (
          <div data-testid="system-userspace-blocked">
            <Notice>{t("bootstrap.kernelBlocked")}</Notice>
          </div>
        )}
      </PageSection>
      <PageSection title={t("system.loadingPolicy")}>
        <Choice
          label={t("system.loadingPolicy")}
          {...(system.applies_when_idle ? { description: t("system.appliesWhenIdle") } : {})}
          value={system.load_policy}
          choices={system.load_policy_choices}
          choiceLabel={(policy) => t(`system.policy.${policy}`)}
          onChange={bridge.setLoadPolicy}
          disabled={
            !userspaceReady || operationBusy || !system.actions.set_load_policy.available
          }
          testId="system-load-policy"
        />
        <RestoreDefaults
          scope="system"
          disabled={!userspaceReady || operationBusy || bridge.connection.kind !== "connected" || !system.actions.set_load_policy.available || system.load_policy === "startup"}
          bridge={bridge}
        />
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
    [t("diagnostics.developerMode"), String(system.developer_mode)],
    [t("diagnostics.minimumStage"), String(system.minimum_implementation_stage)],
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
  const daemonWasReady = useRef(false);
  const reconnectedBootstrapOperation = useRef<number | null>(null);
  const bootstrapOperation = bootstrap?.operation;
  const daemonReady = Boolean(
    bootstrap?.phase === "ready" &&
    bootstrap.status?.installed &&
    !bootstrap.status.update_available &&
    bootstrap.status.daemon_running,
  );
  useEffect(() => {
    const completedBootstrapOperation =
      daemonReady &&
      bootstrapOperation?.state === "succeeded" &&
      bootstrapOperation.action !== "completeSetup" &&
      reconnectedBootstrapOperation.current !== bootstrapOperation.startedAtMs;
    const daemonBecameReachable =
      daemonReady &&
      !daemonWasReady.current &&
      (bridge.connection.kind === "unreachable" || bridge.connection.kind === "incompatible");
    if (completedBootstrapOperation || daemonBecameReachable) {
      bridge.reconnect();
      if (completedBootstrapOperation) {
        reconnectedBootstrapOperation.current = bootstrapOperation.startedAtMs;
      }
    }
    daemonWasReady.current = daemonReady;
  }, [
    bootstrapOperation?.action,
    bootstrapOperation?.startedAtMs,
    bootstrapOperation?.state,
    bridge.connection.kind,
    bridge.reconnect,
    daemonReady,
  ]);
  if (page === "overview") {
    return <Overview bridge={bridge} {...(bootstrap ? { bootstrap } : {})} navigate={setPage} />;
  }
  const back = () => setPage("overview");
  return (
    <Subpage onBack={back}>
      {page === "input" ? <InputPage bridge={bridge} onBack={back} /> : null}
      {page === "audio" ? <AudioPage bridge={bridge} onBack={back} /> : null}
      {page === "system" ? (
        <SystemPage
          bridge={bridge}
          {...(bootstrap ? { bootstrap } : {})}
          onBack={back}
          onDiagnostics={() => setPage("diagnostics")}
        />
      ) : null}
      {page === "diagnostics" ? <DiagnosticsPage bridge={bridge} onBack={back} /> : null}
    </Subpage>
  );
}
