import { copyText, errorText } from "../api";
import { presenceOf } from "../format";
import type { Friend, Session } from "../types";
import type { ShowToast } from "../App";
import { Avatar } from "./ui/Avatar";
import { Icon } from "./ui/Icon";
import { LinkLine } from "./ui/LinkLine";

/**
 * Who is in a session: one row per member, with Remove (ended: who was in, and who is in for the
 * next start); one per friend invited who hasn't joined
 * yet, with Cancel; then the other friends, one tap to invite; and, once it exists, its link for
 * someone who isn't a friend yet. While it is new, the friends picked are invited on Start.
 */
export function People({
  members,
  ready,
  invited,
  friends,
  session,
  live,
  onInvite,
  onRemove,
  toast,
}: {
  members: string[];
  /** Members in for the next start; the others are invited again then. */
  ready: string[];
  invited: string[];
  friends: Friend[];
  /** null while it is new: nobody can be invited or use a code yet. */
  session: Session | null;
  live: boolean;
  onInvite: (friendId: string) => void;
  /** Takes a member out, or an invite back. */
  onRemove: (friendId: string) => void;
  toast: ShowToast;
}) {
  const known = (ids: string[]) => ids.flatMap((id) => friends.find((f) => f.id === id) ?? []);
  const inIt = known(members);
  const waiting = known(invited);
  const others = friends.filter((f) => !members.includes(f.id) && !invited.includes(f.id) && f.link.status !== "removedYou");
  const copyLink = (s: Session) =>
    copyText(s.link).then(
      () => toast("Link copied. They ask to join, you accept.", "info"),
      (e) => toast(`Couldn't copy: ${errorText(e)}`),
    );

  return (
    <section className="card people" aria-labelledby="people-title">
      <h2 id="people-title" className="card-title">
        People
      </h2>
      {inIt.length || waiting.length ? (
        <ul className="people-in" aria-label="In this session">
          {inIt.map((f) => (
            <li key={f.id} className="person">
              <Avatar seed={f.id} presence={presenceOf(f.link)} size="sm" />
              <div className="person-id">
                <span className="person-name truncate">{f.name}</span>
                {live || !session ? (
                  <LinkLine link={f.link} />
                ) : (
                  <span className="person-note truncate">{ready.includes(f.id) ? "In when it starts" : "Was in · invited again on Start"}</span>
                )}
              </div>
              <button
                type="button"
                className="btn btn-flat btn-xs"
                onClick={() => onRemove(f.id)}
                aria-label={`Remove ${f.name}`}
                title={live ? "They lose access right away" : undefined}
              >
                Remove
              </button>
            </li>
          ))}
          {waiting.map((f) => (
            <li key={f.id} className="person">
              <Avatar seed={f.id} presence={presenceOf(f.link)} size="sm" />
              <div className="person-id">
                <span className="person-name truncate">{f.name}</span>
                <span className="person-note truncate">{session ? "Invited · waiting" : "Will be invited"}</span>
              </div>
              <button type="button" className="btn btn-flat btn-xs" onClick={() => onRemove(f.id)} aria-label={`Cancel ${f.name}'s invite`}>
                Cancel
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="people-empty">Nobody yet. Invite a friend, or send the code.</p>
      )}
      {others.length || session ? (
        <div className="people-add">
          {others.length ? <span className="people-add-label">Invite</span> : null}
          <ul className="chips" aria-label="Invite a friend">
            {others.map((f) => (
              <li key={f.id}>
                <button type="button" className="chip is-friend" onClick={() => onInvite(f.id)} aria-label={`Invite ${f.name}`}>
                  <Avatar seed={f.id} presence={presenceOf(f.link)} size="xs" />
                  <span className="truncate">{f.name}</span>
                  <Icon name="send" size={12} />
                </button>
              </li>
            ))}
            {session ? (
              <li>
                <button type="button" className="chip is-friend is-invite" onClick={() => copyLink(session)}>
                  <Icon name="link" size={12} />
                  Invite someone new
                </button>
              </li>
            ) : null}
          </ul>
        </div>
      ) : null}
    </section>
  );
}
