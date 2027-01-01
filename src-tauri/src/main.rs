// Mora desktop app: the Tauri shell hosts the relay (RTMP ingest + engine + egress to
// every configured destination) and exposes it to the webview control panel over IPC.
// Keeps the window's console in debug; hides it in release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#[cfg(not(windows))]
compile_error!(
    "Mora is a Windows app: it relies on Credential Manager, global hotkeys and the Windows shell."
);

mod aitum;
mod alerts;
mod app_logging;
mod audience;
mod delay_control;
mod destination_store;
mod donation;
mod files;
mod flavour;
mod health;
mod hotkeys;
mod language;
mod loopback;
mod obs_scenes;
mod overlay;
mod panel_settings;
mod release_notes;
mod stream_summary;
mod tiktok_live;
mod user_data;
mod window_prefs;

/// Mora owns one relay, one set of loopback ports, and one credential-backed configuration per
/// signed-in Windows session. A second process would at best fail its port binds and at worst make
/// the operator unsure which window controls OBS, so detect it before constructing either app.
#[cfg(windows)]
mod single_instance {
    use std::{ptr, thread, time::Duration};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW,
        PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, SetForegroundWindow,
        ShowWindow, SW_RESTORE, SW_SHOW,
    };

    const MUTEX_NAME: &str = crate::flavour::MUTEX_NAME;
    const WINDOW_TITLE: &str = crate::flavour::APP_NAME;
    const FOCUS_ATTEMPTS: usize = 40;
    const FOCUS_RETRY: Duration = Duration::from_millis(50);

    pub(super) enum Acquisition {
        Primary(Guard),
        Secondary,
    }

    /// Holds the named mutex open for the lifetime of the primary process. No ownership/release
    /// protocol is needed: Windows destroys the named kernel object when the last handle closes.
    pub(super) struct Guard(Option<HANDLE>);

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                // SAFETY: `handle` is the non-null handle returned by `CreateMutexW`, is stored in
                // exactly one Guard, and `take()` prevents a second close.
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }

    fn is_existing_instance(last_error: u32) -> bool {
        last_error == ERROR_ALREADY_EXISTS
    }

    /// Acquire the per-session marker. If Windows cannot create the marker, fail open so an OS
    /// policy problem does not make Mora impossible to launch; the existing loopback bind checks
    /// still prevent two relays from silently sharing the same ports.
    pub(super) fn acquire() -> Acquisition {
        let name = wide(MUTEX_NAME);
        // SAFETY: both pointers are valid for the duration of the call. A null security-attributes
        // pointer asks Windows for the caller's default ACL, and `name` is NUL-terminated.
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Acquisition::Primary(Guard(None));
        }

        // `GetLastError` must be read immediately after CreateMutexW: a valid handle plus
        // ERROR_ALREADY_EXISTS means another Mora process created the named object first.
        let already_running = is_existing_instance(unsafe { GetLastError() });
        if already_running {
            // This launch does not retain the marker; the primary process owns its lifetime.
            // SAFETY: this is the valid handle returned above and it is closed exactly once.
            unsafe {
                let _ = CloseHandle(handle);
            }
            focus_existing_window();
            Acquisition::Secondary
        } else {
            Acquisition::Primary(Guard(Some(handle)))
        }
    }

    /// The image file name of a process, lower-cased, or None when Windows will not say.
    fn image_name(pid: u32) -> Option<String> {
        // SAFETY: OpenProcess takes no pointers; a null result is handled below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        // SAFETY: `process` is the live handle opened above, `buffer` holds `len` u16s, and
        // the handle is closed exactly once.
        let ok = unsafe {
            let ok = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                buffer.as_mut_ptr(),
                &mut len,
            );
            let _ = CloseHandle(process);
            ok
        };
        if ok == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        Some(path.rsplit('\\').next()?.to_ascii_lowercase())
    }

    struct Search {
        title: Vec<u16>,
        image: String,
        own_pid: u32,
        found: HWND,
    }

    /// Only a window titled like Mora's and owned by another copy of this executable counts:
    /// an Explorer window on a folder named "Mora" has the same title.
    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the &mut Search that focus_existing_window passes to EnumWindows,
        // alive for the whole enumeration.
        let search = unsafe { &mut *(search as *mut Search) };
        let mut text = [0u16; 64];
        // SAFETY: `window` comes from EnumWindows and `text` holds 64 u16s.
        let len = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
        if len <= 0 || text[..len as usize] != search.title[..search.title.len() - 1] {
            return 1;
        }
        let mut pid = 0;
        // SAFETY: `window` comes from EnumWindows and `pid` is a valid out pointer.
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        if pid == search.own_pid || image_name(pid).as_deref() != Some(search.image.as_str()) {
            return 1;
        }
        search.found = window;
        0
    }

    fn focus_existing_window() {
        let Some(image) = std::env::current_exe()
            .ok()
            .and_then(|path| Some(path.file_name()?.to_string_lossy().to_ascii_lowercase()))
        else {
            return;
        };
        let mut search = Search {
            title: wide(WINDOW_TITLE),
            image,
            // SAFETY: GetCurrentProcessId takes no arguments and cannot fail.
            own_pid: unsafe { GetCurrentProcessId() },
            found: ptr::null_mut(),
        };
        // The mutex can win the race a few milliseconds before Tauri creates the primary window.
        // Retry briefly so a rapid double-click still restores/focuses that window reliably.
        for _ in 0..FOCUS_ATTEMPTS {
            // SAFETY: `visit` matches EnumWindows' callback type and the LPARAM is a pointer to
            // `search`, which outlives the call.
            unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
            let window = search.found;
            if !window.is_null() {
                // SAFETY: EnumWindows returned a live top-level HWND. Restoring only an iconic
                // window preserves a user's maximized/normal layout; SW_SHOW handles hidden ones.
                unsafe {
                    if IsIconic(window) != 0 {
                        let _ = ShowWindow(window, SW_RESTORE);
                    } else {
                        let _ = ShowWindow(window, SW_SHOW);
                    }
                    let _ = SetForegroundWindow(window);
                }
                return;
            }
            thread::sleep(FOCUS_RETRY);
        }
    }

    // unit: Mora's backend runs only inside its Tauri window; these drive its commands with faked storage, clock and network.
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn dropping_the_primary_marker_allows_a_fresh_restart() {
            let name = wide(&format!(
                r"Local\mora-test-{}",
                streamshift_relay::gen_publish_token()
            ));
            // SAFETY: name is NUL-terminated and every successful handle has one Guard.
            unsafe {
                let first = CreateMutexW(ptr::null(), 0, name.as_ptr());
                assert!(!first.is_null());
                assert!(!is_existing_instance(GetLastError()));
                let primary = Guard(Some(first));
                let overlap = CreateMutexW(ptr::null(), 0, name.as_ptr());
                let overlap_error = GetLastError();
                assert!(!overlap.is_null());
                let overlap = Guard(Some(overlap));
                assert!(is_existing_instance(overlap_error));
                drop(overlap);
                drop(primary);
                let replacement = CreateMutexW(ptr::null(), 0, name.as_ptr());
                let replacement_error = GetLastError();
                assert!(!replacement.is_null());
                let _replacement = Guard(Some(replacement));
                assert!(
                    !is_existing_instance(replacement_error),
                    "A restart must become primary after the old guard closes"
                );
            }
        }

        #[test]
        fn focus_search_reads_the_owning_executable() {
            let own = std::env::current_exe().unwrap();
            assert_eq!(
                image_name(unsafe { GetCurrentProcessId() }),
                Some(
                    own.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                )
            );
        }

        #[test]
        fn marker_classification_and_focus_title_match_the_tauri_window() {
            assert!(is_existing_instance(ERROR_ALREADY_EXISTS));
            assert!(!is_existing_instance(0));

            let encoded = wide(MUTEX_NAME);
            assert_eq!(
                encoded.last(),
                Some(&0),
                "Win32 strings must be NUL-terminated"
            );

            let config: serde_json::Value =
                serde_json::from_str(include_str!("../tauri.conf.json"))
                    .expect("tauri.conf.json must remain valid JSON");
            assert_eq!(
                config["app"]["windows"][0]["title"].as_str(),
                Some(WINDOW_TITLE),
                "the focus search's title must follow the configured main window title"
            );
        }
    }
}

use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use streamshift_core::config::{Config, DESIGN_RATE_BYTES_PER_SEC, HARD_CAP_MAX_DELAY_SECS};
use streamshift_relay::egress::{
    suggest_name, CadenceSummary, Losses, Orientation, TargetSnapshot, TargetSpec, LATE_TICK_MS,
    MAX_TARGETS,
};
use streamshift_relay::rtmp::{self, RelayConfig, RelayHandle};
use tauri::{Emitter, Manager, State};
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};

fn landscape_orientation() -> String {
    "landscape".into()
}

/// A configured publish destination.
///
/// `url` embeds the service's stream key, so this type is backend-only: it has no `Debug`
/// (nothing can accidentally format it into a log or a panic message) and it never crosses
/// the IPC boundary - the webview sees [`DestinationDto`] instead.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Destination {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tiktok: Option<tiktok_live::Settings>,
    #[serde(default = "landscape_orientation")]
    orientation: String,
    #[serde(default)]
    id: String,
    name: String,
    url: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

/// App-wide state: the running relay (if started), the destination list, and the
/// generated publish token.
struct AppState {
    tiktok: Option<Arc<tiktok_live::Service>>,
    aitum: Mutex<aitum::Control>,
    /// `Arc` so the overlay server can read the delay straight off the running relay
    /// instead of depending on the control panel being open and polling.
    relay: Arc<Mutex<Option<RelayHandle>>>,
    /// Serializes each complete destination edit and startup snapshot.
    destination_mutation: Mutex<()>,
    destination_load_error: bool,
    /// Configured destinations, in display order, with persistent opaque identities.
    destinations: Mutex<Vec<Destination>>,
    publish_token: String,
    vertical_publish_token: String,
    ingest_port: u16,
    /// Panel settings the backend acts on (delays, shortcuts, badge, first run).
    panel: StdMutex<panel_settings::Store>,
    /// Serializes a one-time settings import with ordinary user edits.
    panel_mutation: Mutex<()>,
    /// Serializes manual delay changes and relay replacement.
    delay_control: delay_control::DelayControl,
    /// The delay badge's HTTP server, when the user has it switched on.
    overlay: Mutex<Option<overlay::OverlayHandle>>,
    /// The Health screen's event history. Fed by [`run_health_watch`] on its own ~1 s tick
    /// rather than by the panel's poll, so minimising the window does not leave a gap in
    /// the record. A `tokio::Mutex` to match the rest of `AppState`'s locking.
    health: Mutex<health::HealthLog>,
    summary: Mutex<stream_summary::Manager>,
    alerts: Mutex<alerts::Manager>,
    scene: Mutex<obs_scenes::Control>,
    scene_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Gates the overlay URL. Stored, so the browser source a user adds in OBS once keeps
    /// working after a restart.
    overlay_token: String,
    overlay_port: u16,
    /// True from the moment the forced updater *commits* to an install until the restart it
    /// triggers. Gates [`do_start`] under the relay lock so no new broadcast can begin in the
    /// download window between committing and the restart, which would otherwise be dropped
    /// mid-stream.
    update_installing: AtomicBool,
    restarting: AtomicBool,
    /// Orders a room observation, including its provider work, against restart admission.
    tiktok_observation: Mutex<()>,
    obs_ini_edit: Mutex<()>,
    /// Tracks whether the webview actually received a live-close prompt. A repeat close
    /// after an unacknowledged prompt can still shut down if WebView2 is unresponsive.
    close_prompt: StdMutex<ClosePrompt>,
    /// The forced-update status the webview mirrors in its modal. A `std::sync::Mutex` (not
    /// tokio's) so the *synchronous* download-progress callback can update it without an
    /// async context, and so `get_update_status` stays a plain sync command.
    update: Arc<StdMutex<UpdateStatus>>,
}

const CRED_SERVICE: &str = flavour::APP_NAME;
const CRED_ACCT_EGRESS: &str = "twitch-egress-url";
const CRED_ACCT_VERTICAL: &str = "publish-token-vertical-v1";
const CRED_ACCT_PUBLISH: &str = "publish-token";
const CRED_ACCT_OVERLAY: &str = "overlay-token";
const CRED_ACCT_LEGACY_LICENCES: [&str; 2] = ["license", "account-refresh-v2"];

fn cred(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(CRED_SERVICE, account).map_err(|e| e.to_string())
}

/// Load the legacy single-destination URL, or None if nothing is stored.
fn load_egress_url() -> Result<Option<String>, String> {
    match cred(CRED_ACCT_EGRESS)?.get_password() {
        Ok(url) => Ok((!url.is_empty()).then_some(url)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err(destination_store::UNAVAILABLE.into()),
    }
}

/// Delete the legacy entry (idempotent - a missing entry is treated as success).
fn clear_egress_url() -> Result<(), String> {
    match cred(CRED_ACCT_EGRESS)?.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn assign_destination_identity(destination: &mut Destination, prior: &[Destination]) -> bool {
    if destination.id.is_empty() || prior.iter().any(|other| other.id == destination.id) {
        destination.id = streamshift_relay::gen_publish_token();
        true
    } else {
        false
    }
}

/// YouTube's plaintext ingest, exactly as the built-in preset used to construct it.
///
/// Matched as a whole prefix rather than by sniffing for "youtube". A saved destination has no
/// field recording which preset built it, so a Custom URL typed with exactly this prefix before
/// the upgrade is moved too. The step runs once (SCHEMA_VERSION), so one entered afterwards stays.
const YOUTUBE_PLAINTEXT_PREFIX: &str = "rtmp://a.rtmp.youtube.com/live2/";
/// The endpoint YouTube documents and OBS's maintained presets use.
const YOUTUBE_TLS_PREFIX: &str = "rtmps://a.rtmps.youtube.com:443/live2/";

/// Move destinations still pointing at YouTube's plaintext ingest onto its TLS endpoint.
///
/// The stream key is a reusable publish credential. Sent over `rtmp://` it, and the broadcast,
/// are readable by anything on the network path - and until now the built-in preset gave the
/// user no way to choose otherwise, so every YouTube destination Mora ever created is affected.
/// Fixing the preset alone would leave those saved destinations plaintext forever.
///
/// Only the exact prefix the preset emitted is rewritten and the key is carried across untouched;
/// a different host or app, or an address already using TLS, is left as the user wrote it. There
/// is no downgrade path: if TLS fails, the destination fails and says so.
fn migrate_youtube_to_tls(list: &mut [Destination]) -> usize {
    let mut changed = 0;
    for d in list.iter_mut() {
        if let Some(key) = d.url.strip_prefix(YOUTUBE_PLAINTEXT_PREFIX) {
            d.url = format!("{YOUTUBE_TLS_PREFIX}{key}");
            changed += 1;
        }
    }
    changed
}

/// One-time migration from the single-destination era: the saved `twitch-egress-url`
/// becomes destination #0 and the legacy credential is removed. Only runs when no
/// destinations exist, so it can never overwrite a real list.
fn migrate_legacy_key(list: &mut Vec<Destination>) -> Result<(), String> {
    if !list.is_empty() {
        return Ok(());
    }
    let Some(url) = load_egress_url()? else {
        return Ok(());
    };
    let name = match rtmp::parse_rtmp_url(&url) {
        Ok(t) => suggest_name(&t.host),
        // Unparseable: keep it anyway so the user's key isn't silently dropped - the UI
        // will surface the error when they next start.
        Err(_) => "Twitch".to_string(),
    };
    list.push(Destination {
        tiktok: None,
        orientation: "landscape".into(),
        id: streamshift_relay::gen_publish_token(),
        name,
        url,
        enabled: true,
    });
    if let Err(e) = destination_store::persist(list) {
        tracing::warn!(error = %e, "could not migrate the saved key; leaving it in place");
        return Ok(());
    }
    match clear_egress_url() {
        Ok(()) => tracing::info!("migrated the saved stream key into the destination list"),
        Err(e) => tracing::warn!(error = %e, "could not remove the legacy key entry"),
    }
    Ok(())
}

/// Delete the credentials the paid builds stored in Windows Credential Manager.
///
/// Mora has no licensing and no code reads these entries any more, so keeping them would leave
/// credentials at rest that serve no purpose and that a user cannot see or clear from the app. Best effort and silent: a missing entry is the
/// normal case, and a Credential Manager that refuses is not a reason to fail a launch.
///
/// Destination keys, the publish token and the overlay token live under different accounts and
/// are deliberately untouched - retiring licensing must not cost a user their saved setup.
fn forget_legacy_licence_credential() {
    for account in CRED_ACCT_LEGACY_LICENCES {
        if let Ok(entry) = cred(account) {
            let _ = entry.delete_credential();
        }
    }
}

/// One-time launch steps for settings saved by versions before 3.0.0. Version 1: YouTube outputs
/// move to TLS and the paid builds' licence credentials are deleted. Each step runs until it
/// succeeds once, then never again.
const SCHEMA_VERSION: u32 = 1;
const SCHEMA_FILE: &str = "schema-version";

fn saved_schema(dir: &std::path::Path) -> u32 {
    std::fs::read_to_string(dir.join(SCHEMA_FILE))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn save_schema(dir: &std::path::Path) {
    let saved = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(dir.join(SCHEMA_FILE), SCHEMA_VERSION.to_string()));
    if let Err(error) = saved {
        tracing::warn!(%error, "could not record the settings version; the upgrade steps run again next launch");
    }
}

/// Stable OBS and badge links. Only an explicitly absent entry can be created.
fn load_or_create_token(account: &str) -> Result<String, String> {
    let entry = cred(account)?;
    match entry.get_password() {
        Ok(token) if !token.is_empty() => Ok(token),
        Err(keyring::Error::NoEntry) => {
            let token = streamshift_relay::gen_publish_token();
            entry
                .set_password(&token)
                .map_err(|error| error.to_string())?;
            Ok(token)
        }
        _ => Err(KEY_UNREADABLE.into()),
    }
}

fn startup_token(account: &str) -> String {
    load_or_create_token(account).unwrap_or_else(|_| {
        tracing::warn!(account, "saved local key unavailable");
        String::new()
    })
}

/// Reject a destination list the relay could not honour, before anything is persisted or
/// pushed live. Stable IDs join config to relay status; names remain unique labels.
fn validate_destinations(list: &[Destination]) -> Result<(), DestinationEditError> {
    if list.len() > MAX_TARGETS {
        return Err(DestinationEditError::Worded {
            message: "Mora supports up to {count} outputs.",
            fields: BTreeMap::from([("count", MAX_TARGETS.to_string())]),
        });
    }
    for (i, d) in list.iter().enumerate() {
        if !["landscape", "vertical"].contains(&d.orientation.as_str()) {
            return Err("Choose landscape or vertical.".into());
        }
        if d.id.is_empty() || list[..i].iter().any(|other| other.id == d.id) {
            return Err("destination identity is missing or duplicated".into());
        }
        if d.name.trim().is_empty() {
            return Err("Every output needs a name.".into());
        }
        // parse_rtmp_url's errors are static strings ("URL missing stream key", …) and
        // never echo the URL, so they are safe to hand to the webview.
        if let Some(settings) = &d.tiktok {
            settings.validate()?;
            if !d.url.is_empty() {
                return Err("Managed TikTok must not store a stream key.".into());
            }
            if list[..i].iter().any(|other| other.tiktok.is_some()) {
                return Err("Only one managed TikTok output is supported.".into());
            }
        } else {
            rtmp::parse_rtmp_url(&d.url).map_err(|e| format!("{}: {e}", d.name))?;
        }
        // Refused here, before the relay takes a list Windows then cannot save.
        if !destination_store::fits(d) {
            return Err(DestinationEditError::Worded {
                message: "“{name}” is too long to save. Check its server URL and stream key.",
                fields: BTreeMap::from([("name", d.name.chars().take(80).collect())]),
            });
        }
        if list[..i]
            .iter()
            .any(|o| o.name.eq_ignore_ascii_case(&d.name))
        {
            return Err(DestinationEditError::Worded {
                message: "Two outputs are named “{name}”.",
                fields: BTreeMap::from([("name", d.name.clone())]),
            });
        }
    }
    Ok(())
}

const KEY_UNREADABLE: &str =
    "Could not read the saved OBS or delay badge key. Restart Mora and try again.";

impl Destination {
    /// The video this output carries; anything but "vertical" is landscape.
    fn video(&self) -> Orientation {
        if self.orientation == "vertical" {
            Orientation::Vertical
        } else {
            Orientation::Landscape
        }
    }
}

/// The relay-side view of the destination list.
fn specs(list: &[Destination]) -> Vec<TargetSpec> {
    list.iter()
        .filter(|d| d.tiktok.is_none())
        .map(|d| TargetSpec {
            orientation: d.video(),
            id: d.id.clone(),
            name: d.name.clone(),
            url: d.url.clone(),
            enabled: d.enabled,
            vod_track: streamshift_relay::egress::takes_vod_track(&d.url),
        })
        .collect()
}

/// Session credentials are joined only at the transport boundary, never persisted back
/// into the configuration or sent to the webview.
async fn runtime_specs(state: &AppState, list: &[Destination]) -> Vec<TargetSpec> {
    let mut out = specs(list);
    if let Some(service) = &state.tiktok {
        if let Some((id, url)) = service.binding().await {
            if let Some(d) = list
                .iter()
                .find(|d| d.id == id && d.enabled && d.tiktok.is_some())
            {
                out.push(TargetSpec {
                    id: d.id.clone(),
                    name: d.name.clone(),
                    url,
                    enabled: true,
                    orientation: d.video(),
                    vod_track: false,
                });
            }
        }
    }
    out
}

fn tiktok_service(state: &AppState) -> Result<&Arc<tiktok_live::Service>, String> {
    state
        .tiktok
        .as_ref()
        .ok_or_else(|| tiktok_live::MISSING.into())
}
#[tauri::command]
async fn tiktok_status(state: State<'_, AppState>) -> Result<tiktok_live::Snapshot, String> {
    Ok(tiktok_service(&state)?.snapshot().await)
}
#[tauri::command]
async fn tiktok_check_access(state: State<'_, AppState>) -> Result<(), String> {
    tiktok_service(&state)?.check_access().await
}
#[tauri::command]
fn tiktok_access_help(kind: String) -> Result<(), String> {
    let url = tiktok_live::access_help_url(&kind).ok_or("Choose a TikTok access help action.")?;
    if !shell_open(std::ffi::OsStr::new(url)) {
        return Err("Could not open TikTok access help in your browser.".into());
    }
    Ok(())
}
#[tauri::command]
fn donation_info() -> Result<donation::DonationInfo, String> {
    donation::info()
}
#[tauri::command]
fn open_donation_wallet() -> Result<(), String> {
    if !shell_open(std::ffi::OsStr::new(&donation::payment_link())) {
        return Err("Could not open your Solana wallet.".into());
    }
    Ok(())
}
#[tauri::command]
async fn tiktok_connect(token: String, state: State<'_, AppState>) -> Result<(), String> {
    tiktok_service(&state)?.connect(token).await
}
#[tauri::command]
async fn tiktok_login(state: State<'_, AppState>) -> Result<(), String> {
    tiktok_service(&state)?.login().await
}
#[tauri::command]
async fn tiktok_cancel_login(state: State<'_, AppState>) -> Result<(), String> {
    tiktok_service(&state)?.cancel_login().await
}
#[tauri::command]
async fn tiktok_disconnect(state: State<'_, AppState>) -> Result<(), String> {
    tiktok_service(&state)?.disconnect().await
}
#[tauri::command]
async fn tiktok_confirm_ended(state: State<'_, AppState>) -> Result<(), String> {
    tiktok_service(&state)?.confirm_ended().await
}
#[tauri::command]
async fn tiktok_categories(
    query: String,
    state: State<'_, AppState>,
) -> Result<Vec<tiktok_live::Category>, String> {
    tiktok_service(&state)?.categories(&query).await
}
#[tauri::command]
async fn save_tiktok_output(
    id: Option<String>,
    name: String,
    orientation: String,
    settings: tiktok_live::Settings,
    state: State<'_, AppState>,
) -> Result<(), DestinationEditError> {
    tiktok_service(&state)?;
    let _edit = state.destination_mutation.lock().await;
    settings.validate()?;
    if let Some(h) = state.relay.lock().await.as_ref() {
        if h.is_broadcasting().await {
            return Err("To edit TikTok, stop streaming and let the delay finish.".into());
        }
    }
    let mut next = state.destinations.lock().await.clone();
    let name = if name.trim().is_empty() {
        "TikTok".into()
    } else {
        name.trim().to_string()
    };
    let existing = id.is_some();
    let id = id.unwrap_or_else(streamshift_relay::gen_publish_token);
    if let Some(d) = next.iter_mut().find(|d| d.id == id && d.tiktok.is_some()) {
        d.name = name;
        d.orientation = orientation;
        d.tiktok = Some(settings);
    } else {
        if existing {
            return Err("Managed TikTok output no longer exists. Refresh Outputs.".into());
        }
        next.push(Destination {
            id: id.clone(),
            name,
            orientation,
            tiktok: Some(settings),
            url: String::new(),
            enabled: true,
        });
    }
    apply_destinations(&state, next, id, persist_destinations).await
}

/// Provider HTTP stays outside the ingest/pacing tasks and outside all app/relay locks.
/// Panel reads never trigger side effects; the watcher works while the panel is hidden.
async fn run_tiktok_watch(app: tauri::AppHandle) {
    let mut last_binding = None;
    let mut last_broadcast = None;
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let state = app.state::<AppState>();
        let Some(service) = &state.tiktok else { return };
        let _observation = state.tiktok_observation.lock().await;
        if state.restarting.load(Ordering::SeqCst) {
            return;
        }
        let (config, active, ready, broadcast) = {
            let _edit = state.destination_mutation.lock().await;
            let config = state
                .destinations
                .lock()
                .await
                .iter()
                .find(|d| d.enabled && d.tiktok.is_some())
                .cloned();
            let relay = state.relay.lock().await;
            let (active, ready, broadcast) =
                if let (Some(h), Some(d)) = (relay.as_ref(), config.as_ref()) {
                    let (broadcast, inputs) = h.observations().await;
                    let input = inputs.iter().find(|(o, _)| *o == d.video());
                    let active = input.is_some_and(|(_, s)| s.broadcasting);
                    (
                        active,
                        input.is_some_and(|(_, s)| {
                            s.broadcasting && s.buffered_bytes > 0 && s.starting_in_ms <= 5000
                        }),
                        active.then_some(broadcast.broadcast_id),
                    )
                } else {
                    (false, false, None)
                };
            (config, active, ready, broadcast)
        };
        if last_broadcast.is_some() && broadcast.is_some() && last_broadcast != broadcast {
            service.observe(None, false, false).await;
        }
        last_broadcast = broadcast;
        let settings = config
            .as_ref()
            .and_then(|d| d.tiktok.clone().map(|s| (d.id.as_str(), s)));
        service.observe(settings, active, ready).await;
        let _edit = state.destination_mutation.lock().await;
        // A slow provider call may outlive the input. Do not connect a newly-created room
        // after its broadcast ended; the next observer iteration closes it instead.
        let binding = service.binding().await;
        if binding != last_binding {
            let saved = state.destinations.lock().await.clone();
            if let Some(h) = state.relay.lock().await.as_ref() {
                if (binding.is_none() || h.is_broadcasting().await)
                    && h.set_targets(runtime_specs(&state, &saved).await)
                        .await
                        .is_ok()
                {
                    last_binding = binding;
                }
            } else {
                last_binding = None;
            }
        }
    }
}

/// `message` is an English template the panel translates; `{name}` takes the value of that
/// name from `fields`.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum DestinationEditError {
    Rejected(String),
    Worded {
        message: &'static str,
        fields: BTreeMap<&'static str, String>,
    },
    Applied {
        message: &'static str,
        fields: BTreeMap<&'static str, String>,
        applied_id: String,
    },
}
impl From<String> for DestinationEditError {
    fn from(message: String) -> Self {
        Self::Rejected(message)
    }
}
impl From<&str> for DestinationEditError {
    fn from(message: &str) -> Self {
        Self::Rejected(message.into())
    }
}

