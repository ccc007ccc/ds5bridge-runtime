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
  changed?: boolean;
  previous_release?: string | null;
  activation_reason?: string;
}

export type BootstrapResponse =
  | { ok: true; status: BootstrapStatus }
  | { ok: false; error_code: string; error: string };

export interface BootstrapAdapter {
  status(): Promise<BootstrapResponse>;
  install(): Promise<BootstrapResponse>;
}

export interface BootstrapController {
  phase: "idle" | "checking" | "ready" | "installing" | "error";
  status: BootstrapStatus | null;
  error: string | null;
  refresh(): void;
  install(): void;
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Run only while a shell cannot reach the independently installed daemon. */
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
    if (!adapter || !enabled || phase === "installing") return;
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

  if (!adapter) return undefined;
  return { phase, status, error, refresh: () => void refresh(), install };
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
  const busy = bootstrap.phase === "checking" || bootstrap.phase === "installing";
  const action = status?.installed && status.update_available ? "update" : "install";

  useEffect(() => {
    if (bootstrap.phase === "ready" && status?.changed) setConfirming(false);
  }, [bootstrap.phase, status?.changed]);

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
            <span>{t("bootstrap.activation")}</span>
          ) : confirming ? (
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
                  onClick={() => setConfirming(false)}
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
              onClick={() => setConfirming(true)}
            >
              {t(`bootstrap.action.${action}`)}
            </button>
          )}
        </>
      ) : null}
    </section>
  );
}
