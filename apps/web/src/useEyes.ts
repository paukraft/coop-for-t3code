// Every face on the page looks at the pointer: its eyes shift up to `REACH` (in the face's own
// 40-unit drawing) towards it, further the farther away it is.
import { useEffect } from "react";

const REACH = 2.6;
/** CSS px at which the eyes reach their furthest. */
const FAR = 320;

export function useEyes() {
  useEffect(() => {
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    let pending = 0;
    let px = 0;
    let py = 0;
    const look = () => {
      pending = 0;
      for (const eyes of document.querySelectorAll<SVGElement>(".avatar-eyes")) {
        const face = eyes.closest(".avatar")!.getBoundingClientRect();
        const dx = px - (face.left + face.width / 2);
        const dy = py - (face.top + face.height / 2);
        const d = Math.hypot(dx, dy) || 1;
        const k = (REACH * Math.min(1, d / FAR)) / d;
        eyes.style.translate = `${(dx * k).toFixed(2)}px ${(dy * k * 0.8).toFixed(2)}px`;
      }
    };
    const move = (e: PointerEvent) => {
      px = e.clientX;
      py = e.clientY;
      pending ||= requestAnimationFrame(look);
    };
    window.addEventListener("pointermove", move, { passive: true });
    return () => {
      window.removeEventListener("pointermove", move);
      cancelAnimationFrame(pending);
    };
  }, []);
}
