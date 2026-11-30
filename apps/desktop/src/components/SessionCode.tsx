import { useEffect, useState } from "react";
import { call, copyText, errorText } from "../api";
import type { Session, ShortCodeStatus } from "../types";
import type { ShowToast } from "../App";
import { Icon } from "./ui/Icon";
import { Notice } from "./ui/layout";
import { Keycaps, StatusIcon, statusText, usable } from "./ShortCode";

/** A session's code that stays unfindable until it is replaced: "New code" is the way out. */
const STUCK: Partial<Record<ShortCodeStatus, string>> = {
  collision: "Something else answers to this code. Get a new one; the link still works.",
  failed: "This code couldn't be set up. Get a new one, or send the link.",
};

/**
 * A session's code, the way in for anyone it is handed to: large, with Copy code and Copy link (the
 * keys copy too), and whether it can be found now. "New code" waits behind a confirmation.
 */
export function SessionCode({ session: s, toast }: { session: Session; toast: ShowToast }) {
  const [copied, setCopied] = useState<"code" | "link" | null>(null);
  const [renewing, setRenewing] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(null), 2000);
    return () => clearTimeout(t);
  }, [copied]);

  const status = s.codeStatus;
  const findable = status !== null && usable(status);
  const copy = (what: "code" | "link", text: string) =>
    copyText(text).then(
      () => setCopied(what),
      (e) => toast(`Couldn't copy: ${errorText(e)}`),
    );
  const renew = () => {
    setRenewing(false);
    call("new_session_code", { sessionId: s.id }).catch((e) => toast(errorText(e)));
  };

  return (
    <section className="card session-code" aria-label="Session code">
      <div className="session-code-head">
        <h2 className="card-title">Session code</h2>
        <button type="button" className="btn btn-ghost btn-xs" aria-expanded={renewing} onClick={() => setRenewing(!renewing)}>
          New code
        </button>
      </div>
      <button
        type="button"
        className={`code${findable ? "" : status === null ? " is-off" : " is-dead"}`}
        onClick={() => copy("code", s.code)}
        aria-label={`Session code ${s.code}. Copy`}
        title="Copy"
      >
        <Keycaps code={s.code} />
      </button>
      <p className={`code-status${status === null || findable ? "" : " is-problem"}`} role="status">
        {status === null ? (
          <span>Works while the session runs.</span>
        ) : (
          <>
            <StatusIcon status={status} ready={<Icon name="check" size={14} />} />
            <span>{STUCK[status] ?? statusText(status, "Anyone with it can ask to join. You decide.")}</span>
          </>
        )}
      </p>
      <div className="code-copy">
        <button type="button" className="btn btn-signal btn-sm" onClick={() => copy("code", s.code)}>
          <Icon name={copied === "code" ? "check" : "copy"} size={14} />
          {copied === "code" ? "Copied" : "Copy code"}
        </button>
        <button type="button" className="btn btn-flat btn-sm" onClick={() => copy("link", s.link)}>
          <Icon name={copied === "link" ? "check" : "link"} size={14} />
          {copied === "link" ? "Copied" : "Copy link"}
        </button>
      </div>
      {renewing ? (
        <Notice
          role="alert"
          action={
            <div className="actions">
              <button type="button" className="btn btn-ghost btn-xs" onClick={() => setRenewing(false)} autoFocus>
                Cancel
              </button>
              <button type="button" className="btn btn-key btn-xs" onClick={renew}>
                New code
              </button>
            </div>
          }
        >
          The code and link you sent stop working, and anyone asking with them is turned away.
        </Notice>
      ) : null}
    </section>
  );
}
