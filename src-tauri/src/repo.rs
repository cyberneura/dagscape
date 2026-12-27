//! Reads a repository with git2 (libgit2) and builds the graph, commit details and diffs.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use git2::{Commit, Delta, DiffFindOptions, DiffOptions, Direction, Oid, Remote, Repository, Sort};
use serde::Serialize;

use crate::github;
use crate::graph::{LayoutBuilder, Segment};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    /// Marks a detached HEAD
    Head,
    Branch,
    Remote,
    Tag,
}

/// The branch on the remote: the ref itself for a remote ref, the upstream for a local branch.
/// A remote name may contain "/", so "origin/feature" is stored already split
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tracking {
    pub remote: String,
    pub branch: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct RefLabel {
    pub name: String,
    pub kind: RefKind,
    pub is_head: bool,
    pub tracking: Option<Tracking>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RefInfo {
    pub full_name: String,
    pub name: String,
    pub kind: RefKind,
    pub oid: String,
    pub is_head: bool,
    pub tracking: Option<Tracking>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteInfo {
    pub name: String,
    /// https://host/owner/repo for a GitHub remote
    pub web_url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub index: usize,
    pub oid: String,
    pub short: String,
    pub summary: String,
    pub author: String,
    pub email: String,
    /// author date (unix seconds)
    pub time: i64,
    pub parents: Vec<String>,
    pub lane: u16,
    pub color: u16,
    pub segments: Vec<Segment>,
    pub refs: Vec<RefLabel>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HeadInfo {
    pub name: Option<String>,
    pub oid: String,
    pub detached: bool,
}

pub struct Graph {
    pub rows: Vec<Row>,
    pub index_by_oid: HashMap<String, usize>,
    pub refs: Vec<RefInfo>,
    pub head: Option<HeadInfo>,
    pub remotes: Vec<RemoteInfo>,
    pub max_lanes: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Signature {
    pub name: String,
    pub email: String,
    pub time: i64,
    pub offset_minutes: i32,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    /// One of A / M / D / R / C / T
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
    /// A submodule (gitlink). Its diff is only the two lines "Subproject commit <hash>", so the
    /// frontend fetches the contents with get_submodule_change
    pub submodule: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommitDetail {
    pub oid: String,
    pub short: String,
    pub parents: Vec<String>,
    pub author: Signature,
    pub committer: Signature,
    pub message: String,
    /// The commit this one is compared with. None for the usual diff against the first parent
    pub base: Option<CompareBase>,
    pub files: Vec<FileChange>,
    /// Why the diff could not be read (e.g. a missing blob in a partial clone). Kept separate
    /// because the header and message can still be shown
    pub diff_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompareBase {
    pub oid: String,
    pub short: String,
    pub summary: String,
    /// committer date, like the one shown for the commit itself. None when the commit cannot be
    /// read (a parent past the edge of a shallow clone); diff_error then says why
    pub time: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiffLine {
    /// ctx / add / del / hunk
    pub kind: &'static str,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileDiff {
    pub path: String,
    pub binary: bool,
    pub truncated: bool,
    pub lines: Vec<DiffLine>,
}

const MAX_DIFF_LINES: usize = 50_000;
const MAX_SEARCH_HITS: usize = 20_000;

pub fn open(path: &Path) -> Result<Repository, String> {
    Repository::discover(path)
        .or_else(|e| open_without_worktree(path).ok_or(e))
        .map_err(|e| format!("Not a git repository: {} ({})", path.display(), e.message()))
}

/// Opens the open repository again as a second handle for another thread. git_dir is
/// `Repository::path()`
pub fn reopen(git_dir: &Path) -> Result<Repository, String> {
    Repository::open(git_dir)
        .or_else(|e| open_without_worktree(git_dir).ok_or(e))
        .map_err(|e| e.message().to_string())
}

/// A repository that a removed submodule left in .git/modules still has core.worktree pointing at
/// a work tree that no longer exists, and libgit2 cannot open it normally (resolving the work
/// tree fails). Its history is readable, so open it without a work tree, but only when given the
/// git dir itself
fn open_without_worktree(git_dir: &Path) -> Option<Repository> {
    Repository::open_bare(git_dir).ok()
}

/// The path to show: the work tree (the parent of .git) if there is one, .git itself if bare.
pub fn display_path(repo: &Repository) -> PathBuf {
    let path = repo.workdir().unwrap_or_else(|| repo.path());
    // libgit2 returns it with a trailing "/"
    PathBuf::from(path.to_string_lossy().trim_end_matches(['/', '\\']))
}

pub fn load_graph(repo: &Repository, include_remotes: bool) -> Result<Graph, String> {
    let err = |e: git2::Error| e.message().to_string();

    let head_ref = repo.head().ok();
    let detached = repo.head_detached().unwrap_or(false);
    let head_oid = head_ref.as_ref().and_then(|h| h.target());
    let head_branch = if detached {
        None
    } else {
        head_ref.as_ref().and_then(|h| h.name().ok().map(str::to_string))
    };

    let mut walk = repo.revwalk().map_err(err)?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME).map_err(err)?;

    let remotes = open_remotes(repo);
    let mut labels: HashMap<Oid, Vec<RefLabel>> = HashMap::new();
    let mut refs = Vec::new();
    for reference in repo.references().map_err(err)? {
        let reference = reference.map_err(err)?;
        let Ok(full_name) = reference.name() else { continue };
        let (kind, name) = if let Some(name) = full_name.strip_prefix("refs/heads/") {
            (RefKind::Branch, name)
        } else if let Some(name) = full_name.strip_prefix("refs/remotes/") {
            if !include_remotes || name.ends_with("/HEAD") {
                continue;
            }
            (RefKind::Remote, name)
        } else if let Some(name) = full_name.strip_prefix("refs/tags/") {
            (RefKind::Tag, name)
        } else {
            continue;
        };
        // Skip tags that point at something other than a commit (blob / tree): they cannot be shown
        let Ok(commit) = reference.peel_to_commit() else { continue };
        let oid = commit.id();
        let is_head = kind == RefKind::Branch && head_branch.as_deref() == Some(full_name);
        let tracking = match kind {
            RefKind::Remote => remote_branch_of(&remotes, full_name),
            RefKind::Branch => upstream_of(repo, &remotes, full_name),
            _ => None,
        };
        labels.entry(oid).or_default().push(RefLabel {
            name: name.to_string(),
            kind,
            is_head,
            tracking: tracking.clone(),
        });
        refs.push(RefInfo {
            full_name: full_name.to_string(),
            name: name.to_string(),
            kind,
            oid: oid.to_string(),
            is_head,
            tracking,
        });
        walk.push(oid).map_err(err)?;
    }
    if detached {
        if let Some(oid) = head_oid {
            labels.entry(oid).or_default().insert(
                0,
                RefLabel {
                    name: "HEAD".to_string(),
                    kind: RefKind::Head,
                    is_head: true,
                    tracking: None,
                },
            );
            walk.push(oid).map_err(err)?;
        }
    }
    refs.sort_by(|a, b| a.name.cmp(&b.name));

    let head = head_oid.map(|oid| HeadInfo {
        name: head_branch
            .as_deref()
            .and_then(|n| n.strip_prefix("refs/heads/"))
            .map(str::to_string),
        oid: oid.to_string(),
        detached,
    });

    let mut builder = LayoutBuilder::new();
    let mut rows = Vec::new();
    let mut index_by_oid = HashMap::new();
    for oid in walk {
        let oid = oid.map_err(err)?;
        let commit = repo.find_commit(oid).map_err(err)?;
        let parents: Vec<Oid> = commit.parent_ids().collect();
        builder.push(oid, &parents);
        let author = commit.author();
        let hex = oid.to_string();
        index_by_oid.insert(hex.clone(), rows.len());
        rows.push(Row {
            index: rows.len(),
            short: hex[..7].to_string(),
            oid: hex,
            summary: commit.summary().ok().flatten().unwrap_or("").to_string(),
            author: author.name().unwrap_or("").to_string(),
            email: author.email().unwrap_or("").to_string(),
            time: author.when().seconds(),
            parents: parents.iter().map(Oid::to_string).collect(),
            lane: 0,
            color: 0,
            segments: Vec::new(),
            refs: labels.remove(&oid).unwrap_or_default(),
        });
    }
    let (layouts, max_lanes) = builder.finish();
    for (row, layout) in rows.iter_mut().zip(layouts) {
        row.lane = layout.lane;
        row.color = layout.color;
        row.segments = layout.segments;
    }

    Ok(Graph {
        rows,
        index_by_oid,
        refs,
        head,
        remotes: remotes
            .iter()
            .filter_map(|r| {
                Some(RemoteInfo {
                    name: r.name().ok()??.to_string(),
                    web_url: r.url().ok().and_then(github::web_url),
                })
            })
            .collect(),
        max_lanes,
    })
}

fn open_remotes(repo: &Repository) -> Vec<Remote<'_>> {
    let Ok(names) = repo.remotes() else { return Vec::new() };
    names
        .iter()
        .flatten()
        .flatten()
        .filter_map(|name| repo.find_remote(name).ok())
        .collect()
}

/// The name on the remote of "refs/remotes/origin/x", found by applying the fetch refspec in
/// reverse. A remote name may contain "/" and a refspec may map to a different name, so the
/// name is not split by hand
fn remote_branch_of(remotes: &[Remote<'_>], full_name: &str) -> Option<Tracking> {
    remotes.iter().find_map(|remote| {
        let spec = remote
            .refspecs()
            .find(|spec| spec.direction() == Direction::Fetch && spec.dst_matches(full_name))?;
        let src = spec.rtransform(full_name).ok()?;
        Some(Tracking {
            remote: remote.name().ok()??.to_string(),
            branch: src.as_str().ok()?.strip_prefix("refs/heads/")?.to_string(),
        })
    })
}

/// Reads branch.<name>.remote / merge as they are. None when remote is "." (tracking a local
/// branch). A branch pushed without setting an upstream counts as tracking the remote-tracking
/// ref of the same name only when that ref exists on a GitHub remote (origin first). A non-GitHub
/// remote is not a candidate because no link can be made for it. Guessing the same name without
/// checking that it exists gives a 404 when the branch is not pushed, or opens an unrelated
/// branch that happens to have the same name
fn upstream_of(repo: &Repository, remotes: &[Remote<'_>], full_name: &str) -> Option<Tracking> {
    let Ok(remote) = repo.branch_upstream_remote(full_name) else {
        let branch = full_name.strip_prefix("refs/heads/")?;
        let mut ordered: Vec<&Remote<'_>> = remotes
            .iter()
            .filter(|r| r.url().ok().and_then(github::web_url).is_some())
            .collect();
        ordered.sort_by_key(|r| r.name().ok().flatten() != Some("origin"));
        return ordered.into_iter().find_map(|r| {
            let spec = r
                .refspecs()
                .find(|spec| spec.direction() == Direction::Fetch && spec.src_matches(full_name))?;
            let dst = spec.transform(full_name).ok()?;
            repo.find_reference(dst.as_str().ok()?).ok()?;
            Some(Tracking {
                remote: r.name().ok()??.to_string(),
                branch: branch.to_string(),
            })
        });
    };
    let remote = remote.as_str().ok()?;
    if remote == "." {
        return None;
    }
    let merge = repo.branch_upstream_merge(full_name).ok()?;
    Some(Tracking {
        remote: remote.to_string(),
        branch: merge.as_str().ok()?.strip_prefix("refs/heads/")?.to_string(),
    })
}

pub fn search(graph: &Graph, query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    graph
        .rows
        .iter()
        .filter(|row| {
            row.oid.starts_with(&query)
                || row.summary.to_lowercase().contains(&query)
                || row.author.to_lowercase().contains(&query)
                || row.email.to_lowercase().contains(&query)
                || row.refs.iter().any(|r| r.name.to_lowercase().contains(&query))
        })
        .map(|row| row.index)
        .take(MAX_SEARCH_HITS)
        .collect()
}

fn signature(sig: &git2::Signature<'_>) -> Signature {
    Signature {
        name: sig.name().unwrap_or("").to_string(),
        email: sig.email().unwrap_or("").to_string(),
        time: sig.when().seconds(),
        offset_minutes: sig.when().offset_minutes(),
    }
}

fn find_commit<'r>(repo: &'r Repository, oid: &str) -> Result<Commit<'r>, String> {
    let oid = Oid::from_str(oid).map_err(|e| e.message().to_string())?;
    repo.find_commit(oid).map_err(|e| e.message().to_string())
}

/// The tree `commit` is diffed against: that of the commit `base`, or of the first parent when
/// there is no base. None (the empty tree) for a root commit.
/// No parent (root) and an unreadable parent (e.g. the edge of a shallow clone) are different. The
/// latter is an error, not a diff against the empty tree
fn base_tree<'r>(
    repo: &'r Repository,
    commit: &Commit<'r>,
    base: Option<&str>,
) -> Result<Option<git2::Tree<'r>>, String> {
    match base {
        Some(oid) => Ok(Some(find_commit(repo, oid)?.tree().map_err(|e| e.message().to_string())?)),
        None => first_parent_tree(commit),
    }
}

/// The direct diff of the two trees (`git diff <base> <commit>`), before renames are detected
fn diff_against_base<'r>(
    repo: &'r Repository,
    commit: &Commit<'r>,
    base: Option<&str>,
    opts: &mut DiffOptions,
) -> Result<git2::Diff<'r>, String> {
    let err = |e: git2::Error| e.message().to_string();
    let old = base_tree(repo, commit, base)?;
    let new = commit.tree().map_err(err)?;
    repo.diff_tree_to_tree(old.as_ref(), Some(&new), Some(opts))
        .map_err(err)
}

/// The same diff without the files at `paths`. They are put back to their old state in an in-memory
/// index, so nothing is written to the repository
fn diff_without<'r>(
    repo: &'r Repository,
    commit: &Commit<'r>,
    base: Option<&str>,
    paths: &[PathBuf],
) -> Result<git2::Diff<'r>, String> {
    let err = |e: git2::Error| e.message().to_string();
    let Some(old) = base_tree(repo, commit, base)? else {
        return Err("There is no old side".to_string());
    };
    let mut index = git2::Index::new().map_err(err)?;
    index.read_tree(&commit.tree().map_err(err)?).map_err(err)?;
    for path in paths {
        let before = old.get_path(path).map_err(err)?;
        let mut entry = index
            .get_path(path, 0)
            .ok_or_else(|| format!("{} is not in the commit", path.display()))?;
        entry.id = before.id();
        entry.mode = before.filemode() as u32;
        index.add(&entry).map_err(err)?;
    }
    repo.diff_tree_to_index(Some(&old), Some(&index), None).map_err(err)
}

