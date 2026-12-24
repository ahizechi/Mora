//! Settings → General → Window: what × does, starting with Windows, starting minimised, and the
//! window's remembered position. With "Keep running when closed", × hides the window and a tray
//! icon keeps the delay presets one click away; Quit Mora runs the normal close decision, so a
//! live broadcast still asks before it ends.
use crate::AppState;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WebviewWindow, Window};

const TRAY_ID: &str = "main";
/// Passed by the Windows Run entry, so only a start with Windows honours "Start minimised".
pub const AUTOSTART_ARG: &str = "--autostart";
const STATUS_ID: &str = "status";
const DELAY_ACTIONS: [(&str, &str); 4] = [
    ("add", "Apply 30 s"),
    ("p60", "Apply 60 s"),
    ("p120", "Apply 2 min"),
    ("remove", "Back to live"),
];

#[derive(Default)]
pub struct Runtime {
    /// Quit Mora from the tray: the next close request runs the close decision instead of hiding.
    quitting: AtomicBool,
    /// The last on-screen outer position in physical pixels, saved when Mora hides or exits.
    position: StdMutex<Option<(i32, i32)>>,
    /// The tray's status line, kept so the refresh loop can rewrite it.
    status: StdMutex<Option<MenuItem<tauri::Wry>>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    close_to_tray: bool,
    start_with_windows: bool,
    start_minimised: bool,
}

pub fn starts_with_windows() -> bool {
    autostart::enabled()
}

pub fn start_with_windows(on: bool) -> Result<(), String> {
    autostart::set(on)
}

fn prefs(state: &AppState) -> Prefs {
    let settings = state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settings();
    Prefs {
        close_to_tray: settings.close_to_tray,
        start_with_windows: autostart::enabled(),
        start_minimised: settings.start_minimised,
    }
}

#[tauri::command]
pub async fn window_preferences(state: State<'_, AppState>) -> Result<Prefs, String> {
    Ok(prefs(&state))
}

