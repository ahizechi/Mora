//! Persistent, read-only OBS chat dock. No stream keys or relay state enter this module.
use super::{Feed, LIMIT};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU16, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, RwLock};

const TOKEN_ACCOUNT: &str = "audience-dock-token-v1";
fn ports() -> [u16; 3] {
    let base = crate::flavour::config().chat_port;
    [base, base + 1, base + 2]
}

pub(super) trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, token: &str) -> Result<(), String>;
}

/// A token in Windows Credential Manager under the given account name.
pub(super) struct CredentialStore(pub &'static str);
/// The private dock's token.
pub(super) const DOCK_TOKEN: CredentialStore = CredentialStore(TOKEN_ACCOUNT);
impl TokenStore for CredentialStore {
    fn load(&self) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(crate::flavour::APP_NAME, self.0)
            .map_err(|_| "Could not open Windows Credential Manager.")?;
        match entry.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => {
                Err("Could not read a saved Mora link from Windows Credential Manager.".into())
            }
        }
    }
    fn save(&self, token: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(crate::flavour::APP_NAME, self.0)
            .map_err(|_| "Could not open Windows Credential Manager.")?;
        entry
            .set_password(token)
            .map_err(|_| "Could not save a Mora link in Windows Credential Manager.".into())
    }
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct MemoryStore(pub std::sync::Mutex<Option<String>>);
#[cfg(test)]
impl TokenStore for MemoryStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, token: &str) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(token.into());
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct DockInfo {
    pub(crate) link: String,
    pub(crate) look: &'static str,
    pub(crate) port: Option<u16>,
}

struct Runtime {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

struct Web {
    language: crate::language::Language,
    token: Arc<RwLock<Option<String>>>,
    session: String,
    feed: Arc<Mutex<Feed>>,
    look: Arc<RwLock<&'static str>>,
    delay_ms: Arc<AtomicI64>,
}

pub(super) struct Dock {
    pub(super) language: crate::language::Language,
    store: Arc<dyn TokenStore>,
    token: Arc<RwLock<Option<String>>>,
    session: String,
    error: StdMutex<Option<String>>,
    look: Arc<RwLock<&'static str>>,
    delay_ms: Arc<AtomicI64>,
    runtime: Mutex<Option<Runtime>>,
    rotation: Mutex<()>,
    waiting_path: StdMutex<Option<PathBuf>>,
    bound_port: AtomicU16,
}

impl Dock {
    pub fn new(store: Arc<dyn TokenStore>) -> Self {
        let prepared = store.load().and_then(|saved| {
            if let Some(token) = saved {
                if token.starts_with("ss-")
                    && token.len() == 35
                    && token[3..].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Ok(token);
                }
                return Err("The saved dock link is invalid. Make a new link in Overlays.".into());
            }
            let token = streamshift_relay::gen_publish_token();
            store.save(&token)?;
            Ok(token)
        });
        let (token, error) = match prepared {
            Ok(token) => (Some(token), None),
            Err(error) => (None, Some(error)),
        };
        Self {
            language: Default::default(),
            store,
            token: Arc::new(RwLock::new(token)),
            session: streamshift_relay::gen_publish_token(),
            error: StdMutex::new(error),
            look: Arc::new(RwLock::new("dark")),
            delay_ms: Arc::new(AtomicI64::new(0)),
            runtime: Mutex::new(None),
            rotation: Mutex::new(()),
            waiting_path: StdMutex::new(None),
            bound_port: AtomicU16::new(0),
        }
    }

