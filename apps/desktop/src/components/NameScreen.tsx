import { useState, type FormEvent } from "react";
import { call, errorText } from "../api";
import type { LocalT3 } from "../types";
import type { ShowToast } from "../App";
import { Avatar } from "./ui/Avatar";
import { BrandName, Mark, Spinner } from "./ui/Icon";
import { Scroll } from "./ui/layout";
import { T3Status } from "./StatusFooter";

/** First launch: pick the name friends will see beside your character. */
export function NameScreen({ id, t3, onError }: { id: string; t3: LocalT3; onError: ShowToast }) {
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const trimmed = name.trim();

  const submit = (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    call("set_display_name", { name }).catch((err) => {
      onError(errorText(err));
      setBusy(false);
    });
  };

  return (
    <div className="screen is-forward">
      <Scroll className="welcome">
        <form className="welcome-form" onSubmit={submit}>
          <h1 className="welcome-brand display">
            <Mark size={30} />
            <BrandName />
          </h1>
          <p className="welcome-tagline">Build together in T3 Code, peer-to-peer</p>
          <p className="welcome-text">
            Share projects, chats and dev servers with friends, straight from your computer to theirs. No accounts.
          </p>
          <div className="welcome-you">
            <Avatar seed={id} size="lg" ring />
            <label className="field">
              <span className="field-label">Your name</span>
              <input
                className="input"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="e.g. Pau"
                maxLength={64}
                autoFocus
                autoComplete="off"
                spellCheck={false}
                aria-describedby="name-hint"
              />
            </label>
          </div>
          <p id="name-hint" className="hint">
            Friends see this next to everything you share.
          </p>
          <button type="submit" className="btn btn-signal btn-lg" disabled={!trimmed || busy} aria-busy={busy}>
            {busy ? <Spinner /> : null} Continue
          </button>
        </form>
      </Scroll>
      <footer className="footer">
        <T3Status t3={t3} />
      </footer>
    </div>
  );
}
