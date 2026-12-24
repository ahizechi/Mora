//! Bounded emote definitions and active image requests. Remote data is untrusted.
use super::parts::{valid_native_emote_id, Part};
use futures_util::{stream, StreamExt};
use reqwest::{Client, Url};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

const IMAGE_LIMIT: usize = 512 * 1024;
/// Chat GIFs are full animations from GIPHY, which Twitch requires to be fetched unmodified.
const GIF_LIMIT: usize = 8 * 1024 * 1024;
/// One image per retained message at most; older GIFs fall back to their caption.
const GIF_DEFINITION_LIMIT: usize = 200;
const CUSTOM_DEFINITION_LIMIT: usize = 2_000;
const IMAGE_REQUEST_LIMIT: usize = 8;
// Emote status codes sent to the panel.
const OFF: &str = "off";
const UNUSED: &str = "unused";
const READY: &str = "ready";
const UNREACHABLE: &str = "unreachable";
const IMAGE_MISSING: &str = "image_missing";
/// Third-party emote providers.
pub const PROVIDERS: [&str; 3] = ["7tv", "bttv", "ffz"];
/// The providers a load could not fully reach.
pub fn unreachable(status: &BTreeMap<String, String>) -> Vec<String> {
    status
        .iter()
        .filter(|(_, state)| *state == UNREACHABLE)
        .map(|(provider, _)| provider.clone())
        .collect()
}
#[derive(Clone)]
pub struct Emote {
    pub source: String,
    pub provider: &'static str,
    pub name: String,
    pub url: Url,
    pub zero_width: bool,
    pub rank: u8,
}
#[derive(Clone)]
pub struct Asset {
    pub url: Url,
    source: String,
    provider: &'static str,
}
type Image = (&'static str, Vec<u8>);
struct InFlight {
    id: u64,
    finished: watch::Sender<Option<Option<Image>>>,
}
type Requests = Arc<Mutex<HashMap<String, InFlight>>>;
pub struct ImageRequest {
    asset: Asset,
    key: String,
    id: u64,
    requests: Requests,
    finished: watch::Sender<Option<Option<Image>>>,
    slots: Arc<tokio::sync::Semaphore>,
}
impl ImageRequest {
    pub async fn fetch<F, Fut>(&self, get: F) -> Option<Image>
    where
        F: FnOnce(Url) -> Fut,
        Fut: std::future::Future<Output = Option<Image>>,
    {
        let _slot = tokio::time::timeout(Duration::from_secs(10), self.slots.acquire())
            .await
            .ok()?
            .ok()?;
        let image = get(self.asset.url.clone()).await?;
        (image.1.len() <= image_limit(&self.asset.url)).then_some(image)
    }
    pub fn complete(&self, image: Option<Image>) {
        let _ = self.finished.send(Some(image));
    }
}
impl std::ops::Deref for ImageRequest {
    type Target = Asset;
    fn deref(&self) -> &Asset {
        &self.asset
    }
}
impl Drop for ImageRequest {
    fn drop(&mut self) {
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        if requests
            .get(&self.key)
            .is_some_and(|request| request.id == self.id)
        {
            requests.remove(&self.key);
        }
    }
}
pub enum Fetch {
    Start(ImageRequest),
    Wait(watch::Receiver<Option<Option<Image>>>),
}
type NameIndex = HashMap<(String, String), Vec<(String, &'static str, bool, u8)>>;
pub struct Registry {
    names: NameIndex,
    assets: HashMap<String, Asset>,
    custom_definitions: HashMap<(String, String), String>,
    custom_order: VecDeque<(String, String)>,
    gifs: HashMap<String, String>,
    gif_order: VecDeque<String>,
    loading: Requests,
    request_clock: u64,
    image_slots: Arc<tokio::sync::Semaphore>,
    image_http: Option<Client>,
    /// `{source}.{provider}` → one of the status codes below; the panel owns the words.
    pub status: BTreeMap<String, String>,
}
impl Registry {
    pub fn replace_kick_badges(&mut self, definitions: Vec<(u16, Url)>) -> Vec<super::Art> {
        let mut old = self.take_badges("kick");
        let art = definitions
            .into_iter()
            .filter(|(_, url)| kick_badge_url(url))
            .take(8)
            .map(|(months, url)| super::Art {
                months,
                image: self.badge("kick", url, &mut old),
            })
            .collect();
        self.prune_requests();
        art
    }
    /// Takes a platform's badge images out, by address.
    fn take_badges(&mut self, source: &str) -> HashMap<Url, String> {
        let mut old = HashMap::new();
        self.assets.retain(|key, asset| {
            let badge = asset.source == source && asset.provider == "badge";
            if badge {
                old.insert(asset.url.clone(), key.clone());
            }
            !badge
        });
        old
    }
    /// Adds a badge image. An address used before keeps its key, so messages already on screen
    /// keep their badges.
    fn badge(&mut self, source: &str, url: Url, old: &mut HashMap<Url, String>) -> String {
        let key = old
            .remove(&url)
            .unwrap_or_else(streamshift_relay::gen_publish_token);
        self.assets.insert(
            key.clone(),
            Asset {
                url,
                source: source.into(),
                provider: "badge",
            },
        );
        key
    }
    pub fn image_client(&mut self) -> Option<Client> {
        if self.image_http.is_none() {
            self.image_http = client();
        }
        self.image_http.clone()
    }
    pub fn replace_badges(
        &mut self,
        definitions: super::twitch_badges::Definitions,
    ) -> super::twitch_badges::Catalogue {
        let mut old = self.take_badges("twitch");
        let art = definitions
            .into_iter()
            .map(|(identity, definition)| {
                (
                    identity,
                    super::twitch_badges::Art {
                        image: self.badge("twitch", definition.url, &mut old),
                        title: definition.title,
                    },
                )
            })
            .collect();
        self.prune_requests();
        art
    }
    pub fn new() -> Self {
        Self {
            names: HashMap::new(),
            assets: HashMap::new(),
            custom_definitions: HashMap::new(),
            custom_order: VecDeque::new(),
            gifs: HashMap::new(),
            gif_order: VecDeque::new(),
            loading: Arc::default(),
            request_clock: 0,
            image_slots: Arc::new(tokio::sync::Semaphore::new(IMAGE_REQUEST_LIMIT)),
            image_http: None,
            status: BTreeMap::new(),
        }
    }
    pub fn clear_source(&mut self, source: &str) {
        self.names.retain(|(s, _), _| s != source);
        self.custom_definitions.retain(|(s, _), _| s != source);
        self.custom_order.retain(|(s, _)| s != source);
        self.assets.retain(|_, asset| asset.source != source);
        let assets = &self.assets;
        self.gifs.retain(|_, key| assets.contains_key(key));
        let gifs = &self.gifs;
        self.gif_order.retain(|url| gifs.contains_key(url));
        let prefix = format!("{source}.");
        self.status.retain(|key, _| !key.starts_with(&prefix));
        self.prune_requests();
    }
    /// What each provider last reported, dropped while a new load runs.
    pub fn forget_status(&mut self, source: &str) {
        for provider in PROVIDERS {
            self.status.remove(&format!("{source}.{provider}"));
        }
    }
    /// Swaps in a load's emotes, provider by provider. One that could not be fully reached keeps
    /// the emotes it already had.
    pub fn replace_providers(
        &mut self,
        source: &str,
        emotes: Vec<Emote>,
        status: BTreeMap<String, String>,
    ) {
        let kept: Vec<&str> = PROVIDERS
            .into_iter()
            .filter(|provider| match status.get(*provider) {
                Some(state) => {
                    state == UNREACHABLE
                        && self
                            .assets
                            .values()
                            .any(|a| a.source == source && a.provider == *provider)
                }
                None => true,
            })
            .collect();
        let replaced = |provider: &str| PROVIDERS.contains(&provider) && !kept.contains(&provider);
        self.names.retain(|(s, _), group| {
            if s == source {
                group.retain(|item| !replaced(item.1));
            }
            !group.is_empty()
        });
        self.assets
            .retain(|_, asset| asset.source != source || !replaced(asset.provider));
        self.prune_requests();
        for emote in emotes {
            if replaced(emote.provider) {
                self.add(emote);
            }
        }
        self.status.extend(
            status
                .into_iter()
                .map(|(provider, state)| (format!("{source}.{provider}"), state)),
        );
    }
    fn prune_requests(&mut self) {
        self.loading
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| self.assets.contains_key(key) || native_asset(key).is_some());
    }
    pub fn add(&mut self, emote: Emote) {
        if !allowed_url(&emote.url)
            || emote.name.is_empty()
            || emote.name.chars().count() > 80
            || emote.name.chars().any(char::is_control)
        {
            return;
        }
        let key = streamshift_relay::gen_publish_token();
        self.assets.insert(
            key.clone(),
            Asset {
                url: emote.url,
                source: emote.source.clone(),
                provider: emote.provider,
            },
        );
        let group = self.names.entry((emote.source, emote.name)).or_default();
        group.push((key, emote.provider, emote.zero_width, emote.rank));
        group.sort_by_key(|item| item.3);
    }
    fn native_key(&self, source: &str, id: &str) -> Option<String> {
        if !valid_native_emote_id(id) {
            return None;
        }
        match source {
            "twitch" => return Some(format!("nt-{id}")),
            "kick" => return Some(format!("nk-{id}")),
            _ => {}
        }
        self.custom_definitions
            .get(&(source.to_owned(), id.to_owned()))
            .cloned()
    }
    fn insert_custom(&mut self, identity: (String, String), key: String) {
        if self.custom_definitions.len() >= CUSTOM_DEFINITION_LIMIT {
            if let Some(oldest) = self.custom_order.pop_front() {
                if let Some(old_key) = self.custom_definitions.remove(&oldest) {
                    self.assets.remove(&old_key);
                    self.prune_requests();
                }
            }
        }
        self.custom_order.push_back(identity.clone());
        self.custom_definitions.insert(identity, key);
    }
    pub fn register_custom(&mut self, source: &str, id: &str, url: &str) {
        if id.is_empty()
            || id.len() > 80
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return;
        }
        let Ok(url) = Url::parse(url) else { return };
        if !allowed_url(&url) {
            return;
        }
        let identity = (source.to_owned(), id.to_owned());
        if let Some(key) = self.custom_definitions.get(&identity) {
            if let Some(asset) = self.assets.get_mut(key) {
                if asset.url != url {
                    asset.url = url;
                    self.loading
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(key);
                }
            }
            return;
        }
        let key = streamshift_relay::gen_publish_token();
        self.assets.insert(
            key.clone(),
            Asset {
                url,
                source: source.into(),
                provider: "native",
            },
        );
        self.insert_custom(identity, key);
    }
    /// The image key for a chat GIF, reusing the key of a GIF already in chat. `None` for a
    /// URL outside GIPHY's media hosts.
    fn gif_key(&mut self, source: &str, url: &str) -> Option<String> {
        if let Some(key) = self.gifs.get(url) {
            return Some(key.clone());
        }
        let parsed = Url::parse(url).ok().filter(gif_url)?;
        if self.gif_order.len() >= GIF_DEFINITION_LIMIT {
            if let Some(oldest) = self.gif_order.pop_front() {
                if let Some(old_key) = self.gifs.remove(&oldest) {
                    self.assets.remove(&old_key);
                    self.prune_requests();
                }
            }
        }
        let key = streamshift_relay::gen_publish_token();
        self.assets.insert(
            key.clone(),
            Asset {
                url: parsed,
                source: source.into(),
                provider: "gif",
            },
        );
        self.gifs.insert(url.to_owned(), key.clone());
        self.gif_order.push_back(url.to_owned());
        Some(key)
    }
    fn enabled(provider: &str, settings: &BTreeMap<String, bool>) -> bool {
        settings.get(provider).copied().unwrap_or(true)
    }
    fn resolve(
        &self,
        source: &str,
        name: &str,
        settings: &BTreeMap<String, bool>,
    ) -> Option<(String, &'static str, bool)> {
        self.names
            .get(&(source.to_owned(), name.to_owned()))?
            .iter()
            .find(|(_, provider, _, _)| Self::enabled(provider, settings))
            .map(|(key, provider, zero, _)| (key.clone(), *provider, *zero))
    }
    pub fn enrich(
        &mut self,
        source: &str,
        parts: Vec<Part>,
        settings: &BTreeMap<String, bool>,
    ) -> Vec<Part> {
        let mut result = Vec::new();
        for mut part in parts {
            if part.kind == "gif" {
                if let Some(url) = part.key.as_deref().and_then(|key| key.strip_prefix("gif:")) {
                    let url = url.to_owned();
                    part.key = self.gif_key(source, &url);
                }
                result.push(if part.key.is_some() {
                    part
                } else {
                    Part::text(part.text)
                });
                continue;
            }
            if part.kind == "emote" {
                if let Some((provider, id)) =
                    part.key.as_deref().and_then(|key| key.split_once(':'))
                {
                    part.provider = Some(provider.to_owned());
                    part.key = self.native_key(provider, id);
                }
                result.push(part);
                continue;
            }
            if part.kind != "text" {
                result.push(part);
                continue;
            }
            let mut chars = part.text.char_indices().peekable();
            let mut cursor = 0;
            while let Some((start, ch)) = chars.next() {
                if !(ch.is_alphanumeric() || ch == '_') {
                    continue;
                }
                let mut end = start + ch.len_utf8();
                while let Some((offset, next)) = chars.peek().copied() {
                    if !(next.is_alphanumeric() || next == '_') {
                        break;
                    }
                    chars.next();
                    end = offset + next.len_utf8();
                }
                let name = &part.text[start..end];
                if let Some((key, provider, zero_width)) = self.resolve(source, name, settings) {
                    if start > cursor {
                        result.push(Part::text(&part.text[cursor..start]));
                    }
                    if zero_width
                        && !result
                            .iter()
                            .rev()
                            .find(|p: &&Part| !p.text.trim().is_empty())
                            .is_some_and(|p| p.kind == "emote")
                    {
                        result.push(Part::text(name));
                    } else {
                        let mut emote = Part::emote(name, key);
                        emote.zero_width = zero_width;
                        emote.provider = Some(provider.into());
                        result.push(emote);
                    }
                    cursor = end;
                }
            }
            if cursor < part.text.len() {
                result.push(Part::text(&part.text[cursor..]));
            }
        }
        result
    }
    pub fn begin_fetch(&mut self, key: &str) -> Option<Fetch> {
        let asset = self
            .assets
            .get(key)
            .cloned()
            .or_else(|| native_asset(key))?;
        let mut loading = self.loading.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(in_flight) = loading.get(key) {
            return Some(Fetch::Wait(in_flight.finished.subscribe()));
        }
        let (finished, _) = watch::channel(None);
        self.request_clock = self.request_clock.wrapping_add(1);
        let id = self.request_clock;
        loading.insert(
            key.into(),
            InFlight {
                id,
                finished: finished.clone(),
            },
        );
        Some(Fetch::Start(ImageRequest {
            asset,
            key: key.into(),
            id,
            requests: self.loading.clone(),
            finished,
            slots: self.image_slots.clone(),
        }))
    }
    pub fn image_result(&mut self, key: &str, succeeded: bool) {
        let Some(asset) = self.assets.get(key).cloned().or_else(|| native_asset(key)) else {
            return;
        };
        if asset.provider == "gif" {
            // A failed GIF shows its caption; it says nothing about an emote provider.
            return;
        }
        let status_key = format!("{}.{}", asset.source, asset.provider);
        if succeeded {
            if self.status.get(&status_key).map(String::as_str) == Some(IMAGE_MISSING) {
                self.status.insert(status_key, READY.into());
            }
        } else {
            self.status.insert(status_key, IMAGE_MISSING.into());
        }
    }
    #[cfg(test)]
    pub fn add_test_asset(&mut self, key: &str) {
        self.assets.insert(
            key.into(),
            Asset {
                url: Url::parse("https://cdn.7tv.app/emote/test/1x.webp").unwrap(),
                source: "twitch".into(),
                provider: "7tv",
            },
        );
    }
}

