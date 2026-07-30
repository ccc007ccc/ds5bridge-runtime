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
  ConfirmModal: (props: Record<string, unknown>) => {
    modal = props;
    return <div data-testid="confirm-modal">{props.strTitle as ReactNode}</div>;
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
  return {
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
    toggle: vi.fn(),
    refreshSystem: vi.fn(),
    setLoadPolicy: vi.fn(),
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
}

function bootstrapError(): BootstrapController {
  return {
    phase: "error",
    status: null,
    error: "missing payload at /home/deck/homebrew/plugins/ds5bridge/payload",
    refresh: vi.fn(),
    install: vi.fn(),
    activate: vi.fn(),
    remove: vi.fn(),
    purge: vi.fn(),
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

  it("keeps calibration as an audio child and B returns to Audio", () => {
    const bridge = bridgeFixture();
    render(<DeckyPanel bridge={bridge} />);
    fireEvent.click(screen.getByTestId("page-audio").querySelector("button")!);
    fireEvent.click(screen.getByTestId("page-calibration").querySelector("button")!);
    expect(screen.getByTestId("page-calibration-content")).toBeTruthy();
    act(() => cancelPage?.({ stopPropagation() {} }));
    expect(screen.getByTestId("page-audio-content")).toBeTruthy();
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
          manifest_sha256: manifest,
          reason: "stage mismatch",
          detail: "job detail",
        },
      },
    };
    render(<DeckyPanel bridge={bridge} />);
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
