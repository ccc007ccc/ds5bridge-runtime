import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  DEFAULT_AUDIO_STATUS,
  DEFAULT_CONTROLLER_STATUS,
  DEFAULT_INPUT_STATUS,
  DEFAULT_SYSTEM_STATUS,
  PROTOCOL_VERSION,
  setLocale,
  type Status,
  type Telemetry,
  type Transport,
} from "@ds5bridge/core";

import {
  ConnectionNotice,
  Diagnostics,
  Distribution,
  LiveNumbers,
  StatusHeader,
  AudioSection,
  ControllerSection,
  InputSection,
  SystemSection,
} from "./panel.js";
import { BridgePanel } from "./bridgePanel.js";
import {
  BootstrapNotice,
  useBootstrap,
  type BootstrapAdapter,
  type BootstrapController,
  type BootstrapResponse,
} from "./bootstrap.js";
import { useBridge } from "./useBridge.js";
import type { Bridge } from "./useBridge.js";
import { defaultTokens } from "./tokens.js";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  setLocale("en-US");
});

/** Two token sets, standing in for the two shells. */
const shells = {
  decky: defaultTokens,
  desktop: { ...defaultTokens, fontSize: 14, gap: 10, surface: "#101014" },
};

const bridged: Status = {
  state: "bridged",
  real_mac: "00:11:22:33:44:55",
  virtual_mac: "02:11:22:33:44:55",
  uptime_ms: 125_000,
  input: DEFAULT_INPUT_STATUS,
  controller: DEFAULT_CONTROLLER_STATUS,
  audio: DEFAULT_AUDIO_STATUS,
  system: DEFAULT_SYSTEM_STATUS,
};

/** The shape measured on real hardware, not an invented one. */
const live: Telemetry = {
  rate_hz: 637.6,
  link: "good",
  stalls_per_second: 7,
  gap_p50_ns: 50_000,
  gap_p99_ns: 20_000_000,
  gap_max_ns: 34_073_000,
  bridge_p50_ns: 10_000,
  bridge_p99_ns: 25_000,
  bridge_max_ns: 90_000,
  reports: 5296,
  mic_frames: 0,
  output_reports: 9,
  errors: 0,
  interval_edges_ns: [
    50_000, 100_000, 250_000, 500_000, 1_000_000, 1_500_000, 2_000_000,
    2_500_000, 3_000_000, 4_000_000, 6_000_000, 10_000_000, 20_000_000,
  ],
  interval_counts: [324, 2, 0, 0, 1, 0, 104, 41, 94, 60, 6, 0, 1, 6],
  speaker_frames: 199,
  mic_decoded: 200,
  audio_errors: 0,
  mic_level: 0.4,
};

function bridgeFixture(): Bridge {
  return {
    status: bridged,
    telemetry: live,
    connection: { kind: "connected" },
    rateHz: 638,
    busy: false,
    lastError: null,
    lifecycleSubmitting: null,
    reconnect: vi.fn(),
    toggle: vi.fn(),
    refreshPlatform: vi.fn(),
    refreshSystem: vi.fn(),
    setLoadPolicy: vi.fn(),
    setDeveloperMode: vi.fn(),
    installKernel: vi.fn(),
    buildKernel: vi.fn(),
    updateKernel: vi.fn(),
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

describe("every component renders in both shells", () => {
  // The Decky side is the one nobody tests until it is packaged, so a change
  // that breaks one shell has to be caught here rather than on a device.
  for (const [name, tokens] of Object.entries(shells)) {
    it(`${name}: status header`, () => {
      const { asFragment } = render(
        <StatusHeader status={bridged} tokens={tokens} onToggle={() => {}} />,
      );
      expect(asFragment()).toMatchSnapshot();
    });

    it(`${name}: live numbers`, () => {
      const { asFragment } = render(
        <LiveNumbers telemetry={live} rateHz={638} tokens={tokens} />,
      );
      expect(asFragment()).toMatchSnapshot();
    });

    it(`${name}: distribution`, () => {
      const { asFragment } = render(<Distribution telemetry={live} tokens={tokens} />);
      expect(asFragment()).toMatchSnapshot();
    });

    it(`${name}: diagnostics`, () => {
      const { asFragment } = render(
        <Diagnostics
          status={bridged}
          telemetry={live}
          connection={{ kind: "connected" }}
          daemonVersion={1}
          tokens={tokens}
        />,
      );
      expect(asFragment()).toMatchSnapshot();
    });
  }
});

describe("the shared operational panel", () => {
  for (const layout of ["compact", "wide"] as const) {
    it(`${layout}: exposes the same complete settings surface`, () => {
      const bridge = bridgeFixture();
      render(<BridgePanel bridge={bridge} layout={layout} />);

      for (const page of ["overview", "input", "audio", "diagnostics"]) {
        expect(screen.getByTestId(`page-${page}`)).toBeTruthy();
      }

      fireEvent.click(screen.getByTestId("page-input"));
      for (const mode of ["250", "500", "realtime"]) {
        expect(screen.getByTestId(`input-poll-${mode}`)).toBeTruthy();
      }
      fireEvent.click(screen.getByTestId("input-poll-500"));
      expect(bridge.setPollMode).toHaveBeenCalledWith("500");
      expect(screen.getByTestId("controller-rumble-intensity")).toBeTruthy();
      expect(screen.getByTestId("controller-haptics-intensity")).toBeTruthy();
      expect(screen.getByTestId("controller-trigger-intensity")).toBeTruthy();
      expect(screen.getByTestId("controller-idle-disconnect")).toBeTruthy();
      expect(screen.getByTestId("input-reset-defaults")).toBeTruthy();

      fireEvent.click(screen.getByTestId("page-audio"));
      for (const control of [
        "audio-output-route",
        "audio-haptics",
        "audio-mic",
        "audio-microphone-source",
        "audio-speaker-hardware-gain",
        "audio-buffer",
        "audio-interval",
        "audio-trim",
        "audio-test-tone",
        "audio-test-rumble",
        "audio-test-both",
        "audio-reset-defaults",
      ]) {
        expect(screen.getByTestId(control)).toBeTruthy();
      }

      fireEvent.click(screen.getByTestId("page-system"));
      expect(screen.getByTestId("system-reset-defaults")).toBeTruthy();

      fireEvent.click(screen.getByTestId("page-diagnostics"));
      const diagnostics = screen.getByTestId("diagnostics").textContent ?? "";
      expect(diagnostics).toContain("Realtime");
      expect(diagnostics).toContain("21333 us");
    });
  }

  it("confirms and restores only the current configuration page", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      input: { ...bridge.status.input, poll_mode: "500" },
      audio: { ...bridge.status.audio, output_route: "headset" },
      system: {
        ...bridge.status.system,
        load_policy: "manual",
        actions: {
          ...bridge.status.system.actions,
          set_load_policy: { available: true },
        },
      },
    };
    render(<BridgePanel bridge={bridge} />);

    fireEvent.click(screen.getByTestId("page-input"));
    fireEvent.click(screen.getByTestId("input-reset-defaults"));
    expect(bridge.resetSettings).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("input-reset-defaults-confirm"));
    expect(bridge.resetSettings).toHaveBeenCalledWith("input");

    fireEvent.click(screen.getByTestId("page-audio"));
    fireEvent.click(screen.getByTestId("audio-reset-defaults"));
    fireEvent.click(screen.getByTestId("audio-reset-defaults-confirm"));
    expect(bridge.resetSettings).toHaveBeenCalledWith("audio");

    fireEvent.click(screen.getByTestId("page-system"));
    fireEvent.click(screen.getByTestId("system-reset-defaults"));
    fireEvent.click(screen.getByTestId("system-reset-defaults-confirm"));
    expect(bridge.resetSettings).toHaveBeenCalledWith("system");
    expect(bridge.resetSettings).toHaveBeenCalledTimes(3);
  });

  it("keeps Input restore available when only HD haptics differs", () => {
    const bridge = bridgeFixture();
    bridge.status = {
      ...bridge.status,
      controller: {
        ...bridge.status.controller,
        haptics_intensity_adjustment: 25,
      },
    };
    render(<BridgePanel bridge={bridge} />);

    fireEvent.click(screen.getByTestId("page-input"));
    expect(screen.getByTestId("input-reset-defaults")).toHaveProperty("disabled", false);
  });

  it("disables stale controls throughout the shared panel after disconnect", () => {
    const bridge = bridgeFixture();
    bridge.connection = { kind: "unreachable", message: "socket closed" };
    render(<BridgePanel bridge={bridge} />);

    expect(screen.getByText("Daemon unavailable")).toBeTruthy();
    expect(screen.getByRole("switch")).toHaveProperty("disabled", true);
    fireEvent.click(screen.getByTestId("page-input"));
    expect(screen.getByTestId("input-poll-500")).toHaveProperty("disabled", true);
    expect(screen.getByTestId("controller-rumble-intensity")).toHaveProperty(
      "disabled",
      true,
    );

    fireEvent.click(screen.getByTestId("page-audio"));
    expect(screen.getByTestId("audio-output-route")).toHaveProperty("disabled", true);
    expect(screen.getByTestId("audio-test-tone")).toHaveProperty("disabled", true);
  });
});

