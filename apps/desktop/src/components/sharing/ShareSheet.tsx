import { useId, useState, type ReactNode } from "react";
import type { LocalProjects } from "../../api";
import { BUNDLE_LABELS, plural, sameAccess, servingText } from "../../format";
import { BUNDLES } from "../../types";
import type { ChatScope, DevServer, LocalProject, ProjectShare, Share, TerminalAccess } from "../../types";
import { Segmented, Switch, type Choice } from "../ui/choice";
import { Icon, Spinner } from "../ui/Icon";
import { Notice, Option } from "../ui/layout";
import { DevServers } from "./DevServers";
import { PortsEditor } from "./PortsEditor";
import { ChatPicker, ProjectCard, promptsHint, RUNS_CODE } from "./ProjectCard";
import { ALL_PROJECTS_HINT, ProjectPicker } from "./ProjectPicker";
import { inListOrder } from "./projects";
import { isShared, LEVELS, levelOf, newAccess, runsCode, shareRunsCode, withLevel, type Level } from "./share";

const levelChoices = (approval: boolean): readonly Choice<Level>[] =>
  LEVELS.map((value) => ({ value, label: BUNDLE_LABELS[value], risky: runsCode(BUNDLES[value], approval) }));

function levelHint(level: Level, approval: boolean): string {
  switch (level) {
    case "readOnly":
      return "Sees chats and diffs.";
    case "replyAndNewChats":
      return `Chats with your agents and starts new chats. ${promptsHint(approval)}`;
    case "full":
      return approval
        ? `Also organizes and deletes chats. Files and Git are off while approval is required. ${promptsHint(approval)}`
        : `Also files and Git. ${RUNS_CODE} ${promptsHint(approval)}`;
  }
}

const TERMINAL: readonly Choice<TerminalAccess>[] = [
  { value: "off", label: "Off" },
  { value: "view", label: "View" },
  { value: "control", label: "Control", risky: true },
];

export type UpdateShare = (patch: Partial<Share>) => void;

/**
 * One share, a friend's forever share or a session's: what (projects), one access level, dev
 * servers, and everything else folded under Advanced. Edits go to `update` as they happen.
 */
export function ShareSheet({
  share,
  update,
  projects,
  servers,
  session = false,
  lead,
}: {
  share: Share;
  update: UpdateShare;
  projects: LocalProjects;
  /** My dev servers in its projects, with whether it gives each. */
  servers: DevServer[];
  /** A session's share: what it gives ends with the session. */
  session?: boolean;
  /** Opens the card, ahead of what is shared: e.g. who it is for. */
  lead?: ReactNode;
}) {
  const level = levelOf(share);
  const approval = share.requireApproval;
  return (
    <section className="card share" aria-label="What you share">
      {lead}
      <Projects share={share} update={update} projects={projects} />
      {isShared(share) ? (
        <>
          <div className="share-level">
            <Segmented<Level>
              size="lg"
              label="Access"
              value={level}
              options={levelChoices(approval)}
              onChange={(picked) => update(withLevel(share, picked))}
            />
            {level && runsCode(BUNDLES[level], approval) ? (
              <p className="opt-hint is-risk">
                <Icon name="alert" size={12} />
                <span>{levelHint(level, approval)}</span>
              </p>
            ) : (
              <p className="hint">{level ? levelHint(level, approval) : "Set per project, under Advanced."}</p>
            )}
          </div>
          <Option
            icon="server"
            label="Dev servers"
            hint={servers.length ? servingText(servers) : undefined}
            control={(ids) => (
              <Switch {...ids} checked={share.shareDevServers} onChange={(shareDevServers) => update({ shareDevServers })} />
            )}
          />
        </>
      ) : null}
      <Advanced share={share} update={update} projects={projects} servers={servers} session={session} />
    </section>
  );
}

/** A shared project T3 Code doesn't list (closed, or the project is gone), told apart by its id's start. */
const unknownProject = (id: string) => `Unknown project ${id.slice(0, 8)}`;

/**
 * What is shared: all projects, or the ones listed, and a way to add more. What is shared shows
 * (and can be stopped) even when T3 Code's project list can't be read; only adding needs it.
 */
