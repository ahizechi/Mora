//! The on-stream delay badge: a read-only loopback HTTP server for OBS's browser source.
//!
//! The security perimeter - loopback bind, `Host` validation, per-install token, no CORS -
//! lives in [`crate::loopback`] and is shared with the chat dock; see that module for why it
//! is shaped this way.
//!
//! The payload is the delay and nothing else - no stream keys, no destination list, no
//! publish token. Every route is read-only: nothing here can change the delay, so the worst
//! case for a leaked overlay URL is that someone learns how many seconds behind the stream
//! is - which is exactly what the badge shows viewers anyway.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::loopback::{forbidden, guard, html_headers, json_headers, not_found};

/// The overlay page, embedded in the binary so the server has no files to find at runtime.
const PAGE: &str = include_str!(concat!(env!("OUT_DIR"), "/overlay.html"));

/// Everything the overlay is allowed to know about the relay.
///
/// `delay_ms` is the delay applied now, not the target the user picked, because viewers see
/// the badge. The two match within one GOP (about 2 s) of a change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OverlayState {
    /// True while the relay is running (i.e. actually able to pass a stream through).
    pub running: bool,
    pub delay_ms: i64,
}

/// How the server reads the current delay. A closure rather than a `RelayHandle` so the
/// overlay stays independent of the relay's types - and so the tests can drive it without
/// binding an RTMP port.
pub type StateFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = OverlayState> + Send>> + Send + Sync>;

struct Ctx {
    token: String,
    read: StateFn,
    language: crate::language::Language,
}

/// A running overlay server. Dropping it shuts the server down; [`OverlayHandle::stop`]
/// additionally waits for the socket to be released, which matters when the user toggles
/// the overlay off and straight back on.
pub struct OverlayHandle {
    port: u16,
    shutdown: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl OverlayHandle {
    /// The port actually bound (meaningful when 0 was requested, as the tests do).
    pub fn port(&self) -> u16 {
        self.port
    }

    pub async fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.task.await;
    }
}

/// Bind `127.0.0.1:port` and start serving. Fails with an operator-readable message if the
/// port is taken, which is the one realistic failure and needs a next action in the UI.
pub async fn start(
    port: u16,
    token: String,
    read: StateFn,
    language: crate::language::Language,
) -> Result<OverlayHandle, String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    // Written to be shown verbatim in a toast: what happened, why, and the next action.
    let listener = TcpListener::bind(addr).await.map_err(|e| {
        format!("The delay badge could not open port {port} ({e}). Close whatever is using that port, then switch it on again.")
    })?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?.port();

    let ctx = Arc::new(Ctx {
        token,
        read,
        language,
    });
    let app = Router::new()
        .route("/", get(page))
        .route("/overlay", get(page))
        .route("/state", get(state_json))
        .fallback(not_found)
        .with_state(ctx);

    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        // Either an explicit stop() or the handle being dropped ends the wait.
        let done = async {
            let _ = rx.await;
        };
        if let Err(e) = axum::serve(listener, app)
            .with_graceful_shutdown(done)
            .await
        {
            tracing::warn!(error = %e, "overlay server stopped");
        }
    });

    Ok(OverlayHandle {
        port: bound,
        shutdown,
        task,
    })
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

async fn page(
    State(ctx): State<Arc<Ctx>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !guard(&headers, q.token.as_deref(), &ctx.token) {
        return forbidden();
    }
    (StatusCode::OK, page_headers(), ctx.language.page(PAGE)).into_response()
}

