import { useState } from "react";
import { call, errorText } from "../api";
import { BUNDLE_LABELS, elapsed, listing, plural, presenceOf } from "../format";
import type { Friend, LocalProject, Session, SessionInfo } from "../types";
import type { SessionActions, ShowToast } from "../App";
import { Avatar, type AvatarSize } from "./ui/Avatar";
import { useNow } from "./ui/useNow";
import { levelOf, shareRunsCode } from "./sharing/share";

export type Running = Session & { liveSince: number };

interface SessionProps {
  friends: Friend[];
  /** This computer's projects, for their titles; null while unknown. */
  projects: LocalProject[] | null;
  actions: SessionActions;
}

/** Faces overlapping, the first ones of `ids`; the rest as "+n". */
export function Faces({ ids, friends, size }: { ids: string[]; friends: Friend[]; size: AvatarSize }) {
  const shown = ids.slice(0, 4);
  return (
    <span className={`faces is-${size}`} aria-hidden>
      {shown.map((id) => {
        const f = friends.find((x) => x.id === id);
        return <Avatar key={id} seed={id} size={size} presence={f ? presenceOf(f.link) : "gone"} />;
      })}
      {ids.length > shown.length ? <span className="faces-more num">+{ids.length - shown.length}</span> : null}
    </span>
  );
}

/** The friends in a session, in its order. */
const membersOf = (s: Session, friends: Friend[]) => s.friends.flatMap((id) => friends.find((f) => f.id === id) ?? []);

/** An ended session's people: who was in, and who is invited for its next run. */
const pastPeople = (s: Session, friends: Friend[]) => [...s.friends, ...s.invited].flatMap((id) => friends.find((f) => f.id === id) ?? []);

/** The session's name, as a button that opens it; the card or row around it is its hit area. */
function OpenName({ session: s, className, actions }: { session: Session; className: string; actions: SessionActions }) {
  return (
    <button type="button" className="card-open" onClick={() => actions.show(s.id)}>
      <span className={`${className} truncate`}>{s.name}</span>
    </button>
  );
}

/** What it shares, in a line: "pixel-kart, portfolio +2", "All projects", or just ports ":8080". */
function sharedText(s: Session, projects: LocalProject[] | null): string {
  if (s.share.allProjects) return "All projects";
  const ids = Object.keys(s.share.projects);
  if (!ids.length) return s.share.extraPorts.map((p) => `:${p}`).join(", ") || "Nothing picked yet";
  if (!projects) return plural(ids.length, "project");
  const titles = ids.flatMap((id) => projects.find((p) => p.id === id)?.title ?? []);
  if (titles.length === 0) return "Nothing picked yet";
  return titles.slice(0, 2).join(", ") + (titles.length > 2 ? ` +${titles.length - 2}` : "");
}

/** "42" + ":13", "1:08" + ":40": how long it has run, ticking. */
function Clock({ since }: { since: number }) {
  const secs = Math.max(0, Math.floor((useNow(1000) - since) / 1000));
  const pad = (n: number) => String(n).padStart(2, "0");
  const mins = Math.floor((secs % 3600) / 60);
  return (
    <span className="session-clock mono num">
      {secs >= 3600 ? `${Math.floor(secs / 3600)}:${pad(mins)}` : mins}
      <span className="session-secs">:{pad(secs % 60)}</span>
    </span>
  );
}

const startedAt = (since: number) => new Date(since).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });

/** Who is in a session: their faces and names; `presence` also says when its one friend is offline. */
function Who({ members, friends, presence = false }: { members: Friend[]; friends: Friend[]; presence?: boolean }) {
  if (members.length === 0) return <span className="session-who is-nobody">Nobody yet</span>;
  const one = members.length === 1 ? members[0] : null;
  return (
    <span className="session-who">
      {one ? <Avatar seed={one.id} size="xs" presence={presenceOf(one.link)} /> : <Faces ids={members.map((f) => f.id)} friends={friends} size="xs" />}
      <span className="truncate">{listing(members.map((f) => f.name))}</span>
      {presence && one?.link.status === "offline" ? <span className="session-off">Offline</span> : null}
    </span>
  );
}

