import { Fragment, useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { call, errorText, pasteText } from "../api";
import { CODE_LENGTH, codeIn } from "../format";
import type { ShowToast } from "../App";
import { Icon, Spinner } from "./ui/Icon";
import { Notice } from "./ui/layout";

const EMPTY: string[] = Array(CODE_LENGTH).fill("");

type Status = { kind: "idle" } | { kind: "pending" } | { kind: "error"; text: string };

/**
 * The one field for a code someone gave me, short or as a link. Each key is a field of its own, so
 * any of them can be changed by itself. The last missing one, or a paste, sends it; `AppState.joining`
 * then follows the request.
 */
export function EnterCode({ initial, onSent, toast }: { /** Sent right away. */ initial: string; onSent: (code: string) => void; toast: ShowToast }) {
  const [keys, setKeys] = useState(EMPTY);
  /** What was pasted that is no short code: a link, or something the app says is none. */
  const [link, setLink] = useState<string | null>(null);
  const [status, setStatus] = useState<Status>({ kind: "idle" });
  const inputs = useRef<(HTMLInputElement | null)[]>([]);
  // Any change leaves the last attempt behind, so the keys never lock while a code is looked up.
  const attempt = useRef(0);
  const pending = status.kind === "pending";
  const entry = link ?? (keys.every(Boolean) ? keys.join("") : null);

  const focus = (i: number) => {
    const input = inputs.current[i];
    input?.focus();
    input?.select();
  };
  const send = (code: string) => {
    const mine = ++attempt.current;
    setStatus({ kind: "pending" });
    call("enter_code", { code }).then(
      () => onSent(code),
      (e) => {
        if (mine === attempt.current) setStatus({ kind: "error", text: errorText(e) });
      },
    );
  };
  const change = (next: string[]) => {
    attempt.current++;
    setLink(null);
    setKeys(next);
    setStatus({ kind: "idle" });
  };
  /** Puts `text` in from key `at` on; a whole code or a link replaces everything. */
  const enter = (text: string, at: number) => {
    const found = codeIn(text);
    if (found.link !== undefined) {
      setLink(found.link);
      send(found.link);
      return;
    }
    const { chars } = found;
    if (!chars.length) return;
    const from = Math.min(at, CODE_LENGTH - chars.length);
    const next = keys.map((key, i) => chars[i - from] ?? key);
    change(next);
    const missing = next.indexOf("");
    const after = from + chars.length;
    focus(after < CODE_LENGTH ? after : missing < 0 ? CODE_LENGTH - 1 : missing);
    if (missing < 0) send(next.join(""));
  };

  // Entering a code is why this shows: it takes focus over the view's title.
  useEffect(() => {
    focus(0);
    if (initial) enter(initial, 0);
  }, []);
  // Back from a link to the keys.
  const shown = useRef(link);
  useEffect(() => {
    if (shown.current !== null && link === null) focus(0);
    shown.current = link;
  }, [link]);

  const onKeyDown = (e: KeyboardEvent, i: number) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const to = { ArrowLeft: i - 1, ArrowRight: i + 1, Home: 0, End: CODE_LENGTH - 1 }[e.key];
    if (to !== undefined) focus(Math.max(0, Math.min(CODE_LENGTH - 1, to)));
    else if (e.key === "Backspace" || e.key === "Delete") {
      // An empty key's backspace takes the one before it.
      const at = e.key === "Backspace" && !keys[i] ? Math.max(0, i - 1) : i;
      change(keys.map((key, j) => (j === at ? "" : key)));
      focus(at);
    }
    // Here rather than in `onChange`, which typing what is there already doesn't fire.
    else if (e.key.length === 1) enter(e.key, i);
    else return;
    e.preventDefault();
  };
  const paste = () =>
    pasteText().then(
      (text) => enter(text, 0),
      (e) => toast(`Couldn't paste: ${errorText(e)}`),
    );
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (entry) send(entry);
  };

  return (
    <form className="card accept" aria-label="Enter a code" aria-busy={pending} onSubmit={submit}>
      <p className="lede">Type or paste the code you got. Links work too.</p>
      {link !== null ? (
        <div className="code-link">
          <Icon name="link" size={14} />
          <span className="truncate mono">{link}</span>
          <span className="spacer" />
          <button type="button" className="btn btn-icon is-sm" aria-label="Clear" onClick={() => change(EMPTY)}>
            <Icon name="close" size={12} />
          </button>
        </div>
      ) : (
        <div className="code is-slots" role="group" aria-label="Code">
          {keys.map((key, i) => (
            <Fragment key={i}>
              {i === CODE_LENGTH / 2 ? <i /> : null}
              <input
                ref={(input) => void (inputs.current[i] = input)}
                className="code-input"
                value={key}
                aria-label={`Character ${i + 1} of ${CODE_LENGTH}`}
                aria-invalid={status.kind === "error"}
                autoComplete="off"
                autoCapitalize="characters"
                spellCheck={false}
                onFocus={(e) => e.target.select()}
                onClick={(e) => e.currentTarget.select()}
                onKeyDown={(e) => onKeyDown(e, i)}
                onChange={(e) => enter(e.target.value, i)}
                onPaste={(e) => {
                  e.preventDefault();
                  enter(e.clipboardData.getData("text"), i);
                }}
              />
            </Fragment>
          ))}
        </div>
      )}
      {pending ? (
        <p className="hint code-hint" role="status">
          <Spinner /> {link === null ? "Looking for it. Their app needs to be open." : "Connecting…"}
        </p>
      ) : (
        <div className="enter-actions">
          <button type="button" className="btn btn-flat" onClick={paste}>
            <Icon name="paste" size={14} /> Paste
          </button>
          {status.kind === "error" && entry ? (
            <button type="submit" className="btn btn-signal">
              Try again
            </button>
          ) : null}
        </div>
      )}
      {status.kind === "error" ? (
        <Notice tone="problem" role="alert">
          {status.text}
        </Notice>
      ) : null}
    </form>
  );
}
