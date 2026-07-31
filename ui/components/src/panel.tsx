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

import { Fragment, useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import {
  FaDownload,
  FaPlay,
  FaStop,
  FaSyncAlt,
  FaTools,
  FaTrashAlt,
} from "react-icons/fa";

import {
  type AudioStatus,
  type AudioOutputRoute,
  type AudioTrimChannel,
  type ControllerStatus,
  type HidPollMode,
  type InputStatus,
  type LifecycleJobStatus,
  type LifecycleStatus,
  type LoadPolicy,
  type MicrophoneSource,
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
  tOptional,
  uptime,
  type Connection,
  type Status,
  type Telemetry,
} from "@ds5bridge/core";

import { defaultTokens, qualityColour, type Tokens } from "./tokens.js";
import { ActionButton, Disclosure, useControls } from "./controls.js";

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
          letterSpacing: 0,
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

function systemColour(status: LifecycleStatus, tokens: Tokens): string {
  switch (status.state) {
    case "module_loaded":
      return tokens.good;
    case "module_missing":
    case "module_partial":
      return tokens.fair;
    default:
      return tokens.poor;
  }
}

function capabilityReason(reason: string | undefined): string | null {
  return reason ? tOptional(`system.reason.${reason}`) ?? reason : null;
}

function runtimeEmpty(system: LifecycleStatus): boolean {
  return (
    system.bundle.state === "missing" &&
    !system.bundle.udc_present &&
    !system.bundle.uac_state_present &&
    !system.bundle.uac_device_present
  );
}

function runtimeBlocked(system: LifecycleStatus): boolean {
  if (system.bundle.ownership.current_boot_recorded) return false;
  if (system.bundle.ownership.state === "missing") return !runtimeEmpty(system);
  if (system.bundle.ownership.state === "stale") return !runtimeEmpty(system);
  return true;
}

function candidateColour(state: LifecycleStatus["candidates"]["selected"]["state"], tokens: Tokens) {
  switch (state) {
    case "ready":
      return tokens.good;
    case "stale":
      return tokens.fair;
    case "invalid":
      return tokens.poor;
    default:
      return tokens.textDim;
  }
}

function candidateDiagnostic(candidate: LifecycleStatus["candidates"]["selected"]): string {
  const origin = candidate.origin ? t(`system.origin.${candidate.origin}`) : undefined;
  return [candidate.state, origin, candidate.manifest_sha256, candidate.reason]
    .filter(Boolean)
    .join(" ");
}

function releaseColour(state: LifecycleStatus["release"]["state"], tokens: Tokens): string {
  switch (state) {
    case "exact":
      return tokens.good;
    case "not_refreshed":
    case "no_exact":
      return tokens.fair;
    case "revoked":
    case "failed":
      return tokens.poor;
    default:
      return tokens.textDim;
  }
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

function jobElapsed(startedAtMs: number | undefined, endedAtMs: number): string {
  if (startedAtMs === undefined) return "";
  return t("system.job.elapsed", {
    seconds: Math.max(0, Math.floor((endedAtMs - startedAtMs) / 1000)),
  });
}

function SystemJobProgress({
  job,
  tokens,
}: {
  job: LifecycleJobStatus;
  tokens: Tokens;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (job.state !== "running") return undefined;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [job.state]);
  const percent = job.total_steps > 0
    ? Math.round((job.completed_steps / job.total_steps) * 100)
    : 0;
  const stage = job.stage
    ? t(`system.job.stage.${job.stage}`)
    : t("system.job.preparing");
  const elapsed = jobElapsed(
    job.started_at_ms,
    job.state === "running" ? now : (job.updated_at_ms ?? now),
  );
  const colour = job.state === "failed"
    ? tokens.poor
    : job.state === "succeeded"
      ? tokens.good
      : tokens.fair;
  return (
    <div
      role="status"
      data-testid="system-job-progress"
      style={{
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap / 2,
        paddingTop: tokens.gap / 2,
        borderTop: `1px solid ${tokens.border}`,
        fontSize: tokens.fontSize * 0.84,
      }}
    >
      <div style={{ display: "flex", justifyContent: "space-between", gap: tokens.gap }}>
        <strong style={{ color: tokens.text }}>
          {job.kind ? t(`system.job.kind.${job.kind}`) : t("system.job.label")}
        </strong>
        <span style={{ color: colour }}>{t(`system.job.state.${job.state}`)}</span>
      </div>
      <span style={{ color: tokens.textDim }}>{stage}</span>
      <div
        role="progressbar"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent}
        style={{
          height: 8,
          overflow: "hidden",
          borderRadius: 4,
          background: tokens.surfaceRaised,
          border: `1px solid ${tokens.border}`,
        }}
      >
        <span
          style={{
            display: "block",
            width: `${percent}%`,
            height: "100%",
            background: colour,
          }}
        />
      </div>
      <span style={{ color: tokens.textDim }}>
        {t("system.job.steps", {
          completed: job.completed_steps,
          total: job.total_steps,
        })}
        {elapsed ? ` · ${elapsed}` : ""}
      </span>
      {job.state === "succeeded" && job.manifest_sha256 ? (
        <span title={job.manifest_sha256} style={{ color: tokens.textDim }}>
          {t("system.job.resultManifest", { manifest: job.manifest_sha256.slice(0, 12) })}
        </span>
      ) : null}
      {job.reason ? (
        <span style={{ color: tokens.poor, overflowWrap: "anywhere" }}>
          {capabilityReason(job.reason) ?? job.reason}
        </span>
      ) : null}
      {job.history.length > 0 || job.detail ? (
        <Disclosure
          summary={t("system.job.showDetails")}
          testId="system-job-details"
          tokens={tokens}
          style={{ color: tokens.textDim }}
        >
          {job.history.length > 0 ? (
            <ol style={{ margin: `${tokens.gap / 2}px 0`, paddingLeft: 22 }}>
              {job.history.map((entry, index) => (
                <li key={`${entry}-${index}`}>{t(`system.job.stage.${entry}`)}</li>
              ))}
            </ol>
          ) : null}
          {job.detail ? (
            <code style={{ display: "block", whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
              {job.detail}
            </code>
          ) : null}
        </Disclosure>
      ) : null}
    </div>
  );
}

export function SystemSection({
  system,
  busy = false,
  onRefresh,
  onLoadPolicy,
  onDeveloperMode,
  onInstall,
  onBuild,
  onLoad,
  onUnload,
  onRemove,
  tokens = defaultTokens,
}: Themed & {
  system: LifecycleStatus;
  busy?: boolean;
  onRefresh: () => void;
  onLoadPolicy: (policy: LoadPolicy) => void;
  onDeveloperMode?: ((enabled: boolean) => void) | undefined;
  onInstall: () => void;
  onBuild: () => void;
  onLoad: () => void;
  onUnload: () => void;
  onRemove: () => void;
}) {
  const [confirming, setConfirming] = useState<"build" | "remove" | "developer" | null>(null);
  const platform = system.platform;
  const operationBusy = busy || system.job.state === "running";
  const bundleOwned = system.bundle.ownership.state === "owned";
  const bundleRecorded = system.bundle.ownership.current_boot_recorded;
  const unsafeRuntime = runtimeBlocked(system);
  const candidates = [
    ["selected", system.candidates.selected],
    ["lastKnownGood", system.candidates.last_known_good],
  ] as const;
  const actions = [
    {
      id: "system-install",
      label: t("system.action.install"),
      icon: FaDownload,
      capability: system.actions.install_prebuilt,
      blockedByRuntime: true,
      run: onInstall,
    },
    {
      id: "system-build",
      label: t("system.action.build"),
      icon: FaTools,
      capability: system.actions.build_local,
      blockedByRuntime: true,
      run: () => setConfirming("build"),
    },
    {
      id: "system-load",
      label: bundleRecorded ? t("system.action.unload") : t("system.action.load"),
      icon: bundleRecorded ? FaStop : FaPlay,
      capability: bundleRecorded ? system.actions.unload : system.actions.load,
      blockedByRuntime: !bundleRecorded,
      run: bundleRecorded ? onUnload : onLoad,
    },
    {
      id: "system-remove",
      label: t("system.action.remove"),
      icon: FaTrashAlt,
      capability: system.actions.remove,
      blockedByRuntime: true,
      run: () => setConfirming("remove"),
    },
  ] as const;
  const blockedReasons = Array.from(
    new Set(
      actions
        .map((action) => capabilityReason(action.capability.reason))
        .filter((reason): reason is string => reason !== null),
    ),
  );

  return (
    <Section
      title={t("section.system")}
      tokens={tokens}
      right={
        <span style={{ color: systemColour(system, tokens) }}>
          {t(`system.state.${system.state}`)}
        </span>
      }
    >
      <div
        style={{
          display: "grid",
          gridTemplateColumns: "minmax(92px, auto) minmax(0, 1fr)",
          gap: `${tokens.gap / 2}px ${tokens.gap}px`,
          alignItems: "baseline",
          fontSize: tokens.fontSize * 0.88,
        }}
      >
        <span style={{ color: tokens.textDim }}>{t("system.distribution")}</span>
        <span style={{ overflowWrap: "anywhere" }}>
          {platform
            ? `${platform.distribution.name}${platform.distribution.version_id ? ` ${platform.distribution.version_id}` : ""}`
            : t("system.unavailable")}
        </span>
        <span style={{ color: tokens.textDim }}>{t("system.kernel")}</span>
        <span style={{ overflowWrap: "anywhere", fontFamily: "monospace" }}>
          {platform?.target.kernel_release ?? t("system.unavailable")}
        </span>
        <span style={{ color: tokens.textDim }}>{t("system.developer.acceptedStage")}</span>
        <span>{`Stage ${system.minimum_implementation_stage}+`}</span>
        <span style={{ color: tokens.textDim }}>{t("system.provider")}</span>
        <span>{platform ? t(`system.providerName.${platform.provider}`) : t("system.unavailable")}</span>
        <span style={{ color: tokens.textDim }}>{t("system.security")}</span>
        <span>
          {platform
            ? t(`system.unsigned.${platform.security.unsigned_module_policy}`)
            : t("system.unavailable")}
        </span>
        <span style={{ color: tokens.textDim }}>{t("system.release")}</span>
        <span style={{ minWidth: 0, color: releaseColour(system.release.state, tokens) }}>
          {t(`system.releaseState.${system.release.state}`)}
          {system.release.release_tag ? (
            <span style={{ color: tokens.textDim }}> {system.release.release_tag}</span>
          ) : null}
          {system.release.manifest_sha256 ? (
            <span
              title={system.release.manifest_sha256}
              style={{ display: "block", color: tokens.textDim, fontFamily: "monospace" }}
            >
              {system.release.manifest_sha256.slice(0, 12)}
            </span>
          ) : null}
        </span>
        <span style={{ color: tokens.textDim }}>{t("system.ownership")}</span>
        <span
          style={{
            color: bundleOwned
              ? tokens.good
              : system.bundle.ownership.state === "missing"
                ? tokens.textDim
                : tokens.poor,
          }}
        >
          {t(`system.ownershipState.${system.bundle.ownership.state}`)}
        </span>
        {candidates.map(([label, candidate]) => (
          <Fragment key={label}>
            <span style={{ color: tokens.textDim }}>{t(`system.candidate.${label}`)}</span>
            <span style={{ minWidth: 0, color: candidateColour(candidate.state, tokens) }}>
              {t(`system.candidateState.${candidate.state}`)}
              {candidate.origin ? (
                <span style={{ color: tokens.textDim }}>
                  {" "}
                  {t(`system.origin.${candidate.origin}`)}
                </span>
              ) : null}
              {candidate.manifest_sha256 ? (
                <span
                  title={candidate.manifest_sha256}
                  style={{ display: "block", color: tokens.textDim, fontFamily: "monospace" }}
                >
                  {candidate.manifest_sha256.slice(0, 12)}
                </span>
              ) : null}
            </span>
          </Fragment>
        ))}
      </div>

      <div style={{ display: "flex", flexDirection: "column", gap: tokens.gap / 2 }}>
        <strong style={{ fontSize: tokens.fontSize * 0.9 }}>{t("system.modules")}</strong>
        {system.bundle.modules.length > 0 ? (
          system.bundle.modules.map((module) => (
            <div
              key={module.name}
              style={{
                display: "grid",
                gridTemplateColumns: "10px minmax(0, 1fr) auto",
                gap: tokens.gap,
                alignItems: "center",
                minHeight: 28,
                fontSize: tokens.fontSize * 0.85,
              }}
            >
              <span
                aria-hidden="true"
                style={{
                  width: 8,
                  height: 8,
                  borderRadius: "50%",
                  background: module.compatible
                    ? tokens.good
                    : module.loaded
                      ? tokens.poor
                      : tokens.textDim,
                }}
              />
              <span style={{ minWidth: 0, overflowWrap: "anywhere" }}>
                {module.name}
                {module.version ? (
                  <span style={{ color: tokens.textDim }}> {module.version}</span>
                ) : null}
              </span>
              <span style={{ color: module.compatible ? tokens.good : tokens.textDim }}>
                {t("system.abi", {
                  actual: module.actual_abi ?? "-",
                  expected: module.expected_abis.join("/"),
                })}
              </span>
            </div>
          ))
        ) : (
          <span style={{ color: tokens.textDim }}>{t("system.modulesUnknown")}</span>
        )}
        {system.bundle.ownership.reason ? (
          <span style={{ color: tokens.poor, fontSize: tokens.fontSize * 0.82 }}>
            {t(`system.ownershipReason.${system.bundle.ownership.reason}`)}
          </span>
        ) : null}
      </div>

      {onDeveloperMode ? (
        <div style={{ display: "flex", flexDirection: "column", gap: tokens.gap / 2 }}>
          <strong style={{ fontSize: tokens.fontSize * 0.9 }}>{t("system.developer.title")}</strong>
          {system.developer_mode ? (
            <span data-testid="system-developer-warning" style={{ color: tokens.fair }}>
              {t("system.developer.active", { stage: system.minimum_implementation_stage })}
            </span>
          ) : null}
          <ToggleRow
            label={t("system.developer.label")}
            hint={system.developer_mode
              ? capabilityReason(system.actions.set_developer_mode.reason) ?? t("system.developer.enabledHint")
              : t("system.developer.disabledHint")}
            on={system.developer_mode}
            disabled={operationBusy || !system.actions.set_developer_mode.available}
            onToggle={(enabled) => {
              if (enabled) setConfirming("developer");
              else onDeveloperMode(false);
            }}
            testId="system-developer-mode"
            tokens={tokens}
          />
        </div>
      ) : null}

      {system.job.state !== "idle" ? (
        <SystemJobProgress job={system.job} tokens={tokens} />
      ) : null}

      <div style={{ display: "flex", flexDirection: "column", gap: tokens.gap / 2 }}>
        <strong style={{ fontSize: tokens.fontSize * 0.9 }}>{t("system.loadingPolicy")}</strong>
        <div
          role="radiogroup"
          aria-label={t("system.loadingPolicy")}
          style={{
            display: "grid",
            gridTemplateColumns: "repeat(3, minmax(0, 1fr))",
            gap: 2,
            padding: 2,
            background: tokens.surfaceRaised,
            borderRadius: tokens.radius,
          }}
        >
          {system.load_policy_choices.map((policy) => {
            const selected = system.load_policy === policy;
            return (
              <ActionButton
                key={policy}
                role="radio"
                ariaChecked={selected}
                disabled={operationBusy || !system.actions.set_load_policy.available}
                onClick={() => onLoadPolicy(policy)}
                style={{
                  minWidth: 0,
                  minHeight: 38,
                  padding: `${tokens.gap / 2}px 2px`,
                  borderRadius: Math.max(2, tokens.radius - 2),
                  border: selected ? `1px solid ${tokens.accent}` : "1px solid transparent",
                  background: selected ? tokens.surface : "transparent",
                  color: selected ? tokens.text : tokens.textDim,
                  overflowWrap: "anywhere",
                }}
              >
                {t(`system.policy.${policy}`)}
              </ActionButton>
            );
          })}
        </div>
        {system.applies_when_idle ? (
          <span style={{ color: tokens.fair, fontSize: tokens.fontSize * 0.82 }}>
            {t("system.appliesWhenIdle")}
          </span>
        ) : null}
      </div>

      <div style={{ display: "flex", flexWrap: "wrap", gap: tokens.gap / 2 }}>
        <ActionButton
          testId="system-refresh"
          disabled={operationBusy || !system.actions.refresh_platform.available}
          onClick={onRefresh}
          style={{
            minHeight: 38,
            padding: `${tokens.gap / 2}px ${tokens.gap}px`,
            borderRadius: tokens.radius,
            border: `1px solid ${tokens.border}`,
            background: tokens.surfaceRaised,
            color: tokens.text,
          }}
        >
          <FaSyncAlt aria-hidden="true" style={{ marginRight: tokens.gap / 2 }} />
          {t("system.action.refresh")}
        </ActionButton>
        {actions.map(({ id, label, icon: Icon, capability, blockedByRuntime, run }) => (
          <ActionButton
            key={id}
            testId={id}
            disabled={operationBusy || !capability.available || (unsafeRuntime && blockedByRuntime)}
            onClick={run}
            style={{
              minHeight: 38,
              padding: `${tokens.gap / 2}px ${tokens.gap}px`,
              borderRadius: tokens.radius,
              border: `1px solid ${tokens.border}`,
              background: tokens.surfaceRaised,
              color: tokens.text,
              opacity: capability.available && !(unsafeRuntime && blockedByRuntime) ? 1 : 0.45,
            }}
          >
            <Icon aria-hidden="true" style={{ marginRight: tokens.gap / 2 }} />
            {label}
          </ActionButton>
        ))}
      </div>

      {unsafeRuntime ? (
        <span
          data-testid="system-runtime-blocked"
          style={{ color: tokens.poor, fontSize: tokens.fontSize * 0.82 }}
        >
          {t("system.recovery.runtimeBlocked")} {t("system.recovery.useDiagnostics")}
        </span>
      ) : null}

      {confirming ? (
        <div
          data-testid={`system-confirm-${confirming}`}
          style={{
            display: "flex",
            flexDirection: "column",
            gap: tokens.gap,
            padding: tokens.gap,
            border: `1px solid ${tokens.fair}`,
            borderRadius: tokens.radius,
            background: tokens.surfaceRaised,
          }}
        >
          <span>
            {confirming === "developer"
              ? t("system.developer.confirm", { stage: 7 })
              : t(`system.confirm.${confirming}`)}
          </span>
          <div style={{ display: "flex", flexWrap: "wrap", gap: tokens.gap / 2 }}>
            <ActionButton
              testId={`system-confirm-${confirming}-accept`}
              disabled={
                operationBusy ||
                (confirming === "build" && unsafeRuntime) ||
                !(confirming === "build"
                  ? system.actions.build_local.available
                  : confirming === "developer"
                    ? system.actions.set_developer_mode.available
                    : system.actions.remove.available)
              }
              onClick={() => {
                if (confirming === "build") onBuild();
                else if (confirming === "developer") onDeveloperMode?.(true);
                else onRemove();
                setConfirming(null);
              }}
            >
              {confirming === "developer"
                ? t("system.developer.enable")
                : t("system.confirmAction")}
            </ActionButton>
            <ActionButton
              testId={`system-confirm-${confirming}-cancel`}
              disabled={operationBusy}
              onClick={() => setConfirming(null)}
            >
              {t("system.cancelAction")}
            </ActionButton>
          </div>
        </div>
      ) : null}

      {blockedReasons.map((reason) => (
        <span key={reason} style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.82 }}>
          {reason}
        </span>
      ))}
      {system.platform_error || system.settings_error ? (
        <span style={{ color: tokens.poor, overflowWrap: "anywhere" }}>
          {system.platform_error ?? system.settings_error}
        </span>
      ) : null}
    </Section>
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
        <ActionButton
          role="switch"
          ariaChecked={on}
          ariaLabel={t("switch.label")}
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
        </ActionButton>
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
  const controls = useControls();
  if (controls) {
    const Component = controls.Toggle;
    return (
      <Component
        label={label}
        hint={hint}
        on={on}
        disabled={disabled}
        onToggle={onToggle}
        testId={testId}
        tokens={tokens}
      />
    );
  }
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

function Subheading({ children, tokens }: { children: ReactNode; tokens: Tokens }) {
  return (
    <strong
      style={{
        color: tokens.textDim,
        fontSize: tokens.fontSize * 0.82,
        fontWeight: 600,
        marginTop: tokens.gap / 2,
      }}
    >
      {children}
    </strong>
  );
}

function ChoiceSetting<T extends string>({
  label,
  hint,
  value,
  choices,
  choiceLabel,
  disabled,
  testId,
  onChange,
  tokens,
}: {
  label: string;
  hint: string;
  value: T;
  choices: readonly T[];
  choiceLabel: (choice: T) => string;
  disabled: boolean;
  testId: string;
  onChange: (choice: T) => void;
  tokens: Tokens;
}) {
  const controls = useControls();
  if (controls) {
    const Component = controls.Choice;
    return (
      <Component
        label={label}
        hint={hint}
        value={value}
        choices={choices}
        choiceLabel={(choice) => choiceLabel(choice as T)}
        disabled={disabled}
        testId={testId}
        onChange={(choice) => onChange(choice as T)}
        tokens={tokens}
      />
    );
  }
  return (
    <label
      style={{
        display: "grid",
        gridTemplateColumns: "minmax(0, 1fr) minmax(112px, 42%)",
        alignItems: "center",
        gap: tokens.gap,
        minHeight: 48,
      }}
    >
      <span style={{ display: "flex", flexDirection: "column", minWidth: 0 }}>
        <span>{label}</span>
        <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.8 }}>
          {hint}
        </span>
      </span>
      <select
        value={value}
        disabled={disabled}
        data-testid={testId}
        onChange={(event) => onChange(event.target.value as T)}
        style={{
          width: "100%",
          minWidth: 0,
          minHeight: 40,
          padding: `0 ${tokens.gap / 2}px`,
          border: `1px solid ${tokens.border}`,
          borderRadius: tokens.radius,
          background: tokens.surfaceRaised,
          color: tokens.text,
          fontSize: tokens.fontSize * 0.9,
        }}
      >
        {choices.map((choice) => (
          <option key={choice} value={choice}>
            {choiceLabel(choice)}
          </option>
        ))}
      </select>
    </label>
  );
}

function RangeSetting({
  label,
  hint,
  value,
  min,
  max,
  step,
  format,
  disabled,
  testId,
  onCommit,
  tokens,
}: {
  label: string;
  hint: string;
  value: number;
  min: number;
  max: number;
  step: number;
  format: (value: number) => string;
  disabled: boolean;
  testId: string;
  onCommit: (value: number) => void;
  tokens: Tokens;
}) {
  const controls = useControls();
  const [draft, setDraft] = useState(value);
  const dirty = useRef(false);
  const commit = useRef(onCommit);
  commit.current = onCommit;

  useEffect(() => {
    if (!dirty.current) setDraft(value);
  }, [value]);

  useEffect(() => {
    if (!dirty.current) return undefined;
    const timer = window.setTimeout(() => {
      dirty.current = false;
      commit.current(draft);
    }, 150);
    return () => window.clearTimeout(timer);
  }, [draft]);

  if (controls) {
    const Component = controls.Range;
    return (
      <Component
        label={label}
        hint={hint}
        value={value}
        min={min}
        max={max}
        step={step}
        format={format}
        disabled={disabled}
        testId={testId}
        onCommit={onCommit}
        tokens={tokens}
      />
    );
  }

  return (
    <label
      style={{
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap / 2,
        minHeight: 48,
      }}
    >
      <span style={{ display: "flex", justifyContent: "space-between", gap: tokens.gap }}>
        <span>{label}</span>
        <span style={{ color: tokens.textDim, fontVariantNumeric: "tabular-nums" }}>
          {format(draft)}
        </span>
      </span>
      <input
        type="range"
        min={min}
        max={max}
        step={step}
        value={draft}
        disabled={disabled}
        data-testid={testId}
        onChange={(event) => {
          dirty.current = true;
          setDraft(Number(event.target.value));
        }}
        style={{ width: "100%", accentColor: tokens.accent }}
      />
      <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.82 }}>
        {hint}
      </span>
    </label>
  );
}