describe("the input section", () => {
  it("changes only to one of the daemon-advertised polling tiers", () => {
    const changed = vi.fn();
    render(
      <InputSection input={DEFAULT_INPUT_STATUS} onPollMode={changed} />,
    );
    expect(screen.getByTestId("input-poll-realtime").getAttribute("aria-checked")).toBe(
      "true",
    );
    fireEvent.click(screen.getByTestId("input-poll-250"));
    expect(changed).toHaveBeenCalledWith("250");
  });
});

describe("the controller settings section", () => {
  it("shows the neutral point as an explicit 0% pass-through", () => {
    render(
      <ControllerSection
        controller={DEFAULT_CONTROLLER_STATUS}
        onRumbleIntensityAdjustment={() => {}}
        onHapticsIntensityAdjustment={() => {}}
        onTriggerIntensityAdjustment={() => {}}
      />,
    );
    expect(screen.getAllByText("0%", { exact: true })).toHaveLength(3);
  });

  it("commits signed rumble, haptics, trigger, and idle settings independently", () => {
    vi.useFakeTimers();
    const rumble = vi.fn();
    const haptics = vi.fn();
    const trigger = vi.fn();
    const idle = vi.fn();
    render(
      <ControllerSection
        controller={DEFAULT_CONTROLLER_STATUS}
        onRumbleIntensityAdjustment={rumble}
        onHapticsIntensityAdjustment={haptics}
        onTriggerIntensityAdjustment={trigger}
        onIdleDisconnect={idle}
      />,
    );
    fireEvent.change(screen.getByTestId("controller-rumble-intensity"), {
      target: { value: "45" },
    });
    fireEvent.change(screen.getByTestId("controller-haptics-intensity"), {
      target: { value: "-15" },
    });
    fireEvent.change(screen.getByTestId("controller-trigger-intensity"), {
      target: { value: "-40" },
    });
    fireEvent.change(screen.getByTestId("controller-idle-disconnect"), {
      target: { value: "17" },
    });
    act(() => vi.advanceTimersByTime(150));
    expect(rumble).toHaveBeenCalledWith(45);
    expect(haptics).toHaveBeenCalledWith(-15);
    expect(trigger).toHaveBeenCalledWith(-40);
    expect(idle).toHaveBeenCalledWith(17);
  });
});

