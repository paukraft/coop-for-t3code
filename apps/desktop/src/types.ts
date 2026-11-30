// The UI ↔ Rust contract. `src-tauri/src/commands.rs` implements exactly this.
//
// Conventions:
// - Every command is `invoke(name, args)`; arg and field names are camelCase.
// - A failed command rejects with a human-readable string (shown to the user as is).
// - While the panel shows, Rust emits `STATE_CHANGED` with the new state whenever what `get_state`
//   returns changed; live link telemetry (RTT) at most about once a second. While it is hidden
//   nothing is emitted; once shown again, the current state follows at once.
// - Timestamps are unix milliseconds.

/**
 * Carries the new `AppState`, or null when the node stopped and couldn't start again: then
 * `get_state` rejects with why.
 */
export const STATE_CHANGED = "state-changed";
/** No payload: the panel was shown. The UI refreshes what it fetched itself (`list_projects`). */
export const PANEL_SHOWN = "panel-shown";

export interface AppState {
  /** My iroh EndpointId: seeds my avatar, as friends' ids seed theirs. */
  id: string;
  /** null until the user picked one: the UI shows the first-launch name prompt. */
  displayName: string | null;
  t3: LocalT3;
  /** Sorted for display: online first, then by name. */
  friends: Friend[];
  /** Invites I created that have not expired, used or not (`redeemedBy`). */
  invites: PendingInvite[];
  /** My sessions: live ones first (most recently started first), then ended ones by name. */
  sessions: Session[];
  /**
   * Friends' invites to their sessions, while each host is online (gone while they are offline,
   * back when they return). A new one also shows a native notification, "Pau invites you to Game
   * jam", at most one every few minutes per friend; one I saw already is not announced again.
   */
  sessionInvites: SessionInvite[];
  /**
   * People asking to join, newest first: friends' knocks and requests by a session's code, at most
   * one per asker (a newer one replaces theirs). Each new one also shows a native notification,
   * "Max wants to join Game jam" ("Max asks you to start Game jam" for an ended one, "Max asks for
   * access" without a session; someone new is marked "New:" before their name, with their `check` in the body), that
   * opens the panel. A few minutes apart per friend, a few seconds apart for people new to me.
   */
  knocks: Knock[];
  /** My request to join someone's session by its code, while open and until I dismiss its outcome. */
  joining: Joining | null;
  settings: Settings;
}

/** Me, as the UI shows me: my avatar by `id`, my `name` beside it. */
export interface Me {
  id: string;
  name: string;
}

/** This computer's T3 Code, which the app connects to on its own. */
export type LocalT3 =
  | { status: "connecting" }
  | { status: "connected"; version: string | null }
  | { status: "notRunning" } // installed, but its server isn't up
  | { status: "notInstalled" }
  /** It runs, but the app can't use it (e.g. its CLI is missing or too old, or it refused). */
  | { status: "failed"; reason: string };

export interface Friend {
  /** Their iroh EndpointId. */
  id: string;
  name: string;
  link: Link;
  /**
   * T3 Code paired with this friend's local environment ("Add to T3 Code" done) and has presented
   * no credential for them since that my app does not hold. False again once it does: T3 Code
   * keeps a connection to them that cannot work until it pairs again. Stays true if the
   * environment was removed in T3 Code since (my app cannot tell): the UI keeps offering to add it
   * again.
   *
   * The app adds them by itself: once ever per friend, the first time they are online and share
   * something T3 Code shows (a project in `sharedProjects`, or a live session in `theirSessions`)
   * while this is false, `showInT3` is on and `t3` is connected; and once more each time T3 Code
   * turns out to hold a dead credential for them, while they are online. It opens their pairing
   * link (`create_pair_link`'s) and says so in a notification. T3 Code asks the user to confirm in
   * its own dialog. If they decline, nothing repeats: the UI's own "Add to T3 Code" stays the way.
   */
  inT3Code: boolean;
  /**
   * My switch for them, default on. Off: their projects and chats are out of my T3 Code, whatever
   * they share. Their app, once it hears it, serves me an empty environment (no projects, ports or
   * tools), so `sharedProjects` and `sharedPorts` empty out and the tunnels close; a friend whose app
   * is too old to know this keeps sharing, and hiding them has no effect until they update. Showing
   * them again brings it all back, ports announced anew. My agents get no new link to them
   * meanwhile. `theirSessions` still arrive.
   */
  showInT3: boolean;
  /** They switched me off on their side (their `showInT3`): nothing I share reaches them until they switch it on. */
  hidesMine: boolean;
  /** What I share with them always: the forever share. Live sessions they are in add to it. */
  share: SharePolicy;
  /** Titles of their projects I can see, while they are online. */
  sharedProjects: string[];
  /** Dev servers they share with me, while they are online. */
  sharedPorts: TunnelPort[];
  /** Their ports open here as soon as they share them (`set_auto_open`), not on `open_port`. Off by default. */
  autoOpenPorts: boolean;
  /**
   * My dev servers running in projects of their forever share, with whether they get each through
   * it. Ports shared by hand are not among them. Empty while I paused them or they hide mine (`hidesMine`).
   */
  devServers: DevServer[];
  /** Their sessions I am a member of, live or ended, while they are online; empty otherwise. By name. */
  theirSessions: SessionInfo[];
  /** Whether my agents in T3 Code can work in what they share too (`relink_agents`). */
  agentLink: AgentLinkStatus;
}

