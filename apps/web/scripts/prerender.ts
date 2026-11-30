// After `vite build`: fills dist/index.html with the prerendered site, writes its markdown twin
// (index.md) plus llms.txt and llms-full.txt for agents, and the Vercel routes that serve the twin
// to agents at `/`. Vercel reads vercel.json from the repo, so commit it when it changes.
import { htmlToMarkdown, llmsFullTxt, llmsTxt, vercelRoutes } from "@usenotra/agentside/build";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { INSTALL, REPO } from "../src/links";

const SITE = "https://coop-for-t3code.paukraft.com";
const TITLE = "Co-op for T3 Code";
const DESCRIPTION =
  "Share projects, live agents and dev servers right in each other's T3 Code. Peer to peer, end-to-end encrypted, open source, no account.";

const web = join(import.meta.dir, "..");
const dist = join(web, "dist");
const ssr = join(web, "dist-ssr");

const { render } = await import(join(ssr, "prerender.js"));
await rm(ssr, { recursive: true });
const root = `<div id="root">${render()}</div>`;

const index = Bun.file(join(dist, "index.html"));
const html = await index.text();
if (!html.includes('<div id="root"></div>')) throw new Error('dist/index.html has no empty <div id="root">');
await Bun.write(index, html.replace('<div id="root"></div>', root));

const pages = [{ path: "/", title: TITLE, description: DESCRIPTION, markdown: htmlToMarkdown(root, { selector: "#root", siteUrl: SITE }) }];
await Bun.write(join(dist, "index.md"), pages[0].markdown);
const links = {
  Docs: [
    { title: "Install", url: INSTALL, description: "Build from source and install on macOS, Windows or Linux." },
    { title: "Source code", url: REPO, description: "README and development setup." },
  ],
};
await Bun.write(join(dist, "llms.txt"), llmsTxt(pages, { title: TITLE, description: DESCRIPTION, siteUrl: SITE, links }));
await Bun.write(join(dist, "llms-full.txt"), llmsFullTxt(pages, { siteUrl: SITE }));
await Bun.write(join(web, "vercel.json"), `${JSON.stringify(vercelRoutes(pages.map((page) => page.path)), null, 2)}\n`);
