//! Watches the refs under .git, so the frontend can be told ("repo-changed") to reload.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use git2::Repository;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

pub const EVENT: &str = "repo-changed";

/// Merges a burst of file operations (a commit writes HEAD / refs / ORIG_HEAD in a row) into one
const DEBOUNCE: Duration = Duration::from_millis(400);

/// Calls on_change after each burst of changes, until it returns false. Dropping the returned
/// watcher stops watching and ends the notification thread.
pub fn watch(
    repo: &Repository,
    on_change: impl Fn() -> bool + Send + 'static,
) -> Result<RecommendedWatcher, String> {
    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher = notify::recommended_watcher(tx).map_err(|e| e.to_string())?;

    // In a worktree, HEAD is in that worktree's gitdir and refs are in the shared commondir
    let gitdir = repo.path().to_path_buf();
    let common = repo.commondir().to_path_buf();
    watcher
        .watch(&gitdir, RecursiveMode::NonRecursive)
        .map_err(|e| e.to_string())?;
    if common != gitdir {
        watcher
            .watch(&common, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;
    }
    let refs = common.join("refs");
    if refs.is_dir() {
        watcher
            .watch(&refs, RecursiveMode::Recursive)
            .map_err(|e| e.to_string())?;
    }

    std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            if !is_relevant(&event) {
                continue;
            }
            let deadline = Instant::now() + DEBOUNCE;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match rx.recv_timeout(remaining) {
                    Ok(_) => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if !on_change() {
                return;
            }
        }
    });

    Ok(watcher)
}

fn is_relevant(event: &notify::Result<Event>) -> bool {
    let Ok(event) = event else { return false };
    event.paths.iter().any(|p| is_relevant_path(p))
}

fn is_relevant_path(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.ends_with(".lock") {
        return false;
    }
    if matches!(name, "HEAD" | "packed-refs" | "ORIG_HEAD") {
        return true;
    }
    path.components()
        .any(|c| c.as_os_str() == "refs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_watcher_ends_the_notifications() {
        let dir = std::env::temp_dir().join(format!("dagscape-watcher-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Repository::init(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        let watcher = watch(&repo, move || tx.send(()).is_ok()).unwrap();
        let branch = repo.path().join("refs").join("heads").join("x");

        std::fs::write(&branch, "1").unwrap();
        rx.recv_timeout(Duration::from_secs(20)).expect("a change is reported");

        drop(watcher);
        // The thread drops on_change (and tx with it) when it ends
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut result = Ok(());
        while result.is_ok() {
            result = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
        assert_eq!(result, Err(mpsc::RecvTimeoutError::Disconnected));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_ref_related_paths_are_relevant() {
        assert!(is_relevant_path(Path::new("/r/.git/HEAD")));
        assert!(is_relevant_path(Path::new("/r/.git/packed-refs")));
        assert!(is_relevant_path(Path::new("/r/.git/refs/heads/main")));
        assert!(is_relevant_path(Path::new("/r/.git/refs/remotes/origin/main")));
        assert!(!is_relevant_path(Path::new("/r/.git/refs/heads/main.lock")));
        assert!(!is_relevant_path(Path::new("/r/.git/index")));
        assert!(!is_relevant_path(Path::new("/r/.git/objects/ab/cdef")));
        assert!(!is_relevant_path(Path::new("/r/.git/COMMIT_EDITMSG")));
    }
}
