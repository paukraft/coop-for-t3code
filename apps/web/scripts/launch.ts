// Films the launch video (launch.html) frame by frame: 1920 × 1080, 60 fps.
// Needs the dev server (`bun dev`), Google Chrome and ffmpeg. Run: bun scripts/launch.ts [out.mp4]
// SITE=http://localhost:5199/ when the dev server runs elsewhere, FPS=10 for a quick look.
// Each frame is sought on the page; what keeps its own time (T3 Code, the laptops' canvas, CSS
// animations) runs on a paused fake clock stepped with it, however slow the screenshots are.
import { chromium } from "playwright-core";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const URL = new globalThis.URL("launch.html?film", process.env.SITE ?? "http://localhost:5173/").href;
const OUT = resolve(process.argv[2] ?? "launch.mp4");
const FPS = Number(process.env.FPS ?? 60);
const DT = 1000 / FPS;

const browser = await chromium.launch({ channel: "chrome" });
const page = await browser.newPage({ viewport: { width: 1280, height: 720 }, deviceScaleFactor: 1.5, colorScheme: "light" });
page.on("pageerror", (e) => console.error("page:", e.message));
await page.clock.install({ time: 0 });
await page.clock.pauseAt(1000);
await page.goto(URL);

// loading runs on the fake clock too
const composers = [0, 1].map((i) => page.frameLocator(".window iframe").nth(i).locator("[data-chat-composer-stack]"));
for (let i = 0; ; i++) {
  await page.clock.runFor(100);
  await page.waitForTimeout(50);
  const up = await Promise.all(composers.map((c) => c.count()));
  if (up.every((n) => n > 0)) break;
  if (i > 300) throw new Error("the stage never got ready");
}
for (const frame of page.frames()) await frame.evaluate(() => document.fonts.ready.then(() => {}));

/** Pauses every animation in every frame and moves it on by `ms`; new ones start at 0. */
async function stepAnimations(ms: number) {
  for (const frame of page.frames()) {
    await frame.evaluate((ms) => {
      for (const a of document.getAnimations() as (Animation & { stepped?: boolean })[]) {
        const t = a.stepped ? Number(a.currentTime ?? 0) + ms : 0;
        a.pause();
        a.currentTime = t;
        a.stepped = true;
      }
    }, ms);
  }
}

const dir = await mkdtemp(join(tmpdir(), "launch-"));
const length = await page.evaluate(() => window.launch!.length);
const frames = Math.round(length * FPS);
for (let n = 0; n < frames; n++) {
  await page.evaluate((t) => window.launch!.seek(t), n / FPS);
  await page.clock.runFor(DT);
  // T3 Code renders off the fake clock: let it commit before the shot
  await page.waitForTimeout(12);
  await stepAnimations(DT);
  await page.screenshot({ path: join(dir, `${String(n).padStart(5, "0")}.png`) });
}
await browser.close();
console.log(`${frames} frames, ${length.toFixed(1)}s`);

const ffmpeg = Bun.spawnSync(
  [
    "ffmpeg", "-y", "-loglevel", "error",
    "-framerate", String(FPS), "-i", join(dir, "%05d.png"),
    "-c:v", "libx264", "-preset", "slow", "-crf", "16", "-profile:v", "high", "-pix_fmt", "yuv420p", "-movflags", "+faststart",
    OUT,
  ],
  { stdio: ["ignore", "inherit", "inherit"] },
);
await rm(dir, { recursive: true });
if (!ffmpeg.success) process.exit(1);
console.log(OUT);