    pub fn write_waiting_page(&self, path: &Path) -> Result<(), String> {
        std::fs::create_dir_all(path.parent().ok_or("Could not locate Mora app data.")?)
            .map_err(|_| "Could not create Mora app data for the dock.")?;
        let waiting = self
            .language
            .page(include_str!(concat!(env!("OUT_DIR"), "/waiting.html")))
            .replace("__GEIST_FONT__", font_url())
            .replace(
                "__DOCK_PORTS__",
                &serde_json::to_string(&match self.bound_port.load(Ordering::Acquire) {
                    0 => vec![],
                    port => vec![port],
                })
                .map_err(|_| "Could not form dock ports.")?,
            );
        std::fs::write(path, waiting).map_err(|_| "Could not save the dock waiting page.")?;
        *self.waiting_path.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.to_owned());
        Ok(())
    }

    pub async fn start(&self, feed: Arc<Mutex<Feed>>) -> Result<(), String> {
        self.start_on(feed, &ports()).await
    }

    async fn start_on(&self, feed: Arc<Mutex<Feed>>, ports: &[u16]) -> Result<(), String> {
        if let Some(error) = self.error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Err(error);
        }
        let mut runtime = self.runtime.lock().await;
        if runtime.is_some() {
            return Ok(());
        }
        let mut listener = None;
        for port in ports {
            if let Ok(bound) = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, *port)).await {
                listener = Some(bound);
                break;
            }
        }
        let listener =
            listener.ok_or("Mora's dock ports are in use. Close the other app and try again.")?;
        let port = listener
            .local_addr()
            .map_err(|_| "Could not read the dock port.")?
            .port();
        self.bound_port.store(port, Ordering::Release);
        let path = self
            .waiting_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(path) = path {
            self.write_waiting_page(&path)?;
        }
        let web = Arc::new(Web {
            language: self.language,
            token: self.token.clone(),
            session: self.session.clone(),
            feed,
            look: self.look.clone(),
            delay_ms: self.delay_ms.clone(),
        });
        let router = axum::Router::new()
            .route("/dock", get(page))
            .route("/state", get(state))
            .route("/e/{key}", get(emote))
            .fallback(crate::loopback::not_found)
            .with_state(web);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        *runtime = Some(Runtime { port, task });
        Ok(())
    }

    pub async fn stop(&self) {
        if let Some(runtime) = self.runtime.lock().await.take() {
            runtime.task.abort();
            let _ = runtime.task.await;
        }
        self.bound_port.store(0, Ordering::Relaxed);
    }
    pub async fn info(&self) -> Result<DockInfo, String> {
        if let Some(error) = self.error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Err(error);
        }
        let path = self
            .waiting_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or("The dock waiting page is unavailable. Restart Mora.")?;
        let token = self
            .token
            .read()
            .await
            .clone()
            .ok_or("The dock link is unavailable.")?;
        let mut url =
            reqwest::Url::from_file_path(path).map_err(|_| "Could not form the dock link.")?;
        url.query_pairs_mut().append_pair("token", &token);
        Ok(DockInfo {
            link: url.into(),
            look: *self.look.read().await,
            port: self.runtime.lock().await.as_ref().map(|r| r.port),
        })
    }

    pub async fn rotate(&self) -> Result<DockInfo, String> {
        let _rotation = self.rotation.lock().await;
        if self
            .waiting_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
        {
            return Err("The dock waiting page is unavailable. Restart Mora.".into());
        }
        let token = streamshift_relay::gen_publish_token();
        let store = self.store.clone();
        let saved = token.clone();
        tokio::task::spawn_blocking(move || store.save(&saved))
            .await
            .map_err(|_| "Could not save the new dock link.")??;
        *self.token.write().await = Some(token);
        *self.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.info().await
    }

    pub async fn set_look(&self, look: &str) -> Result<(), String> {
        *self.look.write().await = match look {
            "dark" => "dark",
            "light" => "light",
            _ => return Err("Choose Dark or Light for the dock.".into()),
        };
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn look(&self) -> &'static str {
        *self.look.read().await
    }

    pub fn set_delay_ms(&self, value: i64) {
        self.delay_ms.store(value.max(0), Ordering::Relaxed);
    }
    pub async fn token(&self) -> Option<String> {
        self.token.read().await.clone()
    }

    #[cfg(test)]
    pub async fn test_port(&self) -> Option<u16> {
        self.runtime.lock().await.as_ref().map(|r| r.port)
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        if let Ok(runtime) = self.runtime.try_lock() {
            if let Some(runtime) = runtime.as_ref() {
                runtime.task.abort();
            }
        }
    }
}

