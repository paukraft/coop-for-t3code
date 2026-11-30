import { useCallback, useEffect, useState } from "react";
import {
  PANEL_SHOWN,
  STATE_CHANGED,
  type AppState,
  type CommandArgs,
  type CommandName,
  type CommandResult,
  type LocalProject,
} from "./types";

export interface Backend {
  call<C extends CommandName>(cmd: C, args: CommandArgs<C>): Promise<CommandResult<C>>;
  /** Calls `cb` with every state-changed event's payload. Returns an unsubscribe function. */
  onStateChanged(cb: (state: AppState | null) => void): () => void;
  /** Calls `cb` whenever the panel is shown. Returns an unsubscribe function. */
  onPanelShown(cb: () => void): () => void;
  /** Opens an `https://t3.codes/` or `t3code://pair?…` URL with the OS. A friend's server opens with `open_port`. */
  openUrl(url: string): Promise<void>;
  copyText(text: string): Promise<void>;
  pasteText(): Promise<string>;
}

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function tauriBackend(): Promise<Backend> {
  const [{ invoke }, { listen }, opener, clipboard] = await Promise.all([
    import("@tauri-apps/api/core"),
    import("@tauri-apps/api/event"),
    import("@tauri-apps/plugin-opener"),
    import("@tauri-apps/plugin-clipboard-manager"),
  ]);
  const on = <T>(event: string, cb: (payload: T) => void) => {
    const unlisten = listen<T>(event, (e) => cb(e.payload));
    return () => void unlisten.then((f) => f());
  };
  return {
    call: (cmd, args) => invoke(cmd, args ?? undefined),
    onStateChanged: (cb) => on(STATE_CHANGED, cb),
    onPanelShown: (cb) => on(PANEL_SHOWN, cb),
    openUrl: (url) => opener.openUrl(url),
    copyText: (text) => clipboard.writeText(text),
    pasteText: () => clipboard.readText(),
  };
}

let backendPromise: Promise<Backend> | null = null;
export function backend(): Promise<Backend> {
  backendPromise ??= inTauri ? tauriBackend() : import("./mock").then((m) => m.mockBackend());
  return backendPromise;
}

export function call<C extends CommandName>(cmd: C, args: CommandArgs<C>): Promise<CommandResult<C>> {
  return backend().then((b) => b.call(cmd, args));
}

export const openUrl = (url: string) => backend().then((b) => b.openUrl(url));
export const copyText = (text: string) => backend().then((b) => b.copyText(text));
export const pasteText = () => backend().then((b) => b.pasteText());

/** Rejections are strings per contract; normalise anything else. */
export function errorText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return "Something went wrong";
}

/**
 * `get_state` once, then each state-changed event's state; a null one (the node is gone)
 * refetches, which then rejects with why. A response older than the latest news never wins.
 */
export function useAppState(): { state: AppState | null; loadError: string | null; retry: () => void } {
  const [state, setState] = useState<AppState | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let alive = true;
    let latest = 0;
    let unsubscribe: (() => void) | undefined;
    const fetch = (b: Backend) => {
      const req = ++latest;
      b.call("get_state", undefined).then(
        (s) => alive && req === latest && setState(s),
        (e) => alive && req === latest && setLoadError(errorText(e)),
      );
    };
    backend().then((b) => {
      if (!alive) return;
      unsubscribe = b.onStateChanged((s) => {
        if (s === null) return fetch(b);
        latest++;
        setState(s);
      });
      fetch(b);
    });
    return () => {
      alive = false;
      unsubscribe?.();
    };
  }, [attempt]);

  const retry = useCallback(() => {
    setLoadError(null);
    setAttempt((n) => n + 1);
  }, []);

  return { state, loadError, retry };
}

/** The newer version that is out, if any (`check_update`), asked for on mount and whenever the panel is shown. */
export function useUpdate(): string | null {
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    let unsubscribe: (() => void) | undefined;
    const check = () =>
      void call("check_update", undefined).then(
        (v) => alive && setVersion(v),
        () => {}, // unknown: nothing to offer
      );
    backend().then((b) => {
      if (alive) unsubscribe = b.onPanelShown(check);
    });
    check();
    return () => {
      alive = false;
      unsubscribe?.();
    };
  }, []);
  return version;
}

export interface LocalProjects {
  projects: LocalProject[] | null;
  error: string | null;
  retry: () => void;
}

/** This computer's T3 Code projects, fetched on mount and again whenever the panel is shown. */
export function useLocalProjects(): LocalProjects {
  const [projects, setProjects] = useState<LocalProject[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let alive = true;
    let latest = 0;
    let unsubscribe: (() => void) | undefined;
    const fetch = () => {
      const req = ++latest;
      call("list_projects", undefined).then(
        (p) => {
          if (!alive || req !== latest) return;
          setProjects(p);
          setError(null);
        },
        (e) => alive && req === latest && setError(errorText(e)),
      );
    };
    backend().then((b) => {
      if (alive) unsubscribe = b.onPanelShown(fetch);
    });
    fetch();
    return () => {
      alive = false;
      unsubscribe?.();
    };
  }, [attempt]);

  const retry = useCallback(() => {
    setError(null);
    setAttempt((n) => n + 1);
  }, []);

  return { projects, error, retry };
}