export type Link =
  | { status: "offline" }
  | { status: "online"; path: PathInfo | null } // path: null while it is being measured
  /** They removed me as a friend: nothing connects until one of us sends a new invite. */
  | { status: "removedYou" };

/** Linking their environment into my T3 Code's server, so its agents reach it; done on its own. */
export type AgentLinkStatus =
  /** Not yet: waits for them to be in T3 Code (`inT3Code`) and online, then links at once. */
  | { state: "notLinked" }
  | { state: "linked" }
  /** T3 Code's Settings → Labs → Linked environments is off; links once it is on. */
  | { state: "needsLinkedEnvironments" }
  /** Their Co-op is too old for agents. */
  | { state: "unsupported" }
  /** The last attempt failed (short reason); tried again later. */
  | { state: "failed"; reason: string }
  /** I removed the link in T3 Code; linked again only on `relink_agents`. */
  | { state: "removedByUser" };

export interface PathInfo {
  kind: "direct" | "relayed";
  rttMs: number;
}

/**
 * What one share grants: a friend's forever share, or a session. The default shares nothing.
 * Mirrors core's `Share`. Friend-started chats are kept per friend by Rust, outside any share.
 */
export interface Share {
  /**
   * What every project of mine gets, the ones made later included, with all their chats, unless
   * `projects` lists it; null: only the listed ones are shared.
   */
  allProjects: ProjectAccess | null;
  /**
   * Shared projects by T3 project id. With `allProjects` set, an entry replaces it for that project
   * (higher or lower); without, a project not in here is not shared.
   */
  projects: Record<string, ProjectShare>;
  /** Force agent runs the friend triggers into approval-required mode. */
  requireApproval: boolean;
  terminal: TerminalAccess;
  /** Tunnel dev servers discovered in shared projects. */
  shareDevServers: boolean;
  /** Ports shared by hand, regardless of project (e.g. a game server). Ascending. */
  extraPorts: number[];
  /** Dev-server ports withheld from them one by one, while the others are shared. Ascending. */
  excludedPorts: number[];
}

/** A friend's forever share. Mirrors core's `SharePolicy`. */
export interface SharePolicy extends Share {
  /**
   * Master toggle, per friend: while paused nothing reaches them, neither this share nor any live
   * session they are in, whatever the rest says.
   */
  paused: boolean;
}

/**
 * A named share for some friends over some projects that I start and stop. Its friends'
 * access is their forever share joined with every live session they are in, each setting at its
 * most capable (the approval cap is resolved per source first). Ends on `stop_session` or when the
 * app quits; an ended one stays, to start again, until deleted.
 */