function Projects({ share, update, projects: { projects, error, retry } }: { share: Share; update: UpdateShare; projects: LocalProjects }) {
  /** A project picked to add, not shared yet, with its chat choice; kept here so a layout switch can't reset it. */
  const [pending, setPending] = useState<{ id: string; chats: ChatScope } | null>(null);
  const pick = (id: string) => setPending({ id, chats: { type: "all" } });

  if (share.allProjects) {
    return (
      <div className="chips">
        <span className="chip is-project is-all">
          <Icon name="folder" size={12} />
          All projects
          <button
            type="button"
            className="chip-remove"
            aria-label="Stop sharing all projects"
            title="Stop sharing"
            onClick={() => update({ allProjects: null, projects: {} })}
          >
            <Icon name="close" size={12} />
          </button>
        </span>
        <span className="chips-note hint">{ALL_PROJECTS_HINT}</span>
      </div>
    );
  }

  /** Why projects can't be picked now, or null: they can. */
  const unavailable = error ? (
    <Notice
      tone="problem"
      role="alert"
      action={
        <button type="button" className="btn btn-key btn-xs" onClick={retry}>
          Try again
        </button>
      }
    >
      Couldn't load your projects: {error}
    </Notice>
  ) : !projects ? (
    <p className="loading-line" role="status">
      <Spinner /> Loading your projects
    </p>
  ) : projects.length === 0 ? (
    <Notice>No projects in T3 Code yet.</Notice>
  ) : null;

  /** Projects set apart (own chats or level) stay as they are; the rest fall under all projects. */
  const shareAll = () => {
    const all = newAccess(share);
    const projects = Object.fromEntries(
      Object.entries(share.projects).filter(([, p]) => p.chats.type === "selected" || !sameAccess(all, p)),
    );
    setPending(null);
    update({ allProjects: all, projects });
  };

  const ordered = inListOrder(projects ?? []);
  const known = ordered.filter((p) => share.projects[p.id]);
  const listed = [
    ...known.map(({ id, title }) => ({ id, title })),
    ...Object.keys(share.projects)
      .filter((id) => !known.some((p) => p.id === id))
      .map((id) => ({ id, title: unknownProject(id) })),
  ];
  const rest = ordered.filter((p) => !share.projects[p.id]);
  const adding = pending && ordered.find((p) => p.id === pending.id);
  const adder = (picker: ReactNode) =>
    pending && adding ? (
      <AddProject
        project={adding}
        share={share}
        chats={pending.chats}
        onChats={(chats) => setPending({ id: adding.id, chats })}
        onShare={(access) => {
          setPending(null);
          update({ projects: { ...share.projects, [adding.id]: access } });
        }}
        onCancel={() => setPending(null)}
      />
    ) : (
      picker
    );
  if (listed.length === 0) {
    return (
      unavailable ?? (
        <div className="share-first">
          <button type="button" className="btn btn-key pick-trigger is-row" onClick={shareAll}>
            <Icon name="folder" size={14} />
            All projects
            <span className="spacer" />
            <span className="pick-count">{ALL_PROJECTS_HINT}</span>
          </button>
          {adder(<ProjectPicker label="Choose projects" projects={rest} onPick={pick} />)}
        </div>
      )
    );
  }
  return (
    <>
      <ul className="chips" aria-label="Shared projects">
        {listed.map((p) => (
          <li key={p.id} className="chip is-project">
            <Icon name="folder" size={12} />
            <span className="truncate">{p.title}</span>
            <button
              type="button"
              className="chip-remove"
              aria-label={`Stop sharing ${p.title}`}
              title="Stop sharing"
              onClick={() => {
                const { [p.id]: _, ...others } = share.projects;
                update({ projects: others });
              }}
            >
              <Icon name="close" size={12} />
            </button>
          </li>
        ))}
        {unavailable ? null : (
          <li className="chips-picker">
            {adder(<ProjectPicker chip label="Add" projects={rest} onPick={pick} onPickAll={shareAll} />)}
          </li>
        )}
      </ul>
      {unavailable}
    </>
  );
}

/**
 * A picked project before it is shared: all its chats (one click) or a hand-picked few, so a live
 * share never shows chats meant to stay out. Nothing is saved until Share; Escape or close drops it.
 */
function AddProject({
  project,
  share,
  chats,
  onChats,
  onShare,
  onCancel,
}: {
  project: LocalProject;
  share: Share;
  chats: ChatScope;
  onChats: (chats: ChatScope) => void;
  onShare: (access: ProjectShare) => void;
  onCancel: () => void;
}) {
  // built each render, so the card shares at the level the sheet shows now
  const access: ProjectShare = { ...newAccess(share), chats };
  return (
    <div
      className="card picker"
      role="group"
      aria-label={`Share ${project.title}`}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        // ahead of SubHeader's Escape, which would leave the view
        e.preventDefault();
        onCancel();
      }}
    >
      <div className="project-head">
        <Icon name="folder" size={14} />
        <h3 className="project-name display truncate">{project.title}</h3>
        <span className="spacer" />
        <button type="button" className="btn btn-icon is-sm" aria-label="Cancel" title="Cancel" onClick={onCancel}>
          <Icon name="close" size={12} />
        </button>
      </div>
      <ChatPicker project={project} share={access} onChange={(p) => onChats(p.chats)} />
      <div className="actions">
        <button type="button" className="btn btn-key" autoFocus onClick={() => onShare(access)}>
          {chats.type === "all" ? "Share all chats" : `Share ${plural(chats.threadIds.length, "chat")}`}
        </button>
      </div>
    </div>
  );
}