/// Apply an edited destination list: validate, push it to a running relay, persist it,
/// then install the session configuration. Ordered so a rejected edit changes nothing, and so a live broadcast
/// keeps publishing - destination edits go through the running pool and never restart
/// the relay.
async fn apply_destinations<P, F>(
    state: &AppState,
    next: Vec<Destination>,
    applied_id: String,
    persist: P,
) -> Result<(), DestinationEditError>
where
    P: FnOnce(Vec<Destination>) -> F,
    F: std::future::Future<Output = Result<(), String>>,
{
    if state.destination_load_error {
        return Err(destination_store::UNAVAILABLE.into());
    }
    validate_destinations(&next)?;

    // Lock order is always relay → destinations, and never both at once.
    if let Some(h) = state.relay.lock().await.as_ref() {
        h.set_targets(runtime_specs(state, &next).await)
            .await
            .map_err(|e| e.to_string())?;
    }
    // Persistence runs off-thread; a failed write leaves the accepted session edit active.
    let saved = persist(next.clone()).await;
    *state.destinations.lock().await = next;
    saved.map_err(|e| DestinationEditError::Applied {
        message: "Outputs work until Mora closes but weren't saved. Save again. {reason}",
        fields: BTreeMap::from([("reason", e)]),
        applied_id,
    })
}

async fn persist_destinations(next: Vec<Destination>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || destination_store::persist(&next))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
}

enum DestinationEdit {
    Add(Destination),
    Update {
        orientation: Option<String>,
        id: String,
        name: Option<String>,
        url: Option<String>,
        key: Option<String>,
        enabled: Option<bool>,
    },
    Remove(String),
    /// Switch a saved Twitch or Kick output from plain RTMP to RTMPS on 443, in-place.
    UseRtmps(String),
}

/// The RTMPS form of a plain-RTMP Twitch or Kick URL, or `None` when it is already
/// encrypted or the service is not one whose ingest is known to accept RTMPS on 443.
fn rtmps_url(url: &str) -> Option<String> {
    let t = rtmp::parse_rtmp_url(url).ok()?;
    if t.tls {
        return None;
    }
    match streamshift_relay::egress::service_for_host(&t.host) {
        "twitch" | "kick" => Some(format!("rtmps://{}:443/{}/{}", t.host, t.app, t.key)),
        _ => None,
    }
}

/// One transaction boundary for every row edit, shared with relay startup. The persistence
/// function is the only external boundary: tests can pause/fail it without opening credentials.
async fn edit_destinations<P, F>(
    state: &AppState,
    edit: DestinationEdit,
    persist: P,
) -> Result<(), DestinationEditError>
where
    P: FnOnce(Vec<Destination>) -> F,
    F: std::future::Future<Output = Result<(), String>>,
{
    let _edit = state.destination_mutation.lock().await;
    let mut next = state.destinations.lock().await.clone();
    let applied_id = match &edit {
        DestinationEdit::Add(d) => d.id.clone(),
        DestinationEdit::Update { id, .. }
        | DestinationEdit::Remove(id)
        | DestinationEdit::UseRtmps(id) => id.clone(),
    };
    let touched = match &edit {
        DestinationEdit::Update { id, .. }
        | DestinationEdit::Remove(id)
        | DestinationEdit::UseRtmps(id) => Some(id),
        DestinationEdit::Add(_) => None,
    };
    if touched.is_some_and(|id| next.iter().any(|d| &d.id == id && d.tiktok.is_some())) {
        if let Some(h) = state.relay.lock().await.as_ref() {
            if h.is_broadcasting().await {
                return Err("To edit TikTok, stop streaming and let the delay finish.".into());
            }
        }
    }
    match edit {
        DestinationEdit::Add(d) => next.push(d),
        DestinationEdit::Update {
            orientation,
            id,
            name,
            url,
            key,
            enabled,
        } => {
            let d = next
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or("That output no longer exists. Refresh Outputs.")?;
            if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
                d.name = n.trim().into();
            }
            if let Some(u) = url.filter(|u| !u.trim().is_empty()) {
                d.url = u.trim().into();
            }
            if let Some(key) = key.filter(|k| !k.trim().is_empty()) {
                let parsed = rtmp::parse_rtmp_url(&d.url).map_err(|e| e.to_string())?;
                let prefix = d
                    .url
                    .strip_suffix(&parsed.key)
                    .ok_or("Could not replace the saved key.")?;
                d.url = format!("{prefix}{}", key.trim());
            }
            if let Some(e) = enabled {
                d.enabled = e;
            }
            if let Some(orientation) = orientation {
                d.orientation = orientation;
            }
        }
        DestinationEdit::UseRtmps(id) => {
            let d = next
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or("That output no longer exists. Refresh Outputs.")?;
            d.url = rtmps_url(&d.url)
                .ok_or("Only unencrypted Twitch and Kick outputs can switch to RTMPS here.")?;
        }
        DestinationEdit::Remove(id) => next.retain(|d| d.id != id),
    }
    apply_destinations(state, next, applied_id, persist).await
}

/// Start (or restart) the relay with the saved destinations. The ingest port is exclusive,
/// so a restart must stop the old relay first; the guard is held across stop→start so two
/// concurrent starts cannot race for the port or leave a handle orphaned.
///
/// `delay` is the delay the relay starts with, so an OBS publish that arrives the moment the
/// relay is listening is already held for it instead of starting live.
async fn do_start(state: &AppState, max_delay: u32, delay: Option<u32>) -> Result<(), String> {
    let _edit = state.destination_mutation.lock().await;
    do_start_inner(state, max_delay, delay, false).await
}

async fn do_start_inner(
    state: &AppState,
    max_delay: u32,
    delay: Option<u32>,
    only_if_absent: bool,
) -> Result<(), String> {
    if state.destination_load_error {
        return Err(destination_store::UNAVAILABLE.into());
    }
    if state.publish_token.is_empty() || state.vertical_publish_token.is_empty() {
        return Err(KEY_UNREADABLE.into());
    }
    let targets = {
        let list = state.destinations.lock().await.clone();
        if list.is_empty() {
            return Err("Add an output first".into());
        }
        if !list.iter().any(|d| d.enabled) {
            return Err("Every output is switched off".into());
        }
        runtime_specs(state, &list).await
    };
    let max_delay_secs = max_delay.clamp(1, HARD_CAP_MAX_DELAY_SECS);
    let _transition = state.delay_control.lock().await;
    let mut guard = state.relay.lock().await;
    // Checked *under the relay lock*: the updater sets this flag while holding the same lock
    // (only after confirming nothing is broadcasting), so the two calls are totally ordered.
    // Once the updater has committed, no relay can start behind its back and be killed by the
    // imminent restart.
    if state.update_installing.load(Ordering::SeqCst) {
        return Err("Mora is installing an update. Streaming resumes once it restarts.".into());
    }
    if state.restarting.load(Ordering::SeqCst) {
        return Err("Restarting Mora…".into());
    }
    if only_if_absent && guard.is_some() {
        return Ok(());
    }
    let previous_target = if let Some(old) = guard.as_ref() {
        (old.snapshot().await.chosen_ms.max(0) / 1000) as u32
    } else {
        0
    };
    let core = Config {
        relay_port: state.ingest_port,
        max_delay_secs,
        // A restart without an explicit delay retains the chosen one. Splices and
        // the UI use two-second GOP steps; clamp before the new listener accepts OBS.
        default_delay_secs: delay.unwrap_or(previous_target).min(max_delay_secs) / 2 * 2,
        ..Config::default()
    };
    core.validate().map_err(|e| e.to_string())?;
    if let Some(old) = guard.as_ref() {
        if !old.quiesce_if_idle().await {
            return Err(
                "Stop broadcasting before restarting the relay or changing its longest delay."
                    .into(),
            );
        }
    }
    if let Some(old) = guard.take() {
        old.shutdown().await;
    }
    let handle = RelayHandle::start(RelayConfig {
        vertical_publish_token: Some(state.vertical_publish_token.clone()),
        relay_port: state.ingest_port,
        publish_token: state.publish_token.clone(),
        targets,
        core,
    })
    .await
    .map_err(|error| relay_start_error(error.as_ref(), state.ingest_port))?;
    *guard = Some(handle);
    Ok(())
}

/// Another program holding Mora's port is the one start failure the streamer can clear, so it
/// says how. Windows reports a port it has reserved as a permission error.
fn relay_start_error(error: &(dyn std::error::Error + 'static), port: u16) -> String {
    use std::io::ErrorKind::{AddrInUse, PermissionDenied};
    let taken = std::iter::successors(Some(error), |cause| cause.source()).any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| matches!(io.kind(), AddrInUse | PermissionDenied))
    });
    if taken {
        tracing::warn!(port, "the OBS port is taken");
        return format!("Another app is using port {port}, which OBS needs to reach Mora. Close that app, then try again.");
    }
    error.to_string()
}

/// A destination as the webview sees it: identity and live status only. The URL - and so
/// the stream key - deliberately never crosses the IPC boundary.
#[derive(Serialize)]
struct DestinationDto {
    tiktok: Option<tiktok_live::Settings>,
    orientation: String,
    /// Persistent identity; stale commands cannot target a replacement row.
    id: String,
    name: String,
    /// Ingest host, so the UI can show *where* it publishes without showing the key.
    host: String,
    /// "twitch" | "youtube" | "tiktok" | "kick" | "custom", derived from the host only.
    service: &'static str,
    /// False for plain `rtmp://`, where the key crosses the internet unencrypted.
    encrypted: bool,
    enabled: bool,
    /// "idle" | "connecting" | "live" | "retrying" | "off" - "off" while stopped.
    state: String,
    error: Option<String>,
    /// A manual TikTok key was refused; the panel offers Fix key instead of Edit.
    key_rejected: bool,
    dropped: u64,
    /// Units not sent while this destination restarted on a keyframe, and how many times
    /// it fell too far behind and skipped ahead. Both are content viewers did not see.
    /// The unit count is for the support report only; the panel reads the skips.
    #[serde(skip)]
    skipped: u64,
    catch_up_skips: u64,
}

/// What the webview polls each tick.
#[derive(Serialize)]
struct InputDto {
    orientation: &'static str,
    connected: bool,
    state: &'static str,
    delay_ms: i64,
    buffered_ms: i64,
    buffered_bytes: u64,
    capacity_bytes: u64,
    pace_error_ms: i64,
    forced_cuts: u64,
    timing_resets: u64,
    timing_reset_ms: u64,
    input_bytes_per_sec: u64,
    gop_ms: i64,
    error: Option<String>,
}
impl From<(streamshift_relay::egress::Orientation, rtmp::Snapshot)> for InputDto {
    fn from((orientation, s): (streamshift_relay::egress::Orientation, rtmp::Snapshot)) -> Self {
        Self {
            orientation: match orientation {
                streamshift_relay::egress::Orientation::Landscape => "landscape",
                streamshift_relay::egress::Orientation::Vertical => "vertical",
            },
            connected: s.obs_connected,
            state: s.conn,
            delay_ms: s.delay_ms,
            buffered_ms: s.reachable_ms,
            buffered_bytes: s.buffered_bytes,
            capacity_bytes: s.capacity_bytes,
            pace_error_ms: s.pace_error_ms,
            forced_cuts: s.forced_cuts,
            timing_resets: s.timing_resets,
            timing_reset_ms: s.timing_reset_ms,
            input_bytes_per_sec: s.input_bytes_per_sec,
            gop_ms: s.observed_gop_ms,
            error: s.error,
        }
    }
}

#[derive(Serialize)]
struct StateDto {
    inputs: Vec<InputDto>,
    vertical_publish_token: String,
    /// TikTok through Streamlabs is compiled into this build.
    tiktok_managed: bool,
    runtime: app_logging::RuntimeInfo,
    logging: app_logging::LogStatus,
    conn: String,
    /// The delay viewers are getting now: 0 until output has started.
    delay_ms: i64,
    /// Output has reached the destinations for this broadcast.
    output_started: bool,
    /// OBS is publishing but output waits for the delay to fill: time until it starts.
    starting_in_ms: i64,
    /// OBS stopped and the delayed tail is airing: time until the broadcast ends.
    ending_in_ms: i64,
    target_ms: i64,
    /// The delay the user asked for. `lowered_to_ms` is set while this broadcast runs at less
    /// because its bitrate leaves no room; the next broadcast starts at `chosen_ms`.
    chosen_ms: i64,
    lowered_to_ms: Option<i64>,
    /// Deepest delay the ring can satisfy right now. Climbs toward `target_ms` while a
    /// large delay is still filling; the webview shows "building buffer" until it catches
    /// up so a capped delay reads as progress, not a stuck number.
    reachable_ms: i64,
    buffered_bytes: u64,
    /// Measured keyframe interval of the incoming stream, in ms; `0` until two keyframes have
    /// arrived. An observation of what OBS actually sent, so before OBS connects the check reads
    /// "not measured yet" rather than "fine".
    gop_ms: i64,
    achievable_max_delay_ms: i64,
    input_bytes_per_sec: u64,
    broadcasting: bool,
    elapsed_ms: u64,
    // ---- quality counters, for the Health screen ----
    //
    // Cumulative for the life of the engine. The screen reports *changes* in these, because
    // a running total answers "were there drops" but never the question that matters,
    // "when" - twelve in one burst is a network blip, twelve spread evenly is a fault.
    forced_cuts: u64,
    /// Every packet this **broadcast** has dropped, across every destination - including any
    /// the user has since switched off or removed. The Health verdict consumes this rather
    /// than summing the visible rows: a row can disappear while the packets it lost remain a
    /// true fact about the broadcast still running (`session_losses`).
    dropped_total: u64,
    /// The same, for units skipped (support report only) and catch-up skips.
    #[serde(skip)]
    skipped_total: u64,
    catch_up_skips_total: u64,
    /// Times output fell more than 3 s behind and restarted its timing with media waiting,
    /// and the delay those restarts added. Drift correction takes it back slowly; setting
    /// the delay again removes it at once.
    timing_resets: u64,
    timing_reset_ms: u64,
    /// How regularly the egress pump ran this broadcast. Support report only.
    #[serde(skip)]
    pump_cadence: CadenceSummary,
    error: Option<String>,
    running: bool,
    publish_token: String,
    ingest_url: String,
    destinations: Vec<DestinationDto>,
    /// Whether the on-stream delay badge is currently being served.
    overlay_enabled: bool,
    /// The browser-source URL to paste into OBS. Carries the overlay token, which gates
    /// only the delay value - no stream key is reachable through it.
    overlay_url: String,
    restart_blocker: Option<&'static str>,
}

/// Project saved destinations + live status onto the webview DTOs, merging by stable
/// destination id. While the relay is stopped there are no snapshots, so the host
/// is re-parsed from the saved URL and every row reads "off"/"idle".
///
/// This is the exact field projection that drops each destination's URL - and so its stream
/// key - at the IPC boundary. It is a free function, separate from `get_state`'s async
/// plumbing, so a regression test can serialize its output and prove no key ever crosses.
fn destination_dtos(saved: &[Destination], live: &[TargetSnapshot]) -> Vec<DestinationDto> {
    saved
        .iter()
        .map(|d| {
            let snap = live.iter().find(|s| s.destination_id == d.id);
            let parsed = rtmp::parse_rtmp_url(&d.url).ok();
            let host = match snap {
                Some(s) => s.host.clone(),
                None => parsed.as_ref().map(|t| t.host.clone()).unwrap_or_default(),
            };
            let service = if d.tiktok.is_some() {
                "tiktok"
            } else {
                streamshift_relay::egress::service_for_host(&host)
            };
            let encrypted = parsed.as_ref().is_some_and(|t| t.tls);
            let state = match snap {
                Some(s) => s.state.to_string(),
                None if d.enabled => "idle".to_string(),
                None => "off".to_string(),
            };
            DestinationDto {
                tiktok: d.tiktok.clone(),
                orientation: d.orientation.clone(),
                id: d.id.clone(),
                name: d.name.clone(),
                host,
                service,
                encrypted,
                enabled: d.enabled,
                state,
                error: snap.and_then(|s| s.error.as_ref()).map(|error| {
                    if d.tiktok.is_some() && error == streamshift_relay::egress::TIKTOK_KEY_REJECTED {
                        "TikTok rejected this broadcast. Stop streaming, let the delay finish, then start again.".into()
                    } else { error.clone() }
                }),
                key_rejected: d.tiktok.is_none()
                    && snap.and_then(|s| s.error.as_deref())
                        == Some(streamshift_relay::egress::TIKTOK_KEY_REJECTED),
                dropped: snap.map(|s| s.dropped).unwrap_or(0),
                skipped: snap.map(|s| s.skipped).unwrap_or(0),
                catch_up_skips: snap.map(|s| s.catch_up_skips).unwrap_or(0),
            }
        })
        .collect()
}

/// Services the enabled outputs publish to, from their hosts only.
fn output_service(d: &Destination) -> Option<&'static str> {
    if d.tiktok.is_some() {
        Some("tiktok")
    } else {
        rtmp::parse_rtmp_url(&d.url)
            .ok()
            .map(|t| streamshift_relay::egress::service_for_host(&t.host))
    }
}
fn enabled_output_services(saved: &[Destination]) -> Vec<&'static str> {
    saved
        .iter()
        .filter(|d| d.enabled)
        .filter_map(output_service)
        .collect()
}
/// Every output as the alerts, the last-stream summary, Health and the viewers dock see it. A
/// managed TikTok output joins the relay only once Streamlabs opens its room, so one whose room
/// failed is added here instead of being missing from all four.
async fn observed_outputs(
    state: &AppState,
    mut targets: Vec<TargetSnapshot>,
) -> Vec<TargetSnapshot> {
    let failed = match &state.tiktok {
        // An error left from an earlier broadcast is not this one's until it is tried again.
        Some(service) => {
            let room = service.snapshot().await;
            room.error
                .filter(|_| room.phase == "error" || room.needs_recovery)
        }
        None => Some(tiktok_live::MISSING.into()),
    };
    let Some(error) = failed else { return targets };
    for d in state.destinations.lock().await.iter() {
        let known = targets.iter().any(|t| t.destination_id == d.id);
        if d.enabled && d.tiktok.is_some() && !known {
            targets.push(TargetSnapshot {
                id: 0,
                destination_id: d.id.clone(),
                name: d.name.clone(),
                host: String::new(),
                state: "error",
                enabled: true,
                error: Some(error.clone()),
                dropped: 0,
                skipped: 0,
                catch_up_skips: 0,
            });
        }
    }
    targets
}

/// What the viewers dock shows of the broadcast: Mora's on-air clock, and each platform whose
/// outputs are all down (retrying or not taking video) while Mora is on air (one live output of a platform keeps it up).
fn dock_air(
    saved: &[Destination],
    snap: &rtmp::Snapshot,
    targets: &[streamshift_relay::egress::TargetSnapshot],
    now: std::time::Instant,
) -> audience::Air {
    let mut retrying = [false; 4];
    let mut live = [false; 4];
    for d in saved.iter().filter(|d| d.enabled) {
        let Some(slot) = output_service(d).and_then(|service| {
            ["twitch", "youtube", "tiktok", "kick"]
                .iter()
                .position(|s| *s == service)
        }) else {
            continue;
        };
        match targets
            .iter()
            .find(|t| t.destination_id == d.id)
            .map(|t| t.state)
        {
            Some("live") => live[slot] = true,
            Some(state) if health::output_down(state) => retrying[slot] = true,
            _ => {}
        }
    }
    let airing = snap.broadcasting && snap.output_started;
    audience::Air {
        since: snap
            .broadcasting
            .then(|| now.checked_sub(Duration::from_millis(snap.elapsed_ms)))
            .flatten(),
        dropped: std::array::from_fn(|slot| airing && retrying[slot] && !live[slot]),
    }
}

/// Every value in a destination list that must never survive into support text: the full RTMP URL
/// and, separately, the stream key inside it - the part that stays recognisable if it is echoed
/// back through a destination *name* or a backend error string.
///
/// The counterpart to [`destination_dtos`]: both are sync free functions over the same slice, so a
/// caller holding the destinations lock can derive the display projection and the redaction list
/// from one snapshot. Deriving them from two separate locks is a leak - an edit landing in between
/// leaves the old key in the rendered report and out of the scrub list.
fn destination_redactions(saved: &[Destination]) -> Vec<String> {
    let mut out = Vec::with_capacity(saved.len() * 2);
    for d in saved {
        out.push(d.url.clone());
        if let Ok(t) = rtmp::parse_rtmp_url(&d.url) {
            out.push(t.key);
        }
    }
    out
}

async fn extend_tiktok_secrets(state: &AppState, secrets: &mut Vec<String>) {
    if let Some(service) = &state.tiktok {
        secrets.extend(service.secrets().await);
    }
}

/// Every secret Mora holds, for scrubbing text that leaves it: the support report, the
/// last-stream summary and notifications. Reads Windows Credential Manager, so not per tick.
async fn report_secrets(state: &AppState, audience: &audience::Service) -> Vec<String> {
    let mut secrets = destination_redactions(&state.destinations.lock().await);
    secrets.extend([
        state.publish_token.clone(),
        state.vertical_publish_token.clone(),
        state.overlay_token.clone(),
    ]);
    secrets.extend(audience.secrets().await);
    extend_tiktok_secrets(state, &mut secrets).await;
    if let Ok(Ok(Some(password))) = tokio::task::spawn_blocking(obs_scenes::password).await {
        secrets.push(password);
    }
    secrets
}

#[tauri::command]
async fn get_state(state: State<'_, AppState>) -> Result<StateDto, String> {
    let _edit = state.destination_mutation.lock().await;
    Ok(state_dto(&state).await)
}

/// The state payload, built once so both `get_state` and the support report read the same
/// numbers rather than sampling the relay twice and disagreeing.
async fn state_dto(state: &AppState) -> StateDto {
    state_dto_inner(state, None).await
}