/**
 * A running session: its clock in a tray, then its name, who is in it and what they get. Stop on
 * the right; the rest opens the session.
 */
export function RunningCard({ session: s, friends, projects, actions }: SessionProps & { session: Running }) {
  const level = levelOf(s.share);
  return (
    <li className="session-card">
      <div className="session-time">
        <Clock since={s.liveSince} />
        <span className="session-since num">since {startedAt(s.liveSince)}</span>
      </div>
      <div className="session-body">
        <OpenName session={s} className="session-name display" actions={actions} />
        <Who members={membersOf(s, friends)} friends={friends} presence />
        <span className="session-what truncate">
          {sharedText(s, projects)} ·{" "}
          <span className="level">
            {level ? BUNDLE_LABELS[level] : "Custom"}
            {shareRunsCode(s.share) ? <i className="risk-mark" aria-label=", can run code on your computer" /> : null}
          </span>
        </span>
      </div>
      <button type="button" className="btn btn-flat btn-sm" onClick={() => actions.stop(s)} aria-label={`Stop ${s.name}`}>
        Stop
      </button>
    </li>
  );
}

/** "● Live · 42 min": a session is running, and for how long. */
export function LiveSign({ since, now }: { since: number; now: number }) {
  return (
    <span className="live-status num">
      <span className="live-sign">
        <i className="live-dot" aria-hidden />
        Live
      </span>{" "}
      · {elapsed(since, now)}
    </span>
  );
}

/**
 * A live session a friend hosts and I am in, as a running one of mine looks: its clock (just "Live"
 * from a host too old to say since when), who hosts it, what they share. Leave on the right, asked
 * once in place; the rest opens it.
 */
export function JoinedCard({ session: s, host, onOpen, toast }: { session: SessionInfo; host: Friend; onOpen: () => void; toast: ShowToast }) {
  const [leaving, setLeaving] = useState(false);
  const leave = () =>
    void call("leave_session", { friendId: host.id, sessionId: s.id }).catch((e) => {
      toast(errorText(e));
      setLeaving(false);
    });
  const [first, ...more] = host.sharedProjects;
  const what = host.showInT3 ? "In your T3 Code" : "Hidden from your T3 Code";
  return (
    <li className="session-card">
      <div className="session-time">
        {s.liveSince !== null ? <Clock since={s.liveSince} /> : <span className="session-clock">Live</span>}
        <span className="session-since truncate">{host.name} hosts</span>
      </div>
      <div className="session-body">
        <button type="button" className="card-open" onClick={onOpen}>
          <span className="session-name display truncate">{s.name}</span>
        </button>
        <Who members={[host]} friends={[host]} presence />
        <span className="session-what truncate">
          {first !== undefined && host.showInT3 ? `${first}${more.length ? ` +${more.length}` : ""} · ` : ""}
          {what}
        </span>
      </div>
      {leaving ? (
        <div className="actions">
          <button type="button" className="btn btn-ghost btn-xs" onClick={() => setLeaving(false)} autoFocus>
            Cancel
          </button>
          <button type="button" className="btn btn-key btn-xs" onClick={leave} aria-label={`Leave ${s.name}`}>
            Leave
          </button>
        </div>
      ) : (
        <button type="button" className="btn btn-flat btn-sm" onClick={() => setLeaving(true)} aria-label={`Leave ${s.name}…`}>
          Leave
        </button>
      )}
    </li>
  );
}

/** Ended sessions, to start again: one quiet panel. */
export function Earlier({ sessions, friends, actions }: Omit<SessionProps, "projects"> & { sessions: Session[] }) {
  return (
    <section className="earlier">
      <h2 className="earlier-label">Earlier</h2>
      <ul>
        {sessions.map((s) => (
          <li key={s.id} className="earlier-row">
            <OpenName session={s} className="earlier-name display" actions={actions} />
            {pastPeople(s, friends).length ? <Who members={pastPeople(s, friends)} friends={friends} /> : null}
            <span className="spacer" />
            <button type="button" className="btn btn-flat btn-xs" onClick={() => actions.start(s)} aria-label={`Start ${s.name}`}>
              Start
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
