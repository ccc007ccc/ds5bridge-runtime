import { useCallback, useEffect, useRef, useState } from "react";

import { t } from "@ds5bridge/core";

import { defaultTokens, type Tokens } from "./tokens.js";

export interface BootstrapStatus {
  schema: 1;
  package_version: string;
  package_release: string;
  architecture: string;
  installed: boolean;
  current_release: string | null;
  update_available: boolean;
  service_enabled: boolean;
  daemon_running: boolean;
  activation_required: boolean;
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
  activated?: boolean;
  removed?: boolean;
  purged?: boolean;
  purged_data?: string[];
  previous_release?: string | null;
  activation_reason?: string;
}

export type BootstrapResponse =
  | { ok: true; status: BootstrapStatus }
  | { ok: false; error_code: string; error: string };

export interface BootstrapAdapter {
  status(): Promise<BootstrapResponse>;
  install(): Promise<BootstrapResponse>;
  activate(): Promise<BootstrapResponse>;
  remove(): Promise<BootstrapResponse>;
  purge(): Promise<BootstrapResponse>;
}

export interface BootstrapController {
  phase:
    | "idle"
    | "checking"
    | "ready"
    | "installing"
    | "activating"
    | "removing"
    | "purging"
    | "error";
  status: BootstrapStatus | null;
  error: string | null;
  refresh(): void;
  install(): void;
  activate(): void;
  remove(): void;
  purge(): void;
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
      phase === "activating" ||
      phase === "removing" ||
      phase === "purging"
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

