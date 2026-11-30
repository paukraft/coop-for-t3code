import type { ComponentProps, ReactNode } from "react";
import { Icon } from "./Icon";

export interface Match {
  /** Higher ranks first: starts with it, then a word starting with it, then contains it, then letters in order. */
  rank: number;
  /** Indexes of the matched characters. */
  hits: number[];
}

const WORD_START = /[\s\-_./]/;
/** The rank of a letters-in-order match. */
const LOOSE = 1;

/** Whether `text` matches `query`, ignoring case: as one piece, or failing that its letters in order. */
export function match(text: string, query: string): Match | null {
  const q = query.trim().toLowerCase();
  if (!q) return { rank: 0, hits: [] };
  const t = text.toLowerCase();
  const at = t.indexOf(q);
  if (at >= 0) {
    const rank = at === 0 ? 4 : WORD_START.test(t[at - 1]) ? 3 : 2;
    return { rank, hits: Array.from(q, (_, i) => at + i) };
  }
  const hits: number[] = [];
  let from = 0;
  for (const ch of q) {
    if (WORD_START.test(ch)) continue;
    const i = t.indexOf(ch, from);
    if (i < 0) return null;
    hits.push(i);
    from = i + 1;
  }
  return { rank: LOOSE, hits };
}

/**
 * `items` that match, best first; ties keep their order. Letters-in-order matches only count when
 * nothing contains the query as typed: they are a fallback for typos and abbreviations, not noise.
 */
export function filterBy<T>(items: readonly T[], text: (item: T) => string, query: string): { item: T; hits: number[] }[] {
  const matched = items
    .map((item) => ({ item, m: match(text(item), query) }))
    .filter((r): r is { item: T; m: Match } => r.m !== null);
  const loose = matched.every((r) => r.m.rank === LOOSE);
  return matched
    .filter((r) => loose || r.m.rank !== LOOSE)
    .sort((a, b) => b.m.rank - a.m.rank)
    .map(({ item, m }) => ({ item, hits: m.hits }));
}

/** `text` with the matched characters marked. */
export function Highlight({ text, hits }: { text: string; hits: number[] }) {
  if (!hits.length) return <>{text}</>;
  const set = new Set(hits);
  const parts: ReactNode[] = [];
  let i = 0;
  while (i < text.length) {
    const on = set.has(i);
    let j = i;
    while (j < text.length && set.has(j) === on) j++;
    const run = text.slice(i, j);
    parts.push(on ? <mark key={i}>{run}</mark> : run);
    i = j;
  }
  return <>{parts}</>;
}

/** A text field with a magnifier, for narrowing a list as you type. */
export function SearchField({ className = "", ...rest }: ComponentProps<"input">) {
  return (
    <div className={`search ${className}`}>
      <Icon name="search" size={14} />
      <input type="text" className="input" autoComplete="off" spellCheck={false} {...rest} />
    </div>
  );
}
