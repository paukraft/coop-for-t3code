import { useMemo, useState } from "react";
import { call, errorText, type LocalProjects } from "../api";
import { listing } from "../format";
import type { AppState, Friend, LocalProject, Session, Share } from "../types";
import type { SessionActions, ShowToast } from "../App";
import { Spinner } from "./ui/Icon";
import { Notice, Scroll, SubHeader } from "./ui/layout";
import { useNow } from "./ui/useNow";
import { LiveSign } from "./Sessions";
import { SessionCode } from "./SessionCode";
import { Knocks } from "./Knocks";
import { People } from "./People";
import { ShareSheet } from "./sharing/ShareSheet";
import { EMPTY_SHARE, sharesAnything } from "./sharing/share";
import { inListOrder } from "./sharing/projects";
import { useDraft } from "./sharing/useDraft";

/** What a session is made of, as `update_session` takes it. Who is in it changes on its own. */
interface Fields {
  name: string;
  share: Share;
}

const NAME_MAX = 64;

/** A name from what is picked: "pixel-kart with Max", "Everything with Max and Jonas", "With Max". */
function nameFor(share: Share, people: string[], everyone: Friend[], projects: LocalProject[] | null): string {
  const names = people.flatMap((id) => everyone.find((f) => f.id === id)?.name ?? []);
  const titles = inListOrder(projects ?? [])
    .filter((p) => share.projects[p.id])
    .map((p) => p.title);
  const what = share.allProjects ? "Everything" : titles.length > 1 ? `${titles[0]} + ${titles.length - 1}` : titles[0];
  const who = names.length ? listing(names) : null;
  const name = what && who ? `${what} with ${who}` : what || (who ? `With ${who}` : "New session");
  return name.slice(0, NAME_MAX);
}

interface Props {
  /** null: a new one, saved on Start. */
  sessionId: string | null;
  /** Friends a new one invites on Start. */
  preselected: string[];
  state: AppState;
  projects: LocalProjects;
  actions: SessionActions;
  toast: ShowToast;
  onBack: () => void;
}

/**
 * One session: its code, who, what, Start or Stop. A saved one saves every edit; live, it applies at
 * once. A new one stays open once started, its code ready to hand out.
 */
