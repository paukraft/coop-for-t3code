// Co-op's own icons: a 16×16 grid, round caps and joins, about 1.5 px of stroke at any size.
const ICONS = {
  plus: <path d="M8 3.25v9.5M3.25 8h9.5" />,
  back: <path d="M9.75 3.5 5.25 8l4.5 4.5" />,
  chevron: <path d="M6.25 3.5 10.75 8l-4.5 4.5" />,
  down: <path d="M3.5 6.25 8 10.75l4.5-4.5" />,
  close: <path d="m4.25 4.25 7.5 7.5M11.75 4.25l-7.5 7.5" />,
  check: <path d="M3.25 8.5 6.5 11.75 12.75 4.5" />,
  search: (
    <>
      <circle cx="7" cy="7" r="4.25" />
      <path d="m10.25 10.25 3 3" />
    </>
  ),
  copy: (
    <>
      <rect x="5.5" y="5.5" width="7.5" height="7.5" rx="2" />
      <path d="M10.5 3.5A1.5 1.5 0 0 0 9 2.75H4.25a1.5 1.5 0 0 0-1.5 1.5V9a1.5 1.5 0 0 0 .75 1.3" />
    </>
  ),
  paste: (
    <>
      <rect x="3.25" y="3" width="9.5" height="10.75" rx="2" />
      <path d="M6 3V2.75a.75.75 0 0 1 .75-.75h2.5a.75.75 0 0 1 .75.75V3M5.75 7.5h4.5M5.75 10.25h3" />
    </>
  ),
  external: (
    <path d="M9.5 3h3.5v3.5M13 3 7.5 8.5M11.5 9.5v2a1.5 1.5 0 0 1-1.5 1.5H4.5A1.5 1.5 0 0 1 3 11.5V6a1.5 1.5 0 0 1 1.5-1.5h2" />
  ),
  sliders: (
    <>
      <path d="M2.75 4.5h4.5M10.75 4.5h2.5M2.75 11.5h2.5M8.75 11.5h4.5" />
      <circle cx="9" cy="4.5" r="1.75" />
      <circle cx="7" cy="11.5" r="1.75" />
    </>
  ),
  lock: (
    <>
      <rect x="3.25" y="7" width="9.5" height="6.75" rx="2" />
      <path d="M5.5 7V5.25a2.5 2.5 0 0 1 5 0V7" />
    </>
  ),
  server: (
    <>
      <rect x="2.75" y="2.75" width="10.5" height="4.5" rx="1.5" />
      <rect x="2.75" y="8.75" width="10.5" height="4.5" rx="1.5" />
      <path d="M5.25 5h.01M5.25 11h.01" />
    </>
  ),
  alert: (
    <>
      <path d="M7.13 2.75a1 1 0 0 1 1.74 0l5.2 9.25a1 1 0 0 1-.87 1.5H2.8a1 1 0 0 1-.87-1.5Z" />
      <path d="M8 6.5v2.75M8 11.25h.01" />
    </>
  ),
  info: (
    <>
      <circle cx="8" cy="8" r="5.75" />
      <path d="M8 7.5v3.25M8 5.25h.01" />
    </>
  ),
  shield: (
    <>
      <path d="M8 2 3 3.75v4c0 3 2.1 5.2 5 6.25 2.9-1.05 5-3.25 5-6.25v-4Z" />
      <path d="m5.75 8 1.6 1.6L10.5 6.5" />
    </>
  ),
  terminal: (
    <>
      <rect x="1.75" y="2.75" width="12.5" height="10.5" rx="2" />
      <path d="m4.75 6.25 2 1.75-2 1.75M8.5 10h2.75" />
    </>
  ),
  git: (
    <>
      <circle cx="4.5" cy="3.75" r="1.5" />
      <circle cx="4.5" cy="12.25" r="1.5" />
      <circle cx="11.5" cy="5.75" r="1.5" />
      <path d="M4.5 5.25v5.5M11.5 7.25c0 2.25-2 3-7 3.5" />
    </>
  ),
  file: (
    <>
      <path d="M9 2.25H4.75a1.5 1.5 0 0 0-1.5 1.5v8.5a1.5 1.5 0 0 0 1.5 1.5h3" />
      <path d="M9 2.25v3h3.25M12.25 5.25 9 2.25M12.25 5.25V7" />
      <path d="m12.6 8.9 1.5 1.5-3.85 3.85H8.75v-1.5Z" />
    </>
  ),
  chat: (
    <path d="M13.25 7.75c0 2.75-2.35 4.75-5.25 4.75-.75 0-1.45-.13-2.1-.37L2.75 13.25l.95-2.6c-.6-.8-.95-1.8-.95-2.9C2.75 5 5.1 3 8 3s5.25 2 5.25 4.75Z" />
  ),
  organize: <path d="M3 4.5h10M3 8h7M3 11.5h4.5" />,
  folder: (
    <path d="M2.25 4.75a1.5 1.5 0 0 1 1.5-1.5h2.6l1.4 1.5h4.5a1.5 1.5 0 0 1 1.5 1.5v5.5a1.5 1.5 0 0 1-1.5 1.5h-8.5a1.5 1.5 0 0 1-1.5-1.5Z" />
  ),
  link: (
    <path d="M6.75 9.25a2.75 2.75 0 0 0 3.9 0l2.1-2.1a2.75 2.75 0 0 0-3.9-3.9l-.6.6M9.25 6.75a2.75 2.75 0 0 0-3.9 0l-2.1 2.1a2.75 2.75 0 0 0 3.9 3.9l.6-.6" />
  ),
  globe: (
    <>
      <circle cx="8" cy="8" r="5.75" />
      <path d="M2.25 8h11.5M8 2.25c1.6 1.6 2.4 3.5 2.4 5.75S9.6 12.15 8 13.75C6.4 12.15 5.6 10.25 5.6 8S6.4 3.85 8 2.25Z" />
    </>
  ),
  pause: (
    <>
      <circle cx="8" cy="8" r="5.75" />
      <path d="M6.75 6v4M9.25 6v4" />
    </>
  ),
  download: <path d="M8 2.75v7.5M4.75 7 8 10.25 11.25 7M3.25 13.25h9.5" />,
  bell: (
    <path d="M4.25 10.75V7.5a3.75 3.75 0 0 1 7.5 0v3.25l1 1.5h-9.5ZM6.75 13.75h2.5" />
  ),
  power: <path d="M8 2.5v5M5 4.25a4.75 4.75 0 1 0 6 0" />,
  send: <path d="M13.25 2.75 6.75 9.25M13.25 2.75l-4 10.5-2.5-4-4-2.5z" />,
  enter: <path d="M9.25 2.75h2.5a1.5 1.5 0 0 1 1.5 1.5v7.5a1.5 1.5 0 0 1-1.5 1.5h-2.5M2.75 8h7M7 5.25 9.75 8 7 10.75" />,
  unlink: (
    <path d="M6.75 9.25 9.25 6.75M5.6 7.4 4 9a2.75 2.75 0 0 0 3.9 3.9l1.6-1.6M10.4 8.6 12 7A2.75 2.75 0 0 0 8.1 3.1L6.5 4.7M2.75 2.75l10.5 10.5" />
  ),
} as const;

