//! Which copy of Mora this build is. The default build is Mora. `--features preview` (with
//! `tauri.preview.conf.json`) builds "Mora Preview", a copy that installs and runs beside it:
//! its own name, saved data, Credential Manager entries, loopback ports, OBS dock and Start
//! with Windows entry, so nothing it does reaches the installed Mora.

use streamshift_core::config::Config;

#[cfg(not(feature = "preview"))]
mod names {
    pub const APP_NAME: &str = "Mora";
    pub const MUTEX_NAME: &str = r"Local\com.mora.app.single-instance.v1";
    pub const DOCK_TITLE: &str = "Mora chat";
    pub const DOCK_UUID: &str = "b46326ce956f4e909ef2ea01ce13a7bb";
    pub const VIEWERS_DOCK_TITLE: &str = "Mora viewers";
    pub const VIEWERS_DOCK_UUID: &str = "c73a64b35fa13a4702a18083c11ce079";
    pub const PORT_OFFSET: u16 = 0;
}

#[cfg(feature = "preview")]
mod names {
    pub const APP_NAME: &str = "Mora Preview";
    pub const MUTEX_NAME: &str = r"Local\com.mora.preview.single-instance.v1";
    pub const DOCK_TITLE: &str = "Mora Preview chat";
    pub const DOCK_UUID: &str = "5c0f1d3a9e8b4f6d8a2e7b1c4d9f0e62";
    pub const VIEWERS_DOCK_TITLE: &str = "Mora Preview viewers";
    pub const VIEWERS_DOCK_UUID: &str = "b13725f68bab87906e4f52812b737f67";
    pub const PORT_OFFSET: u16 = 10;
}

/// The product name: window title, Credential Manager service, log folder, tray tooltip and
/// the Start with Windows value (the installer hook removes the same value by product name).
pub const APP_NAME: &str = names::APP_NAME;
pub const MUTEX_NAME: &str = names::MUTEX_NAME;
pub const DOCK_TITLE: &str = names::DOCK_TITLE;
/// In OBS's own spelling: `AddExtraBrowserDock` strips `{`, `}` and `-` and saves that form on
/// exit, so a dashed id would stop matching after OBS's first clean exit.
pub const DOCK_UUID: &str = names::DOCK_UUID;
/// The viewer-count dock, a second Custom Browser Dock beside the chat dock.
pub const VIEWERS_DOCK_TITLE: &str = names::VIEWERS_DOCK_TITLE;
pub const VIEWERS_DOCK_UUID: &str = names::VIEWERS_DOCK_UUID;

/// Loopback ports for this copy: the preview shifts every port by ten so both copies can be
/// open, and even running, at once.
pub fn config() -> Config {
    let mut config = Config::default();
    config.relay_port += names::PORT_OFFSET;
    config.overlay_port += names::PORT_OFFSET;
    config.chat_port += names::PORT_OFFSET;
    config
}
