use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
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
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(peer) = state.auth.verify_cookie_headers(&headers) else {
        return unauthorized_html_response(
            "Scan the QR code shown in the host terminal to join this session.",
        );
    };

    if !matches!(method, Method::GET | Method::HEAD) {
        let mut resp = StatusCode::METHOD_NOT_ALLOWED.into_response();
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return resp;
    }

    state.lifecycle.touch_activity();

    #[cfg(feature = "dev-no-web")]
    {
        let _ = uri;
        serve_dev_no_web_placeholder(&peer, &method)
    }

    #[cfg(not(feature = "dev-no-web"))]
    {
        let _ = peer;
        serve_embedded_asset(uri.path(), &method, &headers)
    }
}

#[cfg(feature = "dev-no-web")]
fn serve_dev_no_web_placeholder(peer: &crate::auth::PeerInfo, method: &Method) -> Response {
    use crate::error::{escape_html, render_branded_html_page};

    let body_html = format!(
        "<p>Connected as {} ({}).</p><p>Built with <code>--features dev-no-web</code>.</p>",
        escape_html(&peer.peer_label),
        escape_html(&peer.peer_id)
    );
    let html = render_branded_html_page("lanpipe (dev-no-web)", "lanpipe", &body_html);
    let len = html.len();
    let mut response = if *method == Method::HEAD {
        StatusCode::OK.into_response()
    } else {
        (StatusCode::OK, html).into_response()
    };
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if let Ok(len_val) = HeaderValue::from_str(&len.to_string()) {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, len_val);
    }
    response
}

#[cfg(not(feature = "dev-no-web"))]
fn serve_embedded_asset(raw_path: &str, method: &Method, headers: &HeaderMap) -> Response {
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

    let (asset, encoding_tag) = match negotiate_encoding(headers, lookup_path) {
        Some((asset, enc)) => (asset, enc),
        None => return StatusCode::NOT_FOUND.into_response(),
    };

    let cache_control = if lookup_path.starts_with("assets/") {
        HeaderValue::from_static("private, max-age=31536000, immutable")
    } else {
        HeaderValue::from_static("private, no-cache")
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

    let data_len = asset.data.len();
    let mut resp = if *method == Method::HEAD {
        StatusCode::OK.into_response()
    } else {
        let bytes = match asset.data {
            std::borrow::Cow::Borrowed(slice) => bytes::Bytes::from_static(slice),
            std::borrow::Cow::Owned(vec) => bytes::Bytes::from(vec),
        };
        (StatusCode::OK, axum::body::Body::from(bytes)).into_response()
    };
    let hdrs = resp.headers_mut();
    if let Ok(ct_val) = HeaderValue::from_str(&content_type) {
        hdrs.insert(header::CONTENT_TYPE, ct_val);
    }
    if let Ok(len_val) = HeaderValue::from_str(&data_len.to_string()) {
        hdrs.insert(header::CONTENT_LENGTH, len_val);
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
fn parse_qvalue(raw: &str) -> Option<f32> {
    // RFC 9110 §12.4.2: qvalue = ( "0" [ "." 0*3DIGIT ] ) / ( "1" [ "." 0*3("0") ] )
    let v = raw.trim();
    if let Some(frac) = v.strip_prefix("0.") {
        if frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return v.parse::<f32>().ok();
    }
    if v == "0" {
        return Some(0.0);
    }
    if let Some(frac) = v.strip_prefix("1.") {
        if frac.len() > 3 || !frac.bytes().all(|b| b == b'0') {
            return None;
        }
        return Some(1.0);
    }
    if v == "1" {
        return Some(1.0);
    }
    None
}

#[cfg(not(feature = "dev-no-web"))]
fn encoding_qvalue(headers: &HeaderMap, target: &str) -> Option<f32> {
    let mut best: Option<f32> = None;
    for header_val in headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
    {
        for item in header_val.split(',') {
            let mut parts = item.trim().split(';');
            let Some(name) = parts.next() else {
                continue;
            };
            if !name.trim().eq_ignore_ascii_case(target) {
                continue;
            }
            let mut q = 1.0_f32;
            let mut valid = true;
            for param in parts {
                if let Some((k, v)) = param.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                {
                    match parse_qvalue(v) {
                        Some(parsed) => q = parsed,
                        None => {
                            valid = false;
                            break;
                        }
                    }
                }
            }
            if !valid {
                continue;
            }
            // Any explicit q=0 disallows this encoding per RFC 9110 §12.5.3.
            if q <= 0.0 {
                return Some(0.0);
            }
            best = Some(best.map_or(q, |prev| prev.max(q)));
        }
    }
    best
}

#[cfg(not(feature = "dev-no-web"))]
fn negotiate_encoding(
    headers: &HeaderMap,
    lookup_path: &str,
) -> Option<(rust_embed::EmbeddedFile, Option<&'static str>)> {
    let wildcard_q = encoding_qvalue(headers, "*");
    let explicit_identity_q = encoding_qvalue(headers, "identity");
    let br_q = encoding_qvalue(headers, "br").or(wildcard_q).unwrap_or(0.0);
    let gz_q = encoding_qvalue(headers, "gzip")
        .or(wildcard_q)
        .unwrap_or(0.0);
    let identity_q = explicit_identity_q.or(wildcard_q);

    let mut ranked: [(f32, &str); 2] = [(br_q, "br"), (gz_q, "gzip")];
    // Prefer higher q-value; tie-break `br` before `gzip`.
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    for (q, enc) in ranked {
        if q <= 0.0 {
            continue;
        }
        if let Some(id_q) = identity_q
            && id_q > q
        {
            continue;
        }
        let sidecar = if enc == "br" {
            format!("{lookup_path}.br")
        } else {
            format!("{lookup_path}.gz")
        };
        if let Some(asset) = WebAssets::get(&sidecar) {
            return Some((asset, Some(enc)));
        }
    }
    WebAssets::get(lookup_path).map(|plain| (plain, None))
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
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|raw| {
            raw.split(',').any(|candidate| {
                let trimmed = candidate.trim();
                trimmed == "*"
                    || trimmed == current_etag
                    || trimmed
                        .strip_prefix("W/")
                        .is_some_and(|w| w == current_etag)
            })
        })
}

#[cfg(all(test, not(feature = "dev-no-web")))]
mod tests {
    use super::*;

    #[test]
    fn encoding_qvalue_handles_case_insensitive_q_zero_priority_and_multiple_headers() {
        let mut hdrs = HeaderMap::new();
        hdrs.append(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br; Q = 0.0"),
        );
        assert_eq!(encoding_qvalue(&hdrs, "br"), Some(0.0));

        hdrs.append(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate"),
        );
        assert_eq!(encoding_qvalue(&hdrs, "gzip"), Some(1.0));
        assert_eq!(encoding_qvalue(&hdrs, "br"), Some(0.0));

        let mut ranked = HeaderMap::new();
        ranked.append(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br;q=0.5, gzip;q=0.9, deflate;q=bad"),
        );
        assert_eq!(encoding_qvalue(&ranked, "br"), Some(0.5));
        assert_eq!(encoding_qvalue(&ranked, "gzip"), Some(0.9));
        assert_eq!(encoding_qvalue(&ranked, "deflate"), None);
    }
}