/// The base loopback policy plus `font-src data:`, so the badge's embedded Geist loads and
/// nothing off this machine can.
fn page_headers() -> [(axum::http::HeaderName, &'static str); 4] {
    let mut headers = html_headers();
    headers[3].1 = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; font-src data:";
    headers
}

async fn state_json(
    State(ctx): State<Arc<Ctx>>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !guard(&headers, q.token.as_deref(), &ctx.token) {
        return forbidden();
    }
    let st = (ctx.read)().await;
    let body = serde_json::to_string(&st)
        .unwrap_or_else(|_| "{\"running\":false,\"delay_ms\":0}".to_string());
    (StatusCode::OK, json_headers(), body).into_response()
}

// unit: the overlay server on loopback with hostile requests; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const TOKEN: &str = "overlaytoken1234567890";

    fn fixed(state: OverlayState) -> StateFn {
        Arc::new(move || Box::pin(async move { state }))
    }

    async fn serve(state: OverlayState) -> OverlayHandle {
        start(0, TOKEN.to_string(), fixed(state), Default::default())
            .await
            .unwrap()
    }

    /// Minimal HTTP/1.1 GET so the tests need no HTTP client dependency.
    async fn get_raw(port: u16, path: &str, host: &str) -> (u16, String) {
        let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        sock.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        sock.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    /// The overlay must never be reachable from off-box.
    #[tokio::test]
    async fn binds_loopback_only() {
        let h = serve(OverlayState::default()).await;
        let reach = |host| tokio::net::TcpStream::connect((host, h.port()));
        assert!(reach("127.0.0.1").await.is_ok());
        // Windows answers on the whole of 127.0.0.0/8, so a server on 0.0.0.0 would be here too.
        let elsewhere =
            tokio::time::timeout(std::time::Duration::from_secs(5), reach("127.0.0.2")).await;
        assert!(
            !matches!(elsewhere, Ok(Ok(_))),
            "listening on every address"
        );
        h.stop().await;
    }

    #[tokio::test]
    async fn serves_the_delay_with_a_good_host_and_token() {
        let h = serve(OverlayState {
            running: true,
            delay_ms: 30_000,
        })
        .await;
        let (code, body) = get_raw(
            h.port(),
            &format!("/state?token={TOKEN}"),
            &format!("127.0.0.1:{}", h.port()),
        )
        .await;
        assert_eq!(code, 200);
        assert!(body.contains("\"delay_ms\":30000"), "body was {body}");
        assert!(body.contains("\"running\":true"), "body was {body}");
        h.stop().await;
    }

    /// The whole point of the endpoint: it leaks nothing but the delay - not the token that
    /// guards it, and not any of the words a key or destination would arrive under.
    #[tokio::test]
    async fn state_payload_carries_no_secrets() {
        let h = serve(OverlayState {
            running: true,
            delay_ms: 5_000,
        })
        .await;
        let (_, body) = get_raw(
            h.port(),
            &format!("/state?token={TOKEN}"),
            &format!("127.0.0.1:{}", h.port()),
        )
        .await;
        assert!(!body.contains(TOKEN), "the overlay echoed its own token");
        for leaked in ["key", "url", "rtmp", "destination", "publish", "token"] {
            assert!(
                !body.contains(leaked),
                "unexpected field {leaked} in {body}"
            );
        }
        h.stop().await;
    }

    #[tokio::test]
    async fn rejects_a_missing_or_wrong_token() {
        let h = serve(OverlayState::default()).await;
        let host = format!("127.0.0.1:{}", h.port());
        assert_eq!(get_raw(h.port(), "/state", &host).await.0, 403);
        assert_eq!(get_raw(h.port(), "/state?token=", &host).await.0, 403);
        assert_eq!(get_raw(h.port(), "/state?token=nope", &host).await.0, 403);
        assert_eq!(get_raw(h.port(), "/overlay?token=nope", &host).await.0, 403);
        h.stop().await;
    }

    /// DNS rebinding: the attacker's page resolves to 127.0.0.1 but still sends its own
    /// name in `Host`, so a correct token must not be enough.
    #[tokio::test]
    async fn rejects_a_foreign_host_even_with_the_right_token() {
        let h = serve(OverlayState::default()).await;
        let path = format!("/state?token={TOKEN}");
        assert_eq!(get_raw(h.port(), &path, "evil.com").await.0, 403);
        assert_eq!(get_raw(h.port(), &path, "127.0.0.1.evil.com").await.0, 403);
        h.stop().await;
    }

    #[tokio::test]
    async fn unknown_paths_are_not_found() {
        let h = serve(OverlayState::default()).await;
        let host = format!("127.0.0.1:{}", h.port());
        assert_eq!(
            get_raw(h.port(), &format!("/admin?token={TOKEN}"), &host)
                .await
                .0,
            404
        );
        h.stop().await;
    }

    /// **The badge may not reach for anything off this machine.**
    ///
    /// It is served under `default-src 'none'` with only `font-src data:` for its embedded Geist
    /// and no `img-src` or `media-src`, so an external font, icon or stylesheet is not a slow load - it is
    /// silently blocked, and the first person to find out is the streamer whose overlay
    /// renders wrong in front of an audience. There is no console to check on a broadcast.
    #[test]
    fn the_badge_makes_no_external_requests() {
        for probe in [
            "http://",
            "https://",
            "//fonts.",
            "@import",
            "<link",
            "<img",
            "<script src",
        ] {
            assert!(
                !PAGE.contains(probe),
                "overlay.html contains `{probe}`, which the overlay CSP blocks outright -                  everything it needs must be inline or a data: font"
            );
        }
    }

    /// The embedded font needs `font-src data:`; that is the only thing the badge adds to
    /// the base policy.
    #[test]
    fn the_badge_policy_allows_only_data_fonts() {
        let csp = page_headers()[3].1;
        assert!(csp.starts_with(crate::loopback::CSP) && csp.ends_with("; font-src data:"));
        assert!(
            PAGE.contains("data:font/woff2,"),
            "Geist is not embedded in the badge"
        );
    }

    /// **It never claims to be live when it is not.**
    ///
    /// The badge is pointed at an audience, so "LIVE" is a statement about the broadcast.
    /// `running` gates it, and the honest `OFF` state exists precisely so a grey dot never
    /// sits next to the word LIVE.
    #[test]
    fn the_badge_only_says_live_when_the_relay_is_running() {
        let script = PAGE
            .split_once("function paint(")
            .expect("the paint function exists")
            .1;
        let script = &script[..script
            .find(
                "
  }",
            )
            .expect("paint closes")];
        assert!(
            script.contains("st.running ? 'LIVE' : 'OFF'"),
            "LIVE must be gated on `running`, or a stopped relay reads as a live broadcast:              {script}"
        );
    }

    /// **It reads only the two fields the payload actually carries.**
    ///
    /// `OverlayState` is deliberately `running` + `delay_ms` and nothing else. A
    /// reference to any other field would silently be `undefined` and render as `NaN` on
    /// stream.
    #[test]
    fn the_badge_reads_only_fields_the_payload_sends() {
        let bytes = PAGE.as_bytes();
        let mut at = 0;
        let mut seen = 0;
        while let Some(i) = PAGE[at..].find("st.") {
            let start = at + i;
            // Only a real `st` identifier, not the tail of `classList.` or the word "rest.".
            let boundary = start == 0 || {
                let p = bytes[start - 1];
                !p.is_ascii_alphanumeric() && p != b'_' && p != b'.'
            };
            at = start + 3;
            if !boundary {
                continue;
            }
            let rest = &PAGE[at..];
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            let field = &rest[..end];
            assert!(
                matches!(field, "running" | "delay_ms"),
                "the overlay reads `st.{field}`, which OverlayState does not send"
            );
            seen += 1;
        }
        assert!(
            seen >= 3,
            "expected the badge to read the payload; the scan found {seen} accesses, so it is              probably matching nothing and would never catch a bad field"
        );
    }

    #[tokio::test]
    async fn serves_the_page_itself() {
        let h = serve(OverlayState::default()).await;
        let (code, body) = get_raw(
            h.port(),
            &format!("/overlay?token={TOKEN}"),
            &format!("localhost:{}", h.port()),
        )
        .await;
        assert_eq!(code, 200);
        assert!(body.contains("id=\"badge\""), "overlay page not served");
        h.stop().await;
    }

    #[tokio::test]
    async fn selected_language_reaches_the_served_badge() {
        let h = start(
            0,
            TOKEN.into(),
            fixed(OverlayState::default()),
            crate::language::Language::Spanish,
        )
        .await
        .unwrap();
        let (status, html) = get_raw(
            h.port(),
            &format!("/overlay?token={TOKEN}"),
            &format!("localhost:{}", h.port()),
        )
        .await;
        assert_eq!(status, 200);
        assert!(html.contains(r#"<html lang="es">"#));
        h.stop().await;
    }
}