export interface Session {
  /** Random, stable. */
  id: string;
  /** Trimmed, 1–64 characters. */
  name: string;
  /**
   * Members' friend ids, each once, in no particular order. A removed friend leaves every session.
   * Membership holds for one run: stopping keeps the list (who was in), and starting again invites
   * every member not in `ready` anew, so nobody is let in without saying yes to this run.
   */
  friends: string[];
  /**
   * Members who joined while it was ended (took an invite, or asked to start it and I accepted):
   * they stay in when it starts. Empty while live.
   */
  ready: string[];
  /**
   * Friends invited (`invite_to_session`) who haven't joined yet: it gives them nothing until they
   * join (then they move to `friends`); declining drops them. Never in `friends` too. A friend whose
   * app is too old to know invites never sees one: it stays here until cancelled.
   */
  invited: string[];
  share: Share;
  /** When it went live (unix ms); null while ended. Never survives a restart: every session starts ended. */
  liveSince: number | null;
  /**
   * My dev servers in this session's projects, with whether its friends get each through it. Empty
   * while it is ended: dev servers are looked for only where something is live. Ports shared by hand
   * are not among them.
   */
  devServers: DevServer[];
  /**
   * Its code (`K7QM-2XPD`), the session's own from `create_session` on: the same across stops, starts
   * and restarts (on disk) until `new_session_code`. Whoever enters it (`enter_code`) can ask to
   * join (`knocks`); nothing is shared until I accept. Findable only while the session is live.
   */
  code: string;
  /**
   * The full link (`coop-for-t3code://join/…`), for where the short code can't be looked up. It
   * reaches my app whenever it runs: while the session is ended, a friend's request by it asks me to
   * start it, and someone new is told it is not running (`Joining.status`).
   */
  link: string;
  /**
   * Whether `code` can be found: null while the session is ended (it is not published then). Never
   * `expired` (a session's code has no hour).
   * `collision`: something else answers to this code, by chance all but impossible, so most likely
   * someone who has it interfering. They cannot answer in my name (whoever enters the code checks the
   * answer against it), only keep the code from working; the link still works. Say so plainly and
   * offer `new_session_code`; the app does not replace a code by itself. `collision` and `failed`
   * stay until `new_session_code`, or until the session starts again.
   */
  codeStatus: ShortCodeStatus | null;
}

/** A session of a friend's that I am a member of (their `Session`, as they tell me). */
export interface SessionInfo {
  id: string;
  name: string;
  live: boolean;
  /** When it went live (unix ms, by their clock); null while ended, and from a host too old to say. */
  liveSince: number | null;
}

/** A friend's invite to one of their sessions (their `Session.invited`, as they tell me). */
export interface SessionInvite {
  /** The host. */
  friendId: string;
  sessionId: string;
  sessionName: string;
  live: boolean;
}

/**
 * Someone asking for something: a friend's knock (`knock` on their side), or anyone's request by a
 * code, a friend invite's or a session's. Memory only. Gone when answered (`accept_knock`, `dismiss_knock`), when a newer one
 * from the same asker replaces it, and:
 * - by code: when the asker stops asking (they cancel or quit, or after 10 minutes unanswered), when
 *   the session gets a new code or is deleted or the
 *   invite is used by someone else or cancelled, or expires (they see `declined`), and for someone
 *   new when the session stops (they see `notRunning`);
 * - from a friend: when they are removed, and once sharing answers it: they are in the session it
 *   names while that is live, or, naming none, they gain any live session.
 *
 * By code, at most 8 wait per code, each device may ask a few times a minute, and a code takes
 * 20 people new to me per 10 minutes (a new code starts afresh); past that `enter_code` rejects
 * on the asker's side and nothing shows here. A friend in a live session
 * who asks for it again by its code is let in at once, without a knock; so is a friend who enters my invite.
 */
export interface Knock {
  /** Random, unique. */
  id: string;
  /** A friend, known by their device id; null: someone new, known only by `name`. */
  friendId: string | null;
  /** A friend's name as I know them; otherwise the name they gave (cleaned, at most 64 characters). */
  name: string;
  /**
   * The session of mine they ask for (by its code, or a friend's "ask again" for one they are in),
   * live or ended. null: someone new asks to be friends, or a friend plainly asks for access. Deleting the session turns a
   * friend's knock (not one by code) into a plain ask.
   */
  sessionId: string | null;
  /** A friend's note: cleaned, at most 200 characters (longer ones are cut), may be empty. Empty by code. */
  text: string;
  /**
   * Someone new: 4 digits, the same as their `Joining.check`, drawn fresh for each request from both
   * device ids, the code and a random value from each side, exchanged so that neither side
   * can choose its own after seeing the other's. Someone holding the code and relaying between the
   * asker and me gets matching digits only by a 1 in 10,000 chance per request, and gets few
   * requests. Asking them for it over the channel the code went out on tells two "Lisa"s apart.
   * null for a friend.
   */
  check: string | null;
  /** When it arrived (unix ms). */
  at: number;
}

