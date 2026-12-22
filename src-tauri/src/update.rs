use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::menu::MenuItem;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogBuilder, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_store::StoreExt;
use tauri_plugin_updater::UpdaterExt;

pub const MENU_ID: &str = "check-for-updates";
const IDLE_LABEL: &str = "Check for Updates…";
// The plugin has no timeout by default, so a stalled connection leaves the menu disabled for good.
// reqwest's timeout covers the whole request until the body is read, so the download one is long
// enough to finish on a slow line
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The menu item doubles as the progress display: nothing else is on screen during the download,
/// and keeping it disabled stops a second run from starting
struct UpdateMenu<R: Runtime> {
    item: MenuItem<R>,
    busy: AtomicBool,
}

impl<R: Runtime> UpdateMenu<R> {
    fn show(&self, text: &str, enabled: bool) {
        let _ = self.item.set_text(text);
        let _ = self.item.set_enabled(enabled);
    }
}

/// Without a parent, macOS shows a CFUserNotification system alert at a place unrelated to the
/// Dagscape window (sometimes on another display). A sheet makes clear which window it is about
fn message<R: Runtime>(app: &AppHandle<R>, text: String) -> MessageDialogBuilder<R> {
    let builder = app.dialog().message(text);
    match app.get_webview_window("main") {
        Some(window) => builder.parent(&window),
        None => builder,
    }
}

pub fn menu_item<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<MenuItem<R>> {
    let item = MenuItem::with_id(app, MENU_ID, IDLE_LABEL, true, None::<&str>)?;
    app.manage(UpdateMenu {
        item: item.clone(),
        busy: AtomicBool::new(false),
    });
    Ok(item)
}

pub fn check<R: Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<UpdateMenu<R>>() else {
        return;
    };
    // Clicks queued before the item was disabled must not start a second run
    if state.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let outcome = run(&app).await;
        let state = app.state::<UpdateMenu<R>>();
        state.show(IDLE_LABEL, true);
        state.busy.store(false, Ordering::Release);
        if let Err(message) = outcome {
            self::message(&app, message)
                .title("Could not update Dagscape")
                .kind(MessageDialogKind::Error)
                .show(|_| {});
        }
    });
}

/// The plugin replaces `<name>.app` when the executable is in `Contents/MacOS`, and otherwise the
/// executable's own folder: under `pnpm tauri dev` that is `target/debug`.
#[cfg(any(target_os = "macos", test))]
fn is_app_bundle_executable(exe: &std::path::Path) -> bool {
    let macos = exe.parent();
    let contents = macos.and_then(|p| p.parent());
    let bundle = contents.and_then(|p| p.parent());
    macos.and_then(|p| p.file_name()).is_some_and(|n| n == "MacOS")
        && contents.and_then(|p| p.file_name()).is_some_and(|n| n == "Contents")
        && bundle.and_then(|p| p.extension()).is_some_and(|e| e == "app")
}

async fn run<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let state = app.state::<UpdateMenu<R>>();
    state.show("Checking for Updates…", false);

    // The plugin's default hook runs cleanup_before_exit before the NSIS installer starts. When
    // the installer then fails to start, download_and_install returns an error into an app
    // whose windows and plugins were already torn down. Saving the settings is all that has to
    // happen before the process exits
    let store_app = app.clone();
    let update = app
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
        .on_before_exit(move || {
            if let Some(store) = store_app.get_store("settings.json") {
                let _ = store.save();
            }
        })
        .build()
        .map_err(|e| format!("Could not check for updates: {e}"))?
        .check()
        .await
        .map_err(|e| format!("Could not check for updates: {e}"))?;
    let Some(mut update) = update else {
        let current = app.package_info().version.to_string();
        message(app, format!("Dagscape {current} is the newest version."))
            .title("You're up to date")
            .kind(MessageDialogKind::Info)
            .show(|_| {});
        return Ok(());
    };

    #[cfg(target_os = "macos")]
    if !tauri::utils::platform::current_exe().is_ok_and(|exe| is_app_bundle_executable(&exe)) {
        return Err(format!(
            "Dagscape {} is available, but this copy does not run from Dagscape.app, so it cannot be replaced.",
            update.version
        ));
    }

    let question = format!(
        "Dagscape {} is available. You have {}.\n\nDownload it, install it and restart Dagscape now?",
        update.version, update.current_version
    );
    let dialog = message(app, question)
        .title("A new version of Dagscape is available")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Install and Restart".into(),
            "Later".into(),
        ));
    let install = tauri::async_runtime::spawn_blocking(move || dialog.blocking_show())
        .await
        .unwrap_or(false);
    if !install {
        return Ok(());
    }

    update.timeout = Some(DOWNLOAD_TIMEOUT);
    state.show("Downloading Update…", false);
    let mut received: u64 = 0;
    let mut shown_percent = None;
    // On Windows this does not return: the plugin starts the NSIS installer (which relaunches
    // Dagscape when it is done) and exits the process
    update
        .download_and_install(
            |chunk, total| {
                received += chunk as u64;
                let Some(total) = total.filter(|t| *t > 0) else {
                    return;
                };
                let percent = (received * 100 / total).min(100);
                if shown_percent != Some(percent) {
                    shown_percent = Some(percent);
                    state.show(&format!("Downloading Update… {percent}%"), false);
                }
            },
            || state.show("Installing Update…", false),
        )
        .await
        .map_err(|e| format!("Could not install Dagscape {}: {e}", update.version))?;

    // restart() relaunches with the launch arguments, so after `dagscape A` and then opening B it
    // would go back to A. Start a new process on the open repository, then exit. On Windows the
    // plugin has the installer relaunch with the launch arguments (they cannot be replaced), so it
    // never gets here
    #[cfg(target_os = "macos")]
    if let Some(path) = crate::open_repo_path(app) {
        if crate::cli::launch_app(&path).is_ok() {
            app.exit(0);
            return Ok(());
        }
    }
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::is_app_bundle_executable;
    use std::path::Path;

    #[test]
    fn accepts_the_executable_inside_an_app_bundle() {
        // Arrange
        let exe = Path::new("/Applications/Dagscape.app/Contents/MacOS/dagscape");

        // Act
        let result = is_app_bundle_executable(exe);

        // Assert
        assert!(result);
    }

    #[test]
    fn rejects_development_and_bare_executables() {
        // Arrange
        let outside = [
            "/repo/src-tauri/target/debug/dagscape",
            "/usr/local/bin/dagscape",
            "/tmp/Contents/MacOS/dagscape",
            "/tmp/Dagscape/Contents/MacOS/dagscape",
            "dagscape",
        ];

        // Act
        let accepted: Vec<&str> = outside
            .into_iter()
            .filter(|p| is_app_bundle_executable(Path::new(p)))
            .collect();

        // Assert
        assert!(accepted.is_empty(), "accepted {accepted:?}");
    }
}
