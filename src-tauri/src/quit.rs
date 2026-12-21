use std::ptr::{null_mut, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use block2::RcBlock;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSWindow};
use tauri::menu::MenuItem;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

pub const MENU_ID: &str = "quit";

/// kVK_ANSI_Q: the Q position, which is Q in the QWERTY layer that non-Latin layouts switch to
/// while ⌘ is held
const KEY_CODE_Q: u16 = 12;

/// Replaces the default Quit item, which sends `terminate:` straight to NSApp and cannot tell a
/// click from ⌘Q. It has no shortcut on purpose: a ⌘Q the monitor below does not see (a menu being
/// tracked, a layout it misreads, a monitor that failed to install) then does nothing instead of
/// quitting without asking.
pub fn menu_item<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<MenuItem<R>> {
    let label = format!("Quit {}", app.package_info().name);
    MenuItem::with_id(app, MENU_ID, label, true, None::<&str>)
}

/// Must run on the main thread. AppKit calls local monitors from `-[NSApplication sendEvent:]`,
/// on the main thread and before key equivalents reach the menu, and returning nil drops the event.
/// The Dock's Quit, logging out and shutting down go through `terminate:` and are not affected.
pub fn watch_command_q<R: Runtime>(app: &AppHandle<R>) {
    let asking = Arc::new(AtomicBool::new(false));
    let app = app.clone();
    let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit hands the monitor a valid event for the duration of the call
        let key = unsafe { event.as_ref() };
        if !is_command_q(key) {
            return event.as_ptr();
        }
        // Holding ⌘Q must not answer the question it has just asked
        if key.isARepeat() {
            return null_mut();
        }
        if asking.load(Ordering::Acquire) {
            app.exit(0);
        } else if !main_window_has_sheet(&app) {
            // A sheet that is already up (the folder picker, an update prompt) would hide this one
            // behind it, and a second ⌘Q would then quit without the question ever being seen
            asking.store(true, Ordering::Release);
            ask(&app, asking.clone());
        }
        null_mut()
    });
    // SAFETY: called on the main thread (from setup); the handler returns the event or nil
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler)
    };
    match monitor {
        // The monitor has to live as long as the app, so its token is never released
        Some(monitor) => std::mem::forget(monitor),
        None => eprintln!("dagscape: could not watch for ⌘Q; only the Quit menu item quits"),
    }
}

/// Reads the character ⌘ produces, as the menu does: without modifiers, "Dvorak - QWERTY ⌘" gives
/// `'` on the Q key and `q` on the X key. Layouts whose ⌘ layer is not ASCII are matched by position.
fn is_command_q(event: &NSEvent) -> bool {
    let held = event.modifierFlags()
        & (NSEventModifierFlags::Command
            | NSEventModifierFlags::Shift
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Control);
    // Shift-⌘Q is the system's Log Out and Option-⌘Q is AppKit's Quit and Keep Windows
    if held != NSEventModifierFlags::Command {
        return false;
    }
    match event.characters().map(|chars| chars.to_string()) {
        Some(chars) if chars.is_ascii() => chars.eq_ignore_ascii_case("q"),
        _ => event.keyCode() == KEY_CODE_Q,
    }
}

fn main_window_has_sheet<R: Runtime>(app: &AppHandle<R>) -> bool {
    let Some(pointer) = app
        .get_webview_window("main")
        .and_then(|window| window.ns_window().ok())
    else {
        return false;
    };
    // SAFETY: ns_window() returns the window's live NSWindow, and the monitor runs on the main thread
    let window = unsafe { &*(pointer as *const NSWindow) };
    window.attachedSheet().is_some()
}

fn ask<R: Runtime>(app: &AppHandle<R>, asking: Arc<AtomicBool>) {
    let name = app.package_info().name.clone();
    let mut dialog = app
        .dialog()
        .message("Press ⌘Q again to quit.")
        .title(format!("Quit {name}?"))
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Quit".into(),
            "Cancel".into(),
        ));
    // A sheet on the main window; without a parent rfd shows a system alert that is not tied to
    // the window and can open on another display
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.set_focus();
        dialog = dialog.parent(&window);
    }
    let app = app.clone();
    dialog.show(move |quit| {
        if quit {
            app.exit(0);
        } else {
            asking.store(false, Ordering::Release);
        }
    });
}
