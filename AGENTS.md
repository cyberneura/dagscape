# Dagscape - AI Agent Development Guide

## Project Overview

Dagscape is a desktop branch graph browser for Git (a GitX successor). It shows every ref of a
repository as a lane graph. Tauri 2 + SvelteKit (Svelte 5 runes) + Tailwind 4 on the front,
Rust with `git2` (libgit2, vendored) on the back.

The name deliberately does not contain "git": the Git trademark policy forbids "Git◯◯" style
names and even "git" as a syllable in a new word. Use "a branch graph browser for Git" as the
tagline.

## Architecture

```
dagscape/
├── src/
│   ├── routes/+page.svelte        # App shell: toolbar, sidebar, list, detail; keyboard; store
│   ├── routes/licenses/           # Third-Party Licenses window (prerendered for WebviewUrl::App)
│   └── lib/
│       ├── api.ts                 # Typed invoke() wrappers and the IPC types
│       ├── rowCache.ts            # Chunked (256 rows) cache of commit rows fetched over IPC
│       ├── graph.ts               # Canvas drawing of lanes (ROW_H, LANE_W, palette)
│       ├── github.ts              # GitHub URLs for refs / commits / files / diffs; native context menu
│       ├── compare.ts             # Context menu items to mark a compare base and compare with it
│       ├── CommitList.svelte      # Virtual scroller + Canvas overlay for the graph
│       ├── CommitDetail.svelte    # Commit header, file list, unified diff
│       ├── FilePreview.svelte     # Above the diff: size, added / modified dates, media preview
│       ├── filePreview.ts         # Extension → preview kind / MIME type, byte formatting
│       ├── SubmoduleDetail.svelte # Below a submodule's pointer diff: both commits, the commits between, the diff
│       ├── diffStyle.ts           # Tailwind classes shared by the diffs (status letter, line kind, ref chip)
│       └── RefSidebar.svelte      # Branches / remotes / tags
└── src-tauri/src/
    ├── lib.rs                     # Tauri commands, app state (one open repository), menu
    ├── cli.rs                     # `dagscape` command (symlink in /usr/local/bin), --license
    ├── notices_tests.rs           # THIRD-PARTY-NOTICES.txt is in step with the lockfiles
    ├── repo.rs                    # git2: refs, revwalk, rows, commit detail, file diff, search
    ├── github.rs                  # Remote URL (https / ssh / scp-like) → GitHub web URL
    ├── graph.rs                   # Lane layout (pure, unit-tested, no git dependency)
    ├── recent.rs                  # File > Open Recent / Close Repository
    ├── quit.rs                    # macOS: ⌘Q asks before quitting (NSEvent monitor), Quit item
    ├── update.rs                  # Check for Updates… (tauri-plugin-updater, all in Rust)
    └── watcher.rs                 # notify watcher on .git → "repo-changed" event
```

## How the graph works

