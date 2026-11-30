import type { ReactNode } from "react";
import type { Friend, Me, PendingInvite } from "../types";
import type { ShowToast } from "../App";
import { Icon } from "./ui/Icon";
import { Scroll, SubHeader } from "./ui/layout";
import { InviteCard } from "./InviteCard";

/** Invite someone, and let in who asks with the code. */
export function AddFriend({
  me,
  invites,
  friends,
  requests,
  onShowFriend,
  toast,
  onBack,
}: {
  me: Me;
  invites: PendingInvite[];
  friends: Friend[];
  /** Who asks to be friends. */
  requests: ReactNode;
  onShowFriend: (id: string) => void;
  toast: ShowToast;
  onBack: () => void;
}) {
  return (
    <>
      <SubHeader title="Invite a friend" onBack={onBack} />
      <Scroll className="stack">
        {requests}
        <InviteCard me={me} invites={invites} friends={friends} onShowFriend={onShowFriend} toast={toast} />
      </Scroll>
      <footer className="footer is-note">
        <Icon name="lock" size={14} />
        Direct when possible. Always end-to-end encrypted.
      </footer>
    </>
  );
}
