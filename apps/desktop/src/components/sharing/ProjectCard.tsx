import { useId, useState } from "react";
import type { ChatScope, GitAccess, LocalProject, OrganizeAccess, Preset, ProjectShare } from "../../types";
import { Checkbox, Segmented, Switch, type Choice } from "../ui/choice";
import { Icon } from "../ui/Icon";
import { Option, Scroll } from "../ui/layout";
import { filterBy, Highlight, SearchField } from "../ui/search";

/** Said wherever a setting hands over code execution. */
export const RUNS_CODE = "Can run code on your computer.";

/** Said wherever a setting lets a friend prompt my agents. */
export const promptsHint = (approval: boolean) =>
  `${approval ? "With your OK, your" : "Your"} agents can run commands and use your connected tools.`;

const chatChoices = (approval: boolean): readonly Choice<Preset>[] => [
  { value: "readOnly", label: "Read" },
  { value: "reply", label: "Reply", risky: !approval },
  { value: "replyAndNewChats", label: "Reply + new", risky: !approval },
];

const ORGANIZE: readonly Choice<OrganizeAccess>[] = [
  { value: "off", label: "Off" },
  { value: "tidy", label: "Tidy" },
  { value: "tidyAndDelete", label: "Tidy + delete", risky: true },
];

const ORGANIZE_HINTS: Record<OrganizeAccess, string | null> = {
  off: null,
  tidy: "Archive, pin and settle chats, in your sidebar too.",
  tidyAndDelete: "Also deletes chats, for good.",
};

const GIT: readonly Choice<GitAccess>[] = [
  { value: "off", label: "Off" },
  { value: "local", label: "Local", risky: true },
  { value: "localAndPush", label: "Local + push", risky: true },
];

const GIT_HINTS: Record<GitAccess, string | null> = {
  off: null,
  local: `Commits here; hooks run. ${RUNS_CODE}`,
  localAndPush: `Also pushes with your Git credentials. ${RUNS_CODE}`,
};

const HELD_BY_APPROVAL = "Off while approval is required.";

const SCOPES: readonly Choice<ChatScope["type"]>[] = [
  { value: "all", label: "All chats" },
  { value: "selected", label: "Selected" },
];

/**
 * One project's access, setting by setting: chats, organizing, files, Git, and which chats. Lives
 * under Advanced; the share's level sets all of these at once.
 */
export function ProjectCard({
  title,
  project,
  access,
  approval,
  onChange,
  remove,
}: {
  title: string;
  /** Its chats, to pick from; null for "All projects", which always shares every chat. */
  project: LocalProject | null;
  access: ProjectShare;
  approval: boolean;
  onChange: (share: ProjectShare) => void;
  /** A button in the head that takes this entry out, with its accessible name. */
  remove?: { label: string; onClick: () => void };
}) {
  const id = useId();
  const prompts = access.preset !== "readOnly";
  return (
    <section className="project" aria-labelledby={`${id}-name`}>
      <div className="project-head">
        <Icon name="folder" size={14} />
        <h3 id={`${id}-name`} className="project-name display truncate">
          {title}
        </h3>
        <span className="spacer" />
        {remove ? (
          <button type="button" className="btn btn-icon is-sm" aria-label={remove.label} title={remove.label} onClick={remove.onClick}>
            <Icon name="close" size={12} />
          </button>
        ) : null}
      </div>
      <Option
        icon="chat"
        label="Chats"
        tone={prompts && !approval ? "risk" : undefined}
        hint={prompts ? promptsHint(approval) : undefined}
        control={({ labelledBy }) => (
          <Segmented<Preset>
            labelledBy={labelledBy}
            value={access.preset}
            options={chatChoices(approval)}
            onChange={(preset) => onChange({ ...access, preset })}
          />
        )}
      />
      <Option
        icon="organize"
        label="Organize chats"
        tone={access.organize === "tidyAndDelete" ? "risk" : undefined}
        hint={ORGANIZE_HINTS[access.organize]}
        control={({ labelledBy }) => (
          <Segmented<OrganizeAccess>
            labelledBy={labelledBy}
            value={access.organize}
            options={ORGANIZE}
            onChange={(organize) => onChange({ ...access, organize })}
          />
        )}
      />
      <Option
        icon="file"
        label="Edit files"
        tone={approval ? "held" : access.files ? "risk" : undefined}
        hint={approval ? HELD_BY_APPROVAL : access.files ? RUNS_CODE : undefined}
        control={(ids) => (
          <Switch {...ids} risky checked={access.files} disabled={approval} onChange={(files) => onChange({ ...access, files })} />
        )}
      />
      <Option
        icon="git"
        label="Git"
        tone={approval ? "held" : access.git === "off" ? undefined : "risk"}
        hint={approval ? HELD_BY_APPROVAL : GIT_HINTS[access.git]}
        control={({ labelledBy }) => (
          <Segmented<GitAccess>
            labelledBy={labelledBy}
            value={access.git}
            options={GIT}
            disabled={approval}
            onChange={(git) => onChange({ ...access, git })}
          />
        )}
      />
      {project ? <ChatPicker project={project} share={access} onChange={onChange} /> : null}
    </section>
  );
}

