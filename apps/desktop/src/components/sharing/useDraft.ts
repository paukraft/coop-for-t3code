import { useEffect, useRef, useState } from "react";
import { errorText } from "../../api";
import type { ShowToast } from "../../App";

/**
 * `stored` as last edited here, saved in the background one save at a time: edits made during a
 * save are sent together after it (latest wins). The edit shows until `stored` changes with nothing
 * left to save. A failed save drops it and every edit built on it, falling back to `stored`.
 * Without `save` (nothing to save to yet), edits just stay here.
 */
export function useDraft<T>(
  stored: T,
  save: ((value: T) => Promise<unknown>) | null,
  toast: ShowToast,
): [T, (patch: Partial<T>) => void] {
  const [draft, setDraft] = useState<T | null>(null);
  const queue = useRef<{ saving: boolean; next: T | null }>({ saving: false, next: null });

  useEffect(() => {
    if (!queue.current.saving) setDraft(null);
  }, [stored]);

  const flush = (send: (value: T) => Promise<unknown>) => {
    const q = queue.current;
    const value = q.next;
    if (value === null) return;
    q.saving = true;
    q.next = null;
    send(value).then(
      () => {
        q.saving = false;
        flush(send);
      },
      (e) => {
        q.saving = false;
        q.next = null;
        toast(`Couldn't save: ${errorText(e)}`);
        setDraft(null);
      },
    );
  };

  const value = draft ?? stored;
  const update = (patch: Partial<T>) => {
    const next = { ...value, ...patch };
    setDraft(next);
    if (!save) return;
    queue.current.next = next;
    if (!queue.current.saving) flush(save);
  };
  return [value, update];
}
