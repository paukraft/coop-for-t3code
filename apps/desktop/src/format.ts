import type { Presence } from "./components/ui/Avatar";
import { BUNDLES } from "./types";
import type { Bundle, DevServer, Friend, Link, ProjectAccess, TunnelPort } from "./types";

export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

export function linkText(link: Link): string {
  if (link.status === "offline") return "Offline";
  if (link.status === "removedYou") return "Removed you";
  if (!link.path) return "Connecting…";
  return `${link.path.kind === "direct" ? "Direct" : "Relayed"} · ${link.path.rttMs} ms`;
}

export function presenceOf(link: Link): Presence {
  if (link.status === "removedYou") return "gone";
  if (link.status === "offline") return "offline";
  return link.path ? "online" : "connecting";
}

export const BUNDLE_LABELS: Record<Bundle, string> = {
  readOnly: "Watch",
  reply: "Reply",
  replyAndNewChats: "Chat",
  full: "Full",
};

const ACCESS_KEYS = ["preset", "organize", "files", "git"] as const;

/** Whether two project accesses grant exactly the same. */
export const sameAccess = (a: ProjectAccess, b: ProjectAccess) => ACCESS_KEYS.every((key) => a[key] === b[key]);

/** The bundle this access is exactly, or null: custom. */
export function bundleOf(share: ProjectAccess): Bundle | null {
  return (Object.keys(BUNDLES) as Bundle[]).find((b) => sameAccess(BUNDLES[b], share)) ?? null;
}

export function portTitle(p: TunnelPort): string {
  return p.projectTitle ?? p.label ?? "Dev server";
}

/** What runs there, when the title doesn't say it already. */
export function portDetail(p: TunnelPort): string | null {
  return p.projectTitle && p.label ? p.label : null;
}

/**
 * "cool-game.max.localhost:3001" as its distinct start and its plain end (".localhost:3001"), so a
 * long name truncates in the middle and the port always shows.
 */
export function urlParts(url: string): { start: string; end: string } {
  const text = url.replace(/^https?:\/\//, "").replace(/\/$/, "");
  const at = text.search(/\.?localhost(:\d+)?$/);
  return at > 0 ? { start: text.slice(0, at), end: text.slice(at) } : { start: "", end: text };
}

/**
 * What a friend shares with me that only reaches my T3 Code once their environment is added there
 * ("cool-game", "cool-game and 2 more", or a live session of theirs I am in), or null: nothing waits
 * on it. Dev servers open in the browser without T3 Code, so they never wait.
 */
export function waitingInT3(f: Friend): string | null {
  if (f.inT3Code || f.link.status !== "online" || !f.showInT3) return null;
  const [first, ...more] = f.sharedProjects;
  if (first !== undefined) return more.length ? `${first} and ${plural(more.length, "more", "more")}` : first;
  return f.theirSessions.find((s) => s.live)?.name ?? null;
}

/** "a, b and c" */
export const listing = (items: string[]) =>
  items.length < 2 ? items.join("") : `${items.slice(0, -1).join(", ")} and ${items[items.length - 1]}`;

/** "cool-game is serving :3000", "cool-game and portfolio are serving :3000 and :5173". */
export function servingText(servers: DevServer[]): string {
  const projects = [...new Set(servers.map((s) => s.projectTitle ?? "A shared project"))];
  const ports = servers.map((s) => `:${s.port}`);
  return `${listing(projects)} ${projects.length === 1 ? "is" : "are"} serving ${listing(ports)}`;
}

/** "58 min", "23 h": time left until `at` (unix ms). */
export function timeLeft(at: number, now = Date.now()): string {
  const mins = Math.max(1, Math.round((at - now) / 60_000));
  return mins >= 120 ? `${Math.floor(mins / 60)} h` : `${mins} min`;
}

/** "4 min", "2 h 5 min": time since `at` (unix ms). */
export function elapsed(at: number, now = Date.now()): string {
  const mins = Math.max(1, Math.floor((now - at) / 60_000));
  if (mins < 60) return `${mins} min`;
  return mins % 60 ? `${Math.floor(mins / 60)} h ${mins % 60} min` : `${mins / 60} h`;
}

const SHORT_CODE_CHARS = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

export const CODE_LENGTH = 8;

/** `text`'s characters as core reads a short code's: any case, O/I/L as 0/1/1; what no code has left out. */
const codeChars = (text: string) =>
  [...text.toUpperCase().replace(/O/g, "0").replace(/[IL]/g, "1")].filter((c) => SHORT_CODE_CHARS.includes(c));

/** `K7QM-2XPD` if `text` is a short code (spaces and dashes ignored), null otherwise (e.g. a link). */
export function shortCode(text: string): string | null {
  const plain = text.replace(/[\s-]/g, "");
  const chars = codeChars(plain);
  if (plain.length !== CODE_LENGTH || chars.length !== CODE_LENGTH) return null;
  return `${chars.slice(0, 4).join("")}-${chars.slice(4).join("")}`;
}

/**
 * The code in what was typed or pasted, also amid other words ("Join with K7QM-2XPD"): a link, or a
 * short code's characters, all or some. Anything too long for one comes back as a link, for the app
 * to say what is wrong with it.
 */
export function codeIn(text: string): { link: string; chars?: undefined } | { link?: undefined; chars: string[] } {
  const link = /coop-for-t3code:\/\/\S+/.exec(text)?.[0];
  if (link) return { link };
  const chars = codeChars(/\b[0-9a-z]{4}-[0-9a-z]{4}\b/i.exec(text)?.[0] ?? text);
  return chars.length > CODE_LENGTH ? { link: text.trim() } : { chars };
}