export function SessionView({ sessionId, preselected, state, projects, actions, toast, onBack }: Props) {
  const [id, setId] = useState(sessionId);
  const session = state.sessions.find((s) => s.id === id);
  const blank = useMemo<Fields>(() => ({ name: "", share: EMPTY_SHARE }), []);
  const stored = useMemo<Fields>(() => (session ? { name: session.name, share: session.share } : blank), [session, blank]);
  // A new one's friends to invite on Start; a saved one's people change at once.
  const [toInvite, setToInvite] = useState(preselected);
  const [fields, setFields] = useDraft(
    stored,
    session ? (f: Fields) => call("update_session", { sessionId: session.id, ...f }) : null,
    toast,
  );
  const [starting, setStarting] = useState(false);
  // Created, but not in `state` yet: nothing to save edits to, and Start would create it again.
  const busy = starting || (id !== null && !session);
  const update = (patch: Partial<Fields>) => {
    if (!busy) setFields(patch);
  };
  const [deleting, setDeleting] = useState(false);
  const now = useNow(30_000);

  const members = session?.friends ?? [];
  const invited = session?.invited ?? toInvite;
  const suggested = nameFor(fields.share, [...members, ...invited], state.friends, projects.projects);
  const name = fields.name || suggested;
  const live = session?.liveSince ?? null;

  const startNew = () => {
    setStarting(true);
    call("create_session", { name, invite: toInvite, share: fields.share, start: true })
      .then(setId, (e) => toast(errorText(e)))
      .finally(() => setStarting(false));
  };
  const remove = () => {
    if (!id) return;
    call("delete_session", { sessionId: id }).then(onBack, (e) => toast(errorText(e)));
  };
  const invite = (friendId: string) => {
    if (busy) return;
    if (session) void call("invite_to_session", { sessionId: session.id, friendId }).catch((e) => toast(errorText(e)));
    else setToInvite((ids) => [...ids, friendId]);
  };
  const takeOut = (friendId: string) => {
    if (busy) return;
    if (session) void call("remove_from_session", { sessionId: session.id, friendId }).catch((e) => toast(errorText(e)));
    else setToInvite((ids) => ids.filter((id) => id !== friendId));
  };
  return (
    <>
      <SubHeader
        title={<NameField key={stored.name} name={fields.name} placeholder={suggested} required={!!session} onCommit={(n) => update({ name: n })} />}
        onBack={onBack}
      />
      <Scroll className="stack">
        {session ? <SessionKnocks session={session} state={state} actions={actions} toast={toast} /> : null}
        {session ? <SessionCode session={session} toast={toast} /> : null}
        <People
          members={members}
          ready={session?.ready ?? []}
          invited={invited}
          friends={state.friends}
          session={session ?? null}
          live={live !== null}
          onInvite={invite}
          onRemove={takeOut}
          toast={toast}
        />
        <ShareSheet
          share={fields.share}
          update={(patch) => update({ share: { ...fields.share, ...patch } })}
          projects={projects}
          servers={session?.devServers ?? []}
          session
        />
        {session ? (
          deleting ? (
            <Notice
              role="alert"
              action={
                <div className="actions">
                  <button type="button" className="btn btn-ghost btn-xs" onClick={() => setDeleting(false)} autoFocus>
                    Cancel
                  </button>
                  <button type="button" className="btn btn-key btn-xs" onClick={remove}>
                    Delete
                  </button>
                </div>
              }
            >
              Delete {session.name}?{live !== null ? " It stops now." : ""}
            </Notice>
          ) : (
            <button type="button" className="btn btn-ghost btn-sm remove-link" onClick={() => setDeleting(true)}>
              Delete session…
            </button>
          )
        ) : null}
      </Scroll>
      <footer className="footer session-foot">
        {live !== null ? (
          <>
            <LiveSign since={live} now={now} />
            <span className="spacer" />
            <button type="button" className="btn btn-key btn-sm" onClick={() => session && actions.stop(session)}>
              Stop
            </button>
          </>
        ) : (
          <>
            <span>{session ? "Not live" : "Nothing shared until you start"}</span>
            <span className="spacer" />
            <button
              type="button"
              className="btn btn-signal btn-sm"
              disabled={busy || !sharesAnything(fields.share)}
              aria-busy={busy}
              onClick={() => (session ? actions.start(session) : startNew())}
            >
              {busy ? <Spinner /> : null} Start
            </button>
          </>
        )}
      </footer>
    </>
  );
}

/**
 * The session's name, as the view's title: kept on Enter or when it loses focus. Empty means
 * `placeholder` while new; a saved session can't be nameless, so an empty one goes back.
 */
function NameField({
  name,
  placeholder,
  required,
  onCommit,
}: {
  name: string;
  placeholder: string;
  required: boolean;
  onCommit: (name: string) => void;
}) {
  const commit = (input: HTMLInputElement) => {
    const next = input.value.trim();
    if (next === name) return;
    if (!next && required) input.value = name;
    else onCommit(next);
  };
  return (
    <input
      className="title-input display"
      aria-label="Session name"
      defaultValue={name}
      placeholder={placeholder}
      maxLength={NAME_MAX}
      onBlur={(e) => commit(e.currentTarget)}
      onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
      autoComplete="off"
      spellCheck={false}
    />
  );
}

/** Who asks to join this session, right where its host is looking. */
function SessionKnocks({ session, state, actions, toast }: { session: Session; state: AppState; actions: SessionActions; toast: ShowToast }) {
  const knocks = state.knocks.filter((k) => k.sessionId === session.id);
  return <Knocks knocks={knocks} friends={state.friends} sessions={state.sessions} actions={actions} toast={toast} />;
}
