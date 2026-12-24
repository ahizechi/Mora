//! Optional Twitch public-client Device Code Flow. The reader remains anonymous.
//! Tokens stay in Rust/Windows Credential Manager; the webview sees only a user code.
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

pub(super) const CREDENTIAL: &str = "twitch-badges-refresh-v1";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Why checking or refreshing the sign-in failed. Expired and unverified sign-ins are
/// forgotten; any other failure keeps the sign-in and shows its message.
enum AuthError {
    Expired,
    Unverified,
    Other(String),
}
impl From<String> for AuthError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}
impl From<&str> for AuthError {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}
impl From<AuthError> for String {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Expired => "Twitch sign-in expired. Sign in again.".into(),
            AuthError::Unverified => "Twitch sign-in could not be verified.".into(),
            AuthError::Other(message) => message,
        }
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[derive(Clone, Serialize)]
pub struct View {
    pub available: bool,
    pub state: &'static str,
    pub login: Option<String>,
    pub message: String,
    pub user_code: Option<String>,
    pub interval: u64,
}

#[derive(Clone)]
struct Pending {
    device_code: String,
    user_code: String,
    until: i64,
    next_poll: i64,
    interval: u64,
}

#[derive(Default)]
struct Session {
    loaded: bool,
    access: String,
    refresh: String,
    access_until: i64,
    validated_at: i64,
    login: String,
    pending: Option<Pending>,
    message: String,
    redactions: VecDeque<String>,
}

pub struct TwitchAuth {
    id: &'static str,
    base: String,
    http: OnceLock<Option<reqwest::Client>>,
    session: Mutex<Session>,
    store: Arc<dyn TokenStore>,
    generation: AtomicU64,
    sign_in_generation: AtomicU64,
}

trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, value: Option<&str>) -> Result<(), String>;
}
struct WindowsStore;

fn credential() -> Result<keyring::Entry, String> {
    keyring::Entry::new(crate::flavour::APP_NAME, CREDENTIAL)
        .map_err(|_| "Could not open Windows Credential Manager.".into())
}
impl TokenStore for WindowsStore {
    fn load(&self) -> Result<Option<String>, String> {
        match credential()?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err("Could not read Twitch sign-in from Windows Credential Manager.".into()),
        }
    }
    fn save(&self, value: Option<&str>) -> Result<(), String> {
        let item = credential()?;
        match value {
            Some(value) => item
                .set_password(value)
                .map_err(|_| "Could not save Twitch sign-in.".into()),
            None => match item.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(_) => Err("Could not remove Twitch sign-in.".into()),
            },
        }
    }
}
fn remember(session: &mut Session, token: &str) {
    if token.len() > 8 && !session.redactions.iter().any(|old| old == token) {
        session.redactions.push_back(token.into());
        while session.redactions.len() > 16 {
            session.redactions.pop_front();
        }
    }
}

