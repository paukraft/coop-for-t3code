// Browser-only stand-in for the Tauri backend so `bun run dev` works without Tauri. Error texts,
// sorting and checks follow `src-tauri/src/commands.rs`, `dto.rs` and core.
// URL params shape the starting state:
// ?first=1 (no display name yet)  ?friends=0  ?t3=connecting|notRunning|notInstalled|failed
// ?projects=error  ?dataDir=1 (an instance on its own data dir: no start at login)
// ?crowd=1 (many friends, long names, many ports and projects)  ?load=pending|error
// ?code=starting|unpublished|expired|collision|failed (a new invite's short code stays so)
// ?scode=starting|unpublished|collision|failed (a live session's code stays so; else ready)
// ?agents=notLinked|needsLinkedEnvironments|unsupported|failed|removedByUser (Max's agent link; else linked)
// Sessions: "Game jam" runs, with Max and Jonas invited (?group=1: with Max and Jonas); stopping one gets a knock from a friend in it a few seconds later.
// An online friend I invite joins 5 s later. Starting an ended session invites its last run again (Lisa said yes to the next Portfolio review).
// Max's "cool-game playtest" opens as a guest session; leaving it takes it off. Max invites me to his "Boss fight", which runs.
// Knocking on Max's ended session starts it a moment later.
// Asking to join: Jonas (to start his session), Lisa (plain ask) and Robin (someone new, by code).
// Sam (someone new) asks to be friends by a new invite 8 s after it is made.
// A session created live gets asked for by Sam (someone new) 10 s later, who gives up after a minute.
// Showing Jonas in T3 Code again adds him to T3 Code by itself, once (as core's `offer_pairing`).
// Codes to paste (your own are refused):
// - Friend invites: any `coop-for-t3code://invite/…` (one containing "used" is refused), and any
//   short code starting with a digit, except 0000-0000, which nobody answers to. They are Alex's,
//   and the short code's last character picks the answer as below.
// - Session codes: any `coop-for-t3code://join/…`, and any short code starting with a letter.
//   Starting with M it is Max's (a friend), else Robin's (someone new). Its last character picks the
//   answer: D declined, N not running, T timed out (after 12 s), X unreachable; else accepted after 6 s.
//   Accepted, a host who shared nothing yet shares cool-game and its vite dev server.
// Showing the tab again counts as showing the panel.
// ?name=<display name> (else Pau)
// ?link=1: one of two copies of the app a page runs side by side, as in ?friends=0 with just cool-game,
// and none of the scripted surprises above (no one joins, asks, knocks or answers by themselves).
// The page relays between the two: it listens for `mock:link` on this window and dispatches `mock:peer`
// on it, each a CustomEvent whose detail is one of these.
// - Joining (?peer=<host's name>, else Robin): any short code or join link asks the peer,
//   `mock:link` {type: "ask", code (as typed), name (mine), check}; cancelling it, {type: "cancel"}.
//   `mock:peer` {type: "answer", status: "accepted" | "declined" | "notRunning", sessionName} settles it;
//   accepted, it's in T3 Code within a second. A friend invite's link: nobody answers.
// - Hosting: `mock:peer` {type: "ask", code, name, check} knocks by code on my live session with that
//   code or link (none: `mock:link` {type: "answer", status: "notRunning"}); {type: "cancel"} drops it.
//   Letting them in, `mock:link` {type: "accepted", name, sessionName}; dismissing, {type: "declined", name}.
import type { Backend } from "./api";
import { shortCode } from "./format";
import { BUNDLES } from "./types";
import type {
  AgentLinkStatus,
  AppState,
  CommandArgs,
  CommandName,
  CommandResult,
  DevServer,
  Friend,
  Joining,
  Knock,
  LocalProject,
  LocalT3,
  ProjectShare,
  Session,
  Share,
  SharePolicy,
  ShortCodeStatus,
  TunnelPort,
} from "./types";

const params = new URLSearchParams(location.search);
const link = params.get("link") === "1";
/** In link mode, the host I ask to join (see the header). */
const peer = params.get("peer") ?? "Robin";

/** Opens `url` in a new tab, unless a listener for the cancelable `mock:browse` event (detail: the URL) takes it, as the website's demo does. */
function browse(url: string) {
  if (window.dispatchEvent(new CustomEvent("mock:browse", { detail: url, cancelable: true }))) window.open(url, "_blank", "noopener");
}
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
const minutes = (n: number) => n * 60_000;

const nothing: Share = {
  allProjects: null,
  projects: {},
  requireApproval: false,
  terminal: "off",
  shareDevServers: false,
  extraPorts: [],
  excludedPorts: [],
};
const nothingShared: SharePolicy = { ...nothing, paused: false };

const CHAT_TOPICS = [
  "Fix flaky login test", "Migrate to Vite 8", "Dark mode polish", "Rate limits", "Refactor settings store",
  "Add CSV export", "Investigate memory leak", "Onboarding copy", "Upgrade React", "Speed up CI",
  "Keyboard shortcuts", "Empty states", "Websocket reconnect", "Pagination bug", "Accessibility pass",
];

const COOL_GAME: LocalProject = { id: "p_cool", title: "cool-game", threads: [{ id: "t8", title: "Boss phase two", archived: false }] };

const PROJECTS: LocalProject[] = link ? [COOL_GAME] : [
  {
    id: "p_game",
    title: "pixel-kart",
    threads: [
      { id: "t1", title: "Drift physics feels floaty", archived: false },
      { id: "t2", title: "Add split-screen mode", archived: false },
      { id: "t3", title: "Track editor: snap to grid", archived: false },
      { id: "t4", title: "Fix audio pop on lap finish", archived: true },
    ],
  },
  {
    id: "p_site",
    title: "portfolio",
    threads: [
      { id: "t5", title: "Dark mode for case studies", archived: false },
      { id: "t6", title: "Image lazy loading", archived: true },
    ],
  },
  { id: "p_coop", title: "coop-for-t3code", threads: [{ id: "t7", title: "Tray popover positioning", archived: false }] },
  { id: "p_dots", title: "dotfiles", threads: [] },
  ...(params.get("crowd") ? crowdProjects() : []),
];