/// Added lines, removed lines and "is binary" of each delta, in their order
fn count_lines(diff: &git2::Diff<'_>) -> Result<Vec<(usize, usize, bool)>, String> {
    // RefCell because the callbacks touch the same Vec. `current` is the delta whose lines are
    // being read
    let counts = RefCell::new(vec![(0usize, 0usize, false); diff.deltas().len()]);
    let current = Cell::new(usize::MAX);
    diff.foreach(
        &mut |_, _| {
            current.set(current.get().wrapping_add(1));
            true
        },
        Some(&mut |_, _| {
            if let Some(c) = counts.borrow_mut().get_mut(current.get()) {
                c.2 = true;
            }
            true
        }),
        None,
        Some(&mut |_, _, line| {
            if let Some(c) = counts.borrow_mut().get_mut(current.get()) {
                match line.origin() {
                    '+' => c.0 += 1,
                    '-' => c.1 += 1,
                    _ => {}
                }
            }
            true
        }),
    )
    .map_err(|e| e.message().to_string())?;
    Ok(counts.into_inner())
}

fn status_letter(status: Delta) -> &'static str {
    match status {
        Delta::Added => "A",
        Delta::Deleted => "D",
        Delta::Modified => "M",
        Delta::Renamed => "R",
        Delta::Copied => "C",
        Delta::Typechange => "T",
        _ => "M",
    }
}

fn delta_path(file: git2::DiffFile<'_>) -> String {
    file.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The path a change is listed under: the new one, or the old one of a deleted file
fn changed_path(delta: &git2::DiffDelta<'_>) -> String {
    delta_path(if delta.status() == Delta::Deleted {
        delta.old_file()
    } else {
        delta.new_file()
    })
}

/// The files changed since the base, listed like `git diff -M --name-status`.
///
/// A file whose type changed (e.g. into a symlink) is one entry, T. git never takes it for a side of
/// a rename, but find_similar does, so such files are left out of the search for renames.
fn changed_files(
    repo: &Repository,
    commit: &Commit<'_>,
    base: Option<&str>,
) -> Result<Vec<FileChange>, String> {
    let is_submodule = |delta: &git2::DiffDelta<'_>| {
        delta.new_file().mode() == git2::FileMode::Commit
            || delta.old_file().mode() == git2::FileMode::Commit
    };
    let mut opts = DiffOptions::new();
    opts.include_typechange(true);
    let mut diff = diff_against_base(repo, commit, base, &mut opts)?;

    let mut files = Vec::new();
    let mut retyped = Vec::new();
    for delta in diff.deltas().filter(|d| d.status() == Delta::Typechange) {
        let path = changed_path(&delta);
        // libgit2 gives a T no text. Without include_typechange it is a D and an A
        let mut opts = DiffOptions::new();
        opts.disable_pathspec_match(true).pathspec(&path);
        let halves = diff_against_base(repo, commit, base, &mut opts)?;
        let counts = count_lines(&halves)?;
        let mut file = FileChange {
            old_path: None,
            status: status_letter(Delta::Typechange).to_string(),
            additions: 0,
            deletions: 0,
            binary: false,
            submodule: is_submodule(&delta),
            path,
        };
        for (half, (additions, deletions, binary)) in halves.deltas().zip(counts) {
            if changed_path(&half) == file.path {
                file.additions += additions;
                file.deletions += deletions;
                file.binary |= binary;
            }
        }
        files.push(file);
        retyped.extend(delta.new_file().path().map(Path::to_path_buf));
    }
    if !retyped.is_empty() {
        diff = diff_without(repo, commit, base, &retyped)?;
    }
    diff.find_similar(Some(DiffFindOptions::new().renames(true)))
        .map_err(|e| e.message().to_string())?;

    let counts = count_lines(&diff)?;
    for (delta, (additions, deletions, binary)) in diff.deltas().zip(counts) {
        let status = delta.status();
        files.push(FileChange {
            path: changed_path(&delta),
            old_path: matches!(status, Delta::Renamed | Delta::Copied)
                .then(|| delta_path(delta.old_file())),
            status: status_letter(status).to_string(),
            additions,
            deletions,
            binary: binary || delta.flags().is_binary(),
            submodule: is_submodule(&delta),
        });
    }
    if !retyped.is_empty() {
        files.sort_by(|a, b| a.path.cmp(&b.path));
    }
    Ok(files)
}

