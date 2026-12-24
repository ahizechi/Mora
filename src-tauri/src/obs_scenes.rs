//! Authenticated loopback OBS WebSocket connection for vertical setup.
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Read, path::PathBuf, time::Duration};
use streamshift_core::config::ALLOWED_MAX_DELAYS;
use tokio::net::TcpStream;
use tokio_tungstenite::{
    tungstenite::{protocol::WebSocketConfig, Message},
    MaybeTlsStream, WebSocketStream,
};

const ACCOUNT: &str = "obs-websocket-password-v1";
const MAX_MESSAGE: usize = 64 * 1024;
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub port: u16,
    // Kept at its existing on-disk location for upgraded installations.
    pub max_delay: i64,
}
/// A saved longest delay that is not a listed choice (an older version's, or a hand edit)
/// loads as the longest listed choice that does not exceed it.
fn listed_max_delay(saved: i64) -> i64 {
    ALLOWED_MAX_DELAYS
        .iter()
        .copied()
        .filter(|choice| *choice <= saved)
        .max()
        .unwrap_or(ALLOWED_MAX_DELAYS[0])
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 4455,
            max_delay: 120,
        }
    }
}
impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if self.port == 0 {
            return Err("Enter the port from OBS, usually 4455.".into());
        }
        if !ALLOWED_MAX_DELAYS.contains(&self.max_delay) {
            return Err("Choose a listed Longest delay.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub struct View {
    pub settings_error: Option<String>,
    pub state: &'static str,
    pub version: String,
    pub settings: Settings,
}
pub struct Control {
    pub view: View,
    path: Option<PathBuf>,
}
impl Control {
    pub fn new() -> Self {
        Self {
            view: View {
                settings_error: None,
                state: "off",
                version: String::new(),
                settings: Settings::default(),
            },
            path: None,
        }
    }
    pub fn load(&mut self, path: PathBuf) {
        let loaded = (|| -> Result<Settings, ()> {
            let file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Settings::default())
                }
                Err(_) => return Err(()),
            };
            let mut bytes = Vec::new();
            file.take(16 * 1024)
                .read_to_end(&mut bytes)
                .map_err(|_| ())?;
            if bytes.len() >= 16 * 1024 {
                return Err(());
            }
            let mut settings: Settings = serde_json::from_slice(&bytes).map_err(|_| ())?;
            settings.max_delay = listed_max_delay(settings.max_delay);
            settings.validate().map_err(|_| ())?;
            Ok(settings)
        })();
        self.view.settings_error = loaded.as_ref().err().map(|_| "OBS connection settings could not be loaded. Writes are blocked. Restore or move obs-scenes.json in Mora's app data folder, then restart Mora.".into());
        self.view.settings = loaded.unwrap_or_default();
        self.path = Some(path);
    }
    pub fn save(&mut self, settings: Settings) -> Result<(), String> {
        self.validate_save(&settings)?;
        if settings == self.view.settings {
            return Ok(());
        }
        if let Some(path) = &self.path {
            std::fs::create_dir_all(path.parent().ok_or("Invalid app data location.")?)
                .map_err(|_| "Could not create OBS connection settings folder.")?;
            let tmp = path.with_extension("json.tmp");
            std::fs::write(
                &tmp,
                serde_json::to_vec(&settings)
                    .map_err(|_| "Could not encode OBS connection settings.")?,
            )
            .map_err(|_| "Could not save OBS connection settings.")?;
            std::fs::rename(tmp, path).map_err(|_| "Could not replace OBS connection settings.")?;
        }
        self.view.settings = settings;
        Ok(())
    }
    fn validate_save(&self, settings: &Settings) -> Result<(), String> {
        if let Some(error) = &self.view.settings_error {
            return Err(error.clone());
        }
        settings.validate()
    }
    pub fn connect(&mut self, port: u16, new_password: Option<&str>) -> Result<(), String> {
        self.connect_with(port, new_password, password, set_password)
    }
    fn connect_with(
        &mut self,
        port: u16,
        new_password: Option<&str>,
        read_password: impl FnOnce() -> Result<Option<String>, String>,
        mut write_password: impl FnMut(Option<&str>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut settings = self.view.settings.clone();
        settings.enabled = true;
        settings.port = port;
        self.validate_save(&settings)?;
        let previous = if new_password.is_some() {
            read_password()?
        } else {
            None
        };
        write_password(new_password)?;
        if let Err(error) = self.save(settings) {
            if new_password.is_some()
                && write_password(Some(previous.as_deref().unwrap_or(""))).is_err()
            {
                tracing::warn!("OBS settings were not saved: {error}");
                return Err("Could not save the OBS settings or restore the previous OBS password. Re-enter it before reconnecting.".into());
            }
            return Err(error);
        }
        self.view.state = "waiting";
        Ok(())
    }
}

