// The launch video's stage (launch.html, dev only); scripts/launch.ts films it.
import { createRoot } from "react-dom/client";
import "@coop-for-t3code/desktop/fonts.css";
import "@coop-for-t3code/desktop/tokens.css";
import "@coop-for-t3code/desktop/controls.css";
import "../site.css";
import "./launch.css";
import { Launch } from "./Launch";

createRoot(document.getElementById("root")!).render(<Launch />);