/// A commit and its changed files, against the commit `base` if given, else the first parent
pub fn commit_detail(repo: &Repository, oid: &str, base: Option<&str>) -> Result<CommitDetail, String> {
    let commit = find_commit(repo, oid)?;
    let compare_base = base.map(|oid| {
        let commit = find_commit(repo, oid).ok();
        CompareBase {
            oid: oid.to_string(),
            short: oid.chars().take(7).collect(),
            summary: commit
                .as_ref()
                .and_then(|c| c.summary().ok().flatten())
                .unwrap_or("")
                .to_string(),
            time: commit.as_ref().map(|c| c.committer().when().seconds()),
        }
    });
    let hex = commit.id().to_string();
    let author = signature(&commit.author());
    let committer = signature(&commit.committer());
    let header = |files, diff_error| CommitDetail {
        short: hex[..7].to_string(),
        oid: hex.clone(),
        parents: commit.parent_ids().map(|p| p.to_string()).collect(),
        author: author.clone(),
        committer: committer.clone(),
        message: commit.message().unwrap_or("").to_string(),
        base: compare_base.clone(),
        files,
        diff_error,
    };
    // Err e.g. for a missing parent (shallow clone) or blob (partial clone)
    Ok(match changed_files(repo, &commit, base) {
        Ok(files) => header(files, None),
        Err(e) => header(Vec::new(), Some(e)),
    })
}

fn hunk_line(hunk: &git2::DiffHunk<'_>) -> DiffLine {
    DiffLine {
        kind: "hunk",
        old_no: None,
        new_no: None,
        text: String::from_utf8_lossy(hunk.header()).trim_end().to_string(),
    }
}

/// An added / removed / context line. None for "\ No newline at end of file" and the like,
/// which are kept out of the body
fn content_line(line: &git2::DiffLine<'_>) -> Option<DiffLine> {
    let kind = match line.origin() {
        '+' => "add",
        '-' => "del",
        ' ' => "ctx",
        _ => return None,
    };
    Some(DiffLine {
        kind,
        old_no: line.old_lineno(),
        new_no: line.new_lineno(),
        text: String::from_utf8_lossy(line.content())
            .trim_end_matches(['\n', '\r'])
            .to_string(),
    })
}

pub fn file_diff(
    repo: &Repository,
    oid: &str,
    path: &str,
    old_path: Option<&str>,
    base: Option<&str>,
) -> Result<FileDiff, String> {
    let commit = find_commit(repo, oid)?;
    // The pathspec also matches everything below a directory of that name (a file replaced by one)
    let wanted = |delta: &git2::DiffDelta<'_>| old_path.is_some() || changed_path(delta) == path;
    let lines = RefCell::new(Vec::new());
    let binary = Cell::new(false);
    let truncated = Cell::new(false);
    let push = |line: DiffLine| {
        let mut lines = lines.borrow_mut();
        if lines.len() >= MAX_DIFF_LINES {
            truncated.set(true);
            return false;
        }
        lines.push(line);
        true
    };
    let mut on_binary = |delta: git2::DiffDelta<'_>, _: git2::DiffBinary<'_>| {
        if wanted(&delta) {
            binary.set(true);
        }
        true
    };
    let mut on_hunk = |delta: git2::DiffDelta<'_>, hunk: git2::DiffHunk<'_>| {
        !wanted(&delta) || push(hunk_line(&hunk))
    };
    let mut on_line = |delta: git2::DiffDelta<'_>,
                       _: Option<git2::DiffHunk<'_>>,
                       line: git2::DiffLine<'_>| match content_line(&line) {
        Some(line) if wanted(&delta) => push(line),
        _ => true,
    };
    let err = |e: git2::Error| e.message().to_string();
    let result = if let Some(old_path) = old_path {
        // The two sides of a rename are known. Searching for it again among fewer files could pair
        // others
        let blob = |tree: Option<git2::Tree<'_>>, path: &str| {
            tree.and_then(|t| blob_id_at(&t, path)).map(|id| repo.find_blob(id)).transpose()
        };
        let old = blob(base_tree(repo, &commit, base)?, old_path).map_err(err)?;
        let new = blob(Some(commit.tree().map_err(err)?), path).map_err(err)?;
        // Two equal sides are not reported to on_binary
        binary.set(new.as_ref().is_some_and(|b| b.is_binary()));
        // Neither is a blob for a moved submodule, which has no text to compare
        repo.diff_blobs(
            old.as_ref(),
            Some(old_path),
            new.as_ref(),
            Some(path),
            None,
            None,
            Some(&mut on_binary),
            Some(&mut on_hunk),
            Some(&mut on_line),
        )
    } else {
        let mut opts = DiffOptions::new();
        // Using the file name as the pattern as is would let a name like "[ab].txt" match other
        // files too
        opts.disable_pathspec_match(true).pathspec(path);
        diff_against_base(repo, &commit, base, &mut opts)?.foreach(
            &mut |_, _| true,
            Some(&mut on_binary),
            Some(&mut on_hunk),
            Some(&mut on_line),
        )
    };
    // Accept Err only when the callback stopped the walk by returning false (the line limit).
    // Other errors, such as a missing blob, are returned
    if let Err(e) = result {
        if !truncated.get() {
            return Err(e.message().to_string());
        }
    }

    Ok(FileDiff {
        path: path.to_string(),
        binary: binary.get(),
        truncated: truncated.get(),
        lines: lines.into_inner(),
    })
}

/// The largest blob passed to the webview for a preview. Large enough for images, videos and
/// PDFs of practical size, small enough that picking a huge build artifact by mistake does not
/// eat up IPC and memory
pub const MAX_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;
/// The most commits walked when looking for the commit that added this path
const MAX_HISTORY_COMMITS: usize = 100_000;

#[derive(Clone, Debug, Serialize)]
pub struct BlobSide {
    pub oid: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommitStamp {
    pub oid: String,
    pub short: String,
    /// author time (same as the DATE column of the list)
    pub time: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileInfo {
    /// The blob in this commit. None if deleted
    pub new: Option<BlobSide>,
    /// The blob in the first parent (the old path for a rename). None if added
    pub old: Option<BlobSide>,
    /// The commit where this path first appeared. None when the walk passes its limit or a parent
    /// cannot be read (the edge of a shallow clone)
    pub added: Option<CommitStamp>,
    /// This commit (the latest commit that changed this file)
    pub modified: CommitStamp,
}

fn stamp(commit: &Commit<'_>) -> CommitStamp {
    let oid = commit.id().to_string();
    CommitStamp {
        short: oid[..7].to_string(),
        oid,
        time: commit.author().when().seconds(),
    }
}

/// The id of the blob at path in tree. None if missing or not a blob (a submodule, etc.)
fn blob_id_at(tree: &git2::Tree<'_>, path: &str) -> Option<Oid> {
    let entry = tree.get_path(Path::new(path)).ok()?;
    (entry.kind() == Some(git2::ObjectType::Blob)).then(|| entry.id())
}

fn blob_side(repo: &Repository, tree: Option<&git2::Tree<'_>>, path: &str) -> Result<Option<BlobSide>, String> {
    let Some(id) = tree.and_then(|t| blob_id_at(t, path)) else {
        return Ok(None);
    };
    // Get only the size without reading the contents
    let odb = repo.odb().map_err(|e| e.message().to_string())?;
    let (size, _) = odb.read_header(id).map_err(|e| e.message().to_string())?;
    Ok(Some(BlobSide {
        oid: id.to_string(),
        size: size as u64,
    }))
}

fn first_parent_tree<'r>(commit: &Commit<'r>) -> Result<Option<git2::Tree<'r>>, String> {
    if commit.parent_count() == 0 {
        return Ok(None);
    }
    let err = |e: git2::Error| e.message().to_string();
    Ok(Some(commit.parent(0).map_err(err)?.tree().map_err(err)?))
}

/// Walks back from start and returns the oldest commit whose parents all lack path (= the
/// commit that added path). It only steps through commits that have path, so the walk stays
/// within the file's lifetime. When a parent cannot be read (the edge of a shallow clone),
/// returns None so the boundary commit is not mistaken for the one that added the file.
/// Stops with Err when should_stop returns true (another file was selected)
fn introduced_by<'r>(
    repo: &'r Repository,
    start: Commit<'r>,
    path: &str,
    should_stop: &dyn Fn() -> bool,
) -> Result<Option<Commit<'r>>, String> {
    let mut seen = std::collections::HashSet::new();
    seen.insert(start.id());
    let mut stack = vec![start];
    let mut oldest: Option<Commit<'r>> = None;
    while let Some(commit) = stack.pop() {
        if should_stop() {
            return Err("Cancelled".to_string());
        }
        let mut continues = false;
        for pid in commit.parent_ids() {
            let Ok(parent) = repo.find_commit(pid) else { return Ok(None) };
            let Ok(tree) = parent.tree() else { return Ok(None) };
            let has = blob_id_at(&tree, path).is_some();
            if !has {
                continue;
            }
            continues = true;
            if seen.insert(pid) {
                if seen.len() > MAX_HISTORY_COMMITS {
                    return Ok(None);
                }
                stack.push(parent);
            }
        }
        if !continues && oldest.as_ref().is_none_or(|o| commit.author().when().seconds() < o.author().when().seconds()) {
            oldest = Some(commit);
        }
    }
    Ok(oldest)
}

/// File info shown above the diff pane: the size on both sides, the commit that added it, and
/// this commit.
pub fn file_info(
    repo: &Repository,
    oid: &str,
    path: &str,
    old_path: Option<&str>,
    should_stop: &dyn Fn() -> bool,
) -> Result<FileInfo, String> {
    let commit = find_commit(repo, oid)?;
    let tree = commit.tree().map_err(|e| e.message().to_string())?;
    let parent_tree = first_parent_tree(&commit)?;
    let old_path = old_path.unwrap_or(path);
    let new = blob_side(repo, Some(&tree), path)?;
    let old = blob_side(repo, parent_tree.as_ref(), old_path)?;
    // A deleted file is traced back from the parent, by its old path
    let added = if new.is_some() {
        introduced_by(repo, commit.clone(), path, should_stop)?
    } else if old.is_some() {
        introduced_by(repo, commit.parent(0).map_err(|e| e.message().to_string())?, old_path, should_stop)?
    } else {
        None
    };
    Ok(FileInfo {
        new,
        old,
        added: added.as_ref().map(stamp),
        modified: stamp(&commit),
    })
}

