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

pub(super) const TOKEN_ACCOUNT: &str = "audience-dock-token-v1";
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
    /// The viewers dock: the same token on its own waiting page.
    pub(crate) viewers_link: String,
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
    delay_secs: Arc<AtomicI64>,
}

impl Web {
    /// The token lock is held only for the check: a slow image must not hold up a new link.
    async fn authorised(&self, headers: &HeaderMap, query: &QueryToken) -> bool {
        self.token
            .read()
            .await
            .as_deref()
            .is_some_and(|token| crate::loopback::guard(headers, query.token.as_deref(), token))
    }
}

pub(super) struct Dock {
    pub(super) language: crate::language::Language,
    store: Arc<dyn TokenStore>,
    token: Arc<RwLock<Option<String>>>,
    session: String,
    error: StdMutex<Option<String>>,
    look: Arc<RwLock<&'static str>>,
    delay_secs: Arc<AtomicI64>,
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
                return Err(
                    "The saved dock link is invalid. Make a new link in Chat, under Dock.".into(),
                );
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
            delay_secs: Arc::new(AtomicI64::new(0)),
            runtime: Mutex::new(None),
            rotation: Mutex::new(()),
            waiting_path: StdMutex::new(None),
            bound_port: AtomicU16::new(0),
        }
    }

    /// Write the chat dock's waiting shell at `path` and the viewers dock's beside it. OBS
    /// loads these files; each frames its page from Mora once Mora answers.
    pub fn write_waiting_page(&self, path: &Path) -> Result<(), String> {
        std::fs::create_dir_all(path.parent().ok_or("Could not locate Mora app data.")?)
            .map_err(|_| "Could not create Mora app data for the dock.")?;
        let ports = serde_json::to_string(&match self.bound_port.load(Ordering::Acquire) {
            0 => vec![],
            port => vec![port],
        })
        .map_err(|_| "Could not form dock ports.")?;
        // The shell shows before the dock loads, so it wears the same look. A write racing
        // a look change keeps dark; set_look rewrites the page once it has the new look.
        let look = self.look.try_read().map(|look| *look).unwrap_or("dark");
        for (file, name, route, waiting) in [
            (
                path.to_owned(),
                "Mora chat",
                "/dock",
                "Open Mora and your chats appear here.",
            ),
            (
                viewers_path(path),
                "Mora viewers",
                "/viewers",
                "Open Mora and your viewer counts appear here.",
            ),
        ] {
            let page = self
                .language
                .page(include_str!(concat!(env!("OUT_DIR"), "/waiting.html")))
                .replace("__GEIST_FONT__", font_url())
                .replace("__DOCK_LOOK__", look)
                .replace("__DOCK_NAME__", name)
                .replace("__DOCK_ROUTE__", route)
                .replace("__DOCK_WAITING__", waiting)
                .replace("__DOCK_PORTS__", &ports);
            // OBS may load the page at any moment, so it is swapped in whole; where Windows
            // refuses the swap (OBS has it open), writing in place still works.
            crate::files::atomic_replace(&file, page.as_bytes())
                .or_else(|_| std::fs::write(&file, page))
                .map_err(|_| "Could not save the dock waiting page.")?;
        }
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
            delay_secs: self.delay_secs.clone(),
        });
        let router = axum::Router::new()
            .route("/dock", get(page))
            .route("/state", get(state))
            .route("/viewers", get(viewers_page))
            .route("/viewers/state", get(viewers_state))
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
        let link = |file: &Path| -> Result<String, String> {
            let mut url =
                reqwest::Url::from_file_path(file).map_err(|_| "Could not form the dock link.")?;
            url.query_pairs_mut().append_pair("token", &token);
            Ok(url.into())
        };
        Ok(DockInfo {
            link: link(&path)?,
            viewers_link: link(&viewers_path(&path))?,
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
        let look = match look {
            "dark" => "dark",
            "light" => "light",
            _ => return Err("Choose Dark or Light for the dock.".into()),
        };
        let changed = std::mem::replace(&mut *self.look.write().await, look) != look;
        let path = self
            .waiting_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(path) = path.filter(|_| changed) {
            // The look is already applied to the live dock; a stale shell only costs the
            // colour of the waiting message until Mora next writes it.
            if let Err(error) = self.write_waiting_page(&path) {
                tracing::warn!(%error, "dock waiting page keeps its previous look");
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn look(&self) -> &'static str {
        *self.look.read().await
    }

    pub fn set_delay_ms(&self, value: i64) {
        // The delay badge's margin: a steady delay near a half second must not flash the pill.
        let value = value.max(0);
        let shown = self.delay_secs.load(Ordering::Relaxed);
        if value == 0 || (value - shown * 1000).abs() >= 650 {
            self.delay_secs
                .store(value.saturating_add(500) / 1000, Ordering::Relaxed);
        }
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
fn viewers_page_html() -> &'static str {
    include_str!(concat!(env!("OUT_DIR"), "/viewers.html"))
}
/// The viewers dock's waiting shell sits beside the chat dock's.
fn viewers_path(chat: &Path) -> PathBuf {
    chat.with_file_name("viewers.html")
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
    guarded_page(&web, &headers_in, &q, dock_page()).await
}
async fn viewers_page(
    State(web): State<Arc<Web>>,
    headers_in: HeaderMap,
    Query(q): Query<QueryToken>,
) -> Response {
    guarded_page(&web, &headers_in, &q, viewers_page_html()).await
}
/// A dock page for its token, or the expired page in the dock's look.
async fn guarded_page(
    web: &Web,
    headers_in: &HeaderMap,
    q: &QueryToken,
    html: &'static str,
) -> Response {
    if !crate::loopback::request_origin_ok(headers_in) {
        return crate::loopback::forbidden();
    }
    let token = web.token.read().await;
    if !q.token.as_deref().is_some_and(|t| {
        token
            .as_deref()
            .is_some_and(|v| crate::loopback::ct_eq(t, v))
    }) {
        let look = *web.look.read().await;
        return (
            StatusCode::FORBIDDEN,
            headers(),
            web.language
                .page(expired_page())
                .replace("__DOCK_LOOK__", look),
        )
            .into_response();
    }
    (headers(), web.language.page(html)).into_response()
}

async fn state(
    State(web): State<Arc<Web>>,
    headers_in: HeaderMap,
    Query(q): Query<QueryToken>,
) -> Response {
    if !web.authorised(&headers_in, &q).await {
        return crate::loopback::forbidden();
    }
    let feed = web.feed.lock().await;
    let update = feed.update(q.after, LIMIT, "dock");
    // The page inside OBS gets what it draws and nothing else the panel knows.
    let settings = &update.settings;
    let shown = serde_json::json!({
        "providers": update.providers, "messages": update.messages, "retained": update.retained,
        "cursor": update.cursor, "identity_revision": update.identity_revision,
        "name_style": update.name_style, "hidden_dock": update.hidden_dock,
        "settings": {"dock_text": settings.dock_text, "highlight_name": settings.highlight_name,
            "highlight_words": settings.highlight_words, "emote_providers": settings.emote_providers},
    });
    let look = *web.look.read().await;
    let delay_secs = web.delay_secs.load(Ordering::Relaxed);
    let body =
        serde_json::json!({"feed":shown,"look":look,"delay_secs":delay_secs,"session":web.session.as_str()})
            .to_string();
    (crate::loopback::json_headers(), body).into_response()
}
/// The viewers dock's state: each platform Mora streams to and what it last reported.
async fn viewers_state(
    State(web): State<Arc<Web>>,
    headers_in: HeaderMap,
    Query(q): Query<QueryToken>,
) -> Response {
    if !web.authorised(&headers_in, &q).await {
        return crate::loopback::forbidden();
    }
    let feed = web.feed.lock().await;
    // The platforms Mora streams to (outputs, not chats); each one's chat names
    // the channel whose viewers are read.
    let platforms: Vec<_> = feed
        .snapshot
        .providers
        .iter()
        .zip(feed.shown_viewers())
        .zip(feed.air.dropped)
        .filter(|((p, _), _)| feed.stream_outputs.contains(&p.source))
        .map(|((p, v), dropped)| {
            if p.channel.is_none() || matches!(p.state, "disabled" | "disconnected") {
                serde_json::json!({"source":p.source,"state":"no_chat","live":null,"count":null,"dropped":dropped})
            } else {
                serde_json::json!({"source":p.source,"state":p.state,"live":v.live,"count":v.count,"uncounted":v.uncounted(),"dropped":dropped})
            }
        })
        .collect();
    let show = feed.settings.viewers_show.as_deref().unwrap_or("both");
    // Elapsed at this response, so the page's clock needs no shared wall time.
    let uptime_ms = feed
        .air
        .since
        .map(|since| since.elapsed().as_millis() as u64);
    let body = serde_json::json!({"platforms":platforms,"show":show,"text":feed.settings.dock_text,"uptime_ms":uptime_ms,"look":*web.look.read().await})
        .to_string();
    (crate::loopback::json_headers(), body).into_response()
}
async fn emote(
    State(web): State<Arc<Web>>,
    AxumPath(key): AxumPath<String>,
    headers_in: HeaderMap,
    Query(q): Query<QueryToken>,
) -> Response {
    if !web.authorised(&headers_in, &q).await {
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
    async fn waiting_page_wears_the_dock_look_and_follows_a_change() {
        let dock = Dock::new(Arc::new(MemoryStore::default()));
        let path = std::env::temp_dir()
            .join(format!(
                "mora-waiting-look-{}",
                streamshift_relay::gen_publish_token()
            ))
            .join("dock.html");
        dock.write_waiting_page(&path).unwrap();
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(page.contains(r#"<body data-look="dark">"#) && !page.contains("__DOCK_LOOK__"));
        assert!(page.contains("<title>Mora chat</title>") && page.contains("}/dock?`"));
        let viewers = std::fs::read_to_string(viewers_path(&path)).unwrap();
        assert!(viewers.contains("<title>Mora viewers</title>") && viewers.contains("}/viewers?`"));
        assert!(!viewers.contains("__DOCK_"), "every placeholder is filled");
        let info = dock.info().await.unwrap();
        assert!(info.viewers_link.contains("viewers.html?token="));
        assert_eq!(
            info.viewers_link.split_once('?').unwrap().1,
            info.link.split_once('?').unwrap().1
        );
        dock.set_look("light").await.unwrap();
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(
            page.contains(r#"<body data-look="light">"#),
            "the shell kept the old look"
        );
        let viewers = std::fs::read_to_string(viewers_path(&path)).unwrap();
        assert!(viewers.contains(r#"<body data-look="light">"#));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
    #[tokio::test]
    async fn token_survives_restart_and_rotation_revokes_old_link_on_both_routes() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let store = Arc::new(MemoryStore::default());
        let first = Dock::new(store.clone());
        let path = std::env::temp_dir()
            .join(format!(
                "mora-waiting-{}",
                streamshift_relay::gen_publish_token()
            ))
            .join("dock.html");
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
            viewers: Default::default(),
            youtube_video: None,
            air: Default::default(),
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
        // A steady delay wobbling around a half second keeps its number; a real change shows.
        for (ms, shown) in [
            (30_480, 30),
            (30_560, 30),
            (30_700, 31),
            (30_440, 31),
            (0, 0),
        ] {
            next.set_delay_ms(ms);
            assert_eq!(next.delay_secs.load(Ordering::Relaxed), shown, "{ms} ms");
        }
        assert_eq!(view["feed"]["providers"][0]["channel"], "mora_fixture");
        assert!(view["feed"]["settings"]["dock_text"].is_string());
        assert!(
            view["feed"]["stream_policy"].is_null() && view["feed"]["emote_status"].is_null(),
            "the page in OBS gets only what it draws"
        );
        // The viewers dock shares the token: its page, then each chat's platform and count.
        let viewers_page = client
            .get(format!("http://127.0.0.1:{port}/viewers?token={old_token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(viewers_page.status(), 200);
        assert!(viewers_page
            .text()
            .await
            .unwrap()
            .contains("/viewers/state"));
        let viewers_state = format!("http://127.0.0.1:{port}/viewers/state?token={old_token}");
        {
            let mut current = feed.lock().await;
            current.set_viewers(0, true, Some(842));
            current.air = super::super::Air {
                since: std::time::Instant::now().checked_sub(std::time::Duration::from_secs(65)),
                dropped: [true, false, false, false],
            };
            current.snapshot.providers[3].channel = Some("kick_fixture".into());
            current.snapshot.providers[3].state = "connected";
            current.stream_outputs = vec!["twitch", "youtube", "custom"];
        }
        let viewers: serde_json::Value = client
            .get(&viewers_state)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            viewers["platforms"],
            serde_json::json!([
                {"source":"twitch","state":"connected","live":true,"count":842,"uncounted":false,"dropped":true},
                {"source":"youtube","state":"no_chat","live":null,"count":null,"dropped":false}
            ]),
            "the dock follows the outputs: a chat with no output is left out, an output with no chat says so"
        );
        let uptime = viewers["uptime_ms"].as_u64().unwrap();
        assert!(
            (65_000..70_000).contains(&uptime),
            "uptime is Mora's on-air time: {uptime}"
        );
        assert_eq!(viewers["show"], "both");
        assert_eq!(viewers["text"], "M");
        assert_eq!(
            client
                .get(format!("http://127.0.0.1:{port}/viewers/state?token=wrong"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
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
        assert_eq!(
            client.get(&viewers_state).send().await.unwrap().status(),
            403
        );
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
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn saved_waiting_page_contains_no_token_or_chat_data() {
        let dock = Dock::new(Arc::new(MemoryStore::default()));
        let path = std::env::temp_dir()
            .join(format!(
                "mora-waiting-{}",
                streamshift_relay::gen_publish_token()
            ))
            .join("dock.html");
        dock.write_waiting_page(&path).unwrap();
        let bytes = std::fs::read_to_string(&path).unwrap();
        let token = dock.token().await.unwrap();
        assert!(!bytes.contains(&token) && !bytes.contains("SENTINEL_CHAT_TEXT"));
        assert!(bytes.contains("Waiting for Mora"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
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
        let path = std::env::temp_dir()
            .join(format!(
                "mora-waiting-{}",
                streamshift_relay::gen_publish_token()
            ))
            .join("dock.html");
        dock.write_waiting_page(&path).unwrap();
        assert!(dock.info().await.is_err());
        assert_eq!(store.load().unwrap().as_deref(), Some("damaged"));
        let new = dock.rotate().await.unwrap();
        assert!(new.link.contains("token=ss-"));
        assert_ne!(store.load().unwrap().as_deref(), Some("damaged"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
    #[tokio::test]
    async fn fallback_waiting_page_only_targets_the_bound_port() {
        let foreign = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let foreign_port = foreign.local_addr().unwrap().port();
        let dock = Dock::new(Arc::new(MemoryStore::default()));
        let path = std::env::temp_dir()
            .join(format!(
                "mora-waiting-{}",
                streamshift_relay::gen_publish_token()
            ))
            .join("dock.html");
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
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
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
        let path = std::env::temp_dir()
            .join(format!(
                "mora-rotation-{}",
                streamshift_relay::gen_publish_token()
            ))
            .join("dock.html");
        dock.write_waiting_page(&path).unwrap();
        let (first, second) = tokio::join!(dock.rotate(), dock.rotate());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        first.unwrap();
        second.unwrap();
        assert_eq!(store.load().unwrap(), dock.token().await);
        assert!(!store.overlapped.load(Ordering::SeqCst));
    }
}
