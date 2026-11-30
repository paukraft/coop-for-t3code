import { bundleOf, sameAccess } from "../../format";
import { BUNDLES } from "../../types";
import type { Bundle, ProjectAccess, Share } from "../../types";

/** The one access choice on a share: three of the bundles, plainly named (`BUNDLE_LABELS`). */
export type Level = Extract<Bundle, "readOnly" | "replyAndNewChats" | "full">;

export const LEVELS: readonly Level[] = ["readOnly", "replyAndNewChats", "full"];

/** What a newly shared project gets: enough to help on it, not everything. */
export const DEFAULT_LEVEL: Level = "replyAndNewChats";

/** Nothing shared; dev servers go along once a project does. */
export const EMPTY_SHARE: Share = {
  allProjects: null,
  projects: {},
  requireApproval: false,
  terminal: "off",
  shareDevServers: true,
  extraPorts: [],
  excludedPorts: [],
};

/** Every access the share grants: all projects' first, then each listed project's. */
export const accesses = (share: Share): ProjectAccess[] =>
  [share.allProjects, ...Object.values(share.projects)].filter((a): a is ProjectAccess => a !== null);

export const isShared = (share: Share) => accesses(share).length > 0;

/** Shares something: a project, or just ports. */
export const sharesAnything = (share: Share) => isShared(share) || share.extraPorts.length > 0;

/** The level every project gets alike, or null: they differ, or one is set by hand. */
export function levelOf(share: Share): Level | null {
  const levels = new Set(accesses(share).map(bundleOf));
  const [level] = levels;
  return levels.size === 1 && LEVELS.includes(level as Level) ? (level as Level) : null;
}

/** The access to give a project shared now: what the others have alike (any access, not just a level), else the default. */
export function newAccess(share: Share): ProjectAccess {
  const [first, ...rest] = accesses(share);
  if (!first || !rest.every((a) => sameAccess(a, first))) return { ...BUNDLES[DEFAULT_LEVEL] };
  const { preset, organize, files, git } = first;
  return { preset, organize, files, git };
}

/** Every project, listed or not, at `level`; chats stay as picked. */
export function withLevel(share: Share, level: Level): Share {
  const at = <A extends ProjectAccess>(a: A): A => ({ ...a, ...BUNDLES[level] });
  return {
    ...share,
    allProjects: share.allProjects && at(share.allProjects),
    projects: Object.fromEntries(Object.entries(share.projects).map(([id, a]) => [id, at(a)])),
  };
}

/** Can run code on this computer without my OK: by prompting my agents, or through files or Git. */
export const runsCode = (a: ProjectAccess, approval: boolean) =>
  !approval && (a.preset !== "readOnly" || a.files || a.git !== "off");

/** Whether any project the share gives can run code; its terminal is apart. */
export const shareRunsCode = (share: Share) => accesses(share).some((a) => runsCode(a, share.requireApproval));
