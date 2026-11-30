// Two people, two laptops, each with T3 Code (a mock built from T3 Code's own source) and the real
// Co-op app on its mock backend, dropping down from a menu bar. Just what Co-op does: Robin starts a
// session sharing cool-game and reads Max its code; Max joins with it; Robin lets Max in; Robin's
// chats show up in Max's T3 Code; they take turns prompting in one, each answer streaming into
// both; then Robin runs the game's dev server and plays it, Max opens it through Co-op, and the same
// localhost:5173 runs on both laptops, tunneled from Robin's to Max's. The page
// carries what the two apps would say to each other over the network (the mock's link mode), and
// does the chores that tell nothing (opening the project list, naming the session, opening the join
// form) by itself.
// It plays at a pace you can follow: a note at the cursor says what happens, the one not acting fades back,
// the cursor rests on each click before making it (click it yourself to go sooner), and the
// moments that matter hold still with what changed ringed.
import { useCallback, useEffect, useRef, useState } from "react";
import icon from "@coop-for-t3code/desktop/icon.svg";
import type { Backend } from "@coop-for-t3code/desktop/api";
import type { AppState } from "@coop-for-t3code/desktop/types";
import { Avatar, toneOf } from "@coop-for-t3code/desktop/components/ui/Avatar";
import { guestScene, hostScene, TURNS, useChat, type By } from "./chat";
import { Game } from "./Game";
import { T3Frame, type SceneTerminal } from "./T3Frame";

const HOST = "Robin";
const GUEST = "Max";
type Side = "host" | "guest";

const CHAPTERS = ["Robin shares", "Max joins", "Both build", "Play it"];

/** Robin's dev server: the command, and where it serves. */
const DEV_COMMAND = "bun run dev";
const DEV_URL = "localhost:5173";
/** Robin's side of it: not started, the command going in, serving, open in Robin's browser, looked at. */
type Dev = "off" | "typing" | "serving" | "local" | "seen";

/** What Robin calls the session. */
const SESSION = "Game night";

/** One person's Co-op: its window and backend, once loaded. */
interface Coop {
  win: Window;
  backend: Backend;
}

/** Where things are: either app, either T3 Code, or the page around them. */
interface Docs {
  host: Document | undefined;
  guest: Document | undefined;
  hostT3: Document | undefined;
  guestT3: Document | undefined;
  page: HTMLElement;
}

type Find = (docs: Docs) => Element | null | undefined;

/** One beat of the story. */
interface Beat {
  chapter: number;
  /** what happens, said above the laptops */
  caption: string;
  /** whose laptop to watch */
  side: Side | "both";
  /** what the cursor points at, and the point of its box the tip goes to */
  find: Find;
  x: number;
  y: number;
  /** a click on it moves things on */
  click?: boolean;
  /** what to ring, each the union of its parts; the click's target if not given */
  rings?: Find[][];
  /** the round is over */
  done?: boolean;
}

/** A button in an app, by its accessible name. */
const button = (doc: Document | undefined, name: string | ((n: string) => boolean)) =>
  [...(doc?.querySelectorAll("button") ?? [])].find((b) => {
    const n = (b.getAttribute("aria-label") ?? b.textContent ?? "").trim();
    return typeof name === "string" ? n === name : name(n);
  });

/** `value` into an app's input, past React's own value setter, so the input event reaches its onChange. */
const typeInto = (input: HTMLInputElement, value: string) => {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
};

const plain = (code: string) => code.replace(/[^0-9A-Z]/gi, "").toUpperCase();
const tray: (side: Side) => Find =
  (side) =>
  ({ page }) =>
    page.querySelector(`[data-side="${side}"] .desk-tray`);
const thread: (t3: "hostT3" | "guestT3", id: string) => Find = (t3, id) => (docs) => docs[t3]?.querySelector(`[data-mock-thread="${id}"]`);
const canvas: (t3: "hostT3" | "guestT3") => Find = (t3) => (docs) => docs[t3]?.querySelector("[data-chat-canvas]");

