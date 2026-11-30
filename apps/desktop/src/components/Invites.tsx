import { call, errorText } from "../api";
import { presenceOf } from "../format";
import type { Friend, SessionInvite } from "../types";
import type { ShowToast } from "../App";
import { Avatar } from "./ui/Avatar";
import { Icon } from "./ui/Icon";

/** Friends inviting me to their sessions, one row each: "Pau invites you to Game jam", Join, or decline. */
export function Invites({
  invites,
  friends,
  onJoined,
  toast,
}: {
  invites: SessionInvite[];
  friends: Friend[];
  /** Opens the session I just joined. */
  onJoined: (friendId: string, sessionId: string) => void;
  toast: ShowToast;
}) {
  const args = (i: SessionInvite) => ({ friendId: i.friendId, sessionId: i.sessionId });
  const join = (i: SessionInvite) =>
    call("accept_session_invite", args(i)).then(
      () => onJoined(i.friendId, i.sessionId),
      (e) => toast(errorText(e)),
    );
  const decline = (i: SessionInvite) => void call("decline_session_invite", args(i)).catch((e) => toast(errorText(e)));
  return (
    <ul className="knocks" aria-label="Invites">
      {invites.flatMap((i) => {
        const host = friends.find((f) => f.id === i.friendId);
        if (!host) return [];
        return (
          <li key={`${i.friendId}/${i.sessionId}`} className="knock">
            <Avatar seed={host.id} presence={presenceOf(host.link)} size="sm" />
            <div className="knock-body">
              <p className="knock-text truncate">
                <b>{host.name}</b> invites you to <b>{i.sessionName}</b>
              </p>
              <p className="knock-note">{i.live ? "Running now" : "Not running yet"}</p>
            </div>
            <button type="button" className="btn btn-signal btn-xs" onClick={() => join(i)}>
              Join
            </button>
            <button
              type="button"
              className="btn btn-icon is-sm"
              aria-label={`Decline ${host.name}'s invite to ${i.sessionName}`}
              title="Decline"
              onClick={() => decline(i)}
            >
              <Icon name="close" size={12} />
            </button>
          </li>
        );
      })}
    </ul>
  );
}
