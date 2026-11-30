import icon from "@coop-for-t3code/desktop/icon.svg";
import { InstallButton } from "./Buttons";
import { Control } from "./Control";
import { HeroPair } from "./HeroPair";
import { Direct } from "./Direct";
import { DevServers } from "./DevServers";
import { useEyes } from "./useEyes";
import { AppleMark, GitHubMark, LinuxMark, T3CodeMark, WindowsMark } from "./logos";
import { CREATOR, INSTALL, IROH, REPO, T3CODE } from "./links";

/** "T3 Code" as its own site sets it: the T3 mark (as text too, for search engines), then the word. */
function T3Code({ className }: { className?: string }) {
  return (
    <span className={`t3-name ${className ?? ""}`} role="img" aria-label="T3 Code">
      <T3CodeMark aria-hidden />
      <span className="sr-only">T3 </span>
      Code
    </span>
  );
}

function OsMarks({ className }: { className: string }) {
  return (
    <span className={className} role="img" aria-label="macOS, Windows and Linux">
      <AppleMark aria-hidden />
      <WindowsMark aria-hidden />
      <LinuxMark aria-hidden />
    </span>
  );
}

function Brand({ small = false }: { small?: boolean }) {
  return (
    <a className={`brand${small ? " is-small" : ""}`} href="/">
      <img src={icon} alt="" width={small ? 28 : 34} height={small ? 28 : 34} />
      <span className="brand-co display">Co-op</span>
      <span className="brand-for">for T3 Code</span>
    </a>
  );
}

function Cta() {
  // agentside drops buttons, so agents get the install steps as links instead
  return (
    <div className="hero-cta" data-ai-content={`[Install](${INSTALL}) · [Read the code](${REPO})`}>
      <InstallButton />
      <a className="btn btn-key btn-cta" href={REPO}>
        <GitHubMark className="icon" width={16} height={16} aria-hidden />
        Read the code
      </a>
    </div>
  );
}

function Trust() {
  return (
    <p className="trust mono" data-ai-content="Open source · Peer to peer · No account · macOS, Windows and Linux">
      <span>Open source</span>
      <span>Peer to peer</span>
      <span>No account</span>
      <OsMarks className="trust-os" />
    </p>
  );
}

export function Site() {
  useEyes();
  return (
    <>
      <header className="hero">
        <nav className="nav">
          <Brand />
          <div className="nav-links">
            <a href="#how">How it works</a>
            <a href="#local-apps">Local apps</a>
            <a href="#control">Control</a>
            <a className="btn btn-key" href={REPO}>
              <GitHubMark className="icon" width={15} height={15} aria-hidden />
              GitHub
            </a>
          </div>
        </nav>

        <div className="hero-body">
          <div className="hero-copy">
            {/* data-ai-content: what agents read in place of the mark (scripts/prerender.ts) */}
            <h1 className="display" data-ai-content="# Multiplayer for T3 Code">
              Multiplayer for <T3Code />
            </h1>
            <p className="hero-sub">Share projects, live agents, and dev servers right in each other's T3 Code.</p>
            <Cta />
            <Trust />
          </div>
          <HeroPair />
        </div>
      </header>

      <main>
        <section id="how" className="section">
          <p className="eyebrow mono">Under the hood</p>
          <h2 className="display">Peer to peer. End-to-end encrypted.</h2>
          <p className="section-sub">
            Only your two laptops can read what's sent. Built on <a href={IROH}>iroh</a>.
          </p>
          <Direct />
        </section>

        <section id="local-apps" className="section">
          <p className="eyebrow mono">Local apps</p>
          <h2 className="display">Share your local apps.</h2>
          <p className="section-sub">
            Your dev servers go along with a session, tunneled peer to peer. Your friends open them in their own browser,
            like they run on their laptop.
          </p>
          <DevServers />
        </section>

        <section id="trust" className="section">
          <div className="warn">
            <svg
              className="warn-icon"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden
            >
              <path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z" />
              <path d="M12 9v4" />
              <path d="M12 17h.01" />
            </svg>
            <h2 className="display">Only share with people you'd hand your laptop to.</h2>
            <p className="warn-text">
              If someone can prompt your agent, they can ask it to do serious damage on your machine even when you only share
              one project. Only let people you fully trust send prompts, and use Watch for everyone else.
            </p>
          </div>
        </section>

        <section id="control" className="section">
          <p className="eyebrow mono">Control</p>
          <h2 className="display">You decide what they can see and do.</h2>
          <p className="section-sub">Per friend, per project, down to one chat. Nothing is shared until you turn it on.</p>
          <Control />
        </section>

        <section className="section end">
          <h2 className="display">Free and open source.</h2>
          <p className="end-sub">You both need T3 Code and Co-op.</p>
          <Cta />
          <Trust />
        </section>
      </main>

      <footer className="footer">
        <div className="footer-main" data-ai-ignore>
          <Brand small />
          <nav className="footer-links" aria-label="Elsewhere">
            <a href={T3CODE} aria-label="T3 Code">
              <T3CodeMark aria-hidden />
              Code
            </a>
            <a href={IROH}>iroh</a>
            <a href={REPO}>
              <GitHubMark aria-hidden />
              GitHub
            </a>
          </nav>
        </div>
        <div className="footer-fine">
          <p>
            Made by <a href={CREATOR}>Pau Kraft</a>
          </p>
          <p>Not affiliated with or endorsed by T3 Code.</p>
        </div>
      </footer>
    </>
  );
}
