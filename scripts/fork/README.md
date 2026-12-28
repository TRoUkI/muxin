# This fork's own releases

Only this folder makes the fork update from itself: Muxin's own code isn't changed for it. The fork's fixes are merged in
beside it.

**Turn off Settings › General › Updates in the app.** It only knows the official releases, and its Download button gets
the official app, which would replace the fork. `muxin-update --check` says whether the fork has a newer version, and
`muxin-release` whether upstream has.

**Every computer that shares machines must run the same release.** Muxin replaces any agent that isn't byte for byte its
own, even a newer one. That's why the agents are built once and shipped in both apps.

| Script | Where | What it does |
|---|---|---|
| `muxin-release` | an Apple silicon Mac | builds the Mac app and the agents, has a Linux computer build the Linux app, publishes after a yes |
| `mac-build` | an Apple silicon Mac | the first time: installs the tools, makes the certificate, runs `muxin-release`; never publishes |
| `mac-install` | that Mac | swaps Homebrew's Muxin for what was built, without GitHub |
| `muxin-update` | every computer | installs the newest release; `--back`, `--check`, `--official` |
| `test.sh` | Linux | tests them all, in seconds |

## A new upstream release
On `fork`: `git fetch upstream tag v0.21.0 --no-tags`, `git merge v0.21.0`, then `muxin-release 0.21.0-fork.1`.
If `Cargo.toml` and `Cargo.lock` conflict on Muxin's version, take upstream's: `muxin-release` sets the fork's.

- Don't use `scripts/release.sh` here: with `--push` it can move `main` to this branch.
- Don't push upstream's `v*` tags to the fork: they are what starts upstream's release workflow.

## Installing the first time
Download `muxin-update` from the release into `~/.local/bin`, `chmod +x` it and run it. Take Homebrew's copy out first:
`brew uninstall --cask muxin`, never with `--zap` (that deletes `~/.muxen`, with the saved sessions).

A Mac may ask whether the terminal may change apps (Privacy & Security › App Management). If it's refused, the update stops
and the old app stays.