impl TwitchAuth {
    pub fn new() -> Self {
        let id = option_env!("MORA_TWITCH_CLIENT_ID").unwrap_or("");
        Self {
            id,
            base: "https://id.twitch.tv".into(),
            http: OnceLock::new(),
            session: Mutex::new(Session::default()),
            store: Arc::new(WindowsStore),
            generation: AtomicU64::new(0),
            sign_in_generation: AtomicU64::new(0),
        }
    }
    /// Unit tests never read or write the developer's real Twitch sign-in.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        #[derive(Default)]
        struct Memory(std::sync::Mutex<Option<String>>);
        impl TokenStore for Memory {
            fn load(&self) -> Result<Option<String>, String> {
                Ok(self.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
            }
            fn save(&self, value: Option<&str>) -> Result<(), String> {
                *self.0.lock().unwrap_or_else(|e| e.into_inner()) = value.map(str::to_owned);
                Ok(())
            }
        }
        Self {
            store: Arc::new(Memory::default()),
            ..Self::new()
        }
    }
    fn ready(&self) -> Result<&reqwest::Client, String> {
        if self.id.len() < 20
            || self.id.len() > 64
            || !self.id.bytes().all(|c| c.is_ascii_alphanumeric())
        {
            return Err("Twitch badge sign-in is unavailable in this build.".into());
        }
        self.http
            .get_or_init(|| {
                reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(3))
                    .timeout(Duration::from_secs(10))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .ok()
            })
            .as_ref()
            .ok_or_else(|| "Could not initialise Twitch sign-in.".into())
    }
    async fn read(mut response: reqwest::Response) -> Result<(u16, Value), String> {
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Twitch's response was interrupted.")?
        {
            if bytes.len() + chunk.len() > 32 * 1024 {
                return Err("Twitch's response was too large.".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let value = serde_json::from_slice(&bytes)
            .map_err(|_| "Twitch returned an unreadable response.")?;
        Ok((status, value))
    }
    async fn load(&self, session: &mut Session) -> Result<(), String> {
        if session.loaded {
            return Ok(());
        }
        let store = self.store.clone();
        let value = tokio::task::spawn_blocking(move || store.load())
            .await
            .map_err(|_| "Twitch sign-in storage stopped unexpectedly.".to_string())??;
        session.loaded = true;
        if let Some(token) = value {
            remember(session, &token);
            session.refresh = token;
        }
        Ok(())
    }
    async fn store_token(&self, token: String, session: &mut Session) -> Result<(), String> {
        let copy = token.clone();
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.save(Some(&copy)))
            .await
            .map_err(|_| "Twitch sign-in storage stopped unexpectedly.".to_string())??;
        remember(session, &token);
        session.refresh = token;
        Ok(())
    }
    async fn forget(&self, session: &mut Session) -> Result<(), String> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.save(None))
            .await
            .map_err(|_| "Twitch sign-in storage stopped unexpectedly.".to_string())??;
        session.refresh.clear();
        session.access.clear();
        session.login.clear();
        session.access_until = 0;
        session.validated_at = 0;
        session.pending = None;
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.sign_in_generation.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    async fn validate(&self, session: &mut Session) -> Result<(), AuthError> {
        let http = self.ready()?;
        let response = http
            .get(format!("{}/oauth2/validate", self.base))
            .header("Authorization", format!("OAuth {}", session.access))
            .send()
            .await
            .map_err(|_| "Could not check Twitch sign-in right now.")?;
        let (status, value) = Self::read(response).await?;
        if status == 401 {
            return Err(AuthError::Expired);
        }
        // Twitch having trouble says nothing about the sign-in, so it is kept and checked later.
        if status == 429 || status >= 500 {
            return Err("Could not check Twitch sign-in right now.".into());
        }
        if status != 200 || value["client_id"].as_str() != Some(self.id) {
            return Err(AuthError::Unverified);
        }
        let login = value["login"].as_str().unwrap_or("");
        if login.is_empty()
            || login.len() > 80
            || !login
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(AuthError::Unverified);
        }
        session.login = login.into();
        session.validated_at = now();
        Ok(())
    }
    async fn refresh(&self, session: &mut Session) -> Result<(), AuthError> {
        let http = self.ready()?;
        let response = http
            .post(format!("{}/oauth2/token", self.base))
            .form(&[
                ("client_id", self.id),
                ("grant_type", "refresh_token"),
                ("refresh_token", session.refresh.as_str()),
            ])
            .send()
            .await
            .map_err(|_| "Could not refresh Twitch sign-in right now.")?;
        let (status, value) = Self::read(response).await?;
        if status == 400 || status == 401 {
            return Err(AuthError::Expired);
        }
        if status != 200 {
            return Err("Could not refresh Twitch sign-in right now.".into());
        }
        Ok(self.accept_tokens(session, &value).await?)
    }
    async fn accept_tokens(&self, session: &mut Session, value: &Value) -> Result<(), String> {
        let access = value["access_token"]
            .as_str()
            .filter(|v| v.len() > 8 && v.len() <= 8192)
            .ok_or("Twitch returned an invalid sign-in.")?;
        let refresh = value["refresh_token"]
            .as_str()
            .filter(|v| v.len() > 8 && v.len() <= 8192)
            .ok_or("Twitch returned an invalid sign-in.")?;
        let duration = value["expires_in"]
            .as_i64()
            .filter(|v| *v > 0 && *v <= 86400)
            .ok_or("Twitch returned an invalid sign-in.")?;
        self.store_token(refresh.into(), session).await?;
        remember(session, access);
        session.access = access.into();
        self.generation.fetch_add(1, Ordering::Relaxed);
        session.access_until = now() + duration;
        session.validated_at = 0;
        match self.validate(session).await {
            Ok(()) => Ok(()),
            Err(AuthError::Expired) => {
                self.forget(session).await?;
                Err("Twitch sign-in expired. Sign in again.".into())
            }
            Err(AuthError::Unverified) => {
                self.forget(session).await?;
                Err(AuthError::Unverified.into())
            }
            Err(AuthError::Other(error)) => Err(error),
        }
    }
    async fn ensure_access(&self, session: &mut Session) -> Result<(), String> {
        self.load(session).await?;
        if session.refresh.is_empty() {
            return Ok(());
        }
        if session.access_until <= now() + 60 {
            if let Err(error) = self.refresh(session).await {
                if matches!(error, AuthError::Expired) {
                    self.forget(session).await?;
                    session.message =
                        "Twitch sign-in ended after 30 days or was revoked. Sign in again.".into();
                    return Ok(());
                }
                return Err(error.into());
            }
        } else if session.validated_at + 3600 <= now() {
            if let Err(error) = self.validate(session).await {
                if matches!(error, AuthError::Expired) {
                    self.forget(session).await?;
                    session.message = "Twitch sign-in was revoked. Sign in again.".into();
                    return Ok(());
                }
                return Err(error.into());
            }
        }
        Ok(())
    }
    fn view(&self, session: &Session) -> View {
        let available = self.ready().is_ok();
        View {
            available,
            state: if !available {
                "unavailable"
            } else if session.pending.is_some() {
                "waiting"
            } else if !session.access.is_empty() && !session.login.is_empty() {
                "signed_in"
            } else {
                "signed_out"
            },
            login: (!session.login.is_empty()).then(|| session.login.clone()),
            message: session.message.clone(),
            user_code: session.pending.as_ref().map(|p| p.user_code.clone()),
            interval: session.pending.as_ref().map_or(5, |p| p.interval),
        }
    }
    pub async fn status(&self) -> View {
        let mut session = self.session.lock().await;
        if let Err(error) = self.ensure_access(&mut session).await {
            session.message = error;
        }
        self.view(&session)
    }
    pub async fn access(&self) -> Option<String> {
        let mut session = self.session.lock().await;
        self.ensure_access(&mut session).await.ok()?;
        (!session.access.is_empty()).then(|| session.access.clone())
    }
    pub async fn start(&self) -> Result<View, String> {
        let http = self.ready()?;
        let mut session = self.session.lock().await;
        let response = http
            .post(format!("{}/oauth2/device", self.base))
            .form(&[("client_id", self.id), ("scopes", "user:read:chat")])
            .send()
            .await
            .map_err(|_| "Could not reach Twitch sign-in.")?;
        let (status, value) = Self::read(response).await?;
        if status != 200 {
            return Err("Twitch could not start sign-in. Try again.".into());
        }
        let device = value["device_code"]
            .as_str()
            .filter(|v| v.len() >= 8 && v.len() <= 2048)
            .ok_or("Twitch returned an invalid sign-in code.")?;
        let user = value["user_code"]
            .as_str()
            .filter(|v| {
                v.len() >= 4
                    && v.len() <= 32
                    && v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
            .ok_or("Twitch returned an invalid sign-in code.")?;
        let url = reqwest::Url::parse(value["verification_uri"].as_str().unwrap_or(""))
            .map_err(|_| "Twitch returned an invalid sign-in page.")?;
        if url.scheme() != "https"
            || url.host_str() != Some("www.twitch.tv")
            || url.path() != "/activate"
        {
            return Err("Twitch returned an invalid sign-in page.".into());
        }
        let expires = value["expires_in"].as_i64().unwrap_or(0).clamp(60, 1800);
        let interval = value["interval"].as_u64().unwrap_or(5).clamp(5, 30);
        remember(&mut session, device);
        session.pending = Some(Pending {
            device_code: device.into(),
            user_code: user.into(),
            until: now() + expires,
            next_poll: now() + interval as i64,
            interval,
        });
        session.message.clear();
        Ok(self.view(&session))
    }
    pub async fn poll(&self) -> Result<View, String> {
        let http = self.ready()?;
        let mut session = self.session.lock().await;
        let Some(pending) = session.pending.clone() else {
            return Ok(self.view(&session));
        };
        if now() >= pending.until {
            session.pending = None;
            session.message = "Twitch sign-in expired. Try again.".into();
            return Ok(self.view(&session));
        }
        if now() < pending.next_poll {
            return Ok(self.view(&session));
        }
        if let Some(p) = session.pending.as_mut() {
            p.next_poll = now() + p.interval as i64;
        }
        let response = http
            .post(format!("{}/oauth2/token", self.base))
            .form(&[
                ("client_id", self.id),
                ("device_code", pending.device_code.as_str()),
                ("grant_type", DEVICE_GRANT),
            ])
            .send()
            .await
            .map_err(|_| "Could not check Twitch sign-in right now.")?;
        let (status, value) = Self::read(response).await?;
        if status == 400 && value["message"].as_str() == Some("authorization_pending") {
            return Ok(self.view(&session));
        }
        if status != 200 {
            session.pending = None;
            session.message = "Twitch sign-in was cancelled or expired. Try again.".into();
            return Ok(self.view(&session));
        }
        self.accept_tokens(&mut session, &value).await?;
        self.sign_in_generation.fetch_add(1, Ordering::Relaxed);
        session.pending = None;
        session.message.clear();
        Ok(self.view(&session))
    }
    pub async fn cancel(&self) -> View {
        let mut session = self.session.lock().await;
        session.pending = None;
        self.view(&session)
    }
    pub async fn sign_out(&self) -> Result<View, String> {
        let mut session = self.session.lock().await;
        self.ensure_access(&mut session).await.ok();
        let revoked = if !session.access.is_empty() {
            if let Ok(http) = self.ready() {
                http.post(format!("{}/oauth2/revoke", self.base))
                    .form(&[("client_id", self.id), ("token", session.access.as_str())])
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
            } else {
                false
            }
        } else {
            true
        };
        self.forget(&mut session).await?;
        session.message = if revoked {
            String::new()
        } else {
            "Twitch sign-in was removed from this PC, but Twitch could not confirm revocation."
                .into()
        };
        Ok(self.view(&session))
    }
    pub async fn secrets(&self) -> Vec<String> {
        let mut secrets: Vec<String> = self
            .session
            .lock()
            .await
            .redactions
            .iter()
            .cloned()
            .collect();
        if !self.id.is_empty() {
            secrets.push(self.id.into());
        }
        secrets
    }
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }
    pub fn sign_in_generation(&self) -> u64 {
        self.sign_in_generation.load(Ordering::Relaxed)
    }
    pub fn client_id(&self) -> &str {
        self.id
    }
}

