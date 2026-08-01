import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

let cancelPage: ((event: { stopPropagation(): void }) => void) | undefined;

vi.mock("@decky/ui", () => ({
  Focusable: ({ children, onCancelButton }: Record<string, unknown>) => {
    cancelPage = onCancelButton as typeof cancelPage;
    return <div data-decky-control="focusable">{children as ReactNode}</div>;
  },
  PanelSection: ({ title, children }: Record<string, unknown>) => (
    <section><h2>{title as ReactNode}</h2>{children as ReactNode}</section>
  ),
  PanelSectionRow: ({ children }: Record<string, unknown>) => <div>{children as ReactNode}</div>,
  Field: ({ label, description, disabled, onActivate, children }: Record<string, unknown>) => (
    <button
      type="button"
      data-decky-control="field"
      disabled={Boolean(disabled)}
      onClick={onActivate as (() => void) | undefined}
    >
      {label as ReactNode}{description as ReactNode}{children as ReactNode}
    </button>
  ),
  ToggleField: ({ label, description, checked, onChange, disabled }: Record<string, unknown>) => (
    <button
      type="button"
      data-decky-control="toggle"
      disabled={Boolean(disabled)}
      onClick={() => (onChange as (next: boolean) => void)(!checked)}
    >
      {label as ReactNode}{description as ReactNode}
    </button>
  ),
  DropdownItem: ({ label, description, rgOptions, onChange, disabled }: Record<string, unknown>) => (
    <button
      type="button"
      data-decky-control="dropdown"
      disabled={Boolean(disabled)}
      onClick={() => (onChange as (option: unknown) => void)((rgOptions as unknown[])[1])}
    >
      {label as ReactNode}{description as ReactNode}
    </button>
  ),
  SliderField: ({ label, description, min, max, resetValue, onChange, disabled }: Record<string, unknown>) => (
    <button
      type="button"
      data-decky-control="slider"
      data-min={String(min)}
      data-max={String(max)}
      data-reset={String(resetValue)}
      disabled={Boolean(disabled)}
      onClick={() => (onChange as (next: number) => void)(-25)}
    >
      {label as ReactNode}{description as ReactNode}
    </button>
  ),
  ProgressBarWithInfo: ({ nProgress, sOperationText, sTimeRemaining }: Record<string, unknown>) => (
    <div
      data-testid="decky-progress"
      data-progress={String(nProgress)}
      data-operation={String(sOperationText)}
    >
      {sOperationText as ReactNode}{sTimeRemaining as ReactNode}
    </div>
  ),
  SteamSpinner: () => <span data-testid="decky-spinner" />,
}));

import type { BootstrapController, Bridge, CommandResult } from "@ds5bridge/components";
import {
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  DEFAULT_SYSTEM_STATUS,
  type LifecycleJobReceipt,
  type ModulePhase,
  type Status,
} from "@ds5bridge/core";

import { DeckyPanel } from "./panel.js";

const receipt = (jobId: number): CommandResult<LifecycleJobReceipt> => ({
  ok: true,
  value: { job_id: jobId, accepted: true, snapshot_revision: jobId + 10 },
});

const statusResult = (status: Status): CommandResult<Status> => ({
  ok: true,
  value: status,
});