/** My request by someone's code (`enter_code`), to be friends or to join a session. Memory only: gone on restart. */
export interface Joining {
  /** The host's name as their app gives it. */
  hostName: string;
  /** The host as my friend: if they are one already, and once they accepted. */
  friendId: string | null;
  /** The session I ask to join, by its name as the host's app gives it; null: I ask to be friends. */
  sessionName: string | null;
  /** The 4 digits the host sees beside my name (`Knock.check`); null when the host knows me as a friend. */
  check: string | null;
  /** When I started asking (unix ms). */
  since: number;
  /**
   * `waiting` until the host answers. `accepted`: we are friends now (`friendId` is set), and a
   * session I asked for is among their `theirSessions`; my app adds them to T3 Code by itself (`Friend.inT3Code`).
   * `declined`: the host said no, or the code ended meanwhile (`Knock`). `notRunning`: the
   * session is ended and the host doesn't know me. `timedOut`: no answer in 10 minutes.
   * `unreachable`: the host's app went away while I waited.
   */
  status: "waiting" | "accepted" | "declined" | "notRunning" | "timedOut" | "unreachable";
}

/**
 * What a friend may do in one project. A capability left out of a `set_share_policy` project is
 * off; state always carries every one. `requireApproval` holds `files` and `git` off whatever is
 * stored here (shown, not in force).
 */
export interface ProjectShare extends ProjectAccess {
  chats: ChatScope;
}

/** Mirrors core's `ProjectAccess`. */
export interface ProjectAccess {
  /** The chats level. */
  preset: Preset;
  /** Settle, archive, pin, snooze, tag and reorder chats (the host's sidebar too); delete them. */
  organize: OrganizeAccess;
  /** Write files directly, without the host's agent or approvals. */
  files: boolean;
  /**
   * `local`: commit and branch (T3 reaches no remote; repository hooks run). `localAndPush`: also all
   * that can reach a remote with the host's credentials: push, pull, new worktrees, pull requests.
   */
  git: GitAccess;
}

export type Preset = "readOnly" | "reply" | "replyAndNewChats";

export type OrganizeAccess = "off" | "tidy" | "tidyAndDelete";

export type GitAccess = "off" | "local" | "localAndPush";

/** The sharing sheet's presets, defined only here. Access matching none shows as custom. */
export type Bundle = "readOnly" | "reply" | "replyAndNewChats" | "full";

export const BUNDLES: Record<Bundle, ProjectAccess> = {
  readOnly: { preset: "readOnly", organize: "off", files: false, git: "off" },
  reply: { preset: "reply", organize: "off", files: false, git: "off" },
  replyAndNewChats: { preset: "replyAndNewChats", organize: "off", files: false, git: "off" },
  full: { preset: "replyAndNewChats", organize: "tidyAndDelete", files: true, git: "localAndPush" },
};

export type ChatScope = { type: "all" } | { type: "selected"; threadIds: string[] };

export type TerminalAccess = "off" | "view" | "control";

export interface TunnelPort {
  /** The port on the friend's machine. */
  remotePort: number;
  /**
   * The port it answers on here once opened (`open_port`, or automatically); equals `remotePort` unless
   * that was taken here or is privileged. null while closed: nothing listens here.
   */
  localPort: number | null;
  /**
   * Where it answers once opened, the one to open first; empty while closed. Its name,
   * `http://<project>.<friend>.localhost:<localPort>` (just `<friend>.localhost` without a project), then
   * `http://localhost:<localPort>`. The name reaches the same listener, is a site of its own (apart from
   * `localhost` and other friends) and stays the friend's.
   */
  urls: string[];
  projectTitle: string | null;
  label: string | null;
  /** Why the last connection through the open tunnel failed (e.g. "nothing answers on port 3000"), until one gets through. */
  error: string | null;
}

/** One of my dev servers in a project of a share (a friend's forever share, or a session). */
export interface DevServer {
  port: number;
  projectTitle: string | null;
  label: string | null;
  /**
   * `shared`: they can open it. `withheld`: `shareDevServers` is off. `excluded`: in `excludedPorts`.
   * Debuggers, browser DevTools and T3 Code's own agent processes are never dev servers.
   */
  sharing: "shared" | "withheld" | "excluded";
}

export interface PendingInvite {
  id: string;
  /** When the full link stops working (24 h after creating it). */
  expiresAt: number;
  /** null once the app restarted since: the short code is gone, the full link still works. */
  shortCode: ShortCodeState | null;
  /** The friend who used it; null while it is open. */
  redeemedBy: string | null;
}

