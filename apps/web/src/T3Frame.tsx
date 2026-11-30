// T3 Code in a frame: public/t3code is a mock of its window built from T3 Code's own source. This
// hands it the scene to draw and hears its send button.
import { useEffect, useRef, useState } from "react";

export type SceneMessage =
  | { kind: "user" | "assistant"; id: string; text: string }
  | { kind: "work"; id: string; label: string; icon: "eye" | "square-pen" | "terminal" }
  | { kind: "working"; id: string; elapsed: string };

export interface SceneThread {
  id: string;
  projectId: string;
  title: string;
  branch?: string;
  age: string;
  status?: "working" | "unread";
  workingFor?: string;
  provider?: "claudeAgent" | "codex";
}

/** A terminal tab's title and output, oldest line first; `prompt` lines draw as a shell prompt. */
export interface SceneTerminal {
  title: string;
  lines: { text: string; kind?: "prompt" | "output" | "success" | "muted" }[];
  /** a blinking caret after the last line, while typing */
  caret?: boolean;
}

/** What the window shows: the sidebar's list, newest first, and the open thread. */
export interface Scene {
  projects: { id: string; name: string; path: string; icon: { kind: "auto" } }[];
  threads: SceneThread[];
  open: {
    threadId: string;
    messages: SceneMessage[];
    draft: string;
    running: boolean;
    /** the machine it runs on, when it's not this one */
    environment?: { label: string; kind: "laptop" };
    /** T3 Code's terminal drawer, open under the chat */
    terminal?: SceneTerminal;
  };
}

/** The mock's handle on its window. */
interface Frame {
  show(scene: Scene): void;
  onSend: (() => void) | null;
}

export function T3Frame({ scene, onSend }: { scene: Scene; onSend: () => void }) {
  const [win, setWin] = useState<Window & { t3code?: Frame }>();
  const send = useRef(onSend);
  send.current = onSend;

  useEffect(() => {
    const frame = win?.t3code;
    if (!frame) return;
    frame.onSend = () => send.current();
    frame.show(scene);
  });

  return (
    <div className="t3">
      <iframe src="/t3code/coop.html" title="T3 Code" onLoad={(e) => setWin(e.currentTarget.contentWindow ?? undefined)} />
    </div>
  );
}
