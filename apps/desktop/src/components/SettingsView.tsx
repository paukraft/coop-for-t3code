import { useEffect, useId, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { call, errorText } from "../api";
import type { LocalT3, Settings } from "../types";
import type { ShowToast } from "../App";
import { Avatar } from "./ui/Avatar";
import { Switch } from "./ui/choice";
import { Icon } from "./ui/Icon";
import { Option, Scroll, SubHeader } from "./ui/layout";
import { T3Action, T3Status } from "./StatusFooter";

interface Props {
  id: string;
  displayName: string;
  t3: LocalT3;
  settings: Settings;
  toast: ShowToast;
  onBack: () => void;
}

export function SettingsView({ id, displayName, t3, settings, toast, onBack }: Props) {
  const fail = (e: unknown) => toast(errorText(e));
  return (
    <>
      <SubHeader title="Settings" onBack={onBack} />
      <Scroll className="stack">
        <section className="card you-card" aria-label="You">
          <Avatar seed={id} size="lg" ring />
          <TextSetting
            label="Your name"
            hint="What friends see."
            value={displayName}
            onCommit={(name) => call("set_display_name", { name })}
          />
        </section>

        <section className="card" aria-labelledby="t3-head">
          <h2 id="t3-head" className="card-title display">
            T3 Code
          </h2>
          <div className="t3-row">
            <T3Status t3={t3} />
            <span className="spacer" />
            <T3Action t3={t3} onError={toast} />
          </div>
        </section>

        <section className="card" aria-labelledby="app-head">
          <h2 id="app-head" className="card-title display">
            This app
          </h2>
          {settings.startAtLogin === null ? null : (
            <Option
              icon="power"
              label="Start at login"
              control={(ids) => (
                <Switch
                  {...ids}
                  checked={settings.startAtLogin === true}
                  onChange={(on) => void call("set_start_at_login", { on }).catch(fail)}
                />
              )}
            />
          )}
          <Option
            icon="bell"
            label="Dev server notifications"
            hint="When a friend starts sharing a dev server with you."
            control={(ids) => (
              <Switch {...ids} checked={settings.notifyDevServers} onChange={(on) => void call("set_notify_dev_servers", { on }).catch(fail)} />
            )}
          />
        </section>

        <section className="card">
          <TextSetting
            label="Custom relay"
            hint="Leave empty for the default public relays. Relays only help connect; they can't read anything."
            placeholder="https://relay.example.com"
            mono
            value={settings.relayUrl ?? ""}
            onCommit={(url) => call("set_relay_url", { url: url || null })}
          />
        </section>

        <button type="button" className="btn btn-key quit" onClick={() => call("quit_app", undefined).catch((e) => toast(errorText(e)))}>
          <Icon name="power" size={14} /> Quit Co-op
        </button>
      </Scroll>
    </>
  );
}

/**
 * A text setting saved on Enter or when it loses focus; a refused value shows why under it.
 * Escape undoes an unsaved edit (a second one leaves the view). The stored value may come back
 * normalised; the field then shows it.
 */
function TextSetting({
  label,
  hint,
  placeholder,
  mono,
  value,
  onCommit,
}: {
  label: string;
  hint: string;
  placeholder?: string;
  mono?: boolean;
  value: string;
  onCommit: (value: string) => Promise<void>;
}) {
  const id = useId();
  const [draft, setDraft] = useState(value);
  const [error, setError] = useState<string | null>(null);
  // Last sent, so a value the backend normalises isn't sent again on every blur.
  const sent = useRef(value);

  useEffect(() => {
    setDraft(value);
    sent.current = value;
  }, [value]);

  const commit = (e?: FormEvent) => {
    e?.preventDefault();
    const next = draft.trim();
    if (next === value || next === sent.current) return;
    sent.current = next;
    onCommit(next).then(
      () => setError(null),
      (err) => {
        sent.current = value;
        setError(errorText(err));
      },
    );
  };

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== "Escape" || draft === value) return;
    e.preventDefault();
    setDraft(value);
    setError(null);
  };

  return (
    <form className="field" onSubmit={commit}>
      <label className="field-label" htmlFor={id}>
        {label}
      </label>
      <input
        id={id}
        className={`input${mono ? " mono" : ""}`}
        value={draft}
        placeholder={placeholder}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => commit()}
        onKeyDown={onKeyDown}
        aria-invalid={error !== null}
        aria-describedby={`${id}-hint`}
        autoComplete="off"
        spellCheck={false}
      />
      <span id={`${id}-hint`} className={`field-hint${error ? " is-problem" : ""}`} role={error ? "alert" : undefined}>
        {error ? <Icon name="alert" size={12} /> : null}
        {error ?? hint}
      </span>
    </form>
  );
}
