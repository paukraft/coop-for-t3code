// The hero's picture: a friend's T3 Code and yours, turned toward each other, the same chat open in
// both. It plays itself (the demo's chat, chat.ts): you and your friend take turns typing a prompt,
// each in your own T3 Code, and the agent on their laptop answers in both. Only to look at, and only
// running while it's on screen.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Avatar, toneOf } from "@coop-for-t3code/desktop/components/ui/Avatar";
import { FRIEND, YOU } from "./people";
import { guestScene, hostScene, TURNS, useChat, type By } from "./chat";
import { T3Frame, type Scene } from "./T3Frame";


const PEOPLE = { host: { seed: FRIEND, name: "Friend" }, guest: { seed: YOU, name: "You" } };
/** Who wrote each prompt, in order: the friend's turn from before, then the shared ones. */
const AUTHORS = [PEOPLE.host, ...TURNS.map((t) => PEOPLE[t.by])];
/** Room the frame makes above each prompt for who sent it, in its own px. */
const ROOM = `[data-message-role="user"] { padding-top: 26px; }`;

/** ms before a prompt starts, per key, before it's sent, and before it all starts over */
const THINK = 1400;
const KEY = 42;
const SEND = 600;
const AGAIN = 5000;

/** The chat, played: whoever's turn it is types, then sends; after the last turn, again. */
function useAutoChat(going: boolean) {
  const { chat, next, done, send, reset } = useChat(going);
  const [typed, setTyped] = useState(0);

  useEffect(() => {
    if (!going || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    if (done) {
      const t = setTimeout(reset, AGAIN);
      return () => clearTimeout(t);
    }
    if (!next) return;
    const finished = typed >= next.prompt.length;
    const t = setTimeout(
      () => {
        if (!finished) return setTyped((n) => n + 1);
        send();
        setTyped(0);
      },
      finished ? SEND : typed === 0 ? THINK : KEY,
    );
    return () => clearTimeout(t);
  }, [going, next, typed, done, send, reset]);

  const draft = next ? next.prompt.slice(0, typed) : "";
  return {
    typing: draft ? next!.by : null,
    host: hostScene(chat, next?.by === "host" ? draft : ""),
    guest: guestScene(chat, true, next?.by === "guest" ? draft : "", "Your friend"),
  };
}

/** A T3 Code window, each prompt in it headed with who sent it, as a group chat does. */
function Window({ scene, going }: { scene: Scene; going: boolean }) {
  const box = useRef<HTMLDivElement>(null);

  // the headers follow their prompts as the chat streams and scrolls, read from the frame's own layout
  useEffect(() => {
    if (!going) return;
    const hw = box.current!;
    const t3 = hw.querySelector<HTMLElement>(".t3")!;
    const faces = [...hw.querySelectorAll<HTMLElement>(".pair-author")];
    let frame = requestAnimationFrame(function draw() {
      frame = requestAnimationFrame(draw);
      const doc = t3.querySelector("iframe")?.contentDocument;
      if (!doc?.head) return;
      if (!doc.getElementById("pair-room")) doc.head.append(Object.assign(doc.createElement("style"), { id: "pair-room", textContent: ROOM }));
      const zoom = parseFloat(getComputedStyle(t3).getPropertyValue("--zoom"));
      const bubbles = doc.querySelectorAll('[data-message-role="user"] .rounded-2xl');
      // a prompt scrolled up under the window's header takes its own with it
      const view = doc.querySelector(".messages-timeline-scroll")?.getBoundingClientRect();
      faces.forEach((face, i) => {
        const r = bubbles[i]?.getBoundingClientRect();
        const seen = !!r && !!view && r.top >= view.top + 30 && r.bottom <= view.bottom;
        face.style.opacity = seen ? "1" : "0";
        if (r) face.style.translate = `${(r.right * zoom - face.offsetWidth - 4).toFixed(1)}px ${(r.top * zoom - face.offsetHeight - 4).toFixed(1)}px`;
      });
    });
    return () => cancelAnimationFrame(frame);
  }, [going]);

  return (
    <div ref={box} className="pair-window">
      <T3Frame scene={scene} onSend={() => {}} />
      {AUTHORS.map((who, i) => (
        <span key={i} className={`pair-author tone-${toneOf(who.seed)}`}>
          <Avatar seed={who.seed} size="xs" />
          {who.name}
        </span>
      ))}
    </div>
  );
}

function Side({ seed, name, note, typing, children }: { seed: string; name: string; note: string; typing: boolean; children: ReactNode }) {
  return (
    <figure className="pair-side">
      <figcaption className="pair-who">
        <Avatar seed={seed} size="xs" />
        <b>{name}</b>
        <span className="pair-note" data-typing={typing || undefined}>
          {typing ? "typing" : note}
          <span className="pair-dots" aria-hidden>
            <i />
            <i />
            <i />
          </span>
        </span>
      </figcaption>
      {children}
    </figure>
  );
}

export function HeroPair() {
  const box = useRef<HTMLDivElement>(null);
  const [going, setGoing] = useState(false);

  useEffect(() => {
    const io = new IntersectionObserver(([e]) => setGoing(e.isIntersecting));
    io.observe(box.current!);
    return () => io.disconnect();
  }, []);

  const { host, guest, typing } = useAutoChat(going);
  const is = (by: By) => typing === by;
  return (
    <div ref={box} className="pair" inert aria-hidden data-ai-ignore>
      <Side seed={FRIEND} name="Your friend's T3 Code" note="runs the agent" typing={is("host")}>
        <Window scene={host} going={going} />
      </Side>
      <Side seed={YOU} name="Your T3 Code" note="same chat, live" typing={is("guest")}>
        <Window scene={guest} going={going} />
      </Side>
    </div>
  );
}
