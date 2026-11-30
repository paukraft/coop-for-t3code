import { useEffect, useState } from "react";
import { track } from "./analytics";
import { REPO } from "./links";

const PROMPT = `Please build and install Co-op for T3 Code (${REPO}) on my computer: clone it, follow the Install section of its README, and open the app when it's done.`;

const LABELS = { idle: "Let your agent install it", copied: "Prompt copied. Paste it", failed: "Couldn't copy" };

/** Copies a prompt that has the visitor's coding agent build and install Co-op. */
export function InstallButton() {
  const [state, setState] = useState<keyof typeof LABELS>("idle");

  useEffect(() => {
    if (state === "idle") return;
    const t = setTimeout(() => setState("idle"), 2400);
    return () => clearTimeout(t);
  }, [state]);

  const copy = () => {
    track("install_prompt_copied");
    return navigator.clipboard.writeText(PROMPT).then(
      () => setState("copied"),
      () => setState("failed"),
    );
  };

  // both labels stay laid out, so the button keeps its width while they cross-fade
  return (
    <button className="btn btn-signal btn-cta install" data-state={state} onClick={copy} type="button" aria-label={LABELS[state]}>
      <svg className="icon install-icon" width="16" height="16" viewBox="0 0 16 16" aria-hidden>
        <g className="install-copy" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round">
          <rect x="5.5" y="5.5" width="8" height="8" rx="2" />
          <path d="M10.5 3.2V3a1.5 1.5 0 0 0-1.5-1.5H4A2.5 2.5 0 0 0 1.5 4v5A1.5 1.5 0 0 0 3 10.5h.2" />
        </g>
        <path className="install-check" d="M3 8.5 6.5 12 13 4.5" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
      <span className="install-labels">
        <span className="install-label" aria-hidden>
          {LABELS.idle}
        </span>
        <span className="install-label" aria-hidden>
          {state === "failed" ? LABELS.failed : LABELS.copied}
        </span>
      </span>
    </button>
  );
}