/// Returns a blob's contents for a preview. side is "new" (this commit) or "old" (the commit
/// `base`, else the first parent; the old path for a rename)
pub fn blob_bytes(
    repo: &Repository,
    oid: &str,
    path: &str,
    old_path: Option<&str>,
    base: Option<&str>,
    side: &str,
) -> Result<Vec<u8>, String> {
    let commit = find_commit(repo, oid)?;
    let (tree, path) = match side {
        "new" => (Some(commit.tree().map_err(|e| e.message().to_string())?), path),
        "old" => (base_tree(repo, &commit, base)?, old_path.unwrap_or(path)),
        _ => return Err(format!("Unknown side: {side}")),
    };
    let id = tree
        .as_ref()
        .and_then(|t| blob_id_at(t, path))
        .ok_or_else(|| format!("{path} does not exist on the {side} side"))?;
    let odb = repo.odb().map_err(|e| e.message().to_string())?;
    let (size, _) = odb.read_header(id).map_err(|e| e.message().to_string())?;
    if size as u64 > MAX_PREVIEW_BYTES {
        return Err(format!("Too large to preview ({size} bytes)"));
    }
    let blob = repo.find_blob(id).map_err(|e| e.message().to_string())?;
    Ok(blob.content().to_vec())
}

/// The most commits listed for a submodule change (between old and new)
const MAX_SUBMODULE_COMMITS: usize = 200;
/// The line limit of a submodule diff (all files together). It is lower than MAX_DIFF_LINES for
/// one file because selecting the change carries every file in one IPC call
const MAX_SUBMODULE_DIFF_LINES: usize = 20_000;
/// Even with few lines, one huge line (generated or minified) bloats the IPC, so the total
/// bytes of the body are capped too
const MAX_SUBMODULE_DIFF_BYTES: usize = 4 * 1024 * 1024;
const MAX_SUBMODULE_FILES: usize = 2_000;
/// The most refs checked for "branches that contain this commit". Each ref runs an ancestry
/// check
const MAX_SUBMODULE_REFS: usize = 300;
const MAX_CONTAINING_BRANCHES: usize = 20;

#[derive(Clone, Debug, Serialize)]
pub struct SubmoduleRef {
    pub name: String,
    pub kind: RefKind,
}

/// One commit in the submodule (the commit the parent repository pointed at before / after)
#[derive(Clone, Debug, Serialize)]
pub struct SubmoduleCommit {
    pub oid: String,
    pub short: String,
    pub author: Signature,
    pub committer: Signature,
    pub message: String,
    /// Branches and tags that point directly at this commit
    pub refs: Vec<SubmoduleRef>,
    /// Branches that are not at this commit but contain it in their history (up to
    /// MAX_CONTAINING_BRANCHES)
    pub contained_in: Vec<String>,
    pub contained_in_truncated: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SubmoduleLogEntry {
    pub oid: String,
    pub short: String,
    pub summary: String,
    pub author: String,
    pub time: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SubmoduleFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub binary: bool,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SubmoduleChange {
    /// The commit the parent repository records. old is None when the submodule was added, new
    /// when it was removed
    pub old_oid: Option<String>,
    pub new_oid: Option<String>,
    /// Where the submodule repository was opened, if it could be (the place to open in a new
    /// window). None if it could not be opened (not initialized, etc.), and then every field below
    /// is empty
    pub repo_path: Option<String>,
    /// None when the commit is not in the submodule repository (not fetched)
    pub old: Option<SubmoduleCommit>,
    pub new: Option<SubmoduleCommit>,
    /// How many commits were added / removed from old to new. None if either commit is missing
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    /// The added commits (newest first, up to MAX_SUBMODULE_COMMITS)
    pub commits: Vec<SubmoduleLogEntry>,
    pub commits_truncated: bool,
    /// The tree diff between old and new. Only when both commits are present
    pub files: Vec<SubmoduleFile>,
    pub diff_truncated: bool,
    pub diff_error: Option<String>,
}

/// The commit that the gitlink (submodule) at path in tree points at
fn gitlink_at(tree: &git2::Tree<'_>, path: &str) -> Option<Oid> {
    let entry = tree.get_path(Path::new(path)).ok()?;
    (entry.filemode() == i32::from(git2::FileMode::Commit)).then(|| entry.id())
}

/// Check for a path received over IPC before joining it to the work tree or .git/modules. Tree
/// objects are raw bytes, so a crafted repository can have an entry named ".."
fn is_plain_relative(path: &str) -> bool {
    !path.is_empty() && Path::new(path).components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Reads a value from a git config file: `#` / `;` outside quotes start a comment, quotes are
/// removed, and `\"` `\\` `\n` `\t` are unescaped. Trailing whitespace outside quotes is not
/// part of the value
fn config_value(raw: &str) -> String {
    let mut value = String::new();
    // Up to where the last quoted part ended. Only the whitespace after it (outside quotes) is
    // dropped at the end
    let mut keep = 0;
    let mut quoted = false;
    let mut chars = raw.trim_start().chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                keep = value.len();
            }
            '\\' => {
                match chars.next() {
                    Some('n') => value.push('\n'),
                    Some('t') => value.push('\t'),
                    Some(other) => value.push(other),
                    None => {}
                }
                keep = value.len();
            }
            '#' | ';' if !quoted => break,
            _ => {
                value.push(c);
                if quoted {
                    keep = value.len();
                }
            }
        }
    }
    let trimmed = value[keep..].trim_end().len();
    value.truncate(keep + trimmed);
    value
}

/// The name of `[submodule "name"]`. None for other sections and for `[submodule]` without a
/// name
fn submodule_section(line: &str) -> Option<String> {
    let rest = line.strip_prefix('[')?.trim_start().strip_prefix("submodule")?;
    let rest = rest.trim_start().strip_prefix('"')?;
    let mut name = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(name),
            // The only escapes in a section name are `\"` and `\\`
            '\\' => name.push(chars.next()?),
            _ => name.push(c),
        }
    }
    None
}

/// Looks up the name of the submodule at path in the contents of .gitmodules. Submodules are
/// stored under .git/modules by name, which differs from the path after `git mv` or when
/// cloned with --name
fn submodule_name(gitmodules: &str, path: &str) -> Option<String> {
    let mut name: Option<String> = None;
    for line in gitmodules.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            name = submodule_section(line);
        } else if let Some((key, value)) = line.split_once('=') {
            if key.trim().eq_ignore_ascii_case("path") && config_value(value) == path {
                return name.filter(|n| !n.is_empty());
            }
        }
    }
    None
}

/// An opened submodule, and the location to pass when opening it in a new window
struct OpenedSubmodule {
    repo: Repository,
    location: PathBuf,
}

/// The submodule repository: the one checked out in the work tree if there is one, otherwise
/// (a submodule removed somewhere in history, deinitialized, etc.) the one left in .git/modules.
/// tree is the tree that has path as a submodule; the name is looked up in its .gitmodules.
/// Repository::open does not search parent directories, so an uninitialized empty directory
/// never opens the parent repository itself
fn open_submodule(repo: &Repository, tree: &git2::Tree<'_>, path: &str) -> Option<OpenedSubmodule> {
    if !is_plain_relative(path) {
        return None;
    }
    if let Some(workdir) = repo.workdir() {
        let dir = workdir.join(path);
        // Do not open it if a component on the way is a symlink / junction that points at an
        // unrelated repository outside the work tree
        let inside = match (dir.canonicalize(), workdir.canonicalize()) {
            (Ok(dir), Ok(workdir)) => dir.starts_with(workdir),
            _ => false,
        };
        if inside {
            if let Ok(sub) = Repository::open(&dir) {
                let location = display_path(&sub);
                return Some(OpenedSubmodule { repo: sub, location });
            }
        }
    }
    let name = tree
        .get_path(Path::new(".gitmodules"))
        .ok()
        .and_then(|entry| repo.find_blob(entry.id()).ok())
        .and_then(|blob| submodule_name(&String::from_utf8_lossy(blob.content()), path))
        .filter(|name| is_plain_relative(name))
        .unwrap_or_else(|| path.to_string());
    // A linked worktree's submodules are under that worktree's git dir. If not there, use the
    // common one
    let mut git_dirs = vec![repo.path().to_path_buf()];
    if repo.commondir() != repo.path() {
        git_dirs.push(repo.commondir().to_path_buf());
    }
    git_dirs.into_iter().find_map(|git_dir| {
        // core.worktree still points at the removed work tree (rm) or is gone altogether (deinit),
        // so open without a work tree. In the deinit case, letting libgit2 guess the work tree
        // gives the git dir's parent, and a new window given that would open the parent
        // repository. So the location is the git dir itself too
        let sub = Repository::open_bare(git_dir.join("modules").join(&name)).ok()?;
        let location = PathBuf::from(sub.path().to_string_lossy().trim_end_matches(['/', '\\']));
        Some(OpenedSubmodule { repo: sub, location })
    })
}