#[tauri::command]
pub async fn set_window_preferences(
    close_to_tray: Option<bool>,
    start_with_windows: Option<bool>,
    start_minimised: Option<bool>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Prefs, String> {
    let _edit = state.panel_mutation.lock().await;
    if let Some(on) = start_with_windows {
        autostart::set(on)?;
    }
    // The icon first: without one, a saved "Keep running" would hide a window for good.
    if close_to_tray == Some(true) {
        if let Err(error) = ensure_tray(&app) {
            tracing::warn!(%error, "tray icon could not be added");
            return Err("Mora could not add its icon to the notification area.".into());
        }
    }
    let saved = if close_to_tray.is_some() || start_minimised.is_some() {
        state
            .panel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .update(|s| {
                if let Some(on) = close_to_tray {
                    s.close_to_tray = on;
                }
                if let Some(on) = start_minimised {
                    s.start_minimised = on;
                }
            })
    } else {
        Ok(())
    };
    // Off, or on but not saved: the icon follows the setting Mora kept.
    if close_to_tray.is_some() && !self::close_to_tray(&app) {
        app.remove_tray_by_id(TRAY_ID);
        *app.state::<Runtime>()
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
    saved?;
    Ok(prefs(&state))
}

fn language(app: &AppHandle) -> crate::language::Language {
    app.state::<AppState>()
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .launch_language
}

fn close_to_tray(app: &AppHandle) -> bool {
    app.state::<AppState>()
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settings()
        .close_to_tray
}

/// Add the tray icon if it is not there yet.
pub fn ensure_tray(app: &AppHandle) -> tauri::Result<()> {
    if app.tray_by_id(TRAY_ID).is_some() {
        return Ok(());
    }
    let lang = language(app);
    let status = MenuItem::with_id(app, STATUS_ID, "Mora", false, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let separator_two = PredefinedMenuItem::separator(app)?;
    let delays = DELAY_ACTIONS
        .iter()
        .map(|(id, label)| MenuItem::with_id(app, *id, lang.text(label), true, None::<&str>))
        .collect::<tauri::Result<Vec<_>>>()?;
    let open = MenuItem::with_id(app, "open", lang.text("Open Mora"), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", lang.text("Quit Mora"), true, None::<&str>)?;
    let mut items: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> = vec![&status, &separator];
    items.extend(
        delays
            .iter()
            .map(|item| item as &dyn tauri::menu::IsMenuItem<tauri::Wry>),
    );
    items.extend([
        &separator_two as &dyn tauri::menu::IsMenuItem<tauri::Wry>,
        &open,
        &quit,
    ]);
    let menu = Menu::with_items(app, &items)?;
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(crate::flavour::APP_NAME)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show(app),
            "quit" => request_quit(app),
            action if DELAY_ACTIONS.iter().any(|(id, _)| *id == action) => {
                crate::apply_hotkey(app.clone(), action.to_owned());
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    *app.state::<Runtime>()
        .status
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(status);
    Ok(())
}

/// Keep the tray's tooltip and status line on the broadcast state while the tray exists.
pub async fn run_tray_status(app: AppHandle) {
    let mut last = String::new();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let Some(tray) = app.tray_by_id(TRAY_ID) else {
            last.clear();
            continue;
        };
        let snapshot = {
            let state = app.state::<AppState>();
            let relay = state.relay.lock().await;
            match relay.as_ref() {
                Some(relay) => Some(relay.snapshot().await),
                None => None,
            }
        };
        let lang = language(&app);
        let line = match snapshot.filter(|s| s.broadcasting) {
            Some(s) => format!(
                "Mora · {} · {} s",
                lang.text("On air"),
                (s.target_ms.max(0) + 500) / 1000
            ),
            None => format!("Mora · {}", lang.text("Off")),
        };
        if line == last {
            continue;
        }
        let _ = tray.set_tooltip(Some(&line));
        if let Some(status) = app
            .state::<Runtime>()
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = status.set_text(&line);
        }
        last = line;
    }
}

pub fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn request_quit(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    app.state::<Runtime>()
        .quitting
        .store(true, Ordering::SeqCst);
    // The close decision may ask about a live broadcast, which needs the window on screen.
    show(app);
    let _ = window.close();
}

/// × with "Keep running when closed": hide instead of closing. False means the close goes on
/// to the normal decision (tray mode off, or Quit Mora from the tray).
pub fn hide_instead_of_close(window: &Window) -> bool {
    let app = window.app_handle();
    let runtime = app.state::<Runtime>();
    if runtime.quitting.swap(false, Ordering::SeqCst) || !close_to_tray(app) {
        return false;
    }
    if ensure_tray(app).is_err() {
        // Without an icon there is no way back to a hidden window, so close normally.
        return false;
    }
    remember(window);
    save_position(app);
    let _ = window.hide();
    first_hide_notice(app);
    true
}

fn first_hide_notice(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut panel = state.panel.lock().unwrap_or_else(|e| e.into_inner());
    if panel.settings().tray_hint_shown {
        return;
    }
    let lang = panel.launch_language;
    if panel.update(|s| s.tray_hint_shown = true).is_err() {
        return;
    }
    drop(panel);
    use tauri_plugin_notification::NotificationExt;
    let _ = app
        .notification()
        .builder()
        .title(lang.text("Mora is still running"))
        .body(lang.text("Open it from the icon in the notification area."))
        .show();
}

/// Track the window's position as it moves; a minimised window reports an off-screen one.
pub fn remember(window: &Window) {
    if window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(true) {
        return;
    }
    if let Ok(position) = window.outer_position() {
        if position.x > -30_000 && position.y > -30_000 {
            *window
                .app_handle()
                .state::<Runtime>()
                .position
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some((position.x, position.y));
        }
    }
}

/// Save the last tracked position, once, when Mora hides or exits.
pub fn save_position(app: &AppHandle) {
    if crate::user_data::deleted() {
        return;
    }
    let Some(runtime) = app.try_state::<Runtime>() else {
        return;
    };
    let Some(position) = *runtime.position.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    if let Some(state) = app.try_state::<AppState>() {
        let _ = state
            .panel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .update(|s| s.window_position = Some(position));
    }
}

/// Where the window opens: its saved position when a monitor's work area still holds the title
/// bar, otherwise None (centred, as before).
pub fn saved_position(
    window: &WebviewWindow,
    saved: Option<(i32, i32)>,
) -> Option<(tauri::Monitor, i32, i32)> {
    let (x, y) = saved?;
    let monitors = window.available_monitors().ok()?;
    monitors.into_iter().find_map(|monitor| {
        let area = monitor.work_area();
        let (left, top) = (area.position.x, area.position.y);
        let (right, bottom) = (left + area.size.width as i32, top + area.size.height as i32);
        // Enough of the title bar to grab: 80 px across and the first 20 px down.
        (x + 80 > left && x + 80 < right && y + 20 > top && y + 20 < bottom)
            .then_some((monitor, x, y))
    })
}

/// Apply "Start minimised" for a start with Windows; anything else shows the window.
pub fn initial_show(window: &WebviewWindow, settings: &crate::panel_settings::Settings) {
    let autostarted = std::env::args().any(|arg| arg == AUTOSTART_ARG);
    if autostarted && settings.start_minimised {
        if settings.close_to_tray && ensure_tray(window.app_handle()).is_ok() {
            return;
        }
        let _ = window.show();
        let _ = window.minimize();
        return;
    }
    let _ = window.show();
}

#[cfg(windows)]
mod autostart {
    use super::AUTOSTART_ARG;
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE: &str = crate::flavour::APP_NAME;
    const FAILED: &str = "Mora could not change Start with Windows.";

    pub fn enabled() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|key| key.get_value::<String, _>(RUN_VALUE))
            .is_ok()
    }

    /// A per-user Run entry, which suits the per-user install; the uninstaller removes it.
    pub fn set(on: bool) -> Result<(), String> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(RUN_KEY)
            .map_err(|_| FAILED)?;
        if on {
            let exe = std::env::current_exe().map_err(|_| FAILED)?;
            key.set_value(RUN_VALUE, &format!("\"{}\" {AUTOSTART_ARG}", exe.display()))
                .map_err(|_| FAILED.into())
        } else {
            match key.delete_value(RUN_VALUE) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(FAILED.into()),
            }
        }
    }
}