/** A real install's worth: ~35 projects, one with 60 chats, and T3 Code's "No project". */
function crowdProjects(): LocalProject[] {
  const chats = (id: string, n: number, archivedEvery = 0) =>
    Array.from({ length: n }, (_, i) => ({
      id: `${id}_t${i}`,
      title: `${CHAT_TOPICS[i % CHAT_TOPICS.length]}${i >= CHAT_TOPICS.length ? ` (${Math.floor(i / CHAT_TOPICS.length) + 1})` : ""}`,
      archived: archivedEvery > 0 && i % archivedEvery === archivedEvery - 1,
    }));
  const titles = [
    "api", "admin-dashboard", "advent-of-code", "billing-service", "blog", "chrome-extension", "cli-tools",
    "design-system", "docs-site", "email-templates", "expo-mobile-app", "feature-flags", "go-playground",
    "homelab", "invoice-generator", "kanban-board", "landing-page", "llm-evals", "marketing-site", "notes-sync",
    "onboarding-flow", "raycast-extensions", "recipe-app", "rust-experiments", "scraper", "slack-bot",
    "t3code", "tauri-starter", "weather-app", "zsh-config",
  ];
  return [
    { id: "p_long", title: "an-unreasonably-long-project-name-for-a-monorepo", threads: chats("p_long", 3) },
    { id: "p_scratch", title: "No project", threads: chats("p_scratch", 12, 4) },
    ...titles.map((title, i) => ({
      id: `p_c${i}`,
      title,
      threads: chats(`p_c${i}`, title === "t3code" ? 60 : (i * 7) % 13, title === "t3code" ? 6 : 5),
    })),
  ];
}

/** Max's agent link, from `?agents=`. */
function agentLink(state: string | null): AgentLinkStatus {
  switch (state) {
    case "notLinked":
    case "needsLinkedEnvironments":
    case "unsupported":
    case "removedByUser":
      return { state };
    case "failed":
      return { state, reason: "Their environment did not answer." };
    default:
      return { state: "linked" };
  }
}

const notLinked: AgentLinkStatus = { state: "notLinked" };

/** My dev servers running right now, by project id. */
const RUNNING: Record<string, Omit<DevServer, "sharing">[]> = {
  p_game: [
    { port: 3000, projectTitle: "pixel-kart", label: "vite" },
    { port: 6006, projectTitle: "pixel-kart", label: "storybook" },
  ],
  p_cool: [{ port: 5173, projectTitle: "cool-game", label: "vite" }],
};

/** As core's `Node::dev_servers`: running in a share's projects, with whether it gives each. */
function devServers(share: Share): DevServer[] {
  const projects = share.allProjects ? Object.keys(RUNNING) : Object.keys(share.projects);
  return projects
    .flatMap((id) => RUNNING[id] ?? [])
    .filter((s) => !share.extraPorts.includes(s.port))
    .map((s) => ({
      ...s,
      sharing: share.excludedPorts.includes(s.port) ? "excluded" : share.shareDevServers ? "shared" : "withheld",
    }));
}

const seedFriends: Friend[] = [
  {
    id: "ep_max",
    name: "Max",
    link: { status: "online", path: { kind: "direct", rttMs: 18 } },
    inT3Code: true,
    share: { ...nothingShared, allProjects: { ...BUNDLES.full }, shareDevServers: true },
    sharedProjects: ["cool-game"],
    sharedPorts: [
      {
        remotePort: 3000,
        localPort: 3001,
        urls: ["http://cool-game.max.localhost:3001", "http://localhost:3001"],
        projectTitle: "cool-game",
        label: "next dev",
        error: null,
      },
      {
        remotePort: 5173,
        localPort: 5173,
        urls: ["http://cool-game.max.localhost:5173", "http://localhost:5173"],
        projectTitle: "cool-game",
        label: "vite",
        error: "nothing answers on port 5173",
      },
      { remotePort: 7777, localPort: null, urls: [], projectTitle: null, label: "Shared port", error: null },
    ],
    autoOpenPorts: false,
    devServers: [],
    agentLink: agentLink(params.get("agents")),
    showInT3: true,
    hidesMine: false,
    theirSessions: [
      { id: "ms_playtest", name: "cool-game playtest", live: true, liveSince: Date.now() - minutes(18) },
      { id: "ms_editor", name: "Level editor", live: false, liveSince: null },
    ],
  },
  {
    id: "ep_jonas",
    name: "Jonas",
    link: { status: "online", path: { kind: "relayed", rttMs: 84 } },
    inT3Code: false,
    share: {
      ...nothingShared,
      requireApproval: true,
      projects: {
        p_game: { ...BUNDLES.reply, organize: "tidy", git: "local", chats: { type: "all" } },
        p_site: { ...BUNDLES.full, chats: { type: "all" } },
      },
    },
    sharedProjects: [],
    sharedPorts: [],
    autoOpenPorts: false,
    devServers: [],
    agentLink: notLinked,
    showInT3: false,
    hidesMine: false,
    theirSessions: [{ id: "js_aoc", name: "Advent of Code", live: false, liveSince: null }],
  },
  {
    id: "ep_lisa",
    name: "Lisa",
    link: { status: "offline" },
    inT3Code: true,
    share: {
      ...nothingShared,
      paused: true,
      projects: { p_site: { ...BUNDLES.readOnly, chats: { type: "selected", threadIds: ["t5"] } } },
    },
    sharedProjects: [],
    sharedPorts: [],
    autoOpenPorts: true,
    devServers: [],
    agentLink: notLinked,
    showInT3: true,
    hidesMine: true,
    theirSessions: [],
  },
  {
    id: "ep_kim",
    name: "Kim",
    link: { status: "removedYou" },
    inT3Code: false,
    share: { ...nothingShared, projects: { p_dots: { ...BUNDLES.readOnly, chats: { type: "all" } } } },
    sharedProjects: [],
    sharedPorts: [],
    autoOpenPorts: false,
    devServers: [],
    agentLink: notLinked,
    showInT3: true,
    hidesMine: false,
    theirSessions: [],
  },
];

