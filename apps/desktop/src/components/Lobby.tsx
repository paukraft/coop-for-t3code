import type { ReactNode } from "react";
import type { Me } from "../types";
import { Avatar, EmptySeat } from "./ui/Avatar";

/**
 * You, a dotted line, and player 2's seat: empty, or someone in it. The line flows while waiting,
 * and is solid once you are together.
 */
export function Lobby({
  me,
  line = "idle",
  other = null,
}: {
  me: Me;
  line?: "idle" | "waiting" | "joined";
  /** Who sits in seat 2: a face (or a `Stranger`) and a name. */
  other?: { face: ReactNode; name: string } | null;
}) {
  const waiting = line === "waiting";
  return (
    <div className={`lobby${line === "idle" ? "" : ` is-${line}`}`}>
      <div className="seat">
        <Avatar seed={me.id} size="lg" ring />
        <span className="seat-name display truncate">{me.name}</span>
      </div>
      <svg className="lobby-line" viewBox="0 0 72 4" preserveAspectRatio="none" aria-hidden>
        <path d="M2 2h68" />
      </svg>
      <div className="seat">
        {other ? other.face : <EmptySeat />}
        <span className={`seat-name display truncate${other ? "" : " muted"}`}>
          {other ? other.name : waiting ? "Waiting…" : "Friend"}
        </span>
      </div>
    </div>
  );
}
