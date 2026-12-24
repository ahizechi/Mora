//! Global keyboard shortcuts via a low-level keyboard hook (`WH_KEYBOARD_LL`).
//!
//! Unlike `RegisterHotKey`, an LL hook sees keystrokes system-wide before the foreground
//! window, so a shortcut can use **any** key or combo (up to 3 keys) and keeps firing while
//! a fullscreen game is focused. (Kernel-level anti-cheat can still block hooks - that's the
//! one case we can't beat from user space.) An unelevated Mora also cannot promise
//! shortcut delivery to an elevated foreground application.
//!
//! The hook runs on its own thread with a message pump. Bindings live in a global
//! [`HOOK`] state and can be updated at runtime by [`set`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage, HHOOK,
    KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

struct HookState {
    app: tauri::AppHandle,
    keys: Keys,
}

#[derive(Default)]
struct Keys {
    /// action (one of `SHORTCUT_ACTIONS`) → set of normalized VK codes that trigger it.
    combos: HashMap<String, BTreeSet<u32>>,
    /// Currently-held (normalized) keys.
    pressed: BTreeSet<u32>,
    /// The combo that is currently latched as fired (so auto-repeat doesn't re-fire).
    active: Option<BTreeSet<u32>>,
    /// The panel is recording a shortcut, so the keys pressed are an answer, not an order.
    recording: bool,
}

impl Keys {
    /// A key went down: the action to run, if this completes a shortcut that is not running yet.
    fn press(&mut self, vk: u32, is_down: impl Fn(u32) -> bool) -> Option<String> {
        if reconcile(&mut self.pressed, vk, is_down) {
            self.active = None;
        }
        self.pressed.insert(vk);
        if self.recording {
            // Held until it is let go, so the shortcut just recorded does not run at once.
            self.active = Some(self.pressed.clone());
            return None;
        }
        let (action, keys) = matching(&self.combos, &self.pressed, vk)?;
        if self.active.as_ref() == Some(keys) {
            return None;
        }
        let action = action.clone();
        self.active = Some(keys.clone());
        Some(action)
    }
    fn release(&mut self, vk: u32) {
        self.pressed.remove(&vk);
        if self.active.as_ref().is_some_and(|keys| keys.contains(&vk)) {
            self.active = None;
        }
    }
}

static HOOK: OnceLock<Mutex<HookState>> = OnceLock::new();

fn reconcile(pressed: &mut BTreeSet<u32>, current: u32, is_down: impl Fn(u32) -> bool) -> bool {
    let before = pressed.len();
    // A new press of the same key after a missed release must unlatch too. On
    // auto-repeat the async state is already down; on a fresh down it is not yet.
    let fresh_press = pressed.contains(&current) && !is_down(current);
    // The current down event precedes the OS async-state update, so always keep it.
    pressed.retain(|key| *key == current || is_down(*key));
    fresh_press || before != pressed.len()
}

unsafe fn physically_down(key: u32) -> bool {
    let down = |vk| GetAsyncKeyState(vk as i32) < 0;
    match key {
        0x10 => down(0xA0) || down(0xA1),
        0x11 => down(0xA2) || down(0xA3),
        0x12 => down(0xA4) || down(0xA5),
        0x5B => down(0x5B) || down(0x5C),
        other => down(other),
    }
}

/// Collapse left/right modifier variants to a single canonical VK.
fn normalize(vk: u32) -> u32 {
    match vk {
        0xA0 | 0xA1 => 0x10, // L/R Shift  → Shift
        0xA2 | 0xA3 => 0x11, // L/R Ctrl   → Ctrl
        0xA4 | 0xA5 => 0x12, // L/R Alt    → Alt
        0x5C => 0x5B,        // RWin       → LWin
        other => other,
    }
}

const MODIFIERS: [u32; 4] = [0x10, 0x11, 0x12, 0x5B];

/// The shortcut the key just pressed completes. Other keys may be held, because a game holds W
/// while the streamer reaches for F8; the modifiers must be exactly the shortcut's own, so
/// Ctrl+F8 is not F8. The longest match wins.
fn matching<'a>(
    combos: &'a HashMap<String, BTreeSet<u32>>,
    pressed: &BTreeSet<u32>,
    vk: u32,
) -> Option<(&'a String, &'a BTreeSet<u32>)> {
    combos
        .iter()
        .filter(|(_, keys)| {
            keys.contains(&vk)
                && keys.is_subset(pressed)
                && MODIFIERS
                    .iter()
                    .all(|key| keys.contains(key) == pressed.contains(key))
        })
        .max_by_key(|(_, keys)| keys.len())
}

