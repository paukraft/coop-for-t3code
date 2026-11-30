import { call, errorText } from "../api";
import { elapsed, presenceOf } from "../format";
import type { Friend, Knock, Session } from "../types";
import type { SessionActions, ShowToast } from "../App";
import { Avatar, Stranger } from "./ui/Avatar";
import { Icon } from "./ui/Icon";
import { useNow } from "./ui/useNow";

/** Someone new asking to be friends, by my invite. */
export const isFriendRequest = (k: Knock) => k.friendId === null && k.sessionId === null;

/**
 * People asking to join or to be friends, one row each: "Max wants to join Game jam", Accept, or
 * decline. Someone new reads as new, with the check number they see too; a friend's plain ask offers
 * "Share…" instead. Nothing while nobody asks.
 */
export function Knocks({
  knocks,
  friends,
  sessions,
  actions,
  toast,
}: {
  knocks: Knock[];
  friends: Friend[];
  sessions: Session[];
  actions: SessionActions;
  toast: ShowToast;
}) {
  const now = useNow(30_000);
  if (!knocks.length) return null;
  const answer = (cmd: "accept_knock" | "dismiss_knock", k: Knock) =>
    void call(cmd, { id: k.id }).catch((e) => toast(errorText(e)));
  return (
    <ul className="knocks" aria-label="Requests">
      {knocks.map((k) => {
        const friend = friends.find((f) => f.id === k.friendId);
        const session = sessions.find((s) => s.id === k.sessionId);
        const ended = session?.liveSince === null;
        const asks = isFriendRequest(k) ? "wants to be friends" : !session ? "asks for access" : ended && friend ? "asks to start" : "wants to join";
        return (
          <li key={k.id} className="knock" title={`${k.name} ${asks}${session ? ` ${session.name}` : ""} · ${elapsed(k.at, now)} ago`}>
            {friend ? <Avatar seed={friend.id} presence={presenceOf(friend.link)} size="sm" /> : <Stranger name={k.name} size="sm" />}
            <div className="knock-body">
              <p className="knock-text truncate">
                <b>{k.name}</b> {asks}
                {session ? <b> {session.name}</b> : null}
              </p>
              {friend ? (
                k.text ? <p className="knock-note truncate">{k.text}</p> : null
              ) : (
                <p className="knock-note">
                  New to you · check{" "}
                  <b className="mono" title="They see this number too. Not sure it's them? Ask them for it.">
                    {k.check}
                  </b>
                </p>
              )}
            </div>
            {session || isFriendRequest(k) ? (
              <button type="button" className="btn btn-signal btn-xs" onClick={() => answer("accept_knock", k)}>
                Accept
              </button>
            ) : friend ? (
              <button type="button" className="btn btn-key btn-xs" onClick={() => actions.create([friend.id])}>
                Share…
              </button>
            ) : null}
            <button
              type="button"
              className="btn btn-icon is-sm"
              aria-label={`Decline ${k.name}`}
              title="Decline"
              onClick={() => answer("dismiss_knock", k)}
            >
              <Icon name="close" size={12} />
            </button>
          </li>
        );
      })}
    </ul>
  );
}