function bridgeFixture(phase: ModulePhase = "absent"): Bridge {
  const status: Status = {
    state: "available",
    input: { ...DEFAULT_INPUT_STATUS, poll_mode: "500" },
    controller: {
      ...DEFAULT_CONTROLLER_STATUS,
      rumble_intensity_adjustment: 20,
      haptics_intensity_adjustment: -10,
      trigger_intensity_adjustment: 15,
    },
    audio: { ...DEFAULT_AUDIO_STATUS, output_route: "headset" },
    system: {
      ...DEFAULT_SYSTEM_STATUS,
      revision: 7,
      module_phase: phase,
      load_policy: "manual",
      actions: {
        ...DEFAULT_SYSTEM_STATUS.actions,
        set_load_policy: { available: true },
        set_developer_mode: { available: true },
        refresh_platform: { available: true },
        refresh_releases: { available: true },
        build_local: { available: true },
        install_prebuilt: { available: false, reason: "release_not_refreshed" },
        load: { available: phase === "prepared" },
        unload: { available: phase === "loaded" },
        remove: { available: phase !== "absent" && phase !== "unavailable" },
        update_prebuilt: { available: false, reason: "release_not_refreshed" },
        update_local: { available: phase !== "absent" && phase !== "unavailable" },
      },
    },
  };
  return {
    status,
    telemetry: null,
    connection: { kind: "connected" },
    rateHz: 0,
    busy: false,
    lastError: null,
    lifecycleSubmitting: null,
    reconnect: vi.fn(),
    toggle: vi.fn(),
    refreshPlatform: vi.fn(async () => statusResult(status)),
    refreshSystem: vi.fn(async () => receipt(21)),
    setLoadPolicy: vi.fn(),
    setDeveloperMode: vi.fn(async () => statusResult(status)),
    installKernel: vi.fn(async () => receipt(22)),
    buildKernel: vi.fn(async () => receipt(23)),
    updateKernel: vi.fn(async () => receipt(27)),
    loadKernel: vi.fn(async () => receipt(24)),
    unloadKernel: vi.fn(async () => receipt(25)),
    removeKernel: vi.fn(async () => receipt(26)),
    resetSettings: vi.fn(),
    setOutputRoute: vi.fn(),
    setHaptics: vi.fn(),
    setRumbleIntensityAdjustment: vi.fn(),
    setHapticsIntensityAdjustment: vi.fn(),
    setMic: vi.fn(),
    setMicrophoneSource: vi.fn(),
    setSpeakerHardwareGain: vi.fn(),
    setTriggerIntensityAdjustment: vi.fn(),
    setIdleDisconnect: vi.fn(),
    setPollMode: vi.fn(),
    setBuffer: vi.fn(),
    setAudioInterval: vi.fn(),
    setTrim: vi.fn(),
    resetTrim: vi.fn(),
    selfTest: vi.fn(),
    testing: false,
  };
}

function bootstrapReady(installed = true): BootstrapController {
  return {
    phase: "ready",
    status: {
      schema: 2,
      package_version: "0.1.8",
      package_release: "a".repeat(64),
      architecture: "x86_64",
      installed,
      current_release: installed ? "b".repeat(64) : null,
      update_available: false,
      service_enabled: installed,
      daemon_running: installed,
      daemon_start_required: false,
      integration_active: installed,
      integration_activation_required: false,
      remove_available: installed,
      remove_blocked_reason: installed ? null : "not_installed",
      runtime_residue: [],
      integration_residue: [],
      retained_state: false,
      retained_data: [],
      purge_available: false,
      purge_blocked_reason: "no_retained_state",
      setup_completed: true,
    },
    error: null,
    operation: null,
    refresh: vi.fn(),
    install: vi.fn(),
    start: vi.fn(),
    completeSetup: vi.fn(),
  };
}

function click(testId: string): void {
  fireEvent.click(screen.getByTestId(testId).querySelector("button")!);
}

function openModules(bridge: Bridge, bootstrap = bootstrapReady()) {
  const view = render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
  click("page-system");
  expect(screen.getByTestId("page-system-content")).toBeTruthy();
  return view;
}

afterEach(() => {
  cleanup();
  cancelPage = undefined;
});