unsafe extern "system" fn hook_proc(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    if code == 0 {
        // HC_ACTION: a real key event.
        let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
        let vk = normalize(kb.vkCode);
        let msg = wparam as u32;
        if let Some(m) = HOOK.get() {
            let mut fire: Option<String> = None;
            // Recover from a poisoned lock rather than panicking - a panic on the hook
            // thread would silently kill ALL shortcuts for the session.
            let app = {
                let mut st = m.lock().unwrap_or_else(|e| e.into_inner());
                match msg {
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        fire = st.keys.press(vk, |key| physically_down(key));
                    }
                    WM_KEYUP | WM_SYSKEYUP => st.keys.release(vk),
                    _ => {}
                }
                st.app.clone()
            };
            if let Some(action) = fire {
                crate::apply_hotkey(app, action);
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

/// Install the hook on a dedicated pumped thread, seeded with the saved bindings.
/// No-op if already started.
pub fn start(app: tauri::AppHandle, saved: Vec<(String, Vec<u32>)>) {
    let mut combos = HashMap::new();
    for (action, keys) in saved {
        if let Err(error) = bind(&mut combos, &action, keys) {
            tracing::warn!(%action, %error, "shortcut was not restored");
        }
    }
    if HOOK
        .set(Mutex::new(HookState {
            app,
            keys: Keys {
                combos,
                ..Keys::default()
            },
        }))
        .is_err()
    {
        return;
    }
    std::thread::Builder::new()
        .name("mora-hotkeys".into())
        .spawn(|| unsafe {
            let hmod = GetModuleHandleW(std::ptr::null());
            let hook: HHOOK = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), hmod, 0);
            if hook.is_null() {
                tracing::warn!("could not install keyboard hook; shortcuts disabled");
                return;
            }
            tracing::info!("keyboard hook installed (global shortcuts active)");
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
}

/// Rebind an action to a new set of VK codes; effective immediately.
pub fn set(action: &str, keys: Vec<u32>) -> Result<(), String> {
    if let Some(m) = HOOK.get() {
        let mut st = m.lock().unwrap_or_else(|e| e.into_inner());
        bind(&mut st.keys.combos, action, keys)
    } else {
        Err("shortcuts are not available yet".into())
    }
}

/// While the panel records a shortcut, the ones already set do nothing.
pub fn record(recording: bool) {
    if let Some(m) = HOOK.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).keys.recording = recording;
    }
}

fn bind(
    combos: &mut HashMap<String, BTreeSet<u32>>,
    action: &str,
    keys: Vec<u32>,
) -> Result<(), String> {
    let keys: BTreeSet<_> = keys.into_iter().map(normalize).collect();
    if !keys.is_empty() {
        if let Some((owner, _)) = combos
            .iter()
            .find(|(other, value)| other != &action && **value == keys)
        {
            let owner = match owner.as_str() {
                "add" => "That shortcut is already assigned to “Apply 30 s”.",
                "p60" => "That shortcut is already assigned to “Apply 60 s”.",
                "p120" => "That shortcut is already assigned to “Apply 2 min”.",
                "remove" => "That shortcut is already assigned to “Back to live”.",
                "ahead10" => "That shortcut is already assigned to “Skip 10 s”.",
                "ahead30" => "That shortcut is already assigned to “Skip 30 s”.",
                _ => "That shortcut is already assigned to another action.",
            };
            return Err(owner.into());
        }
    }
    combos.insert(action.to_string(), keys);
    Ok(())
}

/// The key codes of a saved or newly recorded shortcut; empty clears it.
pub fn parse(accel: &str) -> Result<Vec<u32>, String> {
    if accel.is_empty() {
        return Ok(Vec::new());
    }
    let keys = accel_to_vkset(accel).ok_or("that key isn't supported")?;
    if keys.len() > 3 {
        return Err("use up to 3 keys".into());
    }
    Ok(keys)
}

/// Drops saved shortcuts that could never fire - keys Mora does not support, or the keys of an
/// earlier action - so the panel shows them as unset.
pub fn retain_usable(shortcuts: &mut BTreeMap<String, String>) {
    let mut combos = HashMap::new();
    shortcuts.retain(|action, accel| {
        let result = parse(accel).and_then(|keys| bind(&mut combos, action, keys));
        if let Err(error) = &result {
            tracing::warn!(%action, %error, "saved shortcut dropped");
        }
        result.is_ok()
    });
}

/// Parse a UI accelerator (`"Ctrl+Alt+KeyD"`, `"Shift+F5"`, `"F8"`) into normalized VK
/// codes. Returns `None` if any token is unrecognized.
pub fn accel_to_vkset(accel: &str) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for token in accel.split('+') {
        let vk = match modifier(token) {
            Some(vk) => vk,
            None => code_to_vk(token)?,
        };
        if !out.contains(&vk) {
            out.push(vk);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// The virtual-key code of a modifier name in an accelerator.
pub fn modifier(token: &str) -> Option<u32> {
    match token {
        "Ctrl" | "Control" => Some(0x11),
        "Alt" => Some(0x12),
        "Shift" => Some(0x10),
        "Super" | "Meta" | "Win" => Some(0x5B),
        _ => None,
    }
}

/// Map a DOM `KeyboardEvent.code` to a Windows virtual-key code.
fn code_to_vk(code: &str) -> Option<u32> {
    if let Some(c) = code.strip_prefix("Key") {
        let b = c.as_bytes();
        if b.len() == 1 && b[0].is_ascii_uppercase() {
            return Some(b[0] as u32); // 'A' = 0x41
        }
    }
    if let Some(d) = code.strip_prefix("Digit") {
        if let Ok(n) = d.parse::<u32>() {
            if n <= 9 {
                return Some(0x30 + n);
            }
        }
    }
    if let Some(d) = code.strip_prefix("Numpad") {
        if let Ok(n) = d.parse::<u32>() {
            if n <= 9 {
                return Some(0x60 + n);
            }
        }
    }
    if let Some(f) = code.strip_prefix('F') {
        if let Ok(n) = f.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + n - 1);
            }
        }
    }
    Some(match code {
        "Space" => 0x20,
        "Enter" | "NumpadEnter" => 0x0D,
        "Tab" => 0x09,
        "Backspace" => 0x08,
        "ArrowUp" => 0x26,
        "ArrowDown" => 0x28,
        "ArrowLeft" => 0x25,
        "ArrowRight" => 0x27,
        "Home" => 0x24,
        "End" => 0x23,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "Insert" => 0x2D,
        "Delete" => 0x2E,
        "Minus" => 0xBD,
        "Equal" => 0xBB,
        "BracketLeft" => 0xDB,
        "BracketRight" => 0xDD,
        "Backslash" => 0xDC,
        "Semicolon" => 0xBA,
        "Quote" => 0xDE,
        "Backquote" => 0xC0,
        "Comma" => 0xBC,
        "Period" => 0xBE,
        "Slash" => 0xBF,
        "NumpadAdd" => 0x6B,
        "NumpadSubtract" => 0x6D,
        "NumpadMultiply" => 0x6A,
        "NumpadDivide" => 0x6F,
        "NumpadDecimal" => 0x6E,
        _ => return None,
    })
}

