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
- [x] Click into page focuses the pane; `pane.go` / restore focus reach the web view
      (render: `page_focus_gain` compares the web view's GPUI focus with last frame, so only a gain moves the model; `pane_focus` returns the web view handle, so sync, `restore_focus` and `refocus_pane` give the page first responder; GPUI's NativeView then makes the NSView first responder and takes it back when a terminal is focused)
- [x] Modal overlays take mouse input: already by GPUI's hit test (the GPUI view sits above the native view and only passes a click through where the topmost hitbox is the native view; dialog backdrops and popups have hitboxes, so clicks and wheel stay with them). No patch needed.
- [x] Corner covers: layer `cornerRadius` + `masksToBounds` on the WKWebView from the pane frame radius (`BrowserView::set_corner_radius`)
- [x] Snapshot image for pane drag and float animations: not needed. Pane drag only draws a drop preview over the panes (the pane never moves) and floats hold mods and terminals, never a browser pane, so the native view never has to follow a transform. Revisit with `takeSnapshotWithConfiguration` only if a browser pane ever moves visually (animated tab slide, floating browser).
- [x] Key policy (see table in defaults/AGENTS.md): `reserve_action` for `ShellAction`, `CommandBinding` and the macOS app actions, so every Herdr binding fires before the page; editing and navigation keys stay with the page because shipped `global` binds none of them (test `shipped_keys_leave_the_pages_keys_to_the_page`). New `mod:browser` section, default `cmd-l` -> `browser.navigate`.
- [x] Manual window check of Phase 4 (user confirmed 2026-12-04: click focus, focus return, overlay mouse, key policy, Cmd+L, corners)
- [ ] Later: find in page (Cmd+F needs a find bar; WKWebView `find(_:configuration:)` exists), hover grip over a browser pane's top strip (the page swallows mouse moves there, so panes without a header cannot show the drag grip over a page)

Key policy (macOS defaults):
| Key | Goes to |
| --- | --- |
| Cmd+T/W/N/D/P/B, Cmd+Shift+P/W/D/L, Cmd+1-9, Ctrl+1-9, Ctrl+Tab, Cmd+Shift+[ ], Cmd+Alt+arrows, Cmd+[ ], F2, Cmd+Q/H/M/, , zoom, help | Herdr, before the page |
| Cmd+L | Herdr (`mod:browser`: address prompt), before the page |
| Cmd+C/V/X/A/Z, Cmd+F, arrows, typing, Tab, Esc, Cmd+arrows, Alt+arrows | the page |
| Any key a user binds in `global`, `layout:*` or `mod:browser` | Herdr, before the page |

## Phase 5: docs and release
- [x] defaults/AGENTS.md, src/SKILL.md, defaults/herdr.d.ts, `just api-update`
- [x] `terminals-pane` address bar (same layout as `sheet-pane`); `terminals-bar` already shows the page title (it prints `tab.name`, which holds it)
- [x] README "Browser panes (macOS)": Zig 0.16.0, `cargo build --release --features browser`, `HERDR_FEATURES=browser just install` (also read by `scripts/package`; default unchanged)
- [ ] Gap: `win98` pane title bar (`defaults/mods/win98/window.js`) shows only "Browser" for a browser pane (no address, back/forward or page title); its taskbar uses `tab.name`, so tab titles are fine
- [ ] CHANGELOG: not edited (written at release time and uploaded unchanged); draft below

## Remote files (feature `remote-files`, branch `feature/remote-files`, local only)
- [x] NFSv3 over a unix socket backed by SFTP, supervisor, reconnect, stale-mount cleanup, HRF2 handles, uid and MOUNT guards
- [x] Mount health probe (child `stat` with kill, direct server check, restart then remount then failed, anti-flap), `health` in `remote.status`
- [x] Overwrite rename via `posix-rename@openssh.com`, POSIX errnos, replaced id ended; symlink argument order for OpenSSH
- [x] `._` AppleDouble files refused (they littered the machine)
- [ ] Decide: `RENAME_SWAP`/`RENAME_EXCL`/`exchangedata` are `ENOTSUP` over NFSv3; apps fall back, nothing to do unless one misbehaves
- [ ] An fd held on a file that a rename replaced reads cached pages and loses writes (SFTP has no inode); document in the UI if it matters
- [ ] Run the health and save scripts against a second machine and a non-OpenSSH sftp server (the no-extension path is unit-tested only)
- [ ] Files pane: right click a remote file for "Open with" (native app picker) or a default open, using `remote.path` (asked for by the user; not started)
- [ ] UI, `open` integration, caching policy tuning, locking, extended attributes, hard links, remote change notifications
- [ ] Idea: Tailscale built into the app (reach machines without a system VPN or ssh config). We did it before for an iOS terminal: `~/Library/Mobile Documents/com~apple~CloudDocs/Documents (home)/Code/apple_tailscale_ssh_terminal` (Shellscale; see its CLAUDE.md and README). Not started; needs a design pass and Can's OK (AGENTS.md "ask Can").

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
- Pane headers differ per layout: `main` uses `sheet-pane`, `terminals` uses `terminals-pane`, the `pane` mod is for custom layouts. The address bar is in `sheet-pane`, `terminals-pane` and `pane`; `win98` has none.

## Changelog draft (for the maintainer's release notes, `### New`)
- **Web pages as panes (macOS, builds with the browser feature).** Open a page beside your terminals with the `browser.open` command; back, forward, reload and the address sit in the pane header. Cmd+L asks for an address, the page is restored after a restart, and a tab with no name takes the page's title.

## Upstreaming (not started; needs the maintainer's OK first, see AGENTS.md "ask Can")
- [ ] Squash the branch to lowercase, single-line conventional commits (e.g. `feat(browser): ...`)
- [ ] Remove the AI co-author and session trailer lines from every commit
- [ ] Drop `todo.md` from the commits
- [ ] Open a pull request to herdrdev/herdr-app `master`; CI must pass
- [ ] Wait for maintainer approval (squash merge; only the maintainer releases and writes the changelog)
