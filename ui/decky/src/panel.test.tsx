import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

let cancelPage: ((event: { stopPropagation(): void }) => void) | undefined;
let modal: Record<string, unknown> | undefined;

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
  ConfirmModal: (props: Record<string, unknown>) => {
    modal = props;
    return (
      <div data-testid="confirm-modal">
        {props.strTitle as ReactNode}
        {props.strDescription as ReactNode}
      </div>
    );
  },
  showModal: (node: ReactNode) => {
    render(<>{node}</>);
    return { Close: vi.fn(), Update: vi.fn() };
  },
}));

import type { BootstrapController, Bridge } from "@ds5bridge/components";
import {
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  DEFAULT_SYSTEM_STATUS,
} from "@ds5bridge/core";

import { DeckyPanel } from "./panel.js";

function bridgeFixture(): Bridge {
  const bridge: Bridge = {
    status: {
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
        load_policy: "manual",
        actions: {
          ...DEFAULT_SYSTEM_STATUS.actions,
          set_load_policy: { available: true },
          set_developer_mode: { available: true },
          refresh_platform: { available: true },
          build_local: { available: true },
        },
      },
    },
    telemetry: null,
    connection: { kind: "connected" },
    rateHz: 0,
    busy: false,
    lastError: null,
    currentStatus: () => bridge.status,
    currentConnection: () => bridge.connection,
    reconnect: vi.fn(),
    toggle: vi.fn(),
    refreshPlatform: vi.fn(),
    refreshSystem: vi.fn(),
    setLoadPolicy: vi.fn(),
    setDeveloperMode: vi.fn(),
    installKernel: vi.fn(),
    buildKernel: vi.fn(),
    loadKernel: vi.fn(),
    unloadKernel: vi.fn(),
    removeKernel: vi.fn(),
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
  return bridge;
}

function bootstrapError(): BootstrapController {
  return {
    phase: "error",
    status: null,
    error: "missing payload at /home/deck/homebrew/plugins/ds5bridge/payload",
    refresh: vi.fn(),
    install: vi.fn(),
    start: vi.fn(),
    completeSetup: vi.fn(),
  };
}

function bootstrapReady(installed: boolean): BootstrapController {
  return {
    phase: "ready",
    status: {
      schema: 2,
      package_version: "0.1.4",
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
    },
    error: null,
    refresh: vi.fn(),
    install: vi.fn(),
    start: vi.fn(),
    completeSetup: vi.fn(),
  };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  cancelPage = undefined;
  modal = undefined;
});

