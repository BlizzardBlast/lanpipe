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
            | Self::InsufficientStorage(msg) => msg.as_str(),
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
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        response
    }
}

pub fn unauthorized_html_response(message: &str) -> Response {
    let escaped = escape_html(message);
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>lanpipe — Unauthorized</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:32rem;margin:4rem auto;padding:0 1rem;line-height:1.5\">\
         <h1>Unauthorized</h1><p>{escaped}</p></body></html>"
    );
    let mut response = (StatusCode::UNAUTHORIZED, html).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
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