describe("the switch", () => {
  it("is off and offered when a controller is available", () => {
    const toggled = vi.fn();
    render(
      <StatusHeader
        status={{
          state: "available",
          hidraw: "/dev/hidraw6",
          input: DEFAULT_INPUT_STATUS,
          controller: DEFAULT_CONTROLLER_STATUS,
          audio: DEFAULT_AUDIO_STATUS,
          system: DEFAULT_SYSTEM_STATUS,
        }}
        onToggle={toggled}
      />,
    );
    const control = screen.getByRole("switch");
    expect(control).toHaveProperty("disabled", false);
    expect(control.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(control);
    expect(toggled).toHaveBeenCalledWith(true);
  });

  it("is on and can be turned off while bridged", () => {
    const toggled = vi.fn();
    render(<StatusHeader status={bridged} onToggle={toggled} />);
    fireEvent.click(screen.getByRole("switch"));
    expect(toggled).toHaveBeenCalledWith(false);
  });

  it("cannot be pressed with no controller", () => {
    render(
      <StatusHeader
        status={{
          state: "no_controller",
          input: DEFAULT_INPUT_STATUS,
          controller: DEFAULT_CONTROLLER_STATUS,
          audio: DEFAULT_AUDIO_STATUS,
          system: DEFAULT_SYSTEM_STATUS,
        }}
        onToggle={() => {}}
      />,
    );
    expect(screen.getByRole("switch")).toHaveProperty("disabled", true);
  });

  it("explains a blocked system rather than offering a dead control", () => {
    // The specific failure this component exists to prevent: a switch that
    // looks available and silently does nothing.
    render(
      <StatusHeader
        status={{
          state: "blocked",
          reason: "access is granted by membership of input",
          input: DEFAULT_INPUT_STATUS,
          controller: DEFAULT_CONTROLLER_STATUS,
          audio: DEFAULT_AUDIO_STATUS,
          system: DEFAULT_SYSTEM_STATUS,
        }}
        onToggle={() => {}}
      />,
    );
    expect(screen.getByRole("switch")).toHaveProperty("disabled", true);
    expect(screen.getByText(/membership of input/)).toBeTruthy();
  });

  it("cannot be pressed while a request is in flight", () => {
    const toggled = vi.fn();
    render(<StatusHeader status={bridged} busy onToggle={toggled} />);
    const control = screen.getByRole("switch");
    expect(control).toHaveProperty("disabled", true);
    fireEvent.click(control);
    expect(toggled).not.toHaveBeenCalled();
  });
});

describe("kernel lifecycle controls", () => {
  const system = {
    ...DEFAULT_SYSTEM_STATUS,
    module_phase: "recovery_required" as const,
    state: "module_incompatible" as const,
    platform: {
      target: {
        architecture: "x86_64",
        kernel_release:
          "6.16.12-drmexec7-valve24.5-1-neptune-616-drm-exec-gf253f5da553e",
      },
      boot_id: "02be5b6c-3267-47d9-af65-3b3706066704",
      distribution: {
        id: "steamos",
        name: "SteamOS",
        version_id: "3.8.24",
        id_like: ["arch"],
      },
      provider: "steam_os" as const,
      init_system: "systemd" as const,
      security: {
        secure_boot: "disabled" as const,
        lockdown: "none" as const,
        module_signature_enforced: "no" as const,
        unsigned_module_policy: "allowed" as const,
      },
      build: {
        container_engine: "podman" as const,
        headers: {
          kind: "provider_archive" as const,
          package: "linux-test-headers",
          version: "1-1",
          repository_suffix: "3.8",
        },
        readiness: "candidate_inputs_present" as const,
      },
    },
    bundle: {
      state: "incompatible" as const,
      modules: [
        {
          name: "ds5bridge_vhci",
          loaded: true,
          expected_abis: [4],
          actual_abi: 3,
          version: "0.9.0",
          compatible: false,
          reason: "abi_mismatch" as const,
        },
        {
          name: "ds5bridge_gadget",
          loaded: true,
          expected_abis: [2],
          compatible: false,
          reason: "abi_unavailable" as const,
        },
      ],
      udc_present: true,
      uac_state_present: true,
      uac_device_present: true,
      ownership: {
        state: "unowned" as const,
        current_boot_recorded: false,
        reason: "ownership_not_recorded" as const,
      },
    },
    actions: {
      ...DEFAULT_SYSTEM_STATUS.actions,
      set_load_policy: { available: true },
      refresh_platform: { available: true },
      refresh_releases: { available: false, reason: "release_key_not_configured" },
      install_prebuilt: { available: false, reason: "release_key_not_configured" },
      build_local: { available: false, reason: "release_key_not_configured" },
      load: { available: false, reason: "module_lifecycle_not_implemented" },
      unload: { available: false, reason: "module_lifecycle_not_implemented" },
      remove: { available: false, reason: "module_lifecycle_not_implemented" },
    },
  };

  it("shows exact host and ABI facts and wires the safe actions", () => {
    const refresh = vi.fn();
    const policy = vi.fn();
    render(
      <SystemSection
        system={system}
        onRefresh={refresh}
        onLoadPolicy={policy}
        onInstall={() => {}}
        onBuild={() => {}}
        onLoad={() => {}}
        onUnload={() => {}}
        onRemove={() => {}}
      />,
    );
    expect(screen.getByText(system.platform.target.kernel_release)).toBeTruthy();
    expect(screen.getByText("ABI 3 / 4")).toBeTruthy();
    expect(screen.getByText("Not manager-owned")).toBeTruthy();
    expect(screen.getByText(/will not be adopted/)).toBeTruthy();
    expect(screen.getByTestId("system-install")).toHaveProperty("disabled", true);
    expect(screen.getByText(/Strict metadata verification/)).toBeTruthy();
    fireEvent.click(screen.getByTestId("system-refresh"));
    fireEvent.click(screen.getByRole("radio", { name: "On controller" }));
    expect(refresh).toHaveBeenCalledOnce();
    expect(policy).toHaveBeenCalledWith("controller");
  });

  it("has the same lifecycle controls and facts in Chinese", () => {
    setLocale("zh-CN");
    render(
      <SystemSection
        system={system}
        onRefresh={() => {}}
        onLoadPolicy={() => {}}
        onInstall={() => {}}
        onBuild={() => {}}
        onLoad={() => {}}
        onUnload={() => {}}
        onRemove={() => {}}
      />,
    );
    expect(screen.getByText("需要恢复")).toBeTruthy();
    expect(screen.getByText("不属于当前管理器")).toBeTruthy();
    expect(screen.getByText(/不会自动接管/)).toBeTruthy();
    expect(screen.getByRole("radio", { name: "连接手柄时" })).toBeTruthy();
    expect(screen.getByText(system.platform.target.kernel_release)).toBeTruthy();
  });

  it("confirms the same persistent developer mode in the desktop shell", () => {
    const change = vi.fn();
    const candidate = {
      ...system,
      actions: {
        ...system.actions,
        set_developer_mode: { available: true },
      },
    };
    render(
      <SystemSection
        system={candidate}
        onRefresh={() => {}}
        onLoadPolicy={() => {}}
        onDeveloperMode={change}
        onInstall={() => {}}
        onBuild={() => {}}
        onLoad={() => {}}
        onUnload={() => {}}
        onRemove={() => {}}
      />,
    );

    fireEvent.click(screen.getByTestId("system-developer-mode"));
    expect(screen.getByTestId("system-confirm-developer")).toBeTruthy();
    expect(screen.getByText(/extreme case trigger a kernel fault/i)).toBeTruthy();
    fireEvent.click(screen.getByTestId("system-confirm-developer-accept"));
    expect(change).toHaveBeenCalledWith(true);
  });

  it("does not offer install, build, or load over an unowned runtime", () => {
    const unsafe = {
      ...system,
      actions: {
        ...system.actions,
        install_prebuilt: { available: true },
        build_local: { available: true },
        load: { available: true },
      },
    };
    render(
      <SystemSection
        system={unsafe}
        onRefresh={() => {}}
        onLoadPolicy={() => {}}
        onInstall={() => {}}
        onBuild={() => {}}
        onLoad={() => {}}
        onUnload={() => {}}
        onRemove={() => {}}
      />,
    );

    expect(screen.getByTestId("system-runtime-blocked")).toBeTruthy();
    expect(screen.getByTestId("system-install")).toHaveProperty("disabled", true);
    expect(screen.getByTestId("system-build")).toHaveProperty("disabled", true);
    expect(screen.getByTestId("system-load")).toHaveProperty("disabled", true);
    expect(screen.getByTestId("system-remove")).toHaveProperty("disabled", true);
  });

  it("shows an exact network release and enables the explicit install action", () => {
    const install = vi.fn();
    const available = {
      ...system,
      module_phase: "absent" as const,
      state: "module_missing" as const,
      bundle: {
        ...system.bundle,
        state: "missing" as const,
        modules: [],
        udc_present: false,
        uac_state_present: false,
        uac_device_present: false,
        ownership: { state: "missing" as const, current_boot_recorded: false },
      },
      release_trust_configured: true,
      release: {
        state: "exact" as const,
        generated_at: 1_753_800_000,
        index_sha256: "b".repeat(64),
        release_tag: "kernel-v0.10.0",
        manifest_sha256: "a".repeat(64),
      },
      actions: {
        ...system.actions,
        refresh_releases: { available: true },
        install_prebuilt: { available: true },
      },
    };
    render(
      <SystemSection
        system={available}
        onRefresh={() => {}}
        onLoadPolicy={() => {}}
        onInstall={install}
        onBuild={() => {}}
        onLoad={() => {}}
        onUnload={() => {}}
        onRemove={() => {}}
      />,
    );

    expect(screen.getByText("Exact bundle available")).toBeTruthy();
    expect(screen.getByText(/kernel-v0\.10\.0/)).toBeTruthy();
    expect(screen.getByText("aaaaaaaaaaaa")).toBeTruthy();
    const button = screen.getByTestId("system-install");
    expect(button).toHaveProperty("disabled", false);
    fireEvent.click(button);
    expect(install).toHaveBeenCalledOnce();
  });

  it("requires confirmation before building for the current running kernel", () => {
    const build = vi.fn();
    const available = {
      ...system,
      module_phase: "absent" as const,
      state: "module_missing" as const,
      bundle: {
        ...system.bundle,
        state: "missing" as const,
        modules: [],
        udc_present: false,
        uac_state_present: false,
        uac_device_present: false,
        ownership: { state: "missing" as const, current_boot_recorded: false },
      },
      release_trust_configured: true,
      actions: {
        ...system.actions,
        build_local: { available: true },
      },
    };
    render(
      <SystemSection
        system={available}
        onRefresh={() => {}}
        onLoadPolicy={() => {}}
        onInstall={() => {}}
        onBuild={build}
        onLoad={() => {}}
        onUnload={() => {}}
        onRemove={() => {}}
      />,
    );

    const button = screen.getByTestId("system-build");
    expect(button).toHaveProperty("disabled", false);
    fireEvent.click(button);
    expect(build).not.toHaveBeenCalled();
    expect(screen.getByTestId("system-confirm-build").textContent).toContain(
      "Build a kernel module bundle for this exact running kernel?",
    );
    fireEvent.click(screen.getByTestId("system-confirm-build-accept"));
    expect(build).toHaveBeenCalledOnce();
  });

  it("shows exact candidate provenance and disables actions during a kernel job", () => {
    const running = {
      ...system,
      candidates: {
        selected: {
          state: "ready" as const,
          manifest_sha256: "a".repeat(64),
          origin: "signed_release" as const,
        },
        last_known_good: {
          state: "ready" as const,
          manifest_sha256: "b".repeat(64),
          origin: "explicit_local_build" as const,
        },
      },
      job: {
        id: 7,
        state: "running" as const,
        kind: "load_selected" as const,
        stage: "loading_modules" as const,
        completed_steps: 3,
        total_steps: 6,
        started_at_ms: Date.now() - 2_000,
        updated_at_ms: Date.now(),
        history: ["validating_candidate" as const, "loading_modules" as const],
        detail: "loading ds5bridge_gadget from the verified cache",
      },
    };
    render(
      <SystemSection
        system={running}
        onRefresh={() => {}}
        onLoadPolicy={() => {}}
        onInstall={() => {}}
        onBuild={() => {}}
        onLoad={() => {}}
        onUnload={() => {}}
        onRemove={() => {}}
      />,
    );

    expect(screen.getByText("Selected candidate")).toBeTruthy();
    expect(screen.getByText("Known-good bundle")).toBeTruthy();
    expect(screen.getByText("network download")).toBeTruthy();
    expect(screen.getByText("local reproducible build")).toBeTruthy();
    expect(screen.getByText("Load selected")).toBeTruthy();
    expect(screen.getByText("Running")).toBeTruthy();
    expect(screen.getAllByText("Loading DS5Bridge modules").length).toBeGreaterThan(0);
    expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("50");
    expect(screen.getByText(/Step 3 of 6/)).toBeTruthy();
    expect(screen.getByText(/loading ds5bridge_gadget/)).toBeTruthy();
    expect(screen.getByTestId("system-refresh")).toHaveProperty("disabled", true);
    expect(screen.getByTestId("system-load")).toHaveProperty("disabled", true);
  });
});

describe("the numbers", () => {
  it("says there is nothing to measure rather than showing zeros", () => {
    render(<LiveNumbers telemetry={null} />);
    expect(screen.getByText(/Nothing to measure/)).toBeTruthy();
    // Zeros would read as a broken link rather than as one that is not running.
    expect(screen.queryByText("0 Hz")).toBeNull();
  });

  it("shows the smoothed rate when one is supplied", () => {
    render(<LiveNumbers telemetry={live} rateHz={640} />);
    expect(screen.getByText("640 Hz")).toBeTruthy();
  });

  it("marks percentiles as the bucket bounds they are", () => {
    render(<LiveNumbers telemetry={live} />);
    expect(screen.getByText("≤ 20.00 ms")).toBeTruthy();
  });

  it("colours a stall rate that has gone bad", () => {
    // Compared against the healthy render rather than against a colour
    // literal: the DOM normalises hex to rgb, so asserting on the token's
    // spelling would test jsdom rather than the component.
    render(<LiveNumbers telemetry={live} />);
    const healthy = (screen.getByText("7.0/s") as HTMLElement).style.color;
    cleanup();

    render(<LiveNumbers telemetry={{ ...live, stalls_per_second: 40, link: "poor" }} />);
    const bad = (screen.getByText("40.0/s") as HTMLElement).style.color;
    expect(bad).not.toBe(healthy);
  });

  it("explains why a 650 Hz link has a 50 microsecond median gap", () => {
    // Two numbers that look contradictory and are both true; leaving that
    // unexplained is what makes people think the bridge is broken.
    render(<Distribution telemetry={live} />);
    expect(screen.getByText(/back to back in pairs/)).toBeTruthy();
  });

  it("draws one bar per bucket including the unbounded one", () => {
    const { container } = render(<Distribution telemetry={live} />);
    expect(container.querySelectorAll("div[title]").length).toBe(
      live.interval_counts.length,
    );
  });
});

describe("the connection notice", () => {
  it("stays out of the way when everything is fine", () => {
    const { container } = render(
      <ConnectionNotice connection={{ kind: "connected" }} />,
    );
    expect(container.innerHTML).toBe("");
  });

  it("tells the user to start the daemon", () => {
    render(
      <ConnectionNotice connection={{ kind: "unreachable", message: "ENOENT" }} />,
    );
    expect(screen.getByRole("status").textContent).toMatch(/not running/);
  });

  it("distinguishes a version mismatch, because the fix is different", () => {
    render(
      <ConnectionNotice connection={{ kind: "incompatible", theirs: 4, ours: 1 }} />,
    );
    const text = screen.getByRole("status").textContent ?? "";
    expect(text).toMatch(/protocol 4/);
    expect(text).toMatch(/Update/);
  });
});

describe("the fixed Decky bootstrap", () => {
  function controller(overrides: Partial<BootstrapController> = {}): BootstrapController {
    return {
      phase: "ready",
      status: {
        schema: 2,
        package_version: "0.1.0",
        package_release: "a".repeat(64),
        architecture: "x86_64",
        installed: false,
        current_release: null,
        update_available: false,
        service_enabled: false,
        daemon_running: false,
        daemon_start_required: false,
        integration_active: false,
        integration_activation_required: false,
        remove_available: false,
        remove_blocked_reason: "not_installed",
        runtime_residue: [],
        integration_residue: [],
        retained_state: false,
        retained_data: [],
        purge_available: false,
        purge_blocked_reason: "no_retained_state",
      },
      error: null,
      operation: null,
      refresh: vi.fn(),
      install: vi.fn(),
      start: vi.fn(),
      completeSetup: vi.fn(),
      ...overrides,
    };
  }

  it("requires a second explicit confirmation and lists the fixed changes", () => {
    const bootstrap = controller();
    render(<BootstrapNotice bootstrap={bootstrap} />);

    fireEvent.click(screen.getByTestId("bootstrap-install"));
    expect(bootstrap.install).not.toHaveBeenCalled();
    expect(screen.getByText(/\/var\/lib\/ds5bridge\/current/i)).toBeTruthy();
    expect(screen.getByText(/50-ds5bridge-hook\.conf/i)).toBeTruthy();
    expect(screen.getByText(/multi-user\.target\.wants/i)).toBeTruthy();
    expect(screen.getByText(/90-ds5bridge-usb-audio\.conf/i)).toBeTruthy();
    expect(screen.getByText(/start only the DS5Bridge runtime service/i)).toBeTruthy();

    fireEvent.click(screen.getByTestId("bootstrap-confirm"));
    expect(bootstrap.install).toHaveBeenCalledOnce();
  });

  it("offers non-disruptive recovery when an installed daemon is stopped", () => {
    const bootstrap = controller({
      status: {
        ...controller().status!,
        installed: true,
        current_release: "b".repeat(64),
        service_enabled: true,
        daemon_start_required: true,
        integration_activation_required: true,
      },
    });
    render(
      <BootstrapNotice
        bootstrap={bootstrap}
      />,
    );
    expect(screen.getByText(/does not restart Bluetooth/i)).toBeTruthy();
    expect(screen.queryByTestId("bootstrap-install")).toBeNull();
    fireEvent.click(screen.getByTestId("bootstrap-start"));
    expect(bootstrap.start).toHaveBeenCalledOnce();
    expect(screen.queryByText(/Every connected Bluetooth device/i)).toBeNull();
  });

  it("repairs a recorded release instead of presenting it as a first install", () => {
    const bootstrap = controller({
      status: {
        ...controller().status!,
        current_release: "b".repeat(64),
        daemon_running: true,
        integration_residue: ["/etc/systemd/system/ds5bridge.service"],
      },
    });
    render(<BootstrapNotice bootstrap={bootstrap} />);

    expect(screen.getByText(/managed system integration is incomplete/i)).toBeTruthy();
    expect(screen.queryByTestId("bootstrap-install")).toBeNull();
    fireEvent.click(screen.getByTestId("bootstrap-repair"));

    expect(screen.getByText(/Repair stops any old bridge/i)).toBeTruthy();
    expect(screen.getByText(/After repair, integration returns to pending/i)).toBeTruthy();
    fireEvent.click(screen.getByTestId("bootstrap-confirm"));
    expect(bootstrap.install).toHaveBeenCalledOnce();
  });

  it("keeps an explicit result after a bundled update succeeds", () => {
    const bootstrap = controller({
      status: {
        ...controller().status!,
        installed: true,
        current_release: "b".repeat(64),
        service_enabled: true,
        daemon_running: true,
        remove_available: true,
        remove_blocked_reason: null,
      },
      operation: {
        action: "update",
        state: "succeeded",
        packageVersion: "0.1.8",
        startedAtMs: 10,
        finishedAtMs: 20,
      },
    });

    render(<BootstrapNotice bootstrap={bootstrap} />);

    expect(screen.getByTestId("bootstrap-ready").textContent).toMatch(
      /DS5Bridge 0\.1\.8 is updated/i,
    );
  });

  it("shows a submitted update as a running operation", () => {
    const bootstrap = controller({
      phase: "installing",
      status: {
        ...controller().status!,
        installed: true,
        current_release: "b".repeat(64),
        update_available: true,
        daemon_running: true,
      },
      operation: {
        action: "update",
        state: "running",
        packageVersion: "0.1.8",
        startedAtMs: Date.now(),
      },
    });

    render(<BootstrapNotice bootstrap={bootstrap} />);

    expect(screen.getByTestId("bootstrap-progress").textContent).toMatch(
      /Switching to DS5Bridge 0\.1\.8/i,
    );
  });

  it("moves a real controller from submitted update to a retained success", async () => {
    const initial = {
      ...controller().status!,
      package_version: "0.1.8",
      installed: true,
      current_release: "b".repeat(64),
      update_available: true,
      daemon_running: true,
    };
    const completed = {
      ...initial,
      current_release: initial.package_release,
      update_available: false,
      changed: true,
    };
    let finishInstall!: (response: BootstrapResponse) => void;
    const adapter: BootstrapAdapter = {
      status: vi.fn(async (): Promise<BootstrapResponse> => ({
        ok: true,
        status: initial,
      })),
      install: vi.fn(() => new Promise<BootstrapResponse>((resolve) => {
        finishInstall = resolve;
      })),
      start: vi.fn(async (): Promise<BootstrapResponse> => ({
        ok: true,
        status: completed,
      })),
      completeSetup: vi.fn(async (): Promise<BootstrapResponse> => ({
        ok: true,
        status: completed,
      })),
    };
    function Harness() {
      const bootstrap = useBootstrap(adapter, true);
      return bootstrap ? <BootstrapNotice bootstrap={bootstrap} /> : null;
    }

    render(<Harness />);
    await waitFor(() => expect(screen.getByTestId("bootstrap-update")).toBeTruthy());
    fireEvent.click(screen.getByTestId("bootstrap-update"));
    fireEvent.click(screen.getByTestId("bootstrap-confirm"));

    expect(screen.getByTestId("bootstrap-progress").textContent).toMatch(
      /Switching to DS5Bridge 0\.1\.8/i,
    );
    await act(async () => finishInstall({ ok: true, status: completed }));

    await waitFor(() => expect(screen.getByTestId("bootstrap-ready").textContent).toMatch(
      /DS5Bridge 0\.1\.8 is updated/i,
    ));
  });

  it("replaces the generic daemon hint only on Decky's unreachable path", () => {
    const bridge = bridgeFixture();
    bridge.connection = { kind: "unreachable", message: "ENOENT" };
    render(<BridgePanel bridge={bridge} bootstrap={controller()} />);
    expect(screen.getByTestId("bootstrap-notice")).toBeTruthy();
    expect(screen.queryByText(/Start ds5bridged/)).toBeNull();
  });

  it("leaves plugin uninstall exclusively to Decky Loader", () => {
    const bootstrap = controller({
      status: {
        ...controller().status!,
        installed: true,
        current_release: "b".repeat(64),
        service_enabled: true,
        daemon_running: true,
        remove_available: true,
        remove_blocked_reason: null,
      },
    });
    render(<BridgePanel bridge={bridgeFixture()} bootstrap={bootstrap} />);

    expect(screen.queryByTestId("bootstrap-notice")).toBeNull();
    fireEvent.click(screen.getByTestId("page-system"));
    expect(screen.queryByTestId("bootstrap-maintenance")).toBeNull();
    expect(screen.queryByTestId("bootstrap-remove")).toBeNull();
    expect(screen.queryByTestId("bootstrap-purge")).toBeNull();
  });
});

describe("diagnostics", () => {
  it("is selectable text carrying everything a bug report needs", () => {
    render(
      <Diagnostics
        status={bridged}
        telemetry={live}
        connection={{ kind: "connected" }}
        daemonVersion={1}
      />,
    );
    const text = screen.getByTestId("diagnostics").textContent ?? "";
    for (const expected of [
      "00:11:22:33:44:55",
      "02:11:22:33:44:55",
      "637.6 Hz",
      "34.07 ms",
      "protocol",
      "selected candidate",
      "kernel job      id=0 idle",
    ]) {
      expect(text).toContain(expected);
    }
  });

  it("omits what it does not have instead of printing blanks", () => {
    render(
      <Diagnostics
        status={{
          state: "no_controller",
          input: DEFAULT_INPUT_STATUS,
          controller: DEFAULT_CONTROLLER_STATUS,
          audio: DEFAULT_AUDIO_STATUS,
          system: DEFAULT_SYSTEM_STATUS,
        }}
        telemetry={null}
        connection={{ kind: "unreachable", message: "x" }}
        daemonVersion={1}
      />,
    );
    const text = screen.getByTestId("diagnostics").textContent ?? "";
    expect(text).not.toContain("controller ");
    expect(text).toContain("no_controller");
  });
});

describe("useBridge", () => {
  /** A transport the test hands messages to, standing in for a daemon. */
  class Scripted implements Transport {
    sent: string[] = [];
    line: ((line: string) => void) | null = null;
    close_: ((reason: string) => void) | null = null;
    respond: ((method: string) => { result?: unknown; error?: { code: string; message: string } } | undefined) | null = null;
    send(line: string) {
      this.sent.push(line);
      // Answer every request, so the client finishes connecting.
      const { id, method } = JSON.parse(line) as { id: number; method: string };
      const response = this.respond?.(method) ?? {
        result: method === "subscribe" ? { hz: 10 } : bridged,
      };
      queueMicrotask(() =>
        this.line?.(
          JSON.stringify({ version: PROTOCOL_VERSION, id, ...response }),
        ),
      );
    }
    onLine(handler: (line: string) => void) {
      this.line = handler;
    }
    onClose(handler: (reason: string) => void) {
      this.close_ = handler;
    }
    close() {}
    push(value: unknown) {
      this.line?.(JSON.stringify(value));
    }
  }

  function Probe({ transport }: { transport: Scripted }) {
    const bridge = useBridge(async () => transport);
    return (
      <div>
        <span data-testid="state">{bridge.status.state}</span>
        <span data-testid="rate">{Math.round(bridge.rateHz)}</span>
        <span data-testid="connection">{bridge.connection.kind}</span>
        <span data-testid="last-error">{bridge.lastError}</span>
        <span data-testid="job-state">{bridge.status.system.job.state}</span>
        <span data-testid="current-job">{bridge.status.system.job.id}</span>
        <span data-testid="module-phase">{bridge.status.system.module_phase}</span>
        <span data-testid="lifecycle-revision">{bridge.status.system.revision}</span>
        <button onClick={() => bridge.toggle(true)}>start</button>
        <button onClick={() => void bridge.refreshSystem()}>refresh system</button>
        <button onClick={() => void bridge.buildKernel()}>build kernel</button>
      </div>
    );
  }

  function ReconnectProbe({ transports }: { transports: Scripted[] }) {
    const bridge = useBridge(async () => {
      const transport = transports.shift();
      if (!transport) throw new Error("no scripted reconnect transport");
      return transport;
    });
    return (
      <div>
        <span data-testid="connection">{bridge.connection.kind}</span>
        <span data-testid="module-phase">{bridge.status.system.module_phase}</span>
        <span data-testid="lifecycle-revision">{bridge.status.system.revision}</span>
        <button onClick={bridge.reconnect}>reconnect now</button>
      </div>
    );
  }

  it("connects, subscribes and renders what arrives", async () => {
    const transport = new Scripted();
    render(<Probe transport={transport} />);
    await waitFor(() =>
      expect(screen.getByTestId("connection").textContent).toBe("connected"),
    );
    expect(JSON.parse(transport.sent[0]!).method).toBe("subscribe");

    await act(async () => {
      transport.push({ version: PROTOCOL_VERSION, event: "telemetry", data: live });
    });
    expect(screen.getByTestId("rate").textContent).toBe("638");
  });

  it("drops stale numbers when the daemon goes away", async () => {
    // Leaving the last rate on screen makes a dead daemon look like a live one.
    const transport = new Scripted();
    render(<Probe transport={transport} />);
    await waitFor(() =>
      expect(screen.getByTestId("connection").textContent).toBe("connected"),
    );
    await act(async () => {
      transport.push({ version: PROTOCOL_VERSION, event: "telemetry", data: live });
    });
    expect(screen.getByTestId("rate").textContent).toBe("638");

    await act(async () => {
      transport.close_?.("daemon exited");
    });
    expect(screen.getByTestId("rate").textContent).toBe("0");
    expect(screen.getByTestId("connection").textContent).toBe("unreachable");
  });

  it("reads the terminal daemon job immediately after a lifecycle request fails", async () => {
    const transport = new Scripted();
    let refreshFailed = false;
    const failedStatus: Status = {
      ...bridged,
      system: {
        ...bridged.system,
        job: {
          id: 19,
          state: "failed",
          kind: "refresh_releases",
          stage: "fetching_release_index",
          completed_steps: 1,
          total_steps: 3,
          history: ["probing_platform", "fetching_release_index"],
          reason: "release_fetch_failed",
          detail: "bounded fetch failure",
        },
      },
    };
    transport.respond = (method) => {
      if (method === "system.refresh") {
        refreshFailed = true;
        return {
          error: { code: "release_fetch_failed", message: "release fetch failed" },
        };
      }
      if (method === "status" && refreshFailed) return { result: failedStatus };
      return undefined;
    };

    render(<Probe transport={transport} />);
    await waitFor(() =>
      expect(screen.getByTestId("connection").textContent).toBe("connected"),
    );
    fireEvent.click(screen.getByText("refresh system"));

    await waitFor(() =>
      expect(screen.getByTestId("job-state").textContent).toBe("failed"),
    );
    expect(screen.getByTestId("last-error").textContent).toBe("release fetch failed");
    expect(screen.getByTestId("current-job").textContent).toBe("19");
  });

  it("sends a lifecycle command from the mounted UI and reconciles its job receipt", async () => {
    const transport = new Scripted();
    let buildAccepted = false;
    const running: Status = {
      ...bridged,
      system: {
        ...bridged.system,
        revision: 8,
        module_phase: "absent",
        job: {
          id: 31,
          state: "running",
          kind: "build_local",
          stage: "preparing_container",
          completed_steps: 5,
          total_steps: 17,
          history: ["preparing_container"],
        },
      },
    };
    transport.respond = (method) => {
      if (method === "system.build_local") {
        buildAccepted = true;
        return {
          result: { job_id: 31, accepted: true, snapshot_revision: 7 },
        };
      }
      if (method === "status" && buildAccepted) return { result: running };
      return undefined;
    };

    render(<Probe transport={transport} />);
    await waitFor(() =>
      expect(screen.getByTestId("connection").textContent).toBe("connected"),
    );
    fireEvent.click(screen.getByText("build kernel"));

    await waitFor(() => expect(screen.getByTestId("current-job").textContent).toBe("31"));
    expect(transport.sent.map((line) => JSON.parse(line).method)).toContain("system.build_local");
    expect(screen.getByTestId("job-state").textContent).toBe("running");
  });

  it("does not let an older lifecycle revision overwrite a newer snapshot", async () => {
    const transport = new Scripted();
    render(<Probe transport={transport} />);
    await waitFor(() =>
      expect(screen.getByTestId("connection").textContent).toBe("connected"),
    );
    const newer: Status = {
      ...bridged,
      system: { ...bridged.system, revision: 20, module_phase: "prepared" },
    };
    const stale: Status = {
      ...bridged,
      system: { ...bridged.system, revision: 19, module_phase: "absent" },
    };
    await act(async () => {
      transport.push({ version: PROTOCOL_VERSION, event: "status", data: newer });
      transport.push({ version: PROTOCOL_VERSION, event: "status", data: stale });
    });

    expect(screen.getByTestId("lifecycle-revision").textContent).toBe("20");
    expect(screen.getByTestId("module-phase").textContent).toBe("prepared");
  });

  it("accepts a new daemon revision epoch after userspace restart", async () => {
    const first = new Scripted();
    const second = new Scripted();
    const beforeRestart: Status = {
      ...bridged,
      system: { ...bridged.system, revision: 20, module_phase: "prepared" },
    };
    const afterRestart: Status = {
      ...bridged,
      system: { ...bridged.system, revision: 1, module_phase: "absent" },
    };
    first.respond = (method) => method === "status" ? { result: beforeRestart } : undefined;
    second.respond = (method) => method === "status" ? { result: afterRestart } : undefined;

    render(<ReconnectProbe transports={[first, second]} />);
    await waitFor(() =>
      expect(screen.getByTestId("lifecycle-revision").textContent).toBe("20"),
    );

    await act(async () => first.close_?.("daemon restarted"));
    fireEvent.click(screen.getByText("reconnect now"));

    await waitFor(() =>
      expect(screen.getByTestId("connection").textContent).toBe("connected"),
    );
    expect(screen.getByTestId("lifecycle-revision").textContent).toBe("1");
    expect(screen.getByTestId("module-phase").textContent).toBe("absent");
  });
});

describe("translation", () => {
  afterEach(() => setLocale("en-US"));

  it("renders the whole panel in Simplified Chinese", () => {
    setLocale("zh-CN");
    const { asFragment } = render(
      <div>
        <StatusHeader status={bridged} onToggle={() => {}} />
        <LiveNumbers telemetry={live} rateHz={638} />
        <Distribution telemetry={live} />
        <ConnectionNotice connection={{ kind: "incompatible", theirs: 4, ours: 1 }} />
        <Diagnostics
          status={bridged}
          telemetry={live}
          connection={{ kind: "connected" }}
          daemonVersion={1}
        />
      </div>,
    );
    expect(asFragment()).toMatchSnapshot();
  });

  it("leaves no English in the Chinese panel's own text", () => {
    // Catches a string that was added to a component but never given a key.
    setLocale("zh-CN");
    const { container } = render(<LiveNumbers telemetry={live} rateHz={638} />);
    const text = container.textContent ?? "";
    // Units and the p99 label stay Latin on purpose; nothing else should be.
    const latinWords = text.match(/[A-Za-z]{4,}/g) ?? [];
    expect(latinWords).toEqual([]);
  });

  it("switches language without a reload", () => {
    setLocale("en-US");
    const { rerender } = render(<StatusHeader status={bridged} onToggle={() => {}} />);
    expect(screen.getByText("Bridged")).toBeTruthy();
    setLocale("zh-CN");
    rerender(<StatusHeader status={{ ...bridged, uptime_ms: 1000 }} onToggle={() => {}} />);
    expect(screen.getByText("桥接中")).toBeTruthy();
  });
});


describe("the audio section", () => {
  const audio = DEFAULT_AUDIO_STATUS;

  const requiredAudioHandlers = {
    onOutputRoute: () => {},
    onHaptics: () => {},
    onMic: () => {},
    onMicrophoneSource: () => {},
  };

  it("keeps audible output, haptics and microphone controls independent", () => {
    const route = vi.fn();
    const haptics = vi.fn();
    const mic = vi.fn();
    const microphoneSource = vi.fn();
    render(
      <AudioSection
        audio={audio}
        bridged
        onOutputRoute={route}
        onHaptics={haptics}
        onMic={mic}
        onMicrophoneSource={microphoneSource}
      />,
    );
    fireEvent.change(screen.getByTestId("audio-output-route"), {
      target: { value: "headset" },
    });
    expect(route).toHaveBeenCalledWith("headset");
    fireEvent.click(screen.getByTestId("audio-haptics"));
    expect(haptics).toHaveBeenCalledWith(false);
    fireEvent.click(screen.getByTestId("audio-mic"));
    expect(mic).toHaveBeenCalledWith(true);
    fireEvent.change(screen.getByTestId("audio-microphone-source"), {
      target: { value: "builtin" },
    });
    expect(microphoneSource).toHaveBeenCalledWith("builtin");
  });

  it("shows the level meter only while the mic is on and bridged", () => {
    const live = { ...audio, mic: true };
    render(
      <AudioSection
        audio={live}
        bridged
        micLevel={0.5}
        {...requiredAudioHandlers}
      />,
    );
    expect(screen.getByTestId("mic-meter")).toBeTruthy();
    cleanup();
    render(
      <AudioSection audio={live} bridged={false} {...requiredAudioHandlers} />,
    );
    expect(screen.queryByTestId("mic-meter")).toBeNull();
  });


  it("tunes the buffer without interrupting what is being judged", () => {
    // The depth is the one audio setting with no correct value, so it is
    // tuned by ear. A slider that needed a restart to take effect would
    // interrupt the very sound being compared.
    vi.useFakeTimers();
    const buffer = vi.fn();
    render(
      <AudioSection
        audio={audio}
        bridged
        {...requiredAudioHandlers}
        onBuffer={buffer}
      />,
    );
    const slider = screen.getByTestId("audio-buffer") as HTMLInputElement;
    expect(slider.value).toBe("96");
    fireEvent.change(slider, { target: { value: "160" } });
    expect(buffer).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(150));
    expect(buffer).toHaveBeenCalledWith(160);
  });

  it("commits speaker hardware gain independently", () => {
    vi.useFakeTimers();
    const hardwareGain = vi.fn();
    render(
      <AudioSection
        audio={audio}
        bridged
        {...requiredAudioHandlers}
        onSpeakerHardwareGain={hardwareGain}
      />,
    );
    fireEvent.change(screen.getByTestId("audio-speaker-hardware-gain"), {
      target: { value: "6" },
    });
    act(() => vi.advanceTimersByTime(150));
    expect(hardwareGain).toHaveBeenCalledWith(6);
  });

  it("offers a self test that does not need a game to hear it", () => {
    const test = vi.fn();
    render(
      <AudioSection
        audio={audio}
        bridged
        {...requiredAudioHandlers}
        onSelfTest={test}
      />,
    );
    fireEvent.click(screen.getByTestId("audio-test-tone"));
    expect(test).toHaveBeenCalledWith({ tone: true, rumble: false });
    fireEvent.click(screen.getByTestId("audio-test-rumble"));
    expect(test).toHaveBeenCalledWith({ tone: false, rumble: true });
    fireEvent.click(screen.getByTestId("audio-test-both"));
    expect(test).toHaveBeenCalledWith({ tone: true, rumble: true });
  });

  it("cannot be asked to self test when nothing is bridged", () => {
    const test = vi.fn();
    render(
      <AudioSection
        audio={audio}
        bridged={false}
        {...requiredAudioHandlers}
        onSelfTest={test}
      />,
    );
    expect((screen.getByTestId("audio-test-tone") as HTMLButtonElement).disabled).toBe(
      true,
    );
  });

  it("adjusts each bridge trim independently and resets to unity", () => {
    vi.useFakeTimers();
    const trim = vi.fn();
    const reset = vi.fn();
    render(
      <AudioSection
        audio={{
          ...audio,
          trim: { ...audio.trim, speaker_left_mb: 300, haptics_right_mb: -600 },
        }}
        bridged
        {...requiredAudioHandlers}
        onTrim={trim}
        onResetTrim={reset}
      />,
    );
    fireEvent.change(screen.getByTestId("audio-trim-speaker_left_mb"), {
      target: { value: "350" },
    });
    expect(trim).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(150));
    expect(trim).toHaveBeenCalledWith("speaker_left_mb", 350);
    fireEvent.click(screen.getByTestId("audio-trim-reset"));
    expect(reset).toHaveBeenCalledTimes(1);
    expect(screen.getByText(/1\.41×/)).toBeTruthy();
  });

  it("renders in Chinese with no stray English", () => {
    setLocale("zh-CN");
    const { container } = render(
      <AudioSection
        audio={{ ...audio, mic: true }}
        bridged
        micLevel={0.2}
        {...requiredAudioHandlers}
      />,
    );
    const latinWords = (container.textContent ?? "").match(/[A-Za-z]{4,}/g) ?? [];
    expect(latinWords).toEqual([]);
    setLocale("en-US");
  });
});
