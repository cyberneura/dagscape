mod cli;
mod github;
mod graph;
#[cfg(test)]
mod notices_tests;
#[cfg(target_os = "macos")]
mod quit;
mod recent;
mod repo;
mod update;
mod watcher;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;
use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, WebviewUrl, WebviewWindowBuilder};

use repo::{CommitDetail, FileDiff, FileInfo, Graph, HeadInfo, RefInfo, RemoteInfo, Row, SubmoduleChange};

struct Session {
    repo: git2::Repository,
    graph: Graph,
    include_remotes: bool,
    /// Only held: dropping it stops the watching
    _watcher: notify::RecommendedWatcher,
}

#[derive(Default)]
struct AppState {
    session: Mutex<Option<Session>>,
    /// Path given on the command line. The frontend fetches it once at startup
    initial_path: Mutex<Option<String>>,
    /// Ticket for open_repo. If B is opened while a large repository A is loading and A finishes
    /// later, A must not overwrite B, so only the newest ticket is taken
    open_ticket: AtomicU64,
    /// Ticket for get_file_info. When files are selected one after another, the older requests'
    /// history walks stop midway
    file_info_ticket: Arc<AtomicU64>,
    /// Ticket for get_submodule_change. Likewise, the older requests' ancestry checks and diffs
    /// stop midway
    submodule_ticket: Arc<AtomicU64>,
    installed_ticket: AtomicU64,
}

#[derive(Serialize)]
struct RepoSummary {
    path: String,
    name: String,
    total: usize,
    max_lanes: usize,
    refs: Vec<RefInfo>,
    head: Option<HeadInfo>,
    remotes: Vec<RemoteInfo>,
    include_remotes: bool,
    load_ms: u128,
}

fn summarize(repo: &git2::Repository, graph: &Graph, include_remotes: bool, started: Instant) -> RepoSummary {
    let path = repo::display_path(repo);
    RepoSummary {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned()),
        path: path.to_string_lossy().into_owned(),
        total: graph.rows.len(),
        max_lanes: graph.max_lanes,
        refs: graph.refs.clone(),
        head: graph.head.clone(),
        remotes: graph.remotes.clone(),
        include_remotes,
        load_ms: started.elapsed().as_millis(),
    }
}

fn lock_session(state: &AppState) -> std::sync::MutexGuard<'_, Option<Session>> {
    // Nothing panics while holding it, so ignore poisoning and go on
    state.session.lock().unwrap_or_else(|e| e.into_inner())
}

/// The open repository, as a path that open_repo / `dagscape <path>` can open again
pub(crate) fn open_repo_path<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let state = app.try_state::<AppState>()?;
    let guard = lock_session(&state);
    guard.as_ref().map(|session| repo::display_path(&session.repo))
}

#[tauri::command]
async fn open_repo(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    include_remotes: bool,
) -> Result<RepoSummary, String> {
    let started = Instant::now();
    let ticket = state.open_ticket.fetch_add(1, Ordering::SeqCst) + 1;
    let repository = repo::open(Path::new(&path))?;
    let graph = repo::load_graph(&repository, include_remotes)?;
    let watcher = watcher::watch(&repository, move || app.emit(watcher::EVENT, ()).is_ok())?;
    let summary = summarize(&repository, &graph, include_remotes, started);
    let mut guard = lock_session(&state);
    if ticket < state.installed_ticket.load(Ordering::SeqCst) {
        return Err("Superseded by a newer open request".to_string());
    }
    state.installed_ticket.store(ticket, Ordering::SeqCst);
    *guard = Some(Session {
        repo: repository,
        graph,
        include_remotes,
        _watcher: watcher,
    });
    Ok(summary)
}

#[tauri::command]
async fn reload_repo(
    state: State<'_, AppState>,
    include_remotes: Option<bool>,
) -> Result<RepoSummary, String> {
    let started = Instant::now();
    let mut guard = lock_session(&state);
    let session = guard.as_mut().ok_or("No repository is open")?;
    let include_remotes = include_remotes.unwrap_or(session.include_remotes);
    session.graph = repo::load_graph(&session.repo, include_remotes)?;
    session.include_remotes = include_remotes;
    Ok(summarize(&session.repo, &session.graph, include_remotes, started))
}

