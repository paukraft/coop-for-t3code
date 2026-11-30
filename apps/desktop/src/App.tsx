import { useCallback, useEffect, useRef, useState } from "react";
import { call, copyText, errorText, openUrl, useAppState, useLocalProjects, useUpdate } from "./api";
import type { AppState, Friend, Me, Session, TunnelPort } from "./types";
import { BrandName, Icon, Mark, Spinner } from "./components/ui/Icon";
import { NameScreen } from "./components/NameScreen";
import { Home } from "./components/Home";
import { FriendsButton, FriendsView } from "./components/FriendsView";
import { StatusFooter } from "./components/StatusFooter";
import { AddFriend } from "./components/AddFriend";
import { FriendDetail } from "./components/FriendDetail";
import { SettingsView } from "./components/SettingsView";
import { SessionView } from "./components/SessionView";
import { JoinView } from "./components/Join";
import { isFriendRequest, Knocks } from "./components/Knocks";
import { GuestSessionView } from "./components/GuestSessionView";
import { CopyUpdatePrompt } from "./components/Update";

type View =
  | { name: "list" | "friends" | "settings" | "add" }
  /** Entering a code, or my open request. */
  | { name: "join"; from: "list" | "friends" }
  | { name: "friend"; id: string }
  /** `id` null: a new session, `friends` picked to start with. */
  | { name: "session"; id: string | null; friends: string[] }
  /** A friend's session I am in, or just joined. */
  | { name: "joined"; friendId: string; sessionId: string };

const LIST: View = { name: "list" };

export type ToastTone = "error" | "info";
export type ShowToast = (text: string, tone?: ToastTone) => void;

export interface FriendActions {
  pair: (f: Friend) => void;
  /** Links their environment for my agents again. */
  relinkAgents: (f: Friend) => void;
  /** Stops tunnelling it. */
  closePort: (f: Friend, p: TunnelPort) => void;
  /** Opens `p` in the browser, tunnelling it first if needed, at `url` (one of its `urls`) or where it answers first. */
  openPort: (f: Friend, p: TunnelPort, url?: string) => void;
  copyPortUrl: (url: string) => void;
  setAutoOpen: (f: Friend, on: boolean) => void;
  /** Turns opening automatically on for the friend, and opens `p` in the browser. */
  alwaysOpenPorts: (f: Friend, p: TunnelPort) => void;
  showFriend: (id: string) => void;
  /** Their shares in my T3 Code, or out of it. */
  setShowInT3: (f: Friend, on: boolean) => void;
}

export interface SessionActions {
  show: (id: string) => void;
  /** Opens a new session with these friends picked. */
  create: (friends: string[]) => void;
  start: (s: Session) => void;
  stop: (s: Session) => void;
}

function useToast() {
  const [toast, setToast] = useState<{ id: number; text: string; tone: ToastTone } | null>(null);
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), toast.tone === "error" ? 6000 : 4000);
    return () => clearTimeout(t);
  }, [toast]);
  const show: ShowToast = useCallback((text, tone = "error") => setToast({ id: Date.now(), text, tone }), []);
  return { toast, show, dismiss: () => setToast(null) };
}

export default function App() {
  const { state, loadError, retry } = useAppState();
  const update = useUpdate();
  const { toast, show, dismiss } = useToast();

  let body;
  if (loadError) {
    body = (
      <div className="screen is-center">
        <Mark size={40} />
        <h1 className="center-title display">Co-op couldn't start</h1>
        <p className="center-text">{loadError}</p>
        <button type="button" className="btn btn-key" onClick={retry}>
          Try again
        </button>
        {update ? <CopyUpdatePrompt version={update} toast={show} /> : null}
      </div>
    );
  } else if (!state) {
    body = (
      <div className="screen is-center is-loading" aria-busy>
        <Mark size={40} />
        <p className="center-text">
          <Spinner /> Starting Co-op
        </p>
      </div>
    );
  } else if (state.displayName === null) {
    body = <NameScreen id={state.id} t3={state.t3} onError={show} />;
  } else {
    body = <Main state={state} update={update} toast={show} />;
  }

  return (
    <div className="app">
      {body}
      {toast ? (
        <div key={toast.id} className={`toast is-${toast.tone}`} role={toast.tone === "error" ? "alert" : "status"}>
          <Icon name={toast.tone === "error" ? "alert" : "check"} size={14} />
          <span className="toast-text">{toast.text}</span>
          <button type="button" className="btn btn-icon is-sm" onClick={dismiss} aria-label="Dismiss">
            <Icon name="close" size={12} />
          </button>
        </div>
      ) : null}
    </div>
  );
}