/// Open Twitch's device-activation page in the default browser.
pub fn open_activation() -> Result<(), String> {
    // A fixed URL: the provider's response cannot send the shell to another origin.
    let value = "https://www.twitch.tv/activate";
    #[cfg(windows)]
    {
        let operation: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
        // No command shell and no interpretation of URL metacharacters.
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
        if result as isize <= 32 {
            return Err("Could not open Twitch in the default browser.".into());
        }
    }
    Ok(())
}
// unit: Twitch device login faked with memory storage; the real store is Windows Credential Manager.
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Default)]
    struct Memory(StdMutex<Option<String>>);
    impl TokenStore for Memory {
        fn load(&self) -> Result<Option<String>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn save(&self, value: Option<&str>) -> Result<(), String> {
            *self.0.lock().unwrap() = value.map(str::to_owned);
            Ok(())
        }
    }

    #[tokio::test]
    async fn device_code_rotation_and_signout_use_only_fake_twitch_and_memory_storage() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let paths = Arc::new(StdMutex::new(Vec::new()));
        let seen = paths.clone();
        let server = tokio::spawn(async move {
            for _ in 0..6 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 4096];
                let count = socket.read(&mut request).await.unwrap();
                let line = String::from_utf8_lossy(&request[..count])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                seen.lock().unwrap().push(line.clone());
                let body = if line.contains("/device") {
                    r#"{"device_code":"device-fixture-0123456789","user_code":"ABCD-EFGH","verification_uri":"https://www.twitch.tv/activate","expires_in":600,"interval":5}"#
                } else if line.contains("/validate") {
                    r#"{"client_id":"fixtureclientid123456789012345","login":"fixture_channel","expires_in":14400}"#
                } else if line.contains("/revoke") {
                    r#"{}"#
                } else if String::from_utf8_lossy(&request[..count])
                    .contains("grant_type=refresh_token")
                {
                    r#"{"access_token":"access-rotated-0123456789","refresh_token":"refresh-rotated-0123456789","expires_in":14400}"#
                } else {
                    r#"{"access_token":"access-fixture-0123456789","refresh_token":"refresh-fixture-0123456789","expires_in":14400}"#
                };
                let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let memory = Arc::new(Memory::default());
        let mut auth = TwitchAuth::new();
        auth.id = "fixtureclientid123456789012345";
        auth.base = format!("http://{address}");
        auth.store = memory.clone();
        let started = auth.start().await.unwrap();
        assert_eq!(started.state, "waiting");
        assert_eq!(started.user_code.as_deref(), Some("ABCD-EFGH"));
        auth.session
            .lock()
            .await
            .pending
            .as_mut()
            .unwrap()
            .next_poll = now();
        let signed_in = auth.poll().await.unwrap();
        assert_eq!(signed_in.state, "signed_in");
        assert_eq!(signed_in.login.as_deref(), Some("fixture_channel"));
        assert_eq!(
            memory.load().unwrap().as_deref(),
            Some("refresh-fixture-0123456789")
        );
        assert!(!serde_json::to_string(&signed_in)
            .unwrap()
            .contains("refresh-fixture"));
        let generation = auth.generation();
        let sign_in_generation = auth.sign_in_generation();
        auth.session.lock().await.access_until = 0;
        assert_eq!(
            auth.access().await.as_deref(),
            Some("access-rotated-0123456789")
        );
        assert!(auth.generation() > generation);
        assert_eq!(auth.sign_in_generation(), sign_in_generation);
        assert_eq!(
            memory.load().unwrap().as_deref(),
            Some("refresh-rotated-0123456789")
        );
        let secrets = auth.secrets().await;
        assert!(secrets.iter().any(|s| s == auth.id));
        let signed_out = auth.sign_out().await.unwrap();
        assert!(auth.sign_in_generation() > sign_in_generation);
        assert_eq!(signed_out.state, "signed_out");
        assert_eq!(memory.load().unwrap(), None);
        server.await.unwrap();
        let routes = paths.lock().unwrap().clone();
        assert!(
            routes[0].contains("/device")
                && routes[1].contains("/token")
                && routes[2].contains("/validate")
                && routes[3].contains("/token")
                && routes[4].contains("/validate")
                && routes[5].contains("/revoke")
        );
    }

    #[tokio::test]
    async fn expired_public_refresh_token_is_forgotten_without_reaching_the_view() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let received = socket.read(&mut request).await.unwrap();
            assert!(received > 0);
            let body = r#"{"status":400,"message":"invalid_grant"}"#;
            socket.write_all(format!("HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        });
        let memory = Arc::new(Memory(StdMutex::new(Some(
            "expired-fixture-refresh".into(),
        ))));
        let mut auth = TwitchAuth::new();
        auth.id = "fixtureclientid123456789012345";
        auth.base = format!("http://{address}");
        auth.store = memory.clone();
        let view = auth.status().await;
        assert_eq!(view.state, "signed_out");
        assert!(view.message.contains("Sign in again"));
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains("expired-fixture-refresh"));
        assert_eq!(memory.load().unwrap(), None);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn twitch_trouble_keeps_the_sign_in() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        for code in [429, 500, 503] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 4096];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                socket.write_all(format!("HTTP/1.1 {code} Busy\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").as_bytes()).await.unwrap();
            });
            let memory = Arc::new(Memory(StdMutex::new(Some("fixture-refresh".into()))));
            let mut auth = TwitchAuth::new();
            auth.id = "fixtureclientid123456789012345";
            auth.base = format!("http://{address}");
            auth.store = memory.clone();
            {
                let mut session = auth.session.lock().await;
                auth.load(&mut session).await.unwrap();
                session.access = "fixture-access".into();
                session.login = "fixture".into();
                session.access_until = now() + 7200;
            }
            assert_eq!(auth.status().await.state, "signed_in", "{code}");
            assert_eq!(memory.load().unwrap().as_deref(), Some("fixture-refresh"));
            server.await.unwrap();
        }
    }

    #[test]
    fn webview_status_never_contains_device_or_refresh_tokens() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut auth = TwitchAuth::new();
        auth.id = "clientSENTINEL12345678901234";
        let mut session = Session::default();
        remember(&mut session, "refresh-SENTINEL-secret");
        session.refresh = "refresh-SENTINEL-secret".into();
        session.access = "access-SENTINEL-secret".into();
        session.login = "channel_name".into();
        session.pending = Some(Pending {
            device_code: "device-SENTINEL-secret".into(),
            user_code: "ABCD-EFGH".into(),
            until: now() + 600,
            next_poll: now() + 5,
            interval: 5,
        });
        let json = serde_json::to_string(&auth.view(&session)).unwrap();
        assert!(json.contains("ABCD-EFGH"));
        for secret in [
            "refresh-SENTINEL-secret",
            "access-SENTINEL-secret",
            "device-SENTINEL-secret",
            "clientSENTINEL12345678901234",
        ] {
            assert!(!json.contains(secret));
        }
        assert!(session
            .redactions
            .iter()
            .any(|v| v == "refresh-SENTINEL-secret"));
    }
}