fn submodule_commit(sub: &Repository, oid: Oid, should_stop: &dyn Fn() -> bool) -> Option<SubmoduleCommit> {
    let commit = sub.find_commit(oid).ok()?;
    let hex = oid.to_string();
    let author = signature(&commit.author());
    let committer = signature(&commit.committer());
    let mut refs = Vec::new();
    let mut contained_in = Vec::new();
    let mut contained_in_truncated = false;
    if let Ok(references) = sub.references() {
        let mut checked = 0usize;
        for reference in references.flatten() {
            let Ok(full_name) = reference.name() else { continue };
            let (kind, name) = if let Some(name) = full_name.strip_prefix("refs/heads/") {
                (RefKind::Branch, name)
            } else if let Some(name) = full_name.strip_prefix("refs/remotes/") {
                if name.ends_with("/HEAD") {
                    continue;
                }
                (RefKind::Remote, name)
            } else if let Some(name) = full_name.strip_prefix("refs/tags/") {
                (RefKind::Tag, name)
            } else {
                continue;
            };
            let Ok(tip) = reference.peel_to_commit() else { continue };
            if tip.id() == oid {
                refs.push(SubmoduleRef { name: name.to_string(), kind });
            } else if kind != RefKind::Tag {
                if contained_in.len() >= MAX_CONTAINING_BRANCHES || checked >= MAX_SUBMODULE_REFS {
                    contained_in_truncated = true;
                    continue;
                }
                // Once another file is selected, skip the remaining ancestry checks (the result is
                // thrown away)
                if should_stop() {
                    break;
                }
                checked += 1;
                if sub.graph_descendant_of(tip.id(), oid).unwrap_or(false) {
                    contained_in.push(name.to_string());
                }
            }
        }
    }
    refs.sort_by(|a, b| a.name.cmp(&b.name));
    contained_in.sort();
    Some(SubmoduleCommit {
        short: hex[..7].to_string(),
        oid: hex,
        author,
        committer,
        message: commit.message().unwrap_or("").to_string(),
        refs,
        contained_in,
        contained_in_truncated,
    })
}

/// The commits in old..new (newest first). truncated when over the limit
fn submodule_log(sub: &Repository, old: Oid, new: Oid) -> Result<(Vec<SubmoduleLogEntry>, bool), String> {
    let err = |e: git2::Error| e.message().to_string();
    let mut walk = sub.revwalk().map_err(err)?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME).map_err(err)?;
    walk.push(new).map_err(err)?;
    walk.hide(old).map_err(err)?;
    let mut commits = Vec::new();
    for oid in walk {
        let oid = oid.map_err(err)?;
        if commits.len() >= MAX_SUBMODULE_COMMITS {
            return Ok((commits, true));
        }
        let commit = sub.find_commit(oid).map_err(err)?;
        let hex = oid.to_string();
        commits.push(SubmoduleLogEntry {
            short: hex[..7].to_string(),
            oid: hex,
            summary: commit.summary().ok().flatten().unwrap_or("").to_string(),
            author: commit.author().name().unwrap_or("").to_string(),
            time: commit.committer().when().seconds(),
        });
    }
    Ok((commits, false))
}

/// The tree diff old → new inside the submodule, as rows per file
fn submodule_diff(
    sub: &Repository,
    old: Oid,
    new: Oid,
    should_stop: &dyn Fn() -> bool,
) -> Result<(Vec<SubmoduleFile>, bool), String> {
    let err = |e: git2::Error| e.message().to_string();
    let old_tree = sub.find_commit(old).map_err(err)?.tree().map_err(err)?;
    let new_tree = sub.find_commit(new).map_err(err)?.tree().map_err(err)?;
    let mut diff = sub
        .diff_tree_to_tree(Some(&old_tree), Some(&new_tree), None)
        .map_err(err)?;
    diff.find_similar(Some(DiffFindOptions::new().renames(true)))
        .map_err(err)?;

    let files: RefCell<Vec<SubmoduleFile>> = RefCell::new(Vec::new());
    let total_lines = Cell::new(0usize);
    let total_bytes = Cell::new(0usize);
    let truncated = Cell::new(false);
    let push_line = |line: DiffLine| {
        if total_lines.get() >= MAX_SUBMODULE_DIFF_LINES
            || total_bytes.get() + line.text.len() > MAX_SUBMODULE_DIFF_BYTES
            || should_stop()
        {
            truncated.set(true);
            return false;
        }
        total_lines.set(total_lines.get() + 1);
        total_bytes.set(total_bytes.get() + line.text.len());
        if let Some(file) = files.borrow_mut().last_mut() {
            match line.kind {
                "add" => file.additions += 1,
                "del" => file.deletions += 1,
                _ => {}
            }
            file.lines.push(line);
        }
        true
    };
    let result = diff.foreach(
        &mut |delta, _| {
            let mut files = files.borrow_mut();
            if files.len() >= MAX_SUBMODULE_FILES {
                truncated.set(true);
                return false;
            }
            let status = delta.status();
            files.push(SubmoduleFile {
                path: if status == Delta::Deleted {
                    delta_path(delta.old_file())
                } else {
                    delta_path(delta.new_file())
                },
                old_path: matches!(status, Delta::Renamed | Delta::Copied).then(|| delta_path(delta.old_file())),
                status: status_letter(status).to_string(),
                additions: 0,
                deletions: 0,
                binary: delta.flags().is_binary(),
                lines: Vec::new(),
            });
            true
        },
        Some(&mut |_, _| {
            if let Some(file) = files.borrow_mut().last_mut() {
                file.binary = true;
            }
            true
        }),
        Some(&mut |_, hunk| {
            push_line(hunk_line(&hunk))
        }),
        Some(&mut |_, _, line| {
            match content_line(&line) {
                Some(line) => push_line(line),
                None => true,
            }
        }),
    );
    // As in file_diff, accept only the Err from stopping at the limit
    if let Err(e) = result {
        if !truncated.get() {
            return Err(e.message().to_string());
        }
    }
    Ok((files.into_inner(), truncated.get()))
}

/// The old / new commits of the submodule that a commit moved, and the submodule repository
/// (None if it cannot be opened)
struct LocatedSubmodule {
    old_id: Option<Oid>,
    new_id: Option<Oid>,
    opened: Option<OpenedSubmodule>,
}

/// Err only when path is not a submodule in this commit
fn locate_submodule(
    repo: &Repository,
    oid: &str,
    path: &str,
    old_path: Option<&str>,
) -> Result<LocatedSubmodule, String> {
    let commit = find_commit(repo, oid)?;
    let tree = commit.tree().map_err(|e| e.message().to_string())?;
    let parent_tree = first_parent_tree(&commit)?;
    let old_path = old_path.unwrap_or(path);
    let new_id = gitlink_at(&tree, path);
    let old_id = parent_tree.as_ref().and_then(|t| gitlink_at(t, old_path));
    let opened = match (new_id, old_id, parent_tree.as_ref()) {
        (Some(_), _, _) => open_submodule(repo, &tree, path),
        // A removed submodule is at the old path on the parent side and in .gitmodules
        (None, Some(_), Some(parent_tree)) => open_submodule(repo, parent_tree, old_path),
        _ => return Err(format!("{path} is not a submodule in this commit")),
    };
    Ok(LocatedSubmodule { old_id, new_id, opened })
}

/// The location to open in a new window. Not taken as an arbitrary path from the webview, but
/// looked up again from a commit of the open repository
pub fn submodule_location(repo: &Repository, oid: &str, path: &str, old_path: Option<&str>) -> Result<PathBuf, String> {
    locate_submodule(repo, oid, path, old_path)?
        .opened
        .map(|sub| sub.location)
        .ok_or_else(|| format!("{path} is not checked out"))
}

