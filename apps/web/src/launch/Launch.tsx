// The launch video, one 1280 × 720 frame, drawn from the time alone. Two people, your friend and you,
// each with a half of the screen, their own T3 Code and their own projects. Your friend shares one,
// cool-game, with a code; it shows up in your list, you take turns prompting in its chat, then you open
// the game from your friend's dev server (DevServer.tsx). Red outlines and arrows (Mark.tsx) say where to look.
// Their faces carry it: they press the buttons by jumping on them, and end as Co-op's logo.
// launch.html plays it; with ?film it waits for scripts/launch.ts to step it.
import { Fragment, useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from "react";
import icon from "@coop-for-t3code/desktop/icon.svg";
import { Avatar, toneOf } from "@coop-for-t3code/desktop/components/ui/Avatar";
import { answerAt, doneAt, guestScene, hostScene, TURNS, type Chat } from "../chat";
import { T3Frame, type Scene, type SceneThread } from "../T3Frame";
import { Direct } from "../Direct";
import { AppleMark, LinuxMark, T3CodeMark, WindowsMark } from "../logos";
import { FRIEND, YOU } from "../people";
import { DEV, DevMarks, DevServer, SIDES, SLAMS } from "./DevServer";
import { boxOf, Mark, type Rect } from "./Mark";
import { clamp, inOut, mix, ramp, spring, typed } from "./motion";

declare global {
  interface Window {
    /** `seek` resolves once the frame at `t` is drawn */
    launch?: { length: number; seek(t: number): Promise<void> };
  }
}

// ── the timeline, in seconds ──────────────────────────
/** Their two T3 Codes, the code, the shared project, the chat in it, the dev server, the laptops, the logo. */
const APART = 1.1;
const JOIN = 3.3;
const SHARED = JOIN + 3.2;
const CHAT = SHARED + 2.9;
const GAME = CHAT + 8.4;
const DIRECT = GAME + DEV.end;
const END = DIRECT + 2.3;
const LENGTH = END + 3.5;

/** Your friend starts the session, its code crosses to you, you join with it, they let you in. */
const STARTS = JOIN + 0.8;
const CODE_CROSSES = STARTS + 0.55;
const JOINS = CODE_CROSSES + 1.15;
const ACCEPTS = JOINS + 0.6;
/** An arrow leaves the shared project in your friend's list, and it shows up in yours. */
const ARROW = SHARED + 0.6;
const ARRIVES = ARROW + 0.5;

/** Each turn of the chat: typed from, typed by, sent. The last is the dev server's. */
const PLAYED = [
  { from: CHAT + 0.8, to: CHAT + 1.7, sent: CHAT + 1.85 },
  { from: CHAT + 4.65, to: CHAT + 5.4, sent: CHAT + 5.55 },
  { from: GAME + DEV.prompt[0], to: GAME + DEV.prompt[1], sent: GAME + DEV.sent },
];
/** How much faster than on the site the agent works, and then, slower so it's seen in both, answers. */
const WORKS = 3;
const STREAMS = 1.2;
/** How long a turn's work takes. */
const working = (turn: number) => answerAt(turn) / 1000 / WORKS;
/** ms of a turn played, `s` seconds after it's sent. */
const elapsed = (turn: number, s: number) =>
  s < working(turn) ? s * 1000 * WORKS : answerAt(turn) + (s - working(turn)) * 1000 * STREAMS;
/** When a turn's answer is all in. */
const answered = (turn: number) => PLAYED[turn].sent + working(turn) + (doneAt(turn) - answerAt(turn)) / 1000 / STREAMS;

// ── the faces ─────────────────────────────────────────
type Who = "friend" | "you";
const SEED: Record<Who, string> = { friend: FRIEND, you: YOU };
const WHOSE: Record<Who, string> = { friend: "Your friend's", you: "Your" };
const FACE = 78;

/** A jump: when it starts, how long it takes, how high it goes, and where the feet land (the middle of them). */
interface Hop {
  at: number;
  time: number;
  high: number;
  x: number;
  y: number;
}
/** How far in from their window's outer edge they stand: your friend's left, your right. */
const IN = 64;
const corner = (who: Who, on: { top: number; left: Record<Who, number>; width: number }) => ({
  x: who === "friend" ? on.left.friend + IN : on.left.you + on.width - IN,
  y: on.top,
});
/** Where the faces stand: the headline, the windows' tops, then the terminal's and the browser's, the lids', and the logo's squares. */
const HEAD_Y = 296;
const WINDOW = { top: 200, left: { friend: 28, you: 648 }, width: 604 };
/** Co-op's cards for the code: their button, top right, and the keycaps under it. */
const CARD = { top: 400, left: { friend: 40, you: 680 }, width: 560 };
const BUTTON = { top: CARD.top + 24, right: 24, width: 168 };
const onButton = (who: Who) => ({ x: CARD.left[who] + CARD.width - BUTTON.right - BUTTON.width / 2, y: BUTTON.top });
const CODE = "K7QM2XPD";
/** A keycap's left edge on its card: two groups of four. */
const capLeft = (i: number) => 34 + i * 60 + (i >= 4 ? 18 : 0);
const CAP_TOP = 102;
const LID_Y = 292;
const LOGO = { x: 640, y: 196, size: 236 };
/** A point of the logo's own 1024 drawing, on the frame. */
const onLogo = (x: number, y: number) => ({
  x: LOGO.x + ((x - 512) / 1024) * LOGO.size,
  y: LOGO.y + ((y - 512) / 1024) * LOGO.size,
});

/** Each slam throws you up: it's your game. */
const slams: Hop[] = SLAMS.map((at) => ({ at: GAME + at, time: 0.42, high: 34, ...corner("you", SIDES) }));

/** A jump that lands at `lands`. */
const press = (who: Who, lands: number, time: number, high: number): Hop => ({ at: lands - time, time, high, ...onButton(who) });

const HOPS: Record<Who, Hop[]> = {
  friend: [
    { at: -1, time: 0.1, high: 0, x: 152, y: HEAD_Y },
    { at: 0.2, time: 0.45, high: 60, x: 152, y: HEAD_Y },
    { at: APART, time: 0.75, high: 120, ...corner("friend", WINDOW) },
    press("friend", STARTS, 0.5, 60),
    press("friend", ACCEPTS, 0.4, 90),
    { at: SHARED, time: 0.5, high: 60, ...corner("friend", WINDOW) },
    { at: GAME, time: 0.5, high: 40, ...corner("friend", SIDES) },
    { at: DIRECT, time: 0.6, high: 16, x: 330, y: LID_Y },
    { at: END, time: 0.75, high: 120, ...onLogo(612, 681) },
  ],
  you: [
    { at: -1, time: 0.1, high: 0, x: 1010, y: HEAD_Y },
    { at: 0.5, time: 0.45, high: 60, x: 1010, y: HEAD_Y },
    { at: APART + 0.12, time: 0.75, high: 120, ...corner("you", WINDOW) },
    press("you", JOINS, 0.5, 60),
    { at: SHARED, time: 0.5, high: 60, ...corner("you", WINDOW) },
    { at: GAME + 0.25, time: 0.5, high: 40, ...corner("you", SIDES) },
    ...slams,
    { at: DIRECT + 0.1, time: 0.6, high: 16, x: 950, y: LID_Y },
    { at: END + 0.1, time: 0.75, high: 170, ...onLogo(385, 655) },
  ],
};
/** When both have landed as the logo, and when it takes their place. */
const LANDED = END + 0.85;
const SIGNED = LANDED + 0.45;

function standing(who: Who, t: number) {
  const hops = HOPS[who];
  const n = hops.filter((h) => h.at <= t).length - 1;
  const hop = hops[n];
  const from = hops[n - 1] ?? hop;
  const k = clamp((t - hop.at) / hop.time);
  const landed = t - hop.at - hop.time;
  const air = k < 1 ? 4 * k * (1 - k) : 0;
  // squashed as it lands, then it wobbles back; stretched on the way
  const squash = landed >= 0 && hop.high ? 0.26 * Math.exp(-9 * landed) * Math.cos(24 * landed) : 0;
  return { x: mix(from.x, hop.x, k), y: mix(from.y, hop.y, k) - air * hop.high, tall: 1 - squash + 0.1 * air };
}

const typing = (t: number) => PLAYED.findIndex((p) => t >= p.from && t < p.sent);

function Face({ who, t }: { who: Who; t: number }) {
  const box = useRef<HTMLDivElement>(null);
  const me = standing(who, t);
  const other = standing(who === "you" ? "friend" : "you", t);
  const turn = TURNS[typing(t)];
  const types = turn && (turn.by === "guest") === (who === "you");
  // a little nod per key
  const nod = types ? Math.abs(Math.sin(t * 24)) * 5 : 0;

  // down at what's happening below while the windows are up, else at each other
  useLayoutEffect(() => {
    const below = t > CHAT && t < DIRECT;
    const dx = Math.sign(other.x - me.x) * (below ? 1.5 : 2.6);
    box.current!.querySelector<SVGElement>(".avatar-eyes")!.style.translate = `${dx}px ${below ? 2.6 : 0}px`;
  });

  const style: CSSProperties = {
    translate: `${me.x - FACE / 2}px ${me.y - FACE - nod}px`,
    scale: `${2 - me.tall} ${me.tall}`,
    opacity: 1 - ramp(t, SIGNED, 0.25),
    zIndex: who === "friend" ? 31 : 30,
  };
  return (
    <div ref={box} className="face" style={style}>
      <Avatar seed={SEED[who]} size="lg" />
    </div>
  );
}

// ── what they stand on ────────────────────────────────

/** A line over the scene, in word by word and out at once. */
function Caption({ t, from, to, children }: { t: number; from: number; to: number; children: string }) {
  if (t < from || t > to + 0.25) return null;
  const out = ramp(t, to, 0.25);
  return (
    <p className="caption display" style={{ opacity: 1 - out, translate: `0 ${-18 * out}px` }}>
      {children.split(" ").map((word, i) => {
        const k = spring(t, from + i * 0.055);
        return (
          <span key={i} style={{ opacity: clamp(k * 2), translate: `0 ${(1 - k) * 34}px` }}>
            {word}
          </span>
        );
      })}
    </p>
  );
}

function Name({ who, t }: { who: Who; t: number }) {
  // beside the face's spot, not the face: it stays put while the face is thrown up
  const k = ramp(t, GAME, 0.4);
  const [on, next] = [corner(who, WINDOW), corner(who, SIDES)];
  const beside = FACE / 2 + 14;
  const x = mix(on.x, next.x, k) + (who === "friend" ? beside : -beside);
  return (
    <p
      className={`name is-${who} display tone-${toneOf(SEED[who])}`}
      style={{ opacity: ramp(t, APART + 0.8, 0.25) * (1 - ramp(t, DIRECT - 0.1, 0.2)), left: x, top: mix(on.y, next.y, k) - 48 }}
    >
      {WHOSE[who]} {t < GAME ? "T3 Code" : "laptop"}
    </p>
  );
}

/** How far each half has opened, off to its own side, for the laptops behind. */
const opened = (who: Who, t: number) => (who === "friend" ? -1 : 1) * 660 * ramp(t, DIRECT, 0.6);

/** What each has of their own, next to cool-game. */
const FRIENDS: SceneThread[] = [
  { id: "invoice", projectId: "client-work", title: "Fix the invoice totals", branch: "main", age: "1h", provider: "claudeAgent" },
  { id: "backups", projectId: "homelab", title: "Back up the NAS every night", branch: "main", age: "2d", provider: "codex" },
];
const FRIENDS_PROJECTS = ["client-work", "homelab"].map((name) => ({ id: name, name, path: `~/code/${name}`, icon: { kind: "auto" as const } }));
/** One chat of cool-game is enough for its place in a list. */
const brief = (scene: Scene): Scene => ({ ...scene, threads: scene.threads.filter((th) => th.projectId !== "cool-game" || th.id === "boss") });

/** Whose computer the shared chat runs on, as your T3 Code names it. */
const HOST = "Your friend";

function scenes(t: number): Record<Who, Scene> {
  const sent = PLAYED.filter((p) => t >= p.sent).length;
  const chat: Chat = { sent, elapsed: sent ? elapsed(sent - 1, t - PLAYED[sent - 1].sent) : 0 };
  const now = typing(t);
  const turn = TURNS[now];
  const draft = turn ? typed(turn.prompt, t, PLAYED[now].from, PLAYED[now].to) : "";
  const friend = brief(hostScene(chat, turn?.by === "host" ? draft : ""));
  // cool-game shows up in your list first; its chat opens as the camera goes to it
  const own = guestScene(chat, false, "", HOST);
  const you = brief(guestScene(chat, t >= ARRIVES, turn?.by === "guest" ? draft : "", HOST));
  return {
    friend: { ...friend, projects: [...friend.projects, ...FRIENDS_PROJECTS], threads: [...friend.threads, ...FRIENDS] },
    you: t < CHAT ? { ...you, open: own.open } : you,
  };
}

/** T3 Code's window in its half: first its list, large, then the chat beside it. */
const LIST = { x: 28, scale: 1.2 };
const TALK = { x: -282, scale: 1 };
/** One person's half of the screen, in their colour, and their T3 Code on it. */
function Half({ who, t, scene }: { who: Who; t: number; scene: Scene }) {
  const box = useRef<HTMLDivElement>(null);
  // your friend's is dark, yours light: two people's own setups
  useLayoutEffect(() => {
    if (who === "friend") box.current!.querySelector("iframe")?.contentDocument?.documentElement.classList.add("dark");
  });
  const k = ramp(t, CHAT, 0.7);
  const up = spring(t, APART + (who === "you" ? 0.12 : 0));
  const style: CSSProperties = {
    top: WINDOW.top,
    left: mix(LIST.x, TALK.x, k),
    translate: `0 ${(1 - up + ramp(t, GAME, 0.5)) * 600}px`,
    scale: String(mix(LIST.scale, TALK.scale, k)),
  };
  return (
    <div ref={box} className={`half is-${who} tone-${toneOf(SEED[who])}`} style={{ translate: `${opened(who, t)}px 0` }}>
      <div className="window" style={style}>
        <T3Frame scene={scene} onSend={() => {}} />
        <div className="dim" style={{ opacity: ramp(t, JOIN, 0.3) * (1 - ramp(t, SHARED - 0.1, 0.3)) }} />
      </div>
    </div>
  );
}

/** Co-op on each side: your friend's session and its code, your slots for it. The faces press the button. */
function Card({ who, t }: { who: Who; t: number }) {
  if (t < JOIN || t > SHARED + 0.5) return null;
  const pressed = who === "friend" ? [STARTS, ACCEPTS] : [JOINS];
  const down = pressed.some((at) => t >= at && t < at + 0.14);
  const knocks = t >= JOINS + 0.1;
  const full = t >= CODE_CROSSES + 0.85;
  const [title, label, live] =
    who === "you"
      ? ["Join session", t < JOINS + 0.14 ? "Join" : "Asking…", full && t < JOINS + 0.14]
      : knocks
        ? ["Join request", "Accept", true]
        : ["Share cool-game", t < STARTS + 0.14 ? "Start" : "Live", t < STARTS + 0.14];
  const style: CSSProperties = {
    top: CARD.top,
    left: CARD.left[who],
    width: CARD.width,
    translate: `0 ${(1 - spring(t, JOIN + (who === "you" ? 0.1 : 0))) * 340 + ramp(t, SHARED, 0.4) * 400}px`,
  };
  return (
    <div className="join" style={style}>
      <div className="join-head">
        <img src={icon} alt="" width={44} height={44} />
        <span className="display">{title}</span>
      </div>
      <span
        className={`join-button ${live ? "is-live" : ""}`}
        style={{ top: BUTTON.top - CARD.top, right: BUTTON.right, width: BUTTON.width, translate: `0 ${down ? 5 : 0}px` }}
      >
        {label}
      </span>
      {[...CODE].map((_, i) => (
        <span key={i} className="slot" style={{ left: capLeft(i), top: CAP_TOP }} />
      ))}
      {who === "friend" &&
        [...CODE].map((c, i) => (
          <span key={i} className="cap" style={{ left: capLeft(i), top: CAP_TOP, scale: String(spring(t, STARTS + 0.05 + i * 0.03)) }}>
            {c}
          </span>
        ))}
    </div>
  );
}

/** The code's keycaps, hopping from your friend's card into yours: the last first, so they spread out. */
function Crossing({ t }: { t: number }) {
  if (t < CODE_CROSSES || t > SHARED + 0.5) return null;
  return [...CODE].map((c, i) => {
    const at = CODE_CROSSES + (CODE.length - 1 - i) * 0.05;
    const k = clamp((t - at) / 0.5);
    if (!k) return null;
    const x = mix(CARD.left.friend, CARD.left.you, k) + capLeft(i);
    const y = CARD.top + CAP_TOP - 4 * k * (1 - k) * (150 + (i % 3) * 26) + ramp(t, SHARED, 0.4) * 400;
    return (
      <span key={i} className="cap is-crossing" style={{ translate: `${x}px ${y}px`, rotate: `${inOut(k) * 360}deg` }}>
        {c}
      </span>
    );
  });
}

// ── what to look at ───────────────────────────────────

/** In someone's T3 Code. */
const inT3 = (who: Who, selector: string) =>
  [...(document.querySelector<HTMLIFrameElement>(`.half.is-${who} iframe`)?.contentDocument?.querySelectorAll(selector) ?? [])];
const row = (who: Who) => () => boxOf(inT3(who, '[data-mock-thread="boss"]')[0]);
const composer = (who: Who) => () => boxOf(inT3(who, "[data-chat-composer-surface]")[0]);
/** Where the agent answers: under the last prompt, down to the composer. */
const answer = (who: Who) => (): Rect | null => {
  const prompt = boxOf(inT3(who, '[data-message-role="user"] .rounded-2xl').pop());
  const below = composer(who)();
  if (!prompt || !below) return null;
  const top = prompt.y + prompt.h + 14;
  return { x: below.x, y: top, w: below.w, h: below.y - 16 - top };
};

function Marks({ t }: { t: number }) {
  return (
    <>
      {/* the project in your friend's list, and the same one showing up in yours */}
      <Mark
        t={t}
        from={SHARED + 0.3}
        to={CHAT - 0.1}
        find={row("friend")}
        pad={0}
        arrowAt={ARROW}
        arrow={(r) => ({ tail: { x: r.x + r.w + 14, y: r.y + 34 }, tip: { x: r.x + 640 - 18, y: r.y + 34 }, bend: 60 })}
      />
      <Mark t={t} from={ARRIVES + 0.05} to={CHAT - 0.1} find={row("you")} pad={0} />

      {/* each turn: who types, then the answer streaming into both */}
      {[0, 1].map((i) => {
        const { from, sent } = PLAYED[i];
        return (
          <Fragment key={i}>
            <Mark
              t={t}
              from={from - 0.2}
              to={sent}
              find={composer(TURNS[i].by === "host" ? "friend" : "you")}
              arrow={(r) => ({ tail: { x: r.x + r.w - 36, y: r.y + 64 }, tip: { x: r.x + r.w - 170, y: r.y + 32 }, bend: 18 })}
            />
            {(["friend", "you"] as const).map((who) => (
              <Mark
                key={who}
                t={t}
                from={sent + 0.4}
                to={answered(i) + 0.1}
                find={answer(who)}
                arrow={(r) => ({ tail: { x: r.x + 24, y: r.y - 66 }, tip: { x: r.x + 92, y: r.y - 14 }, bend: -20 })}
              />
            ))}
          </Fragment>
        );
      })}
    </>
  );
}

function T3Code() {
  return (
    <span className="t3-name" role="img" aria-label="T3 Code">
      <T3CodeMark aria-hidden />
      Code
    </span>
  );
}

function Signed({ t }: { t: number }) {
  if (t < END) return null;
  const tile = spring(t, LANDED - 0.5);
  const at: CSSProperties = { left: LOGO.x, top: LOGO.y, width: LOGO.size, height: LOGO.size };
  const rise = (after: number): CSSProperties => {
    const k = spring(t, SIGNED + after);
    return { opacity: clamp(k * 2), translate: `0 ${(1 - k) * 30}px` };
  };
  return (
    <div className="signed">
      {/* the logo's tile for the faces to land on, then the logo */}
      <svg className="signed-logo" viewBox="0 0 1024 1024" style={{ ...at, scale: String(tile) }} aria-hidden>
        <rect x="100" y="100" width="824" height="824" rx="185" fill="#1c1b20" />
      </svg>
      <img className="signed-logo" src={icon} alt="" style={{ ...at, opacity: ramp(t, SIGNED, 0.25) }} />
      <p className="signed-name display" style={rise(0.1)}>
        Co-op for <T3Code />
      </p>
      <p className="signed-line" style={rise(0.2)}>
        Share projects, live agents, and dev servers.
      </p>
      <p className="signed-url mono" style={rise(0.32)}>
        coop-for-t3code.paukraft.com
      </p>
      <p className="signed-free mono" style={rise(0.42)}>
        Free and open source
        <AppleMark aria-hidden />
        <WindowsMark aria-hidden />
        <LinuxMark aria-hidden />
      </p>
      <p className="signed-note" style={rise(0.5)}>
        Not affiliated with or endorsed by T3 Code.
      </p>
    </div>
  );
}

export function Launch() {
  // an object, so seeking to where it already is draws too
  const [{ t, drawn }, setFrame] = useState<{ t: number; drawn?: () => void }>({ t: 0 });
  useLayoutEffect(() => drawn?.(), [drawn]);

  useEffect(() => {
    window.launch = { length: LENGTH, seek: (to) => new Promise((drawn) => setFrame({ t: to, drawn })) };
    if (new URLSearchParams(location.search).has("film")) return;
    const start = performance.now();
    let frame = requestAnimationFrame(function play(now) {
      setFrame({ t: Math.max(0, (now - start) / 1000) % LENGTH });
      frame = requestAnimationFrame(play);
    });
    return () => cancelAnimationFrame(frame);
  }, []);

  const gone = ramp(t, APART - 0.05, 0.35);
  const { friend, you } = scenes(t);
  return (
    <div className="launch">
      {/* its own clock starts as it mounts: early, so your prompt is on its way as the halves open */}
      {t > DIRECT - 1.2 && t < END + 0.5 && (
        <div className="direct" style={{ opacity: 1 - ramp(t, END, 0.35) }}>
          <Direct faces={false} />
        </div>
      )}
      <Half who="friend" t={t} scene={friend} />
      <Half who="you" t={t} scene={you} />

      <div className="headline" style={{ opacity: 1 - gone, translate: `0 ${-60 * gone}px` }}>
        <h1 className="display">
          Multiplayer for <T3Code />
        </h1>
        <p className="headline-brand">
          <img src={icon} alt="" width={44} height={44} />
          <span className="display">Co-op for T3 Code</span>
        </p>
      </div>

      <Card who="friend" t={t} />
      <Card who="you" t={t} />
      <Crossing t={t} />
      <DevServer t={t - GAME} opened={ramp(t, DIRECT, 0.6)} />

      <Caption t={t} from={APART + 0.3} to={JOIN - 0.1}>
        Two people. Two T3 Codes.
      </Caption>
      <Caption t={t} from={JOIN + 0.15} to={SHARED - 0.1}>
        Share one project with a code.
      </Caption>
      <Caption t={t} from={SHARED + 0.15} to={CHAT - 0.1}>
        Now cool-game is in both.
      </Caption>
      <Caption t={t} from={CHAT + 0.15} to={PLAYED[0].sent}>
        You write a prompt.
      </Caption>
      <Caption t={t} from={PLAYED[0].sent + 0.25} to={PLAYED[1].from - 0.45}>
        It streams to both, live.
      </Caption>
      <Caption t={t} from={PLAYED[1].from - 0.2} to={PLAYED[1].sent}>
        Then your friend writes one.
      </Caption>
      <Caption t={t} from={PLAYED[1].sent + 0.25} to={GAME - 0.1}>
        Still in sync.
      </Caption>
      <Caption t={t} from={GAME + 0.15} to={GAME + DEV.tunnel - 0.25}>
        Your friend runs a dev server.
      </Caption>
      <Caption t={t} from={GAME + DEV.tunnel} to={GAME + DEV.change - 0.25}>
        It's tunneled to your localhost.
      </Caption>
      <Caption t={t} from={GAME + DEV.change} to={DIRECT - 0.1}>
        Edit the code, see it live.
      </Caption>
      <Caption t={t} from={DIRECT + 0.25} to={END - 0.1}>
        Peer to peer. End-to-end encrypted.
      </Caption>

      <Signed t={t} />
      <Name who="friend" t={t} />
      <Name who="you" t={t} />
      <Face who="friend" t={t} />
      <Face who="you" t={t} />
      <Marks t={t} />
      <DevMarks t={t - GAME} />
    </div>
  );
}
