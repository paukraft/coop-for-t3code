import { errorText, openUrl } from "../api";
import type { LocalT3 } from "../types";
import type { ShowToast } from "../App";
import { Icon, Spinner, type IconName } from "./ui/Icon";

const T3_SITE = "https://t3.codes/";

function describe(t3: LocalT3): { icon: IconName | null; text: string; version?: string } {
  switch (t3.status) {
    case "connecting":
      return { icon: null, text: "Connecting to T3 Code" };
    case "connected":
      return { icon: "check", text: "T3 Code connected", version: t3.version ? `v${t3.version}` : undefined };
    case "notRunning":
      return { icon: "pause", text: "T3 Code isn't running" };
    case "notInstalled":
      return { icon: "download", text: "T3 Code not found" };
    case "failed":
      return { icon: "alert", text: "Can't use T3 Code" };
  }
}

/** The local T3 Code connection: a shape per state (check, sweep, pause, download, alert) and words. */
export function T3Status({ t3 }: { t3: LocalT3 }) {
  const { icon, text, version } = describe(t3);
  return (
    <span className={`t3-status is-${t3.status}`} role="status" title={t3.status === "failed" ? t3.reason : undefined}>
      {icon ? <Icon name={icon} size={14} /> : <Spinner />}
      <span className="truncate">{text}</span>
      {version ? <span className="t3-version num">{version}</span> : null}
    </span>
  );
}

/** What to do about T3 Code's state, if anything. */
export function T3Action({ t3, onError }: { t3: LocalT3; onError: ShowToast }) {
  if (t3.status === "notInstalled") {
    return (
      <button type="button" className="btn btn-key btn-xs" onClick={() => openUrl(T3_SITE).catch((e) => onError(errorText(e)))}>
        Get T3 Code
      </button>
    );
  }
  if (t3.status === "failed") {
    return (
      <button
        type="button"
        className="btn btn-key btn-xs"
        onClick={() => onError(`T3 Code is running but the connection failed: ${t3.reason}`)}
      >
        Details
      </button>
    );
  }
  return null;
}

export function StatusFooter({ t3, onSettings, onError }: { t3: LocalT3; onSettings: () => void; onError: ShowToast }) {
  return (
    <footer className="footer">
      <T3Status t3={t3} />
      <T3Action t3={t3} onError={onError} />
      <span className="spacer" />
      <button type="button" className="btn btn-icon" onClick={onSettings} aria-label="Settings">
        <Icon name="sliders" />
      </button>
    </footer>
  );
}
