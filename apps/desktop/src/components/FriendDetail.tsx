import { useEffect, useState } from "react";
import { call, errorText, type LocalProjects } from "../api";
import { listing, presenceOf } from "../format";
import type { Friend, Me, Session } from "../types";
import type { FriendActions, ShowToast } from "../App";
import { Avatar, toneOf } from "./ui/Avatar";
import { Switch, Tabs, tabPanelProps } from "./ui/choice";
import { Icon, Spinner } from "./ui/Icon";
import { Notice, Option, Scroll, SubHeader } from "./ui/layout";
import { LinkLine } from "./ui/LinkLine";
import { ShareSheet } from "./sharing/ShareSheet";
import { sharesAnything } from "./sharing/share";
import { useDraft } from "./sharing/useDraft";
import { TheyShare } from "./TheyShare";

type Tab = "mine" | "theirs";
const TABS_ID = "friend";

interface Props {
  friend: Friend;
  me: Me;
  /** Mine: the live ones they are in get a mention. */
  sessions: Session[];
  projects: LocalProjects;
  actions: FriendActions;
  /** Opens a new session with them picked. */
  onStartSession: () => void;
  toast: ShowToast;
  onBack: () => void;
}

export function FriendDetail({ friend, me, sessions, projects, actions, onStartSession, toast, onBack }: Props) {
  const [tab, setTab] = useState<Tab>("mine");
  const [removing, setRemoving] = useState(false);
  const removedYou = friend.link.status === "removedYou";

  return (
    <div className={`detail tone-${toneOf(friend.id)}`}>
      <SubHeader
        title={friend.name}
        meta={<LinkLine link={friend.link} />}
        lead={<Avatar seed={friend.id} presence={presenceOf(friend.link)} size="sm" ring />}
        onBack={onBack}
      />
      {removedYou ? (
        <RemovedYou friend={friend} me={me} toast={toast} />
      ) : removing ? (
        <RemoveFriend friend={friend} me={me} toast={toast} onCancel={() => setRemoving(false)} />
      ) : (
        <>
          <Tabs
            id={TABS_ID}
            value={tab}
            onChange={setTab}
            tabs={[
              { value: "mine", label: "Permanent access", name: `Permanent access for ${friend.name}` },
              {
                value: "theirs",
                label: <span className="truncate">{friend.name} shares</span>,
                name: `${friend.name} shares with you`,
              },
            ]}
          />
          <Scroll key={tab} className="stack tab-panel" {...tabPanelProps(TABS_ID, tab)}>
            {tab === "mine" ? (
              <PermanentAccess
                friend={friend}
                live={sessions.filter((s) => s.liveSince !== null && s.friends.includes(friend.id))}
                projects={projects}
                onStartSession={onStartSession}
                toast={toast}
              />
            ) : (
              <TheyShare friend={friend} actions={actions} toast={toast} />
            )}
            <button type="button" className="btn btn-ghost btn-sm remove-link" onClick={() => setRemoving(true)}>
              <Icon name="unlink" size={14} /> Remove {friend.name}…
            </button>
          </Scroll>
        </>
      )}
    </div>
  );
}

/**
 * The permanent access I give this one friend, apart from any session: on whenever we are both
 * online, until I turn it off. Above it the switch that pauses everything with them, sessions too.
 * Nothing given yet: an offer, with a session as the lighter way.
 */
