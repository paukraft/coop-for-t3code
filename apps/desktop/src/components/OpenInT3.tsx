import { waitingInT3 } from "../format";
import type { Friend } from "../types";
import type { FriendActions } from "../App";

/**
 * What a friend shares with me that waits on their environment being in my T3 Code, and the one
 * click that adds it. Nothing when nothing waits: once added, it just works and says nothing.
 */
export function OpenInT3({ friend: f, actions }: { friend: Friend; actions: FriendActions }) {
  const what = waitingInT3(f);
  if (what === null) return null;
  return (
    <div className="open-in-t3">
      <p className="open-in-t3-text">
        <span>
          {f.name} shares <b>{what}</b> with you
        </span>
        <span className="hint">T3 Code asks once to confirm.</span>
      </p>
      <button type="button" className="btn btn-signal btn-xs" onClick={() => actions.pair(f)}>
        Open in T3 Code
      </button>
    </div>
  );
}
