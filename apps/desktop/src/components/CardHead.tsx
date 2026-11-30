import type { ReactNode } from "react";
import { Icon } from "./ui/Icon";

/**
 * The head of a card about people (a friend, a running session): their face, a name that opens
 * the card from anywhere in the head, a status line under it, then the card's own control.
 */
export function CardHead({
  face,
  name,
  status,
  onOpen,
  children,
}: {
  face: ReactNode;
  name: string;
  status: ReactNode;
  onOpen: () => void;
  /** Sits above the head's hit area, before the chevron. */
  children?: ReactNode;
}) {
  return (
    <div className="friend-head">
      {face}
      <div className="friend-id">
        <button type="button" className="friend-open" onClick={onOpen}>
          <span className="friend-name display truncate">{name}</span>
        </button>
        {status}
      </div>
      {children}
      <Icon name="chevron" />
    </div>
  );
}