1. `repo::load_graph` pushes every ref tip into a libgit2 revwalk sorted
   `TOPOLOGICAL | TIME` (git's `--date-order`), so children always come before parents.
2. Each commit is fed to `graph::LayoutBuilder::push(id, parents)`. The builder keeps a vector
   of active lanes, each waiting for a specific commit. A commit lands in the leftmost lane that
   waits for it (or a new lane); other lanes waiting for it are merged into that lane by
   redirecting the previous row's segments. The first parent continues the lane; further parents
   get an edge to the lane that already waits for them or a newly allocated lane. Freed lanes are
   reused from the left to keep the graph narrow.
3. Each `Row` carries `lane`, `color` and `segments` (lines between this row and the next). The
   frontend fetches rows in chunks and draws only the visible range (± 1 row) on a Canvas that
   overlays the virtual list. Row text is ordinary DOM, positioned absolutely.

All rows live in the Rust side (`AppState.session.graph`); the webview keeps at most 48 chunks
(12k rows) in an LRU cache (`rowCache.ts`), so browsing the whole history does not accumulate it.

## Reloading

A reload (watcher or ⌘R) replaces the graph but not what is being read. `runReload` in `+page.svelte`
looks up the selected commit and the current search hit by id in the new graph, then swaps everything
in one step; `selectedOid` does not change, so `CommitDetail` keeps its file, scroll position and
preview, and `refresh()` only asks again for what had failed (and for the submodule, whose refs move).
Rust swaps its rows first, so in between an index means something else on each side: `RowCache.pause()`
holds back fetches, `selectOid` / `runSearch` wait for `reloadSettled()`, and reloads run one at a
time. Opening a repository (`applySummary`) resets everything, the search included.

Two opens can overlap (Open Recent is one click away), and Rust keeps the last one that succeeded:
`syncSession()` brings the screen and the session back together when a result was dropped.

## Comparing two commits

`+page.svelte` holds `compareBase` (the marked commit) and `comparing` (the detail shows base →
selected commit). `selectIndex` sets both together with `selectedOid`, so the detail fetches once and
any other selection ends the comparison. A reload keeps it by id like the selection, and ends it when
the base is gone. What is defined against the first parent (`FilePreview`'s sizes and dates,
`SubmoduleDetail`) is hidden while comparing.

## Tauri commands (`src-tauri/src/lib.rs`)

- `open_repo(path, include_remotes)` → `RepoSummary` (also starts the `.git` watcher; `remotes`
  carries each remote's GitHub web URL, and every ref its `tracking` remote branch)
- `reload_repo(include_remotes?)` → `RepoSummary`
- `close_repo()` → drops the session and with it the watcher, and calls off an open still loading
- `update_file_menu(recent, repo_open)` → rebuilds File > Open Recent and enables Close Repository.
  The frontend owns the list (`recent` in `settings.json`) and calls this from one `$effect`
- `get_rows(start, end)` → `Row[]`
- `get_commit(oid, base?)` → `CommitDetail` (diff against the first parent, renames detected). With
  `base`, here and in `get_file_diff` / `get_blob`, the other side is that commit instead: the direct
  diff of the two trees (`repo::base_tree`), not from the merge base
- `get_file_diff(oid, path, old_path?, base?)` → `FileDiff` (capped at 50k lines)
- `get_file_info(oid, path, old_path?)` → `FileInfo` (blob sizes on both sides, the commit that
  first added the path, this commit). The history walk opens its own `Repository` on a blocking
  thread so it does not hold the session lock; it follows only commits that have the path and
  gives up (`added: null`) after 100k commits
- `get_blob(oid, path, old_path?, base?, side)` → raw bytes as an `ArrayBuffer` (`tauri::ipc::Response`),
  `side` = `new` (this commit) or `old` (`base`, else the first parent), capped at 64 MiB. The front wraps them in a
  Blob URL with the MIME type from `filePreview.ts` and shows images (before / after), video,
  audio and PDF; SVG goes through `<img>` so its scripts do not run
- `get_submodule_change(oid, path, old_path?)` → `SubmoduleChange` for a file whose `FileChange.submodule`
  is true (a gitlink): the old / new commit inside the submodule (author, committer, message, refs
  pointing at it, branches containing it), the commits gained (≤ 200), ahead / behind, and the tree
  diff per file (≤ 20k lines / 4 MiB / 2k files in total). Runs on a blocking thread with its own
  `Repository` and a ticket like `get_file_info`, so a newer request stops an older one. The submodule
  is opened from the work tree (only if the path resolves inside it), else from
  `<git dir>/modules/<name>` with the name taken from that commit's `.gitmodules` (the name differs
  from the path after `git mv`). Without a repository (`repo_path: null`) or without the commit
  (`old` / `new: null`) only the hashes come back; an added or removed submodule gets the one commit
  and no diff (that would be the whole tree)
- `open_submodule_window(oid, path, old_path?)` → starts another Dagscape process on that submodule
  (`cli::launch_app`, the same way the `dagscape` command does; one process holds one repository).
  It takes the commit and path, not a filesystem path: the location is resolved again from the open
  repository, and only the main window may call it. A submodule that only exists in the module cache
  is opened by its git dir (after `deinit`, libgit2 would guess the superproject as its work tree)
- `search_commits(query)` → row indices
- `row_index_of(oid)` → index or null
- `initial_path()` → the CLI argument, once
- `third_party_notices()` → Dagscape's LICENSE followed by THIRD-PARTY-NOTICES.txt (embedded)

Events emitted to the webview: `repo-changed` (watcher), `menu` (payload: `open-repo`,
`reload-repo`, `find`, `close-repo`, `clear-recent`, `open-recent:<path>`).

## Conventions

- Svelte 5 runes only (`$state`, `$derived`, `$effect`, `$props`). Write nullable state as
  `let x = $state<T | null>(null)`; the annotated form `let x: T | null = $state(null)` makes
  TypeScript narrow `x` to `null` forever.
- Keyboard navigation is handled once, on `window`, in `+page.svelte`.
- The four pane separators (sidebar | list, list / detail, commit header / files, file list | diff) resize through
  `lib/resize.ts`: `dragResize` (pointer capture on the handle, ends on up / cancel / lost capture)
  and `keyResize` (focusable `role="separator"`, arrow keys / Home / End, 16 px steps). The sizes are
  persisted in the settings store as `sidebarWidth` / `detailHeight` / `headerHeight` / `fileListWidth` (px) when a
  drag or key step ends, and clamped to the same bounds on restore and when the window (or, for the
  file list, its pane) shrinks. The file list's width and the commit header's height are `$bindable`
  props of `CommitDetail`, so the shell owns the store and the component owns the drag.
  `headerHeight` is `null` until the separator is first moved (and again after a double-click on it):
  the header then fits its content with the message capped at `max-h-40`, as before it was resizable.
- The commit header shows `Committed at` (the **committer** date) and `Parents` on the left, `Author`
  and `Committer` on the right — two label / value pairs per row from 36rem of pane width (a
  container query; one pair per row below that). Author and committer dates are separate fields in
  Git and differ after a rebase, cherry-pick or amend, so when they differ the author date stays
  visible as `· authored <date>` next to the author instead of being dropped. The second pair's
  label has `pl-8` so it does not read as the end of the first pair's value.
- File paths in the detail's file list truncate at the *start* (`.truncate-start` in `app.css`:
  outer box `direction: rtl`, inner span isolated back to `ltr`), because the tail is what tells
  files apart.