// unit: keyboard hook events constructed by the test; real ones need a focused desktop.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_releases_are_pruned_without_dropping_the_current_hook_event() {
        let mut pressed = BTreeSet::from([0x11, 0x12, 0x44]);
        // Alt was released without a key-up. D's current hook callback precedes
        // the OS async-state update, so its new down event must remain present.
        assert!(reconcile(&mut pressed, 0x44, |key| key == 0x11));
        assert_eq!(pressed, BTreeSet::from([0x11, 0x44]));
        assert!(!reconcile(&mut pressed, 0x44, |key| key == 0x11 || key == 0x44));
        // Pressing D again after its missed release must unlatch even though
        // the normalized key set happens to be identical to the last combo.
        assert!(reconcile(&mut pressed, 0x44, |key| key == 0x11));
        assert!(reconcile(&mut pressed, 0x77, |_| false));
        assert!(pressed.is_empty());
    }

    #[test]
    fn conflicting_bindings_preserve_old_action_and_can_be_cleared() {
        let mut combos = HashMap::new();
        bind(&mut combos, "add", accel_to_vkset("Ctrl+Alt+F8").unwrap()).unwrap();
        bind(&mut combos, "remove", accel_to_vkset("F9").unwrap()).unwrap();
        let before = combos.clone();
        assert!(bind(
            &mut combos,
            "remove",
            accel_to_vkset("Alt+Control+F8").unwrap()
        )
        .is_err());
        assert_eq!(combos, before);
        assert_eq!(
            bind(
                &mut combos,
                "ahead10",
                accel_to_vkset("Ctrl+Alt+F8").unwrap()
            )
            .unwrap_err(),
            "That shortcut is already assigned to “Apply 30 s”."
        );
        bind(
            &mut combos,
            "ahead10",
            accel_to_vkset("Ctrl+Alt+Digit1").unwrap(),
        )
        .unwrap();
        assert_eq!(
            bind(
                &mut combos,
                "p60",
                accel_to_vkset("Ctrl+Alt+Digit1").unwrap()
            )
            .unwrap_err(),
            "That shortcut is already assigned to “Skip 10 s”."
        );
        assert!(bind(&mut combos, "remove", vec![0xA2, 0xA5, 0x77]).is_err());
        bind(&mut combos, "add", vec![]).unwrap();
        bind(
            &mut combos,
            "remove",
            accel_to_vkset("Ctrl+Alt+F8").unwrap(),
        )
        .unwrap();
        bind(&mut combos, "remove", vec![]).unwrap();
        bind(&mut combos, "ahead10", vec![]).unwrap();
        assert!(combos.values().all(BTreeSet::is_empty));
    }

    #[test]
    fn a_shortcut_pressed_while_recording_does_nothing_until_it_is_pressed_again() {
        let down = |_| true;
        let mut keys = Keys::default();
        bind(&mut keys.combos, "add", vec![0x77]).unwrap();
        keys.recording = true;
        assert_eq!(keys.press(0x77, |_| false), None);
        assert_eq!(keys.press(0x77, down), None);
        // Recorded for another action while the key is still held.
        bind(&mut keys.combos, "add", vec![]).unwrap();
        bind(&mut keys.combos, "remove", vec![0x77]).unwrap();
        keys.recording = false;
        assert_eq!(keys.press(0x77, down), None, "a held key repeats");
        keys.release(0x77);
        assert_eq!(keys.press(0x77, |_| false).as_deref(), Some("remove"));
    }

    #[test]
    fn a_shortcut_fires_with_other_keys_held_but_only_with_its_own_modifiers() {
        let mut combos = HashMap::new();
        for (action, accel) in [("add", "F8"), ("p60", "Ctrl+F8"), ("p120", "Ctrl+KeyJ+F8")] {
            bind(&mut combos, action, parse(accel).unwrap()).unwrap();
        }
        let fires = |pressed: &[u32], vk| {
            matching(&combos, &pressed.iter().copied().collect(), vk).map(|(a, _)| a.as_str())
        };
        assert_eq!(fires(&[0x77], 0x77), Some("add"));
        assert_eq!(fires(&[0x57, 0x77], 0x77), Some("add"), "W is held");
        assert_eq!(fires(&[0x11, 0x57, 0x77], 0x77), Some("p60"));
        assert_eq!(fires(&[0x11, 0x4A, 0x77], 0x77), Some("p120"), "longest");
        assert_eq!(fires(&[0x10, 0x77], 0x77), None, "Shift is not part of it");
        assert_eq!(fires(&[0x57, 0x77], 0x57), None, "W completes nothing");
    }

    #[test]
    fn saved_shortcuts_that_could_never_fire_are_dropped() {
        let mut saved = BTreeMap::from(
            [
                ("add", "F8"),
                ("ahead10", ""),
                ("p60", "Ctrl+Nope"),
                ("remove", "F8"),
            ]
            .map(|(action, accel)| (action.to_owned(), accel.to_owned())),
        );
        retain_usable(&mut saved);
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["add", "ahead10"]);
    }

    #[test]
    fn accel_parses_to_vk_codes() {
        assert_eq!(
            accel_to_vkset("Ctrl+Alt+KeyD"),
            Some(vec![0x11, 0x12, 0x44])
        );
        assert_eq!(accel_to_vkset("Shift+F5"), Some(vec![0x10, 0x74]));
        assert_eq!(accel_to_vkset("F8"), Some(vec![0x77]));
        assert_eq!(accel_to_vkset("KeyA"), Some(vec![0x41]));
        assert_eq!(accel_to_vkset("Digit1"), Some(vec![0x31]));
        assert_eq!(accel_to_vkset("Super+Numpad0"), Some(vec![0x5B, 0x60]));
        // Unknown keys and empty input are rejected (caller treats "" as "clear").
        assert_eq!(accel_to_vkset("Ctrl+Nope"), None);
        assert_eq!(accel_to_vkset(""), None);
    }

    #[test]
    fn left_right_modifiers_normalize() {
        assert_eq!(normalize(0xA2), 0x11); // LControl → Control
        assert_eq!(normalize(0xA3), 0x11); // RControl → Control
        assert_eq!(normalize(0xA5), 0x12); // RMenu    → Alt
        assert_eq!(normalize(0x44), 0x44); // a normal key is unchanged
    }
}
