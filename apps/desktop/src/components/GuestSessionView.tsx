import { useState } from "react";
import { call, errorText } from "../api";
import { presenceOf } from "../format";
import type { Friend, SessionInfo } from "../types";
import type { FriendActions, ShowToast } from "../App";
import { Avatar } from "./ui/Avatar";
import { Switch } from "./ui/choice";
import { Icon } from "./ui/Icon";
import { Notice, Option, Scroll, SubHeader } from "./ui/layout";
import { LinkLine } from "./ui/LinkLine";
import { OpenInT3 } from "./OpenInT3";
import { LiveSign } from "./Sessions";
import { useNow } from "./ui/useNow";
import { PortList } from "./PortList";

/**
 * A friend's session I am in (or just joined): who hosts it, whether it shows in my T3 Code, what
 * they share with me and their dev servers, and Leave. What they share is everything they give me,
 * this session included: their app doesn't say what comes from which.
 */
export function GuestSessionView({
  host,
  session,
  joined,
  actions,
  toast,
  onBack,
}: {
  host: Friend;
  session: SessionInfo;
  /** false while my Join is on its way to them. */
  joined: boolean;
  actions: FriendActions;
  toast: ShowToast;
  onBack: () => void;
}) {
  const [leaving, setLeaving] = useState(false);
  const now = useNow(30_000);
  const away = host.showInT3 ? null : "Hidden from your T3 Code.";
  const leave = () =>
    call("leave_session", { friendId: host.id, sessionId: session.id }).then(
      () => {
        toast(`You left ${session.name}`, "info");
        onBack();
      },
      (e) => toast(errorText(e)),
    );
  return (
    <>
      <SubHeader title={session.name} onBack={onBack} />
      <Scroll className="stack">
        <section className="card people" aria-label="Host">
          <div className="person">
            <Avatar seed={host.id} presence={presenceOf(host.link)} size="sm" />
            <div className="person-id">
              <span className="person-name truncate">{host.name} hosts</span>
              <LinkLine link={host.link} />
            </div>
            {!joined ? (
              <span className="person-note">Joining…</span>
            ) : session.live && session.liveSince !== null ? (
              <LiveSign since={session.liveSince} now={now} />
            ) : session.live ? (
              <span className="live-sign">
                <i className="live-dot" aria-hidden />
                Live
              </span>
            ) : (
              <span className="person-note">Not running</span>
            )}
          </div>
        </section>

        <section className="card toggle-card">
          <Option
            label="Show in my T3 Code"
            hint={`Applies to everything ${host.name} shares with you.`}
            control={(ids) => <Switch {...ids} checked={host.showInT3} onChange={(on) => actions.setShowInT3(host, on)} />}
          />
        </section>

        <OpenInT3 friend={host} actions={actions} />

        <section className="card" aria-labelledby="guest-shares">
          <h2 id="guest-shares" className="card-title display">
            Shared with you
          </h2>
          {!away && host.sharedProjects.length ? (
            <ul className="their-shares">
              {host.sharedProjects.map((title, i) => (
                <li key={i}>
                  <Icon name="folder" size={14} />
                  <span className="truncate">{title}</span>
                </li>
              ))}
            </ul>
          ) : (
            <p className="hint">{away ??  (session.live ? "Nothing yet." : `Shows up once ${host.name} starts it.`)}</p>
          )}
        </section>

        <section className="card" aria-labelledby="guest-ports">
          <h2 id="guest-ports" className="card-title display">
            Dev servers
          </h2>
          {!away && host.sharedPorts.length ? (
            <PortList friend={host} actions={actions} />
          ) : (
            <p className="hint">{away ?? `${host.name}'s dev servers show up here, to open in your browser.`}</p>
          )}
        </section>

        {joined ? (
          leaving ? (
            <Notice
              role="alert"
              action={
                <div className="actions">
                  <button type="button" className="btn btn-ghost btn-xs" onClick={() => setLeaving(false)} autoFocus>
                    Cancel
                  </button>
                  <button type="button" className="btn btn-key btn-xs" onClick={leave}>
                    Leave
                  </button>
                </div>
              }
            >
              Leave {session.name}? What it gives you ends right away; {host.name} can invite you again.
            </Notice>
          ) : (
            <button type="button" className="btn btn-ghost btn-sm remove-link" onClick={() => setLeaving(true)}>
              Leave session…
            </button>
          )
        ) : null}
        <button type="button" className="btn btn-ghost btn-sm remove-link" onClick={() => actions.showFriend(host.id)}>
          About {host.name}
        </button>
      </Scroll>
    </>
  );
}
