import type { LocalProject } from "../../types";

/** T3 Code's home for chats started outside any project. It reports no flag for it, only this title. */
export const isScratch = (p: LocalProject) => p.title === "No project";

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

/** By title (T3 Code reports no recency), the scratch project last. */
export const inListOrder = (projects: readonly LocalProject[]) =>
  [...projects].sort((a, b) => Number(isScratch(a)) - Number(isScratch(b)) || collator.compare(a.title, b.title));
