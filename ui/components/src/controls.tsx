import {
  createContext,
  useContext,
  type ComponentType,
  type CSSProperties,
  type ReactNode,
} from "react";

import type { Tokens } from "./tokens.js";

/**
 * The shared panel keeps its state and layout independent of a shell, but the
 * Steam gamepad focus tree is not ordinary browser focus. A shell can provide
 * these small renderers without making the desktop window depend on Decky's
 * runtime-only components.
 */
export interface ActionControlProps {
  children: ReactNode;
  onClick: () => void;
  disabled?: boolean | undefined;
  testId?: string | undefined;
  role?: string | undefined;
  ariaChecked?: boolean | undefined;
  ariaSelected?: boolean | undefined;
  ariaLabel?: string | undefined;
  style?: CSSProperties | undefined;
  className?: string | undefined;
}

export interface ToggleControlProps {
  label: string;
  hint?: string | undefined;
  on: boolean;
  disabled: boolean;
  onToggle: (on: boolean) => void;
  testId?: string | undefined;
  tokens: Tokens;
}

export interface ChoiceControlProps {
  label: string;
  hint: string;
  value: string;
  choices: readonly string[];
  choiceLabel: (choice: string) => string;
  disabled: boolean;
  testId: string;
  onChange: (choice: string) => void;
  tokens: Tokens;
}

export interface RangeControlProps {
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
}

export interface DisclosureControlProps {
  summary: ReactNode;
  children: ReactNode;
  defaultOpen?: boolean | undefined;
  testId?: string | undefined;
  style?: CSSProperties | undefined;
  summaryStyle?: CSSProperties | undefined;
  tokens: Tokens;
}

export interface PlatformControls {
  Action: ComponentType<ActionControlProps>;
  Toggle: ComponentType<ToggleControlProps>;
  Choice: ComponentType<ChoiceControlProps>;
  Range: ComponentType<RangeControlProps>;
  Disclosure: ComponentType<DisclosureControlProps>;
}

const ControlsContext = createContext<PlatformControls | null>(null);

export function ControlsProvider({
  controls,
  children,
}: {
  controls: PlatformControls;
  children: ReactNode;
}) {
  return <ControlsContext.Provider value={controls}>{children}</ControlsContext.Provider>;
}

export function useControls(): PlatformControls | null {
  return useContext(ControlsContext);
}

/** A normal button in the desktop shell, or the shell's focusable action item. */
export function ActionButton(props: ActionControlProps) {
  const controls = useControls();
  if (controls) {
    const Component = controls.Action;
    return <Component {...props} />;
  }
  const {
    children,
    onClick,
    disabled,
    testId,
    role,
    ariaChecked,
    ariaSelected,
    ariaLabel,
    style,
    className,
  } = props;
  return (
    <button
      type="button"
      className={className}
      data-testid={testId}
      disabled={disabled}
      role={role}
      aria-checked={ariaChecked}
      aria-selected={ariaSelected}
      aria-label={ariaLabel}
      onClick={onClick}
      style={style}
    >
      {children}
    </button>
  );
}

/** A page-independent disclosure; Decky renders its heading as a focusable item. */
export function Disclosure({
  summary,
  children,
  defaultOpen = false,
  testId,
  style,
  summaryStyle,
  tokens,
}: DisclosureControlProps) {
  const controls = useControls();
  if (controls) {
    const Component = controls.Disclosure;
    return (
      <Component
        summary={summary}
        defaultOpen={defaultOpen}
        testId={testId}
        style={style}
        summaryStyle={summaryStyle}
        tokens={tokens}
      >
        {children}
      </Component>
    );
  }
  return (
    <details open={defaultOpen} data-testid={testId} style={style}>
      <summary style={{ cursor: "pointer", ...summaryStyle }}>{summary}</summary>
      {children}
    </details>
  );
}