/// As [`state_dto`], but also hands back what has to be scrubbed out of any text rendered from the
/// returned DTO.
///
/// `redactions` is extended from the *same* `destinations` guard that produced the DTO's rows, so
/// the two can never describe different destination lists. Lock order is unchanged (relay, then
/// destinations). The relay guard is held across its own snapshot reads, so nothing those
/// reads wait for may take it.
async fn state_dto_inner(state: &AppState, redactions: Option<&mut Vec<String>>) -> StateDto {
    let overlay_enabled = state.overlay.lock().await.is_some();
    let relay = state.relay.lock().await;
    let (snap, inputs, running, live, losses) = match relay.as_ref() {
        Some(h) => {
            let (snapshot, inputs) = h.observations().await;
            (
                snapshot,
                inputs.into_iter().map(InputDto::from).collect(),
                true,
                h.target_snapshots().await,
                h.session_losses().await,
            )
        }
        None => (
            rtmp::Snapshot::default(),
            vec![],
            false,
            Vec::new(),
            Losses::default(),
        ),
    };
    drop(relay);

    let saved = state.destinations.lock().await;
    let mut destinations = destination_dtos(&saved, &live);
    if let Some(sink) = redactions {
        sink.extend(destination_redactions(&saved));
    }
    drop(saved);
    if let Some(service) = &state.tiktok {
        let managed = service.snapshot().await;
        for d in destinations.iter_mut().filter(|d| d.tiktok.is_some()) {
            d.encrypted = managed.encrypted.unwrap_or(false);
            if let Some(error) = &managed.error {
                d.error = Some(error.clone());
                d.state = "error".into();
            } else if d.enabled && ["preparing", "ending"].contains(&managed.phase) {
                d.state = if managed.phase == "preparing" {
                    "connecting"
                } else {
                    "ending"
                }
                .into();
            }
        }
    } else {
        for d in destinations.iter_mut().filter(|d| d.tiktok.is_some()) {
            d.error = Some(tiktok_live::MISSING.into());
            d.state = "error".into();
        }
    }

    StateDto {
        inputs,
        vertical_publish_token: state.vertical_publish_token.clone(),
        tiktok_managed: cfg!(feature = "streamlabs-tiktok"),
        runtime: app_logging::runtime_info().clone(),
        logging: app_logging::status(),
        conn: snap.conn.to_string(),
        delay_ms: snap.delay_ms,
        output_started: snap.output_started,
        starting_in_ms: snap.starting_in_ms,
        ending_in_ms: snap.ending_in_ms,
        target_ms: snap.target_ms,
        chosen_ms: snap.chosen_ms,
        lowered_to_ms: snap.lowered_to_ms,
        reachable_ms: snap.reachable_ms,
        buffered_bytes: snap.buffered_bytes,
        gop_ms: snap.observed_gop_ms,
        achievable_max_delay_ms: snap.achievable_max_delay_ms,
        input_bytes_per_sec: snap.input_bytes_per_sec,
        broadcasting: snap.broadcasting,
        elapsed_ms: snap.elapsed_ms,
        forced_cuts: snap.forced_cuts,
        dropped_total: losses.dropped,
        skipped_total: losses.skipped,
        catch_up_skips_total: losses.catch_up_skips,
        timing_resets: snap.timing_resets,
        timing_reset_ms: snap.timing_reset_ms,
        pump_cadence: snap.pump_cadence,
        error: snap.error.or_else(|| {
            if state.destination_load_error {
                Some(destination_store::UNAVAILABLE.to_owned())
            } else if state.publish_token.is_empty()
                || state.vertical_publish_token.is_empty()
                || state.overlay_token.is_empty()
            {
                Some(KEY_UNREADABLE.into())
            } else {
                None
            }
        }),
        running,
        publish_token: state.publish_token.clone(),
        ingest_url: ingest_url(state),
        destinations,
        overlay_enabled,
        overlay_url: overlay_url(state),
        restart_blocker: restart_blocker(state, snap.broadcasting).await,
    }
}

// ── Support diagnostics ───────────────────────────────────────────────────────────────
//
// One button that puts a *sanitised* picture of this install on the clipboard, so a support
// conversation does not start with twenty questions. It is built by selecting fields, never by
// dumping state: the report is assembled from the handful of values below and then run through
// [`scrub`] as a second, independent line of defence.

/// Placeholder left where a secret was found. Deliberately visible: a support reader should see
/// that something was removed rather than an odd gap.
const REDACTED: &str = "[redacted]";

/// Remove every occurrence of a known secret from finished report text.
///
/// The report never *renders* a secret - it has no field for one. This exists for the paths that
/// could carry one in sideways: a destination the user happened to name after their stream key, or
/// a backend error string that quoted a URL. Belt and braces, and the thing the sentinel tests
/// actually prove.
///
/// Every non-empty value in `secrets` is redacted, however short. A short credential is still a
/// credential - a custom RTMP server can be configured with a two-character stream key - so length
/// is not evidence that a value is a coincidence. The empty string is skipped because
/// `str::replace("", _)` would splice the placeholder between every character of the report.
fn scrub(text: String, secrets: &[String]) -> String {
    let mut out = text;
    for s in secrets {
        if s.is_empty() {
            continue;
        }
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), REDACTED);
        }
    }
    out
}

/// Everything the support report is allowed to see. Nothing that is not in here can reach the
/// clipboard, which is what makes the exclusions reviewable in one place: there is no OAuth token,
/// no stream key, no chat text and no dock URL in this struct to begin with.
struct Diagnostics<'a> {
    version: &'a str,
    os: &'a str,
    state: &'a StateDto,
    update: &'a UpdateStatus,
    /// Exact values that must never appear in the output, whatever route they took to get there.
    secrets: &'a [String],
}

/// Windows edition/build, best effort. A version string is what makes a bug report reproducible,
/// and it is not personal data; if the registry read fails we say so rather than guess.
fn os_description() -> String {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        let read = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .ok()
            .map(|k| {
                let name: String = k.get_value("ProductName").unwrap_or_default();
                let display: String = k.get_value("DisplayVersion").unwrap_or_default();
                let build: String = k.get_value("CurrentBuild").unwrap_or_default();
                let ubr: u32 = k.get_value("UBR").unwrap_or(0);
                (name, display, build, ubr)
            });
        if let Some((name, display, build, ubr)) = read {
            if !name.is_empty() {
                return format!(
                    "{name} {display} (build {build}.{ubr}) {}",
                    std::env::consts::ARCH
                )
                .trim()
                .to_string();
            }
        }
    }
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Render the report. Pure and offline, so a test can assert on every line of it.
fn support_report(d: &Diagnostics) -> String {
    let s = d.state;
    let mut out = String::with_capacity(1024);
    out.push_str("Mora support diagnostics\n");
    out.push_str("Stream keys, passwords and API keys are left out. Check output names, servers and errors before you share it.\n");
    out.push_str("\n== App ==\n");
    out.push_str(&format!("version:        {}\n", d.version));
    let runtime = app_logging::runtime_info();
    out.push_str(&format!(
        "build id:       {}\nmode:           {} ({})\n",
        runtime.build_id, runtime.mode, runtime.reason
    ));
    out.push_str(&format!("os:             {}\n", d.os));
    let logging = &s.logging;
    out.push_str(&format!(
        "file logging:   {}\nlog queue:      {} records / {} bytes\nlog skipped:    {} ({} warnings/errors; {} oversized)\nlog I/O faults: {}\nlog last fault: {}\nlog flush timeout: {}\n",
        logging.state, logging.queued_records, logging.queued_bytes, logging.dropped_records,
        logging.dropped_important, logging.oversized_records, logging.write_failures,
        logging.last_error.unwrap_or("none"), logging.shutdown_timed_out,
    ));
    out.push_str(&format!(
        "build:          {}\n",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    ));

    out.push_str("\n== Relay ==\n");
    // The per-destination rows below only cover destinations that still exist,
    // so a destination that dropped packets and was then removed leaves the panel warning
    // about an incident the copied report could not show. This is the session aggregate the
    // verdict actually reads. A count, never a name, URL or key.
    out.push_str(&format!("dropped total:  {}\n", s.dropped_total));
    out.push_str(&format!(
        "skipped total:  {} units in {} catch-up skips\n",
        s.skipped_total, s.catch_up_skips_total
    ));
    out.push_str(&format!(
        "timing resets:  {} (+{} ms delay)\n",
        s.timing_resets, s.timing_reset_ms
    ));
    let c = s.pump_cadence;
    out.push_str(&format!(
        "pump cadence:   {} ticks, p50 <= {} ms, p99 <= {} ms, max {} ms, {} over {} ms\n",
        c.ticks, c.p50_ms, c.p99_ms, c.max_ms, c.late, LATE_TICK_MS
    ));
    out.push_str(&format!("running:        {}\n", s.running));
    out.push_str(&format!("obs/ingest:     {}\n", s.conn));
    for input in &s.inputs {
        out.push_str(&format!("input {}: connected={} state={} delay={} ms buffer={} ms / {} bytes (cap {}) pace error={} ms\n", input.orientation, input.connected, input.state, input.delay_ms, input.buffered_ms, input.buffered_bytes, input.capacity_bytes, input.pace_error_ms));
        out.push_str(&format!("input quality: forced cuts={} timing resets={} reset delay={} ms rate={} bytes/s GOP={} ms\n", input.forced_cuts, input.timing_resets, input.timing_reset_ms, input.input_bytes_per_sec, input.gop_ms));
        if let Some(error) = &input.error {
            out.push_str(&format!("input error: {error}\n"));
        }
    }
    out.push_str(&format!("delay:          {} ms\n", s.delay_ms));
    out.push_str(&format!("output started: {}\n", s.output_started));
    if s.starting_in_ms > 0 {
        out.push_str(&format!("starting in:    {} ms\n", s.starting_in_ms));
    }
    if s.ending_in_ms > 0 {
        out.push_str(&format!("ending in:      {} ms\n", s.ending_in_ms));
    }
    out.push_str(&format!("target delay:   {} ms\n", s.target_ms));
    out.push_str(&format!("buffered:       {} ms\n", s.reachable_ms));
    out.push_str(&format!("buffered bytes: {}\n", s.buffered_bytes));
    out.push_str(&format!(
        "keyframes:      {}\n",
        if s.gop_ms > 0 {
            format!("every {} ms (measured)", s.gop_ms)
        } else {
            "not measured yet".to_string()
        }
    ));
    out.push_str(&format!(
        "stream rate:    {}\n",
        match s.input_bytes_per_sec {
            0 => "not measured yet".to_string(),
            rate => format!("~{} kbps (measured)", rate * 8 / 1000),
        }
    ));
    out.push_str(&format!("overlay:        {}\n", s.overlay_enabled));
    if let Some(e) = &s.error {
        out.push_str(&format!("last error:     {e}\n"));
    }

    out.push_str("\n== Destinations ==\n");
    if s.destinations.is_empty() {
        out.push_str("(none configured)\n");
    }
    for dst in &s.destinations {
        // Host, not URL: `destination_dtos` already dropped the playpath, which is where the
        // stream key lives. The name is the user's own label, and goes through `scrub` in case
        // they pasted a key into it.
        out.push_str(&format!(
            "#{} {} - host {}, enabled {}, state {}, dropped {}, skipped {} ({} catch-up skips)\n",
            dst.id,
            dst.name,
            dst.host,
            dst.enabled,
            dst.state,
            dst.dropped,
            dst.skipped,
            dst.catch_up_skips
        ));
        if let Some(e) = &dst.error {
            out.push_str(&format!("    last error: {e}\n"));
        }
    }

    out.push_str("\n== Updater ==\n");
    out.push_str(&format!("phase:          {}\n", d.update.phase));
    if !d.update.version.is_empty() {
        out.push_str(&format!("version:        {}\n", d.update.version));
    }
    out.push_str(&format!("progress:       {}%\n", d.update.pct));
    out.push_str(&format!("blocking ui:    {}\n", d.update.blocking));

    scrub(out, d.secrets)
}

/// Put a sanitised diagnostic report on the clipboard-bound string the UI copies.
///
/// Read-only: it starts nothing, stops nothing and touches no credential except to build the
/// scrub list, which never leaves this function.
#[tauri::command]
async fn support_diagnostics(
    state: State<'_, AppState>,
    audience: State<'_, audience::Service>,
) -> Result<String, String> {
    // Values that must not appear even by accident. Collected, used once to scrub, dropped.
    //
    // The destination URLs and keys come back from the *same* lock that built `dto.destinations`:
    // re-locking to collect them would open a window where an edit lands in between, leaving the
    // old key rendered in the report and absent from this list.
    let mut secrets = Vec::new();
    let dto = state_dto_inner(&state, Some(&mut secrets)).await;
    let update = state
        .update
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| UpdateStatus::idle());

    secrets.extend(report_secrets(&state, &audience).await);

    Ok(support_report(&Diagnostics {
        version: env!("CARGO_PKG_VERSION"),
        os: &os_description(),
        state: &dto,
        update: &update,
        secrets: &secrets,
    }))
}

/// The OBS browser-source URL for the delay badge.
fn overlay_url(state: &AppState) -> String {
    format!(
        "http://127.0.0.1:{}/overlay?token={}",
        state.overlay_port, state.overlay_token
    )
}

/// Turn the on-stream delay badge on or off. Independent of the relay: the badge can be
/// added to OBS and checked before a single frame has been published, which is the whole
/// point of being able to see it in the preview.
#[tauri::command]
async fn set_overlay(enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    let _edit = state.panel_mutation.lock().await;
    check_panel_writable(&state)?;
    do_set_overlay(enabled, &state).await?;
    save_applied_panel_setting(&state, |s| s.badge = enabled)
}

async fn do_set_overlay(enabled: bool, state: &AppState) -> Result<(), String> {
    if enabled && state.overlay_token.is_empty() {
        return Err(KEY_UNREADABLE.into());
    }
    // Lock order: overlay → relay → destinations. The reader closure below takes the relay
    // lock, but only from inside the server task, never while this guard is held.
    let mut guard = state.overlay.lock().await;
    if enabled && guard.is_some() {
        return Ok(());
    }
    if let Some(old) = guard.take() {
        old.stop().await;
    }
    if !enabled {
        tracing::info!("delay overlay off");
        return Ok(());
    }

    let relay = Arc::clone(&state.relay);
    let read: overlay::StateFn = Arc::new(move || {
        let relay = Arc::clone(&relay);
        Box::pin(async move {
            match relay.lock().await.as_ref() {
                Some(h) => {
                    let s = h.snapshot().await;
                    // The badge is baked into frames OBS sends now, which air after the
                    // delay. Once output runs that is the ACTUAL delay, not the target: it must
                    // not announce seconds that have not been spliced in yet. Before output
                    // starts, every frame being captured will air at the target.
                    overlay::OverlayState {
                        running: true,
                        delay_ms: overlay_delay_ms(&s),
                    }
                }
                None => overlay::OverlayState::default(),
            }
        })
    });

    let language = state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .launch_language;
    let handle = overlay::start(
        state.overlay_port,
        state.overlay_token.clone(),
        read,
        language,
    )
    .await?;
    // Log the port actually bound, not the one requested - it is the first thing to check
    // when OBS shows an empty browser source.
    tracing::info!(port = handle.port(), "delay overlay on");
    *guard = Some(handle);
    Ok(())
}

#[tauri::command]
async fn audience_snapshot(
    service: State<'_, audience::Service>,
) -> Result<audience::Update, String> {
    // The panel shows chat states and settings; messages go to the docks and the browser sources.
    Ok(service.updates(None, false, "stream").await)
}
#[tauri::command]
async fn audience_connect(
    input: audience::Connect,
    service: State<'_, audience::Service>,
) -> Result<(), String> {
    service.connect(input).await
}
#[tauri::command]
async fn audience_set_enabled(
    source: String,
    enabled: bool,
    service: State<'_, audience::Service>,
) -> Result<(), String> {
    service.set_enabled(&source, enabled).await
}
#[tauri::command]
async fn audience_disconnect(
    source: String,
    service: State<'_, audience::Service>,
) -> Result<(), String> {
    service.disconnect(&source).await
}
#[tauri::command]
async fn audience_presentation(
    name_style: String,
    bubble_look: String,
    service: State<'_, audience::Service>,
) -> Result<(), String> {
    service.presentation(&name_style, &bubble_look).await
}
/// Open where to get a chat API key. Fixed URLs only; the webview names the platform.
#[tauri::command]
fn audience_key_help(source: String) -> Result<(), String> {
    let url = match source.as_str() {
        "tiktok" => "https://www.eulerstream.com/dashboard",
        "youtube" => "https://developers.google.com/youtube/v3/getting-started",
        _ => return Err("That chat needs no key.".into()),
    };
    if !shell_open(std::ffi::OsStr::new(url)) {
        return Err("Could not open the page in your browser.".into());
    }
    Ok(())
}
/// The saved chat names, bubbles and dock look, read by the panel at startup.
#[tauri::command]
async fn audience_look(service: State<'_, audience::Service>) -> Result<audience::Look, String> {
    Ok(service.look().await)
}
#[tauri::command]
async fn twitch_identity_status(
    service: State<'_, audience::Service>,
) -> Result<audience::twitch_auth::View, String> {
    Ok(service.twitch_status().await)
}
#[tauri::command]
async fn twitch_identity_start(
    service: State<'_, audience::Service>,
) -> Result<audience::twitch_auth::View, String> {
    service.twitch_start().await
}
#[tauri::command]
async fn twitch_identity_poll(
    service: State<'_, audience::Service>,
) -> Result<audience::twitch_auth::View, String> {
    service.twitch_poll().await
}
#[tauri::command]
async fn twitch_identity_cancel(
    service: State<'_, audience::Service>,
) -> Result<audience::twitch_auth::View, String> {
    Ok(service.twitch_cancel().await)
}
#[tauri::command]
async fn twitch_identity_sign_out(
    service: State<'_, audience::Service>,
) -> Result<audience::twitch_auth::View, String> {
    service.twitch_sign_out().await
}
#[tauri::command]
fn twitch_identity_open() -> Result<(), String> {
    audience::twitch_auth::open_activation()
}
#[tauri::command]
async fn audience_overlay(
    enabled: bool,
    scope: Option<String>,
    service: State<'_, audience::Service>,
) -> Result<Option<String>, String> {
    service.overlay_link(enabled, scope.as_deref()).await
}
#[tauri::command]
async fn audience_dock_status(
    service: State<'_, audience::Service>,
) -> Result<audience::dock::DockInfo, String> {
    service.start_dock().await?;
    service.dock_info().await
}
#[tauri::command]
async fn audience_dock_add_obs(
    app: tauri::AppHandle,
    viewers: Option<bool>,
    service: State<'_, audience::Service>,
    state: State<'_, AppState>,
) -> Result<&'static str, String> {
    let _edit = state.obs_ini_edit.lock().await;
    if state.restarting.load(Ordering::SeqCst) {
        return Err("Restarting Mora…".into());
    }
    service.start_dock().await?;
    let appdata = std::env::var_os("APPDATA").ok_or("OBS settings were not found.")?;
    service
        .dock_add_to_obs(
            std::path::PathBuf::from(appdata),
            obs_memory(&app)?,
            viewers.unwrap_or(false),
        )
        .await
}
/// What OBS needs to send to Mora: the same server and key Setup shows.
fn obs_stream_target(state: &AppState) -> audience::ObsStreamTarget {
    audience::ObsStreamTarget {
        server: ingest_url(state),
        key: state.publish_token.clone(),
    }
}
#[tauri::command]
async fn obs_stream_status(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<audience::ObsStreamStatus, String> {
    let appdata = std::env::var_os("APPDATA").ok_or("OBS settings were not found.")?;
    audience::obs_stream_status(appdata.into(), obs_memory(&app)?, obs_stream_target(&state)).await
}
#[tauri::command]
async fn obs_stream_set_up(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<&'static str, String> {
    let _edit = state.obs_ini_edit.lock().await;
    if state.restarting.load(Ordering::SeqCst) {
        return Err("Restarting Mora…".into());
    }
    if state.publish_token.is_empty() {
        return Err(KEY_UNREADABLE.into());
    }
    let appdata = std::env::var_os("APPDATA").ok_or("OBS settings were not found.")?;
    audience::obs_stream_set_up(appdata.into(), obs_memory(&app)?, obs_stream_target(&state)).await
}
/// The address OBS sends to.
fn ingest_url(state: &AppState) -> String {
    format!("rtmp://127.0.0.1:{}/live", state.ingest_port)
}
/// Where Mora keeps the path of the OBS it last saw running (found a portable OBS).
fn obs_memory(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|_| "OBS settings were not found.")?;
    Ok(dir.join("obs-location.json"))
}
#[tauri::command]
async fn audience_dock_in_obs(
    app: tauri::AppHandle,
    viewers: Option<bool>,
    service: State<'_, audience::Service>,
) -> Result<&'static str, String> {
    let appdata = std::env::var_os("APPDATA").ok_or("OBS settings were not found.")?;
    service
        .dock_in_obs(
            std::path::PathBuf::from(appdata),
            obs_memory(&app)?,
            viewers.unwrap_or(false),
        )
        .await
}
#[tauri::command]
async fn audience_viewers_show(
    show: String,
    service: State<'_, audience::Service>,
) -> Result<(), String> {
    service.viewers_show(&show).await
}
#[tauri::command]
async fn audience_dock_new_link(
    confirmed: bool,
    service: State<'_, audience::Service>,
) -> Result<audience::dock::DockInfo, String> {
    if !confirmed {
        return Err("Confirm making a new dock link first.".into());
    }
    service.dock_new_link().await
}
#[tauri::command]
async fn audience_dock_look(
    look: String,
    service: State<'_, audience::Service>,
) -> Result<(), String> {
    service.dock_look(&look).await
}

#[tauri::command]
async fn audience_set_settings(
    settings: audience::settings::ChatSettings,
    service: State<'_, audience::Service>,
) -> Result<(), String> {
    service.set_settings(settings).await
}
#[tauri::command]
async fn audience_emote_image(
    key: String,
    service: State<'_, audience::Service>,
) -> Result<Option<String>, String> {
    Ok(service.emote_image(&key).await)
}

#[tauri::command]
async fn set_delay(secs: i64, state: State<'_, AppState>) -> Result<(), String> {
    let _transition = state.delay_control.lock().await;
    if let Some(h) = state.relay.lock().await.as_ref() {
        // The panel locks its delay controls while the last delayed seconds air after OBS stops.
        // A press already on its way must not cut that ending off. Shortcuts still work.
        if h.snapshot().await.conn != "ending" {
            h.set_delay_secs(secs).await;
        }
    }
    Ok(())
}

/// Add a destination. `url` is the service's full ingest URL including its stream key; it
/// is stored encrypted (Credential Manager) and never returned to the webview. Takes
/// effect immediately on a running relay - no restart, no interruption to the others.
#[tauri::command]
async fn add_destination(
    name: String,
    url: String,
    orientation: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), DestinationEditError> {
    let name = if name.trim().is_empty() {
        // Blank name: guess one from the host so the UI can offer a one-field "paste your
        // URL" flow. Never derived from the key.
        rtmp::parse_rtmp_url(&url)
            .map(|t| suggest_name(&t.host))
            .map_err(|e| e.to_string())?
    } else {
        name.trim().to_string()
    };
    edit_destinations(
        &state,
        DestinationEdit::Add(Destination {
            tiktok: None,
            orientation: orientation.unwrap_or_else(landscape_orientation),
            id: streamshift_relay::gen_publish_token(),
            name,
            url,
            enabled: true,
        }),
        persist_destinations,
    )
    .await?;
    tracing::info!("destination added");
    Ok(())
}

/// Edit a destination. Every field is optional: omit `url` (or send an empty one) to keep
/// the stored key, since the UI can never read it back to re-submit it.
#[tauri::command]
async fn update_destination(
    id: String,
    name: Option<String>,
    url: Option<String>,
    key: Option<String>,
    enabled: Option<bool>,
    orientation: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), DestinationEditError> {
    edit_destinations(
        &state,
        DestinationEdit::Update {
            orientation,
            id: id.clone(),
            name,
            url,
            key,
            enabled,
        },
        persist_destinations,
    )
    .await?;
    tracing::info!(id, "destination updated");
    Ok(())
}

/// Encrypt a saved Twitch or Kick output (RTMPS on 443). The URL is rewritten here, so the
/// stream key never crosses into the webview.
#[tauri::command]
async fn use_rtmps(id: String, state: State<'_, AppState>) -> Result<(), DestinationEditError> {
    edit_destinations(
        &state,
        DestinationEdit::UseRtmps(id.clone()),
        persist_destinations,
    )
    .await?;
    tracing::info!(id, "destination switched to RTMPS");
    Ok(())
}

/// Remove a destination and forget its key; repeating it retries the durable save.
#[tauri::command]
async fn remove_destination(
    id: String,
    state: State<'_, AppState>,
) -> Result<(), DestinationEditError> {
    edit_destinations(
        &state,
        DestinationEdit::Remove(id.clone()),
        persist_destinations,
    )
    .await?;
    tracing::info!(id, "destination removed");
    Ok(())
}

/// Start the relay using the saved destinations. No key crosses the IPC boundary from the
/// UI - this is how a returning user streams without re-entering anything.
#[tauri::command]
async fn start_saved(
    max_delay: u32,
    delay: Option<u32>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    do_start(&state, max_delay, delay).await?;
    tracing::info!("relay started from saved destinations");
    Ok(())
}

/// The delay the on-stream badge announces for a relay snapshot.
fn overlay_delay_ms(s: &rtmp::Snapshot) -> i64 {
    if s.obs_connected && !s.output_started {
        s.target_ms
    } else {
        s.delay_ms
    }
}

/// End a broadcast whose delayed tail is still airing after OBS stopped, instead of waiting
/// for the tail. No effect while OBS is publishing.
#[tauri::command]
async fn end_broadcast_now(
    state: State<'_, AppState>,
    audience: State<'_, audience::Service>,
) -> Result<(), String> {
    let ended = if let Some(h) = state.relay.lock().await.as_ref() {
        h.end_broadcast_now().await;
        !h.snapshot().await.broadcasting
    } else {
        false
    };
    if ended {
        close_broadcast(&state, &audience).await;
    }
    Ok(())
}

/// Stop the relay (leave the app running).
#[tauri::command]
async fn stop_relay(
    state: State<'_, AppState>,
    audience: State<'_, audience::Service>,
) -> Result<(), String> {
    let transition = state.delay_control.lock().await;
    // Stop like OBS stopping: disconnect OBS and close the listener, but let the delayed tail
    // reach viewers. The health tick retires the relay once the tail has aired.
    let airing = match state.relay.lock().await.as_ref() {
        Some(h) => {
            h.close_ingest().await;
            h.is_broadcasting().await
        }
        None => false,
    };
    let stopped = !airing && shut_down_stopped_relay(&state).await;
    // Ending a TikTok room can wait on Streamlabs; Start and the shortcuts must not wait with it.
    drop(transition);
    if stopped {
        close_broadcast(&state, &audience).await;
    }
    Ok(())
}

