# Dagscape

A branch graph browser for Git. Shows the whole repository, every branch and tag at once,
as a lane graph you can scroll through, in the spirit of GitX. Built with Tauri 2, Svelte 5 and
libgit2, so it runs natively on Apple Silicon (and Windows).

Website: https://www.cyberneura.com/app/dagscape

![Moving between branches and tags in git/git and opening the diff of a file](docs/images/demo.gif)

## What it can do

**[See every feature with screenshots →](docs/features.md)**

- **Every branch and tag in one graph.** Local and remote branches, tags and HEAD, from the start. git/git (86,000+
  commits) opens in under a second.
- **Read a commit**: message, parents, changed files with +/- counts, renames, and the diff of each file.
- **Compare any two commits**, branches or tags: the files that differ and the diff of each.
- **See inside a submodule update**: both commits, the commits in between and the diff, and open the submodule in
  its own window.
- **Preview images, video, audio and PDFs** in a commit, old and new side by side.
- **Search** by subject, author, hash or branch name, and jump from the sidebar.
- **Open a commit, branch or file on GitHub** from the right-click menu.
- **Follows your work**: reloads when you commit or check out. It only reads the repository.

## Features

- Every ref (local branches, remote branches, tags, HEAD) is in the graph by default. Remote
  branches can be hidden with one switch.
- Lanes are laid out in Rust and only the visible rows are drawn on a Canvas, so repositories
  with 100k+ commits scroll smoothly.
- Commit details: message, author / committer, parents (click to jump), changed files with
  +/- counts, unified diff per file. Renames are detected.
- Compare two commits: right-click one (or a branch or tag) and choose **Set as Compare Base**, then
  right-click another and choose **Compare with …**. The difference is the direct one, `git diff A B`.
  For a merge commit, **diff** next to a parent shows what changed from that parent.
- A submodule update shows what moved inside the submodule, not just two hashes: both commits
  (date, author, committer, branches, tags, message), the commits in between and the diff. The
  submodule opens in a new window with one click.
- Sidebar with branches, remotes and tags; click to jump to that commit.
- Search by subject, author, hash prefix or ref name, with Enter / Shift+Enter to step through hits.
- Reloads automatically when `.git/HEAD`, `packed-refs` or anything under `refs/` changes.
- Open a repository from the menu (⌘O), by dropping a folder onto the window, from
  **File → Open Recent**, or from the command line: `dagscape /path/to/repo`.
  **File → Close Repository** goes back to the start screen, which lists the recent ones too.
- **Dagscape → Check for Updates…** (**Help → Check for Updates…** on Windows) downloads and
  installs a new version and restarts. Dagscape never checks by itself.

## Command line (macOS)

Choose **Dagscape → Install Command Line Tools…** to put a `dagscape` command in
`/usr/local/bin` (a symlink to the app; it asks for an administrator password when the
directory is not writable). Install it again after moving the app.

```bash
dagscape              # open the repository that contains the current directory
dagscape ~/src/repo   # open another repository
dagscape --license    # print the licenses of Dagscape and the libraries it bundles
```

Each call opens a new window, because a Dagscape process shows one repository.

## Keyboard

| Key | Action |
|---|---|
| ⌘O | Open repository |
| ⌘R | Reload |
| ⌘F | Search |
| ↑ / ↓, j / k | Select previous / next commit |
| PageUp / PageDown, Home / End | Move through the list |
| Enter / Shift+Enter (in search) | Next / previous hit |
| Esc (in search) | Clear search |
| Esc (when comparing) | End the comparison |

## Install

```bash
brew install --cask cyberneura/tap/dagscape
```

Or download the dmg from [Releases](https://github.com/cyberneura/dagscape/releases).

## Development

```bash
pnpm install
pnpm tauri dev          # run the app with hot reload
pnpm check              # svelte-check
cd src-tauri && cargo test
pnpm tauri build        # release bundle
pnpm notices            # regenerate THIRD-PARTY-NOTICES.txt
pnpm local-deploy       # macOS: build, sign, notarize and install in /Applications
```

## Release

`pnpm release [patch|minor|major]` bumps the version in `src-tauri/tauri.conf.json` and
`package.json`, commits and pushes to `main`. The GitHub Actions workflow builds a signed and
notarized universal dmg for macOS and an NSIS installer for Windows, plus the signed update files
and `latest.json` that Check for Updates reads, and publishes the Release. The update signing key
must be in the `TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` secrets.

## License

MIT. See [LICENSE](LICENSE).

## Third-party licenses

[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) lists the libraries bundled into the app
(JavaScript packages, Rust crates and the native libraries they ship, such as libgit2) with their
license texts. In the app, open it from **Dagscape → Third-Party Licenses** on macOS or
**Help → Third-Party Licenses** on Windows, or run `dagscape --license`.

Regenerate it with `pnpm notices` after adding or upgrading a dependency. It needs
[cargo-about](https://github.com/EmbarkStudios/cargo-about) at the version pinned in
`scripts/generate-third-party-notices.sh`.
