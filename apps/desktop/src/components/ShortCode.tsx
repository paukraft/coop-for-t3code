import type { ReactNode } from "react";
import type { ShortCodeStatus } from "../types";
import { Icon, Spinner } from "./ui/Icon";

/** `K7QM-2XPD` as keycaps, for inside a `.code`. */
export function Keycaps({ code }: { code: string }) {
  return <>{[...code].map((c, i) => (c === "-" ? <i key={i} /> : <span key={i}>{c}</span>))}</>;
}

/** Whether someone typing the code finds it, now or a few seconds from now. */
export const usable = (status: ShortCodeStatus) => status === "starting" || status === "ready" || status === "unpublished";

/** What a code's status means, in a line; `ready` says what the caller passes. */
export function statusText(status: ShortCodeStatus, ready: ReactNode): ReactNode {
  switch (status) {
    case "starting":
      return "Getting the code ready…";
    case "ready":
      return ready;
    case "unpublished":
      return "No internet yet: works on this network only";
    case "expired":
      return "The code ran out. Send the full link instead.";
    case "collision":
    case "failed":
      return "The code couldn't be set up. Send the full link instead.";
  }
}

/** The status's mark; `ready` shows `ready` (e.g. how long it has left). */
export function StatusIcon({ status, ready }: { status: ShortCodeStatus; ready: ReactNode }) {
  if (status === "starting") return <Spinner size={16} />;
  if (status === "unpublished") return <Icon name="globe" size={14} />;
  if (status !== "ready") return <Icon name="alert" size={14} />;
  return ready;
}
