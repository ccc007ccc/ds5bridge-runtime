import {
  ConfirmModal,
  Focusable,
  ProgressBarWithInfo,
  SteamSpinner,
  ToggleField,
  showModal,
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
  bootstrapInstallAction,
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
  type Status,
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

function modulesReady(system: LifecycleStatus): boolean {
  return (
    system.state === "module_loaded" &&
    system.bundle.state === "loaded_compatible" &&
    system.bundle.ownership.state === "owned" &&
    system.bundle.ownership.current_boot_recorded
  );
}

/**
 * A runtime that is not empty must be dealt with before a different bundle
 * can be selected.  The daemon exposes the individual native objects as well
 * as the module aggregate because a half-torn-down load can leave only one of
 * them behind.  Treating only `bundle.state` as authoritative would turn that
 * residue into a misleading "Install" button.
 */
function runtimeEmpty(system: LifecycleStatus): boolean {
  return (
    system.bundle.state === "missing" &&
    !system.bundle.udc_present &&
    !system.bundle.uac_state_present &&
    !system.bundle.uac_device_present
  );
}

function ownershipReason(system: LifecycleStatus): string | undefined {
  return system.bundle.ownership.reason
    ? t(`system.ownershipReason.${system.bundle.ownership.reason}`)
    : undefined;
}

function moduleRuntimeBlocked(system: LifecycleStatus): boolean {
  // A current-boot record is handled by the explicit Stop recovery action.
  // Every other non-empty runtime is either foreign, partial, or left behind
  // by an interrupted teardown; none of those states is safe to overwrite
  // with an Install operation.
  if (system.bundle.ownership.current_boot_recorded) return false;
  if (system.bundle.ownership.state === "missing") return !runtimeEmpty(system);
  if (system.bundle.ownership.state === "stale") return !runtimeEmpty(system);
  return true;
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

function confirmationList(intro: string, keys: string[]) {
  return (
    <div>
      <p>{intro}</p>
      <ul>{keys.map((key) => <li key={key}>{t(key)}</li>)}</ul>
    </div>
  );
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
          label={t("bootstrap.retry")}
          icon={<FaSyncAlt aria-hidden="true" />}
          onClick={bootstrap.refresh}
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
    return (
      <PageSection title={t("bootstrap.title")}>
        <Notice tone={action === "install" ? "bad" : "warn"}>
          {action === "repair"
            ? t("bootstrap.damaged", { release: short(status.current_release) })
            : status.installed
            ? t("bootstrap.installed", { release: short(status.current_release) })
            : t("bootstrap.missing")}
          <div>{t("bootstrap.package", { version: status.package_version })}</div>
        </Notice>
        <ActionItem
          label={busy
            ? t(action === "repair" ? "bootstrap.workingRepair" : "bootstrap.working")
            : t(`bootstrap.action.${action}`)}
          description={t(
            action === "repair"
              ? "bootstrap.overview.repairHint"
              : "bootstrap.overview.installHint",
          )}
          icon={action === "repair"
            ? <FaSyncAlt aria-hidden="true" />
            : <FaDownload aria-hidden="true" />}
          disabled={actionBlocked}
          testId={`bootstrap-${action}`}
          onClick={() => confirmAction({
            title: t(`bootstrap.action.${action}`),
            description: confirmationList(t("bootstrap.confirm"), [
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
            ]),
            confirmLabel: t(`bootstrap.action.confirm.${action}`),
            onConfirm: bootstrap.install,
          })}
        />
      </PageSection>
    );
  }
  if (status.daemon_start_required || !status.daemon_running) {
    return (
      <PageSection title={t("bootstrap.title")}>
        <Notice>{t("bootstrap.recovery")}</Notice>
        <ActionItem
          label={busy ? t("bootstrap.workingStart") : t("bootstrap.action.start")}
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
        <Notice tone="warn">{t("bootstrap.setup.required")}</Notice>
        <ActionItem
          label={busy ? t("bootstrap.workingSetup") : t("bootstrap.action.completeSetup")}
          description={t("bootstrap.overview.setupHint")}
          icon={<FaSyncAlt aria-hidden="true" />}
          disabled={actionBlocked}
          testId="bootstrap-complete-setup"
          onClick={() => confirmAction({
            title: t("bootstrap.action.completeSetup"),
            description: confirmationList(t("bootstrap.setup.confirm"), [
              "bootstrap.setup.change.wireplumber",
              "bootstrap.setup.change.bluetooth",
              "bootstrap.setup.change.reconnect",
            ]),
            confirmLabel: t("bootstrap.action.confirm.completeSetup"),
            destructive: true,
            onConfirm: bootstrap.completeSetup,
          })}
        />
      </PageSection>
    );
  }
  if (kernelReady && status.integration_active && status.setup_completed && !bridgeActive) {
    return (
      <PageSection title={t("bootstrap.setup.title")}>
        <Notice tone="good">{t("bootstrap.setup.completed")}</Notice>
      </PageSection>
    );
  }
  return null;
}

function InstallSourceModal({ bridge, close }: { bridge: Bridge; close: () => void }) {
  const [snapshot, setSnapshot] = useState<Status>(bridge.status);
  const openedJobId = useRef(bridge.status.system.job.id);
  const [connectionKind, setConnectionKind] = useState(() => bridge.currentConnection().kind);
  const [checking, setChecking] = useState(false);
  const [checkStartedAt, setCheckStartedAt] = useState<number | null>(null);
  const [previousCheckJobId, setPreviousCheckJobId] = useState<number | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const system = snapshot.system;
  const exactDownload = system.release.state === "exact" && system.actions.install_prebuilt.available;
  const networkCapability = exactDownload
    ? system.actions.install_prebuilt
    : system.actions.refresh_releases;
  const signatureBlocksLoading = system.actions.load.reason === "module_signature_required";
  const operationBusy = system.job.state === "running";
  const checkJob = previousCheckJobId !== null &&
    system.job.id !== previousCheckJobId &&
    system.job.kind === "refresh_releases"
    ? system.job
    : null;
  const observedJob = system.job.id !== openedJobId.current && system.job.state !== "idle"
    ? system.job
    : null;
  const visibleJob = checkJob ?? observedJob;

  useEffect(() => {
    const synchronize = () => {
      const next = bridge.currentStatus();
      setSnapshot((current) => current === next ? current : next);
      setConnectionKind(bridge.currentConnection().kind);
    };
    synchronize();
    const timer = window.setInterval(synchronize, 200);
    return () => window.clearInterval(timer);
  }, [bridge]);

  const checkDownloads = async () => {
    const previousJobId = bridge.currentStatus().system.job.id;
    setPreviousCheckJobId(previousJobId);
    setChecking(true);
    setCheckStartedAt(Date.now());
    setMessage(null);
    const next = await bridge.refreshSystem();
    setChecking(false);
    setCheckStartedAt(null);
    const latest = next ?? bridge.currentStatus();
    setSnapshot(latest);
    if (!next) {
      const latestJob = latest.system.job;
      const hasCurrentFailure = latestJob.id !== previousJobId &&
        latestJob.kind === "refresh_releases" &&
        latestJob.state === "failed";
      setMessage(hasCurrentFailure ? null : t("system.installSource.checkFailed"));
      return;
    }
    setMessage(
      next.system.release.state === "exact" && next.system.actions.install_prebuilt.available
        ? t("system.installSource.exactFound")
        : capabilityReason(next.system.actions.install_prebuilt.reason) ?? t("system.installSource.noExact"),
    );
  };

  return (
    <ConfirmModal
      strTitle={t("system.installSource.title")}
      strDescription={(
        <div>
          <Notice>{t("system.installSource.description")}</Notice>
          {system.developer_mode ? (
            <Notice tone="warn">
              {t("system.developer.active", { stage: system.minimum_implementation_stage })}
            </Notice>
          ) : null}
          {signatureBlocksLoading ? (
            <Notice tone="warn">
              {capabilityReason(system.actions.load.reason)} {t("system.installSource.loadBlockedHint")}
            </Notice>
          ) : null}
          {connectionKind !== "connected" ? (
            <Notice tone="bad">{t(`connection.badge.${connectionKind}`)}</Notice>
          ) : null}
          <p>{capabilityReason(system.actions.build_local.reason) ?? t("system.installSource.localHint")}</p>
          <p>{exactDownload
            ? t("system.installSource.networkHint")
            : capabilityReason(networkCapability.reason) ?? t(`system.releaseState.${system.release.state}`)}</p>
          {checking ? (
            checkJob?.state === "running" ? (
              <JobProgressBody job={checkJob} compact />
            ) : (
              <Notice>
                <SteamSpinner background="transparent" /> {t("system.installSource.checking")}
                {checkStartedAt !== null ? ` · ${elapsed(checkStartedAt, Date.now())}` : ""}
              </Notice>
            )
          ) : null}
          {!checking && visibleJob ? (
            <JobProgressBody
              job={visibleJob}
              compact={visibleJob.state === "running"}
            />
          ) : null}
          {message ? <Notice tone={exactDownload ? "good" : "warn"}>{message}</Notice> : null}
        </div>
      )}
      strOKButtonText={t("system.installSource.local")}
      strMiddleButtonText={exactDownload
        ? t("system.installSource.network")
        : checking
          ? t("system.installSource.checking")
          : t("system.installSource.check")}
      strCancelButtonText={t("system.installSource.close")}
      bOKDisabled={
        checking || operationBusy || connectionKind !== "connected" || !system.actions.build_local.available
      }
      bMiddleDisabled={
        checking || operationBusy || connectionKind !== "connected" || !networkCapability.available
      }
      onOK={() => {
        close();
        void bridge.buildKernel();
      }}
      onMiddleButton={() => {
        if (exactDownload) {
          close();
          void bridge.installKernel();
        } else {
          void checkDownloads();
        }
      }}
      onCancel={close}
    />
  );
}

function openInstallModules(bridge: Bridge) {
  let handle: ReturnType<typeof showModal> | undefined;
  const close = () => handle?.Close();
  handle = showModal(
    <InstallSourceModal bridge={bridge} close={close} />,
    undefined,
    { strTitle: t("system.installSource.title"), bNeverPopOut: true },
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
  const modulesLoaded = modulesReady(system);
  const userspaceReady = bootstrapReadyForKernel(bootstrap);
  const integrationReady = userspaceReady && (
    !bootstrap || bootstrap.status?.integration_active === true
  );
  const candidateReady = system.candidates.selected.state === "ready";
  const recordedForStop = system.bundle.ownership.current_boot_recorded;
  const runtimeBlocked = moduleRuntimeBlocked(system);
  const staleStateNeedsDelete =
    runtimeEmpty(system) &&
    system.bundle.ownership.state === "stale" &&
    !candidateReady;
  const operationBusy =
    bridge.connection.kind !== "connected" || bridge.busy || system.job.state === "running";
  const canToggle = bridge.status.state === "available" || bridge.status.state === "bridged";
  const showBridgeSection = (
    userspaceReady && bridge.connection.kind === "connected" && !modulesLoaded
  ) || (modulesLoaded && integrationReady);
  return (
    <div className="ds5b-root ds5b-page" data-testid="page-overview">
      <Header bridge={bridge} />
      <BootstrapPrimary
        {...(bootstrap ? { bootstrap } : {})}
        kernelReady={modulesLoaded}
        bridgeActive={bridge.status.state === "bridged"}
        kernelOperationRunning={system.job.state === "running"}
      />
      <ConnectionState bridge={bridge} {...(bootstrap ? { bootstrap } : {})} />
      {system.developer_mode ? (
        <Notice tone="warn" testId="overview-developer-mode">
          {t("system.developer.active", { stage: system.minimum_implementation_stage })}
        </Notice>
      ) : null}
      {bridge.lastError ? <Notice tone="bad">{bridge.lastError}</Notice> : null}
      {system.job.state !== "idle" ? <JobProgress job={system.job} /> : null}
      {showBridgeSection ? <PageSection title={t("section.bridge")}>
        {userspaceReady && bridge.connection.kind === "connected" && !modulesLoaded ? (
          recordedForStop ? (
            <ActionItem
              label={t("system.action.stopModules")}
              description={capabilityReason(system.actions.unload.reason) ?? t("system.action.stopModulesHint")}
              icon={<FaStop aria-hidden="true" />}
              disabled={operationBusy || !system.actions.unload.available}
              onClick={() => confirmAction({
                title: t("system.action.stopModules"),
                description: t("system.confirm.stop"),
                confirmLabel: t("system.action.stopModules"),
                onConfirm: () => void bridge.unloadKernel(),
              })}
              testId="overview-stop-modules"
            />
          ) : runtimeBlocked ? (
            <>
              <Notice tone="bad">
                {t("system.recovery.runtimeBlocked")} {moduleRuntimeBlockMessage(system)}
              </Notice>
              <ActionItem
                label={t("system.action.openDiagnostics")}
                description={t("system.recovery.openDiagnosticsHint")}
                icon={<FaChartLine aria-hidden="true" />}
                onClick={() => navigate("diagnostics")}
                testId="overview-open-diagnostics"
              />
            </>
          ) : candidateReady ? (
            <ActionItem
              label={t("system.action.loadModules")}
              description={capabilityReason(system.actions.load.reason) ?? t("system.action.loadModulesHint")}
              icon={<FaPlay aria-hidden="true" />}
              disabled={operationBusy || !system.actions.load.available}
              onClick={() => void bridge.loadKernel()}
              testId="overview-load-modules"
            />
          ) : staleStateNeedsDelete ? (
            <ActionItem
              label={t("system.action.deleteModules")}
              description={capabilityReason(system.actions.remove.reason) ?? t("system.recovery.deleteStaleHint")}
              icon={<FaTrashAlt aria-hidden="true" />}
              disabled={operationBusy || !system.actions.remove.available}
              destructive
              onClick={() => confirmAction({
                title: t("system.action.deleteModules"),
                description: t("system.confirm.remove"),
                confirmLabel: t("system.action.deleteModules"),
                destructive: true,
                onConfirm: () => void bridge.removeKernel(),
              })}
              testId="overview-delete-modules"
            />
          ) : (
            <ActionItem
              label={t("system.action.installModules")}
              description={t("system.action.installModulesHint")}
              icon={<FaDownload aria-hidden="true" />}
              disabled={operationBusy}
              onClick={() => openInstallModules(bridge)}
              testId="overview-install-modules"
            />
          )
        ) : modulesLoaded && integrationReady ? (
          <ToggleField
            label={t("switch.label")}
            description={stateAdvice(bridge.status)}
            checked={bridge.status.state === "bridged"}
            disabled={!canToggle || operationBusy}
            onChange={bridge.toggle}
          />
        ) : null}
        {modulesLoaded && integrationReady && !canToggle ? (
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
      {!compact && detailsOpen && job.detail ? <code className="ds5b-code">{job.detail}</code> : null}
    </div>
  );
}

function SystemSummary({ system }: { system: LifecycleStatus }) {
  const platform = system.platform;
  const moduleStatus = modulesReady(system)
    ? t("system.moduleStatus.loaded")
    : system.bundle.ownership.state !== "missing"
      ? t("system.moduleStatus.foreign")
      : system.candidates.selected.state === "ready"
        ? t("system.moduleStatus.installed")
        : t("system.moduleStatus.missing");
  const source = system.candidates.selected.origin
    ? t(`system.origin.${system.candidates.selected.origin}`)
    : t("system.unavailable");
  return (
    <Rows rows={[
      [t("system.distribution"), platform ? `${platform.distribution.name}${platform.distribution.version_id ? ` ${platform.distribution.version_id}` : ""}` : t("system.unavailable")],
      [t("system.kernel"), platform?.target.kernel_release ?? t("system.unavailable")],
      [t("system.developer.acceptedStage"), `Stage ${system.minimum_implementation_stage}+`],
      [t("system.moduleStatus.label"), moduleStatus],
      [t("system.installedSource"), source],
    ]} />
  );
}

function KernelActions({ bridge }: { bridge: Bridge }) {
  const system = bridge.status.system;
  const operationBusy =
    bridge.connection.kind !== "connected" || bridge.busy || system.job.state === "running";
  const recordedForStop = system.bundle.ownership.current_boot_recorded;
  const runtimeBlocked = moduleRuntimeBlocked(system);
  const canOfferInstall =
    !recordedForStop &&
    !runtimeBlocked &&
    system.candidates.selected.state !== "ready" &&
    system.bundle.ownership.state === "missing";
  return (
    <>
      <ActionItem
        label={t("system.action.refresh")}
        description={t("system.action.refreshHint")}
        icon={<FaSyncAlt aria-hidden="true" />}
        disabled={operationBusy || !system.actions.refresh_platform.available}
        testId="system-refresh"
        onClick={() => void bridge.refreshPlatform()}
      />
      {runtimeBlocked ? (
        <Notice tone="bad" testId="system-runtime-blocked">
          {t("system.recovery.runtimeBlocked")} {moduleRuntimeBlockMessage(system)} {t("system.recovery.useDiagnostics")}
        </Notice>
      ) : null}
      {canOfferInstall ? (
        <ActionItem
          label={t("system.action.installModules")}
          description={t("system.action.installModulesHint")}
          icon={<FaDownload aria-hidden="true" />}
          disabled={operationBusy}
          testId="system-install-modules"
          onClick={() => openInstallModules(bridge)}
        />
      ) : null}
      {!recordedForStop && !runtimeBlocked && system.candidates.selected.state === "ready" ? (
        <ActionItem
          label={t("system.action.loadModules")}
          description={capabilityReason(system.actions.load.reason) ?? t("system.action.loadModulesHint")}
          icon={<FaPlay aria-hidden="true" />}
          disabled={operationBusy || !system.actions.load.available}
          testId="system-load-modules"
          onClick={() => void bridge.loadKernel()}
        />
      ) : null}
      {recordedForStop ? (
        <ActionItem
          label={t("system.action.stopModules")}
          description={capabilityReason(system.actions.unload.reason) ?? t("system.action.stopModulesHint")}
          icon={<FaStop aria-hidden="true" />}
          disabled={operationBusy || !system.actions.unload.available}
          testId="system-stop-modules"
          onClick={() => confirmAction({
            title: t("system.action.stopModules"),
            description: t("system.confirm.stop"),
            confirmLabel: t("system.action.stopModules"),
            onConfirm: () => void bridge.unloadKernel(),
          })}
        />
      ) : null}
      {system.managed_state_present || recordedForStop || system.candidates.selected.state !== "missing" ? (
        <ActionItem
          label={t("system.action.deleteModules")}
          description={capabilityReason(system.actions.remove.reason) ?? t("system.action.deleteModulesHint")}
          icon={<FaTrashAlt aria-hidden="true" />}
          disabled={operationBusy || !system.actions.remove.available}
          destructive
          testId="system-delete-modules"
          onClick={() => confirmAction({
            title: t("system.action.deleteModules"),
            description: t("system.confirm.remove"),
            confirmLabel: t("system.action.deleteModules"),
            destructive: true,
            onConfirm: () => void bridge.removeKernel(),
          })}
        />
      ) : null}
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
  const userspaceReady = bootstrapReadyForKernel(bootstrap);
  const operationBusy =
    bridge.connection.kind !== "connected" || bridge.busy || system.job.state === "running";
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
      </PageSection>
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
                bridge.setDeveloperMode(false);
                return;
              }
              confirmAction({
                title: t("system.developer.confirmTitle"),
                description: t("system.developer.confirm", { stage: 7 }),
                confirmLabel: t("system.developer.enable"),
                onConfirm: () => bridge.setDeveloperMode(true),
              });
            }}
          />
        </div>
      </PageSection>
      <PageSection title={t("decky.kernelActions")}>
        {userspaceReady ? (
          <KernelActions bridge={bridge} />
        ) : (
          <div data-testid="system-userspace-blocked">
            <Notice>{t("bootstrap.kernelBlocked")}</Notice>
          </div>
        )}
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
  const daemonReady = Boolean(
    bootstrap?.phase === "ready" &&
    bootstrap.status?.installed &&
    !bootstrap.status.update_available &&
    bootstrap.status.daemon_running,
  );
  useEffect(() => {
    if (
      daemonReady &&
      !daemonWasReady.current &&
      (bridge.connection.kind === "unreachable" || bridge.connection.kind === "incompatible")
    ) {
      bridge.reconnect();
    }
    daemonWasReady.current = daemonReady;
  }, [bridge.connection.kind, bridge.reconnect, daemonReady]);
  if (page === "overview") {
    return <Overview bridge={bridge} {...(bootstrap ? { bootstrap } : {})} navigate={setPage} />;
  }
  const back = () => setPage("overview");
  return (
    <Subpage onBack={back}>
      {page === "input" ? <InputPage bridge={bridge} onBack={back} /> : null}
      {page === "audio" ? <AudioPage bridge={bridge} onBack={back} /> : null}
      {page === "system" ? (
        <SystemPage bridge={bridge} {...(bootstrap ? { bootstrap } : {})} onBack={back} />
      ) : null}
      {page === "diagnostics" ? <DiagnosticsPage bridge={bridge} onBack={back} /> : null}
    </Subpage>
  );
}