describe("SteamOS-native Decky navigation", () => {
  it("uses one vertical CommonUI entry per page and no horizontal tablist", () => {
    render(<DeckyPanel bridge={bridgeFixture()} />);
    expect(screen.getByTestId("page-overview")).toBeTruthy();
    expect(document.querySelector('[role="tablist"]')).toBeNull();
    expect(document.querySelector('[role="radiogroup"]')).toBeNull();
    for (const page of ["input", "audio", "system", "diagnostics"]) {
      const target = screen.getByTestId(`page-${page}`).querySelector("button");
      expect(target?.dataset.deckyControl).toBe("field");
    }
  });

  it("opens a subpage, exposes signed independent sliders, and B returns", () => {
    vi.useFakeTimers();
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} />);
    fireEvent.click(screen.getByTestId("page-input").querySelector("button")!);
    expect(screen.getByTestId("page-input-content")).toBeTruthy();
    expect(screen.getByTestId("input-poll-mode").querySelector('[data-decky-control="dropdown"]')).toBeTruthy();

    for (const id of [
      "controller-rumble-intensity",
      "controller-haptics-intensity",
      "controller-trigger-intensity",
    ]) {
      const slider = screen.getByTestId(id).querySelector("button")!;
      expect(slider.dataset.deckyControl).toBe("slider");
      expect(slider.dataset.min).toBe("-100");
      expect(slider.dataset.max).toBe("100");
      expect(slider.dataset.reset).toBe("0");
      fireEvent.click(slider);
    }
    act(() => vi.advanceTimersByTime(150));
    expect(bridge.setRumbleIntensityAdjustment).toHaveBeenCalledWith(-25);
    expect(bridge.setHapticsIntensityAdjustment).toHaveBeenCalledWith(-25);
    expect(bridge.setTriggerIntensityAdjustment).toHaveBeenCalledWith(-25);

    const stopPropagation = vi.fn();
    act(() => cancelPage?.({ stopPropagation }));
    expect(stopPropagation).toHaveBeenCalledOnce();
    expect(screen.getByTestId("page-overview")).toBeTruthy();
  });

  it("keeps channel calibration on the Audio page at one navigation level", () => {
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} />);
    fireEvent.click(screen.getByTestId("page-audio").querySelector("button")!);
    expect(screen.getByTestId("audio-trim-speaker_left_mb")).toBeTruthy();
    expect(screen.queryByTestId("page-calibration")).toBeNull();
    act(() => cancelPage?.({ stopPropagation() {} }));
    expect(screen.getByTestId("page-overview")).toBeTruthy();
  });

  it("shows one module next step and removes Install after a candidate exists", () => {
    const missing = bridgeFixture();
    const { unmount } = render(<DeckyPanel bridge={missing} bootstrap={bootstrapReady(true)} />);
    expect(screen.getByTestId("overview-install-modules")).toBeTruthy();
    expect(screen.queryByTestId("overview-load-modules")).toBeNull();
    unmount();

    const ready = bridgeFixture();
    ready.status = {
      ...ready.status,
      system: {
        ...ready.status.system,
        candidates: {
          ...ready.status.system.candidates,
          selected: { state: "ready", origin: "explicit_local_build" },
        },
        actions: { ...ready.status.system.actions, load: { available: true } },
      },
    };
    render(<DeckyPanel bridge={ready} bootstrap={bootstrapReady(true)} />);
    expect(screen.queryByTestId("overview-install-modules")).toBeNull();
    expect(screen.getByTestId("overview-load-modules")).toBeTruthy();
    fireEvent.click(screen.getByTestId("overview-load-modules").querySelector("button")!);
    expect(ready.loadKernel).toHaveBeenCalledOnce();
    expect(ready.buildKernel).not.toHaveBeenCalled();
    expect(ready.installKernel).not.toHaveBeenCalled();
  });

  it("lets the user re-detect local-build prerequisites from the module page", () => {
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);

    fireEvent.click(screen.getByTestId("page-system").querySelector("button")!);
    fireEvent.click(screen.getByTestId("system-refresh").querySelector("button")!);

    expect(bridge.refreshPlatform).toHaveBeenCalledOnce();
    expect(bridge.refreshSystem).not.toHaveBeenCalled();
    expect(screen.getByText(/local-build prerequisites/i)).toBeTruthy();
  });

  it("requires an explicit warning confirmation before enabling Stage 7 developer mode", () => {
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);

    fireEvent.click(screen.getByTestId("page-system").querySelector("button")!);
    fireEvent.click(screen.getByTestId("system-developer-mode").querySelector("button")!);

    expect(screen.getByTestId("confirm-modal")).toBeTruthy();
    expect(screen.getByText(/extreme case trigger a kernel fault/i)).toBeTruthy();
    expect(bridge.setDeveloperMode).not.toHaveBeenCalled();
    act(() => (modal?.onOK as (() => void))());
    expect(bridge.setDeveloperMode).toHaveBeenCalledWith(true);
  });

  it("keeps developer mode visible and disables it only after module data is deleted", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        developer_mode: true,
        minimum_implementation_stage: 7,
        managed_state_present: true,
        actions: {
          ...bridge.status.system.actions,
          set_developer_mode: {
            available: false,
            reason: "developer_mode_cleanup_required",
          },
        },
      },
    };
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);

    expect(screen.getByTestId("overview-developer-mode").textContent).toMatch(/Stage 7/i);
    fireEvent.click(screen.getByTestId("page-system").querySelector("button")!);
    expect(screen.getByTestId("system-developer-warning")).toBeTruthy();
    expect(screen.getByText("Stage 7+")).toBeTruthy();
    expect(
      screen.getByTestId("system-developer-mode").querySelector("button")?.disabled,
    ).toBe(true);
    expect(screen.getByText(/Delete modules before disabling developer mode/i)).toBeTruthy();
  });

  it("keeps userspace install, update, and daemon recovery ahead of module actions", () => {
    const states = [
      {
        bootstrap: bootstrapReady(false),
        expected: "bootstrap-install",
        configure: undefined,
      },
      {
        bootstrap: bootstrapReady(true),
        expected: "bootstrap-update",
        configure(status: NonNullable<BootstrapController["status"]>) {
          status.update_available = true;
        },
      },
      {
        bootstrap: bootstrapReady(true),
        expected: "bootstrap-repair",
        configure(status: NonNullable<BootstrapController["status"]>) {
          status.installed = false;
          status.service_enabled = false;
          status.integration_active = false;
          status.integration_activation_required = false;
        },
      },
      {
        bootstrap: bootstrapReady(true),
        expected: "bootstrap-start",
        configure(status: NonNullable<BootstrapController["status"]>) {
          status.daemon_running = false;
          status.daemon_start_required = true;
        },
      },
    ];

    for (const state of states) {
      state.configure?.(state.bootstrap.status!);
      const bridge = bridgeFixture();
      bridge.status = {
        ...bridge.status,
        system: {
          ...bridge.status.system,
          candidates: {
            ...bridge.status.system.candidates,
            selected: { state: "ready", origin: "explicit_local_build" },
          },
          actions: { ...bridge.status.system.actions, load: { available: true } },
        },
      };
      const view = render(<DeckyPanel bridge={bridge} bootstrap={state.bootstrap} />);

      expect(screen.getByTestId(state.expected)).toBeTruthy();
      expect(screen.queryByTestId("overview-install-modules")).toBeNull();
      expect(screen.queryByTestId("overview-load-modules")).toBeNull();
      expect(document.querySelector('[data-decky-control="toggle"]')).toBeNull();

      fireEvent.click(screen.getByTestId("page-system").querySelector("button")!);
      expect(screen.getByTestId("system-userspace-blocked")).toBeTruthy();
      expect(
        screen.getByTestId("system-load-policy").querySelector("button")?.disabled,
      ).toBe(true);
      expect(screen.queryByTestId("system-install-modules")).toBeNull();
      expect(screen.queryByTestId("system-load-modules")).toBeNull();
      expect(screen.queryByTestId("system-stop-modules")).toBeNull();
      expect(screen.queryByTestId("system-delete-modules")).toBeNull();
      view.unmount();
    }
  });

  it("explains that a userspace update stops the current bridge and reopens setup", () => {
    const bootstrap = bootstrapReady(true);
    bootstrap.status = {
      ...bootstrap.status!,
      update_available: true,
    };
    render(<DeckyPanel bridge={bridgeFixture()} bootstrap={bootstrap} />);

    fireEvent.click(screen.getByTestId("bootstrap-update").querySelector("button")!);

    expect(screen.getByText(/stops the bridge and old management daemon/i)).toBeTruthy();
    expect(screen.getByText(/integration returns to pending/i)).toBeTruthy();
  });

  it("labels a recorded but incomplete userspace installation as repair", () => {
    const bootstrap = bootstrapReady(true);
    bootstrap.status = {
      ...bootstrap.status!,
      installed: false,
      service_enabled: false,
      integration_active: false,
      integration_activation_required: false,
    };
    render(<DeckyPanel bridge={bridgeFixture()} bootstrap={bootstrap} />);

    expect(screen.getByText(/managed system integration is incomplete/i)).toBeTruthy();
    expect(screen.getByText(/may stop an old bridge/i)).toBeTruthy();
    expect(screen.queryByTestId("bootstrap-install")).toBeNull();
    fireEvent.click(screen.getByTestId("bootstrap-repair").querySelector("button")!);

    expect(screen.getByText(/Repair stops any old bridge/i)).toBeTruthy();
    expect(screen.getByText(/After repair, integration returns to pending/i)).toBeTruthy();
  });

  it("does not let userspace update interrupt an active kernel transaction", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        job: {
          id: 12,
          state: "running",
          kind: "build_local",
          stage: "compiling_second",
          completed_steps: 8,
          total_steps: 13,
          history: ["compiling_first", "compiling_second"],
        },
      },
    };
    const bootstrap = bootstrapReady(true);
    bootstrap.status = { ...bootstrap.status!, update_available: true };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);

    expect(screen.getByTestId("bootstrap-update").querySelector("button")?.disabled).toBe(true);
    expect(screen.getByTestId("system-job-progress")).toBeTruthy();
  });

  it("uses Stop as the recovery step for a recorded module runtime that no longer verifies", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        state: "module_unowned",
        bundle: {
          ...bridge.status.system.bundle,
          state: "incompatible",
          ownership: {
            state: "invalid",
            current_boot_recorded: true,
            reason: "owned_runtime_mismatch",
          },
        },
        candidates: {
          ...bridge.status.system.candidates,
          selected: { state: "ready", origin: "explicit_local_build" },
        },
        actions: {
          ...bridge.status.system.actions,
          load: { available: false, reason: "module_already_loaded" },
          unload: { available: true },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    expect(screen.getByTestId("overview-stop-modules")).toBeTruthy();
    expect(screen.queryByTestId("overview-load-modules")).toBeNull();
    fireEvent.click(screen.getByTestId("overview-stop-modules").querySelector("button")!);
    act(() => (modal?.onOK as (() => void))());
    expect(bridge.unloadKernel).toHaveBeenCalledOnce();

    fireEvent.click(screen.getByTestId("page-system").querySelector("button")!);
    expect(screen.getByText("Foreign or unverifiable modules detected")).toBeTruthy();
  });

  it("blocks install and load when a foreign runtime is present and routes to diagnostics", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        state: "module_unowned",
        bundle: {
          ...bridge.status.system.bundle,
          state: "partial",
          modules: [{
            name: "ds5bridge_vhci",
            loaded: true,
            expected_abis: [4],
            actual_abi: 4,
            version: "0.10.0",
            compatible: true,
          }],
          ownership: {
            state: "unowned",
            current_boot_recorded: false,
            reason: "ownership_not_recorded",
          },
        },
        candidates: {
          ...bridge.status.system.candidates,
          selected: { state: "ready", origin: "explicit_local_build" },
        },
        actions: {
          ...bridge.status.system.actions,
          load: { available: false, reason: "module_runtime_not_empty" },
          remove: { available: false, reason: "module_not_owned" },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);

    expect(screen.queryByTestId("overview-install-modules")).toBeNull();
    expect(screen.queryByTestId("overview-load-modules")).toBeNull();
    expect(screen.getByText(/runtime is not safe to replace/i)).toBeTruthy();
    fireEvent.click(screen.getByTestId("overview-open-diagnostics").querySelector("button")!);
    expect(screen.getByTestId("page-diagnostics-content")).toBeTruthy();
  });

  it("cleans stale cross-boot state before reinstalling when no candidate survives", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        state: "module_unowned",
        managed_state_present: true,
        bundle: {
          ...bridge.status.system.bundle,
          ownership: {
            state: "stale",
            current_boot_recorded: false,
            reason: "ownership_stale",
          },
        },
        actions: {
          ...bridge.status.system.actions,
          remove: { available: true },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);

    expect(screen.queryByTestId("overview-install-modules")).toBeNull();
    fireEvent.click(screen.getByTestId("overview-delete-modules").querySelector("button")!);
    act(() => (modal?.onOK as (() => void))());
    expect(bridge.removeKernel).toHaveBeenCalledOnce();
  });

  it("can load a current candidate despite an empty previous-boot ownership record", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        state: "module_unowned",
        managed_state_present: true,
        bundle: {
          ...bridge.status.system.bundle,
          ownership: {
            state: "stale",
            current_boot_recorded: false,
            reason: "ownership_stale",
          },
        },
        candidates: {
          ...bridge.status.system.candidates,
          selected: { state: "ready", origin: "explicit_local_build" },
        },
        actions: {
          ...bridge.status.system.actions,
          load: { available: true },
          remove: { available: true },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);

    expect(screen.getByTestId("overview-load-modules")).toBeTruthy();
    expect(screen.queryByTestId("overview-delete-modules")).toBeNull();

    fireEvent.click(screen.getByTestId("page-system").querySelector("button")!);
    expect(screen.getByTestId("system-load-modules")).toBeTruthy();
    expect(screen.queryByTestId("system-install-modules")).toBeNull();
  });

  it("keeps stale module actions disabled while the daemon is disconnected", () => {
    const bridge = bridgeFixture();
    bridge.connection = { kind: "unreachable", message: "socket closed" };
    render(<DeckyPanel bridge={bridge} />);

    fireEvent.click(screen.getByTestId("page-system").querySelector("button")!);

    expect(screen.getByText(/bridge daemon is not running/i)).toBeTruthy();
    expect(
      screen.getByTestId("system-install-modules").querySelector("button")?.disabled,
    ).toBe(true);
  });

  it("disables every stale bridge and settings control after the daemon disconnects", () => {
    const bridge = bridgeFixture();
    bridge.connection = { kind: "unreachable", message: "socket closed" };
    bridge.status = {
      ...bridge.status,
      state: "bridged",
      system: {
        ...bridge.status.system,
        state: "module_loaded",
        bundle: {
          ...bridge.status.system.bundle,
          state: "loaded_compatible",
          ownership: {
            state: "owned",
            current_boot_recorded: true,
            manifest_sha256: "a".repeat(64),
          },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    expect(screen.getByText("Daemon unavailable")).toBeTruthy();
    expect(screen.queryByText("Bridged")).toBeNull();
    expect(document.querySelector<HTMLButtonElement>('[data-decky-control="toggle"]')?.disabled)
      .toBe(true);

    fireEvent.click(screen.getByTestId("page-input").querySelector("button")!);
    expect(screen.getByText(/bridge daemon is not running/i)).toBeTruthy();
    expect(screen.getByTestId("input-poll-mode").querySelector("button")?.disabled).toBe(true);
    expect(
      screen.getByTestId("controller-rumble-intensity").querySelector("button")?.disabled,
    ).toBe(true);

    act(() => cancelPage?.({ stopPropagation() {} }));
    fireEvent.click(screen.getByTestId("page-audio").querySelector("button")!);
    expect(screen.getByTestId("audio-output-route").querySelector("button")?.disabled).toBe(true);
    expect(screen.getByTestId("audio-test-tone").querySelector("button")?.disabled).toBe(true);
  });

  it("offers local build and an exact-download check without bundled modules", () => {
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    fireEvent.click(screen.getByTestId("overview-install-modules").querySelector("button")!);
    expect(modal?.strOKButtonText).toBe("Build and install locally");
    expect(modal?.strMiddleButtonText).toBe("Check network downloads");
    expect(modal?.strCancelButtonText).toBe("Close");
    act(() => (modal?.onOK as (() => void))());
    expect(bridge.buildKernel).toHaveBeenCalledOnce();
  });

  it("does not offer a network check that the daemon has already rejected", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        actions: {
          ...bridge.status.system.actions,
          refresh_releases: { available: false, reason: "platform_unavailable" },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    fireEvent.click(screen.getByTestId("overview-install-modules").querySelector("button")!);

    expect(modal?.strMiddleButtonText).toBe("Check network downloads");
    expect(modal?.bMiddleDisabled).toBe(true);
    expect(screen.getByText(/running kernel and platform identity are unavailable/i)).toBeTruthy();
  });

  it("warns before building when the running kernel will reject unsigned modules", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        actions: {
          ...bridge.status.system.actions,
          load: { available: false, reason: "module_signature_required" },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    fireEvent.click(screen.getByTestId("overview-install-modules").querySelector("button")!);

    expect(screen.getByText(/requires a trusted module signature/i)).toBeTruthy();
    expect(screen.getByText(/may still prepare a module bundle/i)).toBeTruthy();
    expect(modal?.bOKDisabled).toBe(false);
  });

  it("blocks local build before downloading when fixed executor tools are unavailable", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        actions: {
          ...bridge.status.system.actions,
          build_local: { available: false, reason: "local_build_missing_executor_tools" },
        },
      },
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    fireEvent.click(screen.getByTestId("overview-install-modules").querySelector("button")!);

    expect(modal?.bOKDisabled).toBe(true);
    expect(screen.getByText(/setpriv or rm/i)).toBeTruthy();
  });

  it("shows the daemon's real stages while checking network downloads", async () => {
    vi.useFakeTimers();
    const bridge = bridgeFixture();
    let finish: ((status: typeof bridge.status) => void) | undefined;
    bridge.refreshSystem = vi.fn(
      () => new Promise<typeof bridge.status | undefined>((resolve) => {
        finish = resolve;
      }),
    );
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    fireEvent.click(screen.getByTestId("overview-install-modules").querySelector("button")!);

    act(() => (modal?.onMiddleButton as (() => void))());
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        job: {
          id: 3,
          state: "running",
          kind: "refresh_releases",
          stage: "fetching_release_index",
          completed_steps: 1,
          total_steps: 3,
          started_at_ms: Date.now() - 1_000,
          updated_at_ms: Date.now(),
          history: ["probing_platform", "fetching_release_index"],
        },
      },
    };
    act(() => vi.advanceTimersByTime(200));

    const progress = screen.getByTestId("decky-progress");
    expect(progress.dataset.progress).toBe("33");
    expect(progress.dataset.operation).toMatch(/release index/i);

    await act(async () => {
      finish?.(bridge.status);
      await Promise.resolve();
    });
  });

  it("refreshes an open install dialog when another frontend starts a kernel job", () => {
    vi.useFakeTimers();
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    fireEvent.click(screen.getByTestId("overview-install-modules").querySelector("button")!);

    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        actions: {
          ...bridge.status.system.actions,
          build_local: { available: false, reason: "lifecycle_busy" },
          refresh_releases: { available: false, reason: "lifecycle_busy" },
        },
        job: {
          id: 9,
          state: "running",
          kind: "build_local",
          stage: "compiling_first",
          completed_steps: 7,
          total_steps: 13,
          started_at_ms: Date.now() - 2_000,
          updated_at_ms: Date.now(),
          history: ["preparing_container", "compiling_first"],
        },
      },
    };
    act(() => vi.advanceTimersByTime(200));

    expect(modal?.bOKDisabled).toBe(true);
    expect(modal?.bMiddleDisabled).toBe(true);
    expect(screen.getByTestId("decky-progress").dataset.operation).toMatch(/first pass/i);

    bridge.connection = { kind: "unreachable", message: "socket closed" };
    act(() => vi.advanceTimersByTime(200));
    expect(screen.getByText("Daemon unavailable")).toBeTruthy();
  });

  it("keeps a failed network-check job and its bounded detail in the install dialog", async () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        actions: {
          ...bridge.status.system.actions,
          refresh_releases: { available: true },
        },
      },
    };
    bridge.refreshSystem = vi.fn(async () => {
      bridge.status = {
        ...bridge.status,
        system: {
          ...bridge.status.system,
          release: { state: "failed", reason: "release_fetch_failed" },
          job: {
            id: 8,
            state: "failed",
            kind: "refresh_releases",
            stage: "fetching_release_index",
            completed_steps: 1,
            total_steps: 3,
            history: ["probing_platform", "fetching_release_index"],
            reason: "release_fetch_failed",
            detail: "bounded fetch detail: connection timed out",
          },
        },
      };
      return undefined;
    });

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    fireEvent.click(screen.getByTestId("overview-install-modules").querySelector("button")!);
    await act(async () => {
      (modal?.onMiddleButton as (() => void))();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(screen.getByText(/network release metadata could not be downloaded/i)).toBeTruthy();
    fireEvent.click(screen.getByTestId("system-job-details").querySelector("button")!);
    expect(screen.getByText("bounded fetch detail: connection timed out")).toBeTruthy();
  });

  it("completes service activation only after the verified modules are loaded", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        state: "module_loaded",
        bundle: {
          ...bridge.status.system.bundle,
          state: "loaded_compatible",
          ownership: {
            state: "owned",
            current_boot_recorded: true,
            manifest_sha256: "a".repeat(64),
          },
        },
      },
    };
    const bootstrap = bootstrapReady(true);
    bootstrap.status = {
      ...bootstrap.status!,
      integration_active: false,
      integration_activation_required: true,
    };

    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);

    expect(screen.getByTestId("bootstrap-complete-setup")).toBeTruthy();
    expect(screen.queryByText("Start bridging")).toBeNull();
    fireEvent.click(
      screen.getByTestId("bootstrap-complete-setup").querySelector("button")!,
    );
    expect(screen.getByText(/wireplumber\.service/i)).toBeTruthy();
    expect(screen.getByText(/bluetooth\.service/i)).toBeTruthy();
    act(() => (modal?.onOK as (() => void))());
    expect(bootstrap.completeSetup).toHaveBeenCalledOnce();
  });

  it("gives the user the reconnect step after first-time setup succeeds", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        state: "module_loaded",
        bundle: {
          ...bridge.status.system.bundle,
          state: "loaded_compatible",
          ownership: {
            state: "owned",
            current_boot_recorded: true,
            manifest_sha256: "a".repeat(64),
          },
        },
      },
    };
    const bootstrap = bootstrapReady(true);
    bootstrap.status = {
      ...bootstrap.status!,
      integration_active: true,
      integration_activation_required: false,
      setup_completed: true,
    };

    const { rerender } = render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    expect(screen.getByText(/Reconnect the DualSense/)).toBeTruthy();

    bridge.status = { ...bridge.status, state: "bridged" };
    rerender(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    expect(screen.queryByText(/Reconnect the DualSense/)).toBeNull();
  });

  it("shows real lifecycle stage progress and never fabricates zero telemetry", () => {
    const bridge = bridgeFixture();
    bridge.telemetry = {
      rate_hz: 0,
      reports: 0,
      link: "unknown",
      stalls_per_second: 0,
      gap_p50_ns: 0,
      gap_p99_ns: 0,
      gap_max_ns: 0,
      interval_edges_ns: [],
      interval_counts: [],
      bridge_p50_ns: 0,
      bridge_p99_ns: 0,
      bridge_max_ns: 0,
      errors: 0,
      mic_level: 0,
      mic_frames: 0,
      output_reports: 0,
      speaker_frames: 0,
      mic_decoded: 0,
      audio_errors: 0,
    };
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        job: {
          id: 7,
          state: "running",
          kind: "build_local",
          stage: "compiling_first",
          completed_steps: 7,
          total_steps: 13,
          started_at_ms: Date.now() - 2000,
          updated_at_ms: Date.now(),
          history: ["fetching_build_plan", "compiling_first"],
          detail: "offline-compile:\nCC ds5bridge_vhci.o",
        },
      },
    };
    render(<DeckyPanel bridge={bridge} />);
    const progress = screen.getByTestId("decky-progress");
    expect(progress.dataset.progress).toBe("54");
    expect(progress.dataset.operation).toMatch(/Compiling kernel modules/);
    expect(screen.queryByText("0 Hz")).toBeNull();
    expect(screen.getByText(/Nothing to measure/)).toBeTruthy();
    fireEvent.click(screen.getByTestId("system-job-details").querySelector("button")!);
    expect(screen.getByText(/CC ds5bridge_vhci\.o/)).toBeTruthy();
  });

  it("keeps bounded failure output behind a controller-focusable disclosure", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        job: {
          id: 8,
          state: "failed",
          kind: "build_local",
          stage: "compiling_first",
          completed_steps: 7,
          total_steps: 13,
          started_at_ms: Date.now() - 2_000,
          updated_at_ms: Date.now(),
          history: ["preparing_container", "compiling_first"],
          reason: "local_build_failed",
          detail: "actionable bounded compiler output",
        },
      },
    };

    render(<DeckyPanel bridge={bridge} />);
    expect(screen.queryByText("actionable bounded compiler output")).toBeNull();
    fireEvent.click(screen.getByTestId("system-job-details").querySelector("button")!);
    expect(screen.getByText("actionable bounded compiler output")).toBeTruthy();
  });

  it("keeps a completed task's duration and exact result visible after reopening", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        job: {
          id: 9,
          state: "succeeded",
          kind: "build_local",
          stage: "cleaning_workspace",
          completed_steps: 13,
          total_steps: 13,
          started_at_ms: 1_000,
          updated_at_ms: 5_900,
          history: ["fetching_build_plan", "cleaning_workspace"],
          manifest_sha256: "a".repeat(64),
        },
      },
    };

    render(<DeckyPanel bridge={bridge} />);
    expect(screen.getByText(/4s elapsed/)).toBeTruthy();
    expect(screen.getByText("Result manifest: aaaaaaaaaaaa")).toBeTruthy();
  });

  it("uses a Steam confirmation modal for page defaults", () => {
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} />);
    fireEvent.click(screen.getByTestId("page-input").querySelector("button")!);
    fireEvent.click(screen.getByTestId("input-reset-defaults").querySelector("button")!);
    expect(screen.getByTestId("confirm-modal")).toBeTruthy();
    act(() => (modal?.onOK as (() => void))());
    expect(bridge.resetSettings).toHaveBeenCalledWith("input");
  });

  it("keeps the complete desktop diagnostic evidence in vertical rows", () => {
    const bridge = bridgeFixture();
    const manifest = "a".repeat(64);
    bridge.status = {
      ...bridge.status,
      system: {
        ...bridge.status.system,
        bundle: {
          ...bridge.status.system.bundle,
          ownership: {
            state: "owned",
            current_boot_recorded: true,
            manifest_sha256: manifest,
            detail: "ownership evidence",
          },
          modules: [{
            name: "ds5bridge_vhci",
            loaded: true,
            expected_abis: [8],
            actual_abi: 7,
            version: "0.10.2",
            compatible: false,
            reason: "abi_mismatch",
          }],
        },
        candidates: {
          selected: {
            state: "stale",
            origin: "explicit_local_build",
            manifest_sha256: manifest,
            reason: "candidate_target_stale",
            detail: "selected detail",
          },
          last_known_good: { state: "missing", detail: "known-good detail" },
        },
        release: {
          state: "failed",
          index_sha256: "b".repeat(64),
          reason: "index failure",
          detail: "release detail",
        },
        job: {
          id: 9,
          state: "failed",
          kind: "build_local",
          stage: "comparing_builds",
          completed_steps: 10,
          total_steps: 13,
          history: ["compiling_first", "compiling_second", "comparing_builds"],
          manifest_sha256: manifest,
          reason: "stage mismatch",
          detail: "job detail",
        },
      },
    };
    render(<DeckyPanel bridge={bridge} />);
    expect(screen.getByText("stage mismatch")).toBeTruthy();
    fireEvent.click(screen.getByTestId("page-diagnostics").querySelector("button")!);
    const diagnostics = screen.getByTestId("page-diagnostics-content").textContent ?? "";

    for (const evidence of [
      manifest,
      "ownership evidence",
      "selected detail",
      "known-good detail",
      "release detail",
      "job detail",
      "0.10.2",
      "abi=7",
      "expected=8",
    ]) {
      expect(diagnostics).toContain(evidence);
    }
  });
});

describe("Decky bootstrap diagnostics", () => {
  it("retries immediately when an explicit bootstrap action restored the daemon", () => {
    const bridge = bridgeFixture();
    bridge.connection = { kind: "unreachable", message: "old backoff" };
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrapReady(true)} />);
    expect(bridge.reconnect).toHaveBeenCalledOnce();
  });

  it("shows the exact payload verification error and exposes retry", () => {
    const bridge = bridgeFixture();
    bridge.connection = { kind: "unreachable", message: "socket missing" };
    const bootstrap = bootstrapError();
    render(<DeckyPanel bridge={bridge} bootstrap={bootstrap} />);
    expect(screen.getByText(/missing payload at/)).toBeTruthy();
    fireEvent.click(screen.getByTestId("bootstrap-retry").querySelector("button")!);
    expect(bootstrap.refresh).toHaveBeenCalledOnce();
  });
});
