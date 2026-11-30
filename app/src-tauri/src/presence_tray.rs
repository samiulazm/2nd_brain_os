//! Background presence: the part that touches the desktop.
//!
//! With "keep running" on (the default), closing the main window hides it.
//! The app stays in the tray, so schedules fire, captures are picked up and
//! the morning brief is written with no window open. A system notification
//! says when a brief is ready, outside quiet hours.
//!
//! What this file does around the decisions in `presence.rs`:
//!   - loads and saves the settings (`presence.json` in the app's data
//!     folder);
//!   - the tray icon and its menu: Open, Today's brief, Quit;
//!   - hides the main window instead of closing it, and makes Exit and the
//!     tray's Quit really quit;
//!   - a loop that shows queued announcements as system notifications;
//!   - start at login (off until the user turns it on), which launches the
//!     app straight into the tray.
//!
//! Desktop only: it is declared in `runner.rs` and not in the mobile lib.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use chrono::Timelike;
use once_cell::sync::{Lazy, OnceCell};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_notification::NotificationExt as _;

use super::presence::{self, Announcement, Settings};
use super::window_labels::MAIN_LABEL;

const TRAY_ID: &str = "prodigy-brain";
const MENU_OPEN: &str = "presence-open";
const MENU_BRIEF: &str = "presence-brief";
const MENU_QUIT: &str = "presence-quit";
/// How often queued announcements are looked at.
const TICK_SECS: u64 = 15;
/// Passed by the start-at-login entry, so that launch stays in the tray.
pub const BACKGROUND_ARG: &str = "--background";

static SETTINGS: Lazy<Mutex<Settings>> = Lazy::new(|| Mutex::new(Settings::default()));
static FILE: OnceCell<PathBuf> = OnceCell::new();
static START_HIDDEN: AtomicBool = AtomicBool::new(false);

fn settings() -> Settings {
    SETTINGS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn store(new: Settings) {
    if let Some(file) = FILE.get() {
        if let Err(e) = presence::save(file, &new) {
            eprintln!("presence: could not save settings: {e}");
        }
    }
    *SETTINGS.lock().unwrap_or_else(|p| p.into_inner()) = new;
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn minute_now() -> u32 {
    let now = chrono::Local::now();
    now.hour() * 60 + now.minute()
}

/// Called once from the app's setup.
pub fn init(app: &AppHandle) {
    if let Ok(dir) = super::portable::app_data_dir(app.path()) {
        let file = dir.join("presence.json");
        *SETTINGS.lock().unwrap_or_else(|p| p.into_inner()) = presence::load(&file);
        let _ = FILE.set(file);
    }
    let current = settings();
    // Launched by the login entry: stay in the tray. Only when the tray is
    // there to come back from, otherwise the app would be running unseen.
    let asked = std::env::args().any(|a| a == BACKGROUND_ARG);
    START_HIDDEN.store(asked && current.keep_running, Ordering::SeqCst);

    if current.keep_running {
        if let Err(e) = build_tray(app) {
            eprintln!("presence: no tray icon ({e}); the window will close normally");
        }
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(TICK_SECS)).await;
            deliver(&app);
        }
    });
}

/// True when this launch should not show the main window by itself.
pub fn start_hidden() -> bool {
    START_HIDDEN.load(Ordering::SeqCst)
}