- Comments explain non-obvious *why* only (hidden constraints, workarounds, surprising behaviour).
- `git2` 0.21: `Reference::name()`, `Commit::summary()` / `Remote::name()` (`Result<Option<&str>>`),
  `Remote::url()`, `Buf::as_str()` and `Signature::name()` / `email()` all return `Result`, not
  `Option`; `StringArray::iter()` yields `Result<Option<&str>>`. `repo.remotes()` is alphabetical.

## Development Commands

```bash
pnpm install
pnpm tauri dev                     # app with HMR
pnpm check                         # svelte-check
pnpm build                         # frontend only (needed before cargo test: tauri-build wants ../build)
cd src-tauri && cargo test         # Rust unit tests (graph layout, repo access, watcher filter)
pnpm tauri build                   # release bundle
pnpm tauri build --debug --bundles app   # quick .app for manual testing
pnpm notices                       # regenerate THIRD-PARTY-NOTICES.txt (`--check` in CI)
pnpm local-deploy                  # build, sign, notarize, staple, install in /Applications (macOS)
pnpm release [patch|minor|major]   # bump version, push, watch the release workflow
```

## Command line

Install Command Line Tools… (macOS app menu) symlinks `/usr/local/bin/dagscape` to the app's
executable. Started through a symlink, `run()` acts as a client instead of the GUI: it resolves
the path against the caller's directory and starts the app with `open -n` (one process per
repository; the bare executable would tie the GUI to the terminal). `dagscape --license` prints
the licenses in either mode.