/// How commit oid moved the submodule at path: the old / new commit info, the commits between,
/// and the diff. When the submodule repository is not here or the commits are not fetched,
/// returns what can be known. Stops with Err when should_stop returns true (another file was
/// selected)
pub fn submodule_change(
    repo: &Repository,
    oid: &str,
    path: &str,
    old_path: Option<&str>,
    should_stop: &dyn Fn() -> bool,
) -> Result<SubmoduleChange, String> {
    let cancelled = || Err("Cancelled".to_string());
    let LocatedSubmodule { old_id, new_id, opened } = locate_submodule(repo, oid, path, old_path)?;
    let mut change = SubmoduleChange {
        old_oid: old_id.map(|id| id.to_string()),
        new_oid: new_id.map(|id| id.to_string()),
        repo_path: None,
        old: None,
        new: None,
        ahead: None,
        behind: None,
        commits: Vec::new(),
        commits_truncated: false,
        files: Vec::new(),
        diff_truncated: false,
        diff_error: None,
    };
    let Some(OpenedSubmodule { repo: sub, location }) = opened else {
        return Ok(change);
    };
    change.repo_path = Some(location.to_string_lossy().into_owned());
    change.old = old_id.and_then(|id| submodule_commit(&sub, id, should_stop));
    change.new = new_id.and_then(|id| submodule_commit(&sub, id, should_stop));
    if should_stop() {
        return cancelled();
    }
    if let (Some(old), Some(new), true, true) = (old_id, new_id, change.old.is_some(), change.new.is_some()) {
        if let Ok((ahead, behind)) = sub.graph_ahead_behind(new, old) {
            change.ahead = Some(ahead);
            change.behind = Some(behind);
        }
        // Even if the list fails, the counts and the diff can still be shown, so a failure only
        // leaves the list empty
        if let Ok((commits, truncated)) = submodule_log(&sub, old, new) {
            change.commits = commits;
            change.commits_truncated = truncated;
        }
        if should_stop() {
            return cancelled();
        }
        match submodule_diff(&sub, old, new, should_stop) {
            Ok((files, truncated)) => {
                change.files = files;
                change.diff_truncated = truncated;
            }
            Err(e) => change.diff_error = Some(e),
        }
        if should_stop() {
            return cancelled();
        }
    }
    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// A temporary repository for tests. Made unique by process ID + a counter.
    fn temp_repo(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dagscape_test_{}_{}_{}",
            label,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("git is installed");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn write(dir: &Path, name: &str, content: &str) {
        std::fs::write(dir.join(name), content).unwrap();
    }

    /// Two commits on main, one on feature, a merge into main, and one tag
    fn build_fixture(label: &str) -> PathBuf {
        let dir = temp_repo(label);
        git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, "a.txt", "one\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        write(&dir, "a.txt", "one\ntwo\n");
        git(&dir, &["commit", "-q", "-am", "second"]);
        git(&dir, &["checkout", "-q", "-b", "feature"]);
        write(&dir, "b.txt", "feature\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "feature work"]);
        git(&dir, &["checkout", "-q", "main"]);
        write(&dir, "a.txt", "one\ntwo\nthree\n");
        git(&dir, &["commit", "-q", "-am", "third"]);
        git(&dir, &["merge", "-q", "--no-ff", "-m", "merge feature", "feature"]);
        git(&dir, &["tag", "v1"]);
        dir
    }

    #[test]
    fn graph_lists_all_commits_with_refs_and_lanes() {
        let dir = build_fixture("graph");
        let repo = open(&dir).unwrap();
        let graph = load_graph(&repo, true).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(graph.rows.len(), 5);
        assert_eq!(graph.max_lanes, 2);
        let head = graph.head.unwrap();
        assert_eq!(head.name.as_deref(), Some("main"));
        assert!(!head.detached);

        let top = &graph.rows[0];
        assert_eq!(top.summary, "merge feature");
        assert_eq!(top.parents.len(), 2);
        let names: Vec<&str> = top.refs.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"main"));
        assert!(names.contains(&"v1"));
        assert!(top.refs.iter().any(|r| r.kind == RefKind::Branch && r.is_head));

        assert_eq!(graph.rows.last().unwrap().summary, "first");
        assert!(graph.rows.last().unwrap().segments.is_empty());
        assert_eq!(graph.refs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), vec!["feature", "main", "v1"]);
        assert_eq!(graph.index_by_oid[&top.oid], 0);
    }

    #[test]
    fn remote_refs_and_upstreams_carry_the_remote_and_branch() {
        let dir = build_fixture("tracking");
        git(&dir, &["remote", "add", "origin", "git@github.com:owner/app.git"]);
        git(&dir, &["remote", "add", "team/fork", "https://gitlab.com/team/app.git"]);
        git(&dir, &["update-ref", "refs/remotes/origin/topic/x", "feature"]);
        git(&dir, &["update-ref", "refs/remotes/team/fork/main", "main"]);
        git(&dir, &["branch", "--set-upstream-to=origin/topic/x", "feature"]);
        git(&dir, &["remote", "add", "mirror", "git@github.com:owner/mirror.git"]);
        git(&dir, &["config", "remote.mirror.fetch", "+refs/heads/*:refs/remotes/mirror/prefix/*"]);
        git(&dir, &["update-ref", "refs/remotes/mirror/prefix/release", "main"]);
        git(&dir, &["config", "branch.main.remote", "mirror"]);
        git(&dir, &["config", "branch.main.merge", "refs/heads/release"]);
        git(&dir, &["branch", "pushed", "main"]);
        git(&dir, &["update-ref", "refs/remotes/origin/pushed", "main"]);
        git(&dir, &["branch", "unpushed", "main"]);
        git(&dir, &["branch", "--track", "local-only", "main"]);
        git(&dir, &["branch", "both", "main"]);
        git(&dir, &["remote", "add", "gitlab", "https://gitlab.com/team/app.git"]);
        git(&dir, &["update-ref", "refs/remotes/gitlab/both", "main"]);
        git(&dir, &["update-ref", "refs/remotes/mirror/prefix/both", "main"]);
        let repo = open(&dir).unwrap();
        let graph = load_graph(&repo, true).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let web: Vec<(&str, Option<&str>)> =
            graph.remotes.iter().map(|r| (r.name.as_str(), r.web_url.as_deref())).collect();
        assert!(web.contains(&("origin", Some("https://github.com/owner/app"))));
        assert!(web.contains(&("team/fork", None)));

        let tracking = |name: &str| graph.refs.iter().find(|r| r.name == name).unwrap().tracking.clone();
        let t = |remote: &str, branch: &str| Some(Tracking { remote: remote.into(), branch: branch.into() });
        assert_eq!(tracking("feature"), t("origin", "topic/x"));
        assert_eq!(tracking("main"), t("mirror", "release"));
        assert_eq!(tracking("origin/topic/x"), t("origin", "topic/x"));
        assert_eq!(tracking("team/fork/main"), t("team/fork", "main"));
        assert_eq!(tracking("mirror/prefix/release"), t("mirror", "release"));
        assert_eq!(tracking("pushed"), t("origin", "pushed"));
        assert_eq!(tracking("unpushed"), None);
        assert_eq!(tracking("local-only"), None);
        assert_eq!(tracking("both"), t("mirror", "both"));
    }

    #[test]
    fn detail_and_file_diff_follow_the_first_parent() {
        let dir = build_fixture("detail");
        let repo = open(&dir).unwrap();
        let graph = load_graph(&repo, false).unwrap();
        let third = graph.rows.iter().find(|r| r.summary == "third").unwrap();

        let detail = commit_detail(&repo, &third.oid, None).unwrap();
        assert_eq!(detail.files.len(), 1);
        assert_eq!(detail.files[0].path, "a.txt");
        assert_eq!(detail.files[0].status, "M");
        assert_eq!((detail.files[0].additions, detail.files[0].deletions), (1, 0));
        assert_eq!(detail.author.name, "Tester");
        assert_eq!(detail.message.trim(), "third");

        let diff = file_diff(&repo, &third.oid, "a.txt", None, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!diff.binary);
        assert_eq!(diff.lines[0].kind, "hunk");
        let added: Vec<&str> = diff.lines.iter().filter(|l| l.kind == "add").map(|l| l.text.as_str()).collect();
        assert_eq!(added, vec!["three"]);
        assert_eq!(diff.lines.iter().filter(|l| l.kind == "ctx").count(), 2);
    }

    #[test]
    fn file_diff_matches_the_path_literally_not_as_a_glob() {
        let dir = temp_repo("glob");
        git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, "a.txt", "a\n");
        write(&dir, "[ab].txt", "bracket\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        write(&dir, "a.txt", "a\nchanged a\n");
        write(&dir, "[ab].txt", "bracket\nchanged bracket\n");
        git(&dir, &["commit", "-q", "-am", "second"]);
        let repo = open(&dir).unwrap();
        let graph = load_graph(&repo, false).unwrap();
        let second = &graph.rows[0];

        let diff = file_diff(&repo, &second.oid, "[ab].txt", None, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let added: Vec<&str> = diff.lines.iter().filter(|l| l.kind == "add").map(|l| l.text.as_str()).collect();
        assert_eq!(added, vec!["changed bracket"]);
    }

    #[test]
    fn search_matches_summary_author_and_oid_prefix() {
        let dir = build_fixture("search");
        let repo = open(&dir).unwrap();
        let graph = load_graph(&repo, false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(search(&graph, "FEATURE").len(), 2);
        assert_eq!(search(&graph, "tester").len(), 5);
        assert_eq!(search(&graph, &graph.rows[2].oid[..6]), vec![2]);
        assert!(search(&graph, "   ").is_empty());
    }

    #[test]
    fn opening_a_plain_directory_fails() {
        let dir = temp_repo("plain");
        let result = open(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_err());
    }

    #[test]
    fn file_info_reports_sizes_and_the_adding_commit() {
        let dir = build_fixture("file_info");
        let repo = open(&dir).unwrap();
        let first = git(&dir, &["rev-parse", "main~3"]);
        let third = git(&dir, &["rev-parse", "main~1"]);
        let feature = git(&dir, &["rev-parse", "feature"]);
        let merge = git(&dir, &["rev-parse", "main"]);

        let a = file_info(&repo, &third, "a.txt", None, &|| false).unwrap();
        assert_eq!(a.new.as_ref().unwrap().size, "one\ntwo\nthree\n".len() as u64);
        assert_eq!(a.old.as_ref().unwrap().size, "one\ntwo\n".len() as u64);
        assert_eq!(a.added.unwrap().oid, first);
        assert_eq!(a.modified.oid, third);

        // b.txt came in with the merge, so it is not in the first parent and old is None; the
        // commit that added it is on feature
        let b = file_info(&repo, &merge, "b.txt", None, &|| false).unwrap();
        assert!(b.old.is_none());
        assert_eq!(b.added.unwrap().oid, feature);

        // A deletion is traced back from the parent, by the old path
        git(&dir, &["rm", "-q", "a.txt"]);
        git(&dir, &["commit", "-q", "-m", "remove a"]);
        let removed = git(&dir, &["rev-parse", "main"]);
        let gone = file_info(&repo, &removed, "a.txt", None, &|| false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(gone.new.is_none());
        assert!(gone.old.is_some());
        assert_eq!(gone.added.unwrap().oid, first);
    }

    #[test]
    fn blob_bytes_reads_either_side() {
        let dir = build_fixture("blob_bytes");
        let repo = open(&dir).unwrap();
        let third = git(&dir, &["rev-parse", "main~1"]);
        let new = blob_bytes(&repo, &third, "a.txt", None, None, "new").unwrap();
        let old = blob_bytes(&repo, &third, "a.txt", None, None, "old").unwrap();
        let missing = blob_bytes(&repo, &third, "b.txt", None, None, "new");
        let bad_side = blob_bytes(&repo, &third, "a.txt", None, None, "both");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(new, b"one\ntwo\nthree\n");
        assert_eq!(old, b"one\ntwo\n");
        assert!(missing.is_err());
        assert!(bad_side.is_err());
    }

    /// Two tags on branches that split: a modification, an edited rename, an addition, a deletion
    /// and a binary file
    #[test]
    fn comparing_two_tags_matches_git_diff() {
        let dir = temp_repo("compare");
        let body: String = (0..40).map(|i| format!("line {i}\n")).collect();
        git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, "a.txt", "one\ntwo\n");
        write(&dir, "moved.txt", &body);
        write(&dir, "gone.txt", "gone\n");
        write(&dir, "image.png", "\0old");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        git(&dir, &["checkout", "-q", "-b", "side"]);
        write(&dir, "a.txt", "one\nside\n");
        write(&dir, "side.txt", "only on side\n");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "side work"]);
        git(&dir, &["tag", "-a", "v1", "-m", "v1"]);
        git(&dir, &["checkout", "-q", "main"]);
        git(&dir, &["mv", "moved.txt", "renamed.txt"]);
        write(&dir, "renamed.txt", &body.replace("line 20\n", "line twenty\n"));
        git(&dir, &["rm", "-q", "gone.txt"]);
        write(&dir, "image.png", "\0new");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "main work"]);
        git(&dir, &["tag", "v2"]);
        let repo = open(&dir).unwrap();
        let v1 = git(&dir, &["rev-parse", "v1^{commit}"]);
        let v2 = git(&dir, &["rev-parse", "v2"]);

        for (from, to) in [(&v1, &v2), (&v2, &v1)] {
            let detail = commit_detail(&repo, to, Some(from)).unwrap();
            assert_eq!(&detail.oid, to);
            assert_eq!(&detail.base.as_ref().unwrap().oid, from);

            // --name-status: "M\tpath" or "R097\told\tnew"
            let mut ours: Vec<String> = detail
                .files
                .iter()
                .map(|f| match &f.old_path {
                    Some(old) => format!("{}\t{old}\t{}", f.status, f.path),
                    None => format!("{}\t{}", f.status, f.path),
                })
                .collect();
            let mut theirs: Vec<String> = git(&dir, &["diff", "--name-status", "-M", from, to])
                .lines()
                .map(|l| {
                    let (status, paths) = l.split_once('\t').unwrap();
                    format!("{}\t{paths}", &status[..1])
                })
                .collect();
            ours.sort();
            theirs.sort();
            assert_eq!(ours, theirs);
            assert!(ours.iter().any(|l| l.starts_with('R')), "{ours:?}");

            for f in &detail.files {
                let ours = file_diff(&repo, to, &f.path, f.old_path.as_deref(), Some(from)).unwrap();
                assert_eq!(ours.binary, f.path == "image.png");
                assert_eq!(ours.lines.iter().filter(|l| l.kind == "add").count(), f.additions);
                assert_eq!(ours.lines.iter().filter(|l| l.kind == "del").count(), f.deletions);
                let ours: Vec<String> = ours
                    .lines
                    .iter()
                    .map(|l| match l.kind {
                        "add" => format!("+{}", l.text),
                        "del" => format!("-{}", l.text),
                        "ctx" => format!(" {}", l.text),
                        _ => l.text.clone(),
                    })
                    .collect();
                let mut args = vec!["diff", "-M", from, to, "--", &f.path];
                args.extend(f.old_path.as_deref());
                let patch = git(&dir, &args);
                let theirs: Vec<&str> = patch.lines().skip_while(|l| !l.starts_with("@@")).collect();
                assert_eq!(ours, theirs, "{}", f.path);
            }
        }

        let blob = |side| blob_bytes(&repo, &v2, "image.png", None, Some(&v1), side).unwrap();
        assert_eq!(blob("old"), b"\0old");
        assert_eq!(blob("new"), b"\0new");
        let old = blob_bytes(&repo, &v2, "renamed.txt", Some("moved.txt"), Some(&v1), "old").unwrap();
        assert_eq!(old, body.as_bytes());
        // A base that cannot be read keeps the header
        let unreadable = commit_detail(&repo, &v2, Some(&"0".repeat(40))).unwrap();
        assert!(unreadable.diff_error.is_some());
        assert_eq!(unreadable.base.unwrap().time, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_changed_its_type_is_one_entry_with_its_own_diff() {
        let dir = temp_repo("typechange");
        git(&dir, &["init", "-q", "-b", "main"]);
        write(&dir, "link", "a file\n");
        write(&dir, "pkg", "a file too\n");
        let body: String = (0..40).map(|i| format!("line {i}\n")).collect();
        write(&dir, "moved", &body);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "files"]);
        std::fs::remove_file(dir.join("link")).unwrap();
        std::os::unix::fs::symlink("target", dir.join("link")).unwrap();
        std::fs::remove_file(dir.join("pkg")).unwrap();
        std::fs::create_dir(dir.join("pkg")).unwrap();
        write(&dir, "pkg/a.txt", "inside\n");
        git(&dir, &["mv", "moved", "renamed"]);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "types"]);
        let repo = open(&dir).unwrap();
        let head = git(&dir, &["rev-parse", "HEAD"]);

        let files = commit_detail(&repo, &head, None).unwrap().files;
        let entries: Vec<_> = files.iter().map(|f| (f.status.as_str(), f.path.as_str())).collect();
        let texts = |path: &str| -> Vec<(&str, String)> {
            let lines = file_diff(&repo, &head, path, None, None).unwrap().lines;
            lines.into_iter().filter(|l| l.kind != "hunk").map(|l| (l.kind, l.text)).collect()
        };
        assert_eq!(entries, [("T", "link"), ("D", "pkg"), ("A", "pkg/a.txt"), ("R", "renamed")]);
        assert_eq!((files[0].additions, files[0].deletions), (1, 1));
        assert_eq!(texts("link"), [("del", "a file".to_string()), ("add", "target".to_string())]);
        assert_eq!(texts("pkg"), [("del", "a file too".to_string())]);
        assert_eq!(texts("pkg/a.txt"), [("add", "inside".to_string())]);

        // Files that left a directory, one of them for the path the directory had
        git(&dir, &["rm", "-q", "-r", "pkg"]);
        write(&dir, "pkg", "inside\n");
        write(&dir, "a.txt", "inside\n");
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "out of the directory"]);
        let out = git(&dir, &["rev-parse", "HEAD"]);
        for f in commit_detail(&repo, &out, None).unwrap().files {
            let diff = file_diff(&repo, &out, &f.path, f.old_path.as_deref(), None).unwrap();
            assert_eq!(diff.lines.iter().filter(|l| l.kind == "add").count(), f.additions, "{f:?}");
        }

        // Another file moved onto the symlink's path, and a new one at the place it left
        std::fs::remove_file(dir.join("link")).unwrap();
        std::fs::rename(dir.join("renamed"), dir.join("link")).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "over the link"]);
        let onto = git(&dir, &["rev-parse", "HEAD"]);
        git(&dir, &["mv", "link", "back"]);
        std::os::unix::fs::symlink("target", dir.join("link")).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "and back"]);
        let back = git(&dir, &["rev-parse", "HEAD"]);
        // Both ends of a move are of another type than before
        write(&dir, "x", &body);
        std::os::unix::fs::symlink("target", dir.join("y")).unwrap();
        write(&dir, "sub", &body.replace("line 3\n", "line three\n"));
        // Equal files, one of them below the old path of the other's rename
        write(&dir, "other", "same\n");
        write(&dir, "src", "same\n");
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "before the swap"]);
        std::fs::remove_file(dir.join("y")).unwrap();
        std::fs::rename(dir.join("x"), dir.join("y")).unwrap();
        std::os::unix::fs::symlink("target", dir.join("x")).unwrap();
        std::fs::remove_file(dir.join("sub")).unwrap();
        std::fs::remove_file(dir.join("other")).unwrap();
        std::fs::remove_file(dir.join("src")).unwrap();
        std::fs::create_dir(dir.join("src")).unwrap();
        write(&dir, "src/sub", "same\n");
        write(&dir, "z.txt", "same\n");
        git(&dir, &["add", "-A"]);
        git(&dir, &["update-index", "--add", "--cacheinfo", &format!("160000,{back},sub")]);
        git(&dir, &["commit", "-q", "-m", "swapped"]);
        let swapped = git(&dir, &["rev-parse", "HEAD"]);
        let files = commit_detail(&repo, &swapped, None).unwrap().files;
        assert!(files.iter().any(|f| f.path == "sub" && f.status == "T" && f.submodule));
        for f in files.iter().filter(|f| f.status == "R") {
            let diff = file_diff(&repo, &swapped, &f.path, f.old_path.as_deref(), None).unwrap();
            assert!(diff.lines.is_empty(), "{f:?}");
        }

        write(&dir, "image.png", "\0binary");
        git(&dir, &["add", "image.png"]);
        git(&dir, &["commit", "-q", "-m", "an image"]);
        git(&dir, &["mv", "image.png", "photo.png"]);
        git(&dir, &["commit", "-q", "-m", "moved unchanged"]);
        let moved = git(&dir, &["rev-parse", "HEAD"]);
        let diff = file_diff(&repo, &moved, "photo.png", Some("image.png"), None).unwrap();
        assert!(diff.binary && diff.lines.is_empty());

        for oid in [&onto, &back, &swapped] {
            let mut ours: Vec<String> = commit_detail(&repo, oid, None)
                .unwrap()
                .files
                .iter()
                .map(|f| {
                    let from = f.old_path.as_ref().map_or(String::new(), |p| format!("{p} => "));
                    format!("{}\t{}\t{from}{}", f.additions, f.deletions, f.path)
                })
                .collect();
            let parent = format!("{oid}^");
            let mut theirs: Vec<String> = git(&dir, &["diff", "-M", "--numstat", &parent, oid])
                .lines()
                .map(str::to_string)
                .collect();
            ours.sort();
            theirs.sort();
            assert_eq!(ours, theirs);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_merge_can_be_compared_with_its_second_parent() {
        let dir = build_fixture("compare_merge");
        let repo = open(&dir).unwrap();
        let merge = git(&dir, &["rev-parse", "v1"]);
        let second = git(&dir, &["rev-parse", "v1^2"]);
        let paths = |base: Option<&str>| -> Vec<String> {
            commit_detail(&repo, &merge, base).unwrap().files.into_iter().map(|f| f.path).collect()
        };
        assert_eq!(paths(None), ["b.txt"]);
        assert_eq!(paths(Some(&second)), ["a.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_info_stops_when_asked() {
        let dir = build_fixture("file_info_stop");
        let repo = open(&dir).unwrap();
        let head = git(&dir, &["rev-parse", "main"]);
        let result = file_info(&repo, &head, "a.txt", None, &|| true);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_err());
    }

    /// lib (the submodule's source) and a parent repository that has it at `vendor/lib`.
    /// The parent has two commits: "add the submodule" and "advance it by 2 commits". Returns
    /// (parent, before advancing, after advancing)
    fn build_submodule_fixture(label: &str) -> (PathBuf, String, String) {
        let lib = temp_repo(&format!("{label}_lib"));
        git(&lib, &["init", "-q", "-b", "main"]);
        write(&lib, "lib.txt", "one\n");
        git(&lib, &["add", "."]);
        git(&lib, &["commit", "-q", "-m", "lib first"]);
        let old = git(&lib, &["rev-parse", "HEAD"]);

        let dir = temp_repo(label);
        git(&dir, &["init", "-q", "-b", "main"]);
        git(
            &dir,
            &["-c", "protocol.file.allow=always", "submodule", "-q", "add", lib.to_str().unwrap(), "vendor/lib"],
        );
        git(&dir, &["commit", "-q", "-m", "add submodule"]);

        let sub = dir.join("vendor/lib");
        write(&sub, "lib.txt", "one\ntwo\n");
        git(&sub, &["commit", "-q", "-am", "lib second"]);
        write(&sub, "new.txt", "new\n");
        git(&sub, &["add", "."]);
        git(&sub, &["commit", "-q", "-m", "lib third"]);
        git(&sub, &["tag", "lib-v2"]);
        let new = git(&sub, &["rev-parse", "HEAD"]);
        git(&dir, &["commit", "-q", "-am", "bump submodule"]);
        (dir, old, new)
    }

    #[test]
    fn submodule_change_reports_commits_and_diff() {
        let (dir, old, new) = build_submodule_fixture("submodule");
        let repo = open(&dir).unwrap();
        let head = git(&dir, &["rev-parse", "HEAD"]);

        let detail = commit_detail(&repo, &head, None).unwrap();
        assert_eq!(detail.files.len(), 1);
        assert!(detail.files[0].submodule);
        assert_eq!(detail.files[0].path, "vendor/lib");

        let change = submodule_change(&repo, &head, "vendor/lib", None, &|| false).unwrap();
        assert_eq!(change.old_oid.as_deref(), Some(old.as_str()));
        assert_eq!(change.new_oid.as_deref(), Some(new.as_str()));
        assert!(change.repo_path.as_deref().unwrap().ends_with("lib"));
        assert_eq!((change.ahead, change.behind), (Some(2), Some(0)));
        let summaries: Vec<&str> = change.commits.iter().map(|c| c.summary.as_str()).collect();
        assert_eq!(summaries, ["lib third", "lib second"]);
        assert!(!change.commits_truncated);

        let new_commit = change.new.unwrap();
        assert_eq!(new_commit.message.trim(), "lib third");
        assert_eq!(new_commit.author.email, "tester@example.com");
        assert!(new_commit.refs.iter().any(|r| r.name == "lib-v2" && r.kind == RefKind::Tag));
        let old_commit = change.old.unwrap();
        assert_eq!(old_commit.message.trim(), "lib first");
        // The old commit is not a tip, but the branch it advanced to contains it
        assert!(old_commit.refs.iter().all(|r| r.kind != RefKind::Tag));
        assert!(!old_commit.contained_in.is_empty());

        let paths: Vec<&str> = change.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["lib.txt", "new.txt"]);
        assert_eq!((change.files[0].additions, change.files[0].deletions), (1, 0));
        assert_eq!(change.files[1].status, "A");
        assert!(change.files[0].lines.iter().any(|l| l.kind == "add" && l.text == "two"));
        assert!(!change.diff_truncated);
        assert!(change.diff_error.is_none());
    }

    #[test]
    fn submodule_change_for_an_added_submodule_has_no_old_side() {
        let (dir, old, _) = build_submodule_fixture("submodule_added");
        let repo = open(&dir).unwrap();
        let added = git(&dir, &["rev-parse", "HEAD~1"]);
        let change = submodule_change(&repo, &added, "vendor/lib", None, &|| false).unwrap();
        assert_eq!(change.old_oid, None);
        assert_eq!(change.new_oid.as_deref(), Some(old.as_str()));
        assert!(change.old.is_none());
        assert_eq!(change.new.unwrap().message.trim(), "lib first");
        // When the submodule is added, neither the diff (= every file of the submodule) nor the
        // commit list (= the whole history) is shown
        assert!(change.commits.is_empty() && change.files.is_empty());
    }

    #[test]
    fn submodule_change_falls_back_to_hashes_without_a_checkout() {
        let (dir, old, new) = build_submodule_fixture("submodule_bare");
        // A clone that has not initialized the submodule
        let clone = temp_repo("submodule_clone");
        git(&clone, &["clone", "-q", dir.to_str().unwrap(), "."]);
        let repo = open(&clone).unwrap();
        let head = git(&clone, &["rev-parse", "HEAD"]);
        let change = submodule_change(&repo, &head, "vendor/lib", None, &|| false).unwrap();
        assert_eq!(change.old_oid.as_deref(), Some(old.as_str()));
        assert_eq!(change.new_oid.as_deref(), Some(new.as_str()));
        assert!(change.repo_path.is_none());
        assert!(change.old.is_none() && change.new.is_none());
        assert!(change.files.is_empty());
    }

    #[test]
    fn submodule_change_rejects_ordinary_files() {
        let dir = build_fixture("submodule_plain");
        let repo = open(&dir).unwrap();
        let head = git(&dir, &["rev-parse", "HEAD"]);
        assert!(submodule_change(&repo, &head, "a.txt", None, &|| false).is_err());
        assert!(!commit_detail(&repo, &head, None).unwrap().files.iter().any(|f| f.submodule));
    }

    #[test]
    fn submodule_name_is_read_from_gitmodules() {
        let text = "[submodule \"libs/renamed\"]\n\tpath = vendor/lib\n\turl = ../lib.git\n[submodule \"other\"]\n  path=other/dir\n";
        assert_eq!(submodule_name(text, "vendor/lib").as_deref(), Some("libs/renamed"));
        assert_eq!(submodule_name(text, "other/dir").as_deref(), Some("other"));
        assert_eq!(submodule_name(text, "missing"), None);
        // How git config files are written: end-of-line comments, quotes, escapes, upper-case keys
        let text = "[submodule \"a \\\"b\\\"\"] ; note\n\tPath = \"dir with space\" # here\n[core]\n\tpath = x\n[submodule \"c\"]\n\tpath = plain ; trailing\n";
        assert_eq!(submodule_name(text, "dir with space").as_deref(), Some("a \"b\""));
        assert_eq!(submodule_name(text, "plain").as_deref(), Some("c"));
        assert_eq!(submodule_name(text, "x"), None);
        assert_eq!(config_value(" a\\tb  "), "a\tb");
        assert_eq!(config_value("\"keep  \"  "), "keep  ");
    }

    #[test]
    fn submodule_paths_must_stay_inside_the_repository() {
        assert!(is_plain_relative("vendor/lib"));
        for path in ["", "../lib", "vendor/../../lib", "/etc", "./lib"] {
            assert!(!is_plain_relative(path), "{path}");
        }
    }

    #[test]
    fn a_removed_submodule_is_read_from_the_module_cache() {
        let (dir, _, new) = build_submodule_fixture("submodule_removed");
        // Move it so its name and path differ, then remove it. .git/modules keeps it under the name
        // (vendor/lib)
        git(&dir, &["mv", "vendor/lib", "third_party"]);
        git(&dir, &["commit", "-q", "-m", "move submodule"]);
        git(&dir, &["rm", "-q", "third_party"]);
        git(&dir, &["commit", "-q", "-m", "remove submodule"]);
        let repo = open(&dir).unwrap();
        let head = git(&dir, &["rev-parse", "HEAD"]);

        let change = submodule_change(&repo, &head, "third_party", None, &|| false).unwrap();
        assert_eq!(change.old_oid.as_deref(), Some(new.as_str()));
        assert_eq!(change.new_oid, None);
        assert_eq!(change.old.unwrap().message.trim(), "lib third");
        // The location is the git dir itself, not the guessed work tree (= inside the parent
        // repository)
        let location = submodule_location(&repo, &head, "third_party", None).unwrap();
        assert!(location.ends_with("modules/vendor/lib"), "{}", location.display());
        assert_eq!(change.repo_path.as_deref(), location.to_str());
        // The new window opens that location through the normal entry point (open). core.worktree
        // still points at the removed third_party
        let reopened = open(&location).unwrap();
        assert_eq!(display_path(&reopened), location);
        let graph = load_graph(&reopened, true).unwrap();
        assert_eq!(graph.rows[0].summary, "lib third");
        assert!(reopen(reopened.path()).is_ok());
    }

    #[test]
    fn submodule_change_stops_when_asked() {
        let (dir, _, _) = build_submodule_fixture("submodule_stop");
        let repo = open(&dir).unwrap();
        let head = git(&dir, &["rev-parse", "HEAD"]);
        assert_eq!(
            submodule_change(&repo, &head, "vendor/lib", None, &|| true).unwrap_err(),
            "Cancelled"
        );
    }
}