export interface ShortCodeState {
  status: ShortCodeStatus;
  /** An hour after creating it, at the latest. */
  expiresAt: number;
}

export type ShortCodeStatus =
  /** Being set up: findable a few seconds from now. */
  | "starting"
  /** Whoever types it finds it. */
  | "ready"
  /** Not published yet, most likely no internet: found on the same network only, until it is. */
  | "unpublished"
  /** An invite's, whose hour is up. */
  | "expired"
  /** Something else answers to this code (see `Session.codeStatus`). */
  | "collision"
  /** Couldn't be set up. */
  | "failed";

/**
 * A just-created invite; `code` and `shortCode` are only ever returned here. Either form works: the
 * short code (`K7QM-2XPD`) leads to the full link (`coop-for-t3code://invite/…`) while this app runs.
 */
export interface CreatedInvite {
  id: string;
  /** The full link. */
  code: string;
  expiresAt: number;
  shortCode: string;
  shortCodeExpiresAt: number;
}

/** One of this computer's T3 Code projects, for the sharing sheet. */
export interface LocalProject {
  id: string;
  title: string;
  /** In T3 Code's id order (it reports no recency yet). Archived ones included. */
  threads: { id: string; title: string; archived: boolean }[];
}

export interface Settings {
  /** null where it isn't offered: an instance on its own data dir (`COOP_DATA_DIR`). */
  startAtLogin: boolean | null;
  /** Self-hosted iroh relay; null uses the default public relays. */
  relayUrl: string | null;
  /** A native notification when a friend starts sharing a dev server. */
  notifyDevServers: boolean;
}