fn headers() -> [(axum::http::HeaderName, &'static str); 4] {
    let mut headers = crate::loopback::html_headers();
    headers[3].1 = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; font-src data:; img-src 'self' data:";
    headers
}

fn font_url() -> &'static str {
    include_str!(concat!(env!("OUT_DIR"), "/geist-url.txt"))
}
fn dock_page() -> &'static str {
    include_str!(concat!(env!("OUT_DIR"), "/dock.html"))
}
fn expired_page() -> &'static str {
    include_str!(concat!(env!("OUT_DIR"), "/expired.html"))
}

#[derive(Deserialize)]
struct QueryToken {
    token: Option<String>,
    after: Option<u64>,
}

async fn page(
    State(web): State<Arc<Web>>,
    headers_in: HeaderMap,
    Query(q): Query<QueryToken>,
) -> Response {
    if !crate::loopback::request_origin_ok(&headers_in) {
        return crate::loopback::forbidden();
    }
    let token = web.token.read().await;
    if !q.token.as_deref().is_some_and(|t| {
        token
            .as_deref()
            .is_some_and(|v| crate::loopback::ct_eq(t, v))
    }) {
        return (
            StatusCode::FORBIDDEN,
            headers(),
            web.language.page(expired_page()),
        )
            .into_response();
    }
    (headers(), web.language.page(dock_page())).into_response()
}

