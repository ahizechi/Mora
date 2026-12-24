//! A managed TikTok room belongs to a broadcast, never to an RTMP socket.
//! Independently implemented from observed HTTP contracts; no generator code is used.
use super::{Category, Settings, Snapshot};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
mod login;

const BASE: &str = "https://streamlabs.com/api/v5/slobs";
const ACCESS_REQUIRED: &str = "TikTok LIVE access through Streamlabs is not enabled for this account. Apply for access below, then check again after TikTok approves.";
const SIGN_IN_AGAIN: &str =
    "Streamlabs needs you to sign in to TikTok again. Reconnect, then Mora checks your access.";
const KEY_ONLY: &str =
    "TikTok approved this account for stream keys only, not through Streamlabs. Switch this output to Stream key.";
const RECOVERY: &str =
    "Check TikTok LIVE Monitor and end any open broadcast, then confirm it is ended in Mora.";
const STORAGE_ERROR: &str =
    "Cannot save TikTok credentials securely. Check Windows Credential Manager and try again.";

trait Store: Send + Sync {
    fn read(&self) -> Result<Option<String>, String>;
    fn write(&self, value: String) -> Result<(), String>;
}
struct Credentials;
impl Store for Credentials {
    fn read(&self) -> Result<Option<String>, String> {
        match crate::cred(super::ACCOUNT)
            .map_err(|_| STORAGE_ERROR)?
            .get_secret()
        {
            Ok(s) => String::from_utf8(s)
                .map(Some)
                .map_err(|_| STORAGE_ERROR.into()),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(STORAGE_ERROR.into()),
        }
    }
    fn write(&self, value: String) -> Result<(), String> {
        crate::cred(super::ACCOUNT)
            .map_err(|_| STORAGE_ERROR)?
            .set_secret(value.as_bytes())
            .map_err(|_| STORAGE_ERROR.into())
    }
}
// No Debug: the account credential and pending recovery marker are encrypted together.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Saved {
    token: String,
    username: String,
    pending: Option<Pending>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    destination: String,
    id: Option<String>,
}
struct Room {
    destination: String,
    url: String,
    key: String,
    encrypted: bool,
}
enum EndProgress {
    Ready,
    Retry {
        attempts: u8,
        after: tokio::time::Instant,
    },
    Confirmed {
        after: tokio::time::Instant,
    },
    Blocked,
}
struct Inner {
    saved: Saved,
    room: Option<Room>,
    attempted: bool,
    active: bool,
    phase: &'static str,
    can_be_live: Option<bool>,
    error: Option<String>,
    /// Why this broadcast's room could not be used, kept while the room is ended.
    start_error: Option<String>,
    end: EndProgress,
}
/// The account reply from `/tiktok/info`. Streamlabs Desktop decides LIVE access from `reason`
/// and `application_status`, not from `can_be_live`; Mora reads it the same way and uses
/// `can_be_live` only when no reason code is present.
#[derive(Deserialize)]
struct Info {
    #[serde(default)]
    user: Option<User>,
    #[serde(default)]
    can_be_live: Option<bool>,
    #[serde(default)]
    reason: Option<serde_json::Value>,
    #[serde(default)]
    application_status: Option<ApplicationStatus>,
}
#[derive(Deserialize)]
struct User {
    #[serde(default)]
    username: String,
}
#[derive(Deserialize)]
struct ApplicationStatus {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    timestamp: Option<serde_json::Value>,
}
/// What the account may do, from Streamlabs' scope codes: 1 approved, 2 approved for stream
/// keys only, 0 not approved (or denied), -1 the TikTok sign-in must be renewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Approved,
    KeyOnly,
    NotApproved,
    SignInAgain,
}
impl Access {
    /// `Some(false)` only where applying for access is the way forward.
    fn can_be_live(self) -> Option<bool> {
        match self {
            Access::Approved => Some(true),
            Access::NotApproved => Some(false),
            Access::KeyOnly | Access::SignInAgain => None,
        }
    }
    fn error(self) -> Option<&'static str> {
        match self {
            Access::Approved => None,
            Access::KeyOnly => Some(KEY_ONLY),
            Access::NotApproved => Some(ACCESS_REQUIRED),
            Access::SignInAgain => Some(SIGN_IN_AGAIN),
        }
    }
}
impl Info {
    fn reason(&self) -> Option<i64> {
        let reason = self.reason.as_ref()?;
        reason
            .as_i64()
            .or_else(|| reason.as_str()?.trim().parse().ok())
    }
    fn status(&self) -> Option<&str> {
        self.application_status.as_ref()?.status.as_deref()
    }
    fn access(&self) -> Access {
        let reason = self.reason();
        let status = self.status();
        if reason == Some(-1) || (self.user.is_none() && reason.is_none()) {
            return Access::SignInAgain;
        }
        if status == Some("never_applied") && reason != Some(2) {
            return Access::NotApproved;
        }
        let rejected_on = self
            .application_status
            .as_ref()
            .and_then(|a| a.timestamp.as_ref())
            .is_some_and(|t| !t.is_null());
        if status == Some("rejected") && rejected_on {
            return Access::NotApproved;
        }
        match reason {
            Some(1) => Access::Approved,
            Some(2) => Access::KeyOnly,
            Some(0) => Access::NotApproved,
            // No code, or one Mora does not know: fall back to the older flag.
            _ if self.can_be_live == Some(true) => Access::Approved,
            _ => Access::NotApproved,
        }
    }
}
struct Account {
    username: String,
    access: Access,
}
#[derive(Deserialize)]
struct Started {
    id: serde_json::Value,
    rtmp: String,
    key: String,
}
struct Client {
    base: String,
    http: reqwest::Client,
}
#[derive(Debug)]
struct Failure {
    message: &'static str,
    retryable: bool,
    /// The provider answered with a definite 4xx refusal, so no room was created.
    refused: bool,
}
impl From<&'static str> for Failure {
    fn from(message: &'static str) -> Self {
        Self {
            message,
            retryable: false,
            refused: false,
        }
    }
}
impl From<Failure> for String {
    fn from(error: Failure) -> String {
        error.message.into()
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}
impl Failure {
    fn transient(message: &'static str) -> Self {
        Self {
            message,
            retryable: true,
            refused: false,
        }
    }
    fn refused(message: &'static str) -> Self {
        Self {
            message,
            retryable: false,
            refused: true,
        }
    }
}
impl Client {
    fn new(base: &str) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("Mora/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| "Cannot initialise TikTok connection.".to_string())?;
        Ok(Self {
            base: base.into(),
            http,
        })
    }
    fn request(&self, method: reqwest::Method, path: &str, token: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token)
    }
    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, Failure> {
        let mut response = request.send().await.map_err(|_| {
            Failure::transient("TikTok request did not complete. Check your connection.")
        })?;
        match response.status().as_u16() {
            401 => {
                return Err(Failure::refused(
                    "Reconnect Streamlabs to authorise TikTok.",
                ))
            }
            403 => {
                return Err(Failure::refused(
                    "Streamlabs refused this TikTok request. Check TikTok LIVE access in Streamlabs Desktop, then reconnect.",
                ))
            }
            200..=299 => (),
            429 | 500..=599 => {
                return Err(Failure::transient(
                    "Streamlabs could not complete the TikTok request. Try again later.",
                ))
            }
            400..=499 => {
                return Err(Failure::refused(
                    "Streamlabs could not complete the TikTok request. Try again later.",
                ))
            }
            _ => {
                return Err(
                    "Streamlabs could not complete the TikTok request. Try again later.".into(),
                )
            }
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| Failure::transient("Incomplete TikTok response."))?
        {
            if bytes.len() + chunk.len() > 64 * 1024 {
                return Err("TikTok response was too large.".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| "Unexpected TikTok response.".into())
    }
    async fn info(&self, token: &str) -> Result<Account, String> {
        let info: Info = self
            .json(self.request(reqwest::Method::GET, "/tiktok/info", token))
            .await?;
        let access = info.access();
        // Only the scope codes are logged: never the token or the account name. An unknown
        // application status is logged as "other", so provider text never reaches the log.
        let status = info.status().map(|s| match s {
            "approved" | "rejected" | "never_applied" => s,
            _ => "other",
        });
        tracing::info!(
            reason = ?info.reason(),
            application_status = ?status,
            can_be_live = ?info.can_be_live,
            access = ?access,
            "Streamlabs TikTok access"
        );
        let username = info.user.map(|u| u.username).unwrap_or_default();
        if access == Access::SignInAgain {
            return Ok(Account { username, access });
        }
        if username.is_empty() || username.len() > 100 || username.chars().any(char::is_control) {
            return Err("Streamlabs did not identify the TikTok account.".into());
        }
        Ok(Account { username, access })
    }
    async fn start(&self, token: &str, settings: &Settings) -> Result<(String, Started), Failure> {
        let form = reqwest::multipart::Form::new()
            .text("title", settings.title.clone())
            .text("device_platform", "win32")
            .text("category", settings.category.clone())
            .text(
                "audience_type",
                if settings.adults_only { "1" } else { "0" },
            );
        let result: Started = self
            .json(
                self.request(reqwest::Method::POST, "/tiktok/stream/start", token)
                    .multipart(form),
            )
            .await?;
        let id = match &result.id {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if id.is_empty()
            || id.len() > 80
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return Err("TikTok returned an invalid broadcast identity.".into());
        }
        Ok((id, result))
    }
    fn ingest(result: Started) -> Result<(String, String, bool), String> {
        if result.key.is_empty()
            || result.key.len() > 1024
            || result.key.chars().any(char::is_control)
            || result.rtmp.contains(['?', '#'])
        {
            return Err("TikTok returned invalid stream credentials.".into());
        }
        let url = format!("{}/{}", result.rtmp.trim_end_matches('/'), result.key);
        let parsed = streamshift_relay::rtmp::parse_rtmp_url(&url)
            .map_err(|_| "TikTok returned an invalid stream address.".to_string())?;
        Ok((url, result.key, parsed.tls))
    }
    async fn end(&self, token: &str, id: &str) -> Result<(), Failure> {
        #[derive(Deserialize)]
        struct End {
            success: bool,
        }
        let reply: End = self
            .json(self.request(
                reqwest::Method::POST,
                &format!("/tiktok/stream/{id}/end"),
                token,
            ))
            .await?;
        if reply.success {
            Ok(())
        } else {
            Err("TikTok has not confirmed the broadcast ended.".into())
        }
    }
}
pub struct Service {
    client: Client,
    store: Arc<dyn Store>,
    inner: Mutex<Inner>,
    operation: Mutex<()>,
    login: std::sync::atomic::AtomicU64,
    /// Wakes a browser sign-in that is waiting for its callback, so Cancel can end it.
    login_cancel: tokio::sync::Notify,
}
impl Service {
    pub async fn load() -> Result<Arc<Self>, String> {
        let service = Self::with_store(BASE, Arc::new(Credentials)).await?;
        let check = {
            let inner = service.inner.lock().await;
            !inner.saved.token.is_empty() && inner.saved.pending.is_none()
        };
        if check {
            let service = service.clone();
            // Read-only eligibility refresh never delays the window or creates a LIVE.
            tokio::spawn(async move {
                let _ = service.check_access().await;
            });
        }
        Ok(service)
    }
    async fn with_store(base: &str, store: Arc<dyn Store>) -> Result<Arc<Self>, String> {
        let read = store.clone();
        let saved = tokio::task::spawn_blocking(move || read.read())
            .await
            .map_err(|_| STORAGE_ERROR.to_string())??;
        let saved: Saved = match saved {
            Some(s) => serde_json::from_str(&s).map_err(|_| STORAGE_ERROR.to_string())?,
            None => Saved::default(),
        };
        let error = saved
            .pending
            .as_ref()
            .filter(|p| p.id.is_none())
            .map(|_| RECOVERY.to_string());
        Ok(Arc::new(Self {
            client: Client::new(base)?,
            store,
            operation: Mutex::new(()),
            login: std::sync::atomic::AtomicU64::new(0),
            login_cancel: tokio::sync::Notify::new(),
            inner: Mutex::new(Inner {
                saved,
                room: None,
                attempted: false,
                start_error: None,
                active: false,
                phase: "ready",
                can_be_live: None,
                error,
                end: EndProgress::Ready,
            }),
        }))
    }
    async fn save(&self, saved: Saved) -> Result<(), String> {
        let store = self.store.clone();
        let value = serde_json::to_string(&saved).map_err(|_| STORAGE_ERROR.to_string())?;
        if value.len() > 2400 {
            return Err("Streamlabs credential exceeds secure storage capacity.".into());
        }
        tokio::task::spawn_blocking(move || store.write(value))
            .await
            .map_err(|_| STORAGE_ERROR.to_string())?
    }
    pub async fn connect(&self, token: String) -> Result<(), String> {
        if self.login.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            return Err("Finish the browser connection before using a token.".into());
        }
        self.connect_token(token).await
    }
    async fn connect_token(&self, token: String) -> Result<(), String> {
        let _op = self.operation.lock().await;
        if token.is_empty() || token.len() > 1600 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Enter a valid Streamlabs token.".into());
        }
        let account = self.client.info(&token).await?;
        // A stale TikTok sign-in cannot be trusted with the account, so nothing is saved.
        if account.access == Access::SignInAgain {
            return Err(SIGN_IN_AGAIN.into());
        }
        let mut saved = {
            let i = self.inner.lock().await;
            if (i.active || i.saved.pending.is_some()) && i.saved.username != account.username {
                return Err("End the current TikTok broadcast before switching accounts.".into());
            }
            i.saved.clone()
        };
        saved.token = token;
        saved.username = account.username;
        self.save(saved.clone()).await?;
        let mut i = self.inner.lock().await;
        i.saved = saved;
        if !matches!(i.end, EndProgress::Confirmed { .. }) {
            i.end = EndProgress::Ready;
        }
        // Reconnecting is the user's retry after a refused or failed Start in this broadcast.
        if i.saved.pending.is_none() && i.room.is_none() {
            i.attempted = false;
        }
        i.can_be_live = account.access.can_be_live();
        i.error = account.access.error().map(Into::into);
        i.start_error = None;
        Ok(())
    }
    pub async fn check_access(&self) -> Result<(), String> {
        let _op = self
            .operation
            .try_lock()
            .map_err(|_| "Another TikTok request is in progress. Try again when it finishes.")?;
        let (token, username) = {
            let i = self.inner.lock().await;
            if i.active || i.saved.pending.is_some() {
                return Err(
                    "To check TikTok access, stop streaming and let the delay finish.".into(),
                );
            }
            if i.saved.token.is_empty() {
                return Err("Connect Streamlabs before checking TikTok access.".into());
            }
            (i.saved.token.clone(), i.saved.username.clone())
        };
        let result = self.client.info(&token).await;
        let mut i = self.inner.lock().await;
        match result {
            Ok(account)
                if account.access == Access::SignInAgain || account.username == username =>
            {
                i.can_be_live = account.access.can_be_live();
                i.error = account.access.error().map(Into::into);
                Ok(())
            }
            other => {
                let error = match other {
                    Err(error) => error,
                    _ => "The Streamlabs account changed. Reconnect before going live.".into(),
                };
                i.can_be_live = None;
                i.error = Some(error.clone());
                Err(error)
            }
        }
    }
    pub async fn disconnect(&self) -> Result<(), String> {
        if self.login.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            return Err("Finish the browser connection before disconnecting.".into());
        }
        let _op = self.operation.lock().await;
        let owns_broadcast = {
            let i = self.inner.lock().await;
            i.active || i.saved.pending.is_some()
        };
        if owns_broadcast {
            return Err("End the TikTok broadcast before disconnecting.".into());
        }
        self.save(Saved::default()).await?;
        let mut i = self.inner.lock().await;
        i.saved = Saved::default();
        i.can_be_live = None;
        i.error = None;
        i.start_error = None;
        Ok(())
    }
    pub async fn confirm_ended(&self) -> Result<(), String> {
        let _op = self.operation.lock().await;
        let mut saved = {
            let i = self.inner.lock().await;
            if i.active {
                return Err("Stop streaming and let the delay finish first.".into());
            }
            i.saved.clone()
        };
        saved.pending = None;
        self.save(saved.clone()).await?;
        let mut i = self.inner.lock().await;
        i.saved = saved;
        i.room = None;
        i.error = None;
        i.start_error = None;
        i.attempted = false;
        i.end = EndProgress::Ready;
        Ok(())
    }
    pub async fn room_unfinished(&self) -> bool {
        let inner = self.inner.lock().await;
        inner.saved.pending.is_some()
            || inner.room.is_some()
            || matches!(inner.phase, "preparing" | "ending")
    }
    pub async fn snapshot(&self) -> Snapshot {
        let i = self.inner.lock().await;
        let phase = if self.login.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            "connecting"
        } else if i.saved.token.is_empty() {
            "disconnected"
        } else {
            i.phase
        };
        Snapshot {
            username: (!i.saved.username.is_empty()).then(|| i.saved.username.clone()),
            can_be_live: i.can_be_live,
            phase,
            needs_recovery: i.saved.pending.is_some() && i.room.is_none(),
            error: i.error.clone(),
            encrypted: i.room.as_ref().map(|r| r.encrypted),
        }
    }
    pub async fn binding(&self) -> Option<(String, String)> {
        self.inner
            .lock()
            .await
            .room
            .as_ref()
            .map(|r| (r.destination.clone(), r.url.clone()))
    }
    pub async fn secrets(&self) -> Vec<String> {
        let i = self.inner.lock().await;
        let mut s = vec![i.saved.token.clone()];
        if let Some(r) = &i.room {
            s.push(r.url.clone());
            s.push(r.key.clone());
        }
        s
    }
    pub async fn categories(&self, query: &str) -> Result<Vec<Category>, String> {
        if query.len() > 100 {
            return Err("Game search is too long.".into());
        }
        // An empty search lists Streamlabs' "Other" category.
        let query = if query.trim().is_empty() {
            "Other"
        } else {
            query
        };
        let token = self.inner.lock().await.saved.token.clone();
        #[derive(Deserialize)]
        struct Categories {
            categories: Vec<Category>,
        }
        let reply: Categories = self
            .client
            .json(
                self.client
                    .request(reqwest::Method::GET, "/tiktok/info", &token)
                    .query(&[("category", query)]),
            )
            .await?;
        Ok(reply
            .categories
            .into_iter()
            .filter(|c| super::valid_game(&c.full_name, &c.game_mask_id))
            .take(50)
            .collect())
    }
    pub async fn observe(&self, config: Option<(&str, Settings)>, active: bool, ready: bool) {
        let _op = self.operation.lock().await;
        {
            let mut i = self.inner.lock().await;
            i.active = active;
            if !active {
                i.room = None;
                // The broadcast is over, so the next one gets its own attempt, even when this
                // one's room is still ending.
                i.attempted = false;
            }
        }
        let saved = self.inner.lock().await.saved.clone();
        if let Some(pending) = &saved.pending {
            let have_room = self.inner.lock().await.room.is_some();
            if have_room
                && active
                && config
                    .as_ref()
                    .is_some_and(|(id, _)| *id == pending.destination)
            {
                return;
            }
            if let Some(id) = &pending.id {
                let mut i = self.inner.lock().await;
                i.room = None;
                let now = tokio::time::Instant::now();
                let (confirmed, attempts) = match i.end {
                    EndProgress::Blocked => return,
                    EndProgress::Retry { after, .. } | EndProgress::Confirmed { after }
                        if now < after =>
                    {
                        return
                    }
                    EndProgress::Retry { attempts, .. } => (false, attempts + 1),
                    EndProgress::Confirmed { .. } => (true, 0),
                    EndProgress::Ready => (false, 1),
                };
                i.phase = "ending";
                drop(i);
                let result = if confirmed {
                    Ok(())
                } else {
                    self.client.end(&saved.token, id).await
                };
                match result {
                    Ok(()) => {
                        let mut next = saved.clone();
                        next.pending = None;
                        match self.save(next.clone()).await {
                            Ok(()) => {
                                let mut i = self.inner.lock().await;
                                i.saved = next;
                                // A room that opened but could not be used was ended here; say
                                // why TikTok is off until the next broadcast tries again.
                                i.phase = if i.attempted && i.start_error.is_some() {
                                    "error"
                                } else {
                                    "ready"
                                };
                                i.error = i.start_error.clone();
                                i.end = EndProgress::Ready;
                            }
                            Err(e) => {
                                let mut i = self.inner.lock().await;
                                i.error = Some(e);
                                i.end = EndProgress::Confirmed {
                                    after: tokio::time::Instant::now() + Duration::from_secs(15),
                                };
                            }
                        }
                    }
                    Err(e) => {
                        let mut i = self.inner.lock().await;
                        i.error = Some(format!("{e} {RECOVERY}"));
                        i.end = if e.retryable && attempts < 3 {
                            EndProgress::Retry {
                                attempts,
                                after: tokio::time::Instant::now() + Duration::from_secs(15),
                            }
                        } else {
                            EndProgress::Blocked
                        };
                    }
                }
            } else {
                self.inner.lock().await.error = Some(RECOVERY.into());
            }
            return;
        }
        if !active {
            self.inner.lock().await.phase = "ready";
            return;
        }
        let Some((destination, settings)) = config else {
            return;
        };
        if !ready {
            return;
        }
        {
            let mut i = self.inner.lock().await;
            if i.attempted {
                return;
            }
            i.attempted = true;
            i.phase = "preparing";
            i.error = None;
            i.start_error = None;
        }
        let result = async {
            settings.validate()?;
            if saved.token.is_empty() {
                return Err("Connect Streamlabs for automatic TikTok keys.".into());
            }
            let account = self.client.info(&saved.token).await?;
            if account.access != Access::SignInAgain && account.username != saved.username {
                return Err("The Streamlabs account changed. Reconnect before going live.".into());
            }
            self.inner.lock().await.can_be_live = account.access.can_be_live();
            if let Some(error) = account.access.error() {
                return Err(error.into());
            }
            let mut next = saved.clone();
            next.pending = Some(Pending {
                destination: destination.into(),
                id: None,
            });
            self.save(next.clone()).await?;
            self.inner.lock().await.saved = next.clone();
            let (id, started) = match self.client.start(&next.token, &settings).await {
                Ok(started) => started,
                Err(e) if e.refused => {
                    // A definite refusal created no room, so there is nothing to recover.
                    next.pending = None;
                    self.save(next.clone()).await?;
                    self.inner.lock().await.saved = next;
                    return Err(e.into());
                }
                Err(e) => return Err(e.into()),
            };
            next.pending.as_mut().unwrap().id = Some(id);
            self.inner.lock().await.saved = next.clone();
            self.save(next).await?;
            let (url, key, encrypted) = Client::ingest(started)?;
            let mut i = self.inner.lock().await;
            i.room = Some(Room {
                destination: destination.into(),
                url,
                key,
                encrypted,
            });
            i.phase = "publishing";
            Ok::<_, String>(())
        }
        .await;
        if let Err(e) = result {
            let mut i = self.inner.lock().await;
            i.start_error = Some(e.clone());
            i.error = Some(e);
            i.phase = "error";
        }
    }
}

// unit: TikTok login flow faked; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests;