/** More friends than fit, with long names and lots of dev servers. */
const crowd: Friend[] = [
  {
    id: "ep_benjamin",
    name: "benjamin",
    link: { status: "online", path: { kind: "direct", rttMs: 6 } },
    inT3Code: true,
    share: nothingShared,
    sharedProjects: ["lighthouse-and-partner"],
    sharedPorts: [3000, 3001, 4000, 5173, 6006, 8080].map((port, i) => ({
      remotePort: port,
      localPort: i < 2 ? port + 1 : null,
      urls: i < 2 ? [`http://lighthouse-and-partner-marketing-site.benjamin.localhost:${port + 1}`, `http://localhost:${port + 1}`] : [],
      projectTitle: i === 5 ? null : "lighthouse-and-partner-marketing-site",
      label: ["next dev", "api", "graphql", "vite", "storybook", "Shared port"][i],
      error: null,
    })),
    autoOpenPorts: false,
    devServers: [],
    agentLink: notLinked,
    showInT3: true,
    hidesMine: false,
    theirSessions: [],
  },
  ...["Maximilian-Alexander von Humboldt", "Ana", "Bo", "Chidi", "Dana"].map(
    (name, i): Friend => ({
      id: `ep_crowd_${i}`,
      name,
      link: i % 2 ? { status: "offline" } : { status: "online", path: i === 2 ? null : { kind: "relayed", rttMs: 120 } },
      inT3Code: i === 0,
      share: i === 0 ? { ...nothingShared, extraPorts: [7777] } : nothingShared,
      sharedProjects: i === 0 ? ["an-unreasonably-long-project-name-for-a-monorepo", "dotfiles"] : [],
      sharedPorts: [],
      autoOpenPorts: false,
      devServers: [],
      agentLink: notLinked,
      showInT3: true,
      hidesMine: false,
      theirSessions: [],
    }),
  ),
];

const chat = (): ProjectShare => ({ ...BUNDLES.replyAndNewChats, chats: { type: "all" } });

const CODE_CHARS = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/** A short code, starting with a letter as a session's does here (see the header). */
function newCode(): Pick<Session, "code" | "link"> {
  const [first, ...rest] = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => CODE_CHARS[b % 32]);
  const code = shortCode(CODE_CHARS[10 + (first.charCodeAt(0) % 22)] + rest.join(""))!;
  const link = `coop-for-t3code://join/${btoa(JSON.stringify({ endpointId: "ep_pau", code })).replace(/=+$/, "")}`;
  return { code, link };
}

/** Mine, mostly one to one: one running, two ended (one customized per project). Device ids as in seedFriends. */
const seedSessions = (): Session[] => [
  {
    id: "s_jam",
    name: "Game jam",
    friends: params.get("group") ? ["ep_max", "ep_jonas"] : ["ep_max"],
    ready: [],
    invited: params.get("group") ? [] : ["ep_jonas"],
    share: { ...nothing, projects: { p_game: chat(), p_site: chat() }, shareDevServers: true },
    liveSince: Date.now() - minutes(42),
    devServers: [],
    code: "GJ4M-7QXR",
    link: "coop-for-t3code://join/eyJlbmRwb2ludElkIjoiZXBfcGF1IiwiY29kZSI6IkdKNE0tN1FYUiJ9",
    codeStatus: (params.get("scode") as ShortCodeStatus | null) ?? "ready",
  },
  {
    id: "s_coop",
    name: "Tray bug hunt",
    friends: ["ep_jonas"],
    ready: [],
    invited: [],
    share: {
      ...nothing,
      projects: {
        p_coop: { ...BUNDLES.full, chats: { type: "all" } },
        p_dots: { ...BUNDLES.readOnly, chats: { type: "all" } },
      },
      requireApproval: true,
      terminal: "view",
      extraPorts: [7777],
    },
    liveSince: null,
    devServers: [],
    ...newCode(),
    codeStatus: null,
  },
  {
    id: "s_review",
    name: "Portfolio review",
    friends: ["ep_lisa"],
    ready: ["ep_lisa"],
    invited: [],
    share: { ...nothing, projects: { p_site: { ...BUNDLES.readOnly, chats: { type: "selected", threadIds: ["t5"] } } } },
    liveSince: null,
    devServers: [],
    ...newCode(),
    codeStatus: null,
  },
];

const seedKnocks = (): Knock[] => [
  { id: "k_robin", friendId: null, name: "Robin", sessionId: "s_jam", text: "", check: "4821", at: Date.now() - minutes(1) },
  {
    id: "k_jonas",
    friendId: "ep_jonas",
    name: "Jonas",
    sessionId: "s_coop",
    text: "Found another repro, can we pick it up again?",
    check: null,
    at: Date.now() - minutes(3),
  },
  { id: "k_lisa", friendId: "ep_lisa", name: "Lisa", sessionId: null, text: "", check: null, at: Date.now() - minutes(26) },
];

/** The people, sessions and asks to start with, as the header's params shape them. */
function seed(): Pick<AppState, "friends" | "sessions" | "sessionInvites" | "knocks"> {
  if (link || params.get("friends") === "0") return { friends: [], sessions: [], sessionInvites: [], knocks: [] };
  return {
    friends: structuredClone(params.get("crowd") ? [...seedFriends, ...crowd] : seedFriends),
    sessions: seedSessions(),
    sessionInvites: [{ friendId: "ep_max", sessionId: "ms_boss", sessionName: "Boss fight", live: true }],
    knocks: seedKnocks(),
  };
}