export function InputSection({
  input,
  busy = false,
  onPollMode,
  tokens = defaultTokens,
}: Themed & {
  input: InputStatus;
  busy?: boolean;
  onPollMode: (mode: HidPollMode) => void;
}) {
  return (
    <Section title={t("section.input")} tokens={tokens}>
      <Subheading tokens={tokens}>{t("input.polling")}</Subheading>
      <div
        role="radiogroup"
        aria-label={t("input.polling")}
        style={{
          display: "grid",
          gridTemplateColumns: `repeat(${input.poll_mode_choices.length}, minmax(0, 1fr))`,
          gap: 2,
          padding: 2,
          borderRadius: tokens.radius,
          background: tokens.surfaceRaised,
        }}
      >
        {input.poll_mode_choices.map((mode) => {
          const selected = input.poll_mode === mode;
          const realtime = mode === "realtime";
          return (
            <ActionButton
              key={mode}
              role="radio"
              ariaChecked={selected}
              testId={`input-poll-${mode}`}
              disabled={busy}
              onClick={() => onPollMode(mode)}
              style={{
                minWidth: 0,
                minHeight: 48,
                padding: `${tokens.gap / 2}px 2px`,
                border: selected ? `1px solid ${tokens.accent}` : "1px solid transparent",
                borderRadius: Math.max(2, tokens.radius - 2),
                background: selected ? tokens.surface : "transparent",
                color: selected ? tokens.text : tokens.textDim,
                cursor: busy ? "default" : "pointer",
                fontSize: tokens.fontSize * 0.88,
                fontWeight: selected ? 600 : 400,
                lineHeight: 1.25,
              }}
            >
              <span style={{ display: "block" }}>
                {realtime ? t("input.realtime") : `${mode} Hz`}
              </span>
              <span style={{ display: "block", fontSize: tokens.fontSize * 0.72 }}>
                {realtime
                  ? t("input.freshOnly")
                  : t("input.fixedInterval", { milliseconds: (1000 / Number(mode)).toFixed(0) })}
              </span>
            </ActionButton>
          );
        })}
      </div>
      <span style={{ color: tokens.textDim, fontSize: tokens.fontSize * 0.82 }}>
        {t("input.pollingHint")}
      </span>
    </Section>
  );
}

