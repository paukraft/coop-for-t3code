// Every person is a little character: a square shading from their colour into the next one along,
// a geometric shape tinted lighter or darker on it, and a pair of eyes. All of it comes from a hash of their iroh EndpointId, so everyone,
// you too, looks the same on every machine.

import type { ReactNode } from "react";

/** Ordered by hue (sand, a neutral, beside rose): a face shades only into a neighbour. */
const TONES = ["lime", "mint", "aqua", "sky", "indigo", "lilac", "fuchsia", "rose", "sand"] as const;
export type Tone = (typeof TONES)[number];

/** FNV-1a, then murmur3's finalizer so ids differing in one character still land far apart. */
function hash(seed: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < seed.length; i++) {
    h ^= seed.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  h ^= h >>> 16;
  h = Math.imul(h, 0x85ebca6b);
  h ^= h >>> 13;
  h = Math.imul(h, 0xc2b2ae35);
  h ^= h >>> 16;
  return h >>> 0;
}

const toneIndex = (seed: string) => hash(seed) % TONES.length;

/** The colour of a person, by their id. */
export const toneOf = (seed: string): Tone => TONES[toneIndex(seed)];

const INK = "var(--avatar-ink)";

/** Drawn as a tint over the gradient, then turned a quarter `ROTATIONS` times. 40×40. */
const SHAPES: ReactNode[] = [
  <circle cx="35" cy="37" r="17" />,
  <path d="M40 4V40H4Z" />,
  <path d="M0 40V14a26 26 0 0 1 26 26Z" />,
  <path d="M5 40a15 15 0 0 1 30 0Z" />,
  <circle cx="38" cy="3" r="13" fill="none" stroke="currentColor" strokeWidth="6" />,
  <path d="M40 0v40H22C33 30 33 10 22 0Z" />,
  <circle cx="3" cy="3" r="19" />,
  <path d="M-4 26 26-4h10L-4 36Z" />,
];
const ROTATIONS = 4;

/** Light tints lift the colour, dark ones shade it. */
const TINTS = [
  { color: "#fff", opacity: 0.32 },
  { color: "#000", opacity: 0.14 },
];

/** One eye centred on (x, y). */
const EYES: ((x: number, y: number) => ReactNode)[] = [
  (x, y) => <rect x={x - 1.7} y={y - 3.2} width="3.4" height="6.4" rx="1.7" />,
  (x, y) => <circle cx={x} cy={y} r="2.3" />,
  (x, y) => <circle cx={x} cy={y} r="1.7" />,
];

interface Face {
  /** Index into TONES the colour shades into: a hue neighbour. */
  to: number;
  /** Direction of the shading, in degrees. */
  angle: number;
  shape: number;
  /** Quarter turns of the shape. */
  turn: number;
  tint: number;
  eyes: number;
  /** Where the eyes sit: glance, height, and how far apart. */
  dx: number;
  dy: number;
  gap: number;
}

function faceOf(seed: string): Face {
  let h = hash(`${seed}·face`);
  const pick = (n: number) => {
    const v = h % n;
    h = Math.floor(h / n);
    return v;
  };
  const tone = toneIndex(seed);
  const side = pick(2) ? 1 : -1;
  return {
    to: TONES[tone + side] ? tone + side : tone - side,
    angle: [45, 135, 225, 315][pick(4)],
    shape: pick(SHAPES.length),
    turn: pick(ROTATIONS),
    tint: pick(TINTS.length),
    eyes: pick(EYES.length),
    dx: [-2.5, 0, 2.5][pick(3)],
    dy: [-1.5, 1.5][pick(2)],
    gap: [4.5, 6][pick(2)],
  };
}

export type Presence = "online" | "connecting" | "offline" | "gone";
export type AvatarSize = "xs" | "sm" | "md" | "lg";

interface Props {
  /** Their iroh EndpointId. */
  seed: string;
  presence?: Presence;
  size?: AvatarSize;
  /** Draw the presence ring and dot (online and connecting only). */
  ring?: boolean;
}

/** Decorative: names and states always stand next to it in text. */
export function Avatar({ seed, presence = "online", size = "md", ring = false }: Props) {
  const tone = toneOf(seed);
  const face = faceOf(seed);
  const awake = presence === "online" || presence === "connecting";
  const [lx, rx, y] = [20 + face.dx - face.gap, 20 + face.dx + face.gap, 17 + face.dy];
  const closed = (x: number) =>
    presence === "gone" ? `M${x - 2.3} ${y + 0.5}h4.6` : `M${x - 2.3} ${y}q2.3 1.8 4.6 0`;
  return (
    <span
      className={`avatar is-${size} tone-${tone}${awake ? "" : " is-asleep"}${ring && awake ? ` has-ring is-${presence}` : ""}`}
      aria-hidden
    >
      <svg
        viewBox="0 0 40 40"
        className="avatar-face"
        style={{ background: `linear-gradient(${face.angle}deg, var(--fc), var(--p-${TONES[face.to]}))` }}
      >
        <g
          fill="currentColor"
          color={TINTS[face.tint].color}
          opacity={TINTS[face.tint].opacity}
          transform={`rotate(${face.turn * 90} 20 20)`}
        >
          {SHAPES[face.shape]}
        </g>
        {awake ? (
          <g className="avatar-eyes" fill={INK}>
            {EYES[face.eyes](lx, y)}
            {EYES[face.eyes](rx, y)}
          </g>
        ) : (
          <path className="avatar-eyes" d={closed(lx) + closed(rx)} stroke={INK} strokeWidth="2.2" strokeLinecap="round" fill="none" />
        )}
      </svg>
    </span>
  );
}

/** An empty seat: someone is still to join. */
export function EmptySeat({ size = "lg" }: { size?: AvatarSize }) {
  return (
    <span className={`avatar is-${size} is-empty`} aria-hidden>
      <svg viewBox="0 0 40 40" className="avatar-face">
        <rect x="1" y="1" width="38" height="38" rx="12" fill="none" stroke="currentColor" strokeWidth="1.5" strokeDasharray="4 3.5" />
        <path d="M20 14v12M14 20h12" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
      </svg>
    </span>
  );
}

/** Someone I don't know yet: no face, since nothing proves who they are; the first letter of the name they gave. */
export function Stranger({ name, size = "md" }: { name: string; size?: AvatarSize }) {
  return (
    <span className={`avatar is-${size} is-stranger display`} aria-hidden>
      {[...name][0]?.toUpperCase()}
    </span>
  );
}