/** How deep a view sits: home, then the views it opens, then the ones Friends opens. */
const depth = (v: View) => (v.name === "list" ? 0 : v.name === "friend" || v.name === "add" || (v.name === "join" && v.from === "friends") ? 2 : 1);

function Main({ state, update, toast }: { state: AppState; update: string | null; toast: ShowToast }) {
  const me: Me = { id: state.id, name: state.displayName ?? "" };
  const [{ view, direction }, setNav] = useState<{ view: View; direction: "forward" | "back" }>({
    view: LIST,
    direction: "forward",
  });
  const go = useCallback(
    (next: View) =>
      setNav((current) => ({ view: next, direction: depth(next) < depth(current.view) ? "back" : "forward" })),
    [],
  );
  const home = useCallback(() => go(LIST), [go]);
  const toFriends = useCallback(() => go({ name: "friends" }), [go]);
  const projects = useLocalProjects();

  // T3 Code came up since the projects were asked for: ask again.
  const t3Connected = state.t3.status === "connected";
  const wasConnected = useRef(t3Connected);
  const { retry: refetchProjects } = projects;
  useEffect(() => {
    if (t3Connected && !wasConnected.current) refetchProjects();
    wasConnected.current = t3Connected;
  }, [t3Connected, refetchProjects]);

  // Back on the list from another view: focus follows (sub-views focus their own title).
  const title = useRef<HTMLHeadingElement>(null);
  const shown = useRef(view);
  useEffect(() => {
    if (view.name === "list" && shown.current.name !== "list") title.current?.focus();
    shown.current = view;
  }, [view]);

  const friendId = view.name === "friend" ? view.id : null;
  const friend = friendId ? state.friends.find((f) => f.id === friendId) : undefined;

  // the friend went away (removed) while their detail view was open
  useEffect(() => {
    if (friendId && !friend) go({ name: "friends" });
  }, [friendId, friend, go]);

  const joined = view.name === "joined" ? guestSession(state, view.friendId, view.sessionId) : null;
  // left, taken out, or the host went offline
  useEffect(() => {
    if (view.name === "joined" && !joined) go(LIST);
  }, [view.name, joined, go]);

  const openPort = (f: Friend, p: TunnelPort, url?: string) =>
    call("open_port", { friendId: f.id, remotePort: p.remotePort, url });
  const setAutoOpen = (f: Friend, on: boolean) => call("set_auto_open", { friendId: f.id, on });

  const actions: FriendActions = {
    pair: (f) =>
      call("create_pair_link", { friendId: f.id })
        .then(openUrl)
        .then(
          () => toast(`In T3 Code, confirm adding the localhost backend: that's ${f.name}`, "info"),
          (e) => toast(errorText(e)),
        ),
    relinkAgents: (f) => void call("relink_agents", { friendId: f.id }).catch((e) => toast(errorText(e))),
    openPort: (f, p, url) => void openPort(f, p, url).catch((e) => toast(errorText(e))),
    closePort: (f, p) =>
      void call("close_port", { friendId: f.id, remotePort: p.remotePort }).catch((e) => toast(errorText(e))),
    copyPortUrl: (url) =>
      void copyText(url).then(
        () => toast(`Copied ${url}`, "info"),
        (e) => toast(errorText(e)),
      ),
    setAutoOpen: (f, on) => void setAutoOpen(f, on).catch((e) => toast(errorText(e))),
    alwaysOpenPorts: (f, p) =>
      void setAutoOpen(f, true)
        .then(() => {
          toast(`${f.name}'s dev servers now open on their own`, "info");
          return openPort(f, p);
        })
        .catch((e) => toast(errorText(e))),
    showFriend: (id) => go({ name: "friend", id }),
    setShowInT3: (f, on) => void call("set_show_in_t3", { friendId: f.id, on }).catch((e) => toast(errorText(e))),
  };

  const sessionActions: SessionActions = {
    show: (id) => go({ name: "session", id, friends: [] }),
    create: (friends) => go({ name: "session", id: null, friends }),
    start: (s) => void call("start_session", { sessionId: s.id }).catch((e) => toast(errorText(e))),
    stop: (s) => void call("stop_session", { sessionId: s.id }).catch((e) => toast(errorText(e))),
  };

  const friendRequests = (
    <Knocks
      knocks={state.knocks.filter(isFriendRequest)}
      friends={state.friends}
      sessions={state.sessions}
      actions={sessionActions}
      toast={toast}
    />
  );

  let screen;
  if (friend) {
    screen = (
      <FriendDetail
        friend={friend}
        me={me}
        sessions={state.sessions}
        projects={projects}
        actions={actions}
        onStartSession={() => sessionActions.create([friend.id])}
        toast={toast}
        onBack={toFriends}
      />
    );
  } else if (view.name === "session") {
    screen = (
      <SessionView
        sessionId={view.id}
        preselected={view.friends}
        state={state}
        projects={projects}
        actions={sessionActions}
        toast={toast}
        onBack={home}
      />
    );
  } else if (joined) {
    screen = <GuestSessionView {...joined} actions={actions} toast={toast} onBack={home} />;
  } else if (view.name === "friends") {
    screen = (
      <FriendsView
        me={me}
        friends={state.friends}
        sessions={state.sessions}
        projects={projects.projects}
        actions={actions}
        requests={friendRequests}
        onInvite={() => go({ name: "add" })}
        onEnterCode={() => go({ name: "join", from: "friends" })}
        onBack={home}
      />
    );
  } else if (view.name === "add") {
    screen = (
      <AddFriend
        me={me}
        invites={state.invites}
        friends={state.friends}
        requests={friendRequests}
        onShowFriend={actions.showFriend}
        toast={toast}
        onBack={toFriends}
      />
    );
  } else if (view.name === "join") {
    screen = (
      <JoinView
        title={view.from === "friends" ? "Enter a code" : "Join session"}
        me={me}
        joining={state.joining}
        friends={state.friends}
        onShowFriend={actions.showFriend}
        toast={toast}
        onBack={view.from === "friends" ? toFriends : home}
      />
    );
  } else if (view.name === "settings") {
    screen = <SettingsView id={state.id} displayName={me.name} t3={state.t3} settings={state.settings} toast={toast} onBack={home} />;
  } else {
    screen = (
      <>
        <header className="topbar">
          <h1 ref={title} className="wordmark display" tabIndex={-1}>
            <Mark />
            <BrandName />
          </h1>
          <span className="spacer" />
          <FriendsButton friends={state.friends} onClick={toFriends} />
        </header>
        <Home
          me={me}
          state={state}
          update={update}
          projects={projects.projects}
          actions={sessionActions}
          onJoin={() => go({ name: "join", from: "list" })}
          onShowJoined={(friendId, sessionId) => go({ name: "joined", friendId, sessionId })}
          toast={toast}
        />
        <StatusFooter t3={state.t3} onSettings={() => go({ name: "settings" })} onError={toast} />
      </>
    );
  }

  return (
    // Sessions share one key: a new one stays the same screen once saved.
    <div key={view.name === "friend" ? `friend:${view.id}` : view.name} className={`screen is-${direction}`}>
      {screen}
    </div>
  );
}

/** `friendId`'s session `sessionId` as the guest view shows it: one I am in, or whose invite I just took. */
function guestSession(state: AppState, friendId: string, sessionId: string) {
  const host = state.friends.find((f) => f.id === friendId);
  if (!host || host.link.status !== "online") return null;
  const session = host.theirSessions.find((s) => s.id === sessionId);
  if (session) return { host, session, joined: true };
  const invite = state.sessionInvites.find((i) => i.friendId === friendId && i.sessionId === sessionId);
  return invite ? { host, session: { id: sessionId, name: invite.sessionName, live: invite.live, liveSince: null }, joined: false } : null;
}
