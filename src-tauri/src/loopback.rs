//! The shared security perimeter for Mora's local HTTP servers (the delay overlay and the
//! chat dock).
//!
//! Both exist for the same reason: OBS loads a browser source / custom dock as a plain
//! top-level GET. It cannot send an `Origin` header and it cannot present a bearer token, so
//! the perimeter is shaped around that constraint:
//!
//! * **Loopback bind.** `127.0.0.1` only - never `0.0.0.0`. A test per server asserts it.
//! * **`Host` validation.** Anything but `127.0.0.1`/`localhost`/`::1` is refused. This is
//!   what defeats DNS rebinding: a hostile page that resolves `evil.com` to 127.0.0.1 still
//!   sends `Host: evil.com`, so it never reaches a handler.
//! * **A per-install token** in the query string, because the browser-source URL is the only
//!   place a credential can ride.
//! * **No CORS headers at all**, so even a caller that guessed the token cannot read a
//!   response cross-origin.
//!
//! This module exists so there is exactly **one** implementation of that perimeter. Two
//! copies would be two things to keep in step, and the one that drifted would be the hole.

use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};

/// Headers every local response carries: never cached (an OBS dock reload must re-authorize),
/// never content-sniffed, and locked down by CSP.
///
/// The base policy permits same-origin polling and inline bundled scripts/styles.
/// Audience pages extend it for authenticated local artwork and bundled data fonts;
/// no page permits a provider-controlled remote media origin.
pub const CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'";

/// The header set for an HTML page served over loopback.
pub fn html_headers() -> [(HeaderName, &'static str); 4] {
    [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, CSP),
    ]
}

/// The header set for a JSON payload served over loopback.
pub fn json_headers() -> [(HeaderName, &'static str); 3] {
    [
        (header::CONTENT_TYPE, "application/json"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ]
}

/// `Host` first, then token. Both rejections look identical from outside so a caller cannot
/// use the status code to learn which check it failed.
pub fn guard(headers: &HeaderMap, supplied: Option<&str>, expected: &str) -> bool {
    request_origin_ok(headers) && supplied.is_some_and(|token| ct_eq(token, expected))
}

/// OBS browser sources can omit Origin. A browser that supplies one must name this HTTP authority.
pub fn request_origin_ok(headers: &HeaderMap) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host) = hosts.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if hosts.next().is_some() || !host_is_loopback(host) {
        return false;
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    match origins.next() {
        None => true,
        Some(origin) => {
            origins.next().is_none()
                && origin
                    .to_str()
                    .ok()
                    .and_then(|text| text.strip_prefix("http://"))
                    .is_some_and(|authority| authority.eq_ignore_ascii_case(host))
        }
    }
}

pub fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, "forbidden").into_response()
}

/// The `.fallback()` handler for every local router: an unknown path is a flat 404 that
/// reveals nothing about which paths do exist.
pub async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// True only for a `Host` naming the loopback interface. Note this is a *string* check, not a
/// DNS one - that is the whole point, since a rebinding attacker controls the name but not the
/// header we require.
pub fn host_is_loopback(raw: &str) -> bool {
    let Ok(authority) = raw.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = authority.host();
    if !(host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost")) {
        return false;
    }
    raw.eq_ignore_ascii_case(host)
        || authority.port_u16().is_some()
            && raw
                .get(..host.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(host))
            && raw.as_bytes().get(host.len()) == Some(&b':')
}

/// Length-independent-ish constant-time compare, so a caller cannot time its way to the token
/// one byte at a time.
pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// unit: hostile hosts and tokens against the loopback guard; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_check_accepts_only_loopback_names() {
        for good in [
            "127.0.0.1",
            "127.0.0.1:3737",
            "localhost",
            "LocalHost:3737",
            "[::1]:3737",
            "[::1]",
        ] {
            assert!(host_is_loopback(good), "{good} should be accepted");
        }
        for bad in [
            "evil.com",
            "evil.com:3737",
            "127.0.0.1.evil.com",
            "localhost.evil.com",
            "0.0.0.0",
            "192.168.1.5",
            "127.0.0.2",
            "[::1",
            "",
        ] {
            assert!(!host_is_loopback(bad), "{bad} should be rejected");
        }
    }

    #[test]
    fn constant_time_compare_still_compares() {
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "abcd"));
        assert!(!ct_eq("", "a"));
        assert!(ct_eq("", ""));
    }

    /// The guard needs BOTH halves: a loopback `Host` and the exact token.
    #[test]
    fn the_guard_requires_host_and_token_together() {
        let mut ok = HeaderMap::new();
        ok.insert(header::HOST, "127.0.0.1:3737".parse().unwrap());
        let mut evil = HeaderMap::new();
        evil.insert(header::HOST, "evil.com".parse().unwrap());

        assert!(guard(&ok, Some("secret"), "secret"));
        assert!(!guard(&ok, Some("wrong"), "secret"));
        assert!(!guard(&ok, None, "secret"));
        assert!(!guard(&evil, Some("secret"), "secret"));
        // No `Host` header at all (HTTP/1.0 style) is also a refusal.
        assert!(!guard(&HeaderMap::new(), Some("secret"), "secret"));
    }

    /// Whatever else changes, these two must stay in the policy: an OBS dock reload has to
    /// re-authorize, and the page may not reach any origin but ours.
    #[test]
    fn local_pages_are_never_cached_and_carry_a_csp() {
        let h = html_headers();
        assert!(h
            .iter()
            .any(|(n, v)| *n == header::CACHE_CONTROL && *v == "no-store"));
        assert!(h.iter().any(
            |(n, v)| *n == header::CONTENT_SECURITY_POLICY && v.contains("default-src 'none'")
        ));
        assert!(
            !CSP.contains("img-src") && !CSP.contains("font-src"),
            "the CSP must not allow remote images or fonts - that is the privacy guarantee"
        );
        assert!(json_headers()
            .iter()
            .any(|(n, v)| *n == header::CACHE_CONTROL && *v == "no-store"));
    }
    #[test]
    fn browser_origin_matches_the_authority_that_serves_the_page() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "localhost:3738".parse().unwrap());
        assert!(guard(&headers, Some("fixture"), "fixture"));
        headers.insert(header::ORIGIN, "http://localhost:3738".parse().unwrap());
        assert!(guard(&headers, Some("fixture"), "fixture"));
        headers.insert(header::ORIGIN, "http://localhost:3740".parse().unwrap());
        assert!(!guard(&headers, Some("fixture"), "fixture"));
    }
}