/// The bookkeeping after a broadcast's last frame: save the summary, then end a TikTok room.
async fn close_broadcast(state: &AppState, audience: &audience::Service) {
    finish_stream_summary(state, audience, health::now_ms()).await;
    if let Some(service) = &state.tiktok {
        service.observe(None, false, false).await;
    }
}

/// Shut down a relay whose ingest was closed by Stop once nothing is airing. A relay that is
/// accepting (a fresh start) or still airing its tail is left alone.
async fn retire_stopped_relay(state: &AppState, audience: &audience::Service) {
    if shut_down_stopped_relay(state).await {
        close_broadcast(state, audience).await;
    }
}

async fn shut_down_stopped_relay(state: &AppState) -> bool {
    let handle = {
        let mut guard = state.relay.lock().await;
        match guard.as_ref() {
            Some(h) if !h.accepting().await && !h.is_broadcasting().await => guard.take(),
            _ => None,
        }
    };
    // Shut down outside the guard so the lock is not held across the teardown await.
    let Some(h) = handle else { return false };
    h.shutdown().await;
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseDecision {
    Exit,
    Ask { tail_seconds: Option<u32> },
    GracefulExit,
    AlreadyClosing,
}

#[derive(Default)]
struct ClosePrompt {
    first_sent_at: Option<Instant>,
    acknowledged: bool,
    closing: bool,
}

impl ClosePrompt {
    fn acknowledge(&mut self, open: bool) {
        if open {
            if self.first_sent_at.is_some() {
                self.acknowledged = true;
            }
        } else if !self.closing {
            self.first_sent_at = None;
            self.acknowledged = false;
        }
    }
}

fn close_decision(
    snapshot: Option<&rtmp::Snapshot>,
    prompt: &mut ClosePrompt,
    now: Instant,
) -> CloseDecision {
    let Some(snapshot) = snapshot.filter(|s| s.broadcasting) else {
        *prompt = ClosePrompt::default();
        return CloseDecision::Exit;
    };
    if prompt.closing {
        return CloseDecision::AlreadyClosing;
    }
    if let Some(first) = prompt.first_sent_at {
        let elapsed = now.saturating_duration_since(first);
        if elapsed > Duration::from_secs(10) {
            prompt.first_sent_at = Some(now);
            prompt.acknowledged = false;
        } else if !prompt.acknowledged && elapsed >= Duration::from_secs(3) {
            prompt.closing = true;
            return CloseDecision::GracefulExit;
        }
    } else {
        prompt.first_sent_at = Some(now);
        prompt.acknowledged = false;
    }
    CloseDecision::Ask {
        tail_seconds: (!snapshot.obs_connected)
            .then(|| snapshot.ending_in_ms.max(0).saturating_add(999) / 1000)
            .map(|seconds| seconds.min(u32::MAX as i64) as u32),
    }
}

#[derive(Clone, Serialize)]
struct CloseNotice {
    tail_seconds: Option<u32>,
}

#[tauri::command]
fn close_prompt_state(open: bool, state: State<'_, AppState>) {
    let mut prompt = state.close_prompt.lock().unwrap_or_else(|e| e.into_inner());
    prompt.acknowledge(open);
}

#[cfg(windows)]
struct UiThreadId(u32);

/// The user explicitly chose to end an active broadcast. Join the ingest and egress
/// shutdown long enough for the normal deleteStream path, but never leave Close hung.
async fn shutdown_and_exit(app: &tauri::AppHandle, state: &AppState) {
    if let Some(service) = &state.tiktok {
        // Ending the room waits on Streamlabs, up to 20 s; the panel says so meanwhile.
        if service.room_unfinished().await {
            let _ = app.emit("mora://closing", ());
        }
    }
    let stopped = timeout(Duration::from_secs(5), async {
        let _edit = state.destination_mutation.lock().await;
        let relay = state.relay.lock().await.take();
        if let Some(relay) = relay {
            relay.shutdown().await;
        }
    })
    .await;
    if stopped.is_err() {
        tracing::warn!("graceful broadcast shutdown timed out during close");
    }
    tracing::info!("close: relay stopped");
    if let Some(service) = &state.tiktok {
        if timeout(Duration::from_secs(20), service.observe(None, false, false))
            .await
            .is_err()
        {
            tracing::warn!("close: TikTok shutdown timed out");
        }
    }
    finish_stream_summary(state, &app.state::<audience::Service>(), health::now_ms()).await;
    tracing::info!("close: exiting");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        // A Windows close-all can destroy Tao's top-level event proxy before app.exit()
        // reaches it. Finish the owning message loop directly. Tao still delivers its
        // LoopDestroyed event, including our log flush and single-instance cleanup.
        let ui_thread = app.state::<UiThreadId>().0;
        // SAFETY: setup captured this process's UI thread, which owns the active message queue.
        if unsafe { PostThreadMessageW(ui_thread, WM_QUIT, 0, 0) } != 0 {
            return;
        }
    }
    app.exit(0);
}

const RESTART_BROADCAST: &str = "Restart after the broadcast ends.";
const RESTART_UPDATE: &str = "Restart after the update finishes.";
const RESTART_TIKTOK: &str = "Finish the TikTok operation before restarting Mora.";
const RESTART_OBS: &str = "Wait for Mora to finish changing the OBS dock.";
const RESTART_SETTINGS: &str = "Repair the panel settings before restarting Mora.";

fn restart_reason(
    broadcast: bool,
    updating: bool,
    room: bool,
    editing_obs: bool,
    damaged: bool,
) -> Option<&'static str> {
    if broadcast {
        Some(RESTART_BROADCAST)
    } else if updating {
        Some(RESTART_UPDATE)
    } else if room {
        Some(RESTART_TIKTOK)
    } else if editing_obs {
        Some(RESTART_OBS)
    } else if damaged {
        Some(RESTART_SETTINGS)
    } else {
        None
    }
}

async fn restart_blocker(state: &AppState, broadcasting: bool) -> Option<&'static str> {
    if state.restarting.load(Ordering::SeqCst) {
        return Some("Restarting Mora…");
    }
    let room = match &state.tiktok {
        Some(service) => service.room_unfinished().await,
        None => false,
    };
    let damaged = state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .view()
        .load_error
        .is_some();
    restart_reason(
        broadcasting,
        state.update_installing.load(Ordering::SeqCst),
        room,
        state.obs_ini_edit.try_lock().is_err(),
        damaged,
    )
}

/// Orders the decision against both inputs publishing, the updater committing and OBS writing.
/// `keep_settings` refuses while damaged settings wait for repair; deleting everything does not
/// need them.
async fn take_idle(state: &AppState, keep_settings: bool) -> Result<Option<RelayHandle>, String> {
    // The TikTok watcher holds this for each quarter-second pass, so a busy lock is only a
    // reason to refuse once it stays busy.
    let _observation =
        tokio::time::timeout(Duration::from_secs(2), state.tiktok_observation.lock())
            .await
            .map_err(|_| RESTART_TIKTOK)?;
    let _obs = state.obs_ini_edit.try_lock().map_err(|_| RESTART_OBS)?;
    let _panel_edit = state.panel_mutation.lock().await;
    let _dest_edit = state.destination_mutation.lock().await;
    let mut relay = state.relay.lock().await;
    if state.restarting.load(Ordering::SeqCst) {
        return Err("Restarting Mora…".into());
    }
    let room = match &state.tiktok {
        Some(service) => service.room_unfinished().await,
        None => false,
    };
    let damaged = keep_settings
        && state
            .panel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .view()
            .load_error
            .is_some();
    if let Some(reason) = restart_reason(
        false,
        state.update_installing.load(Ordering::SeqCst),
        room,
        false,
        damaged,
    ) {
        return Err(reason.into());
    }
    if let Some(handle) = relay.as_ref() {
        if !handle.quiesce_if_idle().await {
            return Err(RESTART_BROADCAST.into());
        }
    }
    state.restarting.store(true, Ordering::SeqCst);
    Ok(relay.take())
}

async fn finish_idle_restart(
    state: &AppState,
    audience: &audience::Service,
    relay: Option<RelayHandle>,
) {
    let cleanup = async {
        if let Some(relay) = relay {
            relay.shutdown().await;
        }
        finish_stream_summary(state, audience, health::now_ms()).await;
        if let Some(task) = state.scene_task.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(overlay) = state.overlay.lock().await.take() {
            overlay.stop().await;
        }
        audience.shutdown().await;
    };
    if timeout(Duration::from_secs(5), cleanup).await.is_err() {
        tracing::warn!("idle service shutdown timed out during restart");
    }
}

#[tauri::command]
async fn restart_app(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let relay = take_idle(&state, true).await?;
    finish_idle_restart(&state, &app.state::<audience::Service>(), relay).await;
    app.request_restart();
    Ok(())
}

#[tauri::command]
async fn end_broadcast_and_close(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    shutdown_and_exit(&app, &state).await;
    Ok(())
}

/// Remember the delay selected on Live, so it survives a restart and the snapshot reports it.
#[tauri::command]
async fn set_target(secs: i64, state: State<'_, AppState>) -> Result<(), String> {
    let _edit = state.panel_mutation.lock().await;
    let _transition = state.delay_control.lock().await;
    state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update(|s| s.add_delay = secs)?;
    state.delay_control.set_chosen(secs);
    Ok(())
}

/// Rebind and save a global shortcut. `action` is one of [`panel_settings::SHORTCUT_ACTIONS`];
/// `accel` is the UI accelerator (e.g. "Ctrl+Shift+KeyD", "F8"), empty to clear it. Rejects
/// unknown keys and combos longer than 3 keys.
#[tauri::command]
async fn set_shortcut(
    action: String,
    accel: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let _edit = state.panel_mutation.lock().await;
    check_panel_writable(&state)?;
    if !shortcut_is_safe(&accel) {
        return Err(BARE_SHORTCUT.into());
    }
    bind_shortcut(&action, &accel)?;
    save_applied_panel_setting(&state, |s| {
        s.shortcuts.insert(action, accel);
    })
}

#[tauri::command]
fn record_shortcut(recording: bool) {
    hotkeys::record(recording);
}

const BARE_SHORTCUT: &str = "Add Ctrl, Alt or Win, or use F1–F24.";

/// A bare letter or Space would fire on every press while typing in chat or a game, so a new
/// shortcut needs Ctrl, Alt or Win unless its key is F1–F24 (Stream Deck users map F13–F24).
/// Only new bindings are checked; a shortcut saved by an older version still loads.
fn shortcut_is_safe(accel: &str) -> bool {
    let parts: Vec<&str> = accel.split('+').collect();
    let function_key = parts
        .last()
        .and_then(|key| key.strip_prefix('F'))
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    accel.is_empty()
        || function_key
        || parts
            .iter()
            .any(|part| hotkeys::modifier(part).is_some_and(|vk| vk != 0x10))
}

fn bind_shortcut(action: &str, accel: &str) -> Result<(), String> {
    if !panel_settings::SHORTCUT_ACTIONS.contains(&action) {
        return Err("unknown shortcut".into());
    }
    hotkeys::set(action, hotkeys::parse(accel)?)
}

fn check_panel_writable(state: &AppState) -> Result<(), String> {
    state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .check_writable()
}

/// Binding a shortcut and starting a listener can fail. Persist their
/// preference only after the runtime accepts it, and tell the caller if that write fails.
fn save_applied_panel_setting(
    state: &AppState,
    change: impl FnOnce(&mut panel_settings::Settings),
) -> Result<(), String> {
    state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update(change)
        .map_err(|_| {
            "This change applies to this session only. Mora could not save the settings.".into()
        })
}

#[derive(Serialize)]
struct PanelView {
    #[serde(flatten)]
    view: panel_settings::View,
    launch_language: &'static str,
    max_delay: i64,
    /// Input rates above this (Twitch's 8.5 Mbps ingest limit) get a warning.
    rate_warn_bytes: u64,
}

/// The saved panel settings, read by the panel at startup instead of its own storage.
#[tauri::command]
async fn get_panel_settings(state: State<'_, AppState>) -> Result<PanelView, String> {
    let (view, launch_language) = {
        let panel = state.panel.lock().unwrap_or_else(|e| e.into_inner());
        (panel.view(), panel.launch_language.code())
    };
    let max_delay = state.scene.lock().await.view.settings.max_delay;
    Ok(PanelView {
        view,
        launch_language,
        max_delay,
        rate_warn_bytes: DESIGN_RATE_BYTES_PER_SEC,
    })
}

/// An old WebView can disappear between IPC calls. Apply its choices under one edit lock,
/// then commit the successful panel settings once. A fresh process before that final write
/// can retry. A completed import never runs over subsequent user choices.
#[tauri::command]
async fn import_legacy_panel(
    legacy: panel_settings::Legacy,
    state: State<'_, AppState>,
) -> Result<Vec<String>, String> {
    let _edit = state.panel_mutation.lock().await;
    let mut next = {
        let panel = state.panel.lock().unwrap_or_else(|e| e.into_inner());
        panel.check_writable()?;
        let view = panel.view();
        if view.saved {
            return Ok(Vec::new());
        }
        view.settings
    };
    let mut warnings = Vec::new();
    if let Some(max) = legacy.max_delay {
        if let Err(error) = set_longest_delay(max, state.clone()).await {
            warnings.push(error);
        }
    }
    for action in panel_settings::SHORTCUT_ACTIONS {
        if let Some(accel) = legacy.shortcuts.get(action) {
            match bind_shortcut(action, accel) {
                Ok(()) => {
                    next.shortcuts.insert(action.into(), accel.clone());
                }
                Err(error) => warnings.push(error),
            }
        }
    }
    if legacy.badge {
        match do_set_overlay(true, &state).await {
            Ok(()) => next.badge = true,
            Err(error) => warnings.push(error),
        }
    }
    next.start_delay = legacy.start_delay;
    next.setup_seen = legacy.setup_seen;
    next.encoder = legacy.encoder;
    state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update(|settings| *settings = next)?;
    Ok(warnings)
}

/// Save panel progress the backend does not act on but must keep: the starting delay, whether
/// setup is done, and the streaming app chosen in setup.
#[tauri::command]
async fn set_panel_preferences(
    start_delay: Option<i64>,
    setup_seen: Option<bool>,
    encoder: Option<String>,
    language: Option<String>,
    shortcut_sound: Option<bool>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let _edit = state.panel_mutation.lock().await;
    state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update(|s| {
            if let Some(secs) = start_delay {
                s.start_delay = secs;
            }
            if let Some(seen) = setup_seen {
                s.setup_seen = seen;
            }
            if let Some(encoder) = encoder {
                s.encoder = encoder;
            }
            if let Some(language) = language {
                s.language = Some(language);
            }
            if let Some(on) = shortcut_sound {
                s.shortcut_sound = on;
            }
        })
}

/// Apply saved panel settings before the window loads: delay targets,
/// the delay badge and global shortcuts (the hook starts with them).
fn apply_panel_settings(app: &tauri::AppHandle) -> Vec<(String, Vec<u32>)> {
    let state = app.state::<AppState>();
    let settings = state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settings();
    state.delay_control.set_chosen(settings.add_delay);
    if settings.badge {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(error) = do_set_overlay(true, &app.state::<AppState>()).await {
                tracing::warn!(%error, "delay badge could not be restored");
            }
        });
    }
    settings
        .shortcuts
        .iter()
        .filter_map(|(action, accel)| Some((action.clone(), hotkeys::parse(accel).ok()?)))
        .filter(|(_, keys)| !keys.is_empty())
        .collect()
}

/// Fire a delay change from a global hotkey: apply 30 s, 60 s or 2 min, cut back to live, or
/// skip viewers 10 s or 30 s forward, closer to live. Runs off the shortcut callback via the async
/// runtime, and emits `mora://hotkey` so the UI can confirm it fired (even when not yet streaming).
pub(crate) fn apply_hotkey(app: tauri::AppHandle, action: String) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let (running, secs) = apply_hotkey_delay(&state, &action).await;
        // Heard over a full-screen game, where the panel's own confirmation is hidden.
        let confirm = running
            && state
                .panel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .settings()
                .shortcut_sound;
        if confirm && !play_sound(include_bytes!("shortcut.wav")) {
            tracing::warn!("shortcut sound could not be played");
        }
        let _ = app.emit("mora://hotkey", ());
        tracing::info!(%action, delay_s = secs, running, "global hotkey fired");
    });
}

async fn apply_hotkey_delay(state: &AppState, action: &str) -> (bool, i64) {
    let _transition = state.delay_control.lock().await;
    let ahead = match action {
        "ahead10" => Some(10),
        "ahead30" => Some(30),
        _ => None,
    };
    let preset = match action {
        "add" => 30,
        "p60" => 60,
        "p120" => 120,
        _ => 0,
    };
    let guard = state.relay.lock().await;
    let Some(relay) = guard.as_ref() else {
        // Nothing to jump ahead of before a broadcast; a preset reports what it would apply.
        return (false, preset);
    };
    let wanted = match ahead {
        Some(skip) => {
            // Measure from what viewers get now, which trails the target while a longer
            // delay is still filling; before output starts, from the delay it is waiting for.
            let now = relay.snapshot().await;
            let from_ms = if now.output_started {
                now.delay_ms.min(now.target_ms)
            } else {
                now.target_ms
            };
            ((from_ms.max(0) + 500) / 1000 - skip).max(0)
        }
        None => preset,
    };
    relay.set_delay_secs(wanted).await;
    (true, relay.snapshot().await.target_ms.max(0) / 1000)
}

// ── Forced update ────────────────────────────────────────────────────────────────────
// If a newer signed release exists, Mora installs it and restarts - there is no opt-out.
// The ONE thing it will not do is interrupt a live broadcast: installing runs the NSIS
// installer, which terminates the process, so it must never happen while OBS is publishing.
// So the state machine below *defers* an available update while a broadcast is
// flowing and installs the moment it ends. The two operational impossibilities - the update
// server being unreachable, or the install itself failing - degrade gracefully rather than
// strand a streamer: the app keeps running the working version and the updater retries.

/// Phases the update state machine moves through. The webview keys its modal off these;
/// [`phase_blocks`] decides which ones show the non-dismissable overlay.
mod update_phase {
    /// No check has completed yet. Not blocking.
    pub const IDLE: &str = "idle";
    /// Contacting GitHub. Not blocking - a routine check should be invisible.
    pub const CHECKING: &str = "checking";
    /// Newest release confirmed installed. Not blocking.
    pub const UP_TO_DATE: &str = "uptodate";
    /// The update server was unreachable. Not blocking - we can't force what we can't reach.
    pub const OFFLINE: &str = "offline";
    /// An update exists but a live broadcast is flowing, so the install waits. NOT blocking:
    /// the operator is live, and a full-screen modal would hide their delay readout,
    /// connection, and destination health mid-broadcast. Shown as a persistent note; it
    /// becomes the blocking modal the instant the broadcast ends and the install commits.
    pub const DEFERRED: &str = "deferred";
    /// The update payload is downloading in the background.
    pub const DOWNLOADING: &str = "downloading";
    pub const DISABLED: &str = "disabled";
    /// Download done; the installer is running and will terminate the process. Blocking.
    pub const INSTALLING: &str = "installing";
    /// The install failed. Not blocking: a broken release must not brick a working install,
    /// so the app keeps running and the updater retries in the background.
    pub const ERROR: &str = "error";
}

/// A phase blocks the UI (full-screen "Updating…" modal) exactly when an install is under way.
/// Those phases only ever occur when OBS is *not* publishing (the updater commits only after a
/// broadcast ends), so the modal never covers a live operator. Every other phase - including
/// DEFERRED, which happens *while live* - must leave the UI usable so a streamer keeps full
/// sight of their delay, connection, and destinations.
fn phase_blocks(phase: &str) -> bool {
    phase == update_phase::INSTALLING
}

/// The forced-update status the webview mirrors. `blocking` is derived from `phase` in one
/// place (the backend) so the modal and the `get_update_status` fallback poll never disagree.
#[derive(serde::Serialize, Clone)]
struct UpdateStatus {
    phase: &'static str,
    version: String,
    pct: u32,
    blocking: bool,
}

impl UpdateStatus {
    const fn idle() -> Self {
        UpdateStatus {
            phase: update_phase::IDLE,
            version: String::new(),
            pct: 0,
            blocking: false,
        }
    }
}

/// Wait between successful "you're up to date" checks.
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
/// First retry after the update server is unreachable; doubles up to the cap.
const UPDATE_OFFLINE_RETRY_MIN: Duration = Duration::from_secs(60);
const UPDATE_OFFLINE_RETRY_CAP: Duration = Duration::from_secs(30 * 60);
/// Retry after an install *failure* (distinct from an unreachable server).
const UPDATE_ERROR_RETRY: Duration = Duration::from_secs(10 * 60);
/// While an update is deferred behind a live broadcast, how often to re-check whether the
/// broadcast has ended so the install can proceed.
const UPDATE_LIVE_POLL: Duration = Duration::from_secs(5);
/// Bound background downloads. The ingest listener stays available until a verified
/// installer is ready and the install wins admission.
const UPDATE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
static UPDATE_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

async fn update_wait(duration: Duration) {
    tokio::select! { _ = sleep(duration) => {}, _ = UPDATE_WAKE.notified() => {} }
}

/// Wake the existing updater; installation still goes through check_once's relay interlock.
#[tauri::command]
async fn install_update(state: State<'_, AppState>) -> Result<(), String> {
    let guard = state.relay.lock().await;
    if let Some(relay) = guard.as_ref() {
        if relay.is_broadcasting().await {
            return Err("Stop broadcasting before installing an update.".into());
        }
    }
    UPDATE_WAKE.notify_one();
    Ok(())
}

/// Next retry delay after an unreachable server: double, capped. Pure, so the backoff curve
/// is unit-testable without waiting real time.
fn next_offline_backoff(prev: Duration) -> Duration {
    (prev * 2).min(UPDATE_OFFLINE_RETRY_CAP)
}

/// Store a status and emit it to the webview in one place, so the modal and the
/// `get_update_status` fallback poll never disagree. Callable from both async code and the
/// synchronous download-progress callback.
fn publish_status(
    app: &tauri::AppHandle,
    store: &StdMutex<UpdateStatus>,
    phase: &'static str,
    version: String,
    pct: u32,
) {
    let status = UpdateStatus {
        phase,
        version,
        pct,
        blocking: phase_blocks(phase),
    };
    if let Ok(mut g) = store.lock() {
        *g = status.clone();
    }
    let _ = app.emit("mora://update", status);
}

/// How the caller should pace the next attempt after one check cycle.
enum CheckOutcome {
    UpToDate,
    Offline,
    InstallFailed,
}

/// The forced-update task: one long-lived loop that checks GitHub and, when a newer signed
/// release exists, installs it and restarts - but never while OBS is publishing.
async fn run_updater(app: tauri::AppHandle) {
    let store = app.state::<AppState>().update.clone();
    let mut offline_backoff = UPDATE_OFFLINE_RETRY_MIN;
    loop {
        match check_once(&app, &store).await {
            CheckOutcome::UpToDate => {
                offline_backoff = UPDATE_OFFLINE_RETRY_MIN;
                update_wait(UPDATE_CHECK_INTERVAL).await;
            }
            CheckOutcome::Offline => {
                let wait = offline_backoff;
                offline_backoff = next_offline_backoff(offline_backoff);
                update_wait(wait).await;
            }
            CheckOutcome::InstallFailed => {
                offline_backoff = UPDATE_OFFLINE_RETRY_MIN;
                update_wait(UPDATE_ERROR_RETRY).await;
            }
        }
    }
}

