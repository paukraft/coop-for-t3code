import { useEffect, useId, useRef, useState } from "react";
import { portDetail, portTitle, urlParts } from "../format";
import type { Friend, TunnelPort } from "../types";
import type { FriendActions } from "../App";
import { Icon } from "./ui/Icon";

/**
 * A friend's dev servers, one calm row each in a tonal tray: name and port, its state in a few
 * words, and Open. Addresses, copying, closing and always opening fold away under the row.
 */
export function PortList({ friend, actions }: { friend: Friend; actions: FriendActions }) {
  return (
    <ul className="ports" aria-label={`${friend.name}'s dev servers`}>
      {friend.sharedPorts.map((p) => (
        <PortRow key={p.remotePort} friend={friend} port={p} actions={actions} />
      ))}
    </ul>
  );
}

/** Where it stands, in a line: open (and on which port here, if not its own), not answering, or what runs there. */
function stateLine(p: TunnelPort): { text: string; tone: "open" | "problem" | null } | null {
  if (p.urls.length === 0) {
    const detail = portDetail(p);
    return detail ? { text: detail, tone: null } : null;
  }
  if (p.error !== null) return { text: `No answer: ${p.error}`, tone: "problem" };
  return p.localPort !== null && p.localPort !== p.remotePort
    ? { text: `Open here on :${p.localPort} (:${p.remotePort} was taken)`, tone: "open" }
    : { text: "Open here", tone: "open" };
}

function PortRow({ friend: f, port: p, actions }: { friend: Friend; port: TunnelPort; actions: FriendActions }) {
  const [more, setMore] = useState(false);
  const toggle = useRef<HTMLButtonElement>(null);
  const id = useId();
  const title = portTitle(p);
  /** For screen readers: two servers of one project differ by port only. */
  const name = `${title} :${p.remotePort}`;
  const open = p.urls.length > 0;
  const line = stateLine(p);
  /** Closed with opening automatically on: nothing to fold away. */
  const hasMore = open || !f.autoOpenPorts;

  // Escape folds it away instead of leaving the view: capture phase, ahead of SubHeader's handler.
  useEffect(() => {
    if (!more) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      setMore(false);
      toggle.current?.focus();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [more]);

  return (
    <li className={`port${open ? " is-open" : ""}${more ? " is-expanded" : ""}`}>
      <div className="port-row">
        <span className="port-id">
          <span className="port-title">
            <b className="truncate">{title}</b>
            <span className="mono">:{p.remotePort}</span>
          </span>
          {line ? <span className={`port-state truncate${line.tone ? ` is-${line.tone}` : ""}`}>{line.text}</span> : null}
        </span>
        <button
          type="button"
          className="btn btn-key btn-xs"
          onClick={() => actions.openPort(f, p)}
          aria-label={`Open ${name} in your browser`}
        >
          Open <Icon name="external" size={12} />
        </button>
        {hasMore ? (
          <button
            ref={toggle}
            type="button"
            className="btn btn-icon is-sm port-more-toggle"
            aria-label={`More for ${name}`}
            aria-expanded={more}
            aria-controls={id}
            onClick={() => setMore(!more)}
          >
            <Icon name="down" size={12} />
          </button>
        ) : null}
      </div>
      {more ? (
        <div id={id} className="port-more">
          {p.urls.map((url) => (
            <PortUrl key={url} friend={f} port={p} title={name} url={url} actions={actions} />
          ))}
          <div className="port-more-actions">
            {f.autoOpenPorts ? null : (
              <button
                type="button"
                className="btn btn-ghost btn-xs"
                onClick={() => {
                  setMore(false);
                  actions.alwaysOpenPorts(f, p);
                }}
                title={`Opens this and every server ${f.name} shares, as it starts.`}
              >
                Always open {f.name}'s servers
              </button>
            )}
            <span className="spacer" />
            {open ? (
              <button
                type="button"
                className="btn btn-ghost btn-xs"
                onClick={() => actions.closePort(f, p)}
                aria-label={`Close ${name}`}
              >
                Close
              </button>
            ) : null}
          </div>
        </div>
      ) : null}
    </li>
  );
}

/** One address the open port answers on: open it in the browser, or copy it. */
function PortUrl({
  friend: f,
  port: p,
  title,
  url,
  actions,
}: {
  friend: Friend;
  port: TunnelPort;
  title: string;
  url: string;
  actions: FriendActions;
}) {
  const { start, end } = urlParts(url);
  const text = start + end;
  return (
    <div className="url">
      <button
        type="button"
        className="url-open mono"
        onClick={() => actions.openPort(f, p, url)}
        aria-label={`Open ${title} at ${text} in your browser`}
        title={text}
      >
        {start ? <span className="url-start">{start}</span> : null}
        <span className={start ? "url-end" : "url-start"}>{end}</span>
      </button>
      <button
        type="button"
        className="btn btn-icon is-sm"
        onClick={() => actions.copyPortUrl(url)}
        aria-label={`Copy ${text}`}
        title="Copy address"
      >
        <Icon name="copy" size={14} />
      </button>
    </div>
  );
}
