# Herdr

Herdr is a desktop app for terminals and coding agents. Keep work in spaces, see which agents need you, and leave terminals running when you close the window.

> **This branch (`morganp/herdr-app`, `feature/webkit-pane`) is a fork with browser panes:** a pane can show a web page (macOS WebKit) beside your terminals, with an address bar, back/forward/reload, and pages that come back after a restart. See [Browser panes (macOS)](#browser-panes-macos).
>
> Install this variant with Homebrew (Apple silicon):
>
> ```sh
> brew uninstall --cask herdr-app            # if the official app is installed; your settings stay
> brew tap morganp/tools && brew trust morganp/tools   # once: Homebrew only loads casks from trusted taps
> brew install --cask morganp/tools/herdr-app-browser
> ```
>
> Or in a Brewfile: `tap "morganp/tools"` and `cask "herdr-app-browser"`. It installs `Herdr.app` in /Applications and the `herdr-app` command, uses the official herdr-core, and keeps your `~/.config/herdr-app`. It does not update itself (upstream's updater would replace it with the official app): `brew upgrade --cask herdr-app-browser` gets new fork builds. The app is signed ad hoc, not notarized; the cask clears the download quarantine so macOS opens it. To go back: `brew uninstall --cask herdr-app-browser && brew install --cask herdr-app`.
>
> Open a page: `herdr-app do browser.open '{"url":"example.com"}'`, then use the address bar (Cmd+L to type an address).

## Install

### Linux and macOS

```sh
curl -fsSL https://releases.herdr.dev/app/install.sh | sh
```

Linux needs a desktop session and a working Vulkan driver. macOS builds are available for Apple Silicon; Intel Mac users can [build from source](#build-from-source). Linux builds are x86-64 and ARM64.

The installer adds Herdr to your apps and puts the command in `~/.local/bin`.
Add that folder to your PATH if the installer asks.
On macOS the app lives in `~/Applications/Herdr.app`.
For drag-and-drop installation on Apple Silicon, download [Herdr.dmg](https://releases.herdr.dev/app/Herdr.dmg) and drag Herdr to Applications.

On macOS (Apple Silicon), you can also install with [Homebrew](https://brew.sh/):

```sh
brew install --cask herdr-app
```

### Windows

Run in PowerShell on x64 Windows with curl and tar installed (Windows 10 1803 or newer):

```powershell
irm https://releases.herdr.dev/app/install.ps1 | iex
```

Herdr appears in the Start menu. The installer adds `%LOCALAPPDATA%\Programs\herdr-app` to your user PATH. Open a new terminal to pick it up.

The shell and PowerShell installers download and run code. Read the [shell installer](distribution/install.sh) or [PowerShell installer](distribution/install.ps1) first if you prefer.
They also install [herdr-core](https://github.com/herdrdev/herdr-core) if it is missing.
The app can help install or update a core it cannot use.

On Windows, uninstall Herdr from **Settings → Apps → Installed apps**.
Your settings, mods, and herdr-core are kept (to remove herdr-core too, close your terminals and delete `%LOCALAPPDATA%\Programs\herdr-core`).

## Find your work

A **space** holds work on one machine, usually in one repo. Each space has **tabs**. Split a tab into **panes** to put terminals or mod panels beside each other.

An unnamed space follows its first terminal's folder. Name a space or tab when you want a label that stays.
New tabs start in the focused terminal's folder.

The agents sidebar brings agents from your spaces into one list, including workers started by another agent.
Agents that report status show as:

- **Working:** still busy.
- **Blocked:** waiting for you.
- **Done:** finished while you were looking elsewhere.
- **Idle:** not working, or a finished agent you have looked at.

Click an agent to see it. A worker without a pane opens in **peek**, over your tab. Keep it as a tab if you want it beside your other work.
Ctrl-click a live terminal address in terminal text to peek at it; use Cmd-click on macOS.
An address such as `t7` means a terminal on the same machine as the terminal showing it. `vps/t7` names one on another machine.

The window arranges terminals. The core runs them.
Closing the window leaves them running; closing a pane or tab ends its terminals.
After a reboot or core crash, kept panes come back in their last folders.
A program that tells the terminal how to resume it ([OSC 7577](https://www.superlogical.com/rex/docs/build/program-resume), pi does) starts again there; other panes get a fresh shell.

## Work on another machine

Add an SSH machine from Settings → Machines or the sidebar's Add machine action.
Pick a host from your SSH config or type how SSH reaches it.
Spaces on that machine run their terminals there, not on your computer.

Each machine keeps its spaces, tabs and splits in its core. Connected screens share that structure and the live terminals, but keep their own focus and zoom.
Remote work keeps running when your local window closes or your laptop sleeps, as long as the remote machine and core stay up.

## Make it yours

Open the command palette to find an action by name, or open Settings to change fonts, colors, sounds and other preferences.
Settings > Look also adjusts terminal line height, cell width and scroll speed. All default to 100%; layouts can override them with `terminal_line_height` (0.8–2), `terminal_cell_width` (0.8–2) and `terminal_scroll_speed` (0.1–5).
The built-in layouts include Herdr, Terminals and Herdr 98.
A **layout** arranges the window. **Mods** are small JavaScript programs that draw its panels, menus and dialogs.

Duplicate a shipped layout or mod before changing its structure or code. Your copies stay yours; Herdr updates the shipped ones on start.
Save a personal layout, mod or key file and the window reloads it.
A broken edit keeps the last good version and reports the error.

Ctrl+Shift+P shows every command and its key (Cmd+Shift+P on macOS). Change any key in `keys.json`; see [the keys section](defaults/AGENTS.md#keys-keysjson) of the mod guide for the format, including JSON objects for named, typed command arguments.

On macOS, Cmd+A selects the terminal's whole screen and scrollback, ready for Cmd+C.
In vim and other alternate-screen apps, it selects only that screen.
Linux and Windows keep Ctrl+A for the shell; bind `terminal.select_all` in `keys.json` if desired.

[Layouts and mods](docs/mods.md) · [Commands](docs/commands.md)

## Updates and privacy

Settings → Updates lets you choose Automatic, Notify only, or Off. Automatic checks hourly, downloads updates, and applies them on quit or restart. Notify only checks hourly and lets you choose when to download and restart. Off checks only when you click Check now. Your terminals keep running through an update.
Package managers can set `HERDR_APP_NO_UPDATE=1` to disable in-app updates.
On macOS, Finder and Dock launches don’t inherit shell environment variables. Set `"updates": "off"` in `settings.json` to turn off automatic updates for GUI installs, including Homebrew casks.
What's New opens after select updates and is available from the command palette.
Builds from source do not update themselves.

Usage telemetry is on by default in releases. Turn it off in Settings → Privacy.
Mods are trusted code, not sandboxed extensions. Read [security and privacy](docs/security.md) before installing someone else's mod.

## For agents

```sh
herdr-app --skill
```

This prints the agent guide for driving the window. The herdr-core skill points agents here.
Use herdr-core for running and coordinating programs; use the app to change what you see.

```sh
herdr-app ls
herdr-app status
herdr-app commands
```

The first two inspect the open window. The command list also works without one.
See the [command reference](docs/commands.md) for arguments.

## Build from source

For bugs, mod API requests and code contributions, see [Contributing](CONTRIBUTING.md).

Clone this repo with its submodules. Use Rust 1.95.0 and Zig 0.16.0, the versions used in [CI](.github/workflows/ci.yml).
Linux needs the development packages listed in that workflow.

```sh
git clone --recurse-submodules https://github.com/herdrdev/herdr-app.git
cd herdr-app
just build
just test
just install
```

Install [just](https://github.com/casey/just) to use these recipes.
The platform installer builds a release and adds the app to your desktop.
On Linux it links to this checkout, so keep the checkout in place.
Quit and reopen Herdr to use the new build.

### Browser panes (macOS)

A pane can show a web page, beside your terminals, in builds with the `browser` Cargo feature. It is off by default and only works on macOS (it uses WebKit), so releases do not include it.
The build needs Zig 0.16.0 as for any build from source. Download it from [ziglang.org/download](https://ziglang.org/download/); the build uses `zig` from your PATH, or the program named by the `ZIG` variable (a newer Zig, such as Homebrew's, does not work). Then:

```sh
export ZIG=/path/to/zig-0.16.0/zig      # skip if `zig version` already prints 0.16.0
cargo build --release --features browser
HERDR_FEATURES=browser just install     # the same build, installed as Herdr.app
```

`scripts/package-browser-macos [version]` makes the zip the Homebrew cask installs (`dist/Herdr-browser-<version>-arm64.zip`). Unlike `scripts/package` it leaves out `HERDR_APP_RELEASE`, so the build neither self-updates to the official app nor sends telemetry upstream.

`HERDR_FEATURES` is passed to `cargo build --features` by the macOS installer and `scripts/package`; leave it unset for the usual build.
Open a page with `herdr-app do browser.open --url example.com`, or see the browser commands in the [command reference](docs/commands.md) and the mod guide.

### Remote files (macOS)

Files on a saved machine (`hc machine ls`) can be reached by native Mac apps as ordinary paths, with no visible mount and no whole-file copies: only the bytes an app touches cross the network, so a multi-GB file opens and saves in place. It is built with the `remote-files` Cargo feature, off by default and macOS only, so releases do not include it. It needs nothing on the machine except OpenSSH's `sftp-server` (any normal ssh server has it) and key login without prompts.

Build and install it the same way as browser panes (Zig 0.16.0, see above):

```sh
HERDR_FEATURES=remote-files just install            # or HERDR_FEATURES=browser,remote-files
```

Use it from the command line or a mod:

```sh
herdr-app do remote.mount --machine pve              # mounts privately, returns the root path
herdr-app do remote.path --machine pve --path /home/me/report.pdf   # the local path of that file: hand it to any app (`open`, an editor)
herdr-app do remote.status                           # state, health, bytes moved
herdr-app do remote.unmount --machine pve
```

The mount is hidden (not in Finder or /Volumes) under `<app home>/remote/<machine>/`, is made on first use, and goes away on `remote.unmount`, when the machine is removed and when Herdr quits. A mount that takes a few seconds answers "still connecting"; call again. Editors can save normally (write a temp file and rename over the original works). A mount that hangs is detected and recovered by itself; `remote.status` shows `health`.

Limits: extended attributes (tags, quarantine) are not kept on remote files, an absolute symlink resolves on the Mac, not on the machine, and a file replaced while another app has it open gives that app stale data. Design, security model and measurements are in [docs/remote-files.md](docs/remote-files.md); the commands are in the [command reference](docs/commands.md).

### Files panel and sidebar changes

This fork changes two shipped mods, so a fresh install has them with no setup:

- **Files panel**: right-click a file for Open, Open With (a searchable list of installed apps), Reveal in Finder and Copy path. A remote file opens through the `remote-files` mount, so saving in the native app writes straight back to the machine and only the bytes the app touches cross the network. A build without `remote-files` falls back to a copy in `~/Library/Caches/herdr-open/<machine>/` made with `hc exec cat`, which is not sent back. Arrow keys, Home and End move the selection; Right and Left expand and collapse; Enter or Space previews a file; the selection is kept when you come back from a preview. Single click selects or expands, double click or Cmd-Down enters a folder or opens a file in its native app, Cmd-Up goes to the parent.
- **New tab menu**: a Browser entry asks for a web address and opens it as a new tab (macOS builds with browser panes).
- **Opening files**: a single click on a file previews it as text after a short delay; a double click opens it natively. Binary formats (PDF, images, Office files, archives and so on) skip the text preview and open in their native app. Cmd-click a file path in a terminal on another machine to open it on this computer the same way (the link handler is `defaults/mods/files/link.js`, enabled by `link_handlers` in the shipped `main` layout; paths on the local machine keep Herdr's usual opener).
- **Sidebar**: the list heading reads "Machines" and the big + opens Add machine (each machine keeps its own + for a new space).

The code is in `defaults/mods/files`, `defaults/mods/files-menu` and `defaults/mods/sheet-side`. An existing install gets them on update unless you edited those mods; Herdr then moves your edited copy aside (`<name>-edited`) and restores the shipped one.

Documentation checks also need [Bun](https://bun.sh): `just docs-check` checks generated pages and CLI examples; `just docs-generate` refreshes the reference pages.

To compare drawing changes on Windows, Linux or macOS, run the same fixed workloads against each build:

```sh
python scripts/bench.py --bin <app executable> --set spinners --seconds 20
```

The runner requires `hc` on PATH and uses the Python executable running the script. It prints a unique artifact folder with the run settings, counters and results, then stops its private app, terminals and core. Every set uses Python fixture programs; the default set’s TUI workload replaces historical `btop` measurements. `--only spinners` measures just the quiet native spinner scenario. `--set titles` runs eight agents whose titles spin after a prefix (`π ⠹ task`) on the main layout. Keep the window visible and the display awake, and compare the same window activity and display settings; inactive windows may draw at a lower rate. Windows records visibility, foreground activity and display Hz at each measurement boundary; other platforms mark these observations unavailable. Visibility does not establish occlusion. Draws are window render calls. Render-to-paint elapsed time stops before scene finalization, backend drawing, uploads and presentation; it is separate from OS process CPU time. Neither measures physical presentation or the FPS HUD’s derived MAX FPS.

`python scripts/bench_compare.py ghostty --root <artifact folder>` reuses a run’s fake agent for the macOS comparison. Benchmark checks: `python -m unittest discover -s scripts -p test_bench.py`.