pub fn valid_key(key: &str) -> bool {
    (key.starts_with("ss-") && key.len() == 35 && key[3..].bytes().all(|b| b.is_ascii_hexdigit()))
        || native_asset(key).is_some()
}
fn native_asset(key: &str) -> Option<Asset> {
    let (source, id) = if let Some(id) = key.strip_prefix("nt-") {
        ("twitch", id)
    } else {
        ("kick", key.strip_prefix("nk-")?)
    };
    if !valid_native_emote_id(id) {
        return None;
    }
    let url = match source {
        "twitch" => format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/1.0"),
        _ => format!("https://files.kick.com/emotes/{id}/fullsize"),
    };
    Some(Asset {
        url: Url::parse(&url).ok()?,
        source: source.into(),
        provider: "native",
    })
}

pub fn allowed_url(url: &Url) -> bool {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    match url.host_str() {
        Some("static-cdn.jtvnw.net") => url.path().starts_with("/emoticons/v2/") || badge_url(url),
        Some("files.kick.com") => url.path().starts_with("/emotes/") || kick_badge_url(url),
        Some("cdn.7tv.app") => url.path().starts_with("/emote/"),
        Some("cdn.betterttv.net") => url.path().starts_with("/emote/"),
        Some("cdn.frankerfacez.com") => true,
        Some("yt3.ggpht.com") => true,
        _ => false,
    }
}
/// GIPHY media for Twitch chat GIFs: `media.giphy.com`, `media0`–`media4` and `i.giphy.com`.
pub(super) fn gif_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
        && matches!(
            url.host_str(),
            Some(
                "media.giphy.com"
                    | "media0.giphy.com"
                    | "media1.giphy.com"
                    | "media2.giphy.com"
                    | "media3.giphy.com"
                    | "media4.giphy.com"
                    | "i.giphy.com"
            )
        )
}
pub(super) fn kick_badge_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("files.kick.com")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
}
pub(super) fn badge_url(url: &Url) -> bool {
    if url.scheme() != "https"
        || url.host_str() != Some("static-cdn.jtvnw.net")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(rest) = url.path().strip_prefix("/badges/v1/") else {
        return false;
    };
    let Some((uuid, size)) = rest.split_once('/') else {
        return false;
    };
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
        && matches!(size, "1" | "2" | "3")
}
pub fn validate_image(content_type: &str, bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() > GIF_LIMIT || bytes.is_empty() {
        return None;
    }
    let mime = content_type.split(';').next()?.trim().to_ascii_lowercase();
    match mime.as_str() {
        "image/png" if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => Some("image/png"),
        "image/gif" if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") => {
            Some("image/gif")
        }
        "image/webp" if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") => {
            Some("image/webp")
        }
        _ => None,
    }
}
pub async fn fetch_image_with(client: &Client, url: Url) -> Option<(&'static str, Vec<u8>)> {
    let gif = gif_url(&url);
    if !allowed_url(&url) && !gif {
        return None;
    }
    let limit = image_limit(&url);
    let mut request = client.get(url);
    if gif {
        // A few megabytes can take longer than an emote's 8 s on a slow connection.
        request = request.timeout(GIF_WAIT);
    }
    read_image_response(request.send().await.ok()?, limit).await
}
/// The longest a chat GIF download may take, and so how long a second viewer of it waits.
pub const GIF_WAIT: Duration = Duration::from_secs(20);
fn image_limit(url: &Url) -> usize {
    if gif_url(url) {
        GIF_LIMIT
    } else if badge_url(url) {
        32 * 1024
    } else if kick_badge_url(url) && !url.path().starts_with("/emotes/") {
        64 * 1024
    } else {
        IMAGE_LIMIT
    }
}
fn client() -> Option<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()
}
async fn read_image_response(
    mut response: reqwest::Response,
    limit: usize,
) -> Option<(&'static str, Vec<u8>)> {
    if !response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .to_owned();
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > limit {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let mime = validate_image(&content_type, &bytes)?;
    Some((mime, bytes))
}

/// Emote-set replies are larger than other provider bodies: a full 7TV channel set
/// (about 1,000 emotes) is roughly 2.4 MB, over the general 2 MiB cap.
const PROVIDER_JSON_LIMIT: usize = 8 * 1024 * 1024;
/// A provider's JSON reply. A 404 reads as `null`: the provider was reached and has no set
/// for this channel (most channels use only some of 7TV, BetterTTV and FrankerFaceZ).
async fn json(client: &Client, url: &str) -> Option<Value> {
    let mut response = client.get(url).send().await.ok()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Some(Value::Null);
    }
    if !response.status().is_success() {
        return None;
    }
    if response
        .content_length()
        .is_some_and(|n| n > PROVIDER_JSON_LIMIT as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > PROVIDER_JSON_LIMIT {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}
fn emote(
    source: &str,
    provider: &'static str,
    rank: u8,
    name: &str,
    url: &str,
    zero_width: bool,
) -> Option<Emote> {
    let url = Url::parse(url).ok()?;
    allowed_url(&url).then(|| Emote {
        source: source.into(),
        provider,
        name: name.into(),
        url,
        zero_width,
        rank,
    })
}
fn seven(value: &Value, source: &str, rank: u8) -> Vec<Emote> {
    let list = value["emote_set"]["emotes"]
        .as_array()
        .or_else(|| value["emotes"].as_array());
    list.into_iter()
        .flatten()
        .take(2000)
        .filter_map(|item| {
            let id = item["id"].as_str()?;
            let name = item["name"].as_str()?;
            if id.len() > 80 || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let files = item["data"]["host"]["files"].as_array();
            let preferred = files.into_iter().flatten().find(|f| {
                f["name"] == "1x.webp"
                    && f["size"].as_u64().unwrap_or(u64::MAX) <= IMAGE_LIMIT as u64
            });
            let static_name = item["data"]["static_name"]
                .as_str()
                .or_else(|| item["static_name"].as_str());
            let fallback = files.into_iter().flatten().find(|f| {
                static_name.is_some_and(|name| f["name"] == name)
                    && f["size"].as_u64().unwrap_or(u64::MAX) <= IMAGE_LIMIT as u64
            });
            let file = preferred.or(fallback).and_then(|f| f["name"].as_str())?;
            let zero = item["flags"].as_u64().unwrap_or(0) & 1 != 0
                || item["data"]["flags"].as_u64().unwrap_or(0) & 256 != 0;
            emote(
                source,
                "7tv",
                rank,
                name,
                &format!("https://cdn.7tv.app/emote/{id}/{file}"),
                zero,
            )
        })
        .collect()
}
fn bttv(value: &Value, source: &str, rank: u8) -> Vec<Emote> {
    let lists: Vec<&Value> = if value.is_array() {
        vec![value]
    } else {
        vec![&value["channelEmotes"], &value["sharedEmotes"]]
    };
    lists
        .into_iter()
        .flat_map(|list| list.as_array().into_iter().flatten())
        .take(2000)
        .filter_map(|item| {
            let id = item["id"].as_str()?;
            let name = item["code"].as_str()?;
            if id.len() > 80 || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            emote(
                source,
                "bttv",
                rank,
                name,
                &format!("https://cdn.betterttv.net/emote/{id}/1x"),
                false,
            )
        })
        .collect()
}
fn ffz(value: &Value, source: &str, rank: u8) -> Vec<Emote> {
    let selected: std::collections::HashSet<String> = value["default_sets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| {
            id.as_u64()
                .map(|n| n.to_string())
                .or_else(|| id.as_str().map(str::to_owned))
        })
        .collect();
    value["sets"]
        .as_object()
        .into_iter()
        .flat_map(|sets| sets.iter())
        .filter(|(id, _)| rank != 5 || selected.contains(*id))
        .map(|(_, set)| set)
        .flat_map(|set| set["emoticons"].as_array().into_iter().flatten())
        .take(2000)
        .filter_map(|item| {
            let name = item["name"].as_str()?;
            let path = item["urls"]["1"].as_str()?;
            let url = if path.starts_with("//") {
                format!("https:{path}")
            } else {
                path.into()
            };
            emote(
                source,
                "ffz",
                rank,
                name,
                &url,
                item["modifier"]
                    .as_bool()
                    .unwrap_or_else(|| item["modifier"].as_u64().unwrap_or(0) > 0),
            )
        })
        .collect()
}
fn expected_shape(provider: &str, rank: u8, value: &Value) -> bool {
    match provider {
        "7tv" => {
            if rank == 3 {
                value["emotes"].is_array()
            } else {
                // A linked channel without a set answers null, and an empty set leaves `emotes` out.
                match value.get("emote_set") {
                    Some(Value::Null) => true,
                    Some(set) => {
                        set["emotes"].is_array() || set["emotes"].is_null() && set["id"].is_string()
                    }
                    None => false,
                }
            }
        }
        "bttv" => {
            if rank == 4 {
                value.is_array()
            } else {
                value["channelEmotes"].is_array() && value["sharedEmotes"].is_array()
            }
        }
        "ffz" => value["sets"].is_object() && (rank != 5 || value["default_sets"].is_array()),
        _ => false,
    }
}
pub async fn load(
    source: &str,
    id: &str,
    enabled: &BTreeMap<String, bool>,
) -> (Vec<Emote>, BTreeMap<String, String>) {
    let Some(client) = client() else {
        return (vec![], BTreeMap::new());
    };
    load_with(source, id, enabled, move |url| {
        let client = client.clone();
        async move { json(&client, &url).await }
    })
    .await
}
async fn load_with<F, Fut>(
    source: &str,
    id: &str,
    enabled: &BTreeMap<String, bool>,
    mut get: F,
) -> (Vec<Emote>, BTreeMap<String, String>)
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Option<Value>>,
{
    let mut all = Vec::new();
    let mut status = BTreeMap::new();
    let mut counts = BTreeMap::new();
    let mut jobs = Vec::new();
    for (provider, urls) in [
        (
            "7tv",
            vec![
                ("https://7tv.io/v3/emote-sets/global".to_owned(), 3),
                (format!("https://7tv.io/v3/users/{source}/{id}"), 0),
            ],
        ),
        (
            "bttv",
            if source == "twitch" {
                vec![
                    (
                        "https://api.betterttv.net/3/cached/emotes/global".to_owned(),
                        4,
                    ),
                    (
                        format!("https://api.betterttv.net/3/cached/users/twitch/{id}"),
                        1,
                    ),
                ]
            } else {
                vec![]
            },
        ),
        (
            "ffz",
            if source == "twitch" {
                vec![
                    ("https://api.frankerfacez.com/v1/set/global".to_owned(), 5),
                    (format!("https://api.frankerfacez.com/v1/room/id/{id}"), 2),
                ]
            } else {
                vec![]
            },
        ),
    ] {
        if !enabled.get(provider).copied().unwrap_or(true) {
            status.insert(provider.into(), OFF.into());
            continue;
        }
        counts.insert(provider, (urls.len(), 0usize));
        for (url, rank) in urls {
            let position = jobs.len();
            let response = get(url);
            jobs.push(async move { (position, provider, rank, response.await) });
        }
    }
    let mut responses = stream::iter(jobs)
        .buffer_unordered(6)
        .collect::<Vec<_>>()
        .await;
    responses.sort_by_key(|(position, _, _, _)| *position);
    for (_, provider, rank, response) in responses {
        // Ranks 0-2 are the channel's own sets; a channel without one is not a failure.
        if rank < 3 && matches!(response, Some(Value::Null)) {
            counts.get_mut(provider).expect("scheduled provider").1 += 1;
            continue;
        }
        let Some(value) = response.filter(|value| expected_shape(provider, rank, value)) else {
            continue;
        };
        counts.get_mut(provider).expect("scheduled provider").1 += 1;
        all.extend(match provider {
            "7tv" => seven(&value, source, rank),
            "bttv" => bttv(&value, source, rank),
            _ => ffz(&value, source, rank),
        });
    }
    for (provider, (expected, loaded)) in counts {
        status.insert(
            provider.into(),
            if expected == 0 {
                UNUSED
            } else if loaded == expected {
                READY
            } else {
                UNREACHABLE
            }
            .into(),
        );
    }
    (all, status)
}

// unit: emote providers faked on loopback; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn image_transport_reuses_connections_while_reading_fresh_responses() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = rustls::crypto::ring::default_provider().install_default();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let mut sequence = 0u8;
                    while let Ok(n) = socket.read(&mut buffer).await {
                        if n == 0 {
                            break;
                        }
                        sequence += 1;
                        let response=b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 1\r\nConnection: keep-alive\r\n\r\n";
                        if socket.write_all(response).await.is_err()
                            || socket.write_all(&[sequence]).await.is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });
        let mut registry = Registry::new();
        let mut responses = Vec::new();
        for _ in 0..2 {
            let http = registry.image_client().unwrap();
            responses.push(
                http.get(format!("http://{address}/image"))
                    .send()
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap()[0],
            );
        }
        let connections = accepted.load(Ordering::SeqCst);
        drop(registry);
        server.abort();
        let _ = server.await;
        assert_eq!(
            responses,
            vec![1, 2],
            "each image read must receive fresh bytes over the session transport"
        );
        assert_eq!(
            connections, 1,
            "image requests must not recreate their HTTP/TLS transport"
        );
    }
    #[test]
    fn custom_emote_definition_tracks_the_current_url() {
        let mut registry = Registry::new();
        registry.register_custom("youtube", "Wave", "https://yt3.ggpht.com/old");
        let first = registry.native_key("youtube", "Wave").unwrap();
        registry.register_custom("youtube", "Wave", "https://yt3.ggpht.com/current");
        let key = registry.native_key("youtube", "Wave").unwrap();
        let Some(Fetch::Start(asset)) = registry.begin_fetch(&key) else {
            panic!("current definition must resolve")
        };
        assert_eq!(asset.url.as_str(), "https://yt3.ggpht.com/current");
        assert_eq!(
            key, first,
            "retained messages must use the updated definition too"
        );
    }
    #[test]
    fn native_emotes_remain_resolvable_after_many_other_messages() {
        let mut registry = Registry::new();
        let first = registry.native_key("twitch", "123").unwrap();
        for id in 0..2500 {
            registry.native_key("twitch", &format!("other_{id}"));
        }
        let Some(Fetch::Start(asset)) = registry.begin_fetch(&first) else {
            panic!("a retained message must not lose its emote after unrelated emote traffic")
        };
        assert_eq!(
            asset.url.as_str(),
            "https://static-cdn.jtvnw.net/emoticons/v2/123/default/dark/1.0"
        );
    }
    #[tokio::test]
    async fn twitch_badge_downloads_keep_their_smaller_body_budget() {
        let mut registry = Registry::new();
        let catalogue = registry.replace_badges([(("moderator".into(), "1".into()), super::super::twitch_badges::Candidate {
            url: Url::parse("https://static-cdn.jtvnw.net/badges/v1/00000000-0000-0000-0000-000000000000/2").unwrap(), title: "Moderator".into()
        })].into_iter().collect());
        let key = &catalogue.values().next().unwrap().image;
        let Some(Fetch::Start(request)) = registry.begin_fetch(key) else {
            panic!("badge must resolve")
        };
        let small = request
            .fetch(|_| async { Some(("image/png", vec![1; 32 * 1024])) })
            .await;
        assert_eq!(small.unwrap().1.len(), 32 * 1024);
        let large = request
            .fetch(|_| async { Some(("image/png", vec![1; 32 * 1024 + 1])) })
            .await;
        assert!(
            large.is_none(),
            "the shared emote pipeline must retain the badge's 32KiB budget"
        );
    }
    #[tokio::test]
    async fn independent_emote_sources_start_together_and_keep_provider_precedence() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let started = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Notify::new());
        let count = started.clone();
        let gate = release.clone();
        let mut task = tokio::spawn(async move {
            load_with("twitch","123",&BTreeMap::new(),move|url|{
                let count=count.clone();let gate=gate.clone();
                async move {
                    let ready=gate.notified();tokio::pin!(ready);ready.as_mut().enable();
                    count.fetch_add(1,Ordering::SeqCst);ready.await;
                    Some(if url.contains("7tv"){
                        let item=serde_json::json!({"id":"ABC123","name":"Wave","data":{"host":{"files":[{"name":"1x.webp","size":100}]}}});
                        if url.contains("global"){serde_json::json!({"emotes":[item]})}else{serde_json::json!({"emote_set":{"emotes":[item]}})}
                    }else if url.contains("betterttv"){
                        let item=serde_json::json!({"id":"def456","code":"Wave"});
                        if url.contains("global"){serde_json::json!([item])}else{serde_json::json!({"channelEmotes":[item],"sharedEmotes":[]})}
                    }else{
                        serde_json::json!({"default_sets":[1],"sets":{"1":{"emoticons":[{"name":"Wave","urls":{"1":"//cdn.frankerfacez.com/emoticon/1/1"}}]}}})
                    })
                }
            }).await
        });
        for _ in 0..30 {
            tokio::task::yield_now().await;
        }
        let admitted = started.load(Ordering::SeqCst);
        if admitted != 6 {
            task.abort();
            let _ = (&mut task).await;
        }
        assert_eq!(
            admitted, 6,
            "one slow provider must not prevent the other independent requests from starting"
        );
        release.notify_waiters();
        let (emotes, status) = task.await.unwrap();
        assert_eq!(
            emotes.len(),
            6,
            "every successful response must reach the resolver"
        );
        assert!(status.values().all(|value| value == READY));
        assert_eq!(
            emotes.iter().map(|e| e.rank).collect::<Vec<_>>(),
            vec![3, 0, 4, 1, 5, 2],
            "completion order must not change channel/global precedence"
        );
    }
    #[test]
    fn tagged_native_emotes_resolve_to_allowlisted_assets() {
        let mut registry = Registry::new();
        let parts = registry.enrich(
            "twitch",
            super::super::parts::twitch(
                "ohzechSORRY hi",
                "emotesv2_c007a16f36d24120ba681fa8a0b64978:0-10",
            ),
            &BTreeMap::new(),
        );
        assert_eq!(parts[0].kind, "emote");
        assert_eq!(parts[0].provider.as_deref(), Some("twitch"));
        let Some(Fetch::Start(asset)) = registry.begin_fetch(parts[0].key.as_ref().unwrap()) else {
            panic!("known native emote resolves")
        };
        assert_eq!(asset.url.as_str(), "https://static-cdn.jtvnw.net/emoticons/v2/emotesv2_c007a16f36d24120ba681fa8a0b64978/default/dark/1.0");
        assert!(allowed_url(&asset.url));
    }
    #[test]
    fn native_emote_ids_reject_unsafe_path_components() {
        let registry = Registry::new();
        for id in ["", "../x", "a.b", "a:b", "a b", "é", &"a".repeat(81)] {
            assert_eq!(registry.native_key("twitch", id), None, "{id}");
        }
        assert!(registry.assets.is_empty());
    }
    #[test]
    fn image_allowlist_magic_and_bounds() {
        assert!(!allowed_url(
            &Url::parse("https://evil.invalid/a.png").unwrap()
        ));
        assert!(!allowed_url(
            &Url::parse("https://static-cdn.jtvnw.net.evil.invalid/emoticons/v2/x").unwrap()
        ));
        assert!(!allowed_url(
            &Url::parse("http://cdn.7tv.app/emote/x/1x.webp").unwrap()
        ));
        assert!(allowed_url(&Url::parse("https://yt3.ggpht.com/a").unwrap()));
        assert_eq!(validate_image("image/png", b"<svg>"), None);
        assert_eq!(validate_image("image/svg+xml", b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(validate_image("image/png", &vec![0; GIF_LIMIT + 1]), None);
        for good in [
            "https://media4.giphy.com/media/v1.Y2lk/abc/giphy.gif?cid=1&rid=giphy.gif",
            "https://i.giphy.com/abc.gif",
        ] {
            let url = Url::parse(good).unwrap();
            assert!(gif_url(&url) && image_limit(&url) == GIF_LIMIT, "{good}");
        }
        for bad in [
            "http://media.giphy.com/media/a/giphy.gif",
            "https://giphy.com/gifs/a",
            "https://media.giphy.com.evil.invalid/a.gif",
            "https://user@media.giphy.com/a.gif",
            "https://media.giphy.com:444/a.gif",
        ] {
            assert!(!gif_url(&Url::parse(bad).unwrap()), "{bad}");
        }
        let emote = Url::parse("https://cdn.7tv.app/emote/x/1x.webp").unwrap();
        assert_eq!(
            image_limit(&emote),
            IMAGE_LIMIT,
            "emotes keep their smaller budget"
        );
    }
    #[test]
    fn chat_gifs_become_bounded_image_parts_and_stray_hosts_stay_text() {
        let mut registry = Registry::new();
        let gif = |url: &str| {
            let mut part = Part::emote("[Wave GIF]", format!("gif:{url}"));
            part.kind = "gif";
            part
        };
        let url = "https://media1.giphy.com/media/v1.Y2lk/a/giphy.gif?cid=x&ct=g";
        let first = registry.enrich("twitch", vec![gif(url)], &BTreeMap::new());
        let again = registry.enrich("twitch", vec![gif(url)], &BTreeMap::new());
        let key = first[0].key.clone().unwrap();
        assert!(valid_key(&key) && first[0].kind == "gif");
        assert_eq!(
            again[0].key,
            Some(key.clone()),
            "a repeated GIF shares one image"
        );
        assert_eq!(
            registry.assets[&key].url.as_str(),
            url,
            "the URL is fetched unmodified"
        );
        assert_eq!(
            registry.enrich("twitch", first.clone(), &BTreeMap::new()),
            first,
            "refreshing parts keeps a resolved GIF"
        );
        assert_eq!(
            registry.enrich(
                "twitch",
                vec![gif("https://evil.invalid/a.gif")],
                &BTreeMap::new()
            ),
            vec![Part::text("[Wave GIF]")]
        );
        for n in 0..GIF_DEFINITION_LIMIT {
            registry.enrich(
                "twitch",
                vec![gif(&format!("https://i.giphy.com/{n}.gif"))],
                &BTreeMap::new(),
            );
        }
        assert!(
            !registry.assets.contains_key(&key),
            "the oldest GIF is released"
        );
        assert_eq!(registry.gifs.len(), GIF_DEFINITION_LIMIT);
        registry.clear_source("twitch");
        assert!(registry.gifs.is_empty() && registry.gif_order.is_empty());
    }
    #[test]
    fn matching_keeps_punctuation_and_zero_width_needs_a_base() {
        let mut registry = Registry::new();
        for (name, zero, rank) in [("Wave", false, 0), ("Spark", true, 0)] {
            registry.add(
                emote(
                    "twitch",
                    "7tv",
                    rank,
                    name,
                    "https://cdn.7tv.app/emote/123/1x.webp",
                    zero,
                )
                .unwrap(),
            );
        }
        let parts = registry.enrich(
            "twitch",
            vec![Part::text("Spark Wave Spark!")],
            &BTreeMap::new(),
        );
        assert_eq!(
            parts
                .iter()
                .map(|part| part.text.as_str())
                .collect::<String>(),
            "Spark Wave Spark!"
        );
        assert_eq!(parts[0].kind, "text");
        assert!(parts.iter().any(|part| part.zero_width));
        let native = registry.enrich(
            "twitch",
            vec![Part::emote("Wave", "twitch:25".into())],
            &BTreeMap::new(),
        );
        assert_eq!(
            native[0].provider.as_deref(),
            Some("twitch"),
            "a native tagged emote keeps precedence over a 7TV name"
        );
    }
    #[test]
    fn provider_metadata_shapes_produce_bounded_allowlisted_emotes() {
        let seven_page = serde_json::json!({"emotes":[{"id":"ABC123","name":"Wave","flags":1,"data":{"host":{"files":[{"name":"1x.webp","size":100}]}}}]});
        let seven_set = seven(&seven_page, "twitch", 3);
        assert_eq!(seven_set.len(), 1);
        assert!(seven_set[0].zero_width);
        assert!(allowed_url(&seven_set[0].url));
        let bttv_page = serde_json::json!([{"id":"def456","code":"OMEGALUL"}]);
        assert_eq!(bttv(&bttv_page, "twitch", 4)[0].name, "OMEGALUL");
        let ffz_page = serde_json::json!({"default_sets":[1],"sets":{"1":{"emoticons":[{"name":"Okay","urls":{"1":"//cdn.frankerfacez.com/emoticon/1/1"}}]},"2":{"emoticons":[{"name":"NotDefault","urls":{"1":"//cdn.frankerfacez.com/emoticon/2/1"}}]}}});
        let ffz_set = ffz(&ffz_page, "twitch", 5);
        assert_eq!(ffz_set.len(), 1);
        assert_eq!(ffz_set[0].name, "Okay");
    }
    #[tokio::test]
    async fn disabled_emote_providers_do_no_fetches() {
        let enabled = [
            ("7tv".into(), false),
            ("bttv".into(), false),
            ("ffz".into(), false),
        ]
        .into_iter()
        .collect();
        let (emotes, status) = load("twitch", "123", &enabled).await;
        assert!(emotes.is_empty());
        assert!(status.values().all(|value| value == OFF));
    }
    #[tokio::test]
    async fn a_full_7tv_channel_set_is_read_but_an_oversized_reply_is_refused() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = rustls::crypto::ring::default_provider().install_default();
        // About 3 MB: larger than a full 7TV set and the general 2 MiB cap.
        let item = r#"{"id":"0123456789abcdef01234567","name":"Emote","data":{"host":{"files":[{"name":"1x.webp","size":100}]}},"padding":"PAD"}"#
            .replace("PAD", &"x".repeat(2400));
        let full = format!(
            r#"{{"emote_set":{{"emotes":[{}]}}}}"#,
            vec![item.as_str(); 1200].join(",")
        );
        let huge = format!(
            r#"{{"emote_set":{{"emotes":["{}"]}}}}"#,
            "y".repeat(PROVIDER_JSON_LIMIT)
        );
        assert!(full.len() > 2 * 1024 * 1024 && full.len() < PROVIDER_JSON_LIMIT);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let bodies = [full.clone(), huge];
        let server = tokio::spawn(async move {
            for body in bodies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0u8; 4096];
                let _ = socket.read(&mut buffer).await;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
            }
        });
        let client = client().unwrap();
        let value = json(&client, &format!("http://{address}/v3/users/twitch/1")).await;
        assert_eq!(
            value.unwrap()["emote_set"]["emotes"]
                .as_array()
                .unwrap()
                .len(),
            1200
        );
        assert!(
            json(&client, &format!("http://{address}/v3/users/twitch/2"))
                .await
                .is_none()
        );
        server.abort();
    }
    #[tokio::test]
    async fn a_channel_without_its_own_set_is_ready_but_a_missing_global_is_not() {
        let enabled = BTreeMap::new();
        // Every channel endpoint 404s (read as null); the globals load.
        let (emotes, status) = load_with("twitch", "123", &enabled, |url| async move {
            Some(if url.contains("7tv.io/v3/emote-sets/global") {
                serde_json::json!({"emotes":[{"id":"ABC123","name":"Wave","data":{"host":{"files":[{"name":"1x.webp","size":100}]}}}]})
            } else if url.contains("betterttv.net/3/cached/emotes/global") {
                serde_json::json!([{"id":"def456","code":"Hey"}])
            } else if url.contains("frankerfacez.com/v1/set/global") {
                serde_json::json!({"default_sets":[1],"sets":{"1":{"emoticons":[{"name":"Yo","urls":{"1":"//cdn.frankerfacez.com/emoticon/1/1"}}]}}})
            } else {
                Value::Null
            })
        })
        .await;
        assert_eq!(emotes.len(), 3, "global emotes still load");
        assert!(status.values().all(|value| value == READY), "{status:?}");
        // So do a linked 7TV channel with no set chosen and one whose set is empty.
        for reply in [
            serde_json::json!({"id":"1","emote_set":null}),
            serde_json::json!({"id":"1","emote_set":{"id":"ABC","emote_count":0}}),
        ] {
            let (_, status) = load_with("twitch", "123", &enabled, |url| {
                let reply = reply.clone();
                async move {
                    Some(if url.contains("7tv.io/v3/emote-sets/global") {
                        serde_json::json!({"emotes":[]})
                    } else if url.contains("7tv.io/v3/users/") {
                        reply
                    } else {
                        Value::Null
                    })
                }
            })
            .await;
            assert_eq!(status["7tv"], READY);
        }
        // A global endpoint that 404s is a real failure.
        let (_, status) = load_with("twitch", "123", &enabled, |_url| async {
            Some(Value::Null)
        })
        .await;
        assert!(
            status.values().all(|value| value == UNREACHABLE),
            "{status:?}"
        );
    }
    #[tokio::test]
    async fn provider_failure_keeps_message_feed_and_reports_fallback() {
        let enabled = BTreeMap::new();
        let (emotes, status) = load_with("twitch", "123", &enabled, |_url| async { None }).await;
        assert!(emotes.is_empty());
        assert!(status.values().all(|message| message == UNREACHABLE));
        let (emotes, status) = load_with("twitch", "123", &enabled, |_url| async {
            Some(serde_json::json!({}))
        })
        .await;
        assert!(emotes.is_empty());
        assert!(
            status.values().all(|message| message == UNREACHABLE),
            "a malformed 200 response is a visible provider failure"
        );
        let service = super::super::Service::new();
        let mut feed = service.feed.lock().await;
        feed.push("twitch", "one", "viewer", "Viewer", "chat keeps flowing");
        feed.emotes.replace_providers("twitch", emotes, status);
        assert_eq!(feed.snapshot.messages[0].text, "chat keeps flowing");
    }
    #[test]
    fn a_provider_that_goes_down_keeps_the_emotes_it_already_had() {
        let mut registry = Registry::new();
        let emote = |provider, name: &str| Emote {
            source: "twitch".into(),
            provider,
            name: name.into(),
            url: Url::parse("https://cdn.7tv.app/emote/1/1x.webp").unwrap(),
            zero_width: false,
            rank: 0,
        };
        let status = |seven: &str, bttv: &str| {
            BTreeMap::from([
                ("7tv".to_owned(), seven.to_owned()),
                ("bttv".to_owned(), bttv.to_owned()),
                ("ffz".to_owned(), READY.to_owned()),
            ])
        };
        let names = |registry: &Registry| {
            let mut names: Vec<_> = registry
                .names
                .keys()
                .map(|(_, name)| name.clone())
                .collect();
            names.sort();
            names
        };
        registry.replace_providers(
            "twitch",
            vec![emote("7tv", "Seven"), emote("bttv", "Better")],
            status(READY, READY),
        );
        registry.forget_status("twitch");
        registry.replace_providers(
            "twitch",
            vec![emote("bttv", "Newer")],
            status(UNREACHABLE, READY),
        );
        assert_eq!(names(&registry), ["Newer", "Seven"]);
        assert_eq!(registry.assets.len(), 2, "replaced images are dropped");
        assert_eq!(registry.status["twitch.7tv"], UNREACHABLE);
        registry.replace_providers("twitch", vec![], status(OFF, READY));
        assert!(names(&registry).is_empty());
    }
    #[test]
    fn a_reloaded_badge_keeps_its_image_so_shown_messages_keep_it() {
        let mut registry = Registry::new();
        let url = |id: &str| {
            Url::parse(&format!(
                "https://files.kick.com/channel_subscriber_badges/{id}/original"
            ))
            .unwrap()
        };
        let first = registry.replace_kick_badges(vec![(1, url("1")), (3, url("2"))]);
        let again = registry.replace_kick_badges(vec![(1, url("1")), (3, url("9"))]);
        assert_eq!(first[0].image, again[0].image);
        assert_ne!(first[1].image, again[1].image);
        assert_eq!(registry.assets.len(), 2);
    }
    #[tokio::test]
    async fn image_client_sends_no_credentials_and_rejects_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 2048];
            let n = socket.read(&mut request).await.unwrap();
            let headers = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
            assert!(!headers.contains("authorization:") && !headers.contains("cookie:"));
            socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let response = client()
            .unwrap()
            .get(format!("http://{address}/image"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::FOUND,
            "the image client never follows a redirect to another host"
        );
        assert!(read_image_response(response, IMAGE_LIMIT).await.is_none());
        server.await.unwrap();
    }
    #[test]
    fn failed_image_releases_the_request_for_retry() {
        let mut registry = Registry::new();
        let key = "ss-".to_owned() + &"a".repeat(32);
        registry.assets.insert(
            key.clone(),
            Asset {
                url: Url::parse("https://cdn.7tv.app/emote/1/1x.webp").unwrap(),
                source: "twitch".into(),
                provider: "7tv",
            },
        );
        let Some(Fetch::Start(request)) = registry.begin_fetch(&key) else {
            panic!("image admitted")
        };
        assert!(matches!(registry.begin_fetch(&key), Some(Fetch::Wait(_))));
        request.complete(None);
        drop(request);
        registry.image_result(&key, false);
        assert!(
            matches!(registry.begin_fetch(&key), Some(Fetch::Start(_))),
            "failed image requests release their active work"
        );
        assert!(registry.status["twitch.7tv"] == IMAGE_MISSING);
        registry.image_result(&key, true);
        assert_eq!(
            registry.status["twitch.7tv"], READY,
            "a later image clears the failure"
        );
        registry.status.insert("twitch.7tv".into(), READY.into());
        registry.image_result(&key, true);
        assert_eq!(
            registry.status["twitch.7tv"], READY,
            "a loaded image keeps the provider's Ready"
        );
    }
}
