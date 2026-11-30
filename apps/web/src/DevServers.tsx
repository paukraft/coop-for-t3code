// Local apps, as one picture: your T3 Code with the game's dev server running in its terminal, and
// in front of it your friend's browser with that server open over the tunnel, the game playable.
// Then what it means, in three short points.
import { useEffect, useRef, useState } from "react";
import { Avatar, toneOf } from "@coop-for-t3code/desktop/components/ui/Avatar";
import { hostScene } from "./chat";
import { Game } from "./Game";
import { FRIEND, YOU } from "./people";
import { T3Frame, type SceneTerminal } from "./T3Frame";

/** Your T3 Code: a chat as it stood, the game's dev server going in the terminal. */
const TERMINAL: SceneTerminal = {
  title: "npm run dev",
  lines: [
    { kind: "prompt", text: "npm run dev" },
    { kind: "success", text: "VITE v8.0.0  ready in 312 ms" },
    { text: "➜  Local:   http://localhost:5173/" },
    { kind: "muted", text: "[vite] hmr update /src/boss.ts" },
  ],
};
const SCENE = hostScene({ sent: 0, elapsed: 0 }, "", TERMINAL);

const POINTS = [
  ["Found on its own", "Any dev server running in a project you share goes along. Nothing to set up."],
  ["Live as you build", "It's your real server, so hot reload keeps working for them while your agent edits."],
  ["Any local app", "Games, sites, APIs, Storybook. Each opens on their laptop like it runs there."],
];

export function DevServers() {
  const box = useRef<HTMLDivElement>(null);
  const [seen, setSeen] = useState(false);

  // the game runs only while it's on screen
  useEffect(() => {
    const io = new IntersectionObserver(([e]) => setSeen(e.isIntersecting));
    io.observe(box.current!);
    return () => io.disconnect();
  }, []);

  return (
    <>
      <div ref={box} className="dev-stage" data-ai-ignore>
        <figure className="dev-host" inert aria-hidden>
          <figcaption className="dev-who">
            <Avatar seed={YOU} size="xs" />
            Your T3 Code
          </figcaption>
          <div className="dev-window">
            <T3Frame scene={SCENE} onSend={() => {}} />
          </div>
        </figure>
        <figure className="dev-guest">
          <figcaption className="dev-who">
            <Avatar seed={FRIEND} size="xs" />
            Your friend's browser
          </figcaption>
          <div className="dev-browser">
            <div className="dev-bar">
              <span className="lights" aria-hidden>
                <i />
                <i />
                <i />
              </span>
              <span className="dev-url mono">localhost:5173</span>
            </div>
            <Game tone={toneOf(YOU)} active={seen} />
          </div>
        </figure>
      </div>
      <ul className="dev-points">
        {POINTS.map(([title, text]) => (
          <li key={title}>
            <h3 className="display">{title}</h3>
            <p>{text}</p>
          </li>
        ))}
      </ul>
    </>
  );
}
