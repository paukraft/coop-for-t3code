// The dev server: it runs in your friend's terminal, and your own localhost has nothing. A tunnel
// grows from the one to the other, its files run through, and you play the game. Then you ask for a
// change, their agent makes it, and the edited file runs through the tunnel into your game.
// `t` is in seconds from its start.
import type { CSSProperties } from "react";
import { toneOf } from "@coop-for-t3code/desktop/components/ui/Avatar";
import { TURNS } from "../chat";
import { YOU } from "../people";
import { BossGame, LAND, ROUND } from "./BossGame";
import { boxOf, Mark } from "./Mark";
import { clamp, mix, ramp, spring, typed } from "./motion";

/** When each thing happens, in order. */
export const DEV = {
  terminal: 0.2,
  browser: 0.45,
  command: [0.8, 1.4],
  serves: 1.65,
  tunnel: 2.9,
  loads: 3.4,
  slam: 5.1,
  change: 5.6,
  prompt: [5.8, 6.5],
  sent: 6.65,
  edited: 7.15,
  reloads: 7.4,
  hearts: 8.05,
  end: 9.6,
} as const;
/** Every slam while it's on. */
export const SLAMS = [0, 1, 2].map((n) => DEV.slam + n * ROUND);

/** The terminal and the browser, the tunnel between them. */
export const SIDES = { top: 190, left: { friend: 28, you: 762 }, width: 490 };
const GAP = { from: SIDES.left.friend + SIDES.width, to: SIDES.left.you };

/** Each file's way through: when it leaves, and how long it takes. */
const FILES = [
  ...["index.html", "main.ts", "boss.ts", "camera.ts"].map((name, i) => ({ name, at: DEV.tunnel + 0.4 + i * 0.5 })),
  { name: "boss.ts", at: DEV.reloads + 0.05 },
];
const THROUGH = 0.65;
const CHIP = 116;

function Lights() {
  return (
    <span className="lights" aria-hidden>
      <i />
      <i />
      <i />
    </span>
  );
}

export function DevServer({ t, opened }: { t: number; opened: number }) {
  if (t < 0 || opened === 1) return null;
  /** How a thing on one side comes in, and leaves with its half. */
  const enter = (side: "friend" | "you", at: number): CSSProperties => {
    const k = spring(t, at);
    return {
      left: SIDES.left[side],
      width: SIDES.width,
      opacity: clamp(k * 2),
      translate: `${(side === "friend" ? -1 : 1) * 660 * opened}px ${(1 - k) * 60}px`,
    };
  };
  const serving = t >= DEV.serves;
  const grown = ramp(t, DEV.tunnel, DEV.loads - DEV.tunnel);
  const loaded = ramp(t, DEV.loads, 0.45);
  const turn = TURNS[2];

  return (
    <>
      <p className="tunnel-name display" style={{ left: GAP.from, width: GAP.to - GAP.from, opacity: ramp(t, DEV.loads, 0.3) * (1 - clamp(opened * 8)) }}>
        Peer-to-peer tunnel
      </p>
      <div
        className="tunnel-run"
        style={{
          left: GAP.from - 20,
          width: (GAP.to - GAP.from + 40) * grown,
          opacity: 1 - clamp(opened * 8),
          backgroundPosition: `${(t * 90) % 36}px 50%`,
        }}
      >
        {FILES.map(({ name, at }) => {
          const k = (t - at) / THROUGH;
          if (k <= 0 || k >= 1) return null;
          return (
            <span key={at} className="tunnel-file mono" style={{ width: CHIP, translate: `${mix(-CHIP, GAP.to - GAP.from + 40, k)}px 0` }}>
              {name}
            </span>
          );
        })}
      </div>

      <div className="app-window is-terminal mono" style={{ top: SIDES.top, ...enter("friend", DEV.terminal) }}>
        <div className="app-bar">
          <Lights />
          <span>Terminal</span>
        </div>
        <div className="term-lines">
          <p>
            <span className="term-path">~/cool-game $</span> {typed("bun run dev", t, DEV.command[0], DEV.command[1])}
            {!serving && <i className="term-caret" />}
          </p>
          {serving && (
            <>
              <p className="term-ready">VITE v8.0.0 ready in 312 ms</p>
              <p>
                <span className="term-local">➜ Local: http://localhost:5173/</span>
              </p>
            </>
          )}
          {t >= DEV.reloads && (
            <p>
              <span className="term-reload">[vite] hmr update /src/boss.ts</span>
            </p>
          )}
        </div>
      </div>

      <div className="app-window is-browser" style={{ top: SIDES.top, ...enter("you", DEV.browser) }}>
        <div className="app-bar">
          <Lights />
          <span className="browser-at mono">localhost:5173</span>
        </div>
        <div className="browser-page">
          <div className="refused">
            <p className="display">This site can't be reached</p>
            <p>localhost refused to connect.</p>
          </div>
          {/* the game comes in from where the tunnel does */}
          <div className="browser-game" style={{ clipPath: `circle(${loaded * 140}% at 0% 50%)` }}>
            <BossGame time={Math.max(0, t - DEV.slam + LAND)} hearts={t - DEV.hearts} hero={`--p-${toneOf(YOU)}`} />
          </div>
        </div>
      </div>

      <div className="asked is-agent" style={enter("friend", DEV.edited)}>
        <svg viewBox="0 0 24 24" aria-hidden>
          <path d="M4 20l1-4.5L16.5 4a2.1 2.1 0 0 1 3 3L8.5 18.5z" />
        </svg>
        Their agent edits boss.ts
      </div>
      <div className="asked" style={enter("you", DEV.change)}>
        <span className="asked-text">{typed(turn.prompt, t, DEV.prompt[0], DEV.prompt[1])}</span>
        <span className="asked-send" data-sent={t >= DEV.sent || undefined}>
          <svg viewBox="0 0 24 24" aria-hidden>
            <path d="M12 19V5M6 11l6-6 6 6" />
          </svg>
        </span>
      </div>
    </>
  );
}

const box = (selector: string) => () => boxOf(document.querySelector(selector));

/** What to look at: the address where it runs and where it opens, then the change on its way round. */
export function DevMarks({ t }: { t: number }) {
  return (
    <>
      <Mark
        t={t}
        from={DEV.serves + 0.25}
        to={DEV.change - 0.25}
        find={box(".term-local")}
        arrow={(r) => ({ tail: { x: r.x + r.w - 60, y: r.y + 124 }, tip: { x: r.x + r.w - 130, y: r.y + r.h + 18 }, bend: -22 })}
      />
      <Mark
        t={t}
        from={DEV.loads + 0.25}
        to={DEV.change - 0.25}
        find={box(".browser-at")}
        arrow={(r) => ({ tail: { x: r.x - 96, y: r.y - 62 }, tip: { x: r.x + 26, y: r.y - 16 }, bend: 26 })}
      />
      <Mark
        t={t}
        from={DEV.edited + 0.05}
        to={DEV.end - 0.3}
        find={box(".asked.is-agent")}
        pad={2}
        arrowAt={DEV.sent + 0.1}
        arrow={(r) => ({ tail: { x: SIDES.left.you - 14, y: r.y + r.h / 2 }, tip: { x: r.x + r.w + 18, y: r.y + r.h / 2 }, bend: -26 })}
      />
      <Mark t={t} from={DEV.reloads + 0.05} to={DEV.end - 0.3} find={box(".term-reload")} />
    </>
  );
}
