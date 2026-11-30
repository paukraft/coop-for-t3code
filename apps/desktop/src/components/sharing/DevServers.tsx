import type { DevServer } from "../../types";

/** My dev servers a share covers, each with a one-click exclude, also while dev servers are off. */
export function DevServers({
  servers,
  excluded,
  onExclude,
}: {
  servers: DevServer[];
  excluded: number[];
  onExclude: (ports: number[]) => void;
}) {
  if (servers.length === 0) return null;
  const toggle = (port: number, exclude: boolean) =>
    onExclude(exclude ? [...excluded, port].sort((a, b) => a - b) : excluded.filter((p) => p !== port));
  return (
    <ul className="my-servers" aria-label="Dev servers">
      {servers.map((s) => {
        const isExcluded = s.sharing === "excluded";
        return (
          <li key={s.port} className={`my-server${isExcluded ? " is-excluded" : ""}`}>
            <span className="my-server-title">
              <b className="truncate">{s.projectTitle ?? "A shared project"}</b>
              <span className="mono">:{s.port}</span>
              {s.label ? <span className="port-detail">{s.label}</span> : null}
            </span>
            <span className="who">{isExcluded ? "Excluded" : s.sharing === "withheld" ? "Off" : "Shared"}</span>
            <button
              type="button"
              className="btn btn-ghost btn-xs"
              aria-label={`${isExcluded ? "Share" : "Exclude"} port ${s.port}`}
              onClick={() => toggle(s.port, !isExcluded)}
            >
              {isExcluded ? "Share" : "Exclude"}
            </button>
          </li>
        );
      })}
    </ul>
  );
}
