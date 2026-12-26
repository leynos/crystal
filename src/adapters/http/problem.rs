//! Error responses in the RFC 9457 format.

use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::{
    adapters::signature_text::MalformedSignature,
    domain::SignatureError,
    queue::QueueError,
    service::AcceptError,
};

/// A refusal with a stable, machine-readable code.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Problem {
    MissingHeader,
    InvalidHeader,
    InvalidSignature,
    IncompleteBody,
    BodyTimeout,
    BodyTooLarge,
    QueueFull,
    DuplicateReceipt,
    Busy,
    StorageUnavailable,
    InvalidReceipt,
    UnknownReceipt,
}

#[derive(Serialize)]
struct ProblemDocument {
    r#type: &'static str,
    title: &'static str,
    status: u16,
    code: Problem,
}

impl Problem {
    /// Returns the response status and the human-readable title.
    const fn describe(self) -> (StatusCode, &'static str) {
        match self {
            Self::MissingHeader => (StatusCode::BAD_REQUEST, "A GitHub header is missing"),
            Self::InvalidHeader => (StatusCode::BAD_REQUEST, "A GitHub header is not valid text"),
            Self::InvalidSignature => (StatusCode::UNAUTHORIZED, "The signature is not valid"),
            Self::IncompleteBody => (StatusCode::BAD_REQUEST, "The body is incomplete"),
            Self::BodyTimeout => (
                StatusCode::REQUEST_TIMEOUT,
                "The body did not arrive in time",
            ),
            Self::BodyTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "The body is too large"),
            Self::QueueFull => (StatusCode::SERVICE_UNAVAILABLE, "The queue is full"),
            Self::DuplicateReceipt => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The new receipt is already in use",
            ),
            Self::Busy => (StatusCode::SERVICE_UNAVAILABLE, "The relay is busy"),
            Self::StorageUnavailable => (StatusCode::SERVICE_UNAVAILABLE, "Storage is unavailable"),
            Self::InvalidReceipt => (StatusCode::BAD_REQUEST, "The receipt is not a UUID"),
            Self::UnknownReceipt => (StatusCode::NOT_FOUND, "The receipt is not outstanding"),
        }
    }

    /// Returns the code, which is also safe to use as a metric label.
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::MissingHeader => "missing_header",
            Self::InvalidHeader => "invalid_header",
            Self::InvalidSignature => "invalid_signature",
            Self::IncompleteBody => "incomplete_body",
            Self::BodyTimeout => "body_timeout",
            Self::BodyTooLarge => "body_too_large",
            Self::QueueFull => "queue_full",
            Self::DuplicateReceipt => "duplicate_receipt",
            Self::Busy => "busy",
            Self::StorageUnavailable => "storage_unavailable",
            Self::InvalidReceipt => "invalid_receipt",
            Self::UnknownReceipt => "unknown_receipt",
        }
    }
}

impl From<QueueError> for Problem {
    fn from(error: QueueError) -> Self {
        match error {
            QueueError::Full => Self::QueueFull,
            QueueError::DuplicateReceipt => Self::DuplicateReceipt,
            QueueError::Corrupt(_) | QueueError::Storage(_) => Self::StorageUnavailable,
        }
    }
}

impl From<SignatureError> for Problem {
    fn from(_: SignatureError) -> Self { Self::InvalidSignature }
}

impl From<MalformedSignature> for Problem {
    fn from(_: MalformedSignature) -> Self { Self::InvalidSignature }
}

impl From<AcceptError> for Problem {
    fn from(error: AcceptError) -> Self {
        match error {
            AcceptError::Signature(cause) => cause.into(),
            AcceptError::Queue(cause) => cause.into(),
        }
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let (status, title) = self.describe();
        let document = ProblemDocument {
            r#type: "about:blank",
            title,
            status: status.as_u16(),
            code: self,
        };
        let content_type = HeaderValue::from_static("application/problem+json");
        // Every field is a plain string or number, so this cannot fail.
        let body = serde_json::to_vec(&document).unwrap_or_default();
        (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
    }
}