interface Progress {
  host: AppState | null;
  guest: AppState | null;
  open: Record<Side, boolean>;
  /** the turn to send next, if one is up, and how much of its prompt is typed */
  next: (typeof TURNS)[number] | null;
  draft: string;
  /** the turn being answered: who sent it */
  answering: By | null;
  shared: boolean;
  codeSeen: boolean;
  shareSeen: boolean;
  /** all turns answered */
  talked: boolean;
  dev: Dev;
  /** Robin's dev server opened on Max's laptop, at this address */
  browsed: string | null;
  /** and watched a while */
  played: boolean;
}

/** What happens now: the first of these the page shows. */
function beatsOf({ host, guest, open, next, draft, answering, shared, codeSeen, shareSeen, talked, dev, browsed, played }: Progress): Beat[] {
  const both = [[canvas("hostT3")], [canvas("guestT3")]];
  const browser: (side: Side) => Find = (side) => ({ page }) => page.querySelector(`[data-side="${side}"] .browser`);
  const browsers = [[browser("host")], [browser("guest")]];
  const tunnel: Find = ({ page }) => page.querySelector(".tunnel-label");
  if (played) return [{ chapter: 4, caption: "One dev server, open on two laptops, nothing in between", side: "both", find: tunnel, x: 0.5, y: 1, rings: browsers, done: true }];
  if (browsed) return [{ chapter: 4, caption: "Co-op tunnels Robin's :5173 to Max's localhost, peer to peer", side: "both", find: tunnel, x: 0.5, y: 1, rings: browsers }];
  if (talked && dev !== "seen") {
    if (dev === "local") return [{ chapter: 4, caption: "Robin plays it at localhost:5173", side: "host", find: ({ page }) => page.querySelector('[data-side="host"] .browser-url'), x: 0.3, y: 0.9, rings: [[browser("host")]] }];
    const terminal: Find = ({ hostT3 }) => hostT3?.querySelector("[data-mock-terminal]");
    return dev === "off" ? [] : [{ chapter: 4, caption: "Robin starts the game's dev server", side: "host", find: terminal, x: 0.6, y: 0.8, rings: [[terminal]] }];
  }
  if (talked) {
    const caption = "Max opens Robin's dev server, from Co-op";
    // Robin's session, as Max's app names it
    const theirs = guest?.friends[0]?.theirSessions.find((t) => t.live)?.name;
    if (!open.guest) return [{ chapter: 4, caption, side: "guest", find: tray("guest"), x: 0.5, y: 0.7, click: true }];
    return [
      { chapter: 4, caption, side: "guest", find: ({ guest }) => button(guest, (n) => n.startsWith("Open cool-game")), x: 0.5, y: 0.75, click: true },
      { chapter: 4, caption, side: "guest", find: ({ guest: doc }) => button(doc, theirs ?? SESSION), x: 0.3, y: 0.7, click: true },
    ];
  }
  // the answer streams into both, pointed at in the window of the one who didn't ask
  if (answering)
    return [
      {
        chapter: 3,
        caption: answering === "guest" ? "The answer streams into both T3 Codes, live" : "Max watches Robin's turn stream in too",
        side: "both",
        find: canvas(answering === "guest" ? "hostT3" : "guestT3"),
        x: 0.5,
        y: 0.6,
        rings: both,
      },
    ];
  if (shared && !open.guest) {
    if (!shareSeen) {
      const cards = [thread("guestT3", "boss"), thread("guestT3", "jump"), thread("guestT3", "font")];
      return [{ chapter: 3, caption: "Robin's chats are now in Max's own T3 Code", side: "guest", find: cards[0], x: 0.7, y: 0.6, rings: [cards] }];
    }
    if (!next) return [];
    const t3 = next.by === "host" ? "hostT3" : "guestT3";
    const composer: Find = (docs) => docs[t3]?.querySelector("[data-chat-composer-stack]");
    const caption = next.by === "host" ? "Robin prompts too, in the same chat" : next === TURNS[0] ? "Max prompts Robin's agent" : "Max keeps going";
    return draft === next.prompt
      ? [{ chapter: 3, caption, side: next.by, find: (docs) => docs[t3]?.querySelector('button[type="submit"]'), x: 0.5, y: 0.6, click: true }]
      : [{ chapter: 3, caption, side: next.by, find: composer, x: 0.2, y: 0.35, rings: [[composer]] }];
  }
  if (host?.knocks.length) return [{ chapter: 2, caption: "Robin lets Max in", side: "host", find: ({ host }) => button(host, "Accept"), x: 0.5, y: 0.7, click: true }];
  const status = guest?.joining?.status;
  if (status === "waiting" || status === "accepted")
    return [{ chapter: 2, caption: status === "waiting" ? "Max asks to join" : "Max is in", side: "guest", find: ({ guest }) => guest?.querySelector(".join-title"), x: 0.5, y: 1 }];
  const live = host?.sessions.find((s) => s.liveSince !== null);
  if (!live) {
    const pick = "Robin picks what to share";
    return [
      { chapter: 1, caption: "Robin starts it", side: "host", find: ({ host }) => [button(host, "Start")].find((b) => b && !b.disabled), x: 0.5, y: 0.7, click: true },
      {
        chapter: 1,
        caption: pick,
        side: "host",
        find: ({ host }) => [...(host?.querySelectorAll('[role="option"]') ?? [])].find((o) => o.textContent?.trim().startsWith("cool-game")),
        x: 0.3,
        y: 0.6,
        click: true,
      },
      { chapter: 1, caption: pick, side: "host", find: ({ host }) => button(host, (n) => n.startsWith("Choose projects")), x: 0.4, y: 0.6 },
      { chapter: 1, caption: "Robin starts a new session", side: "host", find: ({ host }) => button(host, "New session"), x: 0.5, y: 0.7, click: true },
    ];
  }
  const code: Find = ({ host }) => host?.querySelector(".session-code");
  if (!codeSeen) return [{ chapter: 1, caption: "The session has a code. Robin reads it to Max", side: "host", find: code, x: 0.5, y: 0.8, rings: [[code]] }];
  const typed = (d: Document | undefined) => plain(d?.querySelector<HTMLInputElement>(".code-input")?.value ?? "") === plain(live.code);
  return [
    { chapter: 2, caption: "Max joins with it", side: "guest", find: ({ guest }) => (typed(guest) ? button(guest, "Join") : null), x: 0.6, y: 0.75, click: true },
    { chapter: 2, caption: "Max joins with it", side: "guest", find: ({ guest }) => guest?.querySelector(".code-input, .code-field"), x: 0.5, y: 0.9 },
  ];
}