/** From this many chats on, the list gets a search field. */
const CHAT_SEARCH_FROM = 9;

/** All chats, or a hand-picked few; archived ones show on request, and always while picked. */
export function ChatPicker({
  project,
  share,
  onChange,
}: {
  project: LocalProject;
  share: ProjectShare;
  onChange: (share: ProjectShare) => void;
}) {
  const [showArchived, setShowArchived] = useState(false);
  const [query, setQuery] = useState("");
  const selected = share.chats.type === "selected" ? share.chats.threadIds : null;
  const toggle = (id: string, on: boolean) =>
    selected && onChange({ ...share, chats: { type: "selected", threadIds: on ? [...selected, id] : selected.filter((t) => t !== id) } });
  const archived = project.threads.filter((t) => t.archived).length;
  const threads = project.threads.filter((t) => showArchived || !t.archived || selected?.includes(t.id));
  const searchable = threads.length >= CHAT_SEARCH_FROM;
  const results = filterBy(threads, (t) => t.title, searchable ? query : "");

  return (
    <div className="chats">
      <Option
        icon="chat"
        label="Which chats"
        control={({ labelledBy }) => (
          <Segmented
            labelledBy={labelledBy}
            value={share.chats.type}
            options={SCOPES}
            onChange={(type) => onChange({ ...share, chats: type === "all" ? { type } : { type, threadIds: [] } })}
          />
        )}
      />
      {selected ? (
        <div className="threads-box">
          {searchable ? (
            <div className="threads-find">
              <SearchField
                className="is-sm"
                aria-label={`Find a chat in ${project.title}`}
                placeholder="Find a chat"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
              <span className="hint num">{selected.length} selected</span>
            </div>
          ) : null}
          {results.length > 0 ? (
            <Scroll className="threads-scroll">
              <ul className="threads" aria-label={`Chats in ${project.title}`}>
                {results.map(({ item: t, hits }) => (
                  <li key={t.id}>
                    <Checkbox checked={selected.includes(t.id)} onChange={(on) => toggle(t.id, on)}>
                      <span className="truncate">
                        <Highlight text={t.title} hits={hits} />
                      </span>
                      {t.archived ? <span className="pill">Archived</span> : null}
                    </Checkbox>
                  </li>
                ))}
              </ul>
            </Scroll>
          ) : (
            <p className="hint">
              {threads.length > 0
                ? `No chat matches “${query.trim()}”.`
                : `${archived > 0 ? "No active chats." : "No chats yet."} New chats you start stay hidden until you select them.`}
            </p>
          )}
          <p className="hint">Chats they start stay visible to them.</p>
          {archived > 0 ? (
            <button type="button" className="btn btn-ghost btn-xs" onClick={() => setShowArchived(!showArchived)}>
              {showArchived ? "Hide archived" : `Show archived (${archived})`}
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

