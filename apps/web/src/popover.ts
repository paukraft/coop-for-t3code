// Outside Tauri the desktop UI runs on its mock backend: sample people, nothing real.
// The site around this frame watches that backend and plays T3 Code and a browser beside it (see Demo.tsx).
import "@coop-for-t3code/desktop/ui";
import "./popover.css";
import { backend, type Backend } from "@coop-for-t3code/desktop/api";

declare global {
  interface Window {
    coop?: Promise<Backend>;
  }
}

window.coop = backend();

// Framed in the site's hero, the app's autofocus would scroll the page to it as it plays.
const focus = HTMLElement.prototype.focus;
HTMLElement.prototype.focus = function (options?: FocusOptions) {
  focus.call(this, { ...options, preventScroll: true });
};