export function ControllerSection({
  controller,
  busy = false,
  onRumbleIntensityAdjustment,
  onHapticsIntensityAdjustment,
  onTriggerIntensityAdjustment,
  onIdleDisconnect,
  tokens = defaultTokens,
}: Themed & {
  controller: ControllerStatus;
  busy?: boolean;
  onRumbleIntensityAdjustment?: (adjustment: number) => void;
  onHapticsIntensityAdjustment?: (adjustment: number) => void;
  onTriggerIntensityAdjustment?: (adjustment: number) => void;
  onIdleDisconnect?: (minutes: number) => void;
}) {
  return (
    <Section title={t("section.controller")} tokens={tokens}>
      <Subheading tokens={tokens}>{t("controller.response")}</Subheading>
      {onRumbleIntensityAdjustment ? (
        <RangeSetting
          label={t("controller.rumbleIntensity")}
          hint={t("controller.rumbleIntensityHint")}
          value={controller.rumble_intensity_adjustment}
          min={controller.intensity_adjustment_min}
          max={controller.intensity_adjustment_max}
          step={controller.intensity_adjustment_step}
          format={formatSignedAdjustment}
          disabled={busy}
          testId="controller-rumble-intensity"
          onCommit={onRumbleIntensityAdjustment}
          tokens={tokens}
        />
      ) : null}
      {onHapticsIntensityAdjustment ? (
        <RangeSetting
          label={t("controller.hapticsIntensity")}
          hint={t("controller.hapticsIntensityHint")}
          value={controller.haptics_intensity_adjustment}
          min={controller.intensity_adjustment_min}
          max={controller.intensity_adjustment_max}
          step={controller.intensity_adjustment_step}
          format={formatSignedAdjustment}
          disabled={busy}
          testId="controller-haptics-intensity"
          onCommit={onHapticsIntensityAdjustment}
          tokens={tokens}
        />
      ) : null}
      {onTriggerIntensityAdjustment ? (
        <RangeSetting
          label={t("controller.triggerIntensity")}
          hint={t("controller.triggerIntensityHint")}
          value={controller.trigger_intensity_adjustment}
          min={controller.intensity_adjustment_min}
          max={controller.intensity_adjustment_max}
          step={controller.intensity_adjustment_step}
          format={formatSignedAdjustment}
          disabled={busy}
          testId="controller-trigger-intensity"
          onCommit={onTriggerIntensityAdjustment}
          tokens={tokens}
        />
      ) : null}
      <Subheading tokens={tokens}>{t("controller.power")}</Subheading>
      {onIdleDisconnect ? (
        <RangeSetting
          label={t("controller.idleDisconnect")}
          hint={t("controller.idleDisconnectHint")}
          value={controller.idle_disconnect_minutes}
          min={controller.idle_disconnect_min_minutes}
          max={controller.idle_disconnect_max_minutes}
          step={controller.idle_disconnect_step_minutes}
          format={(value) =>
            value === 0
              ? t("value.off")
              : t("controller.idleMinutes", { value })
          }
          disabled={busy}
          testId="controller-idle-disconnect"
          onCommit={onIdleDisconnect}
          tokens={tokens}
        />
      ) : null}
    </Section>
  );
}