pub fn password() -> Result<Option<String>, String> {
    let entry = keyring::Entry::new(crate::flavour::APP_NAME, ACCOUNT)
        .map_err(|_| "Could not open Windows Credential Manager.")?;
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("Could not read the OBS password from Windows Credential Manager.".into()),
    }
}
pub fn set_password(value: Option<&str>) -> Result<(), String> {
    let Some(value) = value else { return Ok(()) };
    if value.len() > 256 || value.chars().any(char::is_control) {
        return Err("Enter an OBS password up to 256 characters.".into());
    }
    let entry = keyring::Entry::new(crate::flavour::APP_NAME, ACCOUNT)
        .map_err(|_| "Could not open Windows Credential Manager.")?;
    if value.is_empty() {
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err("Could not remove the OBS password.".into()),
        }
    } else {
        entry
            .set_password(value)
            .map_err(|_| "Could not save the OBS password.".into())
    }
}
pub fn identify(hello: &Value, password: Option<&str>) -> Result<Value, Failure> {
    if hello["op"] != 0 || hello["d"]["rpcVersion"].as_u64().unwrap_or(0) < 1 {
        return Err(Failure::Protocol);
    }
    let mut data = json!({"rpcVersion":1,"eventSubscriptions":0});
    if hello["d"].get("authentication").is_some() {
        let Some(password) = password.filter(|p| !p.is_empty()) else {
            return Err(Failure::Auth);
        };
        let salt = hello["d"]["authentication"]["salt"]
            .as_str()
            .ok_or(Failure::Protocol)?;
        let challenge = hello["d"]["authentication"]["challenge"]
            .as_str()
            .ok_or(Failure::Protocol)?;
        let secret = base64::engine::general_purpose::STANDARD
            .encode(Sha256::digest(format!("{password}{salt}")));
        data["authentication"] = json!(base64::engine::general_purpose::STANDARD
            .encode(Sha256::digest(format!("{secret}{challenge}"))));
    }
    Ok(json!({"op":1,"d":data}))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    Auth,
    Protocol,
}
#[derive(Debug, PartialEq, Eq)]
pub enum VendorFailure {
    Connection(Failure),
    Missing,
    Protocol,
}
pub struct Session {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub version: String,
}
async fn receive(
    socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    wait: Duration,
) -> Result<Value, Failure> {
    loop {
        let frame = tokio::time::timeout(wait, socket.next())
            .await
            .map_err(|_| Failure::Unavailable)?;
        match frame {
            Some(Ok(Message::Text(text))) if text.len() <= MAX_MESSAGE => {
                return serde_json::from_str(&text).map_err(|_| Failure::Protocol)
            }
            Some(Ok(Message::Ping(_))) => {
                socket.flush().await.map_err(|_| Failure::Unavailable)?;
            }
            Some(Ok(Message::Pong(_))) => {}
            Some(Err(
                tokio_tungstenite::tungstenite::Error::Capacity(_)
                | tokio_tungstenite::tungstenite::Error::Protocol(_),
            )) => return Err(Failure::Protocol),
            Some(Ok(Message::Text(_) | Message::Binary(_))) => return Err(Failure::Protocol),
            Some(Ok(Message::Close(close)))
                if close
                    .as_ref()
                    .is_some_and(|close| u16::from(close.code) == 4009) =>
            {
                return Err(Failure::Auth)
            }
            _ => return Err(Failure::Unavailable),
        }
    }
}
async fn send(
    socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    value: Value,
) -> Result<(), Failure> {
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(value.to_string().into())),
    )
    .await
    .map_err(|_| Failure::Unavailable)?
    .map_err(|_| Failure::Unavailable)
}
impl Session {
    /// Older WebSocket versions may omit the OBS version from Hello.
    pub async fn detect_version(&mut self) -> Result<String, Failure> {
        tokio::time::timeout(Duration::from_secs(3), async {
            send(
                &mut self.socket,
                json!({"op":6,"d":{"requestType":"GetVersion","requestId":"mora-obs-version"}}),
            )
            .await?;
            loop {
                let reply = receive(&mut self.socket, Duration::from_secs(3)).await?;
                if reply["op"] != 7 || reply["d"]["requestId"] != "mora-obs-version" {
                    continue;
                }
                if reply["d"]["requestStatus"]["result"] != true {
                    return Err(Failure::Protocol);
                }
                let version = reply["d"]["responseData"]["obsVersion"]
                    .as_str()
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 32
                            && s.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b".-+_".contains(&c))
                    })
                    .ok_or(Failure::Protocol)?
                    .to_owned();
                self.version = version.clone();
                return Ok(version);
            }
        })
        .await
        .map_err(|_| Failure::Unavailable)?
    }

    /// Uses a separate authenticated session for the bounded vendor request.
    pub async fn aitum_request(
        &mut self,
        operation: &str,
        data: Value,
    ) -> Result<Value, VendorFailure> {
        if !["version", "update_stream_server", "update_stream_key"].contains(&operation) {
            return Err(VendorFailure::Protocol);
        }
        let request_id = format!("mora-aitum-{operation}");
        tokio::time::timeout(Duration::from_secs(3), async {
            send(&mut self.socket, json!({"op":6,"d":{"requestType":"CallVendorRequest","requestId":request_id,"requestData":{"vendorName":"aitum-vertical-canvas","requestType":operation,"requestData":data}}})).await.map_err(VendorFailure::Connection)?;
            loop {
                let value = receive(&mut self.socket, Duration::from_secs(3)).await.map_err(VendorFailure::Connection)?;
                if value["op"] != 7 || value["d"]["requestId"] != request_id { continue; }
                let response = &value["d"];
                if response["requestType"] != "CallVendorRequest" { return Err(VendorFailure::Protocol); }
                match (response["requestStatus"]["result"].as_bool(), response["requestStatus"]["code"].as_u64()) {
                    (Some(false), Some(600)) => return Err(VendorFailure::Missing),
                    (Some(true), Some(100)) => {},
                    _ => return Err(VendorFailure::Protocol),
                }
                let body = &response["responseData"];
                if body["vendorName"] != "aitum-vertical-canvas" || body["requestType"] != operation || !body["responseData"].is_object() { return Err(VendorFailure::Protocol); }
                return Ok(body["responseData"].clone());
            }
        }).await.map_err(|_| VendorFailure::Connection(Failure::Unavailable))?
    }

    pub async fn connect(port: u16, password: Option<&str>) -> Result<Self, Failure> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (mut socket, _) = tokio::time::timeout(
            Duration::from_secs(3),
            tokio_tungstenite::connect_async_with_config(
                format!("ws://127.0.0.1:{port}"),
                Some(config),
                false,
            ),
        )
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(|_| Failure::Unavailable)?;
        let hello = receive(&mut socket, Duration::from_secs(15)).await?;
        let version = hello["d"]["obsStudioVersion"]
            .as_str()
            .unwrap_or("OBS")
            .chars()
            .take(32)
            .collect();
        send(&mut socket, identify(&hello, password)?).await?;
        if receive(&mut socket, Duration::from_secs(15)).await?["op"] != 2 {
            return Err(Failure::Protocol);
        }
        Ok(Self { socket, version })
    }

    #[cfg(test)]
    pub async fn has_fixture_scene(&mut self) -> Result<bool, Failure> {
        send(
            &mut self.socket,
            json!({"op":6,"d":{"requestType":"GetSceneList","requestId":"mora-fixture-scene"}}),
        )
        .await?;
        let reply = receive(&mut self.socket, Duration::from_secs(3)).await?;
        Ok(reply["op"] == 7
            && reply["d"]["requestId"] == "mora-fixture-scene"
            && reply["d"]["requestStatus"]["result"] == true
            && reply["d"]["responseData"]["scenes"]
                .as_array()
                .is_some_and(|scenes| {
                    scenes
                        .iter()
                        .any(|scene| scene["sceneName"] == "Mora Fixture")
                }))
    }

    pub async fn wait_for_disconnect(&mut self) {
        while let Some(Ok(frame)) = self.socket.next().await {
            match frame {
                Message::Close(_) => break,
                Message::Ping(_) if self.socket.flush().await.is_err() => break,
                _ => {}
            }
        }
    }
}

