import { useCallback, useEffect, useRef, useState } from "react";

import { t } from "@ds5bridge/core";

import { defaultTokens, type Tokens } from "./tokens.js";
import { ActionButton } from "./controls.js";

export interface BootstrapStatus {
  schema: 2;
  package_version: string;
  package_release: string;
  architecture: string;
  installed: boolean;
  current_release: string | null;
  update_available: boolean;
  service_enabled: boolean;
  daemon_running: boolean;
  daemon_start_required: boolean;
  integration_active: boolean;
  integration_activation_required: boolean;
  remove_available: boolean;
  remove_blocked_reason: "runtime_not_empty" | "not_installed" | null;
  runtime_residue: string[];
  integration_residue: string[];
  retained_state: boolean;
  retained_data: string[];
  purge_available: boolean;
  purge_blocked_reason:
    | "retained_state_unsafe"
    | "no_retained_state"
    | "system_integration_present"
    | "daemon_running"
    | "runtime_not_empty"
    | null;
  purge_error?: string;
  changed?: boolean;
  started?: boolean;
  setup_completed?: boolean;
  removed?: boolean;
  purged?: boolean;
  purged_data?: string[];
  previous_release?: string | null;
}

export type BootstrapResponse =
  | { ok: true; status: BootstrapStatus }
  | { ok: false; error_code: string; error: string };

export interface BootstrapAdapter {
  status(): Promise<BootstrapResponse>;
  install(): Promise<BootstrapResponse>;
  start(): Promise<BootstrapResponse>;
  completeSetup(): Promise<BootstrapResponse>;
}

export interface BootstrapController {
  phase:
    | "idle"
    | "checking"
    | "ready"
    | "installing"
    | "starting"
    | "completing"
    | "error";
  status: BootstrapStatus | null;
  error: string | null;
  refresh(): void;
  install(): void;
  start(): void;
  completeSetup(): void;
}

export type BootstrapInstallAction = "install" | "repair" | "update";