/** Where the note sits from the cursor's tip, unless that runs off the stage. */
const NOTE_AT = 34;
/** How long the cursor rests on a click before making it, and the end before it plays again. */
const CLICK_AFTER = 2000;
const AGAIN_AFTER = 6000;
/** How long the game plays before the round's last word. */
const PLAY_HOLD = 7000;
/** Robin's dev server: each key of the command, then until it serves, then Robin's browser held. */
const KEY_EVERY = 80;
const SERVES_AFTER = 700;
const LOCAL_HOLD = 3200;
/** How long the moments that matter hold still. */
const CODE_HOLD = 1800;
const SHARE_HOLD = 4000;
/** The pause between an answer finishing and the next prompt starting. */
const TURN_GAP = 1200;
/** How long an app stays open once its part is done, before it folds away. */
const CLOSE_AFTER = 1300;

export function Demo() {
  const [playing, setPlaying] = useState(true);
  const [inView, setInView] = useState(false);
  const [run, setRun] = useState(0);
  const [coop, setCoop] = useState<Partial<Record<Side, Coop>>>({});
  const [host, setHost] = useState<AppState | null>(null);
  const [guest, setGuest] = useState<AppState | null>(null);
  const [open, setOpen] = useState<Record<Side, boolean>>({ host: false, guest: false });
  const [codeSeen, setCodeSeen] = useState(false);
  const [shareSeen, setShareSeen] = useState(false);
  const [typed, setTyped] = useState(0);
  const going = playing && inView;
  const { chat, running, next, done: talked, send, reset } = useChat(going);
  const [dev, setDev] = useState<Dev>("off");
  const [command, setCommand] = useState(0);
  const [browsed, setBrowsed] = useState<string | null>(null);
  const [played, setPlayed] = useState(false);
  const [beat, setBeat] = useState<Beat>();
  const [pressing, setPressing] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const pointer = useRef<HTMLDivElement>(null);
  const note = useRef<HTMLDivElement>(null);
  const rings = useRef<(HTMLDivElement | null)[]>([]);
  const tunnel = useRef<HTMLDivElement>(null);
  /** the beat on screen, by what it points at and says: a new target or caption is a new beat */
  const target = useRef<Element | null>(null);
  const shown = useRef<string | null>(null);

  const friend = guest?.friends[0];
  const shared = !!friend?.inT3Code && friend.showInT3;
  const member = !!host?.sessions.some((s) => s.liveSince !== null && s.friends.length > 0);
  const codeReady = host?.sessions.some((s) => s.liveSince !== null && s.codeStatus === "ready") ?? false;
  const draft = shared && shareSeen && next ? next.prompt.slice(0, typed) : "";
  const answering = running ? TURNS[chat.sent - 1].by : null;

  useEffect(() => {
    const io = new IntersectionObserver(([e]) => setInView(e.isIntersecting), { threshold: 0.35 });
    io.observe(box.current!);
    return () => io.disconnect();
  }, []);

  // each app's state, and what it would send the other over the network, carried across
  useEffect(() => {
    const { host: h, guest: g } = coop;
    if (!h || !g) return;
    h.backend.call("get_state", undefined).then(setHost);
    g.backend.call("get_state", undefined).then(setGuest);
    const stops = [h.backend.onStateChanged(setHost), g.backend.onStateChanged(setGuest)];
    const toHost = (e: Event) => {
      const d = (e as CustomEvent).detail;
      if (d.type === "ask" || d.type === "cancel") h.win.dispatchEvent(new CustomEvent("mock:peer", { detail: d }));
    };
    const toGuest = (e: Event) => {
      const d = (e as CustomEvent).detail;
      const status = d.type === "accepted" ? "accepted" : d.type === "declined" ? "declined" : null;
      if (status) g.win.dispatchEvent(new CustomEvent("mock:peer", { detail: { type: "answer", status, sessionName: d.sessionName } }));
      if (d.type === "answer") g.win.dispatchEvent(new CustomEvent("mock:peer", { detail: d }));
    };
    // Max opens Robin's dev server: here, in a browser window on Max's screen, not a new tab
    const browse = (e: Event) => {
      e.preventDefault();
      setBrowsed((e as CustomEvent<string>).detail);
    };
    g.win.addEventListener("mock:link", toHost);
    h.win.addEventListener("mock:link", toGuest);
    g.win.addEventListener("mock:browse", browse);
    return () => {
      stops.forEach((stop) => stop());
      g.win.removeEventListener("mock:link", toHost);
      h.win.removeEventListener("mock:link", toGuest);
      g.win.removeEventListener("mock:browse", browse);
    };
  }, [coop]);

  // off camera, the chores that tell nothing: both apps open, the new session named and its project
  // list opened, Max's join form opened once there's a session to join and closed once done with
  useEffect(() => {
    if (coop.host && coop.guest) setOpen({ host: true, guest: true });
  }, [coop]);
  useEffect(() => {
    if (!coop.host || !coop.guest || !going) return;
    const id = setInterval(() => {
      const docs = docsOf(box.current!);
      const name = docs.host?.querySelector<HTMLInputElement>('input[aria-label="Session name"]');
      // the field keeps its name on blur; no .focus(), which could scroll the visitor's page
      if (name && name.value !== SESSION) {
        typeInto(name, SESSION);
        name.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
      }
      if (!docs.host?.querySelector('[role="option"]')) button(docs.host, (n) => n.startsWith("Choose projects"))?.click();
      const { host, guest, shared, talked } = progress.current;
      if (host?.sessions.some((s) => s.liveSince !== null) && !guest?.joining && !shared && !docs.guest?.querySelector(".code-input"))
        button(docs.guest, "Join session")?.click();
      // back home, so the session is there to open when Max wants Robin's dev server
      if (talked) button(docs.guest, "Done")?.click();
    }, 150);
    return () => clearInterval(id);
  }, [coop, going]);

  // the moments that matter, held: the code once it's ready, Robin's chats once Max's app has folded away
  useEffect(() => {
    if (!codeReady || codeSeen || !going) return;
    const t = setTimeout(() => setCodeSeen(true), CODE_HOLD);
    return () => clearTimeout(t);
  }, [codeReady, codeSeen, going]);
  useEffect(() => {
    if (!shared || open.guest || shareSeen || !going) return;
    const t = setTimeout(() => setShareSeen(true), SHARE_HOLD);
    return () => clearTimeout(t);
  }, [shared, open.guest, shareSeen, going]);

  // an app folds away once its part is done: Robin's when Max is in, Max's when Robin's chats land
  useEffect(() => {
    if (!member || !open.host || !going) return;
    const t = setTimeout(() => setOpen((o) => ({ ...o, host: false })), CLOSE_AFTER);
    return () => clearTimeout(t);
  }, [member, open.host, going]);
  useEffect(() => {
    // and again once it has opened Robin's dev server
    if (!open.guest || !going || !(browsed || (shared && !talked))) return;
    const t = setTimeout(() => setOpen((o) => ({ ...o, guest: false })), CLOSE_AFTER);
    return () => clearTimeout(t);
  }, [shared, talked, browsed, open.guest, going]);
  // Robin's dev server, once the chat is done: the command typed, it serves, Robin opens it
  useEffect(() => {
    if (!talked || !going) return;
    if (dev === "typing") {
      if (command < DEV_COMMAND.length) {
        const t = setTimeout(() => setCommand((n) => n + 1), KEY_EVERY);
        return () => clearTimeout(t);
      }
      const t = setTimeout(() => setDev("serving"), SERVES_AFTER);
      return () => clearTimeout(t);
    }
    const after: Partial<Record<Dev, [Dev, number]>> = { off: ["typing", TURN_GAP], serving: ["local", 1600], local: ["seen", LOCAL_HOLD] };
    const step = after[dev];
    if (!step) return;
    const t = setTimeout(() => setDev(step[0]), step[1]);
    return () => clearTimeout(t);
  }, [talked, dev, command, going]);
  useEffect(() => {
    if (!browsed || played || !going) return;
    const t = setTimeout(() => setPlayed(true), PLAY_HOLD);
    return () => clearTimeout(t);
  }, [browsed, played, going]);

  // each prompt goes in a key at a time, after a breath once the last answer is in
  useEffect(() => {
    if (!shareSeen || !next || !going) return;
    let key: ReturnType<typeof setInterval>;
    const start = setTimeout(() => {
      key = setInterval(() => setTyped((n) => Math.min(next.prompt.length, n + 1)), 55);
    }, chat.sent === 0 ? 0 : TURN_GAP);
    return () => {
      clearTimeout(start);
      clearInterval(key);
    };
  }, [shareSeen, next, chat.sent, going]);
  /** a prompt sent: the next one starts from nothing */
  const sendNext = () => {
    send();
    setTyped(0);
  };

  const progress = useRef<Progress>({ host, guest, open, next, draft, answering, shared, codeSeen, shareSeen, talked, dev, browsed, played });
  progress.current = { host, guest, open, next, draft, answering, shared, codeSeen, shareSeen, talked, dev, browsed, played };

  // the cursor follows its beat, the rings what it rings, as the layout and the windows change;
  // only while the stage is on screen
  useEffect(() => {
    if (!inView) return;
    let tick = requestAnimationFrame(function draw() {
      tick = requestAnimationFrame(draw);
      const page = box.current!;
      const docs = docsOf(page);
      let el: Element | null | undefined;
      const found = beatsOf(progress.current).find((b) => (el = b.find(docs)));
      // between beats (an app busy for a moment), the last one stays up
      if (found && (el !== target.current || found.caption !== shown.current)) {
        target.current = el ?? null;
        shown.current = found.caption;
        setBeat(found);
      }
      const stage = page.getBoundingClientRect();
      pointer.current!.style.visibility = el && found ? "visible" : "hidden";
      if (el && found) {
        const r = onStage(page, stage, el);
        const x = Math.round(r.left + r.width * found.x);
        const y = Math.round(r.top + r.height * found.y);
        pointer.current!.style.translate = `${x}px ${y}px`;
        const width = note.current!.offsetWidth;
        note.current!.style.left = `${Math.max(-x + 8, Math.min(NOTE_AT, page.clientWidth - x - width - 8))}px`;
      }
      // the tunnel, from Robin's browser to Max's, whichever way the laptops sit
      const [from, to] = (["host", "guest"] as const).map((side) => page.querySelector(`[data-side="${side}"] .browser`));
      tunnel.current!.style.visibility = from && to ? "visible" : "hidden";
      if (from && to) {
        const a = onStage(page, stage, from);
        const b = onStage(page, stage, to);
        const across = b.left > a.left + a.width;
        const [x1, y1] = across ? [a.left + a.width, a.top + a.height / 2] : [a.left + a.width / 2, a.top + a.height];
        const [x2, y2] = across ? [b.left, b.top + b.height / 2] : [b.left + b.width / 2, b.top];
        const angle = Math.atan2(y2 - y1, x2 - x1);
        Object.assign(tunnel.current!.style, {
          translate: `${Math.round(x1)}px ${Math.round(y1)}px`,
          width: `${Math.round(Math.hypot(x2 - x1, y2 - y1))}px`,
          rotate: `${angle}rad`,
        });
        // its label upright
        (tunnel.current!.firstElementChild as HTMLElement).style.rotate = `${-angle}rad`;
      }
      const groups = found ? (found.rings ?? (found.click ? [[found.find]] : [])) : [];
      rings.current.forEach((ring, i) => {
        const parts = (groups[i] ?? []).map((f) => f(docs)).filter((p): p is Element => !!p);
        if (!ring) return;
        ring.style.visibility = parts.length ? "visible" : "hidden";
        if (!parts.length) return;
        const rs = parts.map((p) => onStage(page, stage, p));
        const left = Math.min(...rs.map((r) => r.left));
        const top = Math.min(...rs.map((r) => r.top));
        Object.assign(ring.style, {
          translate: `${Math.round(left)}px ${Math.round(top)}px`,
          width: `${Math.round(Math.max(...rs.map((r) => r.left + r.width)) - left)}px`,
          height: `${Math.round(Math.max(...rs.map((r) => r.top + r.height)) - top)}px`,
        });
      });
    });
    return () => cancelAnimationFrame(tick);
  }, [inView]);

  // the join form opens: Robin's code goes in, a key at a time
  const code = host?.sessions.find((s) => s.liveSince !== null)?.code;
  const typing = beat?.caption === "Max joins with it" && !beat.click;
  useEffect(() => {
    if (!typing || !code || !going) return;
    const input = docsOf(box.current!).guest?.querySelector<HTMLInputElement>(".code-input");
    if (!input) return;
    const keys = plain(code);
    let n = plain(input.value).length;
    const key = setInterval(() => {
      typeInto(input, keys.slice(0, ++n));
      if (n >= keys.length) clearInterval(key);
    }, 100);
    return () => clearInterval(key);
  }, [typing, code, going]);

  /** the beat's click, made */
  const clickBeat = useCallback(() => {
    // elements of the frames belong to their own windows, so no `instanceof HTMLElement` here
    (beat?.find(docsOf(box.current!)) as HTMLElement | null | undefined)?.click();
  }, [beat]);

  const again = useCallback(() => {
    setBeat(undefined);
    target.current = null;
    shown.current = null;
    setCoop({});
    setHost(null);
    setGuest(null);
    setOpen({ host: false, guest: false });
    setCodeSeen(false);
    setShareSeen(false);
    setTyped(0);
    setDev("off");
    setCommand(0);
    setBrowsed(null);
    setPlayed(false);
    reset();
    setRun((n) => n + 1);
  }, [reset]);

  // playing: rest on a click, press, make it; at the end, again
  useEffect(() => {
    if (!going || !beat) return;
    if (beat.done) {
      const t = setTimeout(again, AGAIN_AFTER);
      return () => clearTimeout(t);
    }
    if (!beat.click) return;
    const press = setTimeout(() => setPressing(true), CLICK_AFTER - 160);
    const click = setTimeout(() => {
      setPressing(false);
      clickBeat();
    }, CLICK_AFTER);
    return () => {
      clearTimeout(press);
      clearTimeout(click);
      setPressing(false);
    };
  }, [going, beat, clickBeat, again]);

  const desk = (side: Side) => {
    const name = side === "host" ? HOST : GUEST;
    const src = side === "host" ? `/demo.html?link=1&name=${HOST}` : `/demo.html?link=1&name=${GUEST}&peer=${HOST}`;
    return (
      <div className="desk" data-side={side}>
        <div className="desk-who">
          <Avatar seed={name.toLowerCase()} size="md" />
          <span className="desk-name display">{name}</span>
          <span className={`desk-role tone-${toneOf(name.toLowerCase())}`}>{side === "host" ? "Host" : "Guest"}</span>
          <span className="desk-what">{side === "host" ? "shares cool-game" : "joins with the code"}</span>
        </div>
        <div className="desk-screen">
          <div className="desk-bar">
            <button
              type="button"
              className="desk-tray"
              data-open={open[side] || undefined}
              aria-label={`${name}'s Co-op`}
              onClick={() => setOpen((o) => ({ ...o, [side]: !o[side] }))}
            >
              <img src={icon} alt="" width={16} height={16} />
            </button>
          </div>
          <T3Frame
            scene={
              side === "host"
                ? hostScene(chat, next?.by === "host" ? draft : "", talked && dev !== "off" ? terminalOf(dev, command) : undefined)
                : guestScene(chat, shared, next?.by === "guest" ? draft : "", HOST)
            }
            onSend={() => next?.by === side && draft === next.prompt && sendNext()}
          />
          {(side === "host" ? dev === "local" || dev === "seen" : !!browsed) && (
            <Browser url={side === "host" ? DEV_URL : browsed!.replace(/^https?:\/\//, "")} active={going} />
          )}
          <div className="desk-popover" data-open={open[side] || undefined}>
            <iframe
              key={run}
              src={src}
              title={`${name}'s Co-op`}
              width={380}
              height={560}
              onLoad={(e) => {
                const win = e.currentTarget.contentWindow;
                win?.coop?.then((backend) => setCoop((c) => ({ ...c, [side]: { win, backend } })));
              }}
            />
          </div>
        </div>
      </div>
    );
  };

  const chapter = beat?.chapter ?? 1;
  return (
    <div ref={box} className="stage" data-focus={beat?.side} data-ai-ignore>
      <div className="stage-head">
        <ol className="chapters">
          {CHAPTERS.map((title, i) => (
            <li key={title} data-now={i + 1 === chapter || undefined} data-past={i + 1 < chapter || undefined}>
              <span className="mono">{i + 1}</span>
              {title}
            </li>
          ))}
        </ol>
        {beat?.done ? (
          <button type="button" className="btn btn-key btn-sm" onClick={again}>
            Play again
          </button>
        ) : (
          <button type="button" className="btn btn-key btn-sm" onClick={() => setPlaying((p) => !p)}>
            {playing ? "Pause" : "Play"}
          </button>
        )}
      </div>

      <div className="desks">
        {desk("host")}
        {desk("guest")}
      </div>

      <div ref={tunnel} className="tunnel" aria-hidden>
        <span className="tunnel-label mono">:5173 tunneled by Co-op, peer to peer</span>
      </div>

      {[0, 1].map((i) => (
        <div key={i} ref={(el) => void (rings.current[i] = el)} className="ring" data-click={beat?.click ? "" : undefined} />
      ))}

      <div ref={pointer} className="pointer" data-click={beat?.click ? "" : undefined} data-pressing={pressing || undefined}>
        <svg viewBox="0 0 24 24" aria-hidden>
          <path d="M3.5 2.8 19.6 10.4a.9.9 0 0 1-.1 1.7l-6.4 1.9-2.6 6.2a.9.9 0 0 1-1.7-.1L2.4 3.9a.9.9 0 0 1 1.1-1.1Z" />
        </svg>
        <div ref={note} className="note" aria-live="polite">
          {beat && (
            <p key={beat.caption} className="note-card display">
              {beat.caption}
            </p>
          )}
        </div>
      </div>
    </div>
  );
}

/** Robin's terminal in T3 Code: the command going in, then Vite serving. */
function terminalOf(dev: Dev, typed: number): SceneTerminal {
  const serving = dev !== "typing";
  return {
    title: serving ? DEV_COMMAND : "zsh",
    lines: [
      { kind: "prompt", text: DEV_COMMAND.slice(0, typed) },
      ...(serving
        ? [
            { kind: "success" as const, text: "VITE v8.0.0  ready in 312 ms" },
            { text: `➜  Local:   http://${DEV_URL}/` },
          ]
        : []),
    ],
    caret: !serving,
  };
}

function Lights() {
  return (
    <span className="lights" aria-hidden>
      <i />
      <i />
      <i />
    </span>
  );
}

/** A browser window with Robin's game in it, as the dev server serves it at `url`. */
function Browser({ url, active }: { url: string; active: boolean }) {
  return (
    <div className="browser">
      <div className="browser-bar">
        <Lights />
        <span className="browser-url mono">{url}</span>
      </div>
      <Game tone={toneOf(HOST.toLowerCase())} active={active} />
    </div>
  );
}

/** The four windows' documents, as they are now. */
function docsOf(page: HTMLElement): Docs {
  const doc = (sel: string) => page.querySelector<HTMLIFrameElement>(sel)?.contentDocument ?? undefined;
  return {
    host: doc('[data-side="host"] .desk-popover iframe'),
    guest: doc('[data-side="guest"] .desk-popover iframe'),
    hostT3: doc('[data-side="host"] .t3 iframe'),
    guestT3: doc('[data-side="guest"] .t3 iframe'),
    page,
  };
}

/** `el`'s box in the stage's coordinates; inside a frame, from the frame's box at its zoom (the windows are drawn smaller). */
function onStage(page: HTMLElement, stage: DOMRect, el: Element) {
  const frame = [...page.querySelectorAll("iframe")].find((f) => f.contentDocument === el.ownerDocument);
  const at = frame?.getBoundingClientRect();
  const zoom = frame && at ? at.width / frame.offsetWidth : 1;
  const r = el.getBoundingClientRect();
  return {
    left: (at ? at.left : 0) + r.left * zoom - stage.left,
    top: (at ? at.top : 0) + r.top * zoom - stage.top,
    width: r.width * zoom,
    height: r.height * zoom,
  };
}