#[tauri::command]
async fn close_repo(state: State<'_, AppState>) -> Result<(), String> {
    // Takes a ticket like open_repo, so an open still loading does not come back after the close
    let ticket = state.open_ticket.fetch_add(1, Ordering::SeqCst) + 1;
    let mut guard = lock_session(&state);
    if ticket < state.installed_ticket.load(Ordering::SeqCst) {
        return Ok(());
    }
    state.installed_ticket.store(ticket, Ordering::SeqCst);
    // The watcher goes with the session, so the closed repository sends no more events
    *guard = None;
    Ok(())
}

/// Brings File > Open Recent and Close Repository in line with the frontend, which owns the recent
/// list (settings.json)
#[tauri::command]
async fn update_file_menu(app: AppHandle, recent: Vec<String>, repo_open: bool) -> Result<(), String> {
    recent::update_menu(&app, &recent, repo_open).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_rows(state: State<'_, AppState>, start: usize, end: usize) -> Result<Vec<Row>, String> {
    let guard = lock_session(&state);
    let session = guard.as_ref().ok_or("No repository is open")?;
    let rows = &session.graph.rows;
    let end = end.min(rows.len());
    let start = start.min(end);
    Ok(rows[start..end].to_vec())
}

/// With a base, the changes between the two commits. These can be far apart, so like get_file_info
/// it reads with another handle on another thread
#[tauri::command]
async fn get_commit(
    state: State<'_, AppState>,
    oid: String,
    base: Option<String>,
) -> Result<CommitDetail, String> {
    if let Some(base) = base {
        let git_dir = session_git_dir(&state)?;
        return tauri::async_runtime::spawn_blocking(move || {
            repo::commit_detail(&repo::reopen(&git_dir)?, &oid, Some(&base))
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    let guard = lock_session(&state);
    let session = guard.as_ref().ok_or("No repository is open")?;
    repo::commit_detail(&session.repo, &oid, None)
}

#[tauri::command]
async fn get_file_diff(
    state: State<'_, AppState>,
    oid: String,
    path: String,
    old_path: Option<String>,
    base: Option<String>,
) -> Result<FileDiff, String> {
    // Like get_commit
    if let Some(base) = base {
        let git_dir = session_git_dir(&state)?;
        return tauri::async_runtime::spawn_blocking(move || {
            repo::file_diff(&repo::reopen(&git_dir)?, &oid, &path, old_path.as_deref(), Some(&base))
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    let guard = lock_session(&state);
    let session = guard.as_ref().ok_or("No repository is open")?;
    repo::file_diff(&session.repo, &oid, &path, old_path.as_deref(), None)
}

/// File information shown above the diff pane. Finding the commit that added the file walks the
/// history, so instead of holding the session lock (that would stall scrolling the list) it opens
/// another handle and reads on another thread
#[tauri::command]
async fn get_file_info(
    state: State<'_, AppState>,
    oid: String,
    path: String,
    old_path: Option<String>,
) -> Result<FileInfo, String> {
    let git_dir = session_git_dir(&state)?;
    let latest = state.file_info_ticket.clone();
    let ticket = latest.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo::reopen(&git_dir)?;
        let superseded = || latest.load(Ordering::SeqCst) != ticket;
        repo::file_info(&repo, &oid, &path, old_path.as_deref(), &superseded)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The open repository's .git. Heavy reads open it again as another handle and run without holding
/// the session lock
fn session_git_dir(state: &AppState) -> Result<std::path::PathBuf, String> {
    let guard = lock_session(state);
    Ok(guard.as_ref().ok_or("No repository is open")?.repo.path().to_path_buf())
}

/// Blob contents for the preview, passed to the webview as an ArrayBuffer, not a JSON number array.
/// It inflates and copies up to 64 MiB, so like get_file_info it reads with another handle on
/// another thread
#[tauri::command]
async fn get_blob(
    state: State<'_, AppState>,
    oid: String,
    path: String,
    old_path: Option<String>,
    base: Option<String>,
    side: String,
) -> Result<tauri::ipc::Response, String> {
    let git_dir = session_git_dir(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo::reopen(&git_dir)?;
        repo::blob_bytes(&repo, &oid, &path, old_path.as_deref(), base.as_deref(), &side)
    })
    .await
    .map_err(|e| e.to_string())?
    .map(tauri::ipc::Response::new)
}

/// The submodule side of a commit that moved a submodule (old / new commit, the commits between,
/// the diff). It runs per-branch ancestry checks and a tree diff, so like get_file_info it reads
/// with another handle on another thread, and stops the older request midway when the next one
/// comes
#[tauri::command]
async fn get_submodule_change(
    state: State<'_, AppState>,
    oid: String,
    path: String,
    old_path: Option<String>,
) -> Result<SubmoduleChange, String> {
    let git_dir = session_git_dir(&state)?;
    let latest = state.submodule_ticket.clone();
    let ticket = latest.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo::reopen(&git_dir)?;
        let superseded = || latest.load(Ordering::SeqCst) != ticket;
        repo::submodule_change(&repo, &oid, &path, old_path.as_deref(), &superseded)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Opens the submodule at path, moved by commit oid, in a new Dagscape window (another process).
/// One process opens one repository, so it starts the app the same way as the `dagscape` command.
/// Because it starts a process, it takes no arbitrary path from the webview (the target is looked
/// up again from the open repository) and windows other than main (Third-Party Licenses) may not
/// call it
#[tauri::command]
async fn open_submodule_window(
    window: tauri::Window,
    state: State<'_, AppState>,
    oid: String,
    path: String,
    old_path: Option<String>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Not available in this window".to_string());
    }
    let git_dir = session_git_dir(&state)?;
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo::reopen(&git_dir)?;
        let location = repo::submodule_location(&repo, &oid, &path, old_path.as_deref())?;
        cli::launch_app(&location)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn search_commits(state: State<'_, AppState>, query: String) -> Result<Vec<usize>, String> {
    let guard = lock_session(&state);
    let session = guard.as_ref().ok_or("No repository is open")?;
    Ok(repo::search(&session.graph, &query))
}

#[tauri::command]
async fn row_index_of(state: State<'_, AppState>, oid: String) -> Result<Option<usize>, String> {
    let guard = lock_session(&state);
    let session = guard.as_ref().ok_or("No repository is open")?;
    Ok(session.graph.index_by_oid.get(&oid).copied())
}

#[tauri::command]
fn initial_path(state: State<'_, AppState>) -> Option<String> {
    state
        .initial_path
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

#[tauri::command]
fn third_party_notices() -> String {
    cli::license_text()
}

/// The menu item's id and the Third-Party Licenses window's label
const LICENSES_ID: &str = "licenses";
#[cfg(target_os = "macos")]
const MENU_INSTALL_CLI: &str = "install-cli";

/// Brings it to the front if open. Closing destroys it, so it is created again on each open
fn show_licenses_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(LICENSES_ID) {
        window.show()?;
        return window.set_focus();
    }
    WebviewWindowBuilder::new(app, LICENSES_ID, WebviewUrl::App("licenses".into()))
        .title("Third-Party Licenses")
        .inner_size(720.0, 600.0)
        .min_inner_size(400.0, 300.0)
        .center()
        .build()?;
    Ok(())
}

/// It may ask for the administrator password, so it must not block the thread that handles menu
/// events
#[cfg(target_os = "macos")]
fn install_cli<R: Runtime>(app: AppHandle<R>) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    std::thread::spawn(move || {
        let (kind, title, message) = match cli::install() {
            Ok(installed) => (MessageDialogKind::Info, "Installed the dagscape command", installed),
            Err(e) => (MessageDialogKind::Error, "Failed to install the dagscape command", e),
        };
        app.dialog().message(message).title(title).kind(kind).show(|_| {});
    });
}

/// Build date (UTC, "YYYY-MM-DD HH:MM"), embedded by build.rs as `DAGSCAPE_BUILD_DATE`
const BUILD_DATE: &str = env!("DAGSCAPE_BUILD_DATE");

/// What About shows: the same items as Menu::default, plus the build date.
///
/// The standard macOS panel shows one line `Version <version> (<short_version>)` (muda's `version`
/// is NSAboutPanelOptionApplicationVersion, `short_version` the bracketed
/// NSAboutPanelOptionVersion), and with nothing given both get the same number:
/// `Version 0.4.1 (0.4.1)`. Put the number only in `version` and leave the bracketed one empty (the
/// brackets go away too), and show the build date on the next line (credits) as
/// `2026-11-16 12:23 (UTC)`.
/// Credits are shown only on macOS, so elsewhere the build date goes in the bracketed one.
fn about_metadata<R: Runtime>(app: &AppHandle<R>) -> AboutMetadata<'static> {
    let info = app.package_info();
    let config = app.config();
    let base = AboutMetadata {
        name: Some(info.name.clone()),
        version: Some(info.version.to_string()),
        copyright: config.bundle.copyright.clone(),
        authors: config.bundle.publisher.clone().map(|p| vec![p]),
        ..Default::default()
    };
    if cfg!(target_os = "macos") {
        AboutMetadata {
            short_version: Some(String::new()),
            credits: Some(format!("{BUILD_DATE} (UTC)")),
            ..base
        }
    } else {
        AboutMetadata {
            short_version: Some(format!("{BUILD_DATE} UTC")),
            ..base
        }
    }
}

/// Puts `quit::menu_item` where Menu::default's Quit (a `terminate:` item) was.
#[cfg(target_os = "macos")]
fn replace_quit<R: Runtime>(app: &AppHandle<R>, app_menu: &Submenu<R>) -> tauri::Result<()> {
    let position = app_menu.items()?.iter().position(|item| {
        item.as_predefined_menuitem()
            .and_then(|item| item.text().ok())
            .is_some_and(|text| text.starts_with("Quit"))
    });
    if let Some(position) = position {
        app_menu.remove_at(position)?;
        app_menu.insert(&quit::menu_item(app)?, position)?;
    }
    Ok(())
}

/// Replaces Menu::default's About (item 0 of the app menu on macOS, item 0 of Help elsewhere) with
/// one that has the build date.
/// The default label on Windows is `&About` with the mnemonic, and text() returns it as is, so
/// compare without the `&`.
fn replace_about<R: Runtime>(app: &AppHandle<R>, submenu: &Submenu<R>) -> tauri::Result<()> {
    let is_about = submenu
        .items()?
        .first()
        .and_then(|item| item.as_predefined_menuitem().cloned())
        .map(|item| {
            item.text()
                .map(|t| t.replace('&', "").starts_with("About"))
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if is_about {
        submenu.remove_at(0)?;
    }
    let about = PredefinedMenuItem::about(app, None, Some(about_metadata(app)))?;
    submenu.insert(&about, 0)?;
    Ok(())
}

const MENU_OPEN: &str = "open-repo";
const MENU_RELOAD: &str = "reload-repo";
const MENU_FIND: &str = "find";

/// Adds Open / Open Recent / Close / Reload / Find to the default menu's File, creating File first on platforms without
/// one. Third-Party Licenses and Check for Updates…, in that order, go right below About in the app
/// menu on macOS, after About in Help elsewhere.
fn build_menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let open = MenuItem::with_id(app, MENU_OPEN, "Open Repository…", true, Some("CmdOrCtrl+O"))?;
    let reload = MenuItem::with_id(app, MENU_RELOAD, "Reload", true, Some("CmdOrCtrl+R"))?;
    let find = MenuItem::with_id(app, MENU_FIND, "Find…", true, Some("CmdOrCtrl+F"))?;
    let (open_recent, close) = recent::menu_items(app)?;

    let menu = Menu::default(app)?;
    let file = menu
        .items()?
        .into_iter()
        .filter_map(|item| item.as_submenu().cloned())
        .find(|submenu| submenu.text().map(|t| t == "File").unwrap_or(false));
    match file {
        Some(file) => {
            file.insert_items(&[&open, &open_recent, &close, &reload, &find], 0)?;
        }
        None => {
            let file = Submenu::with_items(app, "File", true, &[&open, &open_recent, &close, &reload, &find])?;
            menu.insert(&file, 0)?;
        }
    }

    let licenses = MenuItem::with_id(app, LICENSES_ID, "Third-Party Licenses", true, None::<&str>)?;
    let check_updates = update::menu_item(app)?;
    #[cfg(target_os = "macos")]
    {
        let install = MenuItem::with_id(
            app,
            MENU_INSTALL_CLI,
            "Install Command Line Tools…",
            true,
            None::<&str>,
        )?;
        // Menu::default puts the app menu first, and its item 0 is About
        if let Some(app_menu) = menu.items()?.first().and_then(|item| item.as_submenu().cloned()) {
            replace_about(app, &app_menu)?;
            app_menu.insert(&licenses, 1)?;
            app_menu.insert(&check_updates, 2)?;
            app_menu.insert(&PredefinedMenuItem::separator(app)?, 3)?;
            app_menu.insert(&install, 4)?;
            replace_quit(app, &app_menu)?;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        match menu.get(tauri::menu::HELP_SUBMENU_ID).and_then(|item| item.as_submenu().cloned()) {
            Some(help) => {
                replace_about(app, &help)?;
                help.append(&licenses)?;
                help.append(&check_updates)?
            }
            None => {
                let about = PredefinedMenuItem::about(app, None, Some(about_metadata(app)))?;
                menu.append(&Submenu::with_items(app, "Help", true, &[&about, &licenses, &check_updates])?)?
            }
        }
    }
    Ok(menu)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if cli::invoked_via_symlink() {
        std::process::exit(cli::run_client());
    }
    if let Some(code) = cli::print_license_if_requested() {
        std::process::exit(code);
    }
    // Launched from Finder, an argument like -psn_... may be added, so ignore ones starting with a
    // dash
    let initial = std::env::args().nth(1).filter(|a| !a.starts_with('-'));
    let state = AppState {
        initial_path: Mutex::new(initial),
        ..Default::default()
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(state)
        .setup(|_app| {
            #[cfg(target_os = "macos")]
            quit::watch_command_q(_app.handle());
            Ok(())
        })
        .menu(build_menu)
        .on_menu_event(|app, event| {
            let id = event.id().as_ref();
            if matches!(id, MENU_OPEN | MENU_RELOAD | MENU_FIND) || recent::is_menu_id(id) {
                let _ = app.emit("menu", id.to_string());
            } else if id == update::MENU_ID {
                update::check(app);
            } else if id == LICENSES_ID {
                // Creating a window from the menu handler deadlocks on Windows, so do it on another
                // thread
                let app = app.clone();
                std::thread::spawn(move || {
                    if let Err(e) = show_licenses_window(&app) {
                        eprintln!("dagscape: failed to show the licenses window: {e}");
                    }
                });
            } else {
                #[cfg(target_os = "macos")]
                if id == MENU_INSTALL_CLI {
                    install_cli(app.clone());
                } else if id == quit::MENU_ID {
                    // Only a click: the item has no shortcut (see quit::menu_item)
                    app.exit(0);
                }
            }
        })
        // The app does not quit while licenses is left open, so close it together with main
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                if let Some(licenses) = window.app_handle().get_webview_window(LICENSES_ID) {
                    let _ = licenses.close();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            open_repo,
            reload_repo,
            close_repo,
            update_file_menu,
            get_rows,
            get_commit,
            get_file_diff,
            get_file_info,
            get_blob,
            get_submodule_change,
            open_submodule_window,
            search_commits,
            row_index_of,
            initial_path,
            third_party_notices,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
