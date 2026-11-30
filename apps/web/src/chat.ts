// Your friend's chat, as both T3 Codes show it: their earlier turn, then the turns after you join,
// the two of you taking turns prompting the agent, each turn's steps and answer streaming in. One
// clock drives both windows, so they stay in step. Also the two windows' scenes: your friend's own
// T3 Code, and yours with their chats in its list once the share lands.
import { useCallback, useEffect, useState } from "react";
import type { Scene, SceneMessage, SceneTerminal, SceneThread } from "./T3Frame";

const PROJECTS = [
  { id: "cool-game", name: "cool-game", path: "~/code/cool-game", icon: { kind: "auto" as const } },
  { id: "portfolio", name: "portfolio", path: "~/code/portfolio", icon: { kind: "auto" as const } },
  { id: "dotfiles", name: "dotfiles", path: "~/dotfiles", icon: { kind: "auto" as const } },
];

const BOSS = "boss";
const FRIENDS: SceneThread[] = [
  { id: "jump", projectId: "cool-game", title: "Add a double jump", branch: "main", age: "12m", provider: "claudeAgent" },
  { id: "font", projectId: "cool-game", title: "Pixel font for the score", branch: "main", age: "1h", provider: "claudeAgent" },
];
const YOURS: SceneThread[] = [
  { id: "dark", projectId: "portfolio", title: "Dark mode for case studies", branch: "main", age: "2h", provider: "claudeAgent" },
  { id: "zsh", projectId: "dotfiles", title: "Find out why zsh starts slowly", branch: "main", age: "3d", provider: "codex" },
];
const YOURS_OPEN: SceneMessage[] = [
  { kind: "user", id: "u", text: "Case studies still flash white in dark mode. Fix it." },
  { kind: "work", id: "w", label: "Edited case-study.css", icon: "square-pen" },
  { kind: "assistant", id: "a", text: "The background now follows the theme before the images load, so nothing flashes." },
];

/** Your friend's turn before you join. */
const EARLIER: SceneMessage[] = [
  { kind: "user", id: "u1", text: "make the boss do a big slam attack but warn the player before it hits" },
  { kind: "work", id: "w1", label: "Edited boss.ts", icon: "square-pen" },
  { kind: "assistant", id: "a1", text: "The boss now crouches and flashes for 0.6 s before it slams. Jump to dodge it." },
];
/** Who prompts the agent next. */
export type By = "host" | "guest";

/** The turns after you join, in order: who prompts, what, the agent's steps and answer. */
export const TURNS: { by: By; prompt: string; steps: { label: string; icon: "eye" | "square-pen" | "terminal" }[]; answer: string }[] = [
  {
    by: "guest",
    prompt: "nice! make the screen shake when it lands",
    steps: [
      { label: "Read boss.ts, camera.ts", icon: "eye" },
      { label: "Edited camera.ts", icon: "square-pen" },
    ],
    answer: "Done: the camera shakes for 0.3 s when the boss lands.",
  },
  {
    by: "host",
    prompt: "and a little dust cloud where it hits?",
    steps: [{ label: "Edited particles.ts", icon: "square-pen" }],
    answer: "Added: a dust puff at the impact point that fades in half a second.",
  },
  {
    by: "guest",
    prompt: "perfect. give the boss 3 hearts",
    steps: [
      { label: "Edited boss.ts", icon: "square-pen" },
      { label: "Ran the game's tests", icon: "terminal" },
    ],
    answer: "The boss has 3 hearts now, shown above its head. All tests pass.",
  },
];

/** ms into a turn: each step, then the answer streams in at `PER_CHAR`. */
const STEP_EVERY = 1000;
const PER_CHAR = 32;
/** ms into a turn when its answer starts. */
export const answerAt = (turn: number) => (TURNS[turn].steps.length + 1) * STEP_EVERY;
/** ms into a turn when its answer is all in. */
export const doneAt = (turn: number) => answerAt(turn) + TURNS[turn].answer.length * PER_CHAR;