export interface Commands {
  get_state: [undefined, AppState];
  /** First launch and Settings. Trimmed, 1–64 characters. */
  set_display_name: [{ name: string }, void];
  /** A friend invite, for one friend: whoever has it can ask (`knocks`) until I accept someone. */
  create_invite: [undefined, CreatedInvite];
  cancel_invite: [{ id: string }, void];
  /**
   * The one place a code goes in: a friend invite or a session's code, as full link or short code
   * (any case; spaces and dashes ignored); the app tells them apart. A short code nobody answers to
   * rejects after about 15 s of looking; one whose answer isn't what the code was made for (someone
   * else holding it answered, or it was made by an app from before this check: its full link works)
   * is refused. Rejects with why, as is, e.g. on my own invite or session.
   * Resolves once the host's app has my request, to be friends or to join; `AppState.joining` then
   * follows it. Replaces an earlier `joining`, cancelling it if it still waits. Rejects when the host
   * turns it away before asking (too many waiting, asked too often, the code is gone); someone new to
   * a session that is ended resolves into `notRunning`.
   */
  enter_code: [{ code: string }, void];
  /** Stops asking (the host's knock goes), or dismisses a finished request: `joining` is null after. None: no-op. */
  cancel_join: [undefined, void];
  /** Disconnects, forgets them, and stops their local environment. Also takes them out of every session and invite and drops their knock. */
  remove_friend: [{ friendId: string }, void];
  /** Rejects unless the local T3 Code is connected. */
  list_projects: [undefined, LocalProject[]];
  /** Replaces what I share with this friend; takes effect on their side at once. */
  set_share_policy: [{ friendId: string; policy: SharePolicy }, void];
  /**
   * Saves a new session, with a new `code`, and returns its id; with `start` it goes live at once,
   * no friends needed (people can ask by its code). Invites the friends in `invite`
   * (`invite_to_session`). Rejects on a name that is empty or longer than 64 characters once
   * trimmed, and on an id that is not a friend. `share` is read as `set_share_policy` reads a policy.
   */
  create_session: [{ name: string; invite: string[]; share: Share; start: boolean }, string];
  /** Replaces a session's name and share; a live one changes for its friends at once. Rejects on a name as `create_session`. */
  update_session: [{ sessionId: string; name: string; share: Share }, void];
  /**
   * Invites a friend (`Session.invited`): they see it in their `sessionInvites` and become a member
   * only once they join. A member already: no-op. Rejects on an unknown session or someone not a friend.
   */
  invite_to_session: [{ sessionId: string; friendId: string }, void];
  /** Takes a member out (they lose what it gave them at once) or cancels an invite. Neither: no-op. */
  remove_from_session: [{ sessionId: string; friendId: string }, void];
  /** Takes it live (live already: no-op); its code is published again (`codeStatus`). Members not `ready` are invited again. */
  start_session: [{ sessionId: string }, void];
  /**
   * Ends it: its friends lose what only it gave them, at once, and its code is unpublished. Someone
   * new asking for it sees `notRunning`; friends' requests stay (accepting starts it). Ended already: no-op.
   */
  stop_session: [{ sessionId: string }, void];
  /** Stops it if live, and forgets it: requests by its code are declined (see `Knock`). */
  delete_session: [{ sessionId: string }, void];
  /**
   * Replaces its code and link: the old ones stop working at once and requests by them are declined.
   * Live, the new code is published (`codeStatus` from `starting`). Rejects on an unknown session.
   */
  new_session_code: [{ sessionId: string }, void];
  /**
   * Asks a friend for access, with `text` (trimmed, cut to 200 characters, may be empty) and
   * optionally naming one of their sessions I am in (`theirSessions`). Replaces my earlier knock
   * there. Turns `showInT3` on for them, so what they share then shows. Rejects unless they are
   * online, and on a session no longer among their `theirSessions`.
   */
  knock: [{ friendId: string; sessionId?: string; text: string }, void];
  /**
   * Joins a session a friend invites me to (`sessionInvites`): their app makes me a member, so a live
   * one shares with me at once (and they are added to T3 Code as for an accepted join), an ended one
   * once they start it. Turns `showInT3` on for them, as `knock` does. Rejects unless they are
   * online, and on an invite no longer among `sessionInvites`.
   */
  accept_session_invite: [{ friendId: string; sessionId: string }, void];
  /** Declines it; their app drops the invite. Rejects as `accept_session_invite`. */
  decline_session_invite: [{ friendId: string; sessionId: string }, void];
  /**
   * Leaves a friend's session I am in (`theirSessions`): their app takes me out, and what it gave me
   * ends at once. Rejects unless they are online, and on a session no longer among `theirSessions`.
   */
  leave_session: [{ friendId: string; sessionId: string }, void];
  /** Turns `showInT3` on or off; takes effect on their side at once. */
  set_show_in_t3: [{ friendId: string; on: boolean }, void];
  /**
   * Lets them in: someone new becomes my friend (their device remembered, so next time they are one)
   * and a member of the session; a friend becomes a member. Starts the session if it is ended. Their
   * `Joining` turns `accepted`. Rejects on a knock without a session (the UI offers "Share…" there)
   * and on one that is gone (e.g. they stopped asking).
   */
  accept_knock: [{ id: string }, void];
  /** Declines: someone asking by code sees `declined`; a friend's knock just goes. Gone already: no-op. */
  dismiss_knock: [{ id: string }, void];
  /**
   * A one-time `t3code://pair?…` link that pairs this friend's environment into T3 Code, for
   * "Add to T3 Code": also again, and after the app's own one-time attempt (`Friend.inT3Code`).
   */
  create_pair_link: [{ friendId: string }, string];
  /**
   * Starts tunnelling a port the friend shares (once; again keeps it) and opens it in the browser at `url`, one
   * of its `urls`, or at `urls[0]`.
   */
  open_port: [{ friendId: string; remotePort: number; url?: string }, void];
  /** Stops tunnelling it; opening automatically leaves it closed until they share it anew. Closed already: no-op. */
  close_port: [{ friendId: string; remotePort: number }, void];
  /** Turns `autoOpenPorts` on or off; off closes the ports it opened. */
  set_auto_open: [{ friendId: string; on: boolean }, void];
  /** Links their environment for my agents again, also after I removed it in T3 Code; `agentLink` follows. */
  relink_agents: [{ friendId: string }, void];
  /** Rejects where `startAtLogin` is null. */
  set_start_at_login: [{ on: boolean }, void];
  set_notify_dev_servers: [{ on: boolean }, void];
  /** null uses the default relays. Rejects an invalid URL; it comes back normalised (e.g. a trailing `/`). Restarts on a change. */
  set_relay_url: [{ url: string | null }, void];
  /**
   * The latest release's version ("0.2.0") if it is newer than this app, else null, also while that
   * is unknown. Asks GitHub at most once a day (an hour after a failure). Works even when
   * `get_state` rejects.
   */
  check_update: [undefined, string | null];
  quit_app: [undefined, void];
}

export type CommandName = keyof Commands;
export type CommandArgs<C extends CommandName> = Commands[C][0];
export type CommandResult<C extends CommandName> = Commands[C][1];
