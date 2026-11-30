import { OpenPanel } from "@openpanel/web";

const clientId = import.meta.env.VITE_OPENPANEL_CLIENT_ID;

/**
 * OpenPanel page views and outgoing links, sent through our own `/api/op` (api/op/track.ts)
 * so blockers that know the vendor's host leave them alone. Nothing is tracked under `vite dev`,
 * nor in a build without `VITE_OPENPANEL_CLIENT_ID`, so a fork's visitors don't count as ours.
 */
const op = new OpenPanel({
  apiUrl: "/api/op",
  clientId,
  trackScreenViews: true,
  trackOutgoingLinks: true,
  disabled: import.meta.env.DEV || !clientId,
});

export const track = (name: string) => op.track(name);
