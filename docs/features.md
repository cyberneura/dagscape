# What Dagscape can do

Dagscape is a Git branch graph browser for macOS and Windows. It shows every branch and tag of a repository in one
graph that you can scroll through. This page shows what you can do with it. The screenshots use a clone of
[git/git](https://github.com/git/git).

![Scrolling the graph, searching for a commit and opening a file's diff](images/demo.gif)

- [See every branch and tag in one graph](#see-every-branch-and-tag-in-one-graph)
- [Read a commit: files, line counts and diffs](#read-a-commit-files-line-counts-and-diffs)
- [Compare two commits, branches or tags](#compare-two-commits-branches-or-tags)
- [See what changed inside a submodule](#see-what-changed-inside-a-submodule)
- [Look at images, video, audio and PDFs in a commit](#look-at-images-video-audio-and-pdfs-in-a-commit)
- [Jump to a branch or tag from the sidebar](#jump-to-a-branch-or-tag-from-the-sidebar)
- [Search by subject, author, hash or branch name](#search-by-subject-author-hash-or-branch-name)
- [Open a commit or a file on GitHub](#open-a-commit-or-a-file-on-github)
- [The graph follows your commits and checkouts](#the-graph-follows-your-commits-and-checkouts)
- [Move between recent repositories](#move-between-recent-repositories)
- [Open a repository from the terminal](#open-a-repository-from-the-terminal)

## See every branch and tag in one graph

![The graph of git/git: branches and tags in the sidebar, many lanes, and the master, origin/master and v2.98.0-rc2 labels on the selected commit](images/graph.png)

Local branches, remote branches, tags and HEAD are all in the graph from the start; you do not pick branches first.
Each line of development gets its own lane and colour, and the branch and tag names sit on the commits they point
to. Uncheck **Remotes** in the toolbar to hide the remote branches.

The repository in the screenshot has more than 86,000 commits and 1,000 tags, and it opens in under a second.
Repositories with more than 100,000 commits still scroll smoothly. Move with ↑ / ↓ (or j / k), PageUp / PageDown
and Home / End.

## Read a commit: files, line counts and diffs

![A commit that moves build scripts: the message, the changed files with +/- counts, renamed files shown as old → new, and the diff of the Makefile](images/commit-detail.png)

Select a commit to see its message, author and committer, and parents (click one to jump to it). Below that are the
changed files with the lines added and removed, and the diff of the file you choose. Renamed files are shown as
renames, with the old and new path.

## Compare two commits, branches or tags

Right-click a commit, or a branch or tag in the graph or the sidebar, and choose **Set as Compare Base**. The commit
gets a "Compare base" mark. Then right-click another one and choose **Compare with …**: the detail shows both commits,
the files that differ between them, and the diff of the file you choose. Images are shown from the same two commits.
**Swap** turns the comparison around; Esc or **End Comparison** goes back to the commit, and so does selecting
another commit.

This is the direct difference between the two (`git diff A B`), not the changes since they split. It works without
GitHub.

For a merge commit, **diff** next to each parent shows what the merge changed from that parent. Without it, the
detail shows the changes from the first parent, as for every commit.

## See what changed inside a submodule

![A submodule update showing the Before and After commits of the submodule, the 1 commit added and the diff inside the submodule](images/submodule.png)

When a commit moves a submodule to another commit, the detail shows more than two hashes: both commits of the
submodule (date, author, committer, branches, message), how many commits were added or left behind, the commits in
between, and the diff. **Open in New Window** opens the submodule's repository in its own Dagscape window. The
submodule must be checked out (`git submodule update --init`); otherwise only the hashes are shown.

## Look at images, video, audio and PDFs in a commit

![A changed PNG shown as Before and After, with its size (208 B → 207 B) and the dates it was added and modified](images/file-preview.png)

For a changed image the detail shows the old and the new version side by side. Video, audio and PDF files can be
played or read there too. Above the preview are the file size (old → new) and when the file was added (click the
hash to jump to that commit) and modified.

## Jump to a branch or tag from the sidebar

The sidebar lists branches, remotes and tags. Click one to jump to its commit in the graph.

## Search by subject, author, hash or branch name

![Searching for "sha1dc: update" shows 1/5 in the toolbar and selects the first matching commit](images/search.png)

Press ⌘F and type. Commits whose subject, author, hash (the start of it) or branch / tag name match are found, the
toolbar shows how many, and Enter / Shift+Enter move to the next and previous hit. Esc clears the search.

## Open a commit or a file on GitHub

![Right-clicking a changed file offers Open File on GitHub and Open Diff on GitHub](images/github-links.png)

When the repository's remote is on GitHub, right-click a commit, a branch or tag, a file, or a line of a diff to
open it on GitHub in your browser. The links are made from the remote URL on your machine; Dagscape does not call
GitHub.

## The graph follows your commits and checkouts

When `.git/HEAD`, `packed-refs` or anything under `refs/` changes (you commit, check out, fetch or rebase in a
terminal or another app), Dagscape reloads by itself. The commit, file and line you were reading stay where they were,
and so does your place in the search hits. Dagscape only reads the repository; it never fetches,
pulls or pushes.

## Move between recent repositories

**File → Open Recent** lists the last ten repositories and opens the one you choose in the same window. Folders with
the same name are shown with the path they are in. **Clear Menu** empties the list. **File → Close Repository** goes
back to the start screen with the same list. A repository that is no longer there is taken off the list when you
choose it.

## Open a repository from the terminal

On macOS, **Dagscape → Install Command Line Tools…** adds a `dagscape` command. You can also open a repository from
the menu (⌘O), by dropping a folder on the window, or from **File → Open Recent**.

```shell
dagscape              # the repository that contains the current folder
dagscape ~/src/repo   # another repository
```

Each call opens a new window.

## Update from the menu

**Dagscape → Check for Updates…** (on Windows, **Help → Check for Updates…**) looks for a newer release on GitHub.
If there is one, it asks before it downloads, installs it and restarts Dagscape with the same repository. Dagscape
does not check by itself, and it connects to GitHub only when you choose this item.
