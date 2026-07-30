import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@decky/ui", () => ({
  Field: ({
    label,
    focusable,
    disabled,
    onActivate,
  }: {
    label: unknown;
    focusable?: boolean;
    disabled?: boolean;
    onActivate?: () => void;
  }) => (
    <button
      type="button"
      data-decky-control="field"
      data-focusable={String(Boolean(focusable))}
      disabled={disabled}
      onClick={onActivate}
    >
      {label as ReactNode}
    </button>
  ),
  ToggleField: ({ label, checked, onChange }: Record<string, unknown>) => (
    <button
      type="button"
      data-decky-control="toggle"
      onClick={() => (onChange as (value: boolean) => void)(!checked)}
    >
      {label as ReactNode}
    </button>
  ),
  DropdownItem: ({ label, rgOptions, onChange }: Record<string, unknown>) => (
    <button
      type="button"
      data-decky-control="dropdown"
      onClick={() =>
        (onChange as (option: unknown) => void)((rgOptions as unknown[])[1])
      }
    >
      {label as ReactNode}
    </button>
  ),
  SliderField: ({ label, onChange }: Record<string, unknown>) => (
    <button
      type="button"
      data-decky-control="slider"
      onClick={() => (onChange as (value: number) => void)(7)}
    >
      {label as ReactNode}
    </button>
  ),
}));

import {
  ActionButton,
  BridgePanel,
  ControlsProvider,
  defaultTokens,
  type Bridge,
} from "@ds5bridge/components";
import {
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  DEFAULT_SYSTEM_STATUS,
} from "@ds5bridge/core";

import { deckyControls } from "./controls.js";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("Decky gamepad controls", () => {
  it("renders shared actions as CommonUI focus targets and activates them", () => {
    const activated = vi.fn();
    render(
      <ControlsProvider controls={deckyControls}>
        <ActionButton testId="action" onClick={activated}>
          Run
        </ActionButton>
      </ControlsProvider>,
    );
    const action = screen.getByTestId("action").querySelector("button");
    expect(action?.dataset.deckyControl).toBe("field");
    expect(action?.dataset.focusable).toBe("true");
    fireEvent.click(action!);
    expect(activated).toHaveBeenCalledOnce();
  });

  it("uses CommonUI toggle, dropdown and slider controls", () => {
    vi.useFakeTimers();
    const toggled = vi.fn();
    const selected = vi.fn();
    const committed = vi.fn();
    const Toggle = deckyControls.Toggle;
    const Choice = deckyControls.Choice;
    const Range = deckyControls.Range;
    render(
      <>
        <Toggle
          label="Toggle"
          on={false}
          disabled={false}
          onToggle={toggled}
          tokens={defaultTokens}
        />
        <Choice
          label="Choice"
          hint="hint"
          value="a"
          choices={["a", "b"]}
          choiceLabel={(choice) => choice}
          disabled={false}
          testId="choice"
          onChange={selected}
          tokens={defaultTokens}
        />
        <Range
          label="Range"
          hint="hint"
          value={1}
          min={0}
          max={10}
          step={1}
          format={String}
          disabled={false}
          testId="range"
          onCommit={committed}
          tokens={defaultTokens}
        />
      </>,
    );
    fireEvent.click(document.querySelector('[data-decky-control="toggle"]')!);
    fireEvent.click(document.querySelector('[data-decky-control="dropdown"]')!);
    fireEvent.click(document.querySelector('[data-decky-control="slider"]')!);
    act(() => vi.advanceTimersByTime(150));
    expect(toggled).toHaveBeenCalledWith(true);
    expect(selected).toHaveBeenCalledWith("b");
    expect(committed).toHaveBeenCalledWith(7);
  });

  it("makes disclosures focusable and toggles their content on activation", () => {
    const Disclosure = deckyControls.Disclosure;
    render(
      <Disclosure summary="Advanced" tokens={defaultTokens} testId="disclosure">
        <span>Hidden content</span>
      </Disclosure>,
    );
    expect(screen.queryByText("Hidden content")).toBeNull();
    const action = screen.getByTestId("disclosure").querySelector("button")!;
    expect(action.dataset.focusable).toBe("true");
    fireEvent.click(action);
    expect(screen.getByText("Hidden content")).toBeTruthy();
  });

  it("keeps every configuration page in one CommonUI activation path", () => {
    const bridge: Bridge = {
      status: {
        state: "available",
        input: { ...DEFAULT_INPUT_STATUS, poll_mode: "500" },
        controller: DEFAULT_CONTROLLER_STATUS,
        audio: { ...DEFAULT_AUDIO_STATUS, output_route: "headset" },
        system: {
          ...DEFAULT_SYSTEM_STATUS,
          load_policy: "manual",
          actions: {
            ...DEFAULT_SYSTEM_STATUS.actions,
            set_load_policy: { available: true },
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
      setHapticsGain: vi.fn(),
      setMic: vi.fn(),
      setMicrophoneSource: vi.fn(),
      setSpeakerHardwareGain: vi.fn(),
      setTriggerFeedbackReduction: vi.fn(),
      setIdleDisconnect: vi.fn(),
      setPollMode: vi.fn(),
      setBuffer: vi.fn(),
      setAudioInterval: vi.fn(),
      setTrim: vi.fn(),
      resetTrim: vi.fn(),
      selfTest: vi.fn(),
      testing: false,
    };
    render(
      <ControlsProvider controls={deckyControls}>
        <BridgePanel bridge={bridge} />
      </ControlsProvider>,
    );

    const activate = (testId: string) => {
      const control = screen.getByTestId(testId).querySelector("button");
      expect(control?.dataset.deckyControl).toBe("field");
      expect(control?.dataset.focusable).toBe("true");
      fireEvent.click(control!);
    };

    activate("page-input");
    expect(screen.getByTestId("controller-trigger-reduction").querySelector(
      '[data-decky-control="slider"]',
    )).toBeTruthy();
    activate("input-reset-defaults");
    activate("input-reset-defaults-cancel");

    activate("page-audio");
    expect(screen.getByTestId("audio-output-route").querySelector(
      '[data-decky-control="dropdown"]',
    )).toBeTruthy();
    expect(screen.getByTestId("audio-haptics").querySelector(
      '[data-decky-control="toggle"]',
    )).toBeTruthy();
    activate("audio-reset-defaults");
    activate("audio-reset-defaults-cancel");

    activate("page-system");
    activate("system-reset-defaults");
    activate("system-reset-defaults-confirm");
    expect(bridge.resetSettings).toHaveBeenCalledWith("system");
  });
});
