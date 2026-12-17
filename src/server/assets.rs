use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

use crate::error::unauthorized_html_response;
use crate::state::AppState;

#[cfg(not(feature = "dev-no-web"))]
#[derive(rust_embed::RustEmbed)]
#[folder = "web/dist"]
struct WebAssets;

/// Serves the embedded Preact SPA with `.br`/`.gz` negotiation and `ETag` `304` (`FR-7.1`).
pub async fn serve_spa_asset(
    State(state): State<Arc<AppState>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(peer) = state.auth.verify_cookie_headers(&headers) else {
        return unauthorized_html_response(
            "Scan the QR code shown in the host terminal to join this session.",
        );
    };

    state.lifecycle.touch_activity();

    #[cfg(feature = "dev-no-web")]
    {
        let _ = uri;
        serve_dev_no_web_placeholder(&peer)
    }

    #[cfg(not(feature = "dev-no-web"))]
    {
        let _ = peer;
        serve_embedded_asset(uri.path(), &headers)
    }
}

#[cfg(feature = "dev-no-web")]
fn serve_dev_no_web_placeholder(peer: &crate::auth::PeerInfo) -> Response {
    use crate::error::escape_html;

    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>lanpipe (dev-no-web)</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:36rem;margin:3rem auto;padding:0 1rem\">\
         <h1>lanpipe</h1><p>Connected as {} ({}).</p>\
         <p>Built with <code>--features dev-no-web</code>.</p></body></html>",
        escape_html(&peer.peer_label),
        escape_html(&peer.peer_id)
    );
    let mut response = (StatusCode::OK, html).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

#[cfg(not(feature = "dev-no-web"))]
fn serve_embedded_asset(raw_path: &str, headers: &HeaderMap) -> Response {
    let trimmed = raw_path.trim_start_matches('/');
    // Do not serve pre-compressed sidecar files directly by raw suffix.
    if trimmed.ends_with(".br") || trimmed.ends_with(".gz") {
        return StatusCode::NOT_FOUND.into_response();
    }

    let lookup_path = if trimmed.is_empty() || WebAssets::get(trimmed).is_none() {
        // SPA fallback for client routes; missing explicit /assets/* returns 404.
        if trimmed.starts_with("assets/") {
            return StatusCode::NOT_FOUND.into_response();
        }
        "index.html"
    } else {
        trimmed
    };

    let accept_encoding = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let (asset, encoding_tag) = if accepts_encoding(accept_encoding, "br")
        && let Some(br) = WebAssets::get(&format!("{lookup_path}.br"))
    {
        (br, Some("br"))
    } else if accepts_encoding(accept_encoding, "gzip")
        && let Some(gz) = WebAssets::get(&format!("{lookup_path}.gz"))
    {
        (gz, Some("gzip"))
    } else if let Some(plain) = WebAssets::get(lookup_path) {
        (plain, None)
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let cache_control = if lookup_path.starts_with("assets/") {
        HeaderValue::from_static("public, max-age=31536000, immutable")
    } else {
        HeaderValue::from_static("no-cache")
    };

    let etag = format_etag(&asset.metadata.sha256_hash(), encoding_tag);
    if if_none_match_matches(headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let hdrs = resp.headers_mut();
        if let Ok(etag_val) = HeaderValue::from_str(&etag) {
            hdrs.insert(header::ETAG, etag_val);
        }
        hdrs.insert(header::CACHE_CONTROL, cache_control);
        hdrs.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        return resp;
    }

    let mime = mime_guess::from_path(lookup_path).first_or_octet_stream();
    let content_type = if mime.type_() == mime_guess::mime::TEXT
        || mime.subtype() == mime_guess::mime::JAVASCRIPT
        || mime.subtype() == mime_guess::mime::JSON
    {
        format!("{}; charset=utf-8", mime.essence_str())
    } else {
        mime.essence_str().to_owned()
    };

    let mut resp = (StatusCode::OK, asset.data.into_owned()).into_response();
    let hdrs = resp.headers_mut();
    if let Ok(ct_val) = HeaderValue::from_str(&content_type) {
        hdrs.insert(header::CONTENT_TYPE, ct_val);
    }
    if let Ok(etag_val) = HeaderValue::from_str(&etag) {
        hdrs.insert(header::ETAG, etag_val);
    }
    hdrs.insert(header::CACHE_CONTROL, cache_control);
    hdrs.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if let Some(enc) = encoding_tag
        && let Ok(enc_val) = HeaderValue::from_str(enc)
    {
        hdrs.insert(header::CONTENT_ENCODING, enc_val);
    }
    resp
}

#[cfg(not(feature = "dev-no-web"))]
fn accepts_encoding(header_val: &str, target: &str) -> bool {
    header_val.split(',').any(|item| {
        let mut parts = item.trim().split(';');
        let Some(name) = parts.next() else {
            return false;
        };
        if !name.trim().eq_ignore_ascii_case(target) {
            return false;
        }
        // Reject explicit q=0 (including q=0.0, q=0.000)
        !parts.any(|param| {
            param
                .trim()
                .strip_prefix("q=")
                .is_some_and(|q| q.trim().parse::<f32>().is_ok_and(|val| val <= 0.0))
        })
    })
}

#[cfg(not(feature = "dev-no-web"))]
fn format_etag(sha256: &[u8; 32], encoding: Option<&str>) -> String {
    let mut hex = String::with_capacity(24);
    for b in &sha256[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    match encoding {
        Some(enc) => format!("\"{hex}-{enc}\""),
        None => format!("\"{hex}\""),
    }
}

#[cfg(not(feature = "dev-no-web"))]
fn if_none_match_matches(headers: &HeaderMap, current_etag: &str) -> bool {
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    raw.split(',').any(|candidate| {
        let trimmed = candidate.trim();
        trimmed == "*"
            || trimmed == current_etag
            || trimmed
                .strip_prefix("W/")
                .is_some_and(|w| w == current_etag)
    })
}
