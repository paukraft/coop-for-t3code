// How things move in the launch video: each a number from the time alone.

export const clamp = (k: number) => Math.min(1, Math.max(0, k));
export const mix = (a: number, b: number, k: number) => a + (b - a) * k;
export const inOut = (k: number) => (k < 0.5 ? 4 * k ** 3 : 1 - (-2 * k + 2) ** 3 / 2);
/** 0 to 1 from `at` on, a little past it and back. */
export const spring = (t: number, at: number) => {
  const s = t - at;
  return s <= 0 ? 0 : 1 - Math.exp(-8 * s) * (Math.cos(10 * s) + 0.8 * Math.sin(10 * s));
};
/** 0 to 1 over `length` from `at` on. */
export const ramp = (t: number, at: number, length = 0.4) => inOut(clamp((t - at) / length));
/** `text` as far as it's typed between `from` and `to`. */
export const typed = (text: string, t: number, from: number, to: number) => text.slice(0, Math.ceil(text.length * clamp((t - from) / (to - from))));
