import { linkText } from "../../format";
import type { Link } from "../../types";

/** Bars lit: 4 direct, 2 relayed; a sweep while the route is measured; none offline. */
function Ping({ link }: { link: Link }) {
  const state =
    link.status !== "online" ? "off" : link.path === null ? "measuring" : link.path.kind === "direct" ? "direct" : "relayed";
  return (
    <span className={`ping is-${state}`} aria-hidden>
      <i />
      <i />
      <i />
      <i />
    </span>
  );
}

/** How a friend is connected, in bars and words. */
export function LinkLine({ link }: { link: Link }) {
  return (
    <span className="link-line">
      {link.status === "online" ? <Ping link={link} /> : null}
      <span className="num truncate">{linkText(link)}</span>
    </span>
  );
}
