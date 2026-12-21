use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::menu::MenuItem;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogBuilder, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::UpdaterExt;

pub const MENU_ID: &str = "check-for-updates";
const IDLE_LABEL: &str = "Check for Updates…";
// プラグインの既定はタイムアウト無しで、接続が止まるとメニューが無効のまま戻らない。reqwest の
// タイムアウトは本文を読み終えるまでの全体に掛かるので、ダウンロードは遅い回線でも終わる長さにする
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// メニュー項目を進捗表示に兼用する。ダウンロード中に画面に出るものが他に無く、無効にしておけば二重に始まらない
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

/// 親を付けないと macOS では CFUserNotification のシステムのアラートになり、Dagscape のウインドウと
/// 無関係な位置 (別のディスプレイのこともある) に出る。シートにしてどのウインドウの話かを分かるようにする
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
    // 無効にする前に積まれたクリックで二重に走らないように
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

async fn run<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let state = app.state::<UpdateMenu<R>>();
    state.show("Checking for Updates…", false);

    let update = app
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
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
    // Windows ではここから戻らない。プラグインが NSIS インストーラーを起動して (終わると Dagscape を
    // 起動し直す) プロセスを終了する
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

    // restart() は起動時の引数で起動し直す。`dagscape A` で起動した後に B を開いていると A に戻るので、
    // 開いているリポジトリで新しいプロセスを起こしてから終わる。Windows はプラグインが起動時の引数で
    // インストーラーに起動し直させる (引数は差し替えられない) のでここには来ない
    #[cfg(target_os = "macos")]
    if let Some(path) = crate::open_repo_path(app) {
        if crate::cli::launch_app(&path).is_ok() {
            app.exit(0);
            return Ok(());
        }
    }
    app.restart();
}
