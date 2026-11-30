import { useEffect, useState } from "react";
import { call, copyText, errorText } from "../api";
import { timeLeft } from "../format";
import type { CreatedInvite, Friend, Me, PendingInvite, ShortCodeState } from "../types";
import type { ShowToast } from "../App";
import { Avatar } from "./ui/Avatar";
import { Icon, Spinner } from "./ui/Icon";
import { useNow } from "./ui/useNow";
import { Lobby } from "./Lobby";
import { Keycaps, StatusIcon, statusText, usable } from "./ShortCode";

/** The invite created here. */
interface Created {
  invite: CreatedInvite;
  /** The state listed it since: until then, its absence says nothing. */
  listed: boolean;
}

/**
 * Creates a one-time invite and shows it until used (then who joined), cancelled or expired.
 * `invites`: the unexpired ones this card speaks for.
 */
export function InviteCard({
  me,
  invites,
  friends,
  onShowFriend,
  toast,
}: {
  me: Me;
  invites: PendingInvite[];
  friends: Friend[];
  onShowFriend: (id: string) => void;
  toast: ShowToast;
}) {
  const [created, setCreated] = useState<Created | null>(null);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState<"code" | "link" | null>(null);
  const now = useNow(30_000);

  const listed = created ? invites.find((i) => i.id === created.invite.id) : undefined;
  const seen = listed !== undefined;
  useEffect(() => {
    if (created && seen && !created.listed) setCreated({ ...created, listed: true });
  }, [seen, created]);

  const create = () => {
    setBusy(true);
    call("create_invite", undefined)
      .then(
        (invite) => {
          setCreated({ invite, listed: false });
          setCopied(null);
        },
        (e) => toast(errorText(e)),
      )
      .finally(() => setBusy(false));
  };
  const copy = (what: "code" | "link", text: string) =>
    copyText(text).then(
      () => setCopied(what),
      (e) => toast(`Couldn't copy: ${errorText(e)}`),
    );
  const cancel = (id: string) => {
    if (id === created?.invite.id) setCreated(null);
    call("cancel_invite", { id }).catch((e) => toast(errorText(e)));
  };

  // Not pending (any more): used by whoever redeemed it, else it ran out.
  const redeemedBy = listed?.redeemedBy;
  const pending = seen && !redeemedBy;
  const newFriend = redeemedBy ? friends.find((f) => f.id === redeemedBy) : undefined;
  const expired = created !== null && created.invite.expiresAt <= now;
  const open = created && (pending || (!created.listed && !newFriend && !expired)) ? created.invite : null;
  const others = invites.filter((i) => i.id !== created?.invite.id && !i.redeemedBy);
  const createButton = (label: string, look = "btn-signal") => (
    <button type="button" className={`btn ${look}`} onClick={create} disabled={busy} aria-busy={busy}>
      {busy ? <Spinner /> : <Icon name="plus" size={14} />} {label}
    </button>
  );

  return (
    <section className="card invite-card" aria-label="Invite someone">
      <Lobby
        me={me}
        line={open ? "waiting" : newFriend ? "joined" : "idle"}
        other={open || !newFriend ? null : { face: <Avatar seed={newFriend.id} size="lg" ring />, name: newFriend.name }}
      />
      {open ? (
        <>
          <ShortCode
            invite={open}
            state={listed?.shortCode ?? null}
            now={now}
            copied={copied === "code"}
            onCopy={() => copy("code", open.shortCode)}
          />
          <div className="link-row">
            <button type="button" className="btn btn-key btn-sm" onClick={() => copy("link", open.code)}>
              <Icon name={copied === "link" ? "check" : "link"} size={14} />
              {copied === "link" ? "Link copied" : "Copy full link"}
            </button>
            <span className="hint num">Works for {timeLeft(open.expiresAt, now)}</span>
            <span className="spacer" />
            <button type="button" className="btn btn-ghost btn-sm" onClick={() => cancel(open.id)}>
              Cancel invite
            </button>
          </div>
        </>
      ) : newFriend ? (
        <div className="invite-end" role="status">
          <p className="lede">Your invite was used. {newFriend.name} is in your list.</p>
          <div className="invite-end-actions">
            <button type="button" className="btn btn-signal" onClick={() => onShowFriend(newFriend.id)}>
              Choose what to share
            </button>
            {createButton("New invite", "btn-key")}
          </div>
        </div>
      ) : (
        <div className="invite-end" role={expired ? "status" : undefined}>
          <p className="lede">{expired ? "Your invite expired. Create a new one." : "Get a one-time code to read out or send in any chat."}</p>
          {createButton("Create invite")}
        </div>
      )}
      {others.length > 0 ? (
        <ul className="earlier">
          {others.map((i) => (
            <li key={i.id}>
              <Icon name="link" size={14} />
              <span className="hint num">Earlier invite · works for {timeLeft(i.expiresAt, now)}</span>
              <span className="spacer" />
              <button type="button" className="btn btn-ghost btn-xs" onClick={() => cancel(i.id)}>
                Cancel
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}

const CODE_LIFETIME = 60 * 60_000;

/** The short code as keycaps, and whether a friend can use it yet. */
function ShortCode({
  invite,
  state,
  now,
  copied,
  onCopy,
}: {
  invite: CreatedInvite;
  /** null until the invite is listed. */
  state: ShortCodeState | null;
  now: number;
  copied: boolean;
  onCopy: () => void;
}) {
  const status = state?.status ?? "starting";
  const live = usable(status);
  const expiresAt = state?.expiresAt ?? invite.shortCodeExpiresAt;
  const left = Math.min(1, Math.max(0, (expiresAt - now) / CODE_LIFETIME));
  return (
    <>
      <p className="lede">{live ? "Read this code to your friend, or send it in any chat. They ask, you accept." : "This code can't be used anymore."}</p>
      <output className={`code${live ? "" : " is-dead"}`} aria-label={`Invite code ${invite.shortCode}`}>
        <Keycaps code={invite.shortCode} />
      </output>
      <div className="code-actions">
        <p className={`code-status${live ? "" : " is-problem"}`} role="status">
          <StatusIcon status={status} ready={<ExpiryRing left={left} />} />
          <span>{statusText(status, `Code works for ${timeLeft(expiresAt, now)}`)}</span>
        </p>
        <button type="button" className="btn btn-signal" onClick={onCopy} disabled={!live}>
          <Icon name={copied ? "check" : "copy"} size={14} /> {copied ? "Copied" : "Copy code"}
        </button>
      </div>
    </>
  );
}

/** How much of its hour is left, as a draining ring. */
function ExpiryRing({ left }: { left: number }) {
  const angle = left * 2 * Math.PI;
  const [x, y] = [8 + 6 * Math.sin(angle), 8 - 6 * Math.cos(angle)];
  return (
    <svg className="expiry-ring" width="16" height="16" viewBox="0 0 16 16" aria-hidden>
      <circle cx="8" cy="8" r="6" />
      {left >= 0.999 ? <circle className="expiry-left" cx="8" cy="8" r="6" /> : <path className="expiry-left" d={`M8 2A6 6 0 ${left > 0.5 ? 1 : 0} 1 ${x} ${y}`} />}
    </svg>
  );
}
