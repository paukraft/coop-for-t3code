import { useEffect, useId, useLayoutEffect, useRef, type HTMLAttributes, type ReactNode } from "react";
import { Icon, type IconName } from "./Icon";

/**
 * The scrolling part of a screen. Its edges fade while there is more to scroll that way, so a
 * long sheet never looks finished when it isn't.
 */
export function Scroll({ children, className = "", ...rest }: HTMLAttributes<HTMLDivElement>) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const update = () => {
      el.toggleAttribute("data-more-above", el.scrollTop > 1);
      el.toggleAttribute("data-more-below", el.scrollTop + el.clientHeight < el.scrollHeight - 1);
    };
    update();
    el.addEventListener("scroll", update, { passive: true });
    const observer = new ResizeObserver(update);
    observer.observe(el);
    if (el.firstElementChild) observer.observe(el.firstElementChild);
    return () => {
      el.removeEventListener("scroll", update);
      observer.disconnect();
    };
  }, []);
  return (
    <div ref={ref} className="scroll" {...rest}>
      <div className={`scroll-body ${className}`}>{children}</div>
    </div>
  );
}

/** Back button and title for sub-views; the title takes focus as the view opens. Escape goes back too. */
export function SubHeader({
  title,
  meta,
  lead,
  onBack,
  children,
}: {
  title: ReactNode;
  meta?: ReactNode;
  /** Next to the title, e.g. the friend's avatar. */
  lead?: ReactNode;
  onBack: () => void;
  /** Trailing controls. */
  children?: ReactNode;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => heading.current?.focus(), []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && !e.defaultPrevented && onBack();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onBack]);

  return (
    <header className="topbar is-sub">
      <button type="button" className="btn btn-icon" onClick={onBack} aria-label="Back">
        <Icon name="back" />
      </button>
      {lead}
      <div className="topbar-id">
        <h1 ref={heading} className="topbar-title display truncate" tabIndex={-1}>
          {title}
        </h1>
        {meta ? <div className="topbar-meta">{meta}</div> : null}
      </div>
      {children}
    </header>
  );
}

export type OptionTone = "risk" | "held";

/**
 * A labelled setting: icon, label, its control, and a hint under it. A `risk` hint is red (it can
 * run code on this computer); a `held` one says approval keeps it off.
 */
export function Option({
  icon,
  label,
  hint,
  tone,
  control,
}: {
  icon?: IconName;
  label: ReactNode;
  hint?: ReactNode;
  tone?: OptionTone;
  control: (ids: { labelledBy: string; describedBy?: string }) => ReactNode;
}) {
  const id = useId();
  const hintId = hint ? `${id}-hint` : undefined;
  return (
    <div className={`opt${tone ? ` is-${tone}` : ""}`}>
      <span className="opt-label" id={`${id}-label`}>
        {icon ? <Icon name={icon} size={14} /> : null}
        <span className="truncate">{label}</span>
      </span>
      {control({ labelledBy: `${id}-label`, describedBy: hintId })}
      {hint ? (
        <p className="opt-hint" id={hintId}>
          {tone === "risk" ? <Icon name="alert" size={12} /> : tone === "held" ? <Icon name="shield" size={12} /> : null}
          <span>{hint}</span>
        </p>
      ) : null}
    </div>
  );
}

/** A note in the flow: something to know (info), or something that went wrong (problem). */
export function Notice({
  tone = "info",
  role,
  children,
  action,
}: {
  tone?: "info" | "problem";
  role?: "status" | "alert";
  children: ReactNode;
  action?: ReactNode;
}) {
  const icon: IconName = tone === "info" ? "info" : "alert";
  return (
    <div className={`notice is-${tone}`} role={role}>
      <Icon name={icon} size={14} />
      <div className="notice-body">
        <p>{children}</p>
        {action ? <div className="notice-actions">{action}</div> : null}
      </div>
    </div>
  );
}
