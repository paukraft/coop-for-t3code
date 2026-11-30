// Under the hood, as one picture: your friend's laptop and yours, drawn in 3D on a canvas, turned toward
// each other, one soft tube arcing between them. Both screens show the same T3 Code chat. You
// prompt; it crosses the tube sealed, noise behind a lock, and shows up in your friend's T3 Code;
// the agent's work comes back the same way.
//
// Drawn with a small hand-rolled perspective, faces flat-shaded
// from one light, a gap of page around each object. The laptops are rounded slabs; their screens
// and keyboards are painted flat on canvases of their own and laid onto the slabs in perspective.
import { useEffect, useRef } from "react";
import { Avatar, toneOf } from "@coop-for-t3code/desktop/components/ui/Avatar";
import { FRIEND, YOU } from "./people";
import { mix, mountScene, rgb, type Rgb, type Stage } from "./scene";


type Vec = [number, number, number];
type Pt = { x: number; y: number };
const add = (a: Vec, b: Vec): Vec => [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
const sub = (a: Vec, b: Vec): Vec => [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
const scale = (a: Vec, s: number): Vec => [a[0] * s, a[1] * s, a[2] * s];
const dot = (a: Vec, b: Vec) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const cross = (a: Vec, b: Vec): Vec => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
const unit = (a: Vec) => scale(a, 1 / Math.hypot(...a));
const turnY = ([x, y, z]: Vec, a: number): Vec => [x * Math.cos(a) + z * Math.sin(a), y, -x * Math.sin(a) + z * Math.cos(a)];
const clamp01 = (t: number) => Math.min(1, Math.max(0, t));
const smooth = (t: number) => clamp01(t) ** 2 * (3 - 2 * clamp01(t));

const UP: Vec = [0, 1, 0];
const LIGHT = unit([-6, 14, 10]);

/* ── the laptop, in its own frame: hinge along x at the origin, the deck toward +z ── */

const HALF = 3;
const DEPTH = 4.1;
const BASE = 0.2;
const LID = 3.9;
const THICK = 0.12;
/** How far the lid leans back past upright, in radians. */
const LEAN = 0.2;
const LID_UP: Vec = [0, Math.cos(LEAN), -Math.sin(LEAN)];
const LID_OUT: Vec = [0, Math.sin(LEAN), Math.cos(LEAN)];
const LID_AT: Vec = [0, 0.02, -THICK];
/** The screen on the lid, in lid units: across, and up from the hinge. */
const SCREEN = { x0: -2.78, x1: 2.78, y0: 0.24, y1: LID - 0.2 };
/** Where the laptops stand, and how far each turns toward the middle, in radians. */
const APART = 6.6;
const YAW = 0.5;

/* ── what happens, in seconds of a cycle ── */

type Side = "friend" | "you";
type Kind = "prompt" | "work" | "answer";
const TEXT: Record<Kind, string> = {
  prompt: "make the screen shake",
  work: "Edited camera.ts",
  answer: "Done: the camera shakes for 0.3 s when the boss lands.",
};
const CYCLE = 11;
/** How long a message takes through the tube. */
const FLIGHT = 1.2;
/** Each message: who sent it, and when it leaves. It's on the sender's screen from then, on the other's once it lands. */
const SENT: { kind: Kind; from: Side; at: number }[] = [
  { kind: "prompt", from: "you", at: 1.7 },
  { kind: "work", from: "friend", at: 3.6 },
  { kind: "answer", from: "friend", at: 5.0 },
];
/** You typing the prompt; the screens clearing before it starts over. */
const TYPE: [number, number] = [0.4, 1.6];
const CLEAR: [number, number] = [10.2, 10.8];
/** A moment with everything on both screens, for reduced motion. */
const STILL = 8;

/** A flat face of the picture, and what's laid on it right after it's filled. */
interface Face {
  points: Vec[];
  normal: Vec;
  fill: Rgb;
  /** Side strips are stroked in their own colour, so the seams between them close. */
  seam?: boolean;
  after?: () => void;
}

/** A rounded rectangle's outline, counter-clockwise, radii from the bottom left round. */
function rounded(x0: number, y0: number, x1: number, y1: number, [bl, br, tr, tl]: number[], seg = 6) {
  const out: [number, number][] = [];
  const corner = (cx: number, cy: number, r: number, from: number) => {
    for (let i = 0; i <= seg; i++) {
      const a = from + (i / seg) * (Math.PI / 2);
      out.push([cx + Math.cos(a) * r, cy + Math.sin(a) * r]);
    }
  };
  corner(x0 + bl, y0 + bl, bl, Math.PI);
  corner(x1 - br, y0 + br, br, -Math.PI / 2);
  corner(x1 - tr, y1 - tr, tr, 0);
  corner(x0 + tl, y1 - tl, tl, Math.PI / 2);
  return out;
}

/** Hash noise for the sealed text: the same for a given seed, a fresh one each tick. */
const NOISE = "0123456789abcdef";
const noise = (seed: number) => NOISE[Math.abs(Math.floor(Math.sin(seed * 12.9898) * 43758.5453)) % 16];

/** `img` laid onto the quad the function `at` maps it to: cut into a grid of triangles, each affine. */
function lay(g: CanvasRenderingContext2D, img: HTMLCanvasElement, w: number, h: number, at: (x: number, y: number) => Pt, cols = 10, rows = 8) {
  const tri = (s: [number, number][], d: Pt[]) => {
    const cx = (d[0].x + d[1].x + d[2].x) / 3;
    const cy = (d[0].y + d[1].y + d[2].y) / 3;
    g.save();
    g.beginPath();
    d.forEach((p, i) => {
      // a hair bigger, so neighbouring triangles leave no seam
      const l = Math.hypot(p.x - cx, p.y - cy) || 1;
      const k = (l + 0.6) / l;
      const x = cx + (p.x - cx) * k;
      const y = cy + (p.y - cy) * k;
      if (i) g.lineTo(x, y);
      else g.moveTo(x, y);
    });
    g.clip();
    const [s0, s1, s2] = s;
    const S00 = s1[0] - s0[0], S01 = s2[0] - s0[0], S10 = s1[1] - s0[1], S11 = s2[1] - s0[1];
    const det = S00 * S11 - S01 * S10;
    const [i00, i01, i10, i11] = [S11 / det, -S01 / det, -S10 / det, S00 / det];
    const D00 = d[1].x - d[0].x, D01 = d[2].x - d[0].x, D10 = d[1].y - d[0].y, D11 = d[2].y - d[0].y;
    const a = D00 * i00 + D01 * i10;
    const c = D00 * i01 + D01 * i11;
    const b = D10 * i00 + D11 * i10;
    const e = D10 * i01 + D11 * i11;
    g.transform(a, b, c, e, d[0].x - a * s0[0] - c * s0[1], d[0].y - b * s0[0] - e * s0[1]);
    g.drawImage(img, 0, 0, img.width, img.height, 0, 0, w, h);
    g.restore();
  };
  for (let i = 0; i < cols; i++)
    for (let j = 0; j < rows; j++) {
      const [x0, x1, y0, y1] = [(i / cols) * w, ((i + 1) / cols) * w, (j / rows) * h, ((j + 1) / rows) * h];
      const [p00, p10, p01, p11] = [at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1)];
      tri([[x0, y0], [x1, y0], [x0, y1]], [p00, p10, p01]);
      tri([[x1, y0], [x1, y1], [x0, y1]], [p10, p11, p01]);
    }
}

/** A flat canvas to paint on at `k` times its size, so it stays sharp once laid in perspective. */
function sheet(w: number, h: number, k = 2) {
  const c = document.createElement("canvas");
  c.width = w * k;
  c.height = h * k;
  const g = c.getContext("2d")!;
  g.scale(k, k);
  return { c, g };
}

/** Where the names go: over each lid, in the canvas's pixels. */
type Spots = Record<Side, Pt>;

/** `faces`: your face in your prompt, on both screens. */
const makeScene =
  (onSpots: (spots: Spots) => void, faces: boolean) =>
  ({ g, w, h, color, token }: Stage) => {
    const ground = color("--bg");
    const fg = color("--fg");
    const fg2 = color("--fg-2");
    const fg3 = color("--fg-3");
    const well = color("--well");
    const surface = color("--surface");
    const tone: Record<Side, Rgb> = { you: color("--signal"), friend: color("--fc") };
    const onYou = color("--on-signal");
    const ui = token("--ui");
    const mono = token("--mono");
    const metal = mix(ground, fg, 0.3);

    // the camera: a little above, looking down at the two of them; narrow, it closes in
    const narrow = w / h < 2;
    const eye: Vec = [0, 7.5, 25];
    const forward = unit(sub([0, 1.7, 0.5], eye));
    const right = unit(cross(forward, UP));
    const up = cross(right, forward);
    const focal = w / 2 / Math.tan(((narrow ? 50 : 52) / 2) * (Math.PI / 180));
    const level = h * 0.53;
    const project = (p: Vec): Pt & { z: number } => {
      const d = sub(p, eye);
      const z = dot(d, forward);
      return { x: w / 2 + (dot(d, right) / z) * focal, y: level - (dot(d, up) / z) * focal, z };
    };
    const away = (p: Vec) => dot(sub(p, eye), forward);
    const shade = (c: Rgb, n: Vec, lift = 0): Rgb => {
      const lit = 0.7 + 0.3 * Math.max(0, dot(n, LIGHT)) + 0.05 * n[1] + lift;
      return [Math.min(255, c[0] * lit), Math.min(255, c[1] * lit), Math.min(255, c[2] * lit)];
    };
    /** A size in px, for something one world unit across at `p`, kept readable on a phone. */
    const px = (p: Vec) => focal / away(p);

    const place = (side: Side) => {
      const at: Vec = [side === "friend" ? -APART : APART, 0, 0];
      const yaw = side === "friend" ? YAW : -YAW;
      return { point: (p: Vec) => add(turnY(p, yaw), at), dir: (v: Vec) => turnY(v, yaw) };
    };
    const laptops = { friend: place("friend"), you: place("you") };
    /** A point on a lid: `x` across, `y` up from the hinge, `k` through it (1 is the screen side). */
    const lidAt = (side: Side, x: number, y: number, k = 1) =>
      laptops[side].point(add(add(add(LID_AT, [x, 0, 0]), scale(LID_UP, y)), scale(LID_OUT, THICK * k)));
    const deckAt = (side: Side, x: number, z: number, k = 1) => laptops[side].point([x, -BASE + BASE * k, z]);

    /** A rounded slab: an outline pushed through its thickness, the two caps and the strips round its edge. */
    const slab = (outline: [number, number][], at: (x: number, y: number, k: number) => Vec, n: Vec, cap: () => void): Face[] => {
      const lo = outline.map(([x, y]) => at(x, y, 0));
      const hi = outline.map(([x, y]) => at(x, y, 1));
      const mid = scale(add(lo.reduce(add), hi.reduce(add)), 1 / (2 * lo.length));
      const strips = lo.map((p, i): Face => {
        const j = (i + 1) % lo.length;
        const points = [p, lo[j], hi[j], hi[i]];
        let normal = unit(cross(sub(lo[j], p), sub(hi[i], p)));
        if (dot(normal, sub(scale(add(p, hi[j]), 0.5), mid)) < 0) normal = scale(normal, -1);
        return { points, normal, fill: shade(metal, normal), seam: true };
      });
      return [
        ...strips,
        { points: lo, normal: scale(n, -1), fill: shade(metal, scale(n, -1)) },
        { points: hi, normal: n, fill: shade(metal, n), after: cap },
      ];
    };

    /* the keyboard and trackpad, painted once per laptop in that laptop's light */
    const DW = 600;
    const DH = 410;
    const deckSheet = (side: Side) => {
      const n = laptops[side].dir(UP);
      const { c, g: d } = sheet(DW, DH);
      d.fillStyle = rgb(shade(mix(metal, ground, 0.4), n));
      d.beginPath();
      d.roundRect(30, 28, 540, 186, 16);
      d.fill();
      d.fillStyle = rgb(shade(mix(metal, ground, 0.12), n));
      const cols = 14;
      const kw = (540 - 16) / cols;
      for (let r = 0; r < 5; r++)
        for (let col = 0; col < cols; col++) {
          d.beginPath();
          d.roundRect(38 + col * kw + 2, 36 + r * 34 + 2, kw - 4, 30, 6);
          d.fill();
        }
      d.fillStyle = rgb(shade(mix(metal, fg, 0.06), n));
      d.beginPath();
      d.roundRect(190, 240, 220, 140, 16);
      d.fill();
      return c;
    };
    const decks = { friend: deckSheet("friend"), you: deckSheet("you") };

    /* the screen: T3 Code, painted flat, the same chat on both */
    const SW = 640;
    const SH = Math.round((SW * (SCREEN.y1 - SCREEN.y0)) / (SCREEN.x1 - SCREEN.x0));
    const screens = { friend: sheet(SW, SH), you: sheet(SW, SH) };
    /** When a message is on a side's screen: from when it's sent, or once it lands. */
    const shownAt = (m: (typeof SENT)[number], side: Side) => (m.from === side ? m.at : m.at + FLIGHT);
    const wrap = (s: CanvasRenderingContext2D, text: string, width: number) => {
      const lines: string[] = [];
      let line = "";
      for (const word of text.split(" ")) {
        const next = line ? `${line} ${word}` : word;
        if (s.measureText(next).width > width && line) {
          lines.push(line);
          line = word;
        } else line = next;
      }
      return [...lines, line];
    };
    const face = (s: CanvasRenderingContext2D, x: number, y: number, size: number, c: Rgb) => {
      s.fillStyle = rgb(c);
      s.beginPath();
      s.roundRect(x, y, size, size, size * 0.32);
      s.fill();
      s.fillStyle = rgb(onYou);
      for (const dx of [0.36, 0.64]) {
        s.beginPath();
        s.arc(x + size * dx, y + size * 0.45, size * 0.08, 0, Math.PI * 2);
        s.fill();
      }
    };
    const paintScreen = (side: Side, t: number) => {
      const { c, g: s } = screens[side];
      s.clearRect(0, 0, SW, SH);
      s.save();
      s.beginPath();
      s.roundRect(0, 0, SW, SH, 14);
      s.clip();
      s.fillStyle = rgb(ground);
      s.fillRect(0, 0, SW, SH);
      // the title bar
      s.fillStyle = rgb(well);
      s.fillRect(0, 0, SW, 34);
      ["#ff5f57", "#febc2e", "#28c840"].forEach((col, i) => {
        s.fillStyle = col;
        s.beginPath();
        s.arc(18 + i * 16, 17, 5, 0, Math.PI * 2);
        s.fill();
      });
      s.font = `600 13px ${ui}`;
      s.textBaseline = "middle";
      s.fillStyle = rgb(fg3);
      s.fillText("cool-game  /", 76, 17);
      s.fillStyle = rgb(fg2);
      s.fillText("Boss slam attack", 76 + s.measureText("cool-game  / ").width, 17);
      // the sidebar
      s.fillStyle = rgb(mix(ground, well, 0.6));
      s.fillRect(0, 34, 168, SH - 34);
      s.fillStyle = rgb(surface);
      s.beginPath();
      s.roundRect(8, 44, 152, 42, 10);
      s.fill();
      [
        ["Boss slam attack", fg],
        ["Add a double jump", fg2],
        ["Pixel font for the score", fg2],
      ].forEach(([title, col], i) => {
        s.font = `500 12.5px ${ui}`;
        s.fillStyle = rgb(col as Rgb);
        s.fillText(title as string, 18, 58 + i * 46);
        s.font = `400 10.5px ${ui}`;
        s.fillStyle = rgb(fg3);
        s.fillText("cool-game", 18, 74 + i * 46);
      });
      // the composer: what you're typing, on your screen only
      const cx = 184;
      const cw = SW - cx - 16;
      s.fillStyle = rgb(surface);
      s.beginPath();
      s.roundRect(cx, SH - 62, cw, 46, 14);
      s.fill();
      s.font = `400 14px ${ui}`;
      const typing = side === "you" && t > TYPE[0] && t < TYPE[1];
      if (typing) {
        const typed = TEXT.prompt.slice(0, Math.ceil(TEXT.prompt.length * clamp01((t - TYPE[0]) / (TYPE[1] - TYPE[0] - 0.2))));
        s.fillStyle = rgb(fg);
        s.fillText(typed, cx + 16, SH - 39);
        s.fillStyle = rgb(tone.you);
        s.fillRect(cx + 17 + s.measureText(typed).width, SH - 48, 2, 18);
      } else {
        s.fillStyle = rgb(fg3);
        s.fillText("Ask anything", cx + 16, SH - 39);
      }
      // the chat, newest at the bottom, the rest pushed up as each lands
      const fade = 1 - smooth((t - CLEAR[0]) / (CLEAR[1] - CLEAR[0]));
      let y = SH - 78;
      for (const m of [...SENT].reverse()) {
        const grow = smooth((t - shownAt(m, side)) / 0.35);
        if (grow <= 0) continue;
        s.globalAlpha = grow * fade;
        const lift = (1 - grow) * 10;
        if (m.kind === "prompt") {
          s.font = `400 14px ${ui}`;
          const tw = s.measureText(TEXT.prompt).width;
          const bw = tw + (faces ? 52 : 28);
          s.fillStyle = rgb(surface);
          s.beginPath();
          s.roundRect(SW - 16 - bw, y - 38 + lift, bw, 38, 14);
          s.fill();
          if (faces) face(s, SW - 16 - bw + 12, y - 28 + lift, 18, tone.you);
          s.fillStyle = rgb(fg);
          s.fillText(TEXT.prompt, SW - 16 - tw - 14, y - 19 + lift);
          y -= 54 * grow;
        } else if (m.kind === "work") {
          s.font = `400 12.5px ${ui}`;
          s.fillStyle = rgb(fg3);
          s.fillText(`✎  ${TEXT.work}`, cx + 4, y - 10 + lift);
          y -= 32 * grow;
        } else {
          s.font = `400 14px ${ui}`;
          const lines = wrap(s, TEXT.answer, cw - 40);
          s.fillStyle = rgb(fg);
          lines.forEach((l, i) => s.fillText(l, cx + 4, y - 10 - (lines.length - 1 - i) * 21 + lift));
          y -= (lines.length * 21 + 14) * grow;
        }
      }
      // the agent working on your friend's laptop, between the prompt landing and its first step
      const working = t > shownAt(SENT[0], "friend") + 0.2 && t < SENT[1].at;
      if (working) {
        s.globalAlpha = 0.6 + 0.4 * Math.sin(t * 6);
        s.font = `500 12.5px ${ui}`;
        s.fillStyle = rgb(side === "friend" ? tone.friend : fg3);
        s.fillText("Working…", cx + 4, y - 10);
      }
      s.globalAlpha = 1;
      s.restore();
      return c;
    };

    /** A laptop's two slabs, its keyboard laid on the deck and T3 Code on the screen. */
    const body = (side: Side, t: number): Face[] => {
      const { dir } = laptops[side];
      const deckOutline = rounded(-HALF, 0, HALF, DEPTH, [0.55, 0.55, 0.25, 0.25]);
      const lidOutline = rounded(-HALF, 0, HALF, LID, [0.12, 0.12, 0.4, 0.4]);
      const glass = rounded(SCREEN.x0 - 0.06, SCREEN.y0 - 0.06, SCREEN.x1 + 0.06, SCREEN.y1 + 0.06, [0.2, 0.2, 0.2, 0.2]);
      const lidN = dir(LID_OUT);
      return [
        ...slab(
          deckOutline.map(([x, z]) => [x, z]),
          (x, z, k) => deckAt(side, x, z, k),
          dir(UP),
          () => lay(g, decks[side], DW, DH, (x, y) => project(deckAt(side, -HALF + (x / DW) * 2 * HALF, (y / DH) * DEPTH, 1.0)), 6, 5),
        ),
        ...slab(lidOutline, (x, y, k) => lidAt(side, x, y, k), lidN, () => {
          // the glass round the screen, then the screen
          trace(glass.map(([x, y]) => lidAt(side, x, y, 1.01)));
          g.fillStyle = rgb(mix(well, [0, 0, 0], 0.35));
          g.fill();
          const img = paintScreen(side, t);
          lay(g, img, SW, SH, (x, y) =>
            project(lidAt(side, SCREEN.x0 + (x / SW) * (SCREEN.x1 - SCREEN.x0), SCREEN.y1 - (y / SH) * (SCREEN.y1 - SCREEN.y0), 1.02)),
          );
        }),
      ];
    };

    const trace = (points: Vec[]) => {
      g.beginPath();
      points.forEach((p, i) => {
        const { x, y } = project(p);
        if (i) g.lineTo(x, y);
        else g.moveTo(x, y);
      });
      g.closePath();
    };
    const facing = (f: Face) => dot(f.normal, sub(eye, f.points[0])) > 0;
    const depth = (f: Face) => f.points.reduce((d, p) => d + away(p), 0) / f.points.length;

    /** One object: a gap of page around it first, then its faces far to near, each with what's on it. */
    const draw = (faces: Face[]) => {
      const seen = faces.filter(facing).sort((a, b) => depth(b) - depth(a));
      g.lineWidth = 4;
      g.strokeStyle = rgb(ground);
      for (const f of seen) {
        trace(f.points);
        g.stroke();
      }
      for (const f of seen) {
        trace(f.points);
        g.fillStyle = rgb(f.fill);
        g.fill();
        if (f.seam) {
          g.lineWidth = 0.8;
          g.strokeStyle = g.fillStyle;
          g.stroke();
        }
        f.after?.();
      }
    };

    /** A soft shadow under a laptop: its footprint, blurred (a shadow cast from a shape drawn off the canvas). */
    const FAR = 100_000;
    const shadow = (side: Side) => {
      const foot = rounded(-HALF, -0.5, HALF, DEPTH + 0.2, [0.6, 0.6, 0.6, 0.6]).map(([x, z]) => project(deckAt(side, x, z, 0)));
      const ratio = g.getTransform().a;
      const size = focal / foot[0].z;
      g.save();
      g.shadowColor = "rgb(0 0 0 / 0.4)";
      g.shadowBlur = 1.8 * size * ratio;
      g.shadowOffsetX = FAR * ratio;
      g.shadowOffsetY = 0.25 * size * ratio;
      g.beginPath();
      foot.forEach(({ x, y }, i) => (i ? g.lineTo(x - FAR, y) : g.moveTo(x - FAR, y)));
      g.fill();
      g.restore();
    };

    /* the tube: from beside your friend's screen, arcing over, to beside yours, walked out into even lengths */
    const from = lidAt("friend", HALF + 0.15, 2.6, 0.5);
    const to = lidAt("you", -HALF - 0.15, 2.6, 0.5);
    const bend = add(scale(add(from, to), 0.5), [0, 1.5, 0.8]);
    const curve = (s: number) => add(add(scale(from, (1 - s) ** 2), scale(bend, 2 * s * (1 - s))), scale(to, s * s));
    const FINE = 240;
    const dots = Array.from({ length: FINE + 1 }, (_, i) => curve(i / FINE));
    const run = [0];
    for (let i = 1; i <= FINE; i++) run.push(run[i - 1] + Math.hypot(...sub(dots[i], dots[i - 1])));
    /** The point `s` of the way along the tube by length, from your friend's end. */
    const along = (s: number) => {
      const want = clamp01(s) * run[FINE];
      let lo = 0;
      let hi = FINE;
      while (hi - lo > 1) {
        const m = (lo + hi) >> 1;
        if (run[m] < want) lo = m;
        else hi = m;
      }
      return add(dots[lo], scale(sub(dots[hi], dots[lo]), (want - run[lo]) / (run[hi] - run[lo] || 1)));
    };
    const tubePts = dots.map(project);
    const tubeWidth = 0.56 * px(bend);
    const sz = (p: Vec) => Math.max(0.62, px(p) / 58);

    const tube = (time: number) => {
      g.lineCap = "round";
      g.lineJoin = "round";
      g.beginPath();
      tubePts.forEach(({ x, y }, i) => (i ? g.lineTo(x, y) : g.moveTo(x, y)));
      g.lineWidth = tubeWidth + 4;
      g.strokeStyle = rgb(ground);
      g.stroke();
      g.lineWidth = tubeWidth;
      g.strokeStyle = rgb(mix(ground, fg, 0.09));
      g.stroke();
      // inside it, all the time, noise running both ways
      g.textAlign = "center";
      g.textBaseline = "middle";
      const tick = Math.floor(time * 8);
      for (let lane = 0; lane < 2; lane++)
        for (let i = 0; i < 14; i++) {
          const s = (i / 14 + (lane ? 1 : -1) * time * 0.06 + 2) % 1;
          const fadeEnds = Math.min(1, s / 0.08, (1 - s) / 0.08);
          const p = along(s);
          const { x, y } = project(p);
          g.font = `500 ${7.5 * sz(p)}px ${mono}`;
          g.fillStyle = rgb(mix(ground, fg, 0.32 * fadeEnds));
          g.fillText(noise(i * 7 + lane * 101 + tick) + noise(i * 13 + lane * 57 + tick), x, y + (lane ? 1 : -1) * tubeWidth * 0.17);
        }
      // a lock where it's highest
      const top = project(along(0.5));
      const r = tubeWidth * 0.72;
      g.fillStyle = rgb(mix(ground, fg, 0.16));
      g.beginPath();
      g.arc(top.x, top.y, r, 0, Math.PI * 2);
      g.fill();
      lock(top.x, top.y, r * 0.95, mix(ground, fg, 0.7));
    };
    const lock = (x: number, y: number, s: number, c: Rgb) => {
      g.fillStyle = rgb(c);
      g.strokeStyle = rgb(c);
      g.lineWidth = s * 0.16;
      g.beginPath();
      g.roundRect(x - s * 0.42, y - s * 0.1, s * 0.84, s * 0.62, s * 0.14);
      g.fill();
      g.beginPath();
      g.arc(x, y - s * 0.12, s * 0.26, Math.PI, 0);
      g.stroke();
    };

    /** A message in the tube: sealed all the way, noise behind a lock in its sender's colour. */
    const message = (m: (typeof SENT)[number], t: number) => {
      const p = (t - m.at) / FLIGHT;
      if (p <= 0 || p >= 1) return;
      const s = 0.8 * p + 0.2 * smooth(p);
      const at = along(m.from === "friend" ? s : 1 - s);
      const { x, y } = project(at);
      const k = sz(at);
      const tick = Math.floor(t * 14);
      const shown = Array.from({ length: 14 }, (_, i) => (i % 5 === 4 ? " " : noise(i * 31 + m.at * 7 + tick))).join("");
      g.font = `600 ${12 * k}px ${mono}`;
      const pad = 10 * k;
      const lockW = 15 * k;
      const bw = g.measureText(shown).width + pad * 2 + lockW;
      const bh = 24 * k;
      g.globalAlpha = Math.min(1, p / 0.08, (1 - p) / 0.08);
      g.fillStyle = rgb(ground);
      g.beginPath();
      g.roundRect(x - bw / 2 - 2, y - bh / 2 - 2, bw + 4, bh + 4, bh / 2 + 2);
      g.fill();
      g.fillStyle = rgb(mix(ground, fg, 0.16));
      g.beginPath();
      g.roundRect(x - bw / 2, y - bh / 2, bw, bh, bh / 2);
      g.fill();
      lock(x - bw / 2 + pad + 4 * k, y - 1 * k, 11 * k, tone[m.from]);
      g.fillStyle = rgb(fg2);
      g.textAlign = "left";
      g.textBaseline = "middle";
      g.fillText(shown, x - bw / 2 + pad + lockW, y + 0.5);
      g.globalAlpha = 1;
    };

    // the names sit over the middle of each lid's top
    onSpots({ friend: project(lidAt("friend", 0, LID + 0.75, 0.5)), you: project(lidAt("you", 0, LID + 0.75, 0.5)) });

    return (time: number) => {
      const t = time % CYCLE;
      g.clearRect(0, 0, w, h);
      g.lineJoin = "round";
      shadow("friend");
      shadow("you");
      draw(body("friend", t));
      draw(body("you", t));
      tube(time);
      for (const m of SENT) message(m, t);
    };
  };

export function Direct({ faces = true }: { faces?: boolean }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const names = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const [friend, you] = names.current!.children as unknown as HTMLElement[];
    const put = (el: HTMLElement, { x, y }: Pt) => (el.style.translate = `${x}px ${y}px`);
    return mountScene(
      canvas.current!,
      makeScene((spots) => {
        put(friend, spots.friend);
        put(you, spots.you);
      }, faces),
      STILL,
    );
  }, [faces]);

  return (
    <div
      className={`duo tone-${toneOf(FRIEND)}`}
      data-ai-content="Your laptop and your friend's, connected peer to peer; everything between them end-to-end encrypted."
    >
      <canvas ref={canvas} className="duo-canvas" aria-hidden />
      <div ref={names} aria-hidden>
        <p className="duo-who">
          <Avatar seed={FRIEND} size="xs" />
          Your friend's laptop
        </p>
        <p className="duo-who">
          <Avatar seed={YOU} size="xs" />
          Your laptop
        </p>
      </div>
    </div>
  );
}
