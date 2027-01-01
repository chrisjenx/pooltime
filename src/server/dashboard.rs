//! The embedded web dashboard: `GET /` (the page) and `GET /assets/{name}` (its script and
//! stylesheet). Plain HTML + vanilla JS from `web/`, compiled into the binary with
//! `include_str!`; no build step, nothing fetched from anywhere but this server. The tab icon is
//! `GET /favicon.svg`; `GET /favicon.ico` (what browsers ask for by default) redirects to it.
//!
//! # Session
//! `pooltime open` prints `http://127.0.0.1:<port>/?k=<management key>`. A valid `k` is traded for
//! the management session cookie ([`mgmt::session_cookie_header`], the same cookie
//! `POST /api/v1/session` sets) with a `303` to `/`, so the key leaves the address bar and the
//! history at once. For a pool on another machine `pooltime open` prints `/?code=<one-time
//! unlock code>` instead (never the remote admin key in a URL): a live code
//! ([`super::unlock`]) is traded the same way, and is used up by it, but only on a navigation
//! whose `Sec-Fetch-Site` is absent, `none` or `same-origin` (another site's page cannot burn
//! it). A code a remote admin minted opens a remote session ([`mgmt::session_cookie_for`]). No
//! session is opened for a peer whose credentials would not count ([`mgmt::admin`]). Without a valid cookie (or bearer key) the page renders read-only: it shows
//! only what `GET /api/v1/status` already serves unauthenticated, plus a "paste key / run
//! `pooltime open`" hint. An invalid `k` sets nothing and is not echoed. The page learns its mode
//! from the server (`data-mode` on `<body>`), because the cookie is `HttpOnly`.
//!
//! # Headers & caching
//! Every response carries a strict CSP (`default-src 'self'`, no inline script or style, no
//! framing), `Referrer-Policy: no-referrer` and `nosniff`. The page is `no-store` (it depends on
//! the cookie). Assets are served with a strong `ETag` (SHA-256 of the embedded bytes) and
//! `Cache-Control: no-cache`: the browser revalidates on every load and gets a `304` while the
//! binary is unchanged, and an upgraded binary's assets are picked up immediately, without
//! hashed file names or a build step. The favicon is the same, except it may be cached for a day
//! (`max-age=86400`) so tab reloads do not revalidate it. Like the page's assets it needs no
//! credentials (browsers fetch it with none), serves only embedded bytes, is `GET`-only and
//! passes the same Host/Origin guard.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH, LOCATION,
    REFERRER_POLICY, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderValue, StatusCode};
use sha2::{Digest, Sha256};

use super::auth::keys_match;
use super::router::method_not_allowed;
use super::{mgmt, AppState};
use crate::providers::anthropic::anthropic_error;

/// The policy on every dashboard response.
pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
    img-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'none'; \
    form-action 'self'; frame-ancestors 'none'";

const INDEX_HTML: &str = include_str!("../../web/index.html");
/// Replaced in [`INDEX_HTML`] with `manage` or `read-only`.
const MODE_SLOT: &str = "__POOLTIME_MODE__";
/// Replaced with ` hidden`, or nothing when this machine's own key or session arrived from an
/// address it does not count from (the read-only banner then says why).
const SOURCE_SLOT: &str = "__POOLTIME_SOURCE_HIDDEN__";

struct Asset {
    body: &'static str,
    mime: &'static str,
    etag: String,
}

impl Asset {
    fn new(body: &'static str, mime: &'static str) -> Asset {
        let digest = Sha256::digest(body.as_bytes());
        Asset {
            body,
            mime,
            etag: format!("\"{}\"", &hex::encode(digest)[..32]),
        }
    }
}

static FAVICON: LazyLock<Asset> =
    LazyLock::new(|| Asset::new(include_str!("../../web/favicon.svg"), "image/svg+xml"));

static ASSETS: LazyLock<HashMap<&'static str, Asset>> = LazyLock::new(|| {
    HashMap::from([
        (
            "app.js",
            Asset::new(
                include_str!("../../web/app.js"),
                "text/javascript; charset=utf-8",
            ),
        ),
        (
            "style.css",
            Asset::new(
                include_str!("../../web/style.css"),
                "text/css; charset=utf-8",
            ),
        ),
    ])
});

/// `/`, `/assets/{name}`, `/favicon.svg` and `/favicon.ico`.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        // Browsers ask for it on every dashboard load; answering (rather than 404) keeps those
        // probes out of the request journal's unknown-path errors.
        .route(
            "/favicon.ico",
            get(favicon_ico).fallback(|| async { method_not_allowed("GET") }),
        )
        .route(
            "/favicon.svg",
            get(favicon_svg).fallback(|| async { method_not_allowed("GET") }),
        )
        .route(
            "/",
            get(index).fallback(|| async { method_not_allowed("GET") }),
        )
        .route(
            "/assets/{name}",
            get(asset).fallback(|| async { method_not_allowed("GET") }),
        )
}