/** What link mode tells the page (`mock:link`) and hears from it (`mock:peer`): see the header. */
type Ask = { type: "ask"; code: string; name: string; check: string };
type LinkEvent =
  | Ask
  | { type: "cancel" }
  | { type: "accepted"; name: string; sessionName: string }
  | { type: "declined"; name: string }
  | { type: "answer"; status: "notRunning" };
type PeerEvent =
  | Ask
  | { type: "cancel" }
  | { type: "answer"; status: "accepted" | "declined" | "notRunning"; sessionName?: string };

const tell = (detail: LinkEvent) => window.dispatchEvent(new CustomEvent("mock:link", { detail }));

/** In link mode, the device id my peer gets once they let me in. */
const PEER_ID = "ep_peer";

/** Four digits, as both sides derive them. */
const checkNumber = () => String(Math.floor(Math.random() * 10_000)).padStart(4, "0");

/** How my request by a code ends, by the code's last character (see the header). */
const ENDINGS: Record<string, Joining["status"]> = { D: "declined", N: "notRunning", T: "timedOut", X: "unreachable" };
/** When the host's answer comes (ms), by outcome. */
const ANSWER_AFTER: Partial<Record<Joining["status"], number>> = { accepted: 6000, declined: 5000, timedOut: 12_000, unreachable: 4000 };

/** As Rust reads a share: a capability left out is off, and state carries every one. */
function normalized(share: Share): Share {
  const projects = Object.fromEntries(
    Object.entries(share.projects).map(([id, p]) => [id, { ...BUNDLES.readOnly, ...structuredClone(p) }]),
  );
  return {
    allProjects: share.allProjects && { ...BUNDLES.readOnly, ...share.allProjects },
    projects,
    requireApproval: share.requireApproval,
    terminal: share.terminal,
    shareDevServers: share.shareDevServers,
    extraPorts: [...share.extraPorts],
    excludedPorts: [...share.excludedPorts],
  };
}

function localT3(status: string | null): LocalT3 {
  switch (status) {
    case "connecting":
    case "notRunning":
    case "notInstalled":
      return { status };
    case "failed":
      return { status, reason: "T3 Code refused a session: unknown command 'auth'" };
    default:
      return { status: "connected", version: "0.0.21" };
  }
}

/** Live first (latest start first), then ended by name: as core's `Node::sessions` orders them. */
function sortedSessions(sessions: Session[]): Session[] {
  return sessions.sort(
    (a, b) => (b.liveSince ?? 0) - (a.liveSince ?? 0) || a.name.localeCompare(b.name, undefined, { sensitivity: "base" }),
  );
}

/** Online first, then by name: as `dto::app_state` sorts. */
function sorted(friends: Friend[]): Friend[] {
  const key = (f: Friend) => `${f.link.status === "online" ? 0 : 1}${f.name.toLowerCase()}`;
  return friends.sort((a, b) => (key(a) < key(b) ? -1 : key(a) > key(b) ? 1 : 0));
}