// unit: OBS websocket and scene files faked; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mora-scenes-{}",
                streamshift_relay::gen_publish_token()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn file(&self) -> PathBuf {
            self.0.join("obs-scenes.json")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn rejected_connection_keeps_the_old_password_and_settings() {
        use std::cell::RefCell;
        for failed_load in [true, false] {
            let fixture = Fixture::new();
            let mut control = Control::new();
            if failed_load {
                std::fs::write(fixture.file(), b"{broken").unwrap();
                control.load(fixture.file());
            } else {
                control.load(fixture.file());
                // A late publication failure after a valid load, not a validation refusal.
                std::fs::create_dir(fixture.file()).unwrap();
            }
            let old_settings = control.view.settings.clone();
            let credential = RefCell::new(Some("previous-password".to_owned()));
            let writes = RefCell::new(0);
            let result = control.connect_with(
                4456,
                Some("replacement"),
                || Ok(credential.borrow().clone()),
                |value| {
                    *writes.borrow_mut() += 1;
                    *credential.borrow_mut() = value.filter(|v| !v.is_empty()).map(str::to_owned);
                    Ok(())
                },
            );
            assert!(
                result.is_err(),
                "the invalid/unwritable settings must reject connection"
            );
            assert_eq!(
                credential.borrow().as_deref(),
                Some("previous-password"),
                "rejection must preserve the previous credential"
            );
            assert!(control.view.settings == old_settings);
            assert_eq!(control.view.state, "off");
            if failed_load {
                assert_eq!(
                    *writes.borrow(),
                    0,
                    "known write barriers must precede credential mutation"
                );
                assert_eq!(std::fs::read(fixture.file()).unwrap(), b"{broken");
            }
        }
    }
    #[test]
    fn connection_commits_settings_and_preserves_unchanged_passwords() {
        use std::cell::RefCell;
        let fixture = Fixture::new();
        let mut control = Control::new();
        control.load(fixture.file());
        let credential = RefCell::new(Some("previous-password".to_owned()));
        for value in [None, Some("replacement"), Some("")] {
            let before = credential.borrow().clone();
            control
                .connect_with(
                    4456,
                    value,
                    || Ok(credential.borrow().clone()),
                    |value| {
                        if let Some(value) = value {
                            *credential.borrow_mut() =
                                (!value.is_empty()).then(|| value.to_owned());
                        }
                        Ok(())
                    },
                )
                .unwrap();
            let saved: Settings =
                serde_json::from_slice(&std::fs::read(fixture.file()).unwrap()).unwrap();
            assert!(saved.enabled);
            assert_eq!(saved.port, 4456);
            assert!(saved == control.view.settings);
            assert_eq!(control.view.state, "waiting");
            assert_eq!(
                *credential.borrow(),
                value
                    .map(|v| (!v.is_empty()).then(|| v.to_owned()))
                    .unwrap_or(before)
            );
        }
        let before = std::fs::read(fixture.file()).unwrap();
        assert!(control
            .connect_with(
                4457,
                Some("not-saved"),
                || Ok(credential.borrow().clone()),
                |_| Err("fixture credential failure".into())
            )
            .is_err());
        assert_eq!(std::fs::read(fixture.file()).unwrap(), before);
        assert_eq!(control.view.settings.port, 4456);
    }
    #[test]
    fn failed_scene_load_blocks_startup_save_and_preserves_original() {
        for bytes in [
            b"{broken".to_vec(),
            vec![b' '; 16 * 1024],
            br#"{"port":0}"#.to_vec(),
        ] {
            let fixture = Fixture::new();
            std::fs::write(fixture.file(), &bytes).unwrap();
            let mut control = Control::new();
            control.load(fixture.file());
            let startup = control.view.settings.clone();
            assert!(
                control.save(startup).is_err(),
                "failed load must never grant overwrite permission"
            );
            assert_eq!(std::fs::read(fixture.file()).unwrap(), bytes);
        }
    }
    #[test]
    fn existing_scene_configuration_retains_obs_connection_details() {
        let fixture = Fixture::new();
        let legacy = br#"{"enabled":true,"port":4456,"rules":[{"scene":"Game","delay":30}],"other":"usual","max_delay":120}"#;
        std::fs::write(fixture.file(), legacy).unwrap();
        let mut control = Control::new();
        control.load(fixture.file());
        assert!(control.view.settings_error.is_none());
        assert!(control.view.settings.enabled);
        assert_eq!(control.view.settings.port, 4456);
        assert_eq!(std::fs::read(fixture.file()).unwrap(), legacy);
    }
    #[test]
    fn unchanged_scene_settings_are_not_rewritten() {
        let fixture = Fixture::new();
        // Whitespace distinguishes a preserved document from a serialize-and-replace.
        let original = b"{\n  \"max_delay\": 120\n}\n";
        std::fs::write(fixture.file(), original).unwrap();
        let mut control = Control::new();
        control.load(fixture.file());
        control.save(control.view.settings.clone()).unwrap();
        assert_eq!(std::fs::read(fixture.file()).unwrap(), original);
    }
    #[test]
    fn unreadable_scene_file_blocks_writes_until_a_valid_reload() {
        let fixture = Fixture::new();
        std::fs::create_dir(fixture.file()).unwrap();
        let mut control = Control::new();
        control.load(fixture.file());
        assert!(control.view.settings_error.is_some());
        let changed = Settings {
            enabled: true,
            port: 4456,
            ..Settings::default()
        };
        assert!(control.save(changed.clone()).is_err());
        assert!(fixture.file().is_dir());
        std::fs::remove_dir(fixture.file()).unwrap();
        for (saved, loaded) in [(240, 180), (150, 120), (30, 60)] {
            std::fs::write(fixture.file(), format!("{{\"max_delay\":{saved}}}")).unwrap();
            control.load(fixture.file());
            assert!(control.view.settings_error.is_none(), "{saved} must load");
            assert_eq!(control.view.settings.max_delay, loaded);
        }
        std::fs::write(fixture.file(), b"{\"max_delay\":120}").unwrap();
        control.load(fixture.file());
        assert!(control.view.settings_error.is_none());
        control.save(changed).unwrap();
        let saved: Settings =
            serde_json::from_slice(&std::fs::read(fixture.file()).unwrap()).unwrap();
        assert_eq!(saved.port, 4456);
        assert!(saved.enabled);
    }
    #[test]
    fn authentication_hash_without_event_subscriptions() {
        let hello = json!({"op":0,"d":{"rpcVersion":1,"authentication":{"salt":"salt","challenge":"challenge"}}});
        let expected = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(format!(
            "{}challenge",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest("passwordsalt"))
        )));
        assert_eq!(
            identify(&hello, Some("password")).unwrap()["d"]["authentication"],
            expected
        );
        assert_eq!(identify(&hello, None), Err(Failure::Auth));
        assert_eq!(
            identify(&hello, Some("password")).unwrap()["d"]["eventSubscriptions"],
            0
        );
    }
    #[tokio::test]
    async fn wrong_password_is_terminal() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
            socket.send(Message::Text(json!({"op":0,"d":{"rpcVersion":1,"authentication":{"salt":"salt","challenge":"challenge"}}}).to_string().into())).await.unwrap();
            let _ = socket.next().await;
            socket
                .close(Some(CloseFrame {
                    code: CloseCode::Library(4009),
                    reason: "wrong".into(),
                }))
                .await
                .unwrap();
        });
        assert_eq!(
            Session::connect(port, Some("wrong")).await.err(),
            Some(Failure::Auth)
        );
        server.await.unwrap();
    }
    /// The Auto tab's scene reader against a real OBS: a portable copy under
    /// `.tmp/stream-lab` whose obs-websocket config the lab wrote. Never an installed OBS.
    /// Aitum Vertical end to end: Mora's own setup requests point Aitum's first vertical stream
    /// at a fresh relay, the vertical canvas is streamed, and the relay forwards it to a vertical
    /// destination (an owned loopback ffmpeg receiver). Lab only: a portable OBS copy under
    /// `.tmp/stream-lab` with Aitum installed and one Aitum stream already added.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "Explicit opt-in: a portable OBS with Aitum under .tmp/stream-lab, never an installed OBS profile"]
    async fn lab_aitum_vertical_reaches_a_vertical_destination() {
        use streamshift_relay::egress::{Orientation, TargetSpec};
        use streamshift_relay::rtmp::{RelayConfig, RelayHandle};
        assert_eq!(std::env::var("MORA_AITUM_LAB").as_deref(), Ok("1"));
        let root = std::path::PathBuf::from(
            std::env::var_os("MORA_OBS_FIXTURE_DIR").expect("portable OBS root"),
        );
        assert!(
            root.to_string_lossy().contains("stream-lab"),
            "refuse an installed OBS"
        );
        let receiver = std::env::var("MORA_AITUM_RECEIVER").expect("loopback receiver URL");
        assert!(
            receiver.starts_with("rtmp://127.0.0.1:"),
            "only an owned loopback receiver"
        );
        let config: Value = serde_json::from_slice(
            &std::fs::read(root.join("config/obs-studio/plugin_config/obs-websocket/config.json"))
                .unwrap(),
        )
        .unwrap();
        let port = u16::try_from(config["server_port"].as_u64().unwrap()).unwrap();
        let password = config["server_password"].as_str().unwrap().to_owned();
        let vertical_token = streamshift_relay::gen_publish_token();
        let main_token = streamshift_relay::gen_publish_token();
        let relay = RelayHandle::start(RelayConfig {
            relay_port: 0,
            publish_token: main_token.clone(),
            vertical_publish_token: Some(vertical_token.clone()),
            targets: vec![TargetSpec {
                orientation: Orientation::Vertical,
                id: "lab-vertical".into(),
                name: "Lab vertical receiver".into(),
                url: receiver,
                enabled: true,
            }],
            core: streamshift_core::config::Config::default(),
        })
        .await
        .unwrap();
        let ingest = relay.ingest_addr().port();
        let detected = crate::aitum::exchange(port, Some(&password))
            .await
            .expect("Aitum detected");
        assert!(!detected.is_empty());
        // Set synthetic values on the owned lab profile, standing in for the manual
        // settings edit in OBS. Mora itself only detects and observes the input.
        let mut fixture = Session::connect(port, Some(&password)).await.unwrap();
        assert!(fixture.has_fixture_scene().await.unwrap());
        let server = format!("rtmp://127.0.0.1:{ingest}/live");
        for (command, parameters) in [
            (
                "update_stream_server",
                json!({"stream_server":server,"index":0}),
            ),
            (
                "update_stream_key",
                json!({"stream_key":vertical_token,"index":0}),
            ),
        ] {
            let reply = fixture.aitum_request(command, parameters).await.unwrap();
            assert_eq!(reply["success"], true);
        }
        drop(fixture);
        // The streamer starts the vertical stream in OBS (here through Aitum's own vendor request).
        let (mut obs, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}"))
            .await
            .unwrap();
        let hello = receive(&mut obs, Duration::from_secs(10))
            .await
            .ok()
            .unwrap();
        send(&mut obs, identify(&hello, Some(&password)).ok().unwrap())
            .await
            .ok()
            .unwrap();
        assert_eq!(
            receive(&mut obs, Duration::from_secs(10))
                .await
                .ok()
                .unwrap()["op"],
            2
        );
        let vendor = |operation: &str| json!({"op":6,"d":{"requestType":"CallVendorRequest","requestId":format!("lab-{operation}"),"requestData":{"vendorName":"aitum-vertical-canvas","requestType":operation,"requestData":{}}}});
        send(&mut obs, vendor("start_streaming"))
            .await
            .ok()
            .unwrap();
        let vertical = |inputs: &[(Orientation, streamshift_relay::rtmp::Snapshot)]| {
            inputs
                .iter()
                .find(|(o, _)| *o == Orientation::Vertical)
                .map(|(_, s)| s.clone())
        };
        let started = std::time::Instant::now();
        let mut arrived = None;
        while started.elapsed() < Duration::from_secs(30) {
            let inputs = relay.input_snapshots().await;
            if vertical(&inputs).is_some_and(|s| s.obs_connected) {
                arrived = Some(started.elapsed());
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let arrived = arrived.expect("Aitum's vertical stream reached Mora's vertical input");
        // Let the relay forward a few keyframe intervals to the vertical destination.
        tokio::time::sleep(Duration::from_secs(20)).await;
        let inputs = relay.input_snapshots().await;
        let main = inputs
            .iter()
            .find(|(o, _)| *o == Orientation::Landscape)
            .map(|(_, s)| s.obs_connected);
        let v = vertical(&inputs).unwrap();
        let targets = relay.target_snapshots().await;
        println!(
            "AITUM_LAB version={detected} arrived_ms={} main_connected={main:?} vertical conn={} gop_ms={} in_bps={} error={:?} targets={:?}",
            arrived.as_millis(),
            v.conn,
            v.observed_gop_ms,
            v.input_bytes_per_sec,
            v.error,
            targets.iter().map(|t| (t.name.clone(), t.state, t.error.clone(), t.dropped, t.skipped)).collect::<Vec<_>>()
        );
        send(&mut obs, vendor("stop_streaming")).await.ok().unwrap();
        let stopping = std::time::Instant::now();
        while stopping.elapsed() < Duration::from_secs(15)
            && vertical(&relay.input_snapshots().await).is_some_and(|s| s.obs_connected)
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let after = vertical(&relay.input_snapshots().await).unwrap();
        println!(
            "AITUM_LAB stopped vertical_connected={} last_input_end={:?}",
            after.obs_connected, after.last_input_end
        );
        // "Starts and stops with OBS": the lab's main output goes to Mora's main input, and
        // Aitum (streaming_match_main) follows OBS's own Start and Stop Streaming.
        let both = |inputs: &[(Orientation, streamshift_relay::rtmp::Snapshot)]| {
            inputs.iter().filter(|(_, s)| s.obs_connected).count()
        };
        let request = |kind: &str, data: Value| json!({"op":6,"d":{"requestType":kind,"requestId":format!("lab-{kind}"),"requestData":data}});
        send(&mut obs, request("SetStreamServiceSettings", json!({"streamServiceType":"rtmp_custom","streamServiceSettings":{"server":format!("rtmp://127.0.0.1:{ingest}/live"),"key":main_token}}))).await.ok().unwrap();
        // A streamer's scene has a source; an empty one makes OBS ask "No Sources" first, and
        // that prompt holds Aitum's follow-the-main-stream start until it is answered.
        send(&mut obs, request("GetCurrentProgramScene", json!({})))
            .await
            .ok()
            .unwrap();
        let scene = loop {
            let reply = receive(&mut obs, Duration::from_secs(10))
                .await
                .ok()
                .unwrap();
            if reply["d"]["requestId"] == "lab-GetCurrentProgramScene" {
                break reply["d"]["responseData"]["currentProgramSceneName"]
                    .as_str()
                    .unwrap()
                    .to_owned();
            }
        };
        send(&mut obs, request("CreateInput", json!({"sceneName":scene,"inputName":"Mora Lab Colour","inputKind":"color_source_v3","inputSettings":{"width":1280,"height":720}}))).await.ok().unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        send(&mut obs, request("StartStream", json!({})))
            .await
            .ok()
            .unwrap();
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(30)
            && both(&relay.input_snapshots().await) < 2
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let together = both(&relay.input_snapshots().await);
        tokio::time::sleep(Duration::from_secs(8)).await;
        let gops: Vec<_> = relay
            .input_snapshots()
            .await
            .iter()
            .map(|(o, s)| (*o, s.observed_gop_ms))
            .collect();
        send(&mut obs, request("StopStream", json!({})))
            .await
            .ok()
            .unwrap();
        let stopping = std::time::Instant::now();
        while stopping.elapsed() < Duration::from_secs(15)
            && both(&relay.input_snapshots().await) > 0
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let left = both(&relay.input_snapshots().await);
        send(
            &mut obs,
            request("RemoveInput", json!({"inputName":"Mora Lab Colour"})),
        )
        .await
        .ok()
        .unwrap();
        println!("AITUM_LAB with_obs inputs_connected={together} after_stop={left} gops={gops:?}");
        relay.shutdown().await;
        assert_eq!(
            together, 2,
            "Aitum starts its vertical stream with OBS's main stream"
        );
        assert_eq!(left, 0, "both inputs end when OBS stops streaming");
        assert_eq!(main, Some(false), "the main input stays untouched");
        assert!(targets
            .iter()
            .any(|t| t.name == "Lab vertical receiver" && t.error.is_none()));
        assert!(
            !after.obs_connected,
            "stopping Aitum ends Mora's vertical input"
        );
    }
}