/// Run one check → (defer while live) → install cycle. Returns how to pace the next attempt.
/// On a successful install the installer terminates the process, so this never returns.
async fn check_once(app: &tauri::AppHandle, store: &StdMutex<UpdateStatus>) -> CheckOutcome {
    use tauri_plugin_updater::UpdaterExt;

    // The side-by-side preview never installs a release: that would be the real Mora's
    // installer, which replaces that copy rather than this one.
    if cfg!(feature = "preview") {
        publish_status(app, store, update_phase::UP_TO_DATE, String::new(), 0);
        return CheckOutcome::UpToDate;
    }
    publish_status(app, store, update_phase::CHECKING, String::new(), 0);
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!(error = %e, "updater unavailable");
            publish_status(app, store, update_phase::OFFLINE, String::new(), 0);
            return CheckOutcome::Offline;
        }
    };
    let update = match timeout(Duration::from_secs(20), updater.check()).await {
        Ok(Ok(Some(u))) => u,
        Ok(Ok(None)) => {
            tracing::info!("no update available");
            publish_status(app, store, update_phase::UP_TO_DATE, String::new(), 0);
            return CheckOutcome::UpToDate;
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "update check failed (offline?) - continuing");
            publish_status(app, store, update_phase::OFFLINE, String::new(), 0);
            return CheckOutcome::Offline;
        }
        Err(_) => {
            tracing::warn!("update metadata check timed out; continuing offline");
            publish_status(app, store, update_phase::OFFLINE, String::new(), 0);
            return CheckOutcome::Offline;
        }
    };

    let version = update.version.clone();
    tracing::info!(version = %version, "update available - forcing install");

    // Avoid consuming an already live broadcast's bandwidth. This wait does not
    // quiesce the listener. Admission is checked again after verification.
    let relay = app.state::<AppState>().relay.clone();
    loop {
        let guard = relay.lock().await;
        let broadcasting = match guard.as_ref() {
            Some(handle) => handle.is_broadcasting().await,
            None => false,
        };
        if !broadcasting {
            break;
        }
        drop(guard);
        publish_status(app, store, update_phase::DEFERRED, version.clone(), 0);
        update_wait(UPDATE_LIVE_POLL).await;
    }
    publish_status(app, store, update_phase::DOWNLOADING, version.clone(), 0);
    let app_dl = app.clone();
    let store_dl = app.state::<AppState>().update.clone();
    let v = version.clone();
    let mut downloaded: u64 = 0;
    let download = update.download(
        move |chunk, total| {
            downloaded += chunk as u64;
            let pct = match total {
                Some(t) if t > 0 => (((downloaded as f64 / t as f64) * 100.0) as u32).min(100),
                _ => 0,
            };
            publish_status(
                &app_dl,
                &store_dl,
                update_phase::DOWNLOADING,
                v.clone(),
                pct,
            );
        },
        || {},
    );
    let installer = match timeout(UPDATE_DOWNLOAD_TIMEOUT, download).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not stage the update");
            publish_status(app, store, update_phase::ERROR, version, 0);
            return CheckOutcome::InstallFailed;
        }
        Err(_) => {
            tracing::warn!("update download timed out");
            publish_status(app, store, update_phase::ERROR, version, 0);
            return CheckOutcome::InstallFailed;
        }
    };

    // Defer while a live broadcast is flowing. The relay lock is held across the
    // whole decision so committing (set the gate, take any idle listener out) is atomic
    // against do_start: once we commit, no relay can start behind our back and be killed by
    // the restart, and any relay that started first is seen as broadcasting and we wait.
    // Own the relay `Arc` (and the gate flag) across the loop: `app.state()` returns a
    // borrowed temporary that can't hold a lock guard past a single statement.
    let idle_handle = loop {
        let mut guard = relay.lock().await;
        if app.state::<AppState>().restarting.load(Ordering::SeqCst) {
            return CheckOutcome::UpToDate;
        }
        let broadcasting = match guard.as_ref() {
            Some(h) => !h.quiesce_if_idle().await,
            None => false,
        };
        // Installing restarts the process, so an update waits while OBS is publishing;
        // a relay that merely exists with no publisher is safe to stop and replace.
        if broadcasting {
            drop(guard);
            publish_status(app, store, update_phase::DEFERRED, version.clone(), 0);
            update_wait(UPDATE_LIVE_POLL).await;
            continue;
        }
        // Not broadcasting: commit. Set the gate first (blocks any new do_start), then take
        // the idle listener out so nothing can receive an OBS publish before installer handoff.
        // Set under the held relay lock so it's totally ordered against do_start's check.
        app.state::<AppState>()
            .update_installing
            .store(true, Ordering::SeqCst);
        break guard.take();
    };
    // Stopping an idle relay is harmless - no OBS was publishing through it. Remember how it
    // was set up, so a failed install brings the same listener back.
    let mut restore = None;
    if let Some(h) = idle_handle {
        restore = Some(ListenerSettings {
            max_delay_secs: h.max_delay_secs(),
            delay_secs: (h.snapshot().await.chosen_ms.max(0) / 1000) as u32,
        });
        h.shutdown().await;
    }

    publish_status(app, store, update_phase::INSTALLING, version.clone(), 100);
    match tokio::task::spawn_blocking(move || update.install(installer)).await {
        Ok(Ok(())) => {
            tracing::info!("update installer launched");
            app.restart()
        }
        result => {
            // The installer or the blocking task reported failure before handoff.
            tracing::error!(?result, "update install failed");
            fail_install(app, store, version, restore).await
        }
    }
}

/// Recover from a failed or hung install: release the gate so the user can keep streaming on
/// the working version, surface a (non-blocking) error, and let the updater loop retry. A
/// failed install must never brick a live tool.
async fn fail_install(
    app: &tauri::AppHandle,
    store: &StdMutex<UpdateStatus>,
    version: String,
    restore: Option<ListenerSettings>,
) -> CheckOutcome {
    publish_status(app, store, update_phase::ERROR, version, 0);
    let state = app.state::<AppState>();
    if let Err(error) = recover_saved_listener(&state, restore).await {
        tracing::warn!(%error, "could not restore listener after update failure");
    }
    CheckOutcome::InstallFailed
}

/// How the idle listener the updater stopped was set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListenerSettings {
    max_delay_secs: u32,
    delay_secs: u32,
}

async fn recover_saved_listener(
    state: &AppState,
    restore: Option<ListenerSettings>,
) -> Result<(), String> {
    state.update_installing.store(false, Ordering::SeqCst);
    let Some(restore) = restore else {
        return Ok(());
    };
    let _edit = state.destination_mutation.lock().await;
    if !state.destinations.lock().await.iter().any(|d| d.enabled) {
        return Ok(());
    }
    do_start_inner(
        state,
        restore.max_delay_secs,
        Some(restore.delay_secs),
        true,
    )
    .await
}

/// Current forced-update status. The webview polls this as a fallback: the updater can emit
/// `mora://update` before the webview's listener is registered, so the modal must also be
/// derivable by asking.
#[tauri::command]
fn get_update_status(state: State<'_, AppState>) -> UpdateStatus {
    state
        .update
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| UpdateStatus::idle())
}

/// How often the Health history looks for changes. Fast enough that a reconnect is timed to
/// the second, slow enough to be free: one snapshot read per tick, no allocation on the
/// broadcast path, and nothing at all while the relay is stopped.
const HEALTH_TICK: Duration = Duration::from_secs(1);

/// Watch the running relay and record what changes, for the Health screen's history.
///
/// Deliberately **not** driven by the panel's `get_state` poll: that stops when the webview
/// is hidden, and a history with holes in it is worse than none, because the holes are
/// invisible. This owns its own tick so the record is continuous for as long as Mora runs.
///
/// Strictly an observer. It takes snapshots that the relay already publishes and appends to
/// a `VecDeque`; there is no path from here back into the broadcast.
async fn run_health_watch(app: tauri::AppHandle) {
    loop {
        tokio::time::sleep(HEALTH_TICK).await;
        let state = app.state::<AppState>();
        retire_stopped_relay(&state, &app.state::<audience::Service>()).await;
        if state.summary.lock().await.take_finished() {
            let _ = app.emit("mora://last-stream", ());
        }
        let outputs = enabled_output_services(&state.destinations.lock().await);
        app.state::<audience::Service>()
            .set_stream_outputs(outputs)
            .await;
        let observed = {
            let relay = state.relay.lock().await;
            match relay.as_ref() {
                Some(h) => Some((h.snapshot().await, h.target_snapshots().await)),
                None => None,
            }
        };
        let Some((snap, targets)) = observed else {
            app.state::<audience::Service>().set_dock_delay_ms(0);
            app.state::<audience::Service>().set_broadcasting(false);
            app.state::<audience::Service>()
                .set_air(audience::Air::default())
                .await;
            // Stopped. Keep the events - they are what someone reads *after* a broadcast that
            // went wrong - but drop the baseline so the next one does not diff its first tick
            // against a dead session.
            state.health.lock().await.end_session();
            finish_stream_summary(&state, &app.state::<audience::Service>(), health::now_ms())
                .await;
            state
                .alerts
                .lock()
                .await
                .observe(tokio::time::Instant::now(), false, false, None, &[]);
            continue;
        };
        let targets = observed_outputs(&state, targets).await;
        app.state::<audience::Service>()
            .set_dock_delay_ms(overlay_delay_ms(&snap));
        app.state::<audience::Service>()
            .set_broadcasting(snap.broadcasting);
        let air = dock_air(
            &state.destinations.lock().await,
            &snap,
            &targets,
            std::time::Instant::now(),
        );
        app.state::<audience::Service>().set_air(air).await;
        observe_stream_summary(
            &state,
            &app.state::<audience::Service>(),
            &snap,
            &targets,
            health::now_ms(),
        )
        .await;
        let alert_targets: Vec<_> = targets
            .iter()
            .map(|t| {
                (
                    t.destination_id.clone(),
                    t.name.clone(),
                    t.state.to_string(),
                )
            })
            .collect();
        let (alerts, settings) = {
            let mut manager = state.alerts.lock().await;
            let mut events = manager.observe(
                tokio::time::Instant::now(),
                snap.broadcasting,
                snap.obs_connected,
                snap.last_video_age_ms,
                &alert_targets,
            );
            if let Some(alert) = manager.observe_input_drops(snap.broadcast_id, snap.input_drop_seq)
            {
                events.push(alert);
            }
            (events, manager.settings.clone())
        };
        for alert in alerts {
            if let Err(error) = send_alert(
                &app,
                &state,
                &app.state::<audience::Service>(),
                alert,
                &settings,
            )
            .await
            {
                tracing::warn!(%error, "alert delivery failed");
            }
        }
        let mut health = state.health.lock().await;
        if !health.align_broadcast(snap.broadcast_id, snap.broadcasting) {
            continue;
        }
        let dests: Vec<_> = targets
            .iter()
            .map(|t| health::DestObservation {
                id: t.destination_id.clone(),
                name: t.name.clone(),
                state: t.state.to_string(),
                dropped: t.dropped,
                catch_up_skips: t.catch_up_skips,
            })
            .collect();
        let relay = health::RelayObservation {
            forced_cuts: snap.forced_cuts,
            delay_ms: snap.delay_ms,
            timing_resets: snap.timing_resets,
            timing_reset_ms: snap.timing_reset_ms,
            output_started: snap.output_started,
            chosen_ms: snap.chosen_ms,
            lowered_to_ms: snap.lowered_to_ms,
        };
        health.observe(health::now_ms(), relay, &dests);
    }
}

fn summary_tick_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

async fn finish_stream_summary(state: &AppState, audience: &audience::Service, now_ms: i64) {
    let mut summary = state.summary.lock().await;
    if summary.active_id().is_some() {
        let chat = audience.end_summary().await;
        if let Err(error) = summary.finish(now_ms, summary_tick_ms(), chat) {
            tracing::warn!(%error, "last-stream summary could not be saved");
        }
    }
}

async fn observe_stream_summary(
    state: &AppState,
    audience: &audience::Service,
    snap: &rtmp::Snapshot,
    targets: &[streamshift_relay::egress::TargetSnapshot],
    now_ms: i64,
) {
    if !snap.broadcasting {
        finish_stream_summary(state, audience, now_ms).await;
        return;
    }
    let started = state.summary.lock().await.active_id() != Some(snap.broadcast_id);
    // The summary keeps every secret it has seen until the broadcast ends, so the vault is read
    // once per broadcast and only keys that can change during one are read each second.
    let secrets = if started {
        finish_stream_summary(state, audience, now_ms).await;
        report_secrets(state, audience).await
    } else {
        let mut keys = destination_redactions(&state.destinations.lock().await);
        extend_tiktok_secrets(state, &mut keys).await;
        keys
    };
    let mut summary = state.summary.lock().await;
    if started {
        audience.begin_summary().await;
        summary.start(
            snap.broadcast_id,
            stream_summary::StreamStart {
                wall_ms: now_ms.saturating_sub(snap.elapsed_ms as i64),
                tick_ms: summary_tick_ms(),
                elapsed_ms: snap.elapsed_ms,
            },
            snap.target_ms,
            snap.forced_cuts,
            snap.timing_resets,
        );
    }
    let samples: Vec<_> = targets
        .iter()
        .map(|target| stream_summary::OutputSample {
            id: target.destination_id.clone(),
            name: target.name.clone(),
            state: target.state.to_owned(),
            enabled: target.enabled,
            dropped: target.dropped,
            catch_up_skips: target.catch_up_skips,
        })
        .collect();
    summary.observe(
        summary_tick_ms(),
        snap.target_ms,
        snap.forced_cuts,
        snap.timing_resets,
        &samples,
        &secrets,
    );
    audience.sample_summary_viewers().await;
}

/// Plays a bundled sound without waiting for it. `'static`, because Windows reads it later.
fn play_sound(wav: &'static [u8]) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
        PlaySoundW(
            wav.as_ptr() as *const u16,
            std::ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        ) != 0
    }
}

async fn send_alert(
    app: &tauri::AppHandle,
    state: &AppState,
    audience: &audience::Service,
    alert: alerts::Alert,
    settings: &alerts::Settings,
) -> Result<(), String> {
    let secrets = report_secrets(state, audience).await;
    let language = state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .launch_language;
    let (title, body) = alert.copy(language);
    let title = scrub(title, &secrets);
    let body = scrub(body.to_owned(), &secrets);
    let mut failures = Vec::new();
    if settings.sound && !play_sound(include_bytes!("alert.wav")) {
        failures.push("sound");
    }
    if settings.notification {
        use tauri_plugin_notification::NotificationExt;
        if app
            .notification()
            .builder()
            .title(title)
            .body(body)
            .show()
            .is_err()
        {
            failures.push("Windows notification");
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Could not deliver alert {}. Check Windows notification settings and audio output.",
            failures.join(" and ")
        ))
    }
}

#[tauri::command]
async fn alert_settings(state: State<'_, AppState>) -> Result<alerts::Settings, String> {
    Ok(state.alerts.lock().await.settings.clone())
}

#[tauri::command]
async fn set_alert_settings(
    settings: alerts::Settings,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.alerts.lock().await.set(settings)
}

#[tauri::command]
async fn test_alert(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    audience: State<'_, audience::Service>,
) -> Result<(), String> {
    let mut settings = state.alerts.lock().await.settings.clone();
    settings.sound = true;
    settings.notification = true;
    send_alert(&app, &state, &audience, alerts::Alert::Test, &settings).await
}

#[tauri::command]
async fn obs_scene_status(state: State<'_, AppState>) -> Result<obs_scenes::View, String> {
    Ok(state.scene.lock().await.view.clone())
}

async fn aitum_exchange(state: &AppState, setup: bool) -> Result<aitum::View, String> {
    if setup && state.vertical_publish_token.is_empty() {
        return Err(KEY_UNREADABLE.into());
    }
    let mut control = state.aitum.try_lock().map_err(|_| {
        "Aitum setup or detection is already in progress. Try again when it finishes."
    })?;
    let (connection, port) = {
        let scene = state.scene.lock().await;
        (scene.view.state, scene.view.settings.port)
    };
    if connection != "connected" {
        control.disconnected();
        if setup {
            return Err(if connection == "rejected" {
                aitum::Failure::Auth
            } else {
                aitum::Failure::Unavailable
            }
            .message());
        }
        return Ok(aitum::View {
            state: if connection == "rejected" {
                "auth"
            } else {
                "offline"
            },
            version: String::new(),
        });
    }
    let password = tokio::task::spawn_blocking(obs_scenes::password)
        .await
        .map_err(|_| "Could not read the OBS password. Reconnect in Setup, then try again.")??;
    if setup {
        control.requested = false;
        control.confirmed = false;
    }
    let result = aitum::exchange(port, password.as_deref()).await;
    let version = match result {
        Ok(version) => version,
        Err(aitum::Failure::MissingVendor) if !setup => {
            control.disconnected();
            return Ok(aitum::View {
                state: "missing",
                version: String::new(),
            });
        }
        Err(error) => {
            if setup {
                tracing::warn!(kind = ?error, "Aitum setup request failed");
            }
            return Err(error.message());
        }
    };
    if setup {
        control.requested = true;
        tracing::info!("checking for manually configured Aitum input");
    }
    let vertical_connected = match state.relay.lock().await.as_ref() {
        Some(relay) => relay
            .input_snapshots()
            .await
            .iter()
            .any(|(orientation, s)| {
                *orientation == streamshift_relay::egress::Orientation::Vertical && s.obs_connected
            }),
        None => false,
    };
    Ok(control.view(version, vertical_connected))
}

#[tauri::command]
async fn aitum_status(state: State<'_, AppState>) -> Result<aitum::View, String> {
    aitum_exchange(&state, false).await
}
#[tauri::command]
async fn aitum_setup(state: State<'_, AppState>) -> Result<aitum::View, String> {
    aitum_exchange(&state, true).await
}
#[tauri::command]
fn aitum_open() -> Result<(), String> {
    aitum::open_releases()
}

/// Opens a fixed target with its default Windows handler; callers never pass webview input.
fn shell_open(target: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let operation: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = target.encode_wide().chain(Some(0)).collect();
        let result = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        result as isize > 32
    }
}

/// The public issue form. The report is on the clipboard, never in this address.
#[tauri::command]
fn open_issue_page() -> Result<(), String> {
    const ISSUES: &str = "https://github.com/ahizechi/Mora/issues/new";
    if !shell_open(std::ffi::OsStr::new(ISSUES)) {
        return Err("Could not open GitHub in the default browser.".into());
    }
    Ok(())
}

/// The installer bundles the guide beside Mora; the webview cannot choose what opens.
#[tauri::command]
fn open_setup_guide(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    const MISSING: &str = "The setup guide is missing. Reinstall Mora to restore it.";
    let language = state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .launch_language;
    let path = app
        .path()
        .resource_dir()
        .map_err(|_| MISSING)?
        .join(language.guide_filename());
    if !path.is_file() {
        return Err(MISSING.into());
    }
    if !shell_open(path.as_os_str()) {
        return Err("Could not open the setup guide in the default browser.".into());
    }
    Ok(())
}

#[tauri::command]
async fn obs_scene_connect(
    app: tauri::AppHandle,
    port: u16,
    password: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state
        .scene
        .lock()
        .await
        .connect(port, password.as_deref())?;
    start_obs_connection(app).await;
    Ok(())
}

async fn stop_obs_connection(state: &AppState) -> Result<(), String> {
    let mut task = state.scene_task.lock().await;
    {
        let mut obs = state.scene.lock().await;
        let mut settings = obs.view.settings.clone();
        settings.enabled = false;
        obs.save(settings)?;
        obs.view.state = "off";
    }
    if let Some(task) = task.take() {
        task.abort();
        let _ = task.await;
    }
    state.aitum.lock().await.disconnected();
    Ok(())
}

#[tauri::command]
async fn obs_scene_stop(state: State<'_, AppState>) -> Result<(), String> {
    stop_obs_connection(&state).await
}

#[tauri::command]
async fn set_longest_delay(max_delay: i64, state: State<'_, AppState>) -> Result<(), String> {
    let mut obs = state.scene.lock().await;
    let mut settings = obs.view.settings.clone();
    settings.max_delay = max_delay;
    obs.save(settings)
}

async fn start_obs_connection(app: tauri::AppHandle) {
    let state = app.state::<AppState>();
    let mut task = state.scene_task.lock().await;
    if let Some(old) = task.take() {
        old.abort();
        let _ = old.await;
    }
    if state.scene.lock().await.view.settings.enabled {
        *task = Some(tokio::spawn(run_obs_connection(app.clone())));
    }
}

