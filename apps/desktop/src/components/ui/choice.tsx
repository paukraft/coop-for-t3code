import { useId, useLayoutEffect, useRef, type KeyboardEvent, type ReactNode } from "react";
import { Icon } from "./Icon";

/**
 * Places a container's sliding thumb (`--thumb-x`, `--thumb-w`) over its `[data-active]` child,
 * again whenever it resizes. Sliding starts after the first placement, so nothing slides in on mount.
 */
function useThumb<T extends HTMLElement>(active: unknown) {
  const ref = useRef<T>(null);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const place = () => {
      const on = el.querySelector<HTMLElement>(":scope > [data-active]");
      el.toggleAttribute("data-thumb", on !== null);
      if (!on) return;
      el.style.setProperty("--thumb-x", `${on.offsetLeft}px`);
      el.style.setProperty("--thumb-w", `${on.offsetWidth}px`);
    };
    place();
    const frame = requestAnimationFrame(() => el.setAttribute("data-slide", ""));
    const observer = new ResizeObserver(place);
    observer.observe(el);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [active]);
  return ref;
}

/** Said to assistive tech after each option marked with the red diamond. */
const RUNS_CODE_SR = ", can run code on your computer";

export interface Choice<T extends string> {
  value: T;
  label: string;
  /** Can run code on this computer: a red diamond, and a red thumb once picked. */
  risky?: boolean;
}

/**
 * One-of-n as native radios (arrow keys work) under a sliding keycap thumb. `value` matching no
 * option shows no thumb. `size="lg"` is the marigold preset picker.
 */
export function Segmented<T extends string>({
  label,
  labelledBy,
  value,
  options,
  onChange,
  disabled = false,
  size = "sm",
}: {
  label?: string;
  labelledBy?: string;
  value: T | null;
  options: readonly Choice<T>[];
  onChange: (value: T) => void;
  disabled?: boolean;
  size?: "sm" | "lg";
}) {
  const name = useId();
  const ref = useThumb<HTMLDivElement>(value);
  const picked = options.find((o) => o.value === value);
  return (
    <div
      ref={ref}
      className={`seg is-${size}${picked?.risky ? " is-risky" : ""}`}
      role="radiogroup"
      aria-label={label}
      aria-labelledby={labelledBy}
      aria-disabled={disabled || undefined}
    >
      <span className="seg-thumb" aria-hidden />
      {options.map((o) => (
        <label key={o.value} className="seg-opt" data-active={o.value === value || undefined}>
          <input
            type="radio"
            className="sr-only"
            name={name}
            value={o.value}
            checked={o.value === value}
            disabled={disabled}
            onChange={() => onChange(o.value)}
          />
          <span className="seg-text">{o.label}</span>
          {o.risky ? <i className="risk-mark" aria-hidden /> : null}
          {o.risky ? <span className="sr-only">{RUNS_CODE_SR}</span> : null}
        </label>
      ))}
    </div>
  );
}

/** On/off. `risky`: on hands over code execution, so on is red rather than marigold. */
export function Switch({
  checked,
  onChange,
  label,
  labelledBy,
  describedBy,
  disabled = false,
  risky = false,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label?: string;
  labelledBy?: string;
  describedBy?: string;
  disabled?: boolean;
  risky?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      className={`switch${risky ? " is-risky" : ""}`}
      aria-checked={checked}
      aria-label={label}
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      disabled={disabled}
      onClick={() => onChange(!checked)}
    >
      <span className="switch-knob" />
    </button>
  );
}

export function Checkbox({
  checked,
  onChange,
  children,
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  children: ReactNode;
}) {
  return (
    <label className="check">
      <input type="checkbox" className="sr-only" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      <span className="check-box" aria-hidden>
        <Icon name="check" size={12} />
      </span>
      {children}
    </label>
  );
}

/** Tab strip with a sliding thumb; arrow keys move between tabs. Panels use `tabPanelProps`. */
export function Tabs<T extends string>({
  id,
  value,
  tabs,
  onChange,
}: {
  id: string;
  value: T;
  tabs: readonly { value: T; label: ReactNode; name: string }[];
  onChange: (value: T) => void;
}) {
  const ref = useThumb<HTMLDivElement>(value);
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
    if (!step) return;
    const next = tabs[(tabs.findIndex((t) => t.value === value) + step + tabs.length) % tabs.length];
    onChange(next.value);
    document.getElementById(`${id}-tab-${next.value}`)?.focus();
  };
  return (
    <div ref={ref} className="tabs" role="tablist" onKeyDown={onKeyDown}>
      <span className="seg-thumb" aria-hidden />
      {tabs.map((t) => (
        <button
          key={t.value}
          id={`${id}-tab-${t.value}`}
          type="button"
          role="tab"
          className="tab"
          aria-label={t.name}
          aria-selected={t.value === value}
          aria-controls={`${id}-panel`}
          tabIndex={t.value === value ? 0 : -1}
          data-active={t.value === value || undefined}
          onClick={() => onChange(t.value)}
        >
          {t.label}
        </button>
      ))}
    </div>
  );
}

export const tabPanelProps = (id: string, value: string) => ({
  id: `${id}-panel`,
  role: "tabpanel",
  "aria-labelledby": `${id}-tab-${value}`,
});