describe("Decky module lifecycle", () => {
  it("keeps one vertical page level and lets B return", () => {
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady()} />);
    for (const page of ["input", "audio", "system", "diagnostics"]) {
      expect(screen.getByTestId(`page-${page}`).querySelector("button")?.dataset.deckyControl)
        .toBe("field");
    }
    click("page-input");
    expect(screen.getByTestId("page-input-content")).toBeTruthy();
    const stopPropagation = vi.fn();
    act(() => cancelPage?.({ stopPropagation }));
    expect(stopPropagation).toHaveBeenCalledOnce();
    expect(screen.getByTestId("page-overview")).toBeTruthy();
  });

  it("keeps lifecycle commands on the module page and submits local build from the real button", () => {
    const bridge = bridgeFixture("absent");
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady()} />);

    expect(screen.getByTestId("overview-open-modules")).toBeTruthy();
    expect(screen.queryByTestId("system-build-local")).toBeNull();
    click("overview-open-modules");
    expect(screen.queryByTestId("system-build-local")).toBeNull();
    click("system-install-modules");
    click("system-build-local");

    expect(bridge.buildKernel).toHaveBeenCalledOnce();
    expect(bridge.refreshSystem).not.toHaveBeenCalled();
    expect(bridge.removeKernel).not.toHaveBeenCalled();
  });

  it("treats no exact network package as a completed check, not a failure", () => {
    const bridge = bridgeFixture("absent");
    const view = openModules(bridge);
    click("system-install-modules");
    click("system-check-downloads");
    expect(bridge.refreshSystem).toHaveBeenCalledOnce();

    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        revision: 9,
        release: { state: "no_exact", reason: "release_no_exact_artifact" },
        job: {
          id: 21,
          state: "succeeded",
          kind: "refresh_releases",
          stage: "validating_release_index",
          completed_steps: 3,
          total_steps: 3,
          history: ["probing_platform", "fetching_release_index", "validating_release_index"],
        },
      },
    };
    view.rerender(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady()} />);

    expect(screen.getByTestId("system-no-exact").textContent).toMatch(
      /network check complete.*no prebuilt bundle matches/i,
    );
    expect(screen.getByTestId("system-job-progress").textContent).toMatch(/completed/i);
    expect(screen.queryByText(/check failed/i)).toBeNull();
  });

  it("keeps developer confirmation inline and waits for the explicit confirm button", async () => {
    const bridge = bridgeFixture("absent");
    openModules(bridge);

    fireEvent.click(screen.getByTestId("system-developer-mode").querySelector("button")!);
    expect(screen.getByTestId("system-developer-confirmation")).toBeTruthy();
    expect(bridge.setDeveloperMode).not.toHaveBeenCalled();
    click("system-developer-confirm");

    await waitFor(() => expect(bridge.setDeveloperMode).toHaveBeenCalledWith(true));
    await waitFor(() => expect(screen.queryByTestId("system-developer-confirmation")).toBeNull());
  });

  it("keeps module data after a userspace update and confirms the update inline", () => {
    const bridge = bridgeFixture("loaded");
    const bootstrap = bootstrapReady();
    bootstrap.status!.update_available = true;
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);

    click("bootstrap-update");
    expect(screen.getByText(/update stops the bridge and old runtime service/i)).toBeTruthy();
    expect(bootstrap.install).not.toHaveBeenCalled();
    click("bootstrap-confirm");

    expect(bootstrap.install).toHaveBeenCalledOnce();
    expect(bridge.removeKernel).not.toHaveBeenCalled();
    expect(bridge.status.system.module_phase).toBe("loaded");
  });

  it("maps prepared, loaded, and delete paths to one clear action each", async () => {
    const prepared = bridgeFixture("prepared");
    const first = openModules(prepared);
    click("system-load-modules");
    expect(prepared.loadKernel).toHaveBeenCalledOnce();
    first.unmount();

    const loaded = bridgeFixture("loaded");
    openModules(loaded);
    click("system-stop-modules");
    expect(loaded.unloadKernel).toHaveBeenCalledOnce();

    click("system-delete-modules");
    expect(screen.getByTestId("system-delete-confirmation")).toBeTruthy();
    expect(loaded.removeKernel).not.toHaveBeenCalled();
    click("system-delete-modules-confirm");
    await waitFor(() => expect(loaded.removeKernel).toHaveBeenCalledOnce());
  });

  it("does not disguise retained module data as a fresh install", () => {
    const bridge = bridgeFixture("data_present");
    bridge.status.system.managed_state_present = true;
    openModules(bridge);

    expect(screen.getByTestId("system-revalidate")).toBeTruthy();
    expect(screen.getByTestId("system-update-modules")).toBeTruthy();
    expect(screen.getByTestId("system-delete-modules")).toBeTruthy();
    expect(screen.queryByTestId("system-install-modules")).toBeNull();
    expect(screen.queryByTestId("system-build-local")).toBeNull();
    expect(screen.queryByTestId("system-check-downloads")).toBeNull();
  });

  it("chooses an update source before the daemon replaces any module data", async () => {
    const bridge = bridgeFixture("loaded");
    openModules(bridge);

    click("system-update-modules");
    expect(screen.getByTestId("system-update-source-choice")).toBeTruthy();
    expect(bridge.removeKernel).not.toHaveBeenCalled();
    expect(bridge.updateKernel).not.toHaveBeenCalled();

    click("system-update-local");
    await waitFor(() => expect(bridge.updateKernel).toHaveBeenCalledWith("local"));
    expect(bridge.removeKernel).not.toHaveBeenCalled();
  });

  it("uses one network update job only after an exact package is known", async () => {
    const bridge = bridgeFixture("prepared");
    bridge.status.system.release = {
      state: "exact",
      manifest_sha256: "a".repeat(64),
      release_tag: "candidate-1",
    };
    bridge.status.system.actions.update_prebuilt = { available: true };
    openModules(bridge);

    click("system-update-modules");
    click("system-update-prebuilt");

    await waitFor(() => expect(bridge.updateKernel).toHaveBeenCalledWith("network"));
    expect(bridge.removeKernel).not.toHaveBeenCalled();
    expect(bridge.installKernel).not.toHaveBeenCalled();
  });

  it("shows the same daemon task after leaving and reopening the module page", () => {
    const bridge = bridgeFixture("absent");
    bridge.status.system.job = {
      id: 44,
      state: "running",
      kind: "build_local",
      stage: "compiling_first",
      completed_steps: 7,
      total_steps: 13,
      started_at_ms: Date.now() - 4_000,
      updated_at_ms: Date.now(),
      history: ["preparing_container", "building_container_image", "compiling_first"],
      detail: "make -C /headers M=/workspace/modules",
    };
    openModules(bridge);
    expect(screen.getByTestId("decky-progress").dataset.progress).toBe("54");

    click("page-back");
    expect(screen.getByTestId("system-job-progress")).toBeTruthy();
    click("page-system");
    expect(screen.getByTestId("decky-progress").dataset.operation).toMatch(/first pass/i);
    click("system-job-details");
    expect(screen.getByText(/make -C \/headers/)).toBeTruthy();
  });

  it("shows actual workspace capacity immediately when local build space is insufficient", () => {
    const bridge = bridgeFixture("absent");
    bridge.status.system.job = {
      id: 45,
      state: "failed",
      kind: "build_local",
      stage: "checking_build_space",
      completed_steps: 2,
      total_steps: 15,
      started_at_ms: Date.now() - 500,
      updated_at_ms: Date.now(),
      history: ["cleaning_build_residue", "checking_build_space"],
      reason: "local_build_insufficient_space",
      detail: "local-build workspace /var/tmp/ds5bridge/kernel-builds has 1048576 bytes available; at least 8589934592 bytes are required",
    };

    openModules(bridge);

    expect(screen.getByText(/temporary build filesystem is too full/i)).toBeTruthy();
    expect(screen.getByText(/1048576 bytes available/)).toBeTruthy();
  });

  it("disables stale actions when the daemon connection is gone", () => {
    const bridge = bridgeFixture("absent");
    bridge.connection = { kind: "unreachable", message: "socket closed" };
    openModules(bridge);
    expect(screen.getByTestId("system-install-modules").querySelector("button")?.disabled).toBe(true);
    expect(screen.queryByTestId("system-build-local")).toBeNull();
  });

  it("keeps restore-default confirmation in the page tree", () => {
    const bridge = bridgeFixture("absent");
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady()} />);
    click("page-input");
    click("input-reset-defaults");
    expect(bridge.resetSettings).not.toHaveBeenCalled();
    click("input-reset-defaults-confirm");
    expect(bridge.resetSettings).toHaveBeenCalledWith("input");
  });
});

