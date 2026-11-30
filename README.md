# Co-op for T3 Code

Peer-to-peer multiplayer for [T3 Code](https://t3.codes) over [iroh](https://iroh.computer).

Share selected projects, chats, and local dev servers with friends — directly inside their native T3 Code app, with granular permissions, end-to-end encryption, and zero self-hosted servers.

## Install

Everyone, host and friends, needs T3 Code v0.1.13 or newer.

On Linux, the automated tests pass, but nobody has tried the app on a real computer yet.

There are no downloads: you build it from source, with [Rust](https://rustup.rs) and [Bun](https://bun.sh). Windows also needs the [Microsoft C++ Build Tools](https://v2.tauri.app/start/prerequisites/#windows), Linux [Tauri's system packages](https://v2.tauri.app/start/prerequisites/#linux) (Debian/Ubuntu: `sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev build-essential file`).

```sh
git clone https://github.com/paukraft/coop-for-t3code && cd coop-for-t3code
bun install
bun run build:desktop
```

The app lands in `target/release/bundle/`:

- **macOS:** copy `macos/Co-op for T3 Code.app` to `/Applications` and open it. It lives in the menu bar.
- **Windows:** run `nsis/*-setup.exe`. It lives in the system tray, maybe behind the overflow arrow.
- **Linux:** install the `.deb` in `deb/` or run the AppImage in `appimage/`. It lives in the system tray.

A build made on your own computer opens without the unsigned-app warning. A build copied over from elsewhere gets it the first time:

- **macOS:** open **System Settings → Privacy & Security** and click **Open Anyway** next to Co-op for T3 Code (before macOS 15: right-click the app → **Open**). If it says the app "is damaged": `xattr -dr com.apple.quarantine "/Applications/Co-op for T3 Code.app"`.
- **Windows:** SmartScreen → **More info** → **Run anyway**.

Or let your agent do it:

```
Please build and install Co-op for T3 Code (https://github.com/paukraft/coop-for-t3code) on my computer: clone it, follow the Install section of its README, and open the app when it's done.
```

## Update

Friends don't need the same version of Co-op for T3 Code. When a newer release is out, the app shows a banner with a prompt for your agent. To look for one, it asks GitHub about once a day and sends nothing about you (GitHub sees your IP address).

To update by hand, check out the release's tag, build it, quit the app, then install it as above. Leave the data folder alone: it holds your identity, friends and settings.

## Development

Layout: `packages/core` (Rust: iroh transport, pairing, control, tunnels, T3 Code integration), `packages/policy` (Rust: host policy engine), `apps/desktop` (Tauri v2 tray app: React UI in `src/`, Rust shell in `src-tauri/`), `apps/web` (the website: `cd apps/web && bun run dev`; its demo frames the desktop UI on its mock backend).

Prerequisites: [Rust](https://rustup.rs) (stable), [Bun](https://bun.sh), and the [Tauri system dependencies](https://v2.tauri.app/start/prerequisites/) for your OS (on Debian/Ubuntu: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev`).

```sh
bun install
cd apps/desktop
bun run tauri dev   # the tray app, with the UI hot-reloading
bun run dev         # the UI alone in a browser, on an in-memory mock backend (see src/mock.ts)
```

The app keeps its identity and state in the OS data dir (`~/Library/Application Support/coop-for-t3code`, `%APPDATA%\coop-for-t3code`, `~/.local/share/coop-for-t3code`). `COOP_DATA_DIR` points it elsewhere, which is also how two instances run side by side on one machine (an instance with its own data dir skips the single-instance check). Build once, then start each with its own dir:

```sh
cd apps/desktop
bun run tauri build --debug --no-bundle
COOP_DATA_DIR=/tmp/coop-a ../../target/debug/coop-for-t3code &
COOP_DATA_DIR=/tmp/coop-b ../../target/debug/coop-for-t3code &
```

Each shows its own tray icon; invite one from the other. An instance on its own data dir doesn't offer "Start at login", so it never touches the real login item. `RUST_LOG` sets the log level (default `info`). To keep a test instance away from your real T3 Code, also set `T3CODE_HOME` to an empty dir.

Tests and lints (the desktop crate embeds `apps/desktop/dist`, so build the UI first):

```sh
(cd apps/desktop && bun run build)
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

`cargo test -p coop-desktop -- --ignored` also runs two full app backends against each other over the real network.

### Compatibility

Every version works with v0.1.0 and everything since. Before changing a message, read the rules in [`wire/mod.rs`](./packages/core/src/wire/mod.rs); before changing saved data, those on `FORMAT` in [`store.rs`](./packages/core/src/store.rs). [`compat.rs`](./packages/core/tests/compat.rs) holds both to the first release. What a friend's T3 Code may send is listed in [`packages/policy`](./packages/policy/src/rpc): calls that aren't listed are refused, and new fields are dropped or refused, until reviewed.

### Releasing

1. Set `version` in the root `Cargo.toml` and run `cargo check` to update `Cargo.lock`.
2. Run the tests. Try it with the oldest T3 Code the README supports and the newest, also with a different one on each side.
3. Push the tag `v<version>`. Once it builds on every system, the release workflow drafts a release; publishing it shows everyone the update banner.

## License

[MIT](./LICENSE). Report vulnerabilities as [SECURITY.md](./SECURITY.md) says. Not affiliated with or endorsed by T3 Code.
