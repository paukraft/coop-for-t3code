import { useRef, useState, type ReactNode } from "react";
import { call, errorText } from "../api";
import { presenceOf } from "../format";
import type { Friend, Joining, Me } from "../types";
import type { ShowToast } from "../App";
import { Avatar, Stranger, type AvatarSize } from "./ui/Avatar";
import { Icon } from "./ui/Icon";
import { Scroll, SubHeader } from "./ui/layout";
import { EnterCode } from "./EnterCode";
import { Lobby } from "./Lobby";

/** The host's face: as my friend, or the first letter of a name nothing proves yet. */
function HostFace({ joining, friends, size }: { joining: Joining; friends: Friend[]; size: AvatarSize }) {
  const friend = friends.find((f) => f.id === joining.friendId);
  return friend ? (
    <Avatar seed={friend.id} presence={presenceOf(friend.link)} size={size} ring={size === "lg"} />
  ) : (
    <Stranger name={joining.hostName} size={size} />
  );
}

const cancelJoin = (toast: ShowToast) => call("cancel_join", undefined).catch((e) => toast(errorText(e)));

/** Enter someone's code, a friend's or a session's: the field, then my request until its outcome is dismissed. */
export function JoinView({
  title,
  me,
  joining,
  friends,
  onShowFriend,
  toast,
  onBack,
}: {
  title: string;
  me: Me;
  joining: Joining | null;
  friends: Friend[];
  onShowFriend: (id: string) => void;
  toast: ShowToast;
  onBack: () => void;
}) {
  // The code last sent, for "Try again"; empty if the request was open before this view.
  const sent = useRef("");
  const [again, setAgain] = useState("");
  const reset = (code: string) => {
    setAgain(code);
    void cancelJoin(toast);
  };
  return (
    <>
      <SubHeader title={title} onBack={onBack} />
      <Scroll className={`stack${joining ? "" : " is-centered"}`}>
        {joining ? (
          <Request
            me={me}
            joining={joining}
            friends={friends}
            onDone={() => cancelJoin(toast).then(onBack)}
            onShare={(id) => void cancelJoin(toast).then(() => onShowFriend(id))}
            onRetry={() => reset(sent.current)}
            onCancel={() => reset("")}
          />
        ) : (
          <EnterCode initial={again} onSent={(code) => (sent.current = code)} toast={toast} />
        )}
      </Scroll>
    </>
  );
}

/** My request, from waiting to its outcome, with the one thing to do next. */
function Request({
  me,
  joining: j,
  friends,
  onDone,
  onShare,
  onRetry,
  onCancel,
}: {
  me: Me;
  joining: Joining;
  friends: Friend[];
  onDone: () => void;
  /** Chooses what to share with the friend I just made. */
  onShare: (friendId: string) => void;
  onRetry: () => void;
  onCancel: () => void;
}) {
  const host = j.hostName;
  const { friendId } = j;
  const inT3 = friends.find((f) => f.id === j.friendId)?.inT3Code ?? false;
  const done = (
    <button type="button" className="btn btn-signal" onClick={onDone}>
      Done
    </button>
  );
  const retry = (
    <button type="button" className="btn btn-key" onClick={onRetry}>
      Try again
    </button>
  );
  const outcomes: Record<Joining["status"], [title: ReactNode, text: ReactNode, next: ReactNode]> = {
    waiting: [
      <>Waiting for {host}</>,
      j.sessionName === null ? (
        <>You asked to be friends. {host} decides.</>
      ) : (
        <>
          You asked to join <b>{j.sessionName}</b>. {host} decides.
        </>
      ),
      <button type="button" className="btn btn-ghost" onClick={onCancel}>
        Cancel
      </button>,
    ],
    accepted: j.sessionName === null ? [
      <>You and {host} are friends</>,
      "Choose what to share with them, or start a session together.",
      <>
        {friendId ? (
          <button type="button" className="btn btn-signal" onClick={() => onShare(friendId)}>
            Choose what to share
          </button>
        ) : null}
        <button type="button" className="btn btn-key" onClick={onDone}>
          Done
        </button>
      </>,
    ] : [
      <>You're in {j.sessionName}</>,
      inT3 ? "It's in your T3 Code now." : "It shows up in your T3 Code. T3 Code asks once to confirm.",
      done,
    ],
    declined: [j.sessionName === null ? <>{host} didn't accept</> : <>{host} didn't let you in</>, "Nothing was shared. Ask them if you think that's a mistake.", done],
    notRunning: [<>{j.sessionName} isn't running</>, <>Ask {host} to start it, then try again.</>, retry],
    timedOut: [<>{host} didn't answer</>, "They may be away. Try again when they're there.", retry],
    unreachable: [<>Lost {host}</>, "Their app closed or went offline. Try again once it's back.", retry],
  };
  const [title, text, action] = outcomes[j.status];

  return (
    <section className="card join-card" aria-live="polite">
      <Lobby
        me={me}
        line={j.status === "waiting" ? "waiting" : j.status === "accepted" ? "joined" : "idle"}
        other={{ face: <HostFace joining={j} friends={friends} size="lg" />, name: host }}
      />
      <h2 className="join-title display">{title}</h2>
      <p className="lede">{text}</p>
      {j.status === "waiting" && j.check ? (
        <div className="check-number">
          <span className="hint">Your check number</span>
          <output className="check-digits mono" aria-label={`Your check number ${[...j.check].join(" ")}`}>
            {j.check}
          </output>
          <p className="hint">{host} sees this number beside your name. If they ask, tell them.</p>
        </div>
      ) : null}
      <div className="join-actions">{action}</div>
    </section>
  );
}

const ROW_TEXT: Record<Joining["status"], (j: Joining) => ReactNode> = {
  waiting: (j) =>
    j.sessionName === null ? (
      <>
        Asking <b>{j.hostName}</b> to be friends
      </>
    ) : (
      <>
        Asking <b>{j.hostName}</b> to join <b>{j.sessionName}</b>
      </>
    ),
  accepted: (j) =>
    j.sessionName === null ? (
      <>
        You and <b>{j.hostName}</b> are friends
      </>
    ) : (
      <>
        You're in <b>{j.sessionName}</b>
      </>
    ),
  declined: (j) => (
    <>
      <b>{j.hostName}</b> {j.sessionName === null ? "didn't accept" : "didn't let you in"}
    </>
  ),
  notRunning: (j) => (
    <>
      <b>{j.sessionName}</b> isn't running
    </>
  ),
  timedOut: (j) => (
    <>
      <b>{j.hostName}</b> didn't answer
    </>
  ),
  unreachable: (j) => (
    <>
      Lost <b>{j.hostName}</b>
    </>
  ),
};

/** My request, as one row on home while I look elsewhere: opens the join view. */
export function JoiningRow({ joining, friends, onOpen }: { joining: Joining; friends: Friend[]; onOpen: () => void }) {
  return (
    <button type="button" className={`joining-row is-${joining.status}`} onClick={onOpen}>
      <HostFace joining={joining} friends={friends} size="sm" />
      <span className="joining-text truncate">{ROW_TEXT[joining.status](joining)}</span>
      {joining.status === "waiting" ? <i className="live-dot" aria-hidden /> : null}
      <Icon name="chevron" size={12} />
    </button>
  );
}
