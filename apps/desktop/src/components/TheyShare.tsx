import { useState, type FormEvent } from "react";
import { call, errorText } from "../api";
import type { Friend, SessionInfo } from "../types";
import type { FriendActions, ShowToast } from "../App";
import { Switch } from "./ui/choice";
import { Icon, Spinner } from "./ui/Icon";
import { Option } from "./ui/layout";
import { LinkLine } from "./ui/LinkLine";
import { OpenInT3 } from "./OpenInT3";
import { PortList } from "./PortList";

/**
 * "<friend> shares with you": whether it shows in my T3 Code, opening it there if it waits on that,
 * their projects and sessions (with asking to join), their dev servers, and the connection.
 */
export function TheyShare({ friend: f, actions, toast }: { friend: Friend; actions: FriendActions; toast: ShowToast }) {
  const online = f.link.status === "online";
  /** Why there is nothing to list, if that is why: offline, or hidden. */
  const away = !online ? `Shows up while ${f.name} is online.` : f.showInT3 ? null : "Hidden from your T3 Code.";
  const projects = away ? [] : f.sharedProjects;
  const sessions = online ? f.theirSessions : [];
  return (
    <>
      <section className="card toggle-card">
        <Option
          label={`Show ${f.name} in my T3 Code`}
          hint={f.showInT3 ? undefined : "Their projects and chats stay out of it until you turn this on."}
          control={(ids) => <Switch {...ids} checked={f.showInT3} onChange={(on) => actions.setShowInT3(f, on)} />}
        />
      </section>

      <OpenInT3 friend={f} actions={actions} />

      <section className="card" aria-labelledby="their-shares">
        <h2 id="their-shares" className="card-title display">
          Shared with you
        </h2>
        {projects.length || sessions.length ? (
          <ul className="their-shares">
            {projects.map((title, i) => (
              <li key={i}>
                <Icon name="folder" size={14} />
                <span className="truncate">{title}</span>
              </li>
            ))}
            {sessions.map((s) => (
              <li key={s.id}>
                <Icon name="chat" size={14} />
                <span className="truncate">{s.name}</span>
                <span className="spacer" />
                {s.live ? (
                  <span className="their-live">{f.showInT3 ? "Live session" : "Live, hidden"}</span>
                ) : (
                  <Ask friend={f} session={s} label="Ask again" toast={toast} />
                )}
              </li>
            ))}
          </ul>
        ) : (
          <p className="hint">{away ?? "Nothing yet."}</p>
        )}
        {online ? <Ask friend={f} label="Ask to join" toast={toast} /> : null}
      </section>

      <section className="card" aria-labelledby="their-ports">
        <h2 id="their-ports" className="card-title display">
          Dev servers
        </h2>
        {!away && f.sharedPorts.length > 0 ? (
          <PortList friend={f} actions={actions} />
        ) : (
          <p className="hint">{away ?? `${f.name}'s dev servers show up here, to open in your browser.`}</p>
        )}
        <Option
          label="Open automatically"
          hint={f.autoOpenPorts ? "Each one answers here as soon as it's shared." : undefined}
          control={(ids) => <Switch {...ids} checked={f.autoOpenPorts} onChange={(on) => actions.setAutoOpen(f, on)} />}
        />
      </section>

      <section className="card connection" aria-label="Connection">
        <LinkLine link={f.link} />
        <p className="hint">{connectionDetail(f)}</p>
        {f.inT3Code ? (
          <>
            {/* Removed there since? T3 Code doesn't say, so adding again is always on offer. */}
            <div className="connection-row">
              <p className="hint">In your T3 Code.</p>
              <button
                type="button"
                className="btn btn-ghost btn-xs"
                onClick={() => actions.pair(f)}
                disabled={!online}
                title={online ? `Removed ${f.name} in T3 Code? Add them again.` : `Available when ${f.name} is online.`}
              >
                Add again
              </button>
            </div>
            <AgentLink friend={f} actions={actions} />
          </>
        ) : null}
      </section>
    </>
  );
}

/** Whether my agents can work in what they share: one line, with what to do about it if anything. */
function AgentLink({ friend: f, actions }: { friend: Friend; actions: FriendActions }) {
  const link = f.agentLink;
  /** The line, with a button to link again at its end. */
  const relink = (text: string, label: string) => (
    <div className="agent-link">
      <p className="hint">{text}</p>
      <button type="button" className="btn btn-ghost btn-xs" onClick={() => actions.relinkAgents(f)}>
        {label}
      </button>
    </div>
  );
  switch (link.state) {
    // Not yet in T3 Code or online, or about to link: nothing to say.
    case "notLinked":
      return null;
    case "linked":
      return <p className="hint">Your agents in T3 Code can work in what {f.name} shares too.</p>;
    case "needsLinkedEnvironments":
      return (
        <p className="hint">
          For your agents to work here too, turn on Linked environments in T3 Code under Settings → Labs. It links on its own
          then.
        </p>
      );
    case "unsupported":
      return <p className="hint">{f.name}'s Co-op needs an update before your agents can work here.</p>;
    case "failed":
      return relink(`Couldn't link your agents: ${link.reason}`, "Try again");
    case "removedByUser":
      return relink(`Your agents in T3 Code aren't linked to ${f.name}.`, "Link agents");
  }
}

function connectionDetail({ name, link }: Friend): string {
  if (link.status !== "online") return `Reconnects on its own when ${name} is back.`;
  if (!link.path) return "Finding the best route…";
  return link.path.kind === "direct" ? "Peer-to-peer, end-to-end encrypted." : "Through a relay that can't read your traffic.";
}

/**
 * Asking them for access: a button that opens a one-line note, then sends. Naming `session`
 * (theirs, ended) asks to start it again. Showing them in my T3 Code comes back on with it.
 */
function Ask({ friend, session, label, toast }: { friend: Friend; session?: SessionInfo; label: string; toast: ShowToast }) {
  const [open, setOpen] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  if (!open) {
    return (
      <button type="button" className="btn btn-key btn-xs ask-open" onClick={() => setOpen(true)}>
        {label}
      </button>
    );
  }
  const send = (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    call("knock", { friendId: friend.id, sessionId: session?.id, text: text.trim() })
      .then(
        () => {
          toast(`Asked ${friend.name}`, "info");
          setOpen(false);
          setText("");
        },
        (err) => toast(errorText(err)),
      )
      .finally(() => setBusy(false));
  };
  return (
    <form className="ask field-row" onSubmit={send}>
      <input
        className="input"
        autoFocus
        aria-label={`Note to ${friend.name}`}
        placeholder="Add a note (optional)"
        maxLength={200}
        value={text}
        disabled={busy}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== "Escape") return;
          // ahead of SubHeader's Escape, which would leave the friend
          e.preventDefault();
          setOpen(false);
        }}
      />
      <button type="submit" className="btn btn-signal btn-sm" disabled={busy} aria-busy={busy}>
        {busy ? <Spinner /> : null} Ask
      </button>
    </form>
  );
}