function formatSignedAdjustment(value: number): string {
  return `${value > 0 ? "+" : ""}${value}%`;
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
  onOutputRoute,
  onHaptics,
  onMic,
  onMicrophoneSource,
  onSpeakerHardwareGain,
  onBuffer,
  onInterval,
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
  onOutputRoute: (route: AudioOutputRoute) => void;
  onHaptics: (on: boolean) => void;
  onMic: (on: boolean) => void;
  onMicrophoneSource: (source: MicrophoneSource) => void;
  onSpeakerHardwareGain?: (gain: number) => void;
  onBuffer?: (len: number) => void;
  onInterval?: (intervalUs: number) => void;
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
      <Subheading tokens={tokens}>{t("audio.routing")}</Subheading>
      <ChoiceSetting
        label={t("audio.outputRoute")}
        hint={t("audio.outputRouteHint")}
        value={audio.output_route}
        choices={audio.output_route_choices}
        choiceLabel={(route) => t(`audio.outputRouteChoice.${route}`)}
        disabled={busy}
        testId="audio-output-route"
        onChange={onOutputRoute}
        tokens={tokens}
      />
      <ToggleRow
        label={t("audio.haptics")}
        hint={t("audio.hapticsHint")}
        on={audio.haptics}
        disabled={busy}
        onToggle={onHaptics}
        tokens={tokens}
        testId="audio-haptics"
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
      <ChoiceSetting
        label={t("audio.microphoneSource")}
        hint={t("audio.microphoneSourceHint")}
        value={audio.microphone_source}
        choices={audio.microphone_source_choices}
        choiceLabel={(source) => t(`audio.microphoneSourceChoice.${source}`)}
        disabled={busy}
        testId="audio-microphone-source"
        onChange={onMicrophoneSource}
        tokens={tokens}
      />
      {bridged && audio.mic && audio.microphone_source !== "off" ? (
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
      <Subheading tokens={tokens}>{t("audio.hardware")}</Subheading>
      {onSpeakerHardwareGain ? (
        <RangeSetting
          label={t("audio.speakerHardwareGain")}
          hint={t("audio.speakerHardwareGainHint")}
          value={audio.speaker_hardware_gain}
          min={0}
          max={audio.speaker_hardware_gain_max}
          step={1}
          format={(value) =>
            value === 0
              ? t("value.automatic")
              : t("audio.hardwareGainLevel", {
                  value,
                  max: audio.speaker_hardware_gain_max,
                })
          }
          disabled={busy}
          testId="audio-speaker-hardware-gain"
          onCommit={onSpeakerHardwareGain}
          tokens={tokens}
        />
      ) : null}
      <Subheading tokens={tokens}>{t("audio.timing")}</Subheading>
      {onBuffer ? (
        <RangeSetting
          label={t("audio.buffer")}
          hint={t("audio.bufferHint")}
          value={audio.buffer_len}
          min={audio.buffer_len_min}
          max={audio.buffer_len_max}
          step={1}
          format={(value) => t("audio.bufferUnit", { value })}
          disabled={busy}
          testId="audio-buffer"
          onCommit={onBuffer}
          tokens={tokens}
        />
      ) : null}
      {onInterval ? (
        <RangeSetting
          label={t("audio.interval")}
          hint={t("audio.intervalHint")}
          value={audio.interval_us}
          min={audio.interval_us_min}
          max={audio.interval_us_max}
          step={1}
          format={(value) => t("audio.intervalUnit", { value: (value / 1000).toFixed(3) })}
          disabled={busy}
          testId="audio-interval"
          onCommit={onInterval}
          tokens={tokens}
        />
      ) : null}
      {onTrim ? (
        <Disclosure testId="audio-trim" summary={t("audio.trim")} tokens={tokens}>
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
                <RangeSetting
                  key={channel}
                  label={t(label)}
                  hint={t("audio.trimValue", {
                    decibels: `${decibels > 0 ? "+" : ""}${decibels.toFixed(2)}`,
                    linear: linear.toFixed(2),
                  })}
                  value={millibels}
                  min={audio.trim.min_mb}
                  max={audio.trim.max_mb}
                  step={audio.trim.step_mb}
                  format={(value) => {
                    const db = value / 100;
                    return `${db > 0 ? "+" : ""}${db.toFixed(2)} dB`;
                  }}
                  disabled={busy}
                  testId={`audio-trim-${channel}`}
                  onCommit={(value) => onTrim(channel, value)}
                  tokens={tokens}
                />
              );
            })}
            {onResetTrim ? (
              <ActionButton
                testId="audio-trim-reset"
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
              </ActionButton>
            ) : null}
          </div>
        </Disclosure>
      ) : null}
      {onSelfTest ? (
        <div style={{ display: "flex", flexDirection: "column", gap: tokens.gap / 2 }}>
          <Subheading tokens={tokens}>{t("audio.test")}</Subheading>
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
              <ActionButton
                key={testId}
                testId={testId}
                disabled={busy || !bridged || testing}
                onClick={() => onSelfTest({ ...what })}
                style={{
                  flex: "1 1 auto",
                  minHeight: 48,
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
              </ActionButton>
            ))}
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
  expanded = false,
  tokens = defaultTokens,
}: Themed & {
  status: Status;
  telemetry: Telemetry | null;
  connection: Connection;
  daemonVersion: number;
  expanded?: boolean;
}) {
  const rows: [string, string][] = [
    [t("diagnostics.state"), status.state],
    [t("diagnostics.systemState"), status.system.state],
    [t("diagnostics.moduleOwnership"), status.system.bundle.ownership.state],
    [t("diagnostics.connection"), connection.kind],
    [t("diagnostics.protocol"), String(daemonVersion)],
    [t("diagnostics.loadPolicy"), status.system.load_policy],
    [t("diagnostics.developerMode"), String(status.system.developer_mode)],
    [t("diagnostics.minimumStage"), String(status.system.minimum_implementation_stage)],
    [t("diagnostics.release"), releaseDiagnostic(status.system.release)],
    [
      t("diagnostics.selectedCandidate"),
      candidateDiagnostic(status.system.candidates.selected),
    ],
    [
      t("diagnostics.knownGoodCandidate"),
      candidateDiagnostic(status.system.candidates.last_known_good),
    ],
    [
      t("diagnostics.kernelJob"),
      [
        `id=${status.system.job.id}`,
        status.system.job.state,
        status.system.job.kind,
        status.system.job.manifest_sha256,
        status.system.job.reason,
      ]
        .filter(Boolean)
        .join(" "),
    ],
    [
      t("diagnostics.pollMode"),
      status.input.poll_mode === "realtime"
        ? t("input.realtime")
        : `${status.input.poll_mode} Hz`,
    ],
    [t("diagnostics.outputRoute"), status.audio.output_route],
    [t("diagnostics.haptics"), String(status.audio.haptics)],
    [
      t("diagnostics.rumbleIntensity"),
      formatSignedAdjustment(status.controller.rumble_intensity_adjustment),
    ],
    [
      t("diagnostics.hapticsIntensity"),
      formatSignedAdjustment(status.controller.haptics_intensity_adjustment),
    ],
    [t("diagnostics.microphone"), String(status.audio.mic)],
    [t("diagnostics.microphoneSource"), status.audio.microphone_source],
    [t("diagnostics.speakerHardwareGain"), String(status.audio.speaker_hardware_gain)],
    [
      t("diagnostics.triggerIntensity"),
      formatSignedAdjustment(status.controller.trigger_intensity_adjustment),
    ],
    [
      t("diagnostics.idleDisconnect"),
      `${status.controller.idle_disconnect_minutes} min`,
    ],
    [t("diagnostics.audioBuffer"), String(status.audio.buffer_len)],
    [t("diagnostics.audioInterval"), `${status.audio.interval_us} us`],
  ];
  if (status.system.bundle.ownership.manifest_sha256) {
    rows.push([
      t("diagnostics.moduleManifest"),
      status.system.bundle.ownership.manifest_sha256,
    ]);
  }
  if (status.system.bundle.ownership.detail) {
    rows.push([t("diagnostics.moduleOwnershipDetail"), status.system.bundle.ownership.detail]);
  }
  if (status.system.candidates.selected.detail) {
    rows.push([
      t("diagnostics.selectedCandidateDetail"),
      status.system.candidates.selected.detail,
    ]);
  }
  if (status.system.candidates.last_known_good.detail) {
    rows.push([
      t("diagnostics.knownGoodCandidateDetail"),
      status.system.candidates.last_known_good.detail,
    ]);
  }
  if (status.system.job.detail) {
    rows.push([t("diagnostics.kernelJobDetail"), status.system.job.detail]);
  }
  if (status.system.release.detail) {
    rows.push([t("diagnostics.releaseDetail"), status.system.release.detail]);
  }
  if (status.system.platform) {
    rows.push(
      [t("diagnostics.provider"), status.system.platform.provider],
      [t("diagnostics.kernel"), status.system.platform.target.kernel_release],
      [t("diagnostics.architecture"), status.system.platform.target.architecture],
      [
        t("diagnostics.unsignedPolicy"),
        status.system.platform.security.unsigned_module_policy,
      ],
      [t("diagnostics.buildReadiness"), status.system.platform.build.readiness],
    );
  }
  for (const module of status.system.bundle.modules) {
    rows.push([
      module.name,
      `${module.loaded ? "loaded" : "missing"} abi=${module.actual_abi ?? "-"} expected=${module.expected_abis.join("/")}`,
    ]);
  }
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
    <Disclosure
      defaultOpen={expanded}
      summary={t("section.diagnostics")}
      style={{ ...base(tokens) }}
      summaryStyle={{ color: tokens.textDim }}
      tokens={tokens}
    >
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
    </Disclosure>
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