/// Show what is waiting, if notifications are allowed right now.
fn deliver(app: &AppHandle) {
    for a in presence::take_announcements(&settings(), minute_now()) {
        if let Err(e) = app
            .notification()
            .builder()
            .title(&a.title)
            .body(&a.body)
            .show()
        {
            eprintln!("presence: notification failed: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Tray
// ---------------------------------------------------------------------------

fn tray_exists(app: &AppHandle) -> bool {
    app.tray_by_id(TRAY_ID).is_some()
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    if tray_exists(app) {
        return Ok(());
    }
    let open = MenuItem::with_id(app, MENU_OPEN, "Open Prodigy Brain", true, None::<&str>)?;
    let brief = MenuItem::with_id(app, MENU_BRIEF, "Today's brief", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, MENU_QUIT, "Quit Prodigy Brain", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &brief, &quit])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Prodigy Brain")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_OPEN => show_main(app),
            MENU_BRIEF => open_todays_brief(app),
            MENU_QUIT => quit_app(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}

fn remove_tray(app: &AppHandle) {
    let _ = app.remove_tray_by_id(TRAY_ID);
}

/// Bring the main window back. If it was really closed (keep-running was
/// off at the time), it is created again; that has to happen off the event
/// loop thread, which is where tray callbacks run.
fn show_main(app: &AppHandle) {
    let reveal = |win: tauri::WebviewWindow| {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    };
    match app.get_webview_window(MAIN_LABEL) {
        Some(win) => reveal(win),
        None => {
            let app = app.clone();
            std::thread::spawn(move || {
                if let Some(win) = super::ensure_main_window(&app) {
                    let _ = win.unminimize();
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            });
        }
    }
}

/// Open the window on today's brief, when there is one.
fn open_todays_brief(app: &AppHandle) {
    show_main(app);
    let vault = app
        .try_state::<super::recipe_runner::RecipesState>()
        .and_then(|state| state.workspace.lock().ok().and_then(|w| w.clone()));
    if let Some(vault) = vault {
        let note = vault
            .join("brain")
            .join("briefs")
            .join(format!("{}.md", chrono::Local::now().format("%Y-%m-%d")));
        if note.is_file() {
            // The same channel the OS uses to hand the app a file to open.
            let _ = app.emit("solomd://opened-file", note.to_string_lossy().to_string());
        }
    }
}

/// Quit from the tray: the main window goes through its ordinary close
/// path, so unsaved work is handled exactly as on Exit. The window is shown
/// first because that path may need to ask the user something.
fn quit_app(app: &AppHandle) {
    presence::request_quit(now_secs());
    match app.get_webview_window(MAIN_LABEL) {
        Some(win) => {
            let _ = win.show();
            let _ = app.emit("solomd://close-requested", MAIN_LABEL.to_string());
        }
        None => app.exit(0),
    }
}

// ---------------------------------------------------------------------------
// Close
// ---------------------------------------------------------------------------

/// Called when a window's frontend has finished its close handling. Returns
/// true when the window was hidden instead of closed: the main window, with
/// keep-running on, and no quit asked for.
pub fn hide_instead_of_close(window: &tauri::Window) -> bool {
    let is_main = window.label() == MAIN_LABEL;
    // Only the main window uses up a quit request.
    let quitting = is_main && presence::take_quit(now_secs());
    let current = settings();
    // Without the tray icon there would be no way back to a hidden window.
    if !presence::hide_instead_of_close(&current, is_main, quitting)
        || !tray_exists(window.app_handle())
    {
        return false;
    }
    let _ = window.hide();
    if !current.tray_notice_shown {
        presence::announce(Announcement {
            title: "Prodigy Brain is still running".to_string(),
            body: "It stays in the tray so your brief can arrive. Use the tray icon to open or quit. You can change this in Settings.".to_string(),
        });
        store(Settings {
            tray_notice_shown: true,
            ..current
        });
    }
    true
}

// ---------------------------------------------------------------------------
// Commands for the settings screen
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct PresenceState {
    #[serde(flatten)]
    pub settings: Settings,
    /// Whether the app is registered to start when the user signs in.
    pub start_at_login: bool,
}

fn state(app: &AppHandle) -> PresenceState {
    PresenceState {
        settings: settings(),
        start_at_login: app.autolaunch().is_enabled().unwrap_or(false),
    }
}

#[tauri::command]
pub fn presence_get(app: AppHandle) -> PresenceState {
    state(&app)
}

/// Save the settings and apply them at once: the tray icon appears or goes,
/// and the start-at-login entry is added or removed when `start_at_login`
/// is given.
#[tauri::command]
pub fn presence_set(
    app: AppHandle,
    settings: Settings,
    start_at_login: Option<bool>,
) -> Result<PresenceState, String> {
    let previous = self::settings();
    let next = Settings {
        tray_notice_shown: previous.tray_notice_shown,
        ..settings.sanitized()
    };
    if next.keep_running {
        build_tray(&app).map_err(|e| format!("could not create the tray icon: {e}"))?;
    } else {
        remove_tray(&app);
        // A window hidden in the tray would now be unreachable.
        if let Some(win) = app.get_webview_window(MAIN_LABEL) {
            if !win.is_visible().unwrap_or(true) {
                let _ = win.show();
            }
        }
    }
    store(next);

    if let Some(wanted) = start_at_login {
        let launcher = app.autolaunch();
        if wanted != launcher.is_enabled().unwrap_or(false) {
            let result = if wanted { launcher.enable() } else { launcher.disable() };
            result.map_err(|e| format!("could not change start at login: {e}"))?;
        }
    }
    Ok(state(&app))
}

/// Exit in the menu: the close that follows is a real quit, not a hide.
#[tauri::command]
pub fn presence_request_quit() {
    presence::request_quit(now_secs());
}