async fn run_obs_connection(app: tauri::AppHandle) {
    loop {
        let state = app.state::<AppState>();
        let port = {
            let mut control = state.scene.lock().await;
            if !control.view.settings.enabled {
                return;
            }
            control.view.state = "waiting";
            control.view.settings.port
        };
        let password = tokio::task::spawn_blocking(obs_scenes::password)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        let mut session = match obs_scenes::Session::connect(port, password.as_deref()).await {
            Ok(session) => session,
            Err(obs_scenes::Failure::Auth) => {
                state.scene.lock().await.view.state = "rejected";
                return;
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        if session.version == "OBS" {
            let _ = session.detect_version().await;
        }
        {
            let mut control = state.scene.lock().await;
            control.view.state = "connected";
            control.view.version = session.version.clone();
        }
        session.wait_for_disconnect().await;
        state.scene.lock().await.view.state = "waiting";
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// The Health screen's event history, newest first.
///
/// Read-only, and carries no URL, key or token - each entry names a destination by its
/// display name and describes what happened in plain English.
#[tauri::command]
async fn health_events(state: State<'_, AppState>) -> Result<Vec<health::HealthEvent>, String> {
    let relay = state.relay.lock().await;
    if let Some(h) = relay.as_ref() {
        let snap = h.snapshot().await;
        state
            .health
            .lock()
            .await
            .align_broadcast(snap.broadcast_id, snap.broadcasting);
    }
    Ok(state.health.lock().await.events())
}

#[tauri::command]
async fn last_stream(
    state: State<'_, AppState>,
) -> Result<Option<stream_summary::StreamSummary>, String> {
    Ok(state.summary.lock().await.latest())
}

#[tauri::command]
async fn dismiss_last_stream(state: State<'_, AppState>) -> Result<(), String> {
    state.summary.lock().await.dismiss()
}

#[tauri::command]
fn get_release_notes() -> release_notes::ReleaseNotes {
    release_notes::current()
}

/// The IPC command allowlist: everything the webview can reach.
macro_rules! command_allowlist {
    () => {
        tauri::generate_handler![
            get_state,
            get_release_notes,
            set_delay,
            add_destination,
            tiktok_status,
            tiktok_check_access,
            tiktok_access_help,
            donation_info,
            open_donation_wallet,
            open_issue_page,
            obs_stream_status,
            obs_stream_set_up,
            user_data::back_up_settings,
            user_data::restore_settings,
            user_data::delete_all_data,
            tiktok_connect,
            tiktok_login,
            tiktok_cancel_login,
            tiktok_disconnect,
            tiktok_confirm_ended,
            tiktok_categories,
            save_tiktok_output,
            update_destination,
            remove_destination,
            use_rtmps,
            start_saved,
            stop_relay,
            close_prompt_state,
            end_broadcast_and_close,
            restart_app,
            end_broadcast_now,
            set_target,
            set_shortcut,
            record_shortcut,
            get_panel_settings,
            set_panel_preferences,
            window_prefs::window_preferences,
            window_prefs::set_window_preferences,
            import_legacy_panel,
            set_overlay,
            get_update_status,
            install_update,
            support_diagnostics,
            health_events,
            last_stream,
            dismiss_last_stream,
            alert_settings,
            set_alert_settings,
            test_alert,
            obs_scene_status,
            aitum_status,
            aitum_setup,
            aitum_open,
            open_setup_guide,
            obs_scene_connect,
            obs_scene_stop,
            set_longest_delay,
            audience_snapshot,
            audience_connect,
            audience_set_enabled,
            audience_disconnect,
            audience_presentation,
            audience_look,
            audience_key_help,
            audience_overlay,
            audience_dock_status,
            audience_dock_add_obs,
            audience_dock_in_obs,
            audience_viewers_show,
            audience_dock_new_link,
            audience_dock_look,
            audience_set_settings,
            audience_emote_image,
            twitch_identity_status,
            twitch_identity_start,
            twitch_identity_poll,
            twitch_identity_cancel,
            twitch_identity_sign_out,
            twitch_identity_open
        ]
    };
}

fn automatic_updates_allowed(debug: bool, executable: &std::path::Path) -> bool {
    app_logging::is_packaged(debug, executable)
}

fn fixed_panel_size(width: u32, height: u32, scale: f64) -> (f64, f64) {
    (
        (f64::from(width) / scale).min(1120.0).floor(),
        (f64::from(height) / scale).min(800.0).floor(),
    )
}

fn main() {
    #[cfg(windows)]
    let mut single_instance_guard = Some(match single_instance::acquire() {
        single_instance::Acquisition::Primary(guard) => guard,
        // `acquire` has already restored/focused the primary window; this process must not
        // initialise another updater, relay, hotkey hook, credential state, or loopback server.
        single_instance::Acquisition::Secondary => return,
    });

    let mut log_guard = app_logging::init();

    // reqwest's `rustls-no-provider` (mirroring tauri-plugin-updater's TLS) leaves the
    // process-wide crypto provider to us; install ring once here so the first HTTPS request
    // can't panic with "no process-level CryptoProvider". Err just means one is already
    // installed (e.g. by the updater), which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            #[cfg(windows)]
            // SAFETY: GetCurrentThreadId takes no pointers. Tauri runs setup on its event loop.
            app.manage(UiThreadId(unsafe {
                windows_sys::Win32::System::Threading::GetCurrentThreadId()
            }));
            app.manage(window_prefs::Runtime::default());
            let mut panel = panel_settings::Store::default();
            if let Ok(dir) = app.path().app_data_dir() {
                panel.load(dir.join("panel-settings.json"));
            }
            let launch_settings = panel.settings();
            if let Some(window) = app.get_webview_window("main") {
                // Reopen where the streamer left it when that monitor is still there; else centre.
                let saved = window_prefs::saved_position(&window, launch_settings.window_position);
                let monitor = match &saved {
                    Some((monitor, _, _)) => Some(monitor.clone()),
                    None => window.current_monitor()?,
                };
                if let Some(monitor) = monitor {
                    let area = monitor.work_area();
                    let scale = monitor.scale_factor();
                    let (width, height) =
                        fixed_panel_size(area.size.width, area.size.height, scale);
                    window.set_size(tauri::LogicalSize::new(width, height))?;
                    let spare_x = (f64::from(area.size.width) - width * scale).max(0.0) as i32;
                    let spare_y = (f64::from(area.size.height) - height * scale).max(0.0) as i32;
                    let (x, y) = match saved {
                        // Keep the whole window inside the work area.
                        Some((_, x, y)) => (
                            x.clamp(area.position.x, area.position.x + spare_x),
                            y.clamp(area.position.y, area.position.y + spare_y),
                        ),
                        None => (area.position.x + spare_x / 2, area.position.y + spare_y / 2),
                    };
                    window.set_position(tauri::PhysicalPosition::new(x, y))?;
                }
            }
            app.manage(audience::Service::production(panel.launch_language));
            let (mut destinations, ids_changed, legacy, mut destination_load_error) =
                match destination_store::load() {
                    Ok((list, ids_changed, legacy)) => (list, ids_changed, legacy, false),
                    Err(_) => (Vec::new(), false, false, true),
                };
            if legacy && migrate_legacy_key(&mut destinations).is_err() {
                destination_load_error = true;
            }
            let data_dir = app.path().app_data_dir().ok();
            let upgrade = data_dir.as_deref().map_or(0, saved_schema) < SCHEMA_VERSION;
            let tls_changed = upgrade && migrate_youtube_to_tls(&mut destinations) > 0;
            let saved = destination_load_error
                || !(ids_changed || tls_changed)
                || destination_store::persist(&destinations).is_ok();
            if !saved {
                tracing::warn!("could not save migrated outputs; retrying on next launch");
            }
            if upgrade {
                forget_legacy_licence_credential();
                // The removed subscription build cached a signed pass here.
                if let Some(dir) = data_dir.as_deref() {
                    let _ = std::fs::remove_file(dir.join("licence-pass.json"));
                }
                if saved && !destination_load_error {
                    if let Some(dir) = data_dir.as_deref() {
                        save_schema(dir);
                    }
                }
            }
            if let Ok(dir) = app.path().app_data_dir() {
                if let Err(error) = app
                    .state::<audience::Service>()
                    .write_waiting_page(&dir.join("dock.html"))
                {
                    tracing::warn!(%error, "chat dock waiting page could not be written");
                }
                // Chats come back after a restart. Only channel names are
                // saved; keyless Twitch and Kick reconnect here, before the panel's first poll.
                let chat = app.state::<audience::Service>();
                chat.remember_at(dir.join("chat-channels.json"));
                tauri::async_runtime::block_on(chat.settings_at(dir.join("chat-settings.json")));
                tauri::async_runtime::block_on(chat.resume());
                tauri::async_runtime::block_on(chat.restore_overlay());
            }
            app.manage(AppState {
                tiktok: tauri::async_runtime::block_on(tiktok_live::Service::load()).ok(),
                destination_mutation: Mutex::new(()),
                destination_load_error,
                relay: Arc::new(Mutex::new(None)),
                destinations: Mutex::new(destinations),
                publish_token: startup_token(CRED_ACCT_PUBLISH),
                vertical_publish_token: startup_token(CRED_ACCT_VERTICAL),
                ingest_port: flavour::config().relay_port,
                panel: StdMutex::new(panel),
                panel_mutation: Mutex::new(()),
                delay_control: Default::default(),
                // Off until the user asks for it - no port is opened by default. Startup turns it
                // back on from the saved panel settings if that is how they left it.
                overlay: Mutex::new(None),
                health: Mutex::new(health::HealthLog::default()),
                summary: Mutex::new(stream_summary::Manager::default()),
                alerts: Mutex::new(alerts::Manager::new()),
                aitum: Mutex::new(aitum::Control::default()),
                scene: Mutex::new(obs_scenes::Control::new()),
                scene_task: Mutex::new(None),
                overlay_token: startup_token(CRED_ACCT_OVERLAY),
                // From Config, so the port collision check in core stays meaningful.
                overlay_port: flavour::config().overlay_port,
                update_installing: AtomicBool::new(false),
                restarting: AtomicBool::new(false),
                tiktok_observation: Mutex::new(()),
                obs_ini_edit: Mutex::new(()),
                close_prompt: StdMutex::new(ClosePrompt::default()),
                update: Arc::new(StdMutex::new(UpdateStatus::idle())),
            });
            if let Ok(dir) = app.path().app_data_dir() {
                tauri::async_runtime::block_on(async {
                    app.state::<AppState>()
                        .alerts
                        .lock()
                        .await
                        .load(dir.join("alerts.json"));
                });
                tauri::async_runtime::block_on(async {
                    app.state::<AppState>()
                        .summary
                        .lock()
                        .await
                        .load(dir.join("last-stream.json"));
                });
                tauri::async_runtime::block_on(async {
                    app.state::<AppState>()
                        .scene
                        .lock()
                        .await
                        .load(dir.join("obs-scenes.json"));
                });
            }
            let shortcuts = apply_panel_settings(app.handle());
            tauri::async_runtime::block_on(start_obs_connection(app.handle().clone()));
            let dock_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = dock_app.state::<audience::Service>().start_dock().await {
                    tracing::warn!(%error, "chat dock could not start");
                }
            });
            // Forced update: poll GitHub in the background; if a newer signed release exists,
            // the UI shows a blocking modal and we install + restart (no opt-out) - but never
            // while OBS is publishing, in which case it waits until the broadcast ends.
            let packaged = std::env::current_exe()
                .ok()
                .is_some_and(|path| automatic_updates_allowed(cfg!(debug_assertions), &path));
            if packaged {
                tauri::async_runtime::spawn(run_updater(app.handle().clone()));
            } else {
                let state = app.state::<AppState>();
                publish_status(
                    app.handle(),
                    &state.update,
                    update_phase::DISABLED,
                    String::new(),
                    0,
                );
            }
            // Record quality events for the Health screen on an independent tick, so the
            // history has no gaps when the panel is hidden. Observer only - see run_health_watch.
            tauri::async_runtime::spawn(run_health_watch(app.handle().clone()));
            tauri::async_runtime::spawn(run_tiktok_watch(app.handle().clone()));
            // Install the low-level keyboard hook with the saved bindings. It sees keys
            // system-wide (works under fullscreen games) and matches any 1–3 key combo.
            hotkeys::start(app.handle().clone(), shortcuts);
            if launch_settings.close_to_tray {
                if let Err(error) = window_prefs::ensure_tray(app.handle()) {
                    tracing::warn!(%error, "tray icon could not be added");
                }
            }
            tauri::async_runtime::spawn(window_prefs::run_tray_status(app.handle().clone()));
            // The window starts hidden (tauri.conf.json) so "Start minimised" never flashes it.
            if let Some(window) = app.get_webview_window("main") {
                window_prefs::initial_show(&window, &launch_settings);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Moved(_)) {
                window_prefs::remember(window);
            }
            if window.label() == "main"
                && matches!(
                    event,
                    tauri::WindowEvent::ScaleFactorChanged { .. } | tauri::WindowEvent::Moved(_)
                )
            {
                if let (Ok(Some(monitor)), Ok(size)) =
                    (window.current_monitor(), window.outer_size())
                {
                    let area = monitor.work_area();
                    if size.width > area.size.width || size.height > area.size.height {
                        let (width, height) = fixed_panel_size(
                            area.size.width,
                            area.size.height,
                            monitor.scale_factor(),
                        );
                        let _ = window.set_size(tauri::LogicalSize::new(width, height));
                        let _ = window.set_position(area.position);
                    }
                }
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let state = app.state::<AppState>();
                // The updater's own restart must not wait for a dialog in the old process.
                if state.update_installing.load(Ordering::SeqCst) {
                    return;
                }
                api.prevent_close();
                if window_prefs::hide_instead_of_close(window) {
                    return;
                }
                let window = window.clone();
                tauri::async_runtime::spawn(async move {
                    let state = window.state::<AppState>();
                    tracing::info!("close requested");
                    let snapshot = {
                        let relay = state.relay.lock().await;
                        match relay.as_ref() {
                            Some(relay) => Some(relay.snapshot().await),
                            None => None,
                        }
                    };
                    let decision = {
                        let mut prompt =
                            state.close_prompt.lock().unwrap_or_else(|e| e.into_inner());
                        close_decision(snapshot.as_ref(), &mut prompt, Instant::now())
                    };
                    tracing::info!(?decision, "close decided");
                    match decision {
                        CloseDecision::Exit => shutdown_and_exit(window.app_handle(), &state).await,
                        CloseDecision::Ask { tail_seconds } => {
                            let _ =
                                window.emit("mora://close-requested", CloseNotice { tail_seconds });
                        }
                        CloseDecision::GracefulExit => {
                            shutdown_and_exit(window.app_handle(), &state).await;
                        }
                        CloseDecision::AlreadyClosing => {}
                    }
                });
            }
        })
        .invoke_handler(command_allowlist!())
        .build(tauri::generate_context!())
        .expect("error while building Mora");

    // Explicit Tauri restarts release the mutex here before launching a replacement.
    // The Windows updater instead launches NSIS and exits the process directly; Windows
    // releases its mutex handle at process termination, and NSIS handles the relaunch.
    app.run(move |_app, _event| {
        if matches!(_event, tauri::RunEvent::Exit) {
            window_prefs::save_position(_app);
            app_logging::shutdown_event();
            if let Some(mut guard) = log_guard.take() {
                guard.shutdown();
            }
            user_data::finish_deletion(_app);
        }
        #[cfg(windows)]
        if matches!(_event, tauri::RunEvent::Exit) {
            single_instance_guard.take();
            // Tao 0.35 emits LoopDestroyed during a sent WM_ENDSESSION, or from the
            // outer loop after dispatch returns. Only the former is inside a SendMessage.
            // Returning there resumes the destroyed runner. Tao 0.37 exits from that
            // window procedure itself; remove this workaround when the runtime adopts it.
            use windows_sys::Win32::UI::WindowsAndMessaging::{InSendMessageEx, ISMEX_SEND};
            // SAFETY: the reserved argument must be null. This queries the calling UI thread.
            if unsafe { InSendMessageEx(std::ptr::null()) } & ISMEX_SEND != 0 {
                _app.cleanup_before_exit();
                std::process::exit(0);
            }
        }
    });
}