  const activate = useCallback(() => {
    if (
      !adapter ||
      !enabled ||
      phase === "checking" ||
      phase === "installing" ||
      phase === "activating" ||
      phase === "removing" ||
      phase === "purging"
    ) {
      return;
    }
    const request = ++generation.current;
    setPhase("activating");
    setError(null);
    void adapter
      .activate()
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

  const remove = useCallback(() => {
    if (
      !adapter ||
      !enabled ||
      phase === "checking" ||
      phase === "installing" ||
      phase === "activating" ||
      phase === "removing" ||
      phase === "purging"
    ) {
      return;
    }
    const request = ++generation.current;
    setPhase("removing");
    setError(null);
    void adapter
      .remove()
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

  const purge = useCallback(() => {
    if (
      !adapter ||
      !enabled ||
      phase === "checking" ||
      phase === "installing" ||
      phase === "activating" ||
      phase === "removing" ||
      phase === "purging"
    ) {
      return;
    }
    const request = ++generation.current;
    setPhase("purging");
    setError(null);
    void adapter
      .purge()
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
    activate,
    remove,
    purge,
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
  const [confirming, setConfirming] = useState<"install" | "activate" | null>(null);
  const status = bootstrap.status;
  const busy =
    bootstrap.phase === "checking" ||
    bootstrap.phase === "installing" ||
    bootstrap.phase === "activating" ||
    bootstrap.phase === "removing" ||
    bootstrap.phase === "purging";
  const action = status?.installed && status.update_available ? "update" : "install";

  useEffect(() => {
    if (
      bootstrap.phase === "ready" &&
      (status?.changed ||
        status?.activated ||
        status?.removed ||
        status?.activation_required === false)
    ) {
      setConfirming(null);
    }
  }, [
    bootstrap.phase,
    status?.activated,
    status?.activation_required,
    status?.changed,
    status?.removed,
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
          <button type="button" data-testid="bootstrap-retry" onClick={bootstrap.refresh}>
            {t("bootstrap.retry")}
          </button>
        </>
      ) : null}

      {status && bootstrap.phase !== "error" ? (
        <>
          <span>
            {status.installed
              ? t("bootstrap.installed", { release: shortRelease(status.current_release) })
              : t("bootstrap.missing")}
          </span>
          <span>{t("bootstrap.package", { version: status.package_version })}</span>

          {status.installed && !status.update_available ? (
            status.daemon_running && !status.activation_required ? (
              <span>{t("bootstrap.active")}</span>
            ) : confirming === "activate" ? (
              <>
                <span>{t("bootstrap.activationConfirm")}</span>
                <ul style={{ margin: 0, paddingLeft: 20, overflowWrap: "anywhere" }}>
                  <li>{t("bootstrap.activationChange.bluetooth")}</li>
                  <li>{t("bootstrap.activationChange.service")}</li>
                  <li>{t("bootstrap.activationChange.module")}</li>
                </ul>
                <div style={{ display: "flex", gap: tokens.gap }}>
                  <button
                    type="button"
                    data-testid="bootstrap-confirm-activate"
                    disabled={busy}
                    onClick={bootstrap.activate}
                  >
                    {bootstrap.phase === "activating"
                      ? t("bootstrap.workingActivate")
                      : t("bootstrap.action.confirm.activate")}
                  </button>
                  <button
                    type="button"
                    data-testid="bootstrap-cancel"
                    disabled={busy}
                    onClick={() => setConfirming(null)}
                  >
                    {t("bootstrap.action.cancel")}
                  </button>
                </div>
              </>
            ) : (
              <>
                <span>{t("bootstrap.activation")}</span>
                <button
                  type="button"
                  data-testid="bootstrap-activate"
                  disabled={busy}
                  onClick={() => setConfirming("activate")}
                >
                  {t("bootstrap.action.activate")}
                </button>
              </>
            )
          ) : confirming === "install" ? (
            <>
              <span>{t("bootstrap.confirm")}</span>
              <ul style={{ margin: 0, paddingLeft: 20, overflowWrap: "anywhere" }}>
                <li>{t("bootstrap.change.versioned")}</li>
                <li>{t("bootstrap.change.service")}</li>
                <li>{t("bootstrap.change.audio")}</li>
                <li>{t("bootstrap.change.noStart")}</li>
              </ul>
              <div style={{ display: "flex", gap: tokens.gap }}>
                <button
                  type="button"
                  data-testid="bootstrap-confirm"
                  disabled={busy}
                  onClick={bootstrap.install}
                >
                  {bootstrap.phase === "installing"
                    ? t("bootstrap.working")
                    : t(`bootstrap.action.confirm.${action}`)}
                </button>
                <button
                  type="button"
                  data-testid="bootstrap-cancel"
                  disabled={busy}
                  onClick={() => setConfirming(null)}
                >
                  {t("bootstrap.action.cancel")}
                </button>
              </div>
            </>
          ) : (
            <button
              type="button"
              data-testid="bootstrap-install"
              disabled={busy}
              onClick={() => setConfirming("install")}
            >
              {t(`bootstrap.action.${action}`)}
            </button>
          )}
        </>
      ) : null}
    </section>
  );
}

export function BootstrapMaintenance({
  bootstrap,
  tokens = defaultTokens,
}: {
  bootstrap: BootstrapController;
  tokens?: Tokens;
}) {
  const [confirming, setConfirming] = useState<"remove" | "purge" | null>(null);
  const status = bootstrap.status;
  const busy =
    bootstrap.phase === "checking" ||
    bootstrap.phase === "installing" ||
    bootstrap.phase === "activating" ||
    bootstrap.phase === "removing" ||
    bootstrap.phase === "purging";

  useEffect(() => {
    if (
      bootstrap.phase === "error" ||
      (bootstrap.phase === "ready" && (status?.removed || status?.purged))
    ) {
      setConfirming(null);
    }
  }, [bootstrap.phase, status?.purged, status?.removed]);

  return (
    <section
      data-testid="bootstrap-maintenance"
      style={{
        display: "flex",
        flexDirection: "column",
        gap: tokens.gap,
        padding: tokens.gap * 1.5,
        background: tokens.surface,
        border: `1px solid ${bootstrap.phase === "error" ? tokens.poor : tokens.border}`,
        borderRadius: tokens.radius,
        color: tokens.textDim,
      }}
    >
      <strong style={{ color: tokens.text }}>{t("bootstrap.maintenance.title")}</strong>

      {bootstrap.phase === "checking" || bootstrap.phase === "idle" ? (
        <span>{t("bootstrap.checking")}</span>
      ) : null}

      {bootstrap.phase === "error" ? (
        <>
          <span>{t("bootstrap.error")}</span>
          {bootstrap.error ? (
            <code style={{ overflowWrap: "anywhere" }}>{bootstrap.error}</code>
          ) : null}
          <button type="button" data-testid="bootstrap-maintenance-retry" onClick={bootstrap.refresh}>
            {t("bootstrap.retry")}
          </button>
        </>
      ) : null}

      {status && bootstrap.phase !== "error" ? (
        <>
          <span>
            {status.installed
              ? t("bootstrap.maintenance.installed", {
                  release: shortRelease(status.current_release),
                })
              : status.removed && status.retained_state
                ? t("bootstrap.maintenance.removed")
                : status.purged
                  ? t("bootstrap.maintenance.purged")
                  : t("bootstrap.maintenance.notInstalled")}
          </span>

          {status.installed ? (
            confirming === "remove" ? (
              <>
                <span>{t("bootstrap.maintenance.confirm")}</span>
                <ul style={{ margin: 0, paddingLeft: 20, overflowWrap: "anywhere" }}>
                  <li>{t("bootstrap.maintenance.change.daemon")}</li>
                  <li>{t("bootstrap.maintenance.change.files")}</li>
                  <li>{t("bootstrap.maintenance.change.bluetooth")}</li>
                  <li>{t("bootstrap.maintenance.change.retain")}</li>
                </ul>
                <div style={{ display: "flex", gap: tokens.gap, flexWrap: "wrap" }}>
                  <button
                    type="button"
                    data-testid="bootstrap-confirm-remove"
                    disabled={busy || !status.remove_available}
                    onClick={bootstrap.remove}
                  >
                    {bootstrap.phase === "removing"
                      ? t("bootstrap.workingRemove")
                      : t("bootstrap.action.confirm.remove")}
                  </button>
                  <button
                    type="button"
                    data-testid="bootstrap-cancel-remove"
                    disabled={busy}
                    onClick={() => setConfirming(null)}
                  >
                    {t("bootstrap.action.cancel")}
                  </button>
                </div>
              </>
            ) : (
              <div style={{ display: "flex", gap: tokens.gap, flexWrap: "wrap" }}>
                <button
                  type="button"
                  data-testid="bootstrap-remove"
                  disabled={busy || !status.remove_available}
                  onClick={() => setConfirming("remove")}
                  style={{ opacity: status.remove_available ? 1 : 0.45 }}
                >
                  {t("bootstrap.action.remove")}
                </button>
                <button
                  type="button"
                  data-testid="bootstrap-maintenance-refresh"
                  disabled={busy}
                  onClick={bootstrap.refresh}
                >
                  {t("bootstrap.maintenance.refresh")}
                </button>
              </div>
            )
          ) : null}

          {status.retained_state ? (
            confirming === "purge" ? (
              <>
                <span>{t("bootstrap.maintenance.purgeConfirm")}</span>
                <ul style={{ margin: 0, paddingLeft: 20, overflowWrap: "anywhere" }}>
                  <li>{t("bootstrap.maintenance.purgeChange.versions")}</li>
                  <li>{t("bootstrap.maintenance.purgeChange.settings")}</li>
                  <li>{t("bootstrap.maintenance.purgeChange.kernel")}</li>
                  <li>{t("bootstrap.maintenance.purgeChange.safety")}</li>
                </ul>
                <div style={{ display: "flex", gap: tokens.gap, flexWrap: "wrap" }}>
                  <button
                    type="button"
                    data-testid="bootstrap-confirm-purge"
                    disabled={busy || !status.purge_available}
                    onClick={bootstrap.purge}
                  >
                    {bootstrap.phase === "purging"
                      ? t("bootstrap.workingPurge")
                      : t("bootstrap.action.confirm.purge")}
                  </button>
                  <button
                    type="button"
                    data-testid="bootstrap-cancel-purge"
                    disabled={busy}
                    onClick={() => setConfirming(null)}
                  >
                    {t("bootstrap.action.cancel")}
                  </button>
                </div>
              </>
            ) : (
              <button
                type="button"
                data-testid="bootstrap-purge"
                disabled={busy || !status.purge_available}
                onClick={() => setConfirming("purge")}
                style={{ opacity: status.purge_available ? 1 : 0.45 }}
              >
                {t("bootstrap.action.purge")}
              </button>
            )
          ) : null}

          {status.installed && !status.remove_available && status.remove_blocked_reason ? (
            <span data-testid="bootstrap-remove-blocked">
              {t(`bootstrap.maintenance.blocked.${status.remove_blocked_reason}`)}
            </span>
          ) : null}
          {status.retained_state && !status.purge_available && status.purge_blocked_reason ? (
            <span data-testid="bootstrap-purge-blocked">
              {t(`bootstrap.maintenance.purgeBlocked.${status.purge_blocked_reason}`)}
            </span>
          ) : null}
          {status.purge_error ? (
            <code data-testid="bootstrap-purge-error" style={{ overflowWrap: "anywhere" }}>
              {status.purge_error}
            </code>
          ) : null}
          {status.retained_data.length > 0 ? (
            <span data-testid="bootstrap-retained-data">
              {t("bootstrap.maintenance.retainedData", {
                data: status.retained_data.join(", "),
              })}
            </span>
          ) : null}
          {status.runtime_residue.map((path) => (
            <code key={path} style={{ overflowWrap: "anywhere", fontSize: tokens.fontSize * 0.82 }}>
              {path}
            </code>
          ))}
          {status.integration_residue.map((path) => (
            <code key={path} style={{ overflowWrap: "anywhere", fontSize: tokens.fontSize * 0.82 }}>
              {path}
            </code>
          ))}
        </>
      ) : null}
    </section>
  );
}
