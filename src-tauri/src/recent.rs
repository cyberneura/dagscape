//! File > Open Recent and Close Repository. The frontend owns the list (settings.json) and sends it
//! here whenever it changes; a chosen item goes back to it as a "menu" event.

use std::path::Path;
use std::sync::Mutex;

use tauri::menu::{MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Manager, Runtime};

const MENU_CLOSE: &str = "close-repo";
const MENU_CLEAR: &str = "clear-recent";
/// Followed by the path. Not an index: the list may have changed by the time the choice arrives
const MENU_RECENT_PREFIX: &str = "open-recent:";

struct RecentMenu<R: Runtime> {
    recent: Submenu<R>,
    close: MenuItem<R>,
}

pub fn is_menu_id(id: &str) -> bool {
    matches!(id, MENU_CLOSE | MENU_CLEAR) || id.starts_with(MENU_RECENT_PREFIX)
}

/// Open Recent (empty until the frontend sends the list) and Close Repository, kept for `update_menu`
pub fn menu_items<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<(Submenu<R>, MenuItem<R>)> {
    let recent = Submenu::new(app, "Open Recent", true)?;
    fill(app, &recent, &[])?;
    let close = MenuItem::with_id(app, MENU_CLOSE, "Close Repository", false, None::<&str>)?;
    app.manage(Mutex::new(RecentMenu {
        recent: recent.clone(),
        close: close.clone(),
    }));
    Ok((recent, close))
}

pub fn update_menu<R: Runtime>(app: &AppHandle<R>, paths: &[String], repo_open: bool) -> tauri::Result<()> {
    let Some(menu) = app.try_state::<Mutex<RecentMenu<R>>>() else { return Ok(()) };
    // Held while rebuilding, so two updates do not interleave their items
    let menu = menu.lock().unwrap_or_else(|e| e.into_inner());
    menu.close.set_enabled(repo_open)?;
    fill(app, &menu.recent, paths)
}

fn fill<R: Runtime>(app: &AppHandle<R>, menu: &Submenu<R>, paths: &[String]) -> tauri::Result<()> {
    while menu.remove_at(0)?.is_some() {}
    for (path, label) in paths.iter().zip(labels(paths)) {
        // A single & marks a mnemonic
        let text = label.replace('&', "&&");
        menu.append(&MenuItem::with_id(app, format!("{MENU_RECENT_PREFIX}{path}"), text, true, None::<&str>)?)?;
    }
    if !paths.is_empty() {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }
    menu.append(&MenuItem::with_id(app, MENU_CLEAR, "Clear Menu", !paths.is_empty(), None::<&str>)?)
}

/// The folder name, followed by its parent's path when another entry has the same name
fn labels(paths: &[String]) -> Vec<String> {
    let name = |path: &String| {
        Path::new(path)
            .file_name()
            .map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned())
    };
    let names: Vec<String> = paths.iter().map(name).collect();
    names
        .iter()
        .zip(paths)
        .map(|(name, path)| {
            let shared = names.iter().filter(|other| other.to_lowercase() == name.to_lowercase()).count() > 1;
            match Path::new(path).parent() {
                Some(parent) if shared => format!("{name} — {}", parent.display()),
                _ => name.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels_of(paths: &[&str]) -> Vec<String> {
        labels(&paths.iter().map(|p| p.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn labels_show_the_parent_only_for_shared_names() {
        assert_eq!(
            labels_of(&["/work/app", "/home/me/lib", "/home/me/app"]),
            ["app — /work", "lib", "app — /home/me"]
        );
        assert_eq!(labels_of(&["/"]), ["/"]);
    }

    #[test]
    fn menu_ids_are_told_apart_from_the_other_items() {
        assert!(is_menu_id("open-recent:/work/app"));
        assert!(is_menu_id("clear-recent"));
        assert!(is_menu_id("close-repo"));
        assert!(!is_menu_id("open-repo"));
    }
}
