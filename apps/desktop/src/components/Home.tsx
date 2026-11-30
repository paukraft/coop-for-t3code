import type { AppState, LocalProject, Me, Session } from "../types";
import type { SessionActions, ShowToast } from "../App";
import { Icon } from "./ui/Icon";
import { Scroll } from "./ui/layout";
import { Invites } from "./Invites";
import { JoiningRow } from "./Join";
import { Knocks } from "./Knocks";
import { Lobby } from "./Lobby";
import { UpdateBanner } from "./Update";
import { Earlier, JoinedCard, RunningCard, type Running } from "./Sessions";

interface Props {
  me: Me;
  state: AppState;
  /** The newer version that is out, if any. */
  update: string | null;
  /** This computer's projects, for their titles; null while unknown. */
  projects: LocalProject[] | null;
  actions: SessionActions;
  /** To the field for someone's code, or to my open request. */
  onJoin: () => void;
  /** A session a friend hosts and I am in (or just joined). */
  onShowJoined: (friendId: string, sessionId: string) => void;
  toast: ShowToast;
}

const isRunning = (s: Session): s is Running => s.liveSince !== null;

/**
 * The main panel: a newer version of the app, friends inviting me, my own request, who asks to join mine or to be friends, running sessions, the two ways
 * in (New session, Join session), then ended sessions to start again.
 */
export function Home({ me, state: { friends, sessions, sessionInvites, knocks, joining }, update, projects, actions, onJoin, onShowJoined, toast }: Props) {
  const running = sessions.filter(isRunning);
  const ended = sessions.filter((s) => !isRunning(s));
  // Live sessions friends host that I am in, while they are online.
  const joined = friends.flatMap((host) => (host.link.status === "online" ? host.theirSessions.filter((s) => s.live).map((session) => ({ host, session })) : []));
  // Nothing running: the lobby and its two ways in, with ended sessions under it.
  const empty = running.length === 0 && joined.length === 0;
  const waysIn = (
    <div className="ways-in">
      <button type="button" className={`btn ${empty ? "btn-signal" : "btn-key"}`} onClick={() => actions.create([])}>
        <Icon name="plus" size={14} /> New session
      </button>
      <button type="button" className="btn btn-key" onClick={onJoin}>
        <Icon name="enter" size={14} /> Join session
      </button>
    </div>
  );
  return (
    <Scroll className={`home${empty ? " is-empty" : ""}`}>
      {update ? <UpdateBanner version={update} toast={toast} /> : null}
      {sessionInvites.length ? <Invites invites={sessionInvites} friends={friends} onJoined={onShowJoined} toast={toast} /> : null}
      {joining ? <JoiningRow joining={joining} friends={friends} onOpen={onJoin} /> : null}
      <Knocks knocks={knocks} friends={friends} sessions={sessions} actions={actions} toast={toast} />
      {empty ? (
        <div className="first-session">
          <Lobby me={me} />
          <h2 className="empty-title display">Build together</h2>
          <p className="empty-text">Start a session and hand out its code, or join someone's with theirs.</p>
          {waysIn}
        </div>
      ) : null}
      {empty ? null : (
        <>
          {running.length || joined.length ? (
            <ul className="running" aria-label="Running sessions">
              {running.map((s) => (
                <RunningCard key={s.id} session={s} friends={friends} projects={projects} actions={actions} />
              ))}
              {joined.map(({ host, session }) => (
                <JoinedCard key={`${host.id}/${session.id}`} session={session} host={host} onOpen={() => onShowJoined(host.id, session.id)} toast={toast} />
              ))}
            </ul>
          ) : null}
          {waysIn}
        </>
      )}
      {ended.length ? <Earlier sessions={ended} friends={friends} actions={actions} /> : null}
    </Scroll>
  );
}