export type IconName = keyof typeof ICONS;

/** Decorative: whatever it stands for is said in text or in the control's accessible name. */
export function Icon({ name, size = 16 }: { name: IconName; size?: 12 | 14 | 16 | 18 }) {
  return (
    <svg
      className="icon"
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth={Math.max(1.6, 24 / size)}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      {ICONS[name]}
    </svg>
  );
}

/** Co-op's mark: you (filled, marigold) and player 2 (outlined) side by side. */
export function Mark({ size = 24 }: { size?: number }) {
  return (
    <svg className="mark" width={size} height={size} viewBox="0 0 24 24" aria-hidden>
      <rect x="1.5" y="5" width="13" height="13" rx="4.5" fill="var(--signal)" />
      <rect x="9.25" y="6" width="13" height="13" rx="4.5" fill="none" stroke="currentColor" strokeWidth="2" />
    </svg>
  );
}

/** The name as set: "Co-op" in the surrounding display face, "for T3 Code" quiet beside it. */
export function BrandName() {
  return (
    <span className="brand-name">
      Co-op <span className="brand-for">for T3 Code</span>
    </span>
  );
}

/** A small ring that sweeps: something is being set up or looked for. */
export function Spinner({ size = 14 }: { size?: number }) {
  return (
    <svg className="spinner" width={size} height={size} viewBox="0 0 16 16" fill="none" aria-hidden>
      <circle cx="8" cy="8" r="6" stroke="currentColor" strokeOpacity="0.25" strokeWidth="2" />
      <path d="M8 2a6 6 0 0 1 6 6" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  );
}
