# Local rules (fork)

This checkout is a fork. This file is tracked on the fork only: upstream's
`.gitignore` lists it, so it was added with `git add -f` and never conflicts
with upstream's `AGENTS.md`. Never include it in anything offered upstream.

## Remotes and branches

- `origin`: `morganp/herdr-app`, the fork. Work lands on `main`.
- `upstream`: `herdrdev/herdr-app`, Can's repo. Its default branch is `master`.

Never push to `upstream`. Where `AGENTS.md` says "open a pull request to
`master`", that describes upstream's flow; fork work goes to `origin/main`.
Offering anything to upstream needs Can's OK first (see `AGENTS.md`, "ask Can").

## Checking for upstream changes

```sh
git fetch upstream --tags --prune
git rev-list --left-right --count main...upstream/master   # ahead  behind
git log --oneline main..upstream/master                    # what is new
git describe --tags --abbrev=0 upstream/master             # latest release
```

A second count of 0 means nothing to pull. Report the count, the new commits
and the latest tag; do not merge unless asked.

## Pulling upstream in

1. Start from a clean tree on `main` (commit or stash local changes first).
2. Read the incoming changes before merging: `git log main..upstream/master`
   and `git diff main...upstream/master --stat`. Check `CHANGELOG.md` and
   anything touching `api/`, `defaults/` and `src/keys/shipped/`.
3. Merge, do not rebase (history keeps one merge commit per sync):

   ```sh
   git merge --no-ff upstream/master \
     -m "chore: merge herdrdev/herdr-app master (vX.Y.Z)"
   ```

   Use the upstream tag being merged in the message, or leave the version
   out when upstream has no new tag.
4. Resolve conflicts keeping fork features (browser panes, remote-files,
   agent relay) working on top of upstream's version of shared code. Upstream
   is not rustfmt-formatted: do not run `cargo fmt` on whole files, it buries
   the real diff and causes conflicts on the next sync.
5. Verify: `just build`, a `--features browser` build, and `just test`.
   Compare any failing test against `upstream/master` before treating it as
   a fork regression.
6. If upstream changed the mod API, run `just api-update`.
7. Push to `origin main` only when asked.

## After a sync

The fork build is versioned `<upstream version>-browser.N`. After merging a
new upstream release, the next packaged build restarts at
`<new version>-browser.1`. Package and install with
`scripts/package-browser-macos <version>`, not `just install`.
