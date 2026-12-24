//! Read-only Aitum detection. The user selects and edits the output in OBS.
use crate::obs_scenes::{self, Session, VendorFailure};
use serde::Serialize;
use serde_json::{json, Value};
use std::time::Duration;

pub const RELEASE_URL: &str = "https://github.com/Aitum/obs-vertical-canvas/releases";

#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub state: &'static str,
    pub version: String,
}
#[derive(Default)]
pub struct Control {
    pub requested: bool,
    pub confirmed: bool,
}
impl Control {
    pub fn disconnected(&mut self) {
        self.requested = false;
        self.confirmed = false;
    }
    pub fn view(&mut self, version: String, vertical_connected: bool) -> View {
        self.confirmed |= vertical_connected;
        View {
            state: if self.confirmed {
                "setup"
            } else if self.requested {
                "waiting"
            } else {
                "detected"
            },
            version,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    MissingVendor,
    ObsTooOld,
    MissingOutput,
    Auth,
    Protocol,
    Unavailable,
}
impl Failure {
    pub fn message(&self) -> String {
        match self {
            Self::MissingVendor => "Install Aitum Vertical with OBS closed, then reopen OBS and try again.",
            Self::ObsTooOld => "Aitum Vertical needs OBS 31.1 or newer. Update OBS, then install Aitum with OBS closed.",
            Self::MissingOutput => "Add a stream in Aitum Vertical, then try again.",
            Self::Auth => "OBS rejected the password. Reconnect in Setup with the OBS WebSocket password, then try again.",
            Self::Protocol => "Aitum returned an unreadable response. Update Aitum Vertical, then try again.",
            Self::Unavailable => "Could not reach OBS. Connect to OBS in Setup, then try again.",
        }.into()
    }
}
impl From<obs_scenes::Failure> for Failure {
    fn from(value: obs_scenes::Failure) -> Self {
        match value {
            obs_scenes::Failure::Auth => Self::Auth,
            obs_scenes::Failure::Protocol => Self::Protocol,
            obs_scenes::Failure::Unavailable => Self::Unavailable,
        }
    }
}
impl From<VendorFailure> for Failure {
    fn from(value: VendorFailure) -> Self {
        match value {
            VendorFailure::Connection(e) => e.into(),
            VendorFailure::Missing => Self::MissingVendor,
            VendorFailure::Protocol => Self::Protocol,
        }
    }
}
fn success(value: &Value) -> Result<(), Failure> {
    match value["success"].as_bool() {
        Some(true) => Ok(()),
        Some(false) => Err(Failure::MissingOutput),
        None => Err(Failure::Protocol),
    }
}
async fn version(session: &mut Session) -> Result<String, Failure> {
    let response = match session.aitum_request("version", json!({})).await {
        Ok(response) => response,
        Err(VendorFailure::Missing) => {
            let mut obs = session.version.clone();
            if obs_version(&obs).is_none() {
                obs = session.detect_version().await?;
            }
            return Err(if obs_version(&obs).is_some_and(|v| v < (31, 1)) {
                Failure::ObsTooOld
            } else {
                Failure::MissingVendor
            });
        }
        Err(error) => return Err(error.into()),
    };
    success(&response)?;
    let version = response["version"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 32
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-+_".contains(&c))
        })
        .ok_or(Failure::Protocol)?;
    Ok(version.into())
}

fn obs_version(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Aitum's WebSocket API cannot identify and atomically update a named output.
pub async fn exchange(port: u16, password: Option<&str>) -> Result<String, Failure> {
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut session = Session::connect(port, password).await?;
        version(&mut session).await
    })
    .await
    .map_err(|_| Failure::Unavailable)?
}

pub fn open_releases() -> Result<(), String> {
    // Fixed allowlisted HTTPS URL, no shell command or caller-controlled URL.
    if !crate::shell_open(std::ffi::OsStr::new(RELEASE_URL)) {
        return Err("Could not open Aitum's releases in the default browser.".into());
    }
    Ok(())
}

