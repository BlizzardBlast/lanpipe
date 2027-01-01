use std::any::Any;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[derive(Debug, Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{0}")]
    Unauthorized(String),

    #[error("{0}")]
    ForbiddenReadOnly(String),

    #[error("{0}")]
    ForbiddenOrigin(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    BadPath(String),

    #[error("{0}")]
    BadRequest(String),

    #[error("{0}")]
    ConflictPolicyReject(String),

    #[error("{0}")]
    RecvAlreadyClaimed(String),

    #[error("{0}")]
    QuotaExceeded(String),

    #[error("{0}")]
    PayloadTooLarge(String),

    #[error("{0}")]
    OffsetMismatch(String),

    #[error("{0}")]
    PreconditionFailed(String),

    #[error("{0}")]
    UnsupportedMediaType(String),

    #[error("{0}")]
    InsufficientStorage(String),

    #[error("{0}")]
    RequestTimeout(String),

    #[error("{0}")]
    TooManyRequests(String),

    #[error("internal server error")]
    Internal(String),
}

impl AppError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::ForbiddenReadOnly(_) | Self::ForbiddenOrigin(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::BadPath(_) | Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::ConflictPolicyReject(_)
            | Self::RecvAlreadyClaimed(_)
            | Self::OffsetMismatch(_) => StatusCode::CONFLICT,
            Self::PreconditionFailed(_) => StatusCode::PRECONDITION_FAILED,
            Self::QuotaExceeded(_) | Self::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::InsufficientStorage(_) => StatusCode::INSUFFICIENT_STORAGE,
            Self::RequestTimeout(_) => StatusCode::REQUEST_TIMEOUT,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "UNAUTHORIZED",
            Self::ForbiddenReadOnly(_) => "FORBIDDEN_READ_ONLY",
            Self::ForbiddenOrigin(_) => "FORBIDDEN_ORIGIN",
            Self::NotFound(_) => "NOT_FOUND",
            Self::BadPath(_) => "BAD_PATH",
            Self::BadRequest(_) => "BAD_REQUEST",
            Self::ConflictPolicyReject(_) => "CONFLICT_POLICY_REJECT",
            Self::RecvAlreadyClaimed(_) => "RECV_ALREADY_CLAIMED",
            Self::QuotaExceeded(_) => "QUOTA_EXCEEDED",
            Self::PayloadTooLarge(_) => "PAYLOAD_TOO_LARGE",
            Self::OffsetMismatch(_) => "OFFSET_MISMATCH",
            Self::PreconditionFailed(_) => "PRECONDITION_FAILED",
            Self::UnsupportedMediaType(_) => "UNSUPPORTED_MEDIA_TYPE",
            Self::InsufficientStorage(_) => "INSUFFICIENT_STORAGE",
            Self::RequestTimeout(_) => "REQUEST_TIMEOUT",
            Self::TooManyRequests(_) => "TOO_MANY_REQUESTS",
            Self::Internal(_) => "INTERNAL_ERROR",
        }
    }

    pub fn client_message(&self) -> &str {
        match self {
            Self::Internal(_) => "An internal server error occurred.",
            Self::Unauthorized(msg)
            | Self::ForbiddenReadOnly(msg)
            | Self::ForbiddenOrigin(msg)
            | Self::NotFound(msg)
            | Self::BadPath(msg)
            | Self::BadRequest(msg)
            | Self::ConflictPolicyReject(msg)
            | Self::RecvAlreadyClaimed(msg)
            | Self::QuotaExceeded(msg)
            | Self::PayloadTooLarge(msg)
            | Self::OffsetMismatch(msg)
            | Self::PreconditionFailed(msg)
            | Self::UnsupportedMediaType(msg)
            | Self::InsufficientStorage(msg)
            | Self::RequestTimeout(msg)
            | Self::TooManyRequests(msg) => msg.as_str(),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if let Self::Internal(ref detail) = self {
            tracing::error!(detail = %detail, "internal server error");
        }

        let status = self.status_code();
        let envelope = ErrorEnvelope {
            error: ErrorBody {
                code: self.code(),
                message: self.client_message(),
            },
        };
        let body = serde_json::to_string(&envelope).unwrap_or_else(|_| {
            r#"{"error":{"code":"INTERNAL_ERROR","message":"An internal server error occurred."}}"#
                .to_owned()
        });

        let mut response = (status, body).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        response
    }
}

pub(crate) fn render_branded_html_page(title: &str, heading: &str, body_html: &str) -> String {
    let escaped_title = escape_html(title);
    let escaped_heading = escape_html(heading);
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\">\
         <title>{escaped_title}</title>\
         <style>\
         :root{{--bg:#f4f3ef;--card:#fcfcfa;--border:#d5d2c8;--text:#14171c;--muted:#525866;--accent:#0d7377}}\
         @media(prefers-color-scheme:dark){{:root{{--bg:#0c0f14;--card:#131820;--border:#283241;--text:#e8edf4;--muted:#8d98a9;--accent:#14b8a6}}}}\
         *{{box-sizing:border-box}}\
         body{{margin:0;min-height:100dvh;display:flex;align-items:center;justify-content:center;padding:1.25rem;background:var(--bg);color:var(--text);font-family:ui-sans-serif,system-ui,-apple-system,BlinkMacSystemFont,\"Segoe UI\",Roboto,sans-serif;line-height:1.5}}\
         main{{width:100%;max-width:28rem;background:var(--card);border:1px solid var(--border);border-radius:10px;padding:1.5rem;box-shadow:0 1px 2px rgba(0,0,0,.08)}}\
         .brand{{font-family:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;font-weight:700;font-size:.9rem;color:var(--accent);letter-spacing:-.02em;margin-bottom:.75rem}}\
         h1{{margin:0 0 .5rem;font-size:1.35rem;line-height:1.25}}\
         p{{margin:.5rem 0 0;color:var(--muted)}}\
         code{{font-family:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;font-size:.9em;color:var(--text)}}\
         </style></head>\
         <body><main><div class=\"brand\">lanpipe</div><h1>{escaped_heading}</h1>{body_html}</main></body></html>"
    )
}

pub(crate) fn panic_payload_detail(err: &(dyn Any + Send)) -> String {
    if let Some(s) = err.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

fn html_response(status: StatusCode, html: String) -> Response {
    let mut response = (status, html).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

pub fn unauthorized_html_response(message: &str) -> Response {
    let body_html = format!("<p>{}</p>", escape_html(message));
    let html = render_branded_html_page("lanpipe — Unauthorized", "Unauthorized", &body_html);
    html_response(StatusCode::UNAUTHORIZED, html)
}

pub fn too_many_requests_html_response(message: &str, retry_after_secs: u64) -> Response {
    let body_html = format!("<p>{}</p>", escape_html(message));
    let html = render_branded_html_page(
        "lanpipe — Too Many Attempts",
        "Too many attempts",
        &body_html,
    );
    let mut response = html_response(StatusCode::TOO_MANY_REQUESTS, html);
    let retry_str = retry_after_secs.max(1).to_string();
    if let Ok(val) = HeaderValue::from_str(&retry_str) {
        response.headers_mut().insert(header::RETRY_AFTER, val);
    }
    response
}

pub(crate) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn unauthorized_html_response_is_branded_dark_mode_safe_and_escaped() {
        let resp = unauthorized_html_response("Scan <script>alert(1)</script> QR");
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        let body = to_bytes(resp.into_body(), 16 * 1024).await.unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(html.contains("Unauthorized"));
        assert!(html.contains("color-scheme"));
        assert!(html.contains("prefers-color-scheme:dark"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
    }
}
