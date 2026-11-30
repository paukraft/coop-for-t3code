import { useState } from "react";
import { copyText, errorText } from "../api";
import type { ShowToast } from "../App";
import { Icon } from "./ui/Icon";

const REPO = "https://github.com/paukraft/coop-for-t3code";
/** The version whose banner was dismissed; a later one shows again. */
const DISMISSED = "dismissed-update";

const prompt = (version: string) =>
  `Please update Co-op for T3 Code on my computer to v${version}: clone ${REPO} at the tag v${version} into a new folder and build it as the Install section of its README says. Only once the build has succeeded, quit the running app, replace it with the new build and open it. Leave the app's data folder alone: it holds my identity, friends and settings.`;

export function CopyUpdatePrompt({ version, toast }: { version: string; toast: ShowToast }) {
  const copy = () =>
    void copyText(prompt(version)).then(
      () => toast("Copied. Paste it to your agent.", "info"),
      (e) => toast(errorText(e)),
    );
  return (
    <button type="button" className="btn btn-signal btn-xs" onClick={copy}>
      Copy update prompt
    </button>
  );
}

/** A newer version is out: the prompt that has my agent install it, or dismiss until the next one. */
export function UpdateBanner({ version, toast }: { version: string; toast: ShowToast }) {
  const [dismissed, setDismissed] = useState(() => localStorage.getItem(DISMISSED));
  if (dismissed === version) return null;
  const dismiss = () => {
    localStorage.setItem(DISMISSED, version);
    setDismissed(version);
  };
  return (
    <div className="knock" role="status">
      <Icon name="download" />
      <div className="knock-body">
        <p className="knock-text">Update available</p>
        <p className="knock-note num">v{version}</p>
      </div>
      <CopyUpdatePrompt version={version} toast={toast} />
      <button type="button" className="btn btn-icon is-sm" onClick={dismiss} aria-label="Dismiss update" title="Dismiss">
        <Icon name="close" size={12} />
      </button>
    </div>
  );
}
