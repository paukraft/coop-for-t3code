import type { ReactNode } from "react";
import { waitingInT3 } from "../format";
import type { Friend, LocalProject, Me, Session } from "../types";
import type { FriendActions } from "../App";
import { Icon } from "./ui/Icon";
import { Scroll, SubHeader } from "./ui/layout";
import { FriendList } from "./FriendList";
import { Lobby } from "./Lobby";
import { Faces } from "./Sessions";

/** Whether a friend needs something from me: to be removed too, or what they share opened in T3 Code. */
const needsMe = (f: Friend) => f.link.status === "removedYou" || waitingInT3(f) !== null;

/** The way to Friends from home: who is online, as faces, and a dot when someone needs me. */
export function FriendsButton({ friends, onClick }: { friends: Friend[]; onClick: () => void }) {
  const online = friends.filter((f) => f.link.status === "online");
  const attention = friends.some(needsMe);
  return (
    <button
      type="button"
      className="btn btn-key btn-sm friends-btn"
      onClick={onClick}
      aria-label={`Friends, ${online.length} online${attention ? ", one needs you" : ""}`}
    >
      {online.length ? <Faces ids={online.map((f) => f.id)} friends={friends} size="xs" /> : null}
      Friends
      {attention ? <span className="attn" aria-hidden /> : null}
    </button>
  );
}

/** The people: each friend as a card, and the two ways to a new one: inviting, or entering their code. */
export function FriendsView({
  me,
  friends,
  sessions,
  projects,
  actions,
  requests,
  onInvite,
  onEnterCode,
  onBack,
}: {
  me: Me;
  friends: Friend[];
  sessions: Session[];
  projects: LocalProject[] | null;
  actions: FriendActions;
  /** Who asks to be friends. */
  requests: ReactNode;
  onInvite: () => void;
  onEnterCode: () => void;
  onBack: () => void;
}) {
  return (
    <>
      <SubHeader title="Friends" onBack={onBack}>
        {friends.length ? (
          <>
            <button type="button" className="btn btn-key btn-sm" onClick={onEnterCode}>
              Enter a code
            </button>
            <button type="button" className="btn btn-signal btn-sm" onClick={onInvite}>
              <Icon name="plus" size={14} /> Invite
            </button>
          </>
        ) : null}
      </SubHeader>
      {friends.length ? (
        <Scroll className="stack">
          {requests}
          <FriendList friends={friends} sessions={sessions} projects={projects} actions={actions} />
        </Scroll>
      ) : (
        <Scroll className="empty">
          {requests}
          <Lobby me={me} />
          <h2 className="empty-title display">Build with a friend</h2>
          <p className="empty-text">Invite someone, or enter the code a friend sent you.</p>
          <div className="empty-actions">
            <button type="button" className="btn btn-signal" onClick={onInvite}>
              <Icon name="plus" size={14} /> Invite a friend
            </button>
            <button type="button" className="btn btn-key" onClick={onEnterCode}>
              Enter a code
            </button>
          </div>
        </Scroll>
      )}
    </>
  );
}
