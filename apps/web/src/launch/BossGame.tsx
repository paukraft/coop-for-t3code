// cool-game as your browser shows it at `time` seconds: the boss crouches and flashes, then
// slams. It has what the chat (chat.ts) asked for: the camera shakes for 0.3 s, dust fades in half a
// second, and, once asked for, 3 hearts over its head. Drawn from the time alone.
import { useLayoutEffect, useRef } from "react";

const W = 540;
const H = 290;
const FLOOR = 236;
const BOSS = { x: 350, size: 96 };
const HERO = { x: 120, size: 44 };

/** One round: crouching from 0, jumping at `LEAP`, landing at `LAND`. */
export const ROUND = 1.9;
const LEAP = 0.6;
export const LAND = 1.05;
const SHAKE = 0.3;
const DUST = 0.5;

const NIGHT = { sky: "#211d3d", hills: "#2c2753", floor: "#4a4385", top: "#6d63b8", boss: "#ff7a5c", flash: "#fff3d6", dust: "#cfc8ff", heart: "#ff5c8d", ink: "#1a1630" };

const arc = (k: number) => (k > 0 && k < 1 ? 4 * k * (1 - k) : 0);

/** `hearts`: seconds since they were added, negative before. `hero`: a colour token. */
export function BossGame({ time, hearts, hero }: { time: number; hearts: number; hero: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);

  useLayoutEffect(() => {
    const el = canvas.current!;
    const ratio = 2;
    if (el.width !== W * ratio) [el.width, el.height] = [W * ratio, H * ratio];
    const g = el.getContext("2d")!;
    const t = time % ROUND;
    const landed = t - LAND;
    const box = (x: number, y: number, w: number, h: number, r: number, fill: string) => {
      g.fillStyle = fill;
      g.beginPath();
      g.roundRect(x, y, w, h, r);
      g.fill();
    };

    g.setTransform(ratio, 0, 0, ratio, 0, 0);
    g.fillStyle = NIGHT.sky;
    g.fillRect(0, 0, W, H);
    if (landed > 0 && landed < SHAKE) {
      const k = 1 - landed / SHAKE;
      g.translate(Math.sin(landed * 110) * 12 * k, Math.cos(landed * 90) * 9 * k);
    }
    for (const [x, w, h] of [[-30, 190, 90], [130, 150, 56], [300, 280, 112]]) box(x, FLOOR - h, w, h + 20, 34, NIGHT.hills);
    // wider than the frame, so shaking shows no edge
    g.fillStyle = NIGHT.floor;
    g.fillRect(-20, FLOOR, W + 40, H);
    g.fillStyle = NIGHT.top;
    g.fillRect(-20, FLOOR, W + 40, 8);

    // the boss: squashed while it crouches and as it lands, stretched in the air
    const crouch = t < LEAP ? Math.min(1, t / 0.25) : 0;
    const squash = landed > 0 ? Math.exp(-9 * landed) : 0;
    const up = arc((t - LEAP) / (LAND - LEAP));
    const tall = BOSS.size * (1 - 0.2 * crouch - 0.36 * squash + 0.16 * up);
    const wide = BOSS.size * (1 + 0.12 * crouch + 0.3 * squash - 0.1 * up);
    const feet = FLOOR - up * 70;
    const flash = t < LEAP && Math.floor(t / 0.1) % 2 === 1;
    box(BOSS.x - wide / 2, feet - tall, wide, tall, 24, flash ? NIGHT.flash : NIGHT.boss);
    g.fillStyle = NIGHT.ink;
    for (const side of [-1, 1]) {
      const x = BOSS.x - 8 + side * 19;
      const y = feet - tall * 0.62;
      g.beginPath();
      g.moveTo(x - 10, y + (side < 0 ? -8 : 2));
      g.lineTo(x + 10, y + (side < 0 ? 2 : -8));
      g.lineTo(x + 10, y + 13);
      g.lineTo(x - 10, y + 13);
      g.fill();
    }
    box(BOSS.x - 30, feet - tall * 0.3, 44, 8, 4, NIGHT.ink);

    // the hero jumps it
    const jump = arc((t - (LAND - 0.22)) / 0.62);
    const heroY = FLOOR - jump * 92;
    const heroH = HERO.size * (1 + 0.14 * jump);
    const heroW = HERO.size * (1 - 0.1 * jump);
    box(HERO.x - heroW / 2, heroY - heroH, heroW, heroH, 14, getComputedStyle(el).getPropertyValue(hero));
    for (const dx of [2, 13]) box(HERO.x + dx - 2.5, heroY - heroH * 0.66, 5, 11, 2.5, NIGHT.ink);

    if (landed > 0 && landed < DUST) {
      const k = landed / DUST;
      g.globalAlpha = 1 - k;
      g.fillStyle = NIGHT.dust;
      for (let i = 0; i < 12; i++) {
        const side = i % 2 ? 1 : -1;
        const n = Math.floor(i / 2);
        const out = 1 - (1 - k) ** 3;
        g.beginPath();
        g.arc(BOSS.x + side * (44 + out * (26 + n * 17)), FLOOR - 6 - out * ((n * 13) % 34), (15 - n * 1.5) * (1 - 0.4 * k), 0, Math.PI * 2);
        g.fill();
      }
      g.globalAlpha = 1;
    }

    for (let i = 0; i < 3; i++) {
      const age = hearts - i * 0.12;
      if (age <= 0) continue;
      const s = 1 + Math.exp(-9 * age) * (Math.sin(age * 22) * 0.9 - 1);
      g.save();
      g.translate(BOSS.x + (i - 1) * 40, feet - tall - 28);
      g.scale(s, s);
      g.fillStyle = NIGHT.heart;
      g.beginPath();
      g.moveTo(0, 14);
      g.bezierCurveTo(-26, -4, -14, -22, 0, -9);
      g.bezierCurveTo(14, -22, 26, -4, 0, 14);
      g.fill();
      g.restore();
    }
  }, [time, hearts, hero]);

  return <canvas ref={canvas} className="boss" aria-hidden />;
}