Launch with a repository from the shell: `src-tauri/target/debug/bundle/macos/Dagscape.app/Contents/MacOS/dagscape /path/to/repo`.

## Quit

On macOS, ⌘Q does not quit at once. `quit.rs` installs an `NSEvent` local monitor in `setup` (main
thread); AppKit runs it inside `sendEvent:` before key equivalents reach the menu, and it consumes
⌘Q. The first press shows a "Quit Dagscape?" sheet on the main window (Quit / Cancel); a second ⌘Q
while it is open quits; key repeats are ignored so holding ⌘Q does not answer it. When the main window
already has a sheet (the folder picker, an update prompt), ⌘Q is consumed without asking, because the
question would queue unseen behind it. ⌘Q is recognised by the character ⌘ produces, like the menu
("Dvorak - QWERTY ⌘" differs from the unmodified character), or by the Q key position when that
character is not ASCII (non-Latin layouts).

The app menu's default Quit (`terminate:`, which cannot tell a key from a click) is replaced by a
`MenuItem` without a shortcut that calls `app.exit(0)`. Leaving the shortcut off is deliberate: a ⌘Q
the monitor never sees (a menu being tracked, a monitor that failed to install) then does nothing
instead of quitting unasked. The Dock's Quit, logging out and shutting down go through `terminate:`
and are not asked. Windows and Linux keep their default behaviour.

## Updates