fn harden(r: &mut Response) {
    let h = r.headers_mut();
    h.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    h.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
}

async fn index(
    State(app): State<Arc<AppState>>,
    peer: super::auth::Peer,
    query: Result<Query<HashMap<String, String>>, axum::extract::rejection::QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let (presented, code) = match query {
        Ok(Query(mut q)) => (q.remove("k"), q.remove("code")),
        Err(_) => (None, None),
    };
    let now = std::time::Instant::now();
    let minted = if app.mgmt_key.is_empty() {
        None
    } else if presented
        .as_deref()
        .is_some_and(|k| keys_match(k, &app.mgmt_key))
    {
        Some(super::unlock::MintedBy::Local)
    } else {
        // A one-time unlock code (`pooltime open` for a pool on another machine). Only from a
        // navigation the user started (typed, opened by a program, or this page itself): another
        // site's page must not use up, or guess at, the live code.
        code.as_deref()
            .filter(|_| code_navigation_allowed(&headers))
            .and_then(|c| app.unlock.redeem_by(c, now))
    };
    let cookie = minted.and_then(|by| mgmt::session_cookie_for(&app, by, peer));
    let mut r = if let Some(cookie) = cookie {
        let mut r = StatusCode::SEE_OTHER.into_response();
        r.headers_mut()
            .insert(LOCATION, HeaderValue::from_static("/"));
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            r.headers_mut().insert(SET_COOKIE, v);
        }
        r
    } else {
        let mode = if mgmt::is_admin(&app, &headers, peer) {
            "manage"
        } else {
            "read-only"
        };
        let elsewhere = minted == Some(super::unlock::MintedBy::Local)
            || mgmt::local_key_from_elsewhere(&app, &headers, peer);
        (
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            INDEX_HTML
                .replace(MODE_SLOT, mode)
                .replace(SOURCE_SLOT, if elsewhere { "" } else { " hidden" }),
        )
            .into_response()
    };
    r.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    harden(&mut r);
    r
}

/// Whether a `/?code=` navigation may redeem a code: no `Sec-Fetch-Site` (an older browser or a
/// program), `none` (typed, a bookmark, or opened by `pooltime open`) or `same-origin`. A
/// `cross-site` or `same-site` (another origin on the same site) request never touches the code.
fn code_navigation_allowed(h: &HeaderMap) -> bool {
    match h.get("sec-fetch-site").map(|v| v.to_str().unwrap_or("")) {
        None => true,
        Some(v) => v.eq_ignore_ascii_case("none") || v.eq_ignore_ascii_case("same-origin"),
    }
}

async fn asset(Path(name): Path<String>, headers: HeaderMap) -> Response {
    let Some(a) = ASSETS.get(name.as_str()) else {
        return anthropic_error(404, "not_found_error", "pooltime: unknown dashboard asset");
    };
    serve(a, &headers, "no-cache")
}

async fn favicon_svg(headers: HeaderMap) -> Response {
    serve(&FAVICON, &headers, "public, max-age=86400")
}

async fn favicon_ico() -> Response {
    let mut r = StatusCode::FOUND.into_response();
    let h = r.headers_mut();
    h.insert(LOCATION, HeaderValue::from_static("/favicon.svg"));
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    harden(&mut r);
    r
}

/// An embedded file with its `ETag`, honouring `If-None-Match`.
fn serve(a: &Asset, headers: &HeaderMap, cache_control: &'static str) -> Response {
    let fresh = headers
        .get(IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == a.etag || t.trim() == "*"));
    let mut r = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(CONTENT_TYPE, a.mime)], a.body).into_response()
    };
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&a.etag) {
        h.insert(ETAG, v);
    }
    h.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    harden(&mut r);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_has_mode_slot_and_assets_exist() {
        assert_eq!(INDEX_HTML.matches(MODE_SLOT).count(), 1);
        assert!(ASSETS.contains_key("app.js") && ASSETS.contains_key("style.css"));
        assert!(FAVICON.body.starts_with("<svg") && FAVICON.body.len() < 2048);
        assert!(CSP.starts_with("default-src 'self'"));
    }

    /// The dashboard's script, in Node where there is one (as on every runner of the checks).
    #[test]
    fn the_page_s_script_keeps_what_the_user_does() {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/web/app.test.mjs");
        let Ok(out) = std::process::Command::new("node").arg(file).output() else {
            assert!(std::env::var_os("CI").is_none(), "no node here");
            return;
        };
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
    }
}