function PermanentAccess({
  friend,
  live,
  projects,
  onStartSession,
  toast,
}: {
  friend: Friend;
  live: Session[];
  projects: LocalProjects;
  onStartSession: () => void;
  toast: ShowToast;
}) {
  const [policy, update] = useDraft(
    friend.share,
    (policy) => call("set_share_policy", { friendId: friend.id, policy }),
    toast,
  );
  const [giving, setGiving] = useState(false);
  const none = !sharesAnything(policy);
  return (
    <>
      <section className="card toggle-card">
        <Option
          label={`Share with ${friend.name}`}
          hint={[
            policy.paused
              ? "Paused: nothing reaches them, sessions included."
              : friend.hidesMine
                ? null
                : "Off pauses everything with them, sessions too.",
            friend.hidesMine ? `${friend.name} turned your sharing off on their side.` : null,
          ]
            .filter(Boolean)
            .join(" ")}
          control={(ids) => <Switch {...ids} checked={!policy.paused} onChange={(on) => update({ paused: !on })} />}
        />
        {live.length ? (
          <p className="in-session truncate">
            Also in {listing(live.map((s) => s.name))}, live now.
          </p>
        ) : null}
      </section>
      {none && !giving ? (
        <section className="card permanent is-empty" aria-labelledby="permanent-head">
          <h2 id="permanent-head" className="permanent-title display">
            Permanent access
          </h2>
          <p className="lede">
            Standing access for {friend.name}: on whenever you're both online, until you turn it off. Just for now? A
            session is enough.
          </p>
          <div className="permanent-offer">
            <button type="button" className="btn btn-key btn-sm" onClick={() => setGiving(true)}>
              Give permanent access
            </button>
            <button type="button" className="btn btn-ghost btn-sm" onClick={onStartSession}>
              Start a session
            </button>
          </div>
        </section>
      ) : (
        <div className={`sheet${policy.paused ? " is-paused" : ""}`}>
          <ShareSheet
            share={policy}
            update={update}
            projects={projects}
            servers={policy.paused ? [] : friend.devServers}
            lead={
              <header className="permanent">
                <h2 className="permanent-title display">Permanent access</h2>
                <p className="hint">
                  On whenever you're both online, until you turn it off. For something temporary, start a session.
                </p>
              </header>
            }
          />
        </div>
      )}
    </>
  );
}

/** Removes the friend; on success they leave the state and the app returns to the list. */
function useRemove(friend: Friend, toast: ShowToast) {
  const [busy, setBusy] = useState(false);
  const remove = () => {
    setBusy(true);
    call("remove_friend", { friendId: friend.id }).then(
      () => toast(`${friend.name} removed`, "info"),
      (e) => {
        toast(errorText(e));
        setBusy(false);
      },
    );
  };
  return { busy, remove };
}

/** The app empties a paired friend's environment in T3 Code; only the user can remove it there. */
function T3CodeLeftover({ friend }: { friend: Friend }) {
  return friend.inT3Code ? (
    <Notice>
      Their projects and chats leave T3 Code too. Only the name stays, until you remove it there under Settings →
      Connections.
    </Notice>
  ) : null;
}

/** You and them, with the line between you cut. */
function Parting({ friend, me }: { friend: Friend; me: Me }) {
  return (
    <div className="lobby is-parted" aria-hidden>
      <Avatar seed={me.id} size="lg" />
      <span className="lobby-cut">
        <Icon name="close" size={14} />
      </span>
      <Avatar seed={friend.id} presence="gone" size="lg" />
    </div>
  );
}

/** They removed me: all that is left to do is remove them too. */
function RemovedYou({ friend, me, toast }: { friend: Friend; me: Me; toast: ShowToast }) {
  const { busy, remove } = useRemove(friend, toast);
  return (
    <Scroll className="stack">
      <section className="card parting" aria-labelledby="removed-head">
        <Parting friend={friend} me={me} />
        <h2 id="removed-head" className="parting-title display">
          {friend.name} removed you
        </h2>
        <p className="lede">Nothing is shared between you anymore. To be friends again, one of you sends a new invite.</p>
        <T3CodeLeftover friend={friend} />
        <div className="actions">
          <button type="button" className="btn btn-key" onClick={remove} disabled={busy} aria-busy={busy}>
            {busy ? <Spinner /> : null} Remove {friend.name} from your list
          </button>
        </div>
      </section>
    </Scroll>
  );
}

function RemoveFriend({ friend, me, toast, onCancel }: { friend: Friend; me: Me; toast: ShowToast; onCancel: () => void }) {
  const { busy, remove } = useRemove(friend, toast);
  // Escape cancels here instead of leaving the view: capture phase, ahead of SubHeader's handler
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      onCancel();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onCancel]);

  return (
    <Scroll className="stack">
      <section className="card parting" role="alertdialog" aria-labelledby="remove-head" aria-describedby="remove-body">
        <Parting friend={friend} me={me} />
        <h2 id="remove-head" className="parting-title display">
          Remove {friend.name}?
        </h2>
        <p id="remove-body" className="lede">
          This disconnects {friend.name} right away and stops everything you share with each other. To be friends again,
          one of you sends a new invite.
        </p>
        <T3CodeLeftover friend={friend} />
        <div className="actions">
          <button type="button" className="btn btn-ghost" onClick={onCancel} disabled={busy} autoFocus>
            Cancel
          </button>
          <button type="button" className="btn btn-key" onClick={remove} disabled={busy} aria-busy={busy}>
            {busy ? <Spinner /> : null} Remove {friend.name}
          </button>
        </div>
      </section>
    </Scroll>
  );
}