// unit: Mora's backend runs only inside its Tauri window; these fake the Aitum vendor service.
#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    #[tokio::test]
    #[ignore = "Explicit opt-in: the owned disposable OBS/Aitum fixture, never an installed OBS profile"]
    async fn disposable_obs_detects_the_real_local_vertical_plugin() {
        assert!(std::env::var("MORA_NATIVE_OBS_ACCEPTANCE").as_deref() == Ok("1"));
        let root = std::path::PathBuf::from(
            std::env::var_os("MORA_OBS_FIXTURE_DIR").expect("owned fixture root"),
        );
        assert!(root.ends_with("obs-aitum-validation"));
        let config: Value = serde_json::from_slice(
            &std::fs::read(
                root.join("instance/config/obs-studio/plugin_config/obs-websocket/config.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let port = u16::try_from(config["server_port"].as_u64().unwrap()).unwrap();
        let mut session = Session::connect(port, Some("mora-disposable-validation"))
            .await
            .unwrap();
        assert!(
            session.has_fixture_scene().await.unwrap(),
            "refuse a non-fixture OBS instance"
        );
        assert_eq!(
            session.version, "31.1.0",
            "read the actual OBS version from its protocol response"
        );
        drop(session);
        let version = exchange(port, Some("mora-disposable-validation"))
            .await
            .unwrap();
        assert_eq!(version, "1.6.7");
        println!("NATIVE_AITUM_DETECTION version={version}");
    }

    async fn fixture(fault: &'static str) -> (u16, tokio::task::JoinHandle<Vec<Value>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        eprintln!(
            "Aitum fixture PID={}, port={port}; socket closes with test task",
            std::process::id()
        );
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let mut hello = json!({"op":0,"d":{"rpcVersion":1,"obsStudioVersion":if fault=="old-obs"{"30.2.3"}else{"31.1.0"},"authentication":{"salt":"salt","challenge":"challenge"}}});
            if fault == "old-hello" {
                hello["d"]
                    .as_object_mut()
                    .unwrap()
                    .remove("obsStudioVersion");
            }
            socket
                .send(Message::Text(hello.to_string().into()))
                .await
                .unwrap();
            let identify: Value =
                serde_json::from_str(&socket.next().await.unwrap().unwrap().into_text().unwrap())
                    .unwrap();
            assert_eq!(identify["op"], 1);
            assert!(identify["d"]["authentication"]
                .as_str()
                .is_some_and(|s| !s.is_empty()));
            if fault == "auth" {
                use tokio_tungstenite::tungstenite::protocol::{
                    frame::coding::CloseCode, CloseFrame,
                };
                socket
                    .close(Some(CloseFrame {
                        code: CloseCode::Library(4009),
                        reason: "fixture authentication failure".into(),
                    }))
                    .await
                    .unwrap();
                return vec![];
            }
            socket
                .send(Message::Text(
                    json!({"op":2,"d":{"negotiatedRpcVersion":1}})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            let mut calls = Vec::new();
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                if request["d"]["requestType"] == "GetVersion" {
                    assert_eq!(fault, "old-hello");
                    socket.send(Message::Text(json!({"op":7,"d":{"requestId":"mora-obs-version","requestStatus":{"result":true,"code":100},"responseData":{"obsVersion":"30.2.3"}}}).to_string().into())).await.unwrap();
                    continue;
                }
                assert_eq!(request["d"]["requestType"], "CallVendorRequest");
                let body = request["d"]["requestData"].clone();
                assert_eq!(body["vendorName"], "aitum-vertical-canvas");
                let operation = body["requestType"].as_str().unwrap().to_owned();
                calls.push(body);
                if fault == "timeout" {
                    // Unrelated events must not renew a request's overall deadline.
                    for _ in 0..1000 {
                        if socket.send(Message::Text(json!({"op":5,"d":{"eventType":"SceneCreated","eventData":{"sceneName":"Fixture"}}}).to_string().into())).await.is_err() { break; }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    break;
                }
                let mut response = json!({"op":7,"d":{"requestId":request["d"]["requestId"],"requestType":"CallVendorRequest","requestStatus":{"result":true,"code":100},"responseData":{"vendorName":"aitum-vertical-canvas","requestType":operation,"responseData":{"success":true,"version":"1.6.7"}}}});
                match fault {
                    "missing" | "old-obs" | "old-hello" => {
                        response["d"]["requestStatus"] = json!({"result":false,"code":600,"comment":"untrusted synthetic-secret"})
                    }
                    "no-output" if operation == "update_stream_server" => {
                        response["d"]["responseData"]["responseData"] =
                            json!({"success":false,"error":"synthetic-secret"})
                    }
                    "partial" if operation == "update_stream_key" => {
                        response["d"]["responseData"]["responseData"] = json!({"success":false})
                    }
                    "malformed" => {
                        response["d"]["responseData"]["responseData"] =
                            json!({"success":"true","version":123})
                    }
                    "wrong-vendor" => {
                        response["d"]["responseData"]["vendorName"] = json!("other-plugin")
                    }
                    "oversized" => {
                        response["d"]["responseData"]["responseData"]["version"] =
                            json!("x".repeat(70_000))
                    }
                    _ => {}
                }
                if socket
                    .send(Message::Text(response.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            calls
        });
        (port, task)
    }

    #[tokio::test]
    async fn detection_sends_no_output_updates() {
        let (port, task) = fixture("").await;
        assert_eq!(
            exchange(port, Some("fixture-password")).await.unwrap(),
            "1.6.7"
        );
        let calls = task.await.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["requestType"], "version");
    }

    #[tokio::test]
    async fn vendor_errors_are_bounded_specific_and_never_echo_remote_text() {
        for (fault, expected, max_calls) in [
            ("missing", Failure::MissingVendor, 1),
            ("old-obs", Failure::ObsTooOld, 1),
            ("old-hello", Failure::ObsTooOld, 1),
            ("malformed", Failure::Protocol, 1),
            ("wrong-vendor", Failure::Protocol, 1),
            ("auth", Failure::Auth, 0),
            ("oversized", Failure::Protocol, 1),
            ("timeout", Failure::Unavailable, 1),
        ] {
            let (port, task) = fixture(fault).await;
            let error = exchange(port, Some("fixture-password")).await.unwrap_err();
            assert_eq!(error, expected, "{fault}");
            let message = error.message();
            assert!(
                !message.contains("synthetic-secret")
                    && !message.contains("vertical-fixture-token")
            );
            assert_eq!(
                task.await.unwrap().len(),
                max_calls,
                "must not retry or continue after {fault}"
            );
        }
    }

    #[test]
    fn vendor_acknowledgements_do_not_claim_an_unobserved_setup() {
        let mut control = Control::default();
        assert_eq!(control.view("1.6.7".into(), false).state, "detected");
        control.requested = true;
        assert_eq!(control.view("1.6.7".into(), false).state, "waiting");
        assert_eq!(control.view("1.6.7".into(), true).state, "setup");
        control.disconnected();
        assert_eq!(control.view("1.6.7".into(), false).state, "detected");
    }
}