/** What Advanced holds that differs from a plain share, in a line; `risky` if any of it can run code. */
function summary(share: Share): { text: string; risky: boolean } {
  const perProject =
    (isShared(share) && levelOf(share) === null) ||
    Object.values(share.projects).some((a) => a.chats.type === "selected") ||
    (share.allProjects !== null && Object.keys(share.projects).length > 0);
  const items = [
    share.requireApproval ? "Approval" : null,
    share.terminal === "off" ? null : `Terminal ${share.terminal}`,
    share.extraPorts.length ? share.extraPorts.map((p) => `:${p}`).join(" ") : null,
    share.excludedPorts.length ? `${share.excludedPorts.length} excluded` : null,
    perProject ? "Per project" : null,
  ].filter(Boolean);
  // a level shows its own mark
  const hiddenCode = levelOf(share) === null && shareRunsCode(share);
  return { text: items.join(" · "), risky: share.terminal === "control" || hiddenCode };
}

/** Everything past the level: approval, terminal, ports, and each project setting by setting. Folded away. */
function Advanced({
  share,
  update,
  projects,
  servers,
  session,
}: {
  share: Share;
  update: UpdateShare;
  projects: LocalProjects;
  servers: DevServer[];
  session: boolean;
}) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const { text, risky } = summary(share);
  return (
    <div className={`advanced${open ? " is-open" : ""}`}>
      <button type="button" className="advanced-toggle" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>
        <span className="advanced-title">Advanced</span>
        <Icon name="down" size={12} />
        {open ? null : (
          <span className="advanced-summary truncate">
            {text}
            {risky ? <i className="risk-mark" aria-label=", can run code on your computer" /> : null}
          </span>
        )}
      </button>
      {open ? (
        <div id={id} className="advanced-body">
          <Option
            icon="shield"
            label="Require my approval"
            hint="Agent runs they start wait for your OK."
            control={(ids) => (
              <Switch {...ids} checked={share.requireApproval} onChange={(requireApproval) => update({ requireApproval })} />
            )}
          />
          <Option
            icon="terminal"
            label="Terminal"
            tone={share.terminal === "control" ? "risk" : undefined}
            hint={
              share.terminal === "control"
                ? `A shell on your whole computer${session ? " while the session is live" : ""}. Approval doesn't hold it.`
                : undefined
            }
            control={({ labelledBy }) => (
              <Segmented labelledBy={labelledBy} value={share.terminal} options={TERMINAL} onChange={(terminal) => update({ terminal })} />
            )}
          />
          <DevServers servers={servers} excluded={share.excludedPorts} onExclude={(excludedPorts) => update({ excludedPorts })} />
          <PortsEditor ports={share.extraPorts} onChange={(extraPorts) => update({ extraPorts })} />
          {isShared(share) ? <PerProject share={share} update={update} projects={projects} /> : null}
        </div>
      ) : null}
    </div>
  );
}

/** Each shared project setting by setting; with all projects shared, any one can be set apart. */
function PerProject({ share, update, projects: { projects } }: { share: Share; update: UpdateShare; projects: LocalProjects }) {
  const ordered = inListOrder(projects ?? []);
  const listed = ordered.filter((p) => share.projects[p.id]);
  const all = share.allProjects;
  const setProject = (id: string, access: ProjectShare | null) => {
    const { [id]: _, ...others } = share.projects;
    update({ projects: access ? { ...others, [id]: access } : others });
  };
  return (
    <div className="per-project">
      <p className="advanced-title">Per project</p>
      {all ? (
        <ProjectCard
          title="All projects"
          project={null}
          access={{ ...all, chats: { type: "all" } }}
          approval={share.requireApproval}
          onChange={({ chats: _, ...a }) => update({ allProjects: a })}
        />
      ) : null}
      {listed.map((p) => (
        <ProjectCard
          key={p.id}
          title={p.title}
          project={p}
          access={share.projects[p.id]}
          approval={share.requireApproval}
          onChange={(a) => setProject(p.id, a)}
          remove={all ? { label: `Same as all projects for ${p.title}`, onClick: () => setProject(p.id, null) } : undefined}
        />
      ))}
      {all && listed.length < ordered.length ? (
        <ProjectPicker
          label="Set one apart"
          projects={ordered.filter((p) => !share.projects[p.id])}
          onPick={(id) => setProject(id, { ...all, chats: { type: "all" } })}
        />
      ) : null}
    </div>
  );
}
