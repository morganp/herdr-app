# Personal mods and layout

Clones of shipped mods with the changes below. They are plain Herdr app mods, so they work on any build (stock or this fork) and are never overwritten by an update. Herdr does not update clones either, so re-check them after a Herdr update that changes `files` or `sheet-side`.

| Path | What it is |
|---|---|
| `mods/files-plus/` | Clone of `files`: keyboard browsing, kept selection, Finder-style enter. |
| `mods/files-menu/` | Right-click popup used by `files-plus`: Open, Open With, Reveal, Copy path. |
| `mods/sheet-side-plus/` | Clone of `sheet-side`: the sidebar heading reads "Machines" and the big + adds a machine. |
| `layouts/main-plus.json` | Clone of the `main` layout that uses `files-plus` and `sheet-side-plus`. |

## Install

Copy (or symlink) into the app home, `~/.config/herdr-app` (or `$HERDR_APP_HOME`):

```sh
cp -R contrib/mods/*  ~/.config/herdr-app/mods/
cp contrib/layouts/main-plus.json ~/.config/herdr-app/layouts/
```

Herdr loads them within a second. Then pick `main-plus` in the layout picker (the palette's layout command). The `gpui-kit.d.ts` and `jsconfig.json` files are editor aids Herdr writes itself, so they are not included.

## Changes

**Files panel (`files-plus`)**
- Single click selects a row and expands or collapses a folder. Double click enters a folder (it becomes the top folder shown) or opens a file in its native app. Cmd-Down does the same, Cmd-Up or the up button goes to the parent.
- Arrow keys, Home and End move the selection; Right expands or previews, Left collapses or goes to the parent, Enter and Space preview a file, Esc and Backspace leave a preview.
- The selected row stays highlighted and scrolled into view after coming back from a preview or a folder.
- Once you enter or leave a folder, the panel stops following the terminal's folder for that machine and space.

**Right-click menu (`files-menu`)**
- Open, Open With (a searchable list of installed apps; Up and Down move, Enter opens), Reveal in Finder (local only), Copy path.
- On a remote file, the file is first copied to `~/Library/Caches/herdr-open/<machine>/` with `hc exec --on <machine> cat` (safe for binary files), then opened. The popup stays open until that finishes, because closing it cancels the pending work. Edits are not sent back. For editing in place, build with the `remote-files` feature (see the main README) and use `remote.path` instead.

**Sidebar (`sheet-side-plus`)**
- "Spaces" becomes "Machines", since the list is grouped by machine. The big + opens the Add machine dialog; each machine's own + still makes a space there.