async fn state(
    State(web): State<Arc<Web>>,
    headers_in: HeaderMap,
    Query(q): Query<QueryToken>,
) -> Response {
    let token = web.token.read().await;
    if !q.token.as_deref().is_some_and(|t| {
        token
            .as_deref()
            .is_some_and(|v| crate::loopback::guard(&headers_in, Some(t), v))
    }) {
        return crate::loopback::forbidden();
    }
    let feed = web.feed.lock().await;
    let update = feed.update(q.after, LIMIT, "dock");
    let channels: Vec<String> = feed
        .snapshot
        .providers
        .iter()
        .filter_map(|p| p.channel.clone())
        .collect();
    let look = *web.look.read().await;
    let delay_secs = web.delay_ms.load(Ordering::Relaxed).saturating_add(500) / 1000;
    let body =
        serde_json::json!({"feed":update,"look":look,"delay_secs":delay_secs,"channels":channels,"session":web.session.as_str()})
            .to_string();
    (crate::loopback::json_headers(), body).into_response()
}
async fn emote(
    State(web): State<Arc<Web>>,
    AxumPath(key): AxumPath<String>,
    headers_in: HeaderMap,
    Query(q): Query<QueryToken>,
) -> Response {
    let token = web.token.read().await;
    if !q.token.as_deref().is_some_and(|t| {
        token
            .as_deref()
            .is_some_and(|v| crate::loopback::guard(&headers_in, Some(t), v))
    }) {
        return crate::loopback::forbidden();
    }
    match super::image_for(&web.feed, &key).await {
        Some((mime, bytes)) => (
            [
                (axum::http::header::CONTENT_TYPE, mime),
                (axum::http::header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

// unit: dock token storage and port conflicts injected; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn token_survives_restart_and_rotation_revokes_old_link_on_both_routes() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let store = Arc::new(MemoryStore::default());
        let first = Dock::new(store.clone());
        let path = std::env::temp_dir().join(format!(
            "mora-waiting-{}.html",
            streamshift_relay::gen_publish_token()
        ));
        first.write_waiting_page(&path).unwrap();
        let old = first.info().await.unwrap().link;
        let next = Dock::new(store.clone());
        next.write_waiting_page(&path).unwrap();
        assert_eq!(next.info().await.unwrap().link, old);
        let feed = Arc::new(Mutex::new(Feed {
            broadcast_starts: tokio::sync::watch::channel(0).0,
            youtube_follow_channel: false,
            snapshot: super::super::Snapshot {
                providers: super::super::SOURCES.map(super::super::Provider::idle),
                messages: std::collections::VecDeque::new(),
            },
            kick_art: Vec::new(),
            twitch_art: Default::default(),
            twitch_sign_in_generation: 0,
            twitch_badge_status: String::new(),
            settings_error: None,
            name_style: "platform",
            bubble_look: "dark",
            identity_revision: 0,
            seq: 0,
            seen: std::array::from_fn(|_| std::collections::VecDeque::new()),
            skipped_events: [0; 4],
            unknown_events: [0; 4],
            tiktok_last_issue: None,
            gift_batches: std::collections::VecDeque::new(),
            stream_outputs: Vec::new(),
            settings: super::super::settings::ChatSettings::default(),
            emotes: super::super::emotes::Registry::new(),
            emote_ids: Default::default(),
            emote_generation: [0; 4],
            summary: Default::default(),
        }));
        next.start_on(feed.clone(), &[0]).await.unwrap();
        let port = next.test_port().await.unwrap();
        let old_token = reqwest::Url::parse(&old)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "token")
            .unwrap()
            .1
            .to_string();
        let client = reqwest::Client::new();
        let dock = format!("http://127.0.0.1:{port}/dock?token={old_token}");
        let state = format!("http://127.0.0.1:{port}/state?token={old_token}");
        let page = client.get(&dock).send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert!(!page.headers().contains_key("access-control-allow-origin"));
        assert!(page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("default-src 'none'"));
        assert_eq!(client.get(&state).send().await.unwrap().status(), 200);
        let image = format!("http://127.0.0.1:{port}/e/ss-{}", "0".repeat(32));
        assert_eq!(
            client
                .get(format!("{image}?token=wrong"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            client
                .get(format!("{image}?token={old_token}"))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        {
            let mut current = feed.lock().await;
            current.snapshot.providers[0].channel = Some("mora_fixture".into());
            current.snapshot.providers[0].state = "connected";
            for i in 0..230 {
                current.push(
                    "twitch",
                    &i.to_string(),
                    "reader",
                    "Viewer",
                    "SENTINEL_CHAT_TEXT",
                );
            }
        }
        next.set_delay_ms(30_000);
        let view: serde_json::Value = client
            .get(&state)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(view["feed"]["messages"].as_array().unwrap().len(), 200);
        assert_eq!(view["delay_secs"], 30);
        assert_eq!(view["channels"][0], "mora_fixture");
        let fresh = next.rotate().await.unwrap().link;
        assert_ne!(fresh, old);
        let replaced = client.get(&dock).send().await.unwrap();
        assert_eq!(replaced.status(), 403);
        assert!(replaced
            .text()
            .await
            .unwrap()
            .contains("This dock link was replaced"));
        assert_eq!(client.get(&state).send().await.unwrap().status(), 403);
        let new_token = reqwest::Url::parse(&fresh)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "token")
            .unwrap()
            .1
            .to_string();
        assert_eq!(
            client
                .get(format!("http://127.0.0.1:{port}/dock?token={new_token}"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            client
                .get(format!("http://127.0.0.1:{port}/state?token={new_token}"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let valid_dock = format!("http://127.0.0.1:{port}/dock?token={new_token}");
        let valid_state = format!("http://127.0.0.1:{port}/state?token={new_token}");
        for route in [&valid_dock, &valid_state] {
            assert_eq!(
                client
                    .get(route)
                    .header("Host", "foreign.example")
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
        }
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn saved_waiting_page_contains_no_token_or_chat_data() {
        let dock = Dock::new(Arc::new(MemoryStore::default()));
        let path = std::env::temp_dir().join(format!(
            "mora-waiting-{}.html",
            streamshift_relay::gen_publish_token()
        ));
        dock.write_waiting_page(&path).unwrap();
        let bytes = std::fs::read_to_string(&path).unwrap();
        let token = dock.token().await.unwrap();
        assert!(!bytes.contains(&token) && !bytes.contains("SENTINEL_CHAT_TEXT"));
        assert!(bytes.contains("Waiting for Mora"));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn a_busy_primary_port_uses_the_next_loopback_port() {
        let occupied = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let first_port = occupied.local_addr().unwrap().port();
        let service = super::super::Service::new();
        service
            .dock
            .start_on(service.feed.clone(), &[first_port, 0])
            .await
            .unwrap();
        assert_ne!(service.dock.test_port().await, Some(first_port));
    }

    #[tokio::test]
    async fn separate_mora_processes_report_different_dock_sessions() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let first = super::super::Service::new();
        let second = super::super::Service::new();
        first.dock.start_on(first.feed.clone(), &[0]).await.unwrap();
        second
            .dock
            .start_on(second.feed.clone(), &[0])
            .await
            .unwrap();
        let client = reqwest::Client::new();
        let mut sessions = Vec::new();
        for service in [&first, &second] {
            let port = service.dock.test_port().await.unwrap();
            let token = service.dock.token().await.unwrap();
            let state: serde_json::Value = client
                .get(format!("http://127.0.0.1:{port}/state?token={token}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            sessions.push(state["session"].as_str().unwrap().to_owned());
        }
        assert_ne!(sessions[0], sessions[1]);
    }

    #[tokio::test]
    async fn an_invalid_saved_token_is_not_silently_replaced() {
        let store = Arc::new(MemoryStore(std::sync::Mutex::new(Some("damaged".into()))));
        let dock = Dock::new(store.clone());
        let path = std::env::temp_dir().join(format!(
            "mora-waiting-{}.html",
            streamshift_relay::gen_publish_token()
        ));
        dock.write_waiting_page(&path).unwrap();
        assert!(dock.info().await.is_err());
        assert_eq!(store.load().unwrap().as_deref(), Some("damaged"));
        let new = dock.rotate().await.unwrap();
        assert!(new.link.contains("token=ss-"));
        assert_ne!(store.load().unwrap().as_deref(), Some("damaged"));
        std::fs::remove_file(path).unwrap();
    }
    #[tokio::test]
    async fn fallback_waiting_page_only_targets_the_bound_port() {
        let foreign = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let foreign_port = foreign.local_addr().unwrap().port();
        let dock = Dock::new(Arc::new(MemoryStore::default()));
        let path = std::env::temp_dir().join(format!(
            "mora-waiting-{}.html",
            streamshift_relay::gen_publish_token()
        ));
        dock.write_waiting_page(&path).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("const ports = []"));
        let service = super::super::Service::new();
        dock.start_on(service.feed.clone(), &[foreign_port, 0])
            .await
            .unwrap();
        let bound = dock.runtime.lock().await.as_ref().unwrap().port;
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(page.contains(&format!("const ports = [{bound}]")));
        assert!(!page.contains(&format!("http://127.0.0.1:{foreign_port}")));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), foreign.accept())
                .await
                .is_err()
        );
        std::fs::remove_file(path).unwrap();
    }
    #[tokio::test]
    async fn concurrent_rotations_keep_disk_and_served_token_together() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        struct Store {
            saved: StdMutex<Option<String>>,
            in_flight: AtomicUsize,
            overlapped: AtomicBool,
        }
        impl TokenStore for Store {
            fn load(&self) -> Result<Option<String>, String> {
                Ok(self.saved.lock().unwrap().clone())
            }
            fn save(&self, token: &str) -> Result<(), String> {
                if self.in_flight.fetch_add(1, Ordering::SeqCst) != 0 {
                    self.overlapped.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(std::time::Duration::from_millis(35));
                *self.saved.lock().unwrap() = Some(token.to_owned());
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }
        }
        let store = Arc::new(Store {
            saved: StdMutex::new(None),
            in_flight: AtomicUsize::new(0),
            overlapped: AtomicBool::new(false),
        });
        let dock = Dock::new(store.clone());
        let path = std::env::temp_dir().join(format!(
            "mora-rotation-{}.html",
            streamshift_relay::gen_publish_token()
        ));
        dock.write_waiting_page(&path).unwrap();
        let (first, second) = tokio::join!(dock.rotate(), dock.rotate());
        std::fs::remove_file(path).unwrap();
        first.unwrap();
        second.unwrap();
        assert_eq!(store.load().unwrap(), dock.token().await);
        assert!(!store.overlapped.load(Ordering::SeqCst));
    }
}
