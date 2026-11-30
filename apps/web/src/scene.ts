// A canvas scene in its element's box: sized to it at the screen's pixel ratio, rebuilt when the
// box resizes or the colour scheme flips (it paints in the page's own tokens), and played only
// while it's on screen. With reduced motion it draws one still frame at `still` seconds.

/** A colour as the canvas paints it: red, green, blue, 0 to 255. */
export type Rgb = [number, number, number];

export interface Stage {
  g: CanvasRenderingContext2D;
  w: number;
  h: number;
  /** A CSS colour or custom property (`--bg`), as the canvas will paint it. */
  color: (css: string) => Rgb;
  /** A custom property's value as written (`--ui`: the font stack). */
  token: (name: string) => string;
}

/** Draws one frame at `time` seconds. */
type Frame = (time: number) => void;

/** `a` moved toward `b` by `t`, 0 to 1. */
export const mix = (a: Rgb, b: Rgb, t: number): Rgb => [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];

/** `fillStyle` / `strokeStyle` for a colour at `alpha`. */
export const rgb = ([r, g, b]: Rgb, alpha = 1) => `rgb(${r | 0} ${g | 0} ${b | 0} / ${alpha})`;

/** The most the clock moves in one frame, so a busy page never makes the scene jump. */
const STEP = 0.05;

export function mountScene(canvas: HTMLCanvasElement, build: (stage: Stage) => Frame, still: number) {
  const motion = matchMedia("(prefers-reduced-motion: no-preference)");
  const dark = matchMedia("(prefers-color-scheme: dark)");
  let time = 0;
  let frame: Frame = () => {};
  let raf = 0;
  let last: number | undefined;
  let visible = false;

  const setup = () => {
    const { width: w, height: h } = canvas.getBoundingClientRect();
    if (!w || !h) return;
    const ratio = Math.min(devicePixelRatio, 2);
    canvas.width = Math.round(w * ratio);
    canvas.height = Math.round(h * ratio);
    const g = canvas.getContext("2d")!;
    g.setTransform(ratio, 0, 0, ratio, 0, 0);
    const style = getComputedStyle(canvas);
    const probe = document.createElement("canvas").getContext("2d", { willReadFrequently: true })!;
    const token = (name: string) => style.getPropertyValue(name).trim();
    const color = (css: string): Rgb => {
      probe.fillStyle = css.startsWith("--") ? token(css) : css;
      probe.fillRect(0, 0, 1, 1);
      const [r, gr, b] = probe.getImageData(0, 0, 1, 1).data;
      return [r, gr, b];
    };
    frame = build({ g, w, h, color, token });
    frame(time);
  };

  const tick = (now: number) => {
    time += Math.min(STEP, (now - (last ?? now)) / 1000);
    last = now;
    frame(time);
    raf = requestAnimationFrame(tick);
  };
  const play = () => {
    cancelAnimationFrame(raf);
    last = undefined;
    if (!motion.matches) {
      time = still;
      frame(time);
    } else if (visible && !document.hidden) raf = requestAnimationFrame(tick);
  };

  const seen = new IntersectionObserver((entries) => {
    visible = entries[entries.length - 1].isIntersecting;
    play();
  });
  seen.observe(canvas);
  const resized = new ResizeObserver(() => {
    setup();
    play();
  });
  resized.observe(canvas);
  dark.addEventListener("change", setup);
  motion.addEventListener("change", play);
  document.addEventListener("visibilitychange", play);

  return () => {
    cancelAnimationFrame(raf);
    seen.disconnect();
    resized.disconnect();
    dark.removeEventListener("change", setup);
    motion.removeEventListener("change", play);
    document.removeEventListener("visibilitychange", play);
  };
}
