import type { ReactNode } from "react";
import type { Friend, LocalProject, Session, SharePolicy } from "../types";
import type { FriendActions } from "../App";
import { BUNDLE_LABELS, listing, plural, presenceOf, waitingInT3 } from "../format";
import { Avatar, toneOf } from "./ui/Avatar";
import { Icon } from "./ui/Icon";
import { LinkLine } from "./ui/LinkLine";
import { CardHead } from "./CardHead";
import { OpenInT3 } from "./OpenInT3";
import { PortList } from "./PortList";
import { levelOf, shareRunsCode, sharesAnything } from "./sharing/share";

interface Props {
  friends: Friend[];
  /** Mine, to say which live ones a friend is in. */
  sessions: Session[];
  /** This computer's projects, for their titles; null while unknown. */
  projects: LocalProject[] | null;
  actions: FriendActions;
}

/** My friends: online ones as cards, the others as quiet lines. */
export function FriendList({ friends, sessions, projects, actions }: Props) {
  return (
    <ul className="friends" aria-label="Friends">
      {friends.map((f) =>
        f.link.status === "online" ? (
          <FriendCard
            key={f.id}
            friend={f}
            live={sessions.filter((s) => s.liveSince !== null && s.friends.includes(f.id))}
            projects={projects}
            actions={actions}
          />
        ) : (
          <QuietFriend key={f.id} friend={f} actions={actions} />
        ),
      )}
    </ul>
  );
}

/**
 * An online friend: who they are and how you're linked, then a few plain lines on what goes each
 * way (only what there is), and their dev servers.
 */
function FriendCard({
  friend: f,
  live,
  projects,
  actions,
}: {
  friend: Friend;
  /** My live sessions they are in. */
  live: Session[];
  projects: LocalProject[] | null;
  actions: FriendActions;
}) {
  const waiting = waitingInT3(f) !== null;
  const lines: ReactNode[] = [];
  if (!f.showInT3) lines.push(<span className="muted">Hidden from your T3 Code</span>);
  else if (!waiting && f.sharedProjects.length)
    lines.push(
      <>
        Shares <b>{listing(f.sharedProjects)}</b> with you
      </>,
    );
  if (f.hidesMine) lines.push(<span className="muted">Turned your sharing off on their side</span>);
  else {
    const permanent = permanentLine(f.share, projects);
    if (permanent) lines.push(permanent);
  }
  if (live.length)
    lines.push(
      <>
        In <b>{listing(live.map((s) => s.name))}</b>, live now
      </>,
    );
  if (!lines.length && !waiting && !f.sharedPorts.length) lines.push(<span className="muted">Nothing shared yet</span>);
  return (
    <li className={`friend tone-${toneOf(f.id)}`}>
      <CardHead
        face={<Avatar seed={f.id} presence={presenceOf(f.link)} ring />}
        name={f.name}
        status={<LinkLine link={f.link} />}
        onOpen={() => actions.showFriend(f.id)}
      />
      {lines.length ? (
        <ul className="friend-lines">
          {lines.map((line, i) => (
            <li key={i} className="truncate">
              {line}
            </li>
          ))}
        </ul>
      ) : null}
      <OpenInT3 friend={f} actions={actions} />
      {f.sharedPorts.length > 0 ? <PortList friend={f} actions={actions} /> : null}
    </li>
  );
}

/** Offline, or removed you: one quiet line. */
function QuietFriend({ friend: f, actions }: { friend: Friend; actions: FriendActions }) {
  const summary =
    f.link.status === "removedYou"
      ? "Remove them too"
      : f.hidesMine
        ? "Turned off on their side"
        : f.share.paused
          ? "Sharing paused"
          : sharesAnything(f.share)
            ? "Permanent access"
            : null;
  return (
    <li className="friend is-quiet">
      <button type="button" className="friend-head friend-open" onClick={() => actions.showFriend(f.id)}>
        <Avatar seed={f.id} presence={presenceOf(f.link)} size="sm" />
        <span className="friend-name display truncate">{f.name}</span>
        <LinkLine link={f.link} />
        <span className="spacer" />
        {summary ? <span className="quiet-summary truncate">{summary}</span> : null}
        <Icon name="chevron" />
      </button>
    </li>
  );
}

/** The permanent access I give, in a line: "Permanent access to cool-game · Chat", "… to 2 projects"; null while there is none. */
function permanentLine(share: SharePolicy, projects: LocalProject[] | null): ReactNode {
  const ids = Object.keys(share.projects);
  const ports = share.extraPorts.map((p) => `:${p}`).join(", ");
  if (!share.allProjects && !ids.length && !ports) return null;
  if (share.paused) return <span className="muted">Permanent access paused</span>;
  const titles = share.allProjects ? ["all projects"] : ids.map((id) => projects?.find((p) => p.id === id)?.title);
  const what = !titles.length ? null : titles.length === 1 && titles[0] !== undefined ? titles[0] : plural(titles.length, "project");
  const bundle = what ? levelOf(share) : null;
  return (
    <>
      Permanent access to <b>{what ?? `port ${ports}`}</b>
      {what ? (
        <span className="level">
          {" "}
          · {bundle ? BUNDLE_LABELS[bundle] : "Custom"}
          {shareRunsCode(share) ? <i className="risk-mark" aria-label=", can run code on your computer" /> : null}
          {ports ? ` · ${ports}` : null}
        </span>
      ) : null}
    </>
  );
}