/** Distinguish a first install from repairing an already recorded release. */
export function bootstrapInstallAction(
  status: BootstrapStatus,
): BootstrapInstallAction {
  if (!status.installed) {
    return status.current_release === null ? "install" : "repair";
  }
  return status.update_available ? "update" : "install";
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Keep Decky's fixed system operations available independently of daemon reachability. */
export function useBootstrap(
  adapter: BootstrapAdapter | undefined,
  enabled: boolean,
): BootstrapController | undefined {
  const [phase, setPhase] = useState<BootstrapController["phase"]>("idle");
  const [status, setStatus] = useState<BootstrapStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const generation = useRef(0);

  const refresh = useCallback(() => {
    if (!adapter || !enabled) return;
    const request = ++generation.current;
    setPhase("checking");
    setError(null);
    void adapter
      .status()
      .then((response) => {
        if (request !== generation.current) return;
        if (response.ok) {
          setStatus(response.status);
          setPhase("ready");
        } else {
          setError(response.error);
          setPhase("error");
        }
      })
      .catch((reason: unknown) => {
        if (request !== generation.current) return;
        setError(describe(reason));
        setPhase("error");
      });
  }, [adapter, enabled]);

  useEffect(() => {
    if (!adapter || !enabled) {
      generation.current += 1;
      setPhase("idle");
      return;
    }
    refresh();
    return () => {
      generation.current += 1;
    };
  }, [adapter, enabled, refresh]);

  const install = useCallback(() => {
    if (
      !adapter ||
      !enabled ||
      phase === "checking" ||
      phase === "installing" ||
      phase === "starting" ||
      phase === "completing"
    ) {
      return;
    }
    const request = ++generation.current;
    setPhase("installing");
    setError(null);
    void adapter
      .install()
      .then((response) => {
        if (request !== generation.current) return;
        if (response.ok) {
          setStatus(response.status);
          setPhase("ready");
        } else {
          setError(response.error);
          setPhase("error");
        }
      })
      .catch((reason: unknown) => {
        if (request !== generation.current) return;
        setError(describe(reason));
        setPhase("error");
      });
  }, [adapter, enabled, phase]);

  const start = useCallback(() => {
    if (
      !adapter ||
      !enabled ||
      phase === "checking" ||
      phase === "installing" ||
      phase === "starting" ||
      phase === "completing"
    ) {
      return;
    }
    const request = ++generation.current;
    setPhase("starting");
    setError(null);
    void adapter
      .start()
      .then((response) => {
        if (request !== generation.current) return;
        if (response.ok) {
          setStatus(response.status);
          setPhase("ready");
        } else {
          setError(response.error);
          setPhase("error");
        }
      })
      .catch((reason: unknown) => {
        if (request !== generation.current) return;
        setError(describe(reason));
        setPhase("error");
      });
  }, [adapter, enabled, phase]);

  const completeSetup = useCallback(() => {
    if (
      !adapter ||
      !enabled ||
      phase === "checking" ||
      phase === "installing" ||
      phase === "starting" ||
      phase === "completing"
    ) {
      return;
    }
    const request = ++generation.current;
    setPhase("completing");
    setError(null);
    void adapter
      .completeSetup()
      .then((response) => {
        if (request !== generation.current) return;
        if (response.ok) {
          setStatus(response.status);
          setPhase("ready");
        } else {
          setError(response.error);
          setPhase("error");
        }
      })
      .catch((reason: unknown) => {
        if (request !== generation.current) return;
        setError(describe(reason));
        setPhase("error");
      });
  }, [adapter, enabled, phase]);

  if (!adapter) return undefined;
  return {
    phase,
    status,
    error,
    refresh: () => void refresh(),
    install,
    start,
    completeSetup,
  };
}

function shortRelease(value: string | null): string {
  return value ? value.slice(0, 12) : "—";
}

export function BootstrapNotice({
  bootstrap,
  tokens = defaultTokens,
}: {
  bootstrap: BootstrapController;
  tokens?: Tokens;
}) {
  const [confirming, setConfirming] = useState(false);
  const status = bootstrap.status;
  const busy =
    bootstrap.phase === "checking" ||
    bootstrap.phase === "installing" ||
    bootstrap.phase === "starting" ||
    bootstrap.phase === "completing";
  const action = status ? bootstrapInstallAction(status) : "install";

  useEffect(() => {
    if (
      bootstrap.phase === "ready" &&
      (status?.changed || status?.started || status?.daemon_start_required === false)
    ) {
      setConfirming(false);
    }
  }, [
    bootstrap.phase,
    status?.changed,
    status?.daemon_start_required,
    status?.started,
  ]);

  return (
    <section
      role="status"
      data-testid="bootstrap-notice"
      style={{
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap,
        padding: tokens.gap * 1.5,
        background: tokens.surfaceRaised,
        border: `1px solid ${bootstrap.phase === "error" ? tokens.poor : tokens.border}`,
        borderRadius: tokens.radius,
        color: tokens.textDim,
      }}
    >
      <strong style={{ color: tokens.text }}>{t("bootstrap.title")}</strong>

      {bootstrap.phase === "checking" || bootstrap.phase === "idle" ? (
        <span>{t("bootstrap.checking")}</span>
      ) : null}

      {bootstrap.phase === "error" ? (
        <>
          <span>{t("bootstrap.error")}</span>
          {bootstrap.error ? <code style={{ overflowWrap: "anywhere" }}>{bootstrap.error}</code> : null}
          <ActionButton testId="bootstrap-retry" onClick={bootstrap.refresh}>
            {t("bootstrap.retry")}
          </ActionButton>
        </>
      ) : null}

      {status && bootstrap.phase !== "error" ? (
        <>
          <span>
            {!status.installed && status.current_release !== null
              ? t("bootstrap.damaged", { release: shortRelease(status.current_release) })
              : status.installed
              ? t("bootstrap.installed", { release: shortRelease(status.current_release) })
              : t("bootstrap.missing")}
          </span>
          <span>{t("bootstrap.package", { version: status.package_version })}</span>

          {status.installed && !status.update_available ? (
            status.daemon_running ? (
              <span>{t("bootstrap.serviceReady")}</span>
            ) : (
              <>
                <span>{t("bootstrap.recovery")}</span>
                <ActionButton
                  testId="bootstrap-start"
                  disabled={busy}
                  onClick={bootstrap.start}
                >
                  {bootstrap.phase === "starting"
                    ? t("bootstrap.workingStart")
                    : t("bootstrap.action.start")}
                </ActionButton>
              </>
            )
          ) : confirming ? (
            <>
              <span>{t("bootstrap.confirm")}</span>
              <ul style={{ margin: 0, paddingLeft: 20, overflowWrap: "anywhere" }}>
                <li>{t("bootstrap.change.versioned")}</li>
                <li>{t("bootstrap.change.service")}</li>
                <li>{t("bootstrap.change.audio")}</li>
                <li>{t("bootstrap.change.startsService")}</li>
                {action === "update" ? (
                  <>
                    <li>{t("bootstrap.change.updateStopsBridge")}</li>
                    <li>{t("bootstrap.change.updateRequiresSetup")}</li>
                  </>
                ) : null}
                {action === "repair" ? (
                  <>
                    <li>{t("bootstrap.change.repairStopsBridge")}</li>
                    <li>{t("bootstrap.change.repairRequiresSetup")}</li>
                  </>
                ) : null}
              </ul>
              <div style={{ display: "flex", gap: tokens.gap }}>
                <ActionButton
                  testId="bootstrap-confirm"
                  disabled={busy}
                  onClick={bootstrap.install}
                >
                  {bootstrap.phase === "installing"
                    ? t(action === "repair" ? "bootstrap.workingRepair" : "bootstrap.working")
                    : t(`bootstrap.action.confirm.${action}`)}
                </ActionButton>
                <ActionButton
                  testId="bootstrap-cancel"
                  disabled={busy}
                  onClick={() => setConfirming(false)}
                >
                  {t("bootstrap.action.cancel")}
                </ActionButton>
              </div>
            </>
          ) : (
            <ActionButton
              testId={`bootstrap-${action}`}
              disabled={busy}
              onClick={() => setConfirming(true)}
            >
              {t(`bootstrap.action.${action}`)}
            </ActionButton>
          )}
        </>
      ) : null}
    </section>
  );
}