describe("Decky userspace recovery", () => {
  it("keeps system installation ahead of module actions", () => {
    const bridge = bridgeFixture("absent");
    const bootstrap = bootstrapReady(false);
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    expect(screen.getByTestId("bootstrap-install")).toBeTruthy();
    expect(screen.queryByTestId("overview-open-modules")).toBeNull();
  });

  it("retries immediately after bootstrap restores the daemon", () => {
    const bridge = bridgeFixture();
    bridge.connection = { kind: "unreachable", message: "not running" };
    const bootstrap = bootstrapReady();
    const view = render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    expect(bridge.reconnect).toHaveBeenCalledOnce();

    view.rerender(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    expect(bridge.reconnect).toHaveBeenCalledOnce();
  });

  it("force-reconnects after a userspace update even when the stale pipe looks connected", () => {
    const bridge = bridgeFixture();
    const bootstrap = bootstrapReady();
    const view = render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    expect(bridge.reconnect).not.toHaveBeenCalled();

    bootstrap.phase = "installing";
    bootstrap.operation = {
      action: "update",
      state: "running",
      packageVersion: "0.1.9",
      startedAtMs: 10,
    };
    view.rerender(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    bootstrap.phase = "ready";
    bootstrap.operation = {
      ...bootstrap.operation,
      state: "succeeded",
      finishedAtMs: 20,
    };
    view.rerender(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);

    expect(bridge.connection.kind).toBe("connected");
    expect(bridge.reconnect).toHaveBeenCalledOnce();
  });

  it("keeps the completed version visible instead of making the update area disappear", () => {
    const bridge = bridgeFixture("absent");
    const bootstrap = bootstrapReady();
    bootstrap.operation = {
      action: "update",
      state: "succeeded",
      packageVersion: "0.1.8",
      startedAtMs: 10,
      finishedAtMs: 20,
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);

    expect(screen.getByTestId("bootstrap-ready").textContent).toMatch(
      /DS5Bridge 0\.1\.8 is updated/i,
    );
    expect(screen.getByTestId("overview-open-modules")).toBeTruthy();
  });

  it("shows the update immediately while the backend is switching versions", () => {
    const bridge = bridgeFixture("absent");
    const bootstrap = bootstrapReady();
    bootstrap.phase = "installing";
    bootstrap.status!.update_available = true;
    bootstrap.operation = {
      action: "update",
      state: "running",
      packageVersion: "0.1.8",
      startedAtMs: Date.now(),
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);

    expect(screen.getByTestId("bootstrap-progress").textContent).toMatch(
      /Switching to DS5Bridge 0\.1\.8/i,
    );
  });

  it("retries the failed operation instead of only hiding its error", () => {
    const bridge = bridgeFixture("absent");
    const bootstrap = bootstrapReady();
    bootstrap.phase = "error";
    bootstrap.error = "injected update failure";
    bootstrap.operation = {
      action: "update",
      state: "failed",
      packageVersion: "0.1.8",
      startedAtMs: 10,
      finishedAtMs: 20,
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    click("bootstrap-retry");

    expect(bootstrap.install).toHaveBeenCalledOnce();
    expect(bootstrap.refresh).not.toHaveBeenCalled();
  });
});
