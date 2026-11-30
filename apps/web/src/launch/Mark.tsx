// What to look at, in red: an outline that follows what it's around, and an arrow drawn to it.
import { useLayoutEffect, useState } from "react";
import { clamp, inOut, spring } from "./motion";

export interface Pt {
  x: number;
  y: number;
}
/** A box on the frame. */
export interface Rect extends Pt {
  w: number;
  h: number;
}

/** The box of `el`, on the frame; inside an iframe, through the iframe's own box and scale. */
export function boxOf(el: Element | null | undefined): Rect | null {
  if (!el) return null;
  const r = el.getBoundingClientRect();
  const frame = el.ownerDocument.defaultView?.frameElement as HTMLElement | null | undefined;
  if (!frame) return { x: r.x, y: r.y, w: r.width, h: r.height };
  const at = frame.getBoundingClientRect();
  const zoom = at.width / frame.offsetWidth;
  return { x: at.x + r.x * zoom, y: at.y + r.y * zoom, w: r.width * zoom, h: r.height * zoom };
}

/** An arrow from `tail` to `tip`, bowed to its left by `bend`. */
export interface Route {
  tail: Pt;
  tip: Pt;
  bend: number;
}

const HEAD = 24;

function Arrow({ t, at, route: { tail, tip, bend } }: { t: number; at: number; route: Route }) {
  const drawn = inOut(clamp((t - at) / 0.45));
  if (!drawn) return null;
  const [dx, dy] = [tip.x - tail.x, tip.y - tail.y];
  const length = Math.hypot(dx, dy);
  const ctrl = { x: (tail.x + tip.x) / 2 + (dy / length) * bend, y: (tail.y + tip.y) / 2 - (dx / length) * bend };
  const angle = Math.atan2(tip.y - ctrl.y, tip.x - ctrl.x);
  const barb = (turn: number) => `${tip.x - Math.cos(angle + turn) * HEAD} ${tip.y - Math.sin(angle + turn) * HEAD}`;
  const head = `M${barb(0.6)} L${tip.x} ${tip.y} L${barb(-0.6)}`;
  // drawn, it nudges toward its tip
  const nudge = drawn === 1 ? Math.sin((t - at) * 7) * 3 : 0;
  const line = { d: `M${tail.x} ${tail.y} Q${ctrl.x} ${ctrl.y} ${tip.x} ${tip.y}`, pathLength: 1, strokeDasharray: 1, strokeDashoffset: 1 - drawn };
  return (
    <g transform={`translate(${Math.cos(angle) * nudge} ${Math.sin(angle) * nudge})`}>
      {["mark-halo", "mark-ink"].map((layer) => (
        <g key={layer} className={layer}>
          <path {...line} />
          {drawn > 0.9 && <path d={head} />}
        </g>
      ))}
    </g>
  );
}

interface Props {
  t: number;
  from: number;
  to: number;
  /** what it's around, looked up each frame */
  find: () => Rect | null;
  pad?: number;
  /** the arrow, from that box, and when it's drawn */
  arrow?: (r: Rect) => Route;
  arrowAt?: number;
}

export function Mark({ t, from, to, find, pad = 6, arrow, arrowAt = from + 0.1 }: Props) {
  const [r, setRect] = useState<Rect | null>(null);
  const on = t >= from && t < to + 0.2;

  useLayoutEffect(() => {
    const next = on ? find() : null;
    if (next?.x !== r?.x || next?.y !== r?.y || next?.w !== r?.w || next?.h !== r?.h) setRect(next);
  });

  if (!on || !r) return null;
  const k = spring(t, from);
  const opacity = clamp(k * 3) * (1 - clamp((t - to) / 0.2));
  // it closes in on its box
  const out = pad + (1 - k) * 16;
  return (
    <div className="mark" style={{ opacity }}>
      <span className="mark-box" style={{ left: r.x - out, top: r.y - out, width: r.w + out * 2, height: r.h + out * 2 }} />
      {arrow && (
        <svg viewBox="0 0 1280 720">
          <Arrow t={t} at={arrowAt} route={arrow(r)} />
        </svg>
      )}
    </div>
  );
}
