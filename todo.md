# Todo: WebKit browser panes (branch `feature/webkit-pane`)

Goal: a pane can be a real web browser (macOS WKWebView), beside terminals.
Behind the Cargo feature `browser` (off by default). macOS first.

Design: GPUI's `NativeView` (vendor/gpui-pre/src/window/native_view.rs) hosts a
WKWebView built with `objc2-web-kit` (not wry). GPUI cuts a hole for it, so
overlays paint on top, and it hides itself when not painted.

## Phase 0: proof of concept
- [x] Optional macOS dependency `objc2-web-kit` under feature `browser`
- [x] `src/browser.rs`: `BrowserView` entity, WKWebView in a `NativeView`, hard-coded URL
- [x] `src/window.rs`: `browsers` map keyed by pane id; draw it for `Content::Mod { name: "browser" }`
- [x] Default build and `--features browser` build both pass; tests pass (herdr-shell `a_readonly_script_editor_remains_selectable` already fails on upstream master)
- [x] Manual check with a scratch `HERDR_APP_HOME`: typing, scroll, copy/paste, overlay on top, tab switch, split resize (user confirmed 2026-12-04; IME not tried)

## Phase 1: commands and mod API
- [ ] `Browser` component from the `herdr` host module (src/mods.rs), props `{ url, pane }`
      (not done: see report; the NativeView is created and painted by the host in `render_block`, outside the QuickJS mod tree, so a mod-tree component needs a new host element type in herdr-shell. Deferred.)
- [x] `defaults/mods/browser/` (mod.json, main.js)
- [x] `browser.open { url, place: tab | right | down }` in src/commands.rs
- [x] Without the feature: "browser not available in this build"

## Phase 2: navigation
- [x] Commands `browser.back|forward|reload|stop|navigate` (pane? default focused; navigate without url asks the person)
      (no separate host functions: commands are the API; mods call `run("browser.back", {pane})`)
- [x] Live state in the pane snapshot: `panes()[i].browser = {url, title, loading, can_go_back, can_go_forward, progress}` (250 ms poll, publishes only on change); pane props `url` follows the page
- [x] Address bar in the `pane` header mod for browser panes (back/forward/reload|stop, title + address; click address opens the prompt dialog, then `browser.navigate`)
- [x] Manual window check of Phase 2 (user confirmed 2026-12-04: buttons, address dialog, title/url updates, rename dialog)

## Phase 3: persistence
- [x] Remember each pane's URL (`props.url` follows the page; `url_to_store` skips empty, unchanged and loading about:blank; `set_mod_prop` reports no change, so no save; fragment changes are stored once)
- [x] Restore on start: core doc -> `Document::replace` -> `sync_browsers` opens `props.url` once per pane id (test: `a_browser_pane_keeps_its_url_through_save_and_load`)
- [x] Drop views when a pane, tab or space closes (`sync_browsers` retains by pane id, `poll_browsers` prunes states and titles); moved panes keep their id and view; `BrowserView` Drop stops loading and blanks the page so media stops
- [x] Unnamed tab with a focused browser pane is named after the page title (else host, else "Browser") from `Model::tab_name`; `tab.page` flag; `tabs` and `sheet-tabs` mods use it; saved name untouched
- [x] Manual window check of Phase 3 (restart) (user confirmed 2026-12-04: restore, tab title, rename wins, audio stops on close, drag keeps page)
- [ ] Later: persist back/forward history and scroll position (not done on purpose)

## Phase 4: input, focus, overlays
- [ ] Click into page focuses the pane; `pane.go` / restore focus reach the web view
- [ ] Modal overlays take mouse input; corner covers paint over the page
- [ ] Snapshot image for pane drag and float animations
- [ ] Decide which Herdr keys fire before the page (`reserve_action` is all or nothing)

## Phase 5: docs and release
- [ ] defaults/AGENTS.md, src/SKILL.md, defaults/herdr.d.ts, `just api-update`, CHANGELOG

## Later: remote spaces
- [ ] Page traffic through the space's machine: tunnel in herdr-core (fork
      herdrdev/herdr-core) + WebKit proxy config (macOS 14+). Check WebKit proxy support first.
- [ ] Until then: `ssh -L` for remote dev servers.

## Notes
- Never run a bare `target/*/herdr-app` without a scratch `HERDR_APP_HOME`.
- `herdr-app shot` cannot capture the web view (shows a hole).
- Upstreaming needs the maintainer's OK (AGENTS.md "ask Can").
- Build needs Zig 0.16.0: `ZIG=$PWD/target/zig-dl/zig-aarch64-macos-0.16.0/zig` (Homebrew has 0.17.1).
- New dependencies: `cargo-about` 0.9.3 (`cargo install --locked cargo-about --version 0.9.3 --features cli`), then `just notices`.
- Upstream is not rustfmt-formatted; don't run `cargo fmt` on whole files.
- Test window: `HERDR_APP_HOME=<scratch>/home HC_SESSION=test-wk XDG_STATE_HOME=/tmp/hwk target/debug/herdr-app`. Keep XDG_STATE_HOME short: the core socket path must be under 104 bytes.
- Pane headers differ per layout: `main` uses `sheet-pane`, `terminals` uses `terminals-pane`, the `pane` mod is for custom layouts. The address bar is in `sheet-pane` and `pane`; `terminals-pane` still shows a plain header for browser panes.