export function mockBackend(): Backend {
  const state: AppState = {
    id: "ep_pau",
    displayName: params.get("first") ? null : (params.get("name") ?? "Pau"),
    t3: localT3(params.get("t3")),
    ...seed(),
    invites: [],
    joining: null,
    settings: { startAtLogin: params.get("dataDir") ? null : true, relayUrl: null, notifyDevServers: true },
  };
  const ownInvites = new Set<string>();
  /** The invite each friend request came by, by knock. */
  const byInvite = new Map<string, string>();
  /** Knocks that came by a session's code, rather than from a friend's `knock`. */
  const byCode = new Set(["k_robin"]);
  /** In link mode, the knock my peer's ask made, while open. */
  let peerKnock: string | null = null;
  /** My own request's next step, while one is open. */
  let joinTimer: ReturnType<typeof setTimeout> | undefined;
  /** What a friend shared while I hid them, back once shown again. */
  const hidden = new Map<string, { projects: string[]; ports: TunnelPort[] }>();
  /** Per friend: ports the user closed (auto-open leaves them alone) and ports auto-open opened. */
  const closed = new Map<string, Set<number>>();
  const autoOpened = new Map<string, Set<number>>();
  const setOf = (map: Map<string, Set<number>>, id: string) => {
    if (!map.has(id)) map.set(id, new Set());
    return map.get(id)!;
  };

  const snapshot = (): AppState => {
    const copy = structuredClone(state);
    for (const f of copy.friends) f.devServers = f.share.paused || f.hidesMine ? [] : devServers(f.share);
    for (const s of copy.sessions) s.devServers = s.liveSince === null ? [] : devServers(s.share);
    sorted(copy.friends);
    sortedSessions(copy.sessions);
    return copy;
  };
  const listeners = new Set<(s: AppState) => void>();
  const emit = () => listeners.forEach((cb) => cb(snapshot()));
  const panelListeners = new Set<() => void>();
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") panelListeners.forEach((cb) => cb());
  });
  const gone = "That friend is no longer in your list";
  const friend = (id: string) => {
    const f = state.friends.find((x) => x.id === id);
    if (!f) throw gone;
    return f;
  };
  /** As `online_friend` in commands.rs. */
  const onlineFriend = (id: string) => {
    const f = friend(id);
    if (f.link.status === "removedYou") throw `${f.name} removed you as a friend`;
    if (f.link.status !== "online") throw `${f.name} is offline`;
    return f;
  };
  const session = (id: string) => {
    const s = state.sessions.find((x) => x.id === id);
    if (!s) throw "That session is gone";
    return s;
  };
  /** As core checks a session's fields. */
  const sessionFields = (name: string, share: Share) => {
    const trimmed = name.trim();
    if (!trimmed || trimmed.length > 64) throw "Give the session a name of up to 64 characters";
    return { name: trimmed, share: normalized(share) };
  };
  /** `friendId` invited to `s`: an online one joins a few seconds later. */
  const invite = (s: Session, friendId: string) => {
    const f = friend(friendId);
    if (s.friends.includes(friendId) || s.invited.includes(friendId)) return;
    s.invited.push(friendId);
    if (link) return;
    setTimeout(() => {
      if (!s.invited.includes(friendId) || f.link.status !== "online") return;
      admit(s, friendId);
      if (s.liveSince !== null) state.knocks = state.knocks.filter((k) => !answeredBy(s, k));
      emit();
    }, 5000);
  };
  /** A member now, invited or not: of this run, or while ended, of the next. */
  const admit = (s: Session, friendId: string) => {
    s.invited = s.invited.filter((id) => id !== friendId);
    if (!s.friends.includes(friendId)) s.friends.push(friendId);
    if (s.liveSince === null && !s.ready.includes(friendId)) s.ready.push(friendId);
  };
  /** `friendId` out of `s`, a member or invited. */
  const out = (s: Session, friendId: string) => {
    s.friends = s.friends.filter((id) => id !== friendId);
    s.ready = s.ready.filter((id) => id !== friendId);
    s.invited = s.invited.filter((id) => id !== friendId);
  };
  /** The invite `friendId` sends me to `sessionId`, taken off the list. */
  const takeInvite = (friendId: string, sessionId: string) => {
    const f = onlineFriend(friendId);
    const i = state.sessionInvites.find((x) => x.friendId === friendId && x.sessionId === sessionId);
    if (!i) throw "That session is gone";
    state.sessionInvites = state.sessionInvites.filter((x) => x !== i);
    return { f, i };
  };
  /** Its code findable a moment from now (in link mode at once, so a demo needn't wait), unless it changed or the session stopped meanwhile. */
  const publish = (s: Session) => {
    s.codeStatus = "starting";
    const code = s.code;
    const status = (params.get("scode") ?? "ready") as ShortCodeStatus;
    if (status === "starting") return;
    setTimeout(() => {
      if (s.liveSince === null || s.code !== code) return;
      s.codeStatus = status;
      emit();
    }, link ? 300 : 2500);
  };
  /** A friend's knock that sharing answers once `s` is live: one for `s`, or a plain ask. */
  const answeredBy = (s: Session, k: Knock) =>
    k.friendId !== null && s.friends.includes(k.friendId) && !byCode.has(k.id) && (k.sessionId === null || k.sessionId === s.id);
  /** Live now, its code published, the last run invited again but who said yes since; friends' knocks it answers go. */
  const goLive = (s: Session) => {
    if (s.liveSince !== null) return;
    publish(s);
    s.liveSince = Date.now();
    const again = s.friends.filter((id) => !s.ready.includes(id));
    s.friends = s.ready;
    s.ready = [];
    for (const id of again) invite(s, id);
    state.knocks = state.knocks.filter((k) => !answeredBy(s, k) && !(k.friendId && again.includes(k.friendId) && k.sessionId === s.id));
  };
  /** Requests by `s`'s code that end, e.g. it got a new code: the askers are told. */
  const turnAway = (s: Session, which: (k: Knock) => boolean = () => true) =>
    (state.knocks = state.knocks.filter((k) => !(k.sessionId === s.id && byCode.has(k.id) && which(k))));
  /** Someone new asks by a code: for `s`, or with null to be friends. */
  const askedByCode = (s: Session | null, name: string, check: string) => {
    const k: Knock = { id: `k_${crypto.randomUUID()}`, friendId: null, name, sessionId: s?.id ?? null, text: "", check, at: Date.now() };
    byCode.add(k.id);
    state.knocks = [k, ...state.knocks];
    return k;
  };
  /** Someone new asks for `s` by its code, and gives up after `patience` ms unanswered. */
  const strangerAsks = (s: Session, name: string, patience: number) => {
    const k = askedByCode(s, name, checkNumber());
    emit();
    setTimeout(() => {
      state.knocks = state.knocks.filter((x) => x.id !== k.id);
      emit();
    }, patience);
  };
  const addFriend = (name: string, id = `ep_${name.toLowerCase()}_${Date.now()}`) => {
    const f: Friend = {
      id,
      name,
      link: { status: "online", path: null },
      inT3Code: false,
      share: nothingShared,
      sharedProjects: [],
      sharedPorts: [],
      autoOpenPorts: false,
      devServers: [],
      agentLink: notLinked,
      showInT3: true,
      hidesMine: false,
      theirSessions: [],
    };
    state.friends = [...state.friends, f];
    emit();
    // the first path measurement arrives a moment later
    setTimeout(() => {
      f.link = { status: "online", path: { kind: "direct", rttMs: 24 } };
      emit();
    }, 1500);
    return f;
  };

  const handlers: { [C in CommandName]: (args: CommandArgs<C>) => Promise<CommandResult<C>> } = {
    async get_state() {
      if (params.get("load") === "pending") return new Promise<never>(() => {});
      if (params.get("load") === "error") throw "Couldn't open the data folder: permission denied";
      return snapshot();
    },

    async set_display_name({ name }) {
      const trimmed = name.trim();
      if (!trimmed) throw "Pick a name your friends will recognise";
      state.displayName = trimmed;
      emit();
    },

    async create_invite() {
      await wait(30);
      const id = crypto.randomUUID();
      const expiresAt = Date.now() + minutes(24 * 60);
      const shortCodeExpiresAt = Date.now() + minutes(60);
      state.invites = [...state.invites, { id, expiresAt, shortCode: { status: "starting", expiresAt: shortCodeExpiresAt }, redeemedBy: null }];
      emit();
      // published a few seconds later
      const status = (params.get("code") ?? "ready") as ShortCodeStatus;
      setTimeout(() => {
        const invite = state.invites.find((i) => i.id === id);
        if (!invite?.shortCode) return;
        invite.shortCode = { ...invite.shortCode, status };
        emit();
      }, status === "starting" ? 0 : 3500);
      // someone asks by it a little later
      if (!link)
        setTimeout(() => {
          if (!state.invites.some((i) => i.id === id)) return;
          byInvite.set(askedByCode(null, "Sam", checkNumber()).id, id);
          emit();
        }, 8000);
      const payload = btoa(JSON.stringify({ endpointId: "ep_pau", name: state.displayName, nonce: id, v: 1 }));
      const code = `coop-for-t3code://invite/${payload.replace(/=+$/, "")}`;
      const random = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => CODE_CHARS[b % 32]).join("");
      const short = shortCode(random)!;
      ownInvites.add(code);
      ownInvites.add(short);
      return { id, code, expiresAt, shortCode: short, shortCodeExpiresAt };
    },

    async cancel_invite({ id }) {
      state.invites = state.invites.filter((i) => i.id !== id);
      state.knocks = state.knocks.filter((k) => byInvite.get(k.id) !== id);
      emit();
    },

    async enter_code({ code }) {
      const trimmed = code.trim();
      const short = shortCode(trimmed);
      const sessionLink = trimmed.startsWith("coop-for-t3code://join/");
      if (!short && !sessionLink && !trimmed.startsWith("coop-for-t3code://invite/"))
        throw "That isn't a code. Codes look like K7QM-2XPD; links start with coop-for-t3code://.";
      if (ownInvites.has(short ?? trimmed)) throw "That's your own invite. Send it to a friend instead.";
      if (state.sessions.some((s) => s.code === short || s.link === trimmed))
        throw "That's your own session's code. Send it to whoever should join.";
      const nobody = "Nobody answers to this code. Check it for typos and that their app is open, or ask them for the full link.";
      await wait(1400);
      if (link) {
        if (!short && !sessionLink) throw nobody;
        askPeer(short ?? trimmed);
        return;
      }
      if (short === "0000-0000") throw nobody;
      if (trimmed.includes("used")) throw "That code no longer works: it was used, cancelled or replaced, or has expired. Ask for a new one.";
      ask(short ?? "", sessionLink || /^[A-Z]/.test(short ?? ""));
    },

    async cancel_join() {
      clearTimeout(joinTimer);
      if (link && state.joining?.status === "waiting") tell({ type: "cancel" });
      state.joining = null;
      emit();
    },

    async remove_friend({ friendId }) {
      friend(friendId);
      await wait(300);
      state.friends = state.friends.filter((f) => f.id !== friendId);
      state.invites = state.invites.filter((i) => i.redeemedBy !== friendId);
      for (const s of state.sessions) {
        out(s, friendId);
      }
      state.sessionInvites = state.sessionInvites.filter((i) => i.friendId !== friendId);
      state.knocks = state.knocks.filter((k) => k.friendId !== friendId);
      emit();
    },

    async list_projects() {
      await wait(250);
      switch (state.t3.status) {
        case "connecting":
          throw "Still connecting to T3 Code. Try again in a moment.";
        case "notRunning":
          throw "T3 Code isn't running. Open it and try again.";
        case "notInstalled":
          throw "T3 Code isn't installed on this computer.";
        case "failed":
          throw `Couldn't connect to T3 Code: ${state.t3.reason}`;
      }
      if (params.get("projects") === "error") throw "T3 Code is not connected";
      return structuredClone(PROJECTS);
    },

    async set_share_policy({ friendId, policy }) {
      friend(friendId).share = { ...normalized(policy), paused: policy.paused };
      emit();
    },

    async create_session({ name, invite: toInvite, share, start }) {
      toInvite.forEach(friend);
      const s: Session = {
        id: `s_${crypto.randomUUID()}`,
        ...sessionFields(name, share),
        friends: [],
        ready: [],
        invited: [],
        liveSince: null,
        devServers: [],
        ...newCode(),
        codeStatus: null,
      };
      state.sessions = [...state.sessions, s];
      toInvite.forEach((id) => invite(s, id));
      if (start) {
        goLive(s);
        // the code was handed out: someone new asks, and gives up after a minute
        if (!link) setTimeout(() => s.liveSince !== null && strangerAsks(s, "Sam", 60_000), 10_000);
      }
      emit();
      return s.id;
    },

    async update_session({ sessionId, name, share }) {
      Object.assign(session(sessionId), sessionFields(name, share));
      emit();
    },

    async invite_to_session({ sessionId, friendId }) {
      invite(session(sessionId), friendId);
      emit();
    },

    async remove_from_session({ sessionId, friendId }) {
      out(session(sessionId), friendId);
      emit();
    },

    async start_session({ sessionId }) {
      goLive(session(sessionId));
      emit();
    },

    async stop_session({ sessionId }) {
      const s = session(sessionId);
      if (s.liveSince === null) return;
      s.liveSince = null;
      s.codeStatus = null;
      turnAway(s, (k) => k.friendId === null);
      emit();
      // someone in it asks to keep going
      const asker = state.friends.find((f) => s.friends.includes(f.id) && f.link.status === "online");
      if (!asker || link) return;
      setTimeout(() => {
        if (!state.sessions.includes(s) || s.liveSince !== null) return;
        const knock: Knock = {
          id: `k_${crypto.randomUUID()}`,
          friendId: asker.id,
          name: asker.name,
          sessionId: s.id,
          text: "Can we keep going?",
          check: null,
          at: Date.now(),
        };
        state.knocks = [knock, ...state.knocks.filter((k) => k.friendId !== asker.id)];
        emit();
      }, 6000);
    },

    async delete_session({ sessionId }) {
      turnAway(session(sessionId));
      state.sessions = state.sessions.filter((s) => s.id !== sessionId);
      state.knocks = state.knocks.map((k) => (k.sessionId === sessionId ? { ...k, sessionId: null } : k));
      emit();
    },

    async new_session_code({ sessionId }) {
      const s = session(sessionId);
      Object.assign(s, newCode());
      turnAway(s);
      if (s.liveSince !== null) publish(s);
      emit();
    },

    async knock({ friendId, sessionId }) {
      const f = onlineFriend(friendId);
      const theirs = sessionId === undefined ? undefined : f.theirSessions.find((s) => s.id === sessionId);
      if (sessionId !== undefined && !theirs) throw "That session is gone";
      f.showInT3 = true;
      emit();
      // they start it a moment later
      if (theirs && !link)
        setTimeout(() => {
          theirs.live = true;
          theirs.liveSince = Date.now();
          emit();
          offerPairing(f);
        }, 4000);
    },

    async accept_knock({ id }) {
      const k = state.knocks.find((x) => x.id === id);
      if (!k) throw "They stopped asking";
      const invite = state.invites.find((i) => i.id === byInvite.get(id));
      if (invite) {
        Object.assign(invite, { redeemedBy: addFriend(k.name).id, shortCode: null });
        state.knocks = state.knocks.filter((x) => byInvite.get(x.id) !== invite.id);
        emit();
        return;
      }
      if (k.sessionId === null) throw `${k.name} didn't ask for a session. Share something with them instead.`;
      const s = session(k.sessionId);
      const asker = k.friendId ?? addFriend(k.name).id;
      admit(s, asker);
      state.knocks = state.knocks.filter((x) => x.id !== id);
      goLive(s);
      emit();
      if (id === peerKnock) {
        peerKnock = null;
        tell({ type: "accepted", name: k.name, sessionName: s.name });
      }
    },

    async accept_session_invite({ friendId, sessionId }) {
      const { f, i } = takeInvite(friendId, sessionId);
      f.theirSessions.push({ id: i.sessionId, name: i.sessionName, live: i.live, liveSince: i.live ? Date.now() : null });
      f.showInT3 = true;
      emit();
      offerPairing(f);
    },

    async decline_session_invite({ friendId, sessionId }) {
      takeInvite(friendId, sessionId);
      emit();
    },

    async leave_session({ friendId, sessionId }) {
      const f = onlineFriend(friendId);
      if (!f.theirSessions.some((s) => s.id === sessionId)) throw "That session is gone";
      f.theirSessions = f.theirSessions.filter((s) => s.id !== sessionId);
      emit();
    },

    async dismiss_knock({ id }) {
      const k = state.knocks.find((x) => x.id === id);
      state.knocks = state.knocks.filter((x) => x !== k);
      emit();
      if (k && id === peerKnock) {
        peerKnock = null;
        tell({ type: "declined", name: k.name });
      }
    },

    async set_show_in_t3({ friendId, on }) {
      const f = friend(friendId);
      f.showInT3 = on;
      if (!on) {
        hidden.set(f.id, { projects: f.sharedProjects, ports: f.sharedPorts });
        f.sharedProjects = [];
        f.sharedPorts = [];
      } else {
        const back = hidden.get(f.id);
        hidden.delete(f.id);
        f.sharedProjects = back?.projects ?? (f.id === "ep_jonas" ? ["dotfiles", "advent-of-code"] : []);
        f.sharedPorts = back?.ports ?? [];
      }
      emit();
      if (on) offerPairing(f);
    },

    async create_pair_link({ friendId }) {
      const f = onlineFriend(friendId);
      confirmPairing(f);
      return `t3code://pair?pairingUrl=${encodeURIComponent(`http://localhost:41${friendId.length}0/pair#token=mock`)}`;
    },

    async open_port({ friendId, remotePort, url }) {
      const f = onlineFriend(friendId);
      const port = f.sharedPorts.find((p) => p.remotePort === remotePort);
      if (!port) throw `${f.name} stopped sharing :${remotePort}`;
      setOf(closed, f.id).delete(remotePort);
      setOf(autoOpened, f.id).delete(remotePort);
      listen(f, port);
      emit();
      const target = url === undefined ? port.urls[0] : port.urls.find((u) => u === url);
      if (target === undefined) throw `:${remotePort} isn't open here anymore`;
      browse(target);
    },

    async close_port({ friendId, remotePort }) {
      const f = friend(friendId);
      const port = f.sharedPorts.find((p) => p.remotePort === remotePort);
      if (!port || port.localPort === null) return;
      Object.assign(port, { localPort: null, urls: [], error: null });
      setOf(closed, f.id).add(remotePort);
      setOf(autoOpened, f.id).delete(remotePort);
      emit();
    },

    async set_auto_open({ friendId, on }) {
      const f = friend(friendId);
      f.autoOpenPorts = on;
      const auto = setOf(autoOpened, f.id);
      for (const p of f.sharedPorts) {
        if (on && p.localPort === null && !setOf(closed, f.id).has(p.remotePort)) {
          listen(f, p);
          auto.add(p.remotePort);
        } else if (!on && auto.has(p.remotePort)) {
          Object.assign(p, { localPort: null, urls: [], error: null });
        }
      }
      if (!on) auto.clear();
      emit();
    },

    async relink_agents({ friendId }) {
      const f = friend(friendId);
      f.agentLink = notLinked;
      emit();
      linkAgents(f);
    },

    async set_start_at_login({ on }) {
      if (state.settings.startAtLogin === null) throw "Start at login isn't available for this instance";
      state.settings.startAtLogin = on;
      emit();
    },

    async set_notify_dev_servers({ on }) {
      state.settings.notifyDevServers = on;
      emit();
    },

    async set_relay_url({ url }) {
      if (url !== null && !/^https?:\/\/[^\s/]+/.test(url)) throw "Relay URL must look like https://relay.example.com";
      // RelayUrl normalises, e.g. adds a trailing slash
      state.settings.relayUrl = url === null ? null : new URL(url).href;
      emit();
    },

    async check_update() {
      return params.get("update");
    },

    async quit_app() {
      console.info("[mock] quit_app");
    },
  };

  /** T3 Code's dialog gets accepted a moment later, and the agent link follows (both quicker in link mode). */
  function confirmPairing(f: Friend) {
    setTimeout(() => {
      f.inT3Code = true;
      emit();
      linkAgents(f);
    }, link ? 800 : 2500);
  }

  /** As core's `offer_pairing`: once ever per friend, the app opens T3 Code's pairing by itself. */
  const pairingOffered = new Set<string>();
  function offerPairing(f: Friend) {
    const shares = f.sharedProjects.length > 0 || f.theirSessions.some((s) => s.live);
    const due = shares && !f.inT3Code && f.showInT3 && f.link.status === "online" && state.t3.status === "connected";
    if (!due || pairingOffered.has(f.id)) return;
    pairingOffered.add(f.id);
    console.info(`[mock] would open T3 Code to add ${f.name}, with a notification`);
    confirmPairing(f);
  }

  /** My request by a code (empty for a link), a session's or to be friends: its host and how it ends, as the header says. */
  function ask(code: string, toJoin: boolean) {
    clearTimeout(joinTimer);
    const max = state.friends.find((f) => f.id === "ep_max");
    const host = toJoin && code.startsWith("M") && max ? max : null;
    const stranger = toJoin ? "Robin" : "Alex";
    const hostId = host?.id ?? `ep_${stranger.toLowerCase()}_${Date.now()}`;
    const ending = ENDINGS[code.slice(-1)] ?? "accepted";
    // a friend is never told it isn't running (the host is asked to start it), nor who asks to be friends
    const outcome = (host || !toJoin) && ending === "notRunning" ? "accepted" : ending;
    const j: Joining = {
      hostName: host?.name ?? stranger,
      friendId: host?.id ?? null,
      sessionName: !toJoin ? null : host ? "Level editor" : "Game night",
      check: host ? null : checkNumber(),
      since: Date.now(),
      status: outcome === "notRunning" ? outcome : "waiting",
    };
    state.joining = j;
    emit();
    if (j.status === "waiting") joinTimer = setTimeout(() => answered(j, outcome, hostId), ANSWER_AFTER[outcome]);
  }

  /** Link mode's request by a session's code or link: the page takes it to my peer, and brings back the answer. */
  function askPeer(code: string) {
    clearTimeout(joinTimer);
    const check = checkNumber();
    // the session's name comes with the answer
    state.joining = { hostName: peer, friendId: null, sessionName: "their session", check, since: Date.now(), status: "waiting" };
    emit();
    tell({ type: "ask", code, name: state.displayName ?? "", check });
  }

  /** Link mode: my peer, through the page, as the header says. */
  function heard(e: PeerEvent) {
    switch (e.type) {
      case "ask": {
        const short = shortCode(e.code);
        const s = state.sessions.find((x) => x.liveSince !== null && (x.code === short || x.link === e.code));
        if (!s) {
          tell({ type: "answer", status: "notRunning" });
          return;
        }
        state.knocks = state.knocks.filter((x) => x.id !== peerKnock);
        peerKnock = askedByCode(s, e.name, e.check).id;
        emit();
        return;
      }
      case "cancel":
        state.knocks = state.knocks.filter((x) => x.id !== peerKnock);
        peerKnock = null;
        emit();
        return;
      case "answer":
        if (state.joining?.status !== "waiting") return;
        if (e.sessionName) state.joining.sessionName = e.sessionName;
        answered(state.joining, e.status, PEER_ID);
    }
  }
  if (link) window.addEventListener("mock:peer", (e) => heard((e as CustomEvent<PeerEvent>).detail));

  function answered(j: Joining, status: Joining["status"], hostId: string) {
    if (state.joining !== j) return;
    if (status === "accepted") {
      const f = state.friends.find((x) => x.id === hostId) ?? addFriend(j.hostName, hostId);
      if (j.sessionName === null) {
        state.joining = { ...j, friendId: f.id, status };
        emit();
        return;
      }
      const theirs = f.theirSessions.find((s) => s.name === j.sessionName);
      if (theirs) Object.assign(theirs, { live: true, liveSince: Date.now() });
      else f.theirSessions.push({ id: `rs_${hostId}`, name: j.sessionName, live: true, liveSince: Date.now() });
      // what the session gives me, for a host who shared nothing before: their game and its dev server
      if (!f.sharedProjects.length) {
        f.sharedProjects = ["cool-game"];
        f.sharedPorts = [{ remotePort: 5173, localPort: null, urls: [], projectTitle: "cool-game", label: "vite", error: null }];
      }
      state.joining = { ...j, friendId: f.id, status };
      emit();
      offerPairing(f);
      return;
    }
    state.joining = { ...j, status };
    emit();
  }

  /** As core links: a moment later, once they are in T3 Code and online. */
  function linkAgents(f: Friend) {
    setTimeout(() => {
      if (!f.inT3Code || f.link.status !== "online" || f.agentLink.state !== "notLinked") return;
      f.agentLink = { state: "linked" };
      emit();
    }, link ? 200 : 1500);
  }

  /** Pretends the same number is taken here for anything but the usual dev ports. */
  function listen(f: Friend, port: TunnelPort) {
    const local = (port.localPort ??= port.remotePort < 6000 ? port.remotePort : port.remotePort + 1);
    const label = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
    const host = [port.projectTitle, f.name].filter((t) => t !== null).map(label).filter(Boolean).join(".");
    port.urls = [`http://${host}.localhost:${local}`, `http://localhost:${local}`];
  }

  // live RTT jitter on online friends
  setInterval(() => {
    for (const f of state.friends) {
      if (f.link.status !== "online" || !f.link.path) continue;
      const { kind, rttMs } = f.link.path;
      const base = kind === "direct" ? 18 : 84;
      f.link = { status: "online", path: { kind, rttMs: Math.max(1, Math.round(base + (rttMs - base) * 0.5 + (Math.random() - 0.5) * 8)) } };
    }
    emit();
  }, 2000);

  return {
    async call(cmd, args) {
      await wait(80);
      return (handlers[cmd] as (a: typeof args) => Promise<never>)(args);
    },
    onStateChanged(cb) {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    onPanelShown(cb) {
      panelListeners.add(cb);
      return () => panelListeners.delete(cb);
    },
    async openUrl(url) {
      if (url.startsWith("t3code:")) console.info("[mock] would open T3 Code:", url);
      else browse(url);
    },
    copyText: (text) => navigator.clipboard.writeText(text),
    pasteText: () => navigator.clipboard.readText(),
  };
}
