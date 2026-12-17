use axum::http::{HeaderMap, header};

pub const COOKIE_NAME: &str = "lanpipe_sid";

#[must_use]
pub fn format_set_cookie(cookie_value: &str, tls: bool) -> String {
    if tls {
        format!("{COOKIE_NAME}={cookie_value}; HttpOnly; SameSite=Strict; Path=/; Secure")
    } else {
        format!("{COOKIE_NAME}={cookie_value}; HttpOnly; SameSite=Strict; Path=/")
    }
}

#[must_use]
pub fn extract_cookie_value<'a>(cookie_header: &'a str, target_name: &str) -> Option<&'a str> {
    for pair in cookie_header.split(';') {
        let trimmed = pair.trim();
        if let Some((name, val)) = trimmed.split_once('=')
            && name.trim() == target_name
        {
            return Some(val.trim());
        }
    }
    None
}

/// Yields every `lanpipe_sid` cookie value across all `Cookie` headers
/// (supporting RFC 9113 HTTP/2 split `Cookie` header fields and duplicate cookie names).
pub fn iter_session_cookie_values(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|raw| raw.to_str().ok())
        .flat_map(|hdr| hdr.split(';'))
        .filter_map(|pair| {
            let (name, val) = pair.trim().split_once('=')?;
            (name.trim() == COOKIE_NAME).then_some(val.trim())
        })
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn formats_host_only_cookie_with_optional_secure_flag() {
        let plain = format_set_cookie("abc.123.sig", false);
        assert!(plain.starts_with("lanpipe_sid=abc.123.sig;"));
        assert!(plain.contains("HttpOnly"));
        assert!(plain.contains("SameSite=Strict"));
        assert!(plain.contains("Path=/"));
        assert!(!plain.contains("Domain="));
        assert!(!plain.contains("Secure"));

        let tls = format_set_cookie("abc.123.sig", true);
        assert!(tls.contains("Secure"));
    }

    #[test]
    fn extracts_cookie_across_split_http2_headers() {
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, HeaderValue::from_static("other=1; foo=bar"));
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("lanpipe_sid=stale; lanpipe_sid=p_1.100.sig"),
        );

        let found: Vec<&str> = iter_session_cookie_values(&headers).collect();
        assert_eq!(found, vec!["stale", "p_1.100.sig"]);
    }
}