Check for Updates… (macOS app menu, after About and Third-Party Licenses; Help on Windows, in the
same order) is the only check: there is no
automatic one. `update.rs` does it all in Rust, so the webview has no updater permission: it reads
`plugins.updater.endpoints` in `tauri.conf.json` (`releases/latest/download/latest.json`), asks
"Install and Restart / Later" (on macOS only when running from `Dagscape.app`: outside a bundle, as under
`pnpm tauri dev`, the plugin would replace the executable's folder, so it shows an error instead), downloads with the progress in the menu item's own label (disabled
while it runs), verifies against `plugins.updater.pubkey` (with `requireSignedVersion`, so a signature whose trusted comment lacks `version:` or names another version is refused), then on macOS starts the new version on
the open repository with `cli::launch_app` and exits (`AppHandle::restart()` would reuse the original
arguments, so `dagscape A` followed by opening B came back on A; with nothing open it still restarts).
On Windows the plugin runs the NSIS installer, which restarts the app with the original arguments. Before it starts the installer, only `settings.json` is saved: the plugin's default hook (`cleanup_before_exit`) would tear the windows and plugins down first, leaving a broken app if the installer then fails to start
(the plugin does not let them be replaced), and exits the process. The dialogs get the main window as parent: without one, rfd shows a
`CFUserNotification` system alert that is not tied to the window (and can open on another display).

Only release builds make the signed update files: `src-tauri/tauri.release.conf.json` (passed with
`--config` in CI) turns on `bundle.createUpdaterArtifacts`. It stays out of `tauri.conf.json`
because the bundler then requires `TAURI_SIGNING_PRIVATE_KEY`, and local builds would fail. On macOS
the update file is `Dagscape.app.tar.gz`, made only when the `app` bundle is in `--bundles`
(`--bundles dmg` alone makes none). A `pubkey` that is not a key at all fails the build, but a valid
key that does not match `TAURI_SIGNING_PRIVATE_KEY` is only a warning: the publish job's check (below)
is what stops such a release. The check times out after 30 s and the download after 15 min (the plugin
has no timeout of its own, and a stalled connection would leave the menu item disabled).

To try it locally, generate a throwaway key (`pnpm tauri signer generate --ci -p <pw> -w <file>`),
build the new version with `TAURI_SIGNING_PRIVATE_KEY=<file>` and a `--config` file that sets that
key's `pubkey`, and the old one with a lower `version`, an `http://127.0.0.1:<port>/latest.json`
endpoint and `dangerousInsecureTransportProtocol: true`. Serve `latest.json` from
`scripts/make-latest-json.sh` and the `.app.tar.gz`.

## Local install

`pnpm local-deploy` (also "Build and install locally" in `.j-menu.yaml`) builds the .app signed with
`Developer ID Application: Cyberneura K.K.`, notarizes and staples it once with the Keychain profile
`cyberneura-notary` (`NOTARY_PROFILE` overrides it; Tauri's own notarization is switched off by
unsetting `APPLE_*`), and swaps it into `/Applications` with `mv` from a staging folder on the same
volume, restoring the previous app if that fails. It checks the notary credentials before building.
Running Dagscape processes are not stopped. macOS only.

## Release

Same scheme as `ytyng/arcvault`: `.github/workflows/release.yml` runs on every push to `main`,
reads the version from `src-tauri/tauri.conf.json`, and releases only if `v<version>` is not a
published Release yet (test → build matrix macOS universal dmg / Windows NSIS → publish). macOS
builds need the `APPLE_*` repository secrets (Developer ID certificate + notarization); both
platforms need `TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (the updater key,
kept in 1Password: losing it means installed apps can no longer be updated). tauri-action's own
`latest.json` is off (`includeUpdaterJson: false`): both matrix legs read, extend and re-upload it
without a lock, so one platform can vanish. The publish job instead downloads the draft's update files
and `.sig`s, and `scripts/make-latest-json.sh` verifies every signature against `plugins.updater.pubkey`
(key id, Ed25519 over the file, trusted comment, and a `version:` in it equal to the release) before writing it; then it is attached and the Release
published. Publishing marks the Release Latest only when no newer version is Latest already, since
Check for Updates follows `releases/latest`. Because tauri-action picks a Release by tag without
looking at `draft`, the build job refuses to upload when `v<version>` is already published (a re-run
of an old failed job would otherwise overwrite a published dmg and update files). The
Homebrew cask lives in `cyberneura/homebrew-tap` and updates itself from the latest Release.

## Third-party licenses

`scripts/generate-third-party-notices.sh` (`pnpm notices`) writes THIRD-PARTY-NOTICES.txt from
what actually ships: the client bundle's modules (vite.config.js `listBundledModules`, enabled by
the script), cargo-about for the release targets (`src-tauri/about.toml`), and native libraries
shipped by `-sys` crates (vendored libgit2; zlib and the WebView2 loader on Windows). Texts that a
package does not ship live in `vendor-licenses/<name>@<version>/`, copied from that version's
upstream. **Re-run it and commit the result whenever a dependency is added or upgraded, or the
frontend starts importing a package it did not bundle before** (e.g. a plugin used only from Rust); the
tests in `notices_tests.rs` and the CI `--check` fail otherwise. A new `-sys` crate, an unknown
virtual module, or a version bump of a vendored package stops the script until it is checked.
cargo-about resolves all targets together and can list a crate that no single target ships
(`zip` is Windows-only for the updater, its `nix` dependency Unix-only); the script drops crates
that the per-target `cargo metadata` walk does not reach.

## macOS app icon

Run `bash scripts/generate-macos-icons.sh` with Xcode on macOS. Fixed artwork,
layout measurements, size-specific sources and the verification command are in
`resources/app-icons/README.md`. Small @1x backgrounds reach the canvas edges;
the glyph fits inside the central 80%. Larger backgrounds have 10% outer margins.
Do not replace the generated ICNS with `tauri icon` / `iconutil`: preserve the
ARGB small entries and the matching Assets.car / CFBundleIconName registration.
Native rendering is verified by `.github/workflows/macos-icons.yml`.

## Testing

- `src-tauri/src/graph.rs` tests cover the lane algorithm with small synthetic DAGs.
- `src-tauri/src/cli.rs` tests cover argument parsing and the quoting of the install script.
- `src-tauri/src/repo.rs` tests build a real repository with the `git` CLI in a temp directory
  (needs `git` on PATH).
- The UI has no automated tests; verify by launching the app against a real repository.