// unit: Mora's backend runs only inside its Tauri window; these drive its commands with faked storage, clock and network.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_shortcuts_need_a_modifier_unless_they_are_function_keys() {
        for accel in [
            "",
            "Ctrl+KeyK",
            "Control+KeyK",
            "Win+KeyK",
            "Meta+KeyK",
            "Alt+Space",
            "Super+Digit1",
            "Ctrl+Shift+KeyD",
            "F8",
            "F13",
            "F24",
            "Shift+F2",
        ] {
            assert!(shortcut_is_safe(accel), "{accel} should be accepted");
        }
        for accel in [
            "KeyK",
            "Space",
            "Shift+KeyK",
            "Digit1",
            "F25",
            "F0",
            "Numpad5",
        ] {
            assert!(!shortcut_is_safe(accel), "{accel} should be refused");
        }
    }

    #[test]
    fn fixed_panel_uses_logical_work_area_and_keeps_supported_minimum() {
        assert_eq!(fixed_panel_size(1920, 1040, 1.0), (1120.0, 800.0));
        assert_eq!(fixed_panel_size(1366, 728, 1.0), (1120.0, 728.0));
        assert_eq!(fixed_panel_size(1500, 1125, 1.5), (1000.0, 750.0));
        assert_eq!(fixed_panel_size(800, 600, 1.0), (800.0, 600.0));
        assert_eq!(fixed_panel_size(1920, 1040, 2.0), (960.0, 520.0));
    }

    /// The badge is baked into frames that air after the delay. While a delayed broadcast is
    /// still filling, those frames will air at the target - announcing 0 there would tell
    /// viewers the stream is live. Once output runs, only delay actually in effect counts.
    #[test]
    fn overlay_announces_the_delay_the_captured_frames_will_air_at() {
        let starting = rtmp::Snapshot {
            obs_connected: true,
            output_started: false,
            delay_ms: 0,
            target_ms: 30_000,
            ..rtmp::Snapshot::default()
        };
        assert_eq!(overlay_delay_ms(&starting), 30_000);
        let building = rtmp::Snapshot {
            output_started: true,
            delay_ms: 12_000,
            ..starting.clone()
        };
        assert_eq!(overlay_delay_ms(&building), 12_000);
        let idle = rtmp::Snapshot {
            target_ms: 30_000,
            ..rtmp::Snapshot::default()
        };
        assert_eq!(overlay_delay_ms(&idle), 0);
    }

    /// The viewers dock's on-air clock is the panel's, and a platform is Dropped only while
    /// Mora is on air and every enabled output to it is retrying.
    #[test]
    fn viewers_dock_marks_a_platform_dropped_only_while_on_air() {
        let output = |id: &str, url: &str| -> Destination {
            serde_json::from_value(serde_json::json!({"id":id,"name":id,"url":url})).unwrap()
        };
        let saved = vec![
            output("tw", "rtmp://live.twitch.tv/app/key-one"),
            output("tw2", "rtmp://live.twitch.tv/app/key-two"),
            output("yt", "rtmp://a.rtmp.youtube.com/live2/key-three"),
        ];
        let target = |id: &str, state: &'static str| TargetSnapshot {
            id: 1,
            destination_id: id.into(),
            name: id.into(),
            host: "example.com".into(),
            state,
            enabled: true,
            error: None,
            dropped: 0,
            skipped: 0,
            catch_up_skips: 0,
        };
        let now = std::time::Instant::now();
        let airing = rtmp::Snapshot {
            broadcasting: true,
            output_started: true,
            elapsed_ms: 90_000,
            ..rtmp::Snapshot::default()
        };
        let air = dock_air(
            &saved,
            &airing,
            &[
                target("tw", "retrying"),
                target("tw2", "live"),
                target("yt", "retrying"),
            ],
            now,
        );
        assert_eq!(
            air.dropped,
            [false, true, false, false],
            "one live Twitch output keeps Twitch up"
        );
        assert_eq!(
            air.since.map(|since| now - since),
            Some(Duration::from_millis(90_000))
        );
        let air = dock_air(
            &saved,
            &airing,
            &[target("tw", "retrying"), target("tw2", "retrying")],
            now,
        );
        assert_eq!(
            air.dropped,
            [true, false, false, false],
            "a platform with no output state yet is not dropped"
        );
        let holding = rtmp::Snapshot {
            output_started: false,
            ..airing.clone()
        };
        assert_eq!(
            dock_air(&saved, &holding, &[target("tw", "retrying")], now).dropped,
            [false; 4]
        );
        assert_eq!(
            dock_air(&saved, &rtmp::Snapshot::default(), &[], now),
            audience::Air::default()
        );
    }

    #[test]
    fn offline_backoff_doubles_then_caps() {
        // Doubles from the floor each retry ...
        let mut d = UPDATE_OFFLINE_RETRY_MIN;
        assert_eq!(d, Duration::from_secs(60));
        d = next_offline_backoff(d);
        assert_eq!(d, Duration::from_secs(120));
        d = next_offline_backoff(d);
        assert_eq!(d, Duration::from_secs(240));
        // ... and never exceeds the cap, however many times it retries.
        for _ in 0..20 {
            d = next_offline_backoff(d);
        }
        assert_eq!(d, UPDATE_OFFLINE_RETRY_CAP);
        assert_eq!(
            next_offline_backoff(UPDATE_OFFLINE_RETRY_CAP),
            UPDATE_OFFLINE_RETRY_CAP
        );
    }

    #[test]
    fn automatic_updates_exclude_checkout_builds_even_when_optimized() {
        use std::path::Path;
        assert!(!automatic_updates_allowed(
            false,
            Path::new("C:/fixture/project/target/release/mora.exe")
        ));
        assert!(!automatic_updates_allowed(
            true,
            Path::new("C:/fixture/install/Mora/mora.exe")
        ));
        assert!(automatic_updates_allowed(
            false,
            Path::new("C:/fixture/install/Mora/mora.exe")
        ));
    }

    #[test]
    fn only_active_install_phases_block_the_ui() {
        assert!(phase_blocks(update_phase::INSTALLING));
        // DEFERRED happens *while live*, so it must not block - a full-screen modal would hide
        // the operator's status mid-broadcast.
        for p in [
            update_phase::IDLE,
            update_phase::DISABLED,
            update_phase::DOWNLOADING,
            update_phase::CHECKING,
            update_phase::UP_TO_DATE,
            update_phase::OFFLINE,
            update_phase::DEFERRED,
            update_phase::ERROR,
        ] {
            assert!(!phase_blocks(p), "{p} should not block the UI");
        }
    }

    #[tokio::test]
    async fn failed_update_restores_saved_listener_without_replacing_a_new_one() {
        let mut state = app_state_gated();
        state.ingest_port = 0;
        // The listener the updater stopped had a 120 s longest delay and a 10 s target; the
        // restored one must be the same, not the defaults.
        let restore = ListenerSettings {
            max_delay_secs: 120,
            delay_secs: 10,
        };
        let download: Result<(), &str> = Err("fake updater failure");
        if download.is_err() {
            recover_saved_listener(&state, Some(restore)).await.unwrap();
        }
        assert!(!state.update_installing.load(Ordering::SeqCst));
        {
            let relay = state.relay.lock().await;
            let relay = relay.as_ref().unwrap();
            assert_eq!(relay.max_delay_secs(), 120);
            assert_eq!(relay.snapshot().await.target_ms, 10_000);
        }
        let first = state.relay.lock().await.as_ref().unwrap().shared.clone();
        recover_saved_listener(&state, Some(restore)).await.unwrap();
        assert!(Arc::ptr_eq(
            &state.relay.lock().await.as_ref().unwrap().shared,
            &first
        ));
        state.relay.lock().await.take().unwrap().shutdown().await;
        state.destinations.lock().await.clear();
        recover_saved_listener(&state, Some(restore)).await.unwrap();
        assert!(state.relay.lock().await.is_none());
    }

    #[tokio::test]
    async fn failed_update_without_a_previous_listener_keeps_mora_stopped() {
        let mut state = app_state_gated();
        state.ingest_port = 0;
        assert!(state.destinations.lock().await.iter().any(|d| d.enabled));
        assert!(state.relay.lock().await.is_none());
        recover_saved_listener(&state, None).await.unwrap();
        assert!(!state.update_installing.load(Ordering::SeqCst));
        let unexpected = state.relay.lock().await.take();
        let stayed_stopped = unexpected.is_none();
        if let Some(relay) = unexpected {
            relay.shutdown().await;
        }
        assert!(
            stayed_stopped,
            "An installer failure must not start a relay the user had stopped"
        );
        recover_saved_listener(
            &state,
            Some(ListenerSettings {
                max_delay_secs: 120,
                delay_secs: 10,
            }),
        )
        .await
        .unwrap();
        let restored = state
            .relay
            .lock()
            .await
            .take()
            .expect("A captured listener must actually be restored");
        let longest = restored.max_delay_secs();
        let target = restored.snapshot().await.target_ms;
        restored.shutdown().await;
        assert_eq!(longest, 120);
        assert_eq!(target, 10000);
    }

    /// An `AppState` with one enabled destination and the update gate set, built from literal
    /// tokens so no test ever touches Credential Manager.
    pub(crate) fn app_state_gated() -> AppState {
        AppState {
            tiktok: None,
            destination_mutation: Mutex::new(()),
            destination_load_error: false,
            relay: Arc::new(Mutex::new(None)),
            destinations: Mutex::new(vec![Destination {
                tiktok: None,
                orientation: "landscape".into(),
                id: streamshift_relay::gen_publish_token(),
                name: "Twitch".into(),
                url: "rtmp://live.twitch.tv/app/streamkey".into(),
                enabled: true,
            }]),
            publish_token: "test-token".into(),
            vertical_publish_token: "vertical-test-token".into(),
            ingest_port: Config::default().relay_port,
            panel: Default::default(),
            panel_mutation: Mutex::new(()),
            delay_control: Default::default(),
            overlay: Mutex::new(None),
            health: Mutex::new(health::HealthLog::default()),
            summary: Mutex::new(stream_summary::Manager::default()),
            alerts: Mutex::new(alerts::Manager::new()),
            aitum: Mutex::new(aitum::Control::default()),
            scene: Mutex::new(obs_scenes::Control::new()),
            scene_task: Mutex::new(None),
            overlay_token: "overlay-token".into(),
            overlay_port: Config::default().overlay_port,
            update_installing: AtomicBool::new(true),
            restarting: AtomicBool::new(false),
            tiktok_observation: Mutex::new(()),
            obs_ini_edit: Mutex::new(()),
            close_prompt: StdMutex::new(ClosePrompt::default()),
            update: Arc::new(StdMutex::new(UpdateStatus::idle())),
        }
    }

    #[tokio::test]
    async fn legacy_panel_commits_once_across_interruptions_and_user_edits() {
        let folder = std::env::temp_dir().join(format!(
            "mora-import-{}",
            streamshift_relay::gen_publish_token()
        ));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("panel-settings.json");
        let mut state = app_state_gated();
        state.overlay_port = 0;
        state.panel.get_mut().unwrap().load(path.clone());
        let app = tauri::test::mock_app();
        app.manage(state);
        let state = app.state::<AppState>();
        let legacy = || panel_settings::Legacy {
            shortcuts: [("p60".into(), "InvalidFixtureKey".into())].into(),
            badge: true,
            start_delay: 42,
            setup_seen: true,
            encoder: "slobs".into(),
            ..Default::default()
        };

        // Poll until the overlay lock blocks. No partial panel-settings file should
        // suppress a new process's import.
        let blocked = state.overlay.lock().await;
        let mut interrupted = Box::pin(import_legacy_panel(legacy(), state.clone()));
        tokio::select! { biased;
            _ = &mut interrupted => panic!("the held overlay lock should suspend the import"),
            _ = std::future::ready(()) => {}
        }
        assert!(!path.exists());
        drop(interrupted);
        drop(blocked);

        let warnings = import_legacy_panel(legacy(), state.clone()).await.unwrap();
        assert_eq!(
            warnings.len(),
            1,
            "only the unsupported shortcut was rejected"
        );
        let mut disk = panel_settings::Store::default();
        disk.load(path.clone());
        let settings = disk.settings();
        assert!(settings.badge && settings.setup_seen && state.overlay.lock().await.is_some());
        assert!(!settings.shortcuts.contains_key("p60"));
        assert_eq!(
            (
                settings.start_delay,
                settings.encoder.as_str(),
                settings.language.as_deref()
            ),
            (42, "slobs", None),
            "released builds stored no language, so an import keeps the English default"
        );

        set_panel_preferences(Some(60), None, None, Some("en".into()), None, state.clone())
            .await
            .unwrap();
        assert!(import_legacy_panel(legacy(), state.clone())
            .await
            .unwrap()
            .is_empty());
        disk.load(path.clone());
        assert_eq!(
            (
                disk.settings().start_delay,
                disk.settings().language.as_deref()
            ),
            (60, Some("en"))
        );
        set_panel_preferences(
            None,
            None,
            None,
            Some("unknown".into()),
            None,
            state.clone(),
        )
        .await
        .unwrap();
        disk.load(path);
        assert_eq!(disk.settings().language.as_deref(), Some("en"));
        do_set_overlay(false, &state).await.unwrap();
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn damaged_panel_rejects_runtime_edits_until_the_profile_is_repaired() {
        let folder = std::env::temp_dir().join(format!(
            "mora-damaged-panel-{}",
            streamshift_relay::gen_publish_token()
        ));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("panel-settings.json");
        let original = b"{unfinished";
        std::fs::write(&path, original).unwrap();
        let mut state = app_state_gated();
        state.overlay_port = 0;
        state.panel.get_mut().unwrap().load(path.clone());
        let recovery = state.panel.get_mut().unwrap().view().load_error.unwrap();
        let app = tauri::test::mock_app();
        app.manage(state);
        let state = app.state::<AppState>();
        let chosen = state.delay_control.chosen();
        let target = set_target(62, state.clone()).await;
        let badge = set_overlay(true, state.clone()).await;
        let shortcut = set_shortcut("p60".into(), "F8".into(), state.clone()).await;
        let chosen_after = state.delay_control.chosen();
        let overlay_started = state.overlay.lock().await.is_some();
        let retained = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"{}").unwrap();
        state.panel.lock().unwrap().load(path.clone());
        set_target(62, state.clone()).await.unwrap();
        let mut restarted = panel_settings::Store::default();
        restarted.load(path);
        std::fs::remove_dir_all(folder).unwrap();
        assert_eq!(
            target,
            Err(recovery.to_string()),
            "changing the delay must report the storage error"
        );
        assert_eq!(badge, Err(recovery.to_string()));
        assert_eq!(shortcut, Err(recovery.to_string()));
        assert_eq!(chosen_after, chosen);
        assert!(!overlay_started);
        assert_eq!(retained, original);
        assert_eq!(restarted.settings().add_delay, 62);
    }

    /// Stop leaves the relay in place while its tail airs; the health tick must then remove it
    /// so Live shows Start Mora, but must never remove a relay that is accepting OBS.
    #[tokio::test]
    async fn only_a_stopped_idle_relay_is_retired() {
        let state = app_state_gated();
        let audience = audience::Service::new();
        let start = || {
            RelayHandle::start(RelayConfig {
                vertical_publish_token: None,
                relay_port: 0,
                publish_token: "retire-fixture".into(),
                targets: vec![],
                core: Config::default(),
            })
        };
        *state.relay.lock().await = Some(start().await.unwrap());
        retire_stopped_relay(&state, &audience).await;
        assert!(
            state.relay.lock().await.is_some(),
            "a listening relay must stay"
        );
        state
            .relay
            .lock()
            .await
            .as_ref()
            .unwrap()
            .close_ingest()
            .await;
        retire_stopped_relay(&state, &audience).await;
        assert!(
            state.relay.lock().await.is_none(),
            "a stopped idle relay must be retired"
        );
    }

    fn fixture_destination(id: &str) -> Destination {
        Destination {
            tiktok: None,
            orientation: "landscape".into(),
            id: id.into(),
            name: id.into(),
            url: "rtmp://127.0.0.1:9/app/synthetic".into(),
            enabled: true,
        }
    }

    #[test]
    fn managed_tiktok_config_is_valid_without_a_saved_stream_key() {
        let d: Destination = serde_json::from_value(serde_json::json!({
            "id":"managed", "orientation":"vertical", "name":"TikTok", "url":"", "enabled":true,
            "tiktok":{"title":"Tonight","category":"","game":"Other","adults_only":false}
        }))
        .unwrap();
        assert!(validate_destinations(std::slice::from_ref(&d)).is_ok());
        let mut long = d.clone();
        long.tiktok = None;
        long.url = format!("rtmp://example.invalid/live/{}", "k".repeat(1_400));
        assert!(matches!(
            validate_destinations(&[long]),
            Err(DestinationEditError::Worded { message, .. }) if message.contains("too long")
        ));
        assert!(specs(std::slice::from_ref(&d)).is_empty());
        let dto = destination_dtos(&[d], &[]);
        assert_eq!(dto[0].service, "tiktok");
    }

    #[test]
    fn managed_key_rejection_gives_session_recovery_instead_of_manual_key_entry() {
        let managed:Destination=serde_json::from_value(serde_json::json!({"id":"managed","name":"TikTok","url":"","tiktok":{"title":"Tonight","category":"","game":"Other","adults_only":false}})).unwrap();
        let live = TargetSnapshot {
            id: 1,
            destination_id: "managed".into(),
            name: "TikTok".into(),
            host: "push.tiktok.com".into(),
            state: "retrying",
            enabled: true,
            error: Some(streamshift_relay::egress::TIKTOK_KEY_REJECTED.into()),
            dropped: 0,
            skipped: 0,
            catch_up_skips: 0,
        };
        let dto = destination_dtos(std::slice::from_ref(&managed), std::slice::from_ref(&live));
        assert!(dto[0]
            .error
            .as_ref()
            .unwrap()
            .contains("Stop streaming, let the delay finish"));
        assert!(!dto[0].key_rejected, "managed keys are never pasted");
        let mut manual = managed;
        manual.tiktok = None;
        manual.url = "rtmp://push.tiktok.com/live/manual".into();
        let dto = destination_dtos(&[manual], &[live]);
        assert_eq!(
            dto[0].error.as_deref(),
            Some("TikTok rejected the key. Paste this stream's key.")
        );
        assert!(dto[0].key_rejected);
    }

    #[tokio::test]
    async fn aitum_commands_require_obs_and_refuse_overlapping_work_before_credentials() {
        let state = app_state_gated();
        assert_eq!(
            aitum_exchange(&state, false).await.unwrap().state,
            "offline"
        );
        assert_eq!(
            aitum_exchange(&state, true).await.unwrap_err(),
            aitum::Failure::Unavailable.message()
        );
        state.scene.lock().await.view.state = "rejected";
        assert_eq!(
            aitum_exchange(&state, true).await.unwrap_err(),
            aitum::Failure::Auth.message()
        );
        let _in_progress = state.aitum.lock().await;
        let error = aitum_exchange(&state, true).await.unwrap_err();
        assert!(error.contains("already in progress"));
    }

    #[test]
    fn legacy_destinations_default_to_landscape_and_invalid_orientation_is_refused() {
        let old: Destination = serde_json::from_str(r#"{"id":"old","name":"Twitch","url":"rtmp://example.invalid/app/synthetic-key","enabled":true}"#).unwrap();
        assert_eq!(old.orientation, "landscape");
        assert_eq!(
            specs(std::slice::from_ref(&old))[0].orientation,
            streamshift_relay::egress::Orientation::Landscape
        );
        let mut vertical = old;
        vertical.orientation = "vertical".into();
        let roundtrip: Destination =
            serde_json::from_str(&serde_json::to_string(&vertical).unwrap()).unwrap();
        assert_eq!(
            specs(std::slice::from_ref(&roundtrip))[0].orientation,
            streamshift_relay::egress::Orientation::Vertical
        );
        vertical.orientation = "unknown".into();
        assert!(validate_destinations(&[vertical]).is_err());
    }

    #[test]
    fn only_twitch_outputs_take_the_vod_track() {
        for (url, takes) in [
            ("rtmp://live.twitch.tv/app/key", true),
            (
                "rtmps://ingest.global-contribute.live-video.net:443/app/key",
                true,
            ),
            ("rtmp://lhr08.contribute.live-video.net/app/key", true),
            ("rtmp://a.rtmp.youtube.com/live2/key", false),
            (
                "rtmps://fa723fc1b171.global-contribute.live-video.net:443/app/key",
                false,
            ),
            ("rtmp://push.tiktokcdn.example.com/stage/key", false),
            ("rtmp://twitch.tv.example.com/app/key", false),
            ("rtmp://192.168.1.20/live/key", false),
        ] {
            let output: Destination = serde_json::from_value(
                serde_json::json!({"id":"x","name":"Twitch","url":url,"enabled":true}),
            )
            .unwrap();
            assert_eq!(specs(&[output])[0].vod_track, takes, "{url}");
        }
    }

    #[test]
    fn close_asks_for_a_publisher_or_a_delayed_tail_and_exits_when_idle() {
        let now = Instant::now();
        let mut prompt = ClosePrompt::default();
        let publishing = rtmp::Snapshot {
            broadcasting: true,
            obs_connected: true,
            conn: "live",
            ..rtmp::Snapshot::default()
        };
        assert_eq!(
            close_decision(Some(&publishing), &mut prompt, now),
            CloseDecision::Ask { tail_seconds: None }
        );
        let draining = rtmp::Snapshot {
            broadcasting: true,
            obs_connected: false,
            conn: "ending",
            ending_in_ms: 27_001,
            ..rtmp::Snapshot::default()
        };
        assert_eq!(
            close_decision(Some(&draining), &mut prompt, now),
            CloseDecision::Ask {
                tail_seconds: Some(28)
            }
        );
        assert_eq!(close_decision(None, &mut prompt, now), CloseDecision::Exit);
        assert_eq!(
            close_decision(Some(&rtmp::Snapshot::default()), &mut prompt, now),
            CloseDecision::Exit
        );
    }

    #[test]
    fn an_unacknowledged_repeat_close_exits_but_an_acknowledged_prompt_keeps_asking() {
        let live = rtmp::Snapshot {
            broadcasting: true,
            obs_connected: true,
            conn: "live",
            ..rtmp::Snapshot::default()
        };
        let now = Instant::now();
        let mut prompt = ClosePrompt::default();
        assert_eq!(
            close_decision(Some(&live), &mut prompt, now),
            CloseDecision::Ask { tail_seconds: None }
        );
        assert_eq!(
            close_decision(Some(&live), &mut prompt, now + Duration::from_secs(2)),
            CloseDecision::Ask { tail_seconds: None }
        );
        assert_eq!(
            close_decision(Some(&live), &mut prompt, now + Duration::from_secs(3)),
            CloseDecision::GracefulExit
        );
        assert_eq!(
            close_decision(Some(&live), &mut prompt, now + Duration::from_secs(4)),
            CloseDecision::AlreadyClosing
        );
        assert_eq!(
            close_decision(None, &mut prompt, now + Duration::from_secs(5)),
            CloseDecision::Exit
        );
        assert!(prompt.first_sent_at.is_none() && !prompt.acknowledged && !prompt.closing);

        let mut within_window = ClosePrompt::default();
        assert!(matches!(
            close_decision(Some(&live), &mut within_window, now),
            CloseDecision::Ask { .. }
        ));
        assert_eq!(
            close_decision(
                Some(&live),
                &mut within_window,
                now + Duration::from_secs(7)
            ),
            CloseDecision::GracefulExit
        );
        let mut stale = ClosePrompt::default();
        assert!(matches!(
            close_decision(Some(&live), &mut stale, now),
            CloseDecision::Ask { .. }
        ));
        assert!(matches!(
            close_decision(Some(&live), &mut stale, now + Duration::from_secs(60)),
            CloseDecision::Ask { .. }
        ));
        assert!(matches!(
            close_decision(Some(&live), &mut stale, now + Duration::from_secs(62)),
            CloseDecision::Ask { .. }
        ));
        assert_eq!(
            close_decision(Some(&live), &mut stale, now + Duration::from_secs(63)),
            CloseDecision::GracefulExit
        );

        let mut acknowledged = ClosePrompt::default();
        assert!(matches!(
            close_decision(Some(&live), &mut acknowledged, now),
            CloseDecision::Ask { .. }
        ));
        acknowledged.acknowledge(true);
        assert!(matches!(
            close_decision(Some(&live), &mut acknowledged, now + Duration::from_secs(4)),
            CloseDecision::Ask { .. }
        ));
        acknowledged.acknowledge(false);
        assert!(matches!(
            close_decision(Some(&live), &mut acknowledged, now + Duration::from_secs(5)),
            CloseDecision::Ask { .. }
        ));
        assert_eq!(
            close_decision(None, &mut acknowledged, now + Duration::from_secs(6)),
            CloseDecision::Exit
        );
        assert!(acknowledged.first_sent_at.is_none() && !acknowledged.acknowledged);
    }

    #[tokio::test]
    async fn a_taken_obs_port_says_how_to_recover_and_starts_once_it_is_free() {
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = other.local_addr().unwrap().port();
        let state = AppState {
            ingest_port: port,
            update_installing: AtomicBool::new(false),
            ..app_state_gated()
        };
        *state.destinations.lock().await = vec![fixture_destination("A")];
        assert_eq!(
            do_start(&state, 120, Some(0)).await.unwrap_err(),
            format!("Another app is using port {port}, which OBS needs to reach Mora. Close that app, then try again.")
        );
        drop(other);
        do_start(&state, 120, Some(0)).await.unwrap();
        let relay = state.relay.lock().await.take().unwrap();
        relay.shutdown().await;
    }

    #[tokio::test]
    async fn restarting_without_a_delay_keeps_and_clamps_the_previous_target() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let state = AppState {
            ingest_port: port,
            update_installing: AtomicBool::new(false),
            ..app_state_gated()
        };
        *state.destinations.lock().await = vec![fixture_destination("A")];
        do_start(&state, 120, Some(30)).await.unwrap();
        let target = async || {
            state
                .relay
                .lock()
                .await
                .as_ref()
                .unwrap()
                .snapshot()
                .await
                .target_ms
        };
        assert_eq!(target().await, 30_000);
        state
            .relay
            .lock()
            .await
            .as_ref()
            .unwrap()
            .set_delay_secs(90)
            .await;
        do_start(&state, 120, None).await.unwrap();
        assert_eq!(target().await, 90_000);
        do_start(&state, 60, None).await.unwrap();
        assert_eq!(target().await, 60_000);
        state.relay.lock().await.take().unwrap().shutdown().await;
    }

    #[tokio::test]
    async fn preset_hotkey_uses_the_manual_path_and_longest_delay_cap() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let state = AppState {
            ingest_port: port,
            update_installing: AtomicBool::new(false),
            ..app_state_gated()
        };
        *state.destinations.lock().await = vec![fixture_destination("A")];
        do_start(&state, 60, Some(0)).await.unwrap();
        assert_eq!(apply_hotkey_delay(&state, "p120").await, (true, 60));
        assert_eq!(
            state
                .relay
                .lock()
                .await
                .as_ref()
                .unwrap()
                .snapshot()
                .await
                .target_ms,
            60_000
        );
        assert_eq!(apply_hotkey_delay(&state, "ahead10").await, (true, 50));
        assert_eq!(apply_hotkey_delay(&state, "ahead30").await, (true, 20));
        assert_eq!(
            apply_hotkey_delay(&state, "ahead30").await,
            (true, 0),
            "stops at live"
        );
        assert_eq!(apply_hotkey_delay(&state, "add").await, (true, 30));
        assert_eq!(apply_hotkey_delay(&state, "remove").await, (true, 0));
        state.relay.lock().await.take().unwrap().shutdown().await;
    }
    #[tokio::test]
    async fn disconnecting_obs_aborts_reconnect_without_changing_delay() {
        struct Ended(Arc<AtomicBool>);
        impl Drop for Ended {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let state = AppState {
            ingest_port: port,
            update_installing: AtomicBool::new(false),
            ..app_state_gated()
        };
        *state.destinations.lock().await = vec![fixture_destination("A")];
        do_start(&state, 60, Some(30)).await.unwrap();
        let mut settings = state.scene.lock().await.view.settings.clone();
        settings.enabled = true;
        state.scene.lock().await.save(settings).unwrap();
        let ended = Arc::new(AtomicBool::new(false));
        let guard = Ended(ended.clone());
        *state.scene_task.lock().await = Some(tokio::spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        }));
        tokio::task::yield_now().await;
        stop_obs_connection(&state).await.unwrap();
        assert!(ended.load(Ordering::SeqCst), "reconnect task was aborted");
        assert!(!state.scene.lock().await.view.settings.enabled);
        assert_eq!(
            state
                .relay
                .lock()
                .await
                .as_ref()
                .unwrap()
                .snapshot()
                .await
                .target_ms,
            30_000
        );
        state.relay.lock().await.take().unwrap().shutdown().await;
    }

    #[test]
    fn destination_identity_migration_preserves_saved_fields_and_survives_reload() {
        let mut old: Destination = serde_json::from_str(
            r#"{"name":"Legacy","url":"rtmp://fixture.invalid/app/synthetic-key","enabled":false}"#,
        )
        .unwrap();
        assert!(assign_destination_identity(&mut old, &[]));
        assert!(!old.id.is_empty());
        let encoded = serde_json::to_string(&old).unwrap();
        let mut reloaded: Destination = serde_json::from_str(&encoded).unwrap();
        assert!(!assign_destination_identity(&mut reloaded, &[]));
        assert_eq!(reloaded.id, old.id);
        assert!(
            reloaded.name == "Legacy"
                && reloaded.url.ends_with("/synthetic-key")
                && !reloaded.enabled
        );
        assert!(assign_destination_identity(&mut reloaded, &[old.clone()]));
        assert_ne!(
            reloaded.id, old.id,
            "duplicated persisted IDs must be repaired"
        );
    }

    fn toggle_off(id: &str) -> DestinationEdit {
        DestinationEdit::Update {
            orientation: None,
            id: id.into(),
            name: None,
            url: None,
            key: None,
            enabled: Some(false),
        }
    }

    #[tokio::test]
    async fn retrying_an_applied_removal_saves_the_remaining_outputs_without_restoring_the_key() {
        let state = app_state_gated();
        let removed = state.destinations.lock().await[0].id.clone();
        let kept = fixture_destination("kept");
        let expected = serde_json::to_value(&kept).unwrap();
        state.destinations.lock().await.push(kept);
        for _ in 0..2 {
            let failure = edit_destinations(
                &state,
                DestinationEdit::Remove(removed.clone()),
                |_| async { Err("synthetic storage failure".into()) },
            )
            .await
            .unwrap_err();
            assert!(
                matches!(failure, DestinationEditError::Applied {applied_id, ..} if applied_id == removed),
                "An already applied removal must still attempt its durable save"
            );
            assert_eq!(state.destinations.lock().await.len(), 1);
            assert_eq!(
                serde_json::to_value(&state.destinations.lock().await[0]).unwrap(),
                expected
            );
        }
        edit_destinations(
            &state,
            DestinationEdit::Remove(removed),
            |rows| async move {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].id, "kept");
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_value(&state.destinations.lock().await[0]).unwrap(),
            expected
        );
    }

    #[tokio::test]
    async fn failed_new_output_save_reports_the_applied_identity_without_its_key() {
        let state = app_state_gated();
        let original = serde_json::to_value(&state.destinations.lock().await[0]).unwrap();
        let mut output = fixture_destination("pending");
        output.id = "pending".into();
        output.url = "rtmps://example.invalid/live/write-only-sentinel".into();
        let failure = edit_destinations(&state, DestinationEdit::Add(output), |_| async {
            Err("synthetic storage failure".into())
        })
        .await
        .unwrap_err();
        let failure = serde_json::to_value(failure).unwrap();
        assert_eq!(failure["applied_id"], "pending");
        assert_eq!(
            failure["message"],
            "Outputs work until Mora closes but weren't saved. Save again. {reason}"
        );
        assert_eq!(failure["fields"]["reason"], "synthetic storage failure");
        assert!(!failure.to_string().contains("write-only-sentinel"));
        assert_eq!(state.destinations.lock().await[1].id, "pending");
        edit_destinations(
            &state,
            DestinationEdit::Update {
                orientation: None,
                id: "pending".into(),
                name: Some("Saved".into()),
                url: None,
                key: None,
                enabled: None,
            },
            |rows| async move {
                assert_eq!(rows.len(), 2);
                assert_eq!(
                    rows[1].url,
                    "rtmps://example.invalid/live/write-only-sentinel"
                );
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(state.destinations.lock().await[1].name, "Saved");
        assert_eq!(
            serde_json::to_value(&state.destinations.lock().await[0]).unwrap(),
            original
        );
    }

    #[tokio::test]
    async fn replacing_a_write_only_key_preserves_the_saved_endpoint() {
        let state = app_state_gated();
        let mut original = fixture_destination("A");
        original.url = "rtmps://example.invalid:443/live2/old-key?old=1".into();
        let id = original.id.clone();
        *state.destinations.lock().await = vec![original];
        edit_destinations(
            &state,
            DestinationEdit::Update {
                orientation: None,
                id,
                name: Some("Renamed".into()),
                url: None,
                key: Some("new-key?option=1".into()),
                enabled: None,
            },
            |next| async move {
                assert_eq!(
                    next[0].url,
                    "rtmps://example.invalid:443/live2/new-key?option=1"
                );
                Ok(())
            },
        )
        .await
        .unwrap();
        let rows = state.destinations.lock().await;
        assert_eq!(rows[0].name, "Renamed");
        assert_eq!(
            rows[0].url,
            "rtmps://example.invalid:443/live2/new-key?option=1"
        );
    }

    async fn assert_destination_views(state: &AppState, saved: &Mutex<Vec<Destination>>) {
        let cached = state.destinations.lock().await.clone();
        let persisted = saved.lock().await.clone();
        assert!(
            serde_json::to_value(&cached).unwrap() == serde_json::to_value(&persisted).unwrap(),
            "cache and persisted configuration differ"
        );
        if let Some(relay) = state.relay.lock().await.as_ref() {
            let live = relay.target_snapshots().await;
            assert_eq!(live.len(), cached.len());
            for (target, config) in live.iter().zip(&cached) {
                assert_eq!(target.destination_id, config.id);
                assert_eq!(target.enabled, config.enabled);
            }
        }
    }

    #[tokio::test]
    async fn destination_transactions_preserve_overlapping_toggles_and_add_remove() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let state = AppState {
            ingest_port: port,
            update_installing: AtomicBool::new(false),
            ..app_state_gated()
        };
        *state.destinations.lock().await = vec![fixture_destination("A"), fixture_destination("B")];
        do_start(&state, 120, Some(0)).await.unwrap();
        let saved = Mutex::new(state.destinations.lock().await.clone());
        let save = |next| async {
            *saved.lock().await = next;
            Ok(())
        };
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let first = edit_destinations(&state, toggle_off("A"), |next| async {
            entered_tx.send(()).unwrap();
            resume_rx.await.unwrap();
            save(next).await
        });
        let overlap = async {
            entered_rx.await.unwrap();
            let second = edit_destinations(&state, toggle_off("B"), save);
            tokio::pin!(second);
            // Poll the real second transaction while the first is stopped inside storage.
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(
                    std::future::Future::poll(second.as_mut(), cx).is_pending()
                ))
                .await
            );
            resume_tx.send(()).unwrap();
            second.await.unwrap();
        };
        let (first, ()) = tokio::join!(first, overlap);
        first.unwrap();
        assert_destination_views(&state, &saved).await;
        assert!(state.destinations.lock().await.iter().all(|d| !d.enabled));

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let add = edit_destinations(
            &state,
            DestinationEdit::Add(fixture_destination("C")),
            |next| async {
                entered_tx.send(()).unwrap();
                resume_rx.await.unwrap();
                save(next).await
            },
        );
        let remove = async {
            entered_rx.await.unwrap();
            let remove = edit_destinations(&state, DestinationEdit::Remove("A".into()), save);
            tokio::pin!(remove);
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(
                    std::future::Future::poll(remove.as_mut(), cx).is_pending()
                ))
                .await
            );
            resume_tx.send(()).unwrap();
            remove.await.unwrap();
        };
        let (added, ()) = tokio::join!(add, remove);
        added.unwrap();
        assert_destination_views(&state, &saved).await;
        let ids: Vec<_> = state
            .destinations
            .lock()
            .await
            .iter()
            .map(|d| d.id.clone())
            .collect();
        assert_eq!(ids, ["B", "C"]);
        let stale = edit_destinations(&state, toggle_off("A"), |_| async {
            panic!("stale ID must not write storage")
        })
        .await
        .unwrap_err();
        assert!(
            matches!(stale, DestinationEditError::Rejected(message) if message.contains("That output no longer exists"))
        );
        assert_destination_views(&state, &saved).await;
        state.relay.lock().await.take().unwrap().shutdown().await;
    }

    #[tokio::test]
    async fn destination_storage_failure_is_live_and_start_waits_for_the_latest_edit() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let state = AppState {
            ingest_port: port,
            update_installing: AtomicBool::new(false),
            ..app_state_gated()
        };
        *state.destinations.lock().await = vec![fixture_destination("A")];
        do_start(&state, 120, Some(0)).await.unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let edit = edit_destinations(&state, toggle_off("A"), |_| async {
            entered_tx.send(()).unwrap();
            resume_rx.await.unwrap();
            Err("synthetic Credential Manager failure".into())
        });
        let start = async {
            entered_rx.await.unwrap();
            let start = do_start(&state, 120, Some(0));
            tokio::pin!(start);
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(
                    std::future::Future::poll(start.as_mut(), cx).is_pending()
                ))
                .await
            );
            resume_tx.send(()).unwrap();
            assert!(start.await.unwrap_err().contains("switched off"));
        };
        let (edited, ()) = tokio::join!(edit, start);
        assert!(
            matches!(edited.unwrap_err(), DestinationEditError::Applied {message,..} if message.starts_with("Outputs work until Mora closes"))
        );
        assert!(!state.destinations.lock().await[0].enabled);
        assert!(
            !state
                .relay
                .lock()
                .await
                .as_ref()
                .unwrap()
                .target_snapshots()
                .await[0]
                .enabled
        );
        state.relay.lock().await.take().unwrap().shutdown().await;
    }

    /// Regression: once the updater has committed to installing, `do_start` must refuse
    /// to bring up a new relay, so a broadcast can't start in the download window and be
    /// dropped by the restart. The refusal is reached before any port is bound or URL parsed,
    /// so the test stays fully offline.
    #[test]
    fn restart_keeps_every_blocker_and_accepts_idle() {
        assert_eq!(
            restart_reason(true, false, false, false, false),
            Some(RESTART_BROADCAST)
        );
        assert_eq!(
            restart_reason(false, true, false, false, false),
            Some(RESTART_UPDATE)
        );
        assert_eq!(
            restart_reason(false, false, true, false, false),
            Some(RESTART_TIKTOK)
        );
        assert_eq!(
            restart_reason(false, false, false, true, false),
            Some(RESTART_OBS)
        );
        assert_eq!(
            restart_reason(false, false, false, false, true),
            Some(RESTART_SETTINGS)
        );
        assert_eq!(restart_reason(false, false, false, false, false), None);
    }

    #[tokio::test]
    async fn idle_restart_excludes_ini_edits_updates_and_listener_restarts() {
        let state = app_state_gated();
        assert!(matches!(take_idle(&state, true).await, Err(ref e) if e == RESTART_UPDATE));
        state.update_installing.store(false, Ordering::SeqCst);
        let edit = state.obs_ini_edit.lock().await;
        assert!(matches!(take_idle(&state, true).await, Err(ref e) if e == RESTART_OBS));
        drop(edit);
        let room = state.tiktok_observation.lock().await;
        assert!(matches!(take_idle(&state, true).await, Err(ref e) if e == RESTART_TIKTOK));
        drop(room);
        assert!(take_idle(&state, true).await.unwrap().is_none());
        assert!(do_start(&state, 120, None)
            .await
            .unwrap_err()
            .contains("Restarting"));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_restart_finishes_even_if_an_overlay_owner_stalls() {
        let state = app_state_gated();
        state.update_installing.store(false, Ordering::SeqCst);
        let audience = audience::Service::new();
        let _stalled = state.overlay.lock().await;
        let relay = take_idle(&state, true).await.unwrap();
        timeout(
            Duration::from_secs(6),
            finish_idle_restart(&state, &audience, relay),
        )
        .await
        .expect("restart must progress after the idle cleanup deadline");
    }

    #[tokio::test]
    async fn do_start_refuses_while_update_installing() {
        let state = app_state_gated();
        let err = do_start(&state, 120, Some(0))
            .await
            .expect_err("do_start must refuse while an install is committed");
        assert!(err.contains("update"), "unexpected error: {err}");
        assert!(
            state.relay.lock().await.is_none(),
            "no relay should have been started"
        );
    }

    /// A YouTube destination saved by the old preset moves onto TLS.
    #[test]
    fn upgrade_steps_are_recorded_once_done() {
        let folder = std::env::temp_dir().join(format!(
            "mora-schema-{}",
            streamshift_relay::gen_publish_token()
        ));
        assert_eq!(
            saved_schema(&folder),
            0,
            "a missing folder is a fresh upgrade"
        );
        save_schema(&folder);
        assert_eq!(saved_schema(&folder), SCHEMA_VERSION);
        std::fs::write(folder.join(SCHEMA_FILE), "garbled").unwrap();
        assert_eq!(
            saved_schema(&folder),
            0,
            "an unreadable record runs the steps again"
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Every YouTube destination Mora ever created used the plaintext ingest, because the
    /// preset could not emit anything else. Fixing the preset only helps new ones; without this
    /// the existing setups keep sending a reusable publish credential in the clear forever.
    #[test]
    fn a_saved_youtube_destination_is_upgraded_to_tls() {
        let mut list = vec![Destination {
            tiktok: None,
            orientation: "landscape".into(),
            id: streamshift_relay::gen_publish_token(),
            name: "YouTube".into(),
            url: "rtmp://a.rtmp.youtube.com/live2/abcd-efgh-ijkl-mnop-qrst".into(),
            enabled: true,
        }];
        assert_eq!(migrate_youtube_to_tls(&mut list), 1);
        assert_eq!(
            list[0].url, "rtmps://a.rtmps.youtube.com:443/live2/abcd-efgh-ijkl-mnop-qrst",
            "the key must be carried across untouched onto the documented TLS endpoint"
        );
        // Idempotent: a second launch must not rewrite an address that is already correct.
        assert_eq!(migrate_youtube_to_tls(&mut list), 0);
    }

    /// ...and it touches nothing else. A saved destination records no preset, only a URL, so
    /// the migration's whole safety argument is that it matches one exact shape.
    #[test]
    fn the_youtube_upgrade_leaves_every_other_destination_alone() {
        let untouched = [
            // A Custom URL the user typed. Superficially similar, deliberately not matched.
            "rtmp://a.rtmp.youtube.com/live/some-key",
            "rtmp://b.rtmp.youtube.com/live2/some-key",
            "rtmp://my-own-server.example/live2/some-key",
            // Twitch, which stays plaintext until a TLS host is confirmed per region.
            "rtmp://lhr03.contribute.live-video.net/app/live_123",
            // Already on TLS.
            "rtmps://a.rtmps.youtube.com:443/live2/some-key",
            // The loopback ingest OBS publishes into, which must never be rewritten.
            "rtmp://127.0.0.1:1935/live",
        ];
        let mut list: Vec<Destination> = untouched
            .iter()
            .map(|u| Destination {
                tiktok: None,
                orientation: "landscape".into(),
                id: streamshift_relay::gen_publish_token(),
                name: "d".into(),
                url: (*u).to_string(),
                enabled: true,
            })
            .collect();
        assert_eq!(
            migrate_youtube_to_tls(&mut list),
            0,
            "nothing should change"
        );
        for (i, d) in list.iter().enumerate() {
            assert_eq!(
                d.url, untouched[i],
                "the migration rewrote {}",
                untouched[i]
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "30-second isolated CPU measurement, run explicitly before and after idle changes"]
    async fn measure_idle_components() {
        fn cpu_ms() -> u64 {
            use windows_sys::Win32::{
                Foundation::FILETIME,
                System::Threading::{GetCurrentProcess, GetProcessTimes},
            };
            let mut created = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut ended = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut kernel = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut user = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            assert_ne!(
                unsafe {
                    GetProcessTimes(
                        GetCurrentProcess(),
                        &mut created,
                        &mut ended,
                        &mut kernel,
                        &mut user,
                    )
                },
                0
            );
            (((kernel.dwHighDateTime as u64) << 32 | kernel.dwLowDateTime as u64)
                + ((user.dwHighDateTime as u64) << 32 | user.dwLowDateTime as u64))
                / 10000
        }
        let relay = RelayHandle::start(RelayConfig {
            vertical_publish_token: None,
            relay_port: 0,
            publish_token: "isolated-fixture".into(),
            targets: vec![],
            core: Config::default(),
        })
        .await
        .unwrap();
        let start = std::time::Instant::now();
        let before = cpu_ms();
        tokio::time::sleep(Duration::from_secs(30)).await;
        println!(
            "IDLE_PROBE elapsed_ms={} cpu_ms={} pump_wakeups={} process_snapshots={}",
            start.elapsed().as_millis(),
            cpu_ms() - before,
            relay.shared.pump_wakeups(),
            0
        );
        relay.shutdown().await;
    }

    /// A destination's stream key lives inside its RTMP URL, and the URL must never
    /// cross the IPC boundary to the webview. This exercises the *stopped-relay* projection
    /// (no live snapshots), where `get_state` re-parses the saved URL itself - the path the
    /// relay-crate `TargetSnapshot` test does not cover - and serializes the DTO exactly as
    /// Tauri would before handing it to the webview.
    #[tokio::test]
    async fn destination_dtos_never_carry_the_stream_key() {
        const KEY: &str = "live_SENTINEL_STREAM_KEY_9f3a2b";
        let saved = vec![
            Destination {
                tiktok: None,
                orientation: "landscape".into(),
                id: streamshift_relay::gen_publish_token(),
                name: "Twitch".into(),
                url: format!("rtmp://live.twitch.tv/app/{KEY}"),
                enabled: true,
            },
            // A disabled, never-connected row still gets its URL parsed for the host.
            Destination {
                tiktok: None,
                orientation: "landscape".into(),
                id: streamshift_relay::gen_publish_token(),
                name: "YouTube".into(),
                url: format!("rtmp://a.rtmp.youtube.com/live2/{KEY}"),
                enabled: false,
            },
        ];

        // No live snapshots → the stopped-relay branch that parses `d.url` directly.
        let mut scrub = Vec::new();
        let state = app_state_gated();
        *state.destinations.lock().await = saved.clone();
        let dtos = state_dto_inner(&state, Some(&mut scrub)).await.destinations;
        assert_eq!(scrub, destination_redactions(&saved));
        assert!(scrub.iter().any(|value| value == KEY));
        let json = serde_json::to_string(&dtos).expect("DTOs serialize");
        assert!(
            !json.contains(KEY),
            "the stream key must never cross the IPC boundary: {json}"
        );
        assert!(
            !json.contains("/app/") && !json.contains("/live2/"),
            "no playpath should reach the webview either: {json}"
        );
        // …but the host must still be shown so the UI can say where it publishes.
        assert!(
            json.contains("live.twitch.tv") && json.contains("a.rtmp.youtube.com"),
            "the host should survive the projection: {json}"
        );

        // The whole StateDto envelope carries the DTOs and Mora's own local tokens; assert a
        // service key never appears anywhere in the serialized state the webview receives. This
        // fails loudly if a future field is added that smuggles the URL back across.
        let dto = StateDto {
            inputs: vec![],
            vertical_publish_token: "vertical-fixture".into(),
            tiktok_managed: false,
            runtime: app_logging::runtime_info().clone(),
            logging: app_logging::status(),
            conn: "waiting".into(),
            delay_ms: 0,
            output_started: false,
            starting_in_ms: 0,
            ending_in_ms: 0,
            target_ms: 0,
            chosen_ms: 0,
            lowered_to_ms: None,
            reachable_ms: 0,
            buffered_bytes: 0,
            gop_ms: 0,
            achievable_max_delay_ms: 120_000,
            input_bytes_per_sec: 0,
            broadcasting: false,
            elapsed_ms: 0,
            forced_cuts: 0,
            dropped_total: 0,
            skipped_total: 0,
            catch_up_skips_total: 0,
            timing_resets: 0,
            timing_reset_ms: 0,
            pump_cadence: CadenceSummary::default(),
            error: None,
            running: false,
            publish_token: "mora-local-token".into(),
            ingest_url: "rtmp://127.0.0.1:1935/live".into(),
            destinations: dtos,
            overlay_enabled: false,
            overlay_url: "http://127.0.0.1:3737/overlay?token=overlay-token".into(),
            restart_blocker: None,
        };
        let envelope = serde_json::to_string(&dto).expect("StateDto serializes");
        assert!(
            !envelope.contains(KEY),
            "no stream key may appear anywhere in the webview state: {envelope}"
        );
    }
}

/// Guards on the sanitised support report.
///
/// The report goes to the clipboard and from there into a support thread, so it is the one place
/// where an accidental secret leaves the machine in plain text. `support_report` is deliberately
/// pure so these tests can read every byte of it.
// unit: Mora's backend runs only inside its Tauri window; these drive its commands with faked storage, clock and network.
#[cfg(test)]
mod support_report_tests {
    use super::*;

    /// Recognisable stand-ins for each secret class the user's brief names - distinctive enough
    /// that a hit in the report cannot be a coincidence.
    const STREAM_KEY: &str = "live_999888777_SENTINELstreamkey";
    const PUBLISH_TOKEN: &str = "mora-SENTINELpublishtoken";
    const OVERLAY_TOKEN: &str = "ovl-SENTINELoverlaytoken";
    const OAUTH_TOKEN: &str = "ya29.SENTINELoauthaccesstoken";
    const TWITCH_TOKEN: &str = "twitch-SENTINELrefreshtoken";
    const TWITCH_CLIENT_ID: &str = "clientSENTINEL123456789012345";
    const TWITCH_ACCESS: &str = "access-SENTINELtwitchtoken";
    const OBS_PASSWORD: &str = "obs-SENTINELwebsocketpassword";

    /// A worst-case state: the user pasted their stream key into the destination *name*, and a
    /// backend error quoted the full publish URL. Both are paths a secret could ride in on.
    fn hostile_state() -> StateDto {
        StateDto {
            inputs: vec![InputDto { orientation:"vertical", connected:false, state:"error", delay_ms:30000, buffered_ms:30000, buffered_bytes:29000000, capacity_bytes:268435456, pace_error_ms:2, forced_cuts:3, timing_resets:2, timing_reset_ms:7000, input_bytes_per_sec:750000, gop_ms:2000, error:Some("VERTICAL-secret-sentinel".into()) }],
            vertical_publish_token: "VERTICAL-secret-sentinel".into(),
            tiktok_managed: false,
            runtime: app_logging::runtime_info().clone(),
            logging: app_logging::status(),
            conn: "live".into(),
            delay_ms: 30_000,
            output_started: true,
            starting_in_ms: 0,
            ending_in_ms: 0,
            target_ms: 30_000,
            chosen_ms: 30_000,
            lowered_to_ms: None,
            reachable_ms: 32_000,
            buffered_bytes: 3_000_000,
            gop_ms: 2_000,
            achievable_max_delay_ms: 120_000,
            input_bytes_per_sec: 93_750,
            broadcasting: true,
            elapsed_ms: 0,
            forced_cuts: 1,
            dropped_total: 4,
            skipped_total: 29,
            catch_up_skips_total: 1,
            timing_resets: 1,
            timing_reset_ms: 3_500,
            pump_cadence: CadenceSummary {
                ticks: 72_000,
                p50_ms: 6,
                p99_ms: 16,
                max_ms: 180,
                late: 3,
            },
            error: Some(format!(
                "publish rejected for rtmp://live.twitch.tv/app/{STREAM_KEY}"
            )),
            running: true,
            publish_token: PUBLISH_TOKEN.into(),
            ingest_url: "rtmp://127.0.0.1:1935/live".into(),
            destinations: vec![DestinationDto {
                tiktok: None,
                orientation: "landscape".into(),
                id: "test-destination".into(),
                name: format!("Twitch {STREAM_KEY} {TWITCH_TOKEN} {TWITCH_CLIENT_ID} {TWITCH_ACCESS} {OBS_PASSWORD} VERTICAL-secret-sentinel"),
                host: "live.twitch.tv".into(),
                service: "twitch",
                encrypted: true,
                enabled: true,
                state: "live".into(),
                error: Some(format!("last handshake used {STREAM_KEY}")),
                key_rejected: false,
                dropped: 4,
                skipped: 29,
                catch_up_skips: 1,
            }],
            overlay_enabled: true,
            overlay_url: format!("http://127.0.0.1:3737/overlay?token={OVERLAY_TOKEN}"),
            restart_blocker: None,
        }
    }

    fn report_of(state: &StateDto) -> String {
        support_report(&Diagnostics {
            version: "0.1.0",
            os: "Windows 11 Pro (build 26200.1) x86_64",
            state,
            update: &UpdateStatus::idle(),
            secrets: &[
                "VERTICAL-secret-sentinel".into(),
                PUBLISH_TOKEN.to_string(),
                OVERLAY_TOKEN.to_string(),
                format!("rtmp://live.twitch.tv/app/{STREAM_KEY}"),
                STREAM_KEY.to_string(),
                TWITCH_TOKEN.to_string(),
                TWITCH_CLIENT_ID.to_string(),
                TWITCH_ACCESS.to_string(),
                OBS_PASSWORD.to_string(),
            ],
        })
    }

    /// **The requirement.** No sentinel value of any secret class may appear in the report, even
    /// when the state handed in is doing its best to smuggle one through.
    #[test]
    fn secret_sentinels_never_reach_the_support_report() {
        let report = report_of(&hostile_state());
        for (label, secret) in [
            ("vertical publish token", "VERTICAL-secret-sentinel"),
            ("stream key", STREAM_KEY),
            ("publish token", PUBLISH_TOKEN),
            ("overlay token", OVERLAY_TOKEN),
            ("Twitch refresh token", TWITCH_TOKEN),
            ("Twitch Client ID", TWITCH_CLIENT_ID),
            ("Twitch access token", TWITCH_ACCESS),
            ("OBS password", OBS_PASSWORD),
        ] {
            assert!(
                !report.contains(secret),
                "the {label} reached the support report:\n{report}"
            );
        }
        // The distinctive middle of each sentinel, in case a future edit truncates rather than
        // removes - a half-key is still a leak.
        for fragment in [
            "SENTINELstreamkey",
            "SENTINELlicence",
            "SENTINELinstanceid",
            "SENTINELpublishtoken",
            "SENTINELoverlaytoken",
            "SENTINELrefreshtoken",
            "SENTINELwebsocketpassword",
        ] {
            assert!(
                !report.contains(fragment),
                "`{fragment}` survived scrubbing:\n{report}"
            );
        }
        // Where a secret was, the reader sees that something was taken out.
        assert!(
            report.contains(REDACTED),
            "a scrubbed report should say so:\n{report}"
        );
    }

    /// The excluded classes that have no report field at all. A field for one of these would be a
    /// design mistake, not a scrubbing failure, so assert on the *shape* of the report.
    #[test]
    fn the_report_has_no_field_for_a_token_a_url_or_chat() {
        let report = report_of(&hostile_state()).to_lowercase();
        for forbidden in [
            "publish token",
            "overlay url",
            "ingest url",
            "access token",
            "refresh token",
            "oauth",
            "chat",
            "dock",
            "message:",
        ] {
            assert!(
                !report.contains(forbidden),
                "the report must not carry a `{forbidden}` field:\n{report}"
            );
        }
        // A token the report never renders cannot leak even if it is not in the scrub list.
        let unscrubbed = support_report(&Diagnostics {
            version: "0.1.0",
            os: "test",
            state: &hostile_state(),
            update: &UpdateStatus::idle(),
            secrets: &[],
        });
        assert!(
            !unscrubbed.contains(OAUTH_TOKEN),
            "an OAuth token has no way into the report in the first place"
        );
    }

    /// The other half of the contract: a sanitised report still has to be *useful*, or support
    /// asks the twenty questions anyway.
    #[test]
    fn the_report_carries_what_support_actually_needs() {
        let mut state = hostile_state();
        state.destinations[0].name = "Twitch".into();
        state.destinations[0].error = None;
        state.error = None;
        let report = report_of(&state);
        for expected in [
            "0.1.0",                // app version
            "Windows 11 Pro",       // OS
            "obs/ingest:     live", // relay state
            "delay:          30000 ms",
            "every 2000 ms (measured)", // keyframe interval, measured not assumed
            "live.twitch.tv",           // destination host
            "dropped 4",
            "== Updater ==",
        ] {
            assert!(
                report.contains(expected),
                "the report should carry `{expected}`:\n{report}"
            );
        }
        // 93,750 bytes/s is 750 kbps: a measurement, and labelled as one.
        assert!(
            report.contains("stream rate:    ~750 kbps (measured)"),
            "the measured rate should be reported:\n{report}"
        );
    }

    /// Before OBS has published enough to measure, the report says "not measured yet" rather than
    /// implying the encode has been checked and is fine.
    #[test]
    fn unmeasured_media_facts_say_so() {
        let state = StateDto {
            inputs: vec![],
            vertical_publish_token: "vertical-fixture".into(),
            tiktok_managed: false,
            conn: "waiting".into(),
            reachable_ms: 0,
            buffered_bytes: 0,
            input_bytes_per_sec: 0,
            gop_ms: 0,
            running: false,
            destinations: vec![],
            ..hostile_state()
        };
        let report = report_of(&state);
        assert!(
            report.contains("keyframes:      not measured yet"),
            "an unmeasured keyframe interval must not read as verified:\n{report}"
        );
        assert!(
            report.contains("stream rate:    not measured yet"),
            "an unmeasured rate must not read as verified:\n{report}"
        );
        assert!(
            report.contains("(none configured)"),
            "an empty destination list should be explicit:\n{report}"
        );
    }

    /// Length is not evidence. A known credential is redacted however short it is - only the empty
    /// string is skipped, and only because `str::replace("", _)` would splice the placeholder
    /// between every character of the report.
    #[test]
    fn every_non_empty_credential_is_scrubbed_however_short() {
        let text = "phase:          licensed\nhost live.twitch.tv\n".to_string();

        // No key on a destination: empties must leave the report intact.
        let out = scrub(text.clone(), &["".into(), String::new()]);
        assert_eq!(out, text, "an empty secret must be a no-op, not a splice");

        // A two-character key really is someone's key on a self-hosted server.
        let out = scrub("stream key ab live\n".to_string(), &["ab".into()]);
        assert!(
            !out.contains("ab") && out.contains(REDACTED),
            "a short credential is still a credential: {out}"
        );

        let out = scrub(text, &["live.twitch.tv".into()]);
        assert!(out.contains(REDACTED) && !out.contains("live.twitch.tv"));
    }

    /// A short custom-RTMP stream key, smuggled in through both a destination name and a
    /// destination error, is gone from the finished report.
    #[test]
    fn a_short_custom_rtmp_key_never_reaches_the_report() {
        const SHORT: &str = "k7";
        let saved = vec![Destination {
            tiktok: None,
            orientation: "landscape".into(),
            id: streamshift_relay::gen_publish_token(),
            name: format!("Backup {SHORT}"),
            url: format!("rtmp://rtmp.example.test/live/{SHORT}"),
            enabled: true,
        }];
        let secrets = destination_redactions(&saved);
        assert!(
            secrets.iter().any(|s| s == SHORT),
            "the parsed key must be listed on its own: {secrets:?}"
        );

        let state = StateDto {
            inputs: vec![],
            vertical_publish_token: "vertical-fixture".into(),
            tiktok_managed: false,
            error: None,
            destinations: vec![DestinationDto {
                tiktok: None,
                orientation: "landscape".into(),
                id: "test-destination".into(),
                name: saved[0].name.clone(),
                host: "rtmp.example.test".into(),
                service: "custom",
                encrypted: false,
                enabled: true,
                state: "live".into(),
                error: Some(format!("rejected key {SHORT}")),
                key_rejected: false,
                dropped: 0,
                skipped: 0,
                catch_up_skips: 0,
            }],
            ..hostile_state()
        };
        let report = support_report(&Diagnostics {
            version: "0.1.0",
            os: "test",
            state: &state,
            update: &UpdateStatus::idle(),
            secrets: &secrets,
        });
        assert!(
            !report.contains(SHORT),
            "a short custom stream key survived scrubbing:\n{report}"
        );
        assert!(
            report.contains("rtmp.example.test"),
            "the host is not a secret and should still be reported:\n{report}"
        );
    }

    /// **The redaction race.** The rendered rows and the scrub list must come from one destination
    /// snapshot. Deriving them from two separate locks lets an edit land in between: the report
    /// still carries the *old* key while the scrub list only knows the new one.
    #[test]
    fn the_scrub_list_and_the_report_describe_one_snapshot() {
        const OLD_KEY: &str = "live_111_OLDSENTINELkey";
        const NEW_KEY: &str = "live_222_NEWSENTINELkey";
        let old = vec![Destination {
            tiktok: None,
            orientation: "landscape".into(),
            id: streamshift_relay::gen_publish_token(),
            // Worst case: the key is in the name, so the DTO projection carries it even though the
            // URL never crosses IPC.
            name: format!("Twitch {OLD_KEY}"),
            url: format!("rtmp://live.twitch.tv/app/{OLD_KEY}"),
            enabled: true,
        }];
        let replaced = vec![Destination {
            tiktok: None,
            orientation: "landscape".into(),
            id: streamshift_relay::gen_publish_token(),
            name: "Twitch".into(),
            url: format!("rtmp://live.twitch.tv/app/{NEW_KEY}"),
            enabled: true,
        }];

        // The DTO the user is shown was projected from `old`.
        let dto = StateDto {
            inputs: vec![],
            vertical_publish_token: "vertical-fixture".into(),
            tiktok_managed: false,
            error: None,
            destinations: destination_dtos(&old, &[]),
            ..hostile_state()
        };
        let render = |secrets: &[String]| {
            support_report(&Diagnostics {
                version: "0.1.0",
                os: "test",
                state: &dto,
                update: &UpdateStatus::idle(),
                secrets,
            })
        };

        // Two locks: the scrub list came from the *replaced* list, so the old key walks out.
        let stale = render(&destination_redactions(&replaced));
        assert!(
            stale.contains(OLD_KEY),
            "this test is only meaningful if a mismatched scrub list leaks:\n{stale}"
        );

        // One lock: display and scrub list agree, and nothing leaks.
        let same = render(&destination_redactions(&old));
        assert!(
            !same.contains(OLD_KEY) && !same.contains("OLDSENTINELkey"),
            "one snapshot must redact what that snapshot rendered:\n{same}"
        );
    }

    #[test]
    fn support_report_carries_logger_failure_and_pressure_from_the_same_snapshot() {
        let mut state = hostile_state();
        state.logging = app_logging::LogStatus {
            state: "unavailable",
            queued_records: 7,
            queued_bytes: 2048,
            dropped_records: 12,
            dropped_important: 3,
            oversized_records: 2,
            write_failures: 4,
            last_error: Some("permission_denied"),
            shutdown_timed_out: true,
        };
        let report = report_of(&state);
        assert!(report.contains("file logging:   unavailable"));
        assert!(report.contains("log queue:      7 records / 2048 bytes"));
        assert!(report.contains("log skipped:    12 (3 warnings/errors; 2 oversized)"));
        assert!(report.contains("log I/O faults: 4") && report.contains("permission_denied"));
        assert!(report.contains("log flush timeout: true"));
        state.logging = app_logging::LogStatus {
            state: "writing",
            ..app_logging::LogStatus::default()
        };
        let recovered = report_of(&state);
        assert!(
            recovered.contains("file logging:   writing")
                && !recovered.contains("permission_denied")
        );
    }

    /// The broadcast-wide drop total reaches the copied report.
    ///
    /// The panel keeps warning about drops from a destination the user has since removed,
    /// because the relay's session ledger outlives the row. Without this line the report shows
    /// current rows only, so support sees a clean sheet while the user is looking at a warning.
    /// A slideshow on stream with a clean "0 dropped" report was the original blind spot:
    /// skips and timing resets must reach support as counts.
    #[test]
    fn the_report_carries_skips_and_timing_resets() {
        let report = report_of(&hostile_state());
        for line in [
            "skipped total:  29 units in 1 catch-up skips",
            "timing resets:  1 (+3500 ms delay)",
            "pump cadence:   72000 ticks, p50 <= 6 ms, p99 <= 16 ms, max 180 ms, 3 over 50 ms",
            "dropped 4, skipped 29 (1 catch-up skips)",
        ] {
            assert!(report.contains(line), "missing {line:?}:\n{report}");
        }
    }

    #[test]
    fn the_report_carries_the_broadcast_drop_total_with_no_destinations_left() {
        let state = StateDto {
            inputs: vec![],
            vertical_publish_token: "vertical-fixture".into(),
            tiktok_managed: false,
            dropped_total: 6,
            destinations: Vec::new(),
            ..hostile_state()
        };
        let report = report_of(&state);
        assert!(
            report.contains("dropped total:  6"),
            "a removed destination's drops must still be visible to support:
{report}"
        );
        // ...and adding it may not have opened a route for anything sensitive.
        for secret in [STREAM_KEY, PUBLISH_TOKEN, OVERLAY_TOKEN] {
            assert!(
                !report.contains(secret),
                "the report leaked a secret:
{report}"
            );
        }
    }
}

// unit: Mora's backend runs only inside its Tauri window; these drive its commands with faked storage, clock and network.
#[cfg(test)]
mod rtmps_tests {
    use super::*;

    #[test]
    fn only_plain_twitch_and_kick_switch_to_rtmps_on_443() {
        assert_eq!(
            rtmps_url("rtmp://usw20.contribute.live-video.net/app/live_SECRET").as_deref(),
            Some("rtmps://usw20.contribute.live-video.net:443/app/live_SECRET")
        );
        assert_eq!(
            rtmps_url("rtmp://fa723fc1b171.global-contribute.live-video.net:1935/app/sk_SECRET")
                .as_deref(),
            Some("rtmps://fa723fc1b171.global-contribute.live-video.net:443/app/sk_SECRET")
        );
        assert!(rtmps_url("rtmps://ingest.global-contribute.live-video.net:443/app/k").is_none());
        assert!(rtmps_url("rtmp://my-server.example/live/k").is_none());
        assert!(rtmps_url("rtmps://a.rtmps.youtube.com:443/live2/k").is_none());
    }

    #[test]
    fn dtos_carry_service_and_encryption_but_never_the_key() {
        let saved = vec![
            Destination {
                tiktok: None,
                orientation: "landscape".into(),
                id: "a".into(),
                name: "Kick".into(),
                url: "rtmps://fa723fc1b171.global-contribute.live-video.net:443/app/sk_SENTINEL"
                    .into(),
                enabled: true,
            },
            Destination {
                tiktok: None,
                orientation: "landscape".into(),
                id: "b".into(),
                name: "Twitch".into(),
                url: "rtmp://usw20.contribute.live-video.net/app/live_SENTINEL".into(),
                enabled: true,
            },
        ];
        let dtos = destination_dtos(&saved, &[]);
        assert_eq!((dtos[0].service, dtos[0].encrypted), ("kick", true));
        assert_eq!((dtos[1].service, dtos[1].encrypted), ("twitch", false));
        let json = serde_json::to_string(&dtos).unwrap();
        assert!(!json.contains("SENTINEL"));
    }
}
// unit: Mora's backend runs only inside its Tauri window; these drive its commands with faked storage, clock and network.
#[cfg(test)]
mod build_client_id;
