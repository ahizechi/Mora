//! Active Helix badge definitions. Pictures are fetched only when a rendered row needs them.
use super::{emotes, identity, twitch_api};
use serde_json::Value;
use std::collections::BTreeMap;
pub(super) const LIMIT: usize = 256;
#[derive(Clone)]
pub(super) struct Art {
    pub image: String,
    pub title: String,
}
pub(super) type Catalogue = BTreeMap<(String, String), Art>;
#[derive(Clone)]
pub(super) struct Candidate {
    pub url: reqwest::Url,
    pub title: String,
}
pub(super) type Definitions = BTreeMap<(String, String), Candidate>;
fn merge(global: &Value, channel: &Value) -> BTreeMap<(String, String), Option<Candidate>> {
    let mut result = BTreeMap::new();
    for value in [global, channel] {
        if let Some(sets) = value["data"].as_array() {
            for set in sets.iter().take(256) {
                let Some(name) = set["set_id"]
                    .as_str()
                    .filter(|s| identity::twitch_kind(s).is_some())
                else {
                    continue;
                };
                if let Some(versions) = set["versions"].as_array() {
                    for version in versions.iter().take(512) {
                        let Some(id) = version["id"].as_str().filter(|id| {
                            !id.is_empty()
                                && id.len() <= 32
                                && id
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                        }) else {
                            continue;
                        };
                        let key = (name.to_owned(), id.to_owned());
                        if result.len() >= LIMIT && !result.contains_key(&key) {
                            continue;
                        }
                        // Keep rejected versions in the merged catalogue so a bad channel
                        // override cannot silently use global art or hide a load failure.
                        result.insert(key.clone(), None);
                        let Some(url) = version["image_url_2x"]
                            .as_str()
                            .and_then(|s| reqwest::Url::parse(s).ok())
                            .filter(emotes::badge_url)
                        else {
                            continue;
                        };
                        let title = super::clean(version["title"].as_str().unwrap_or(name), 160);
                        result.insert(key, Some(Candidate { url, title }));
                    }
                }
            }
        }
    }
    result
}

pub(super) async fn fetch(channel: &str, client_id: &str, token: &str) -> Option<Definitions> {
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    fetch_at(
        &http,
        "https://api.twitch.tv/helix",
        channel,
        client_id,
        token,
    )
    .await
}
async fn fetch_at(
    http: &reqwest::Client,
    base: &str,
    channel: &str,
    client_id: &str,
    token: &str,
) -> Option<Definitions> {
    let global_url = format!("{base}/chat/badges/global");
    let global = twitch_api(http, &global_url, client_id, token);
    let local = async {
        let users = twitch_api(
            http,
            &format!("{base}/users?login={channel}"),
            client_id,
            token,
        )
        .await?;
        let id = users["data"][0]["id"].as_str().filter(|id| {
            !id.is_empty() && id.len() <= 32 && id.bytes().all(|c| c.is_ascii_digit())
        })?;
        twitch_api(
            http,
            &format!("{base}/chat/badges?broadcaster_id={id}"),
            client_id,
            token,
        )
        .await
    };
    let (global, local) = tokio::join!(global, local);
    let global = global?;
    let local = local?;
    global["data"].as_array()?;
    local["data"].as_array()?;
    Some(
        merge(&global, &local)
            .into_iter()
            .filter_map(|(key, definition)| Some((key, definition?)))
            .collect(),
    )
}
// unit: Twitch badge catalogue faked; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn badge_discovery_does_not_download_unused_pictures() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let pictures = Arc::new(AtomicUsize::new(0));
        let counted = pictures.clone();
        let router = axum::Router::new()
            .route(
                "/users",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({"data":[{"id":"42"}]}))
                }),
            )
            .route(
                "/chat/badges/global",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({"data":[set("moderator","1","Moderator")]}))
                }),
            )
            .route(
                "/chat/badges",
                axum::routing::get(|| async { axum::Json(serde_json::json!({"data":[]})) }),
            )
            .fallback(axum::routing::get(move || {
                let counted = counted.clone();
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    (
                        [(axum::http::header::CONTENT_TYPE, "image/png")],
                        b"\x89PNG\r\n\x1a\npicture".to_vec(),
                    )
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let current = fetch_at(&reqwest::Client::new(), &base, "fixture", "client", "token")
            .await
            .unwrap();
        let entries = current.len();
        server.abort();
        let _ = server.await;
        assert_eq!(
            entries, 1,
            "badge definitions must reach the active channel"
        );
        assert_eq!(
            pictures.load(Ordering::SeqCst),
            0,
            "discovering badges must not download pictures no message has requested"
        );
    }
    use serde_json::json;
    fn url() -> &'static str {
        "https://static-cdn.jtvnw.net/badges/v1/12345678-1234-1234-1234-123456789abc/2"
    }
    fn set(name: &str, id: &str, title: &str) -> Value {
        json!({"set_id":name,"versions":[{"id":id,"image_url_2x":url(),"title":title}]})
    }
    #[test]
    fn known_sets_merge_by_wire_ids_channel_overrides_and_unknown_sets_are_ignored() {
        let global = json!({"data":[set("moderator","1","Global"),set("lead_moderator","1","Lead moderator"),set("subscriber","6","Global sub"),set("unknown","1","Unknown")]});
        let local = json!({"data":[set("subscriber","6","Channel sub")]});
        let merged = merge(&global, &local);
        assert_eq!(merged.len(), 3);
        assert_eq!(
            merged[&("lead_moderator".into(), "1".into())]
                .as_ref()
                .unwrap()
                .title,
            "Lead moderator"
        );
        assert_eq!(
            merged[&("subscriber".into(), "6".into())]
                .as_ref()
                .unwrap()
                .title,
            "Channel sub"
        );
        for set in [
            "broadcaster",
            "moderator",
            "lead_moderator",
            "vip",
            "subscriber",
            "founder",
            "bits",
            "partner",
            "verified",
            "staff",
            "admin",
            "turbo",
            "premium",
            "sub-gifter",
            "artist",
            "predictions",
        ] {
            assert!(identity::twitch_kind(set).is_some());
        }
    }
    #[test]
    fn catalogue_cap_and_strict_cdn_paths() {
        let versions = (0..300)
            .map(|i| json!({"id":i.to_string(),"image_url_2x":url(),"title":"Sub"}))
            .collect::<Vec<_>>();
        assert_eq!(
            merge(
                &json!({"data":[{"set_id":"subscriber","versions":versions}]}),
                &json!({"data":[]})
            )
            .len(),
            LIMIT
        );
        assert!(emotes::allowed_url(&reqwest::Url::parse(url()).unwrap()));
        for bad in [
            "http://static-cdn.jtvnw.net/badges/v1/12345678-1234-1234-1234-123456789abc/2",
            "https://evil.example/badges/v1/12345678-1234-1234-1234-123456789abc/2",
            "https://static-cdn.jtvnw.net/badges/v1/not-a-uuid/2",
            "https://static-cdn.jtvnw.net/emoticons/v2/1",
            "https://static-cdn.jtvnw.net/badges/v1/12345678-1234-1234-1234-123456789abc/2?evil=1",
        ] {
            assert!(!emotes::badge_url(&reqwest::Url::parse(bad).unwrap()));
            let mut invalid = set("moderator", "1", "Mod");
            invalid["versions"][0]["image_url_2x"] = json!(bad);
            assert!(merge(&json!({"data":[]}), &json!({"data":[invalid]}))
                [&("moderator".into(), "1".into())]
                .is_none());
        }
    }
}
