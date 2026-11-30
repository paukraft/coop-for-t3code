// Robin's cool-game, as its dev server serves it: a little runner. Robin's face runs along the
// floor and jumps the blocks by itself; space, up, a click or a tap jumps too. Drawn in the
// page's own colours, the runner in `tone`.
import { useEffect, useRef } from "react";

const W = 480;
const H = 220;
const FLOOR = 180;
const SIZE = 26;
const X = 70;
const GRAVITY = 2600;
const JUMP = 820;

interface Block {
  x: number;
  w: number;
  h: number;
}

export function Game({ tone, active }: { tone: string; active: boolean }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const jump = useRef<() => void>(() => {});
  /** starts the loop where it left off; returns its stop */
  const play = useRef<() => () => void>(() => () => {});

  useEffect(() => {
    const el = canvas.current!;
    const ctx = el.getContext("2d")!;
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    el.width = W * dpr;
    el.height = H * dpr;
    ctx.scale(dpr, dpr);
    const css = getComputedStyle(el);
    const color = (name: string) => css.getPropertyValue(name).trim();

    let y = FLOOR - SIZE;
    let vy = 0;
    let blocks: Block[] = [];
    let gap = 0.8;
    let score = 0;
    let speed = 240;
    const grounded = () => y >= FLOOR - SIZE - 0.5;
    jump.current = () => {
      if (grounded()) vy = -JUMP;
    };

    play.current = () => {
      let last = performance.now();
      let frame = requestAnimationFrame(function draw(t) {
        frame = requestAnimationFrame(draw);
        const dt = Math.min(0.05, (t - last) / 1000);
        last = t;
        speed += dt * 6;
        score += dt * 10;
        vy += GRAVITY * dt;
        y = Math.min(FLOOR - SIZE, y + vy * dt);
        if (y === FLOOR - SIZE) vy = 0;
        gap -= dt;
        if (gap <= 0) {
          blocks.push({ x: W + 10, w: 14 + Math.random() * 16, h: 18 + Math.random() * 26 });
          gap = 0.9 + Math.random() * 1.1;
        }
        for (const b of blocks) b.x -= speed * dt;
        blocks = blocks.filter((b) => b.x + b.w > -10);
        // it plays itself: a jump when the next block is a jump's length away
        if (blocks.some((b) => b.x > X && b.x - (X + SIZE) < speed * 0.16)) jump.current();

        ctx.clearRect(0, 0, W, H);
        ctx.fillStyle = color("--game-floor");
        ctx.fillRect(0, FLOOR, W, 2);
        ctx.fillStyle = color("--game-block");
        for (const b of blocks) box(ctx, b.x, FLOOR - b.h, b.w, b.h, 4);

        // the runner: two eyes, stretched a little in the air
        const air = !grounded();
        const sw = air ? SIZE - 3 : SIZE;
        const sh = air ? SIZE + 3 : SIZE;
        const top = y + SIZE - sh;
        ctx.fillStyle = color("--fc");
        box(ctx, X + (SIZE - sw) / 2, top, sw, sh, 8);
        ctx.fillStyle = color("--avatar-ink");
        const blink = (t / 1000) % 3.4 < 0.12;
        for (const ex of [X + 10, X + 17]) ctx.fillRect(ex - 1.5, top + (blink ? 11 : 8), 3, blink ? 2 : 6);

        ctx.fillStyle = color("--game-ink");
        ctx.font = "600 13px JetBrains Mono, ui-monospace, monospace";
        ctx.textAlign = "right";
        ctx.fillText(String(Math.floor(score)).padStart(4, "0"), W - 14, 24);
      });
      return () => cancelAnimationFrame(frame);
    };

    const key = (e: KeyboardEvent) => {
      if (e.code !== "Space" && e.code !== "ArrowUp") return;
      e.preventDefault();
      jump.current();
    };
    el.addEventListener("keydown", key);
    return () => el.removeEventListener("keydown", key);
  }, []);

  // only while the demo plays
  useEffect(() => (active ? play.current() : undefined), [active]);

  return (
    <canvas
      ref={canvas}
      className={`game tone-${tone}`}
      tabIndex={0}
      aria-label="cool-game: it plays itself; space jumps"
      onPointerDown={(e) => {
        e.currentTarget.focus({ preventScroll: true });
        jump.current();
      }}
    />
  );
}

function box(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  ctx.beginPath();
  ctx.roundRect(x, y, w, h, r);
  ctx.fill();
}