export interface Chat {
  /** turns sent so far */
  sent: number;
  /** ms of the latest turn played, on the shared clock */
  elapsed: number;
}

/** The chat's clock: ticks while the agent's turn runs and the demo is `going`. */
export function useChat(going: boolean) {
  const [chat, setChat] = useState<Chat>({ sent: 0, elapsed: 0 });
  const running = chat.sent > 0 && chat.elapsed < doneAt(chat.sent - 1);
  useEffect(() => {
    if (!running || !going) return;
    let last = Date.now();
    const id = setInterval(() => {
      const now = Date.now();
      const step = now - last;
      last = now;
      setChat((c) => ({ ...c, elapsed: c.elapsed + step }));
    }, 50);
    return () => clearInterval(id);
  }, [running, going]);
  /** the next turn's prompt goes off */
  const send = useCallback(() => setChat((c) => (c.sent < TURNS.length ? { sent: c.sent + 1, elapsed: 0 } : c)), []);
  const reset = useCallback(() => setChat({ sent: 0, elapsed: 0 }), []);
  return {
    chat,
    running,
    /** the turn to send next, while there is one and nothing runs */
    next: !running && chat.sent < TURNS.length ? TURNS[chat.sent] : null,
    done: chat.sent === TURNS.length && !running,
    send,
    reset,
  };
}

function messages(chat: Chat): { messages: SceneMessage[]; running: boolean } {
  const list: SceneMessage[] = [...EARLIER];
  let running = false;
  for (let i = 0; i < chat.sent; i++) {
    const turn = TURNS[i];
    const t = i === chat.sent - 1 ? chat.elapsed : Infinity;
    const steps = turn.steps.filter((_, n) => (n + 1) * STEP_EVERY <= t);
    const chars = Math.max(0, Math.floor((t - answerAt(i)) / PER_CHAR));
    running = t < doneAt(i);
    list.push(
      { kind: "user", id: `u${i}`, text: turn.prompt },
      ...steps.map((s, n) => ({ kind: "work" as const, id: `w${i}.${n}`, ...s })),
      ...(chars > 0 ? [{ kind: "assistant" as const, id: `a${i}`, text: turn.answer.slice(0, chars) }] : []),
      ...(running && chars === 0 ? [{ kind: "working" as const, id: `working${i}`, elapsed: `${Math.floor(t / 1000) + 1}s` }] : []),
    );
  }
  return { messages: list, running };
}

function boss(running: boolean, chat: Chat): SceneThread {
  return {
    id: BOSS,
    projectId: "cool-game",
    title: "Boss slam attack",
    branch: "main",
    age: "now",
    provider: "claudeAgent",
    ...(running ? { status: "working" as const, workingFor: `${Math.floor(chat.elapsed / 1000) + 1}s` } : {}),
  };
}

/** Your friend's T3 Code: their own game, its chat open, and its terminal when they have one going. */
export function hostScene(chat: Chat, draft: string, terminal?: SceneTerminal): Scene {
  const { messages: list, running } = messages(chat);
  return {
    projects: PROJECTS,
    threads: [boss(running, chat), ...FRIENDS],
    open: { threadId: BOSS, messages: list, draft, running, terminal },
  };
}

/** Your T3 Code: your own chats, and once your friend's share lands, their chat open, run on their laptop. */
export function guestScene(chat: Chat, shared: boolean, draft: string, host: string): Scene {
  if (!shared) return { projects: PROJECTS, threads: YOURS, open: { threadId: "dark", messages: YOURS_OPEN, draft: "", running: false } };
  const { messages: list, running } = messages(chat);
  return {
    projects: PROJECTS,
    threads: [boss(running, chat), ...FRIENDS, ...YOURS],
    open: { threadId: BOSS, messages: list, draft, running, environment: { label: `${host}'s MacBook Air`, kind: "laptop" } },
  };
}
