import {
  ConfirmModal,
  DropdownItem,
  Field,
  PanelSection,
  PanelSectionRow,
  SliderField,
  showModal,
} from "@decky/ui";
import {
  Children,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { FaArrowLeft, FaChevronRight } from "react-icons/fa";

import { t } from "@ds5bridge/core";

export function PageSection({
  title,
  children,
}: {
  title?: string;
  children: ReactNode;
}) {
  return (
    <PanelSection {...(title === undefined ? {} : { title })}>
      {Children.map(children, (child) => (
        <PanelSectionRow>{child}</PanelSectionRow>
      ))}
    </PanelSection>
  );
}

export function ActionItem({
  label,
  description,
  icon,
  trailing,
  onClick,
  disabled = false,
  destructive = false,
  testId,
  className = "",
}: {
  label: ReactNode;
  description?: ReactNode;
  icon?: ReactNode;
  trailing?: ReactNode;
  onClick: () => void;
  disabled?: boolean;
  destructive?: boolean;
  testId?: string;
  className?: string;
}) {
  return (
    <div
      className={`ds5b-action-item ${className}`.trim()}
      data-testid={testId}
      style={{ opacity: disabled ? 0.45 : 1 }}
    >
      <Field
        className="ds5b-action-field"
        label={<span style={destructive ? { color: "#ff9aa2" } : undefined}>{label}</span>}
        description={description}
        icon={icon}
        focusable={!disabled}
        disabled={disabled}
        {...(disabled ? {} : { onActivate: onClick })}
        inlineWrap="shift-children-below"
        childrenContainerWidth="min"
      >
        {trailing ? <span className="ds5b-action-trailing">{trailing}</span> : null}
      </Field>
    </div>
  );
}

export function NavigationItem({
  label,
  description,
  icon,
  onClick,
  testId,
}: {
  label: string;
  description: string;
  icon?: ReactNode;
  onClick: () => void;
  testId: string;
}) {
  return (
    <ActionItem
      label={label}
      description={description}
      icon={icon}
      trailing={<FaChevronRight aria-hidden="true" />}
      onClick={onClick}
      testId={testId}
    />
  );
}

export function PageBack({ onBack }: { onBack: () => void }) {
  return (
    <ActionItem
      className="ds5b-page-back"
      label={t("decky.back")}
      icon={<FaArrowLeft aria-hidden="true" />}
      onClick={onBack}
      testId="page-back"
    />
  );
}

export function Notice({
  children,
  tone = "warn",
  testId,
}: {
  children: ReactNode;
  tone?: "warn" | "bad" | "good";
  testId?: string;
}) {
  return (
    <div className={`ds5b-note ds5b-note--${tone}`} {...(testId ? { "data-testid": testId } : {})}>
      {children}
    </div>
  );
}

export function Rows({
  rows,
}: {
  rows: Array<[ReactNode, ReactNode]>;
}) {
  return (
    <div className="ds5b-rows">
      {rows.map(([label, value], index) => (
        <div className="ds5b-row" key={index}>
          <span className="ds5b-row-label">{label}</span>
          <span className="ds5b-row-value">{value}</span>
        </div>
      ))}
    </div>
  );
}

export function Choice<T extends string>({
  label,
  description,
  value,
  choices,
  choiceLabel,
  onChange,
  disabled = false,
  testId,
}: {
  label: string;
  description?: string;
  value: T;
  choices: readonly T[];
  choiceLabel: (choice: T) => string;
  onChange: (choice: T) => void;
  disabled?: boolean;
  testId: string;
}) {
  return (
    <div data-testid={testId}>
      <DropdownItem
        label={label}
        description={description}
        rgOptions={choices.map((choice) => ({ data: choice, label: choiceLabel(choice) }))}
        selectedOption={value}
        disabled={disabled}
        onChange={(option) => onChange(option.data as T)}
      />
    </div>
  );
}

export function Slider({
  label,
  description,
  value,
  min,
  max,
  step,
  format,
  onCommit,
  disabled = false,
  resetValue,
  testId,
}: {
  label: string;
  description?: string;
  value: number;
  min: number;
  max: number;
  step: number;
  format: (value: number) => string;
  onCommit: (value: number) => void;
  disabled?: boolean;
  resetValue?: number;
  testId: string;
}) {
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
      <SliderField
        label={`${label}  ${format(draft)}`}
        description={description}
        value={draft}
        min={min}
        max={max}
        step={step}
        minimumDpadGranularity={step}
        {...(resetValue === undefined ? {} : { resetValue })}
        validValues="steps"
        showValue={false}
        disabled={disabled}
        onChange={(next) => {
          dirty.current = true;
          setDraft(next);
        }}
      />
    </div>
  );
}

export function confirmAction({
  title,
  description,
  confirmLabel,
  destructive = false,
  onConfirm,
}: {
  title: string;
  description: ReactNode;
  confirmLabel: string;
  destructive?: boolean;
  onConfirm: () => void;
}) {
  let handle: ReturnType<typeof showModal> | undefined;
  const close = () => handle?.Close();
  handle = showModal(
    <ConfirmModal
      strTitle={title}
      strDescription={description}
      strOKButtonText={confirmLabel}
      strCancelButtonText={t("defaults.cancelAction")}
      bDestructiveWarning={destructive}
      onOK={() => {
        onConfirm();
        close();
      }}
      onCancel={close}
    />,
    undefined,
    { strTitle: title, bNeverPopOut: true },
  );
}
