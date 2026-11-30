// What the one sharing decides, a tile per thing: the app's own control, and what it means for your
// friend: which projects they see, whether they can prompt, approvals, terminal, dev
// servers, git, and stopping it all.
import { useEffect, useState, type ReactNode } from "react";
import { Segmented, Switch, type Choice } from "@coop-for-t3code/desktop/components/ui/choice";
import { Avatar } from "@coop-for-t3code/desktop/components/ui/Avatar";
import { FRIEND } from "./people";

function Tile({ title, text, wide = false, children }: { title: string; text: string; wide?: boolean; children: ReactNode }) {
  return (
    <article className={`tile${wide ? " is-wide" : ""}`}>
      <div className="tile-stage">{children}</div>
      <h3 className="display">{title}</h3>
      <p className="tile-text">{text}</p>
    </article>
  );
}

/* ── projects ─────────────────────────────────────── */

const PROJECTS = ["cool-game", "portfolio", "dotfiles", "client-work"];

function Projects() {
  const [on, setOn] = useState<string[]>(["cool-game"]);
  const flip = (p: string) => setOn((was) => (was.includes(p) ? was.filter((x) => x !== p) : [...was, p]));
  return (
    <Tile wide title="Pick the projects" text="Share one project, a few, or a single chat. The rest stays invisible.">
      <div className="pick">
        {PROJECTS.map((p) => (
          <button key={p} type="button" className="pick-chip" aria-pressed={on.includes(p)} onClick={() => flip(p)}>
            <span className="pick-box" aria-hidden />
            {p}
          </button>
        ))}
      </div>
      <p className="tile-note">
        <Avatar seed={FRIEND} size="xs" />
        {on.length === 0 ? "Your friend sees nothing" : `Your friend sees ${on.join(", ")}`}
      </p>
    </Tile>
  );
}

/* ── chats ────────────────────────────────────────── */

type Level = "read" | "reply" | "full";
const LEVELS: Choice<Level>[] = [
  { value: "read", label: "Watch" },
  { value: "reply", label: "Reply" },
  { value: "full", label: "New chats" },
];
const COMPOSER: Record<Level, string> = {
  read: "Your friend watches, can't send",
  reply: "Your friend prompts in your chats",
  full: "Your friend prompts, and starts new chats",
};

function Chats() {
  const [level, setLevel] = useState<Level>("reply");
  return (
    <Tile title="Watch or help" text="Let them only watch your agents, or prompt them too.">
      <Segmented label="Chat access" value={level} options={LEVELS} onChange={setLevel} />
      <p className={`composer${level === "read" ? " is-off" : ""}`}>
        <Avatar seed={FRIEND} size="xs" />
        {COMPOSER[level]}
      </p>
    </Tile>
  );
}

/* ── approvals ────────────────────────────────────── */

function Approvals() {
  const [on, setOn] = useState(true);
  return (
    <Tile title="Approve each run" text="Their prompts wait for your OK before the agent acts.">
      <div className="tile-row">
        <span>Ask me first</span>
        <Switch label="Ask me first" checked={on} onChange={setOn} />
      </div>
      {on ? (
        <div className="ask">
          <span className="mono">npm test</span>
          <span className="ask-btns">
            <span className="ask-no">Deny</span>
            <span className="ask-yes">Approve</span>
          </span>
        </div>
      ) : (
        <p className="tile-quiet">Runs like your own prompts</p>
      )}
    </Tile>
  );
}

/* ── terminal ─────────────────────────────────────── */

type Terminal = "off" | "view" | "control";
const TERMINAL: Choice<Terminal>[] = [
  { value: "off", label: "Off" },
  { value: "view", label: "View" },
  { value: "control", label: "Control", risky: true },
];
const TERMINAL_TEXT: Record<Terminal, string> = {
  off: "Hidden from your friend",
  view: "Your friend watches, can't type",
  control: "Your friend types, it runs on your laptop",
};

function Term() {
  const [t, setT] = useState<Terminal>("off");
  return (
    <Tile title="Terminal" text="Off by default. Hand over the keyboard only if you want to.">
      <Segmented label="Terminal" value={t} options={TERMINAL} onChange={setT} />
      <p className={`term mono is-${t}`}>
        <span>$ npm run dev</span>
        {TERMINAL_TEXT[t]}
      </p>
    </Tile>
  );
}

/* ── dev servers ──────────────────────────────────── */

function Ports() {
  const [on, setOn] = useState(true);
  return (
    <Tile title="Dev servers" text="Your localhost opens in their browser, as if it were theirs.">
      <div className="tile-row">
        <span>Share dev servers</span>
        <Switch label="Share dev servers" checked={on} onChange={setOn} />
      </div>
      <p className={`port mono${on ? "" : " is-off"}`}>
        <span>localhost:5173</span>
        <span className="port-open">{on ? "Open" : "Not shared"}</span>
      </p>
    </Tile>
  );
}

/* ── git ──────────────────────────────────────────── */

type Git = "off" | "local" | "push";
const GIT: Choice<Git>[] = [
  { value: "off", label: "Off" },
  { value: "local", label: "Commit" },
  { value: "push", label: "Push" },
];
const GIT_TEXT: Record<Git, string> = {
  off: "Your friend can't touch git",
  local: "Your friend commits and branches locally",
  push: "Your friend commits and pushes",
};

function GitAccess() {
  const [g, setG] = useState<Git>("off");
  return (
    <Tile title="Git" text="Commits and pushes stay yours unless you say so.">
      <Segmented label="Git" value={g} options={GIT} onChange={setG} />
      <p className="tile-quiet">{GIT_TEXT[g]}</p>
    </Tile>
  );
}

/* ── stop ─────────────────────────────────────────── */

/** How long the session has run when the page shows it, in s. */
const RUNNING = 24 * 60 + 13;

function Stop() {
  const [live, setLive] = useState(true);
  const [secs, setSecs] = useState(RUNNING);

  useEffect(() => {
    if (!live) return;
    const id = setInterval(() => setSecs((s) => s + 1), 1000);
    return () => clearInterval(id);
  }, [live]);

  return (
    <Tile wide title="Stop anytime" text="End the session and their access ends with it. Your chats stay on your laptop.">
      <div className={`session${live ? "" : " is-ended"}`}>
        <Avatar seed={FRIEND} size="sm" presence={live ? "online" : "offline"} />
        <div className="session-body">
          <p className="session-name">Game night</p>
          <p className="tile-quiet">{live ? "Your friend is in" : "Your friend's access ended"}</p>
        </div>
        <span className="session-time mono">
          {live ? `${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, "0")}` : "–"}
        </span>
        {live ? (
          <button type="button" className="btn btn-key" onClick={() => setLive(false)}>
            Stop
          </button>
        ) : (
          <button
            type="button"
            className="btn btn-signal"
            onClick={() => {
              setSecs(0);
              setLive(true);
            }}
          >
            Start again
          </button>
        )}
      </div>
    </Tile>
  );
}

export function Control() {
  return (
    <div
      className="tiles"
      data-ai-content="Everything is off until the sharer turns it on. Per friend and per project, down to one chat: watch only, reply, or start new chats; approve each agent run; terminal off, view or control; dev servers; git off, commit or push. Stopping the session ends access right away."
    >
      <Projects />
      <Chats />
      <Approvals />
      <Term />
      <Ports />
      <GitAccess />
      <Stop />
    </div>
  );
}
