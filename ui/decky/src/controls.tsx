import { useEffect, useRef, useState, type ComponentType } from "react";
import {
  DropdownItem,
  Field,
  SliderField,
  ToggleField,
} from "@decky/ui";

import type {
  ActionControlProps,
  ChoiceControlProps,
  DisclosureControlProps,
  PlatformControls,
  RangeControlProps,
  ToggleControlProps,
} from "@ds5bridge/components";

// Decky resolves these controls from Steam's CommonUI bundle at runtime. Keep
// the casts in one place so the shared panel never has to know about that
// runtime-only shape (or import @decky/ui on desktop).
const DeckyField = Field as unknown as ComponentType<Record<string, unknown>>;
const DeckyToggleField = ToggleField as unknown as ComponentType<Record<string, unknown>>;
const DeckyDropdownItem = DropdownItem as unknown as ComponentType<Record<string, unknown>>;
const DeckySliderField = SliderField as unknown as ComponentType<Record<string, unknown>>;

function DeckyAction({
  children,
  onClick,
  disabled = false,
  testId,
  role,
  ariaChecked,
  ariaSelected,
  ariaLabel,
  style,
  className,
}: ActionControlProps) {
  return (
    <div
      className={className}
      data-testid={testId}
      role={role}
      aria-checked={ariaChecked}
      aria-selected={ariaSelected}
      aria-label={ariaLabel}
      style={{ opacity: disabled ? 0.45 : 1, ...style }}
    >
      <DeckyField
        label={children}
        focusable={!disabled}
        disabled={disabled}
        onActivate={disabled ? undefined : onClick}
      />
    </div>
  );
}

function DeckyToggle({
  label,
  hint,
  on,
  disabled,
  onToggle,
  testId,
}: ToggleControlProps) {
  return (
    <div data-testid={testId}>
      <DeckyToggleField
        label={label}
        description={hint}
        checked={on}
        disabled={disabled}
        onChange={onToggle}
      />
    </div>
  );
}

function DeckyChoice({
  label,
  hint,
  value,
  choices,
  choiceLabel,
  disabled,
  testId,
  onChange,
}: ChoiceControlProps) {
  const options = choices.map((choice) => ({ data: choice, label: choiceLabel(choice) }));
  return (
    <div data-testid={testId}>
      <DeckyDropdownItem
        label={label}
        description={hint}
        rgOptions={options}
        selectedOption={value}
        disabled={disabled}
        onChange={(option: { data: unknown }) => onChange(String(option.data))}
      />
    </div>
  );
}

function DeckyRange({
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
}: RangeControlProps) {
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

  return (
    <div data-testid={testId}>
      <DeckySliderField
        label={
          <span>
            {label} <span>{format(draft)}</span>
          </span>
        }
        description={hint}
        value={draft}
        min={min}
        max={max}
        step={step}
        disabled={disabled}
        showValue={false}
        onChange={(next: number) => {
          dirty.current = true;
          setDraft(next);
        }}
      />
    </div>
  );
}

function DeckyDisclosure({
  summary,
  children,
  defaultOpen = false,
  testId,
  style,
  summaryStyle,
}: DisclosureControlProps) {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div data-testid={testId} style={style}>
      <DeckyField
        label={<span style={summaryStyle}>{summary}</span>}
        focusable
        onActivate={() => setOpen((current) => !current)}
      />
      {open ? children : null}
    </div>
  );
}

export const deckyControls: PlatformControls = {
  Action: DeckyAction,
  Toggle: DeckyToggle,
  Choice: DeckyChoice,
  Range: DeckyRange,
  Disclosure: DeckyDisclosure,
};
