//! What the public listener accepts and refuses.

use std::time::Duration;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use crystal::{adapters::http::IngressLimits, queue::QueueLimits, service::Status};
use http_body_util::BodyExt;
use rstest::rstest;
use tower::ServiceExt;

use crate::{
    power_loss::PowerLossDisk,
    support::{AMPLE, Relay, TestResult, sign, signed_request},
};

const BODY: &[u8] = br#"{"action":"completed"}"#;

fn small_limits() -> IngressLimits {
    IngressLimits {
        body_bytes: 64,
        concurrent_bytes: 64,
        body_timeout: Duration::from_millis(50),
        ..IngressLimits::default()
    }
}

async fn code_of(response: axum::response::Response) -> TestResult<(StatusCode, String)> {
    let status = response.status();
    let bytes = response.into_body().collect().await?.to_bytes();
    let document: serde_json::Value = serde_json::from_slice(&bytes)?;
    let code = document.get("code").and_then(|code| code.as_str());
    Ok((status, code.unwrap_or_default().to_owned()))
}

/// Sends one altered request and checks that nothing is stored.
#[rstest]
#[case::wrong_signature("x-hub-signature-256", Some(format!("sha256={}", "0".repeat(64))), 401, "invalid_signature")]
#[case::short_signature("x-hub-signature-256", Some("sha256=00".to_owned()), 401, "invalid_signature")]
#[case::sha1_signature("x-hub-signature-256", Some(format!("sha1={}", "0".repeat(40))), 401, "invalid_signature")]
#[case::no_signature("x-hub-signature-256", None, 401, "invalid_signature")]
#[case::no_delivery("x-github-delivery", None, 400, "missing_header")]
#[case::no_event("x-github-event", None, 400, "missing_header")]
#[case::declared_too_large("content-length", Some("65".to_owned()), 413, "body_too_large")]
#[tokio::test]
async fn altered_requests_are_refused(
    #[case] header: &'static str,
    #[case] value: Option<String>,
    #[case] status: u16,
    #[case] code: &str,
) {
    let relay = Relay::new(AMPLE, small_limits()).expect("the relay starts");
    let mut request = signed_request(BODY).expect("the request is valid");
    request.headers_mut().remove(header);
    if let Some(text) = value {
        let parsed = text.parse().expect("the value is a valid header");
        request.headers_mut().insert(header, parsed);
    }
    let response = relay.ingress.clone().oneshot(request).await;
    let refusal = code_of(response.expect("the router answers")).await;
    assert_eq!(
        refusal.expect("the refusal is a problem document"),
        (
            StatusCode::from_u16(status).expect("the status is valid"),
            code.to_owned()
        ),
        "the refusal names its reason"
    );
    let depth = relay.service.depth().await.expect("the depth is readable");
    assert_eq!(depth.deliveries, 0, "a refused delivery is not stored");
}

#[tokio::test]
async fn unaltered_request_is_stored() {
    let relay = Relay::new(AMPLE, small_limits()).expect("the relay starts");
    let response = relay.post(BODY).await.expect("the router answers");
    assert_eq!(response.status(), StatusCode::ACCEPTED, "it is accepted");
    let depth = relay.service.depth().await.expect("the depth is readable");
    assert_eq!(depth.deliveries, 1, "it is stored");
}

/// A body with no declared length is still limited while it is read.
#[tokio::test]
async fn undeclared_oversized_body_is_refused() {
    let relay = Relay::new(AMPLE, small_limits()).expect("the relay starts");
    let body = vec![b'x'; 65];
    let mut request = signed_request(&body).expect("the request is valid");
    request.headers_mut().remove("content-length");
    let response = relay.ingress.clone().oneshot(request).await;
    let refusal = code_of(response.expect("the router answers")).await;
    assert_eq!(
        refusal.expect("the refusal is a problem document"),
        (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large".to_owned()),
        "the limit applies to the bytes received"
    );
}

#[tokio::test]
async fn stalled_body_times_out_and_frees_its_budget() {
    let relay = Relay::new(AMPLE, small_limits()).expect("the relay starts");
    let stalled = futures_util::stream::pending::<Result<bytes::Bytes, std::io::Error>>();
    let request = Request::post("/webhooks/github")
        .header("x-hub-signature-256", sign(BODY).expect("signing works"))
        .header("x-github-delivery", "guid")
        .header("x-github-event", "push")
        .body(Body::from_stream(stalled))
        .expect("the request is valid");
    let response = relay.ingress.clone().oneshot(request).await;
    let refusal = code_of(response.expect("the router answers")).await;
    assert_eq!(
        refusal.expect("the refusal is a problem document"),
        (StatusCode::REQUEST_TIMEOUT, "body_timeout".to_owned()),
        "a stalled body is abandoned"
    );
    let next = relay.post(BODY).await.expect("the router answers");
    assert_eq!(next.status(), StatusCode::ACCEPTED, "memory is released");
}

#[tokio::test]
async fn full_queue_refuses_and_stays_healthy() {
    let limits = QueueLimits {
        deliveries: 1,
        ..AMPLE
    };
    let relay = Relay::new(limits, small_limits()).expect("the relay starts");
    relay.post(BODY).await.expect("the router answers");
    let response = relay.post(BODY).await.expect("the router answers");
    assert_eq!(
        code_of(response).await.expect("a problem document"),
        (StatusCode::SERVICE_UNAVAILABLE, "queue_full".to_owned()),
        "the limit is reported"
    );
    assert_eq!(
        relay.service.lifecycle().status(),
        Status::Running,
        "it keeps running"
    );
}

/// The smaller limit applies when one body could exceed the total.
#[tokio::test]
async fn body_cannot_exceed_the_memory_budget() {
    let limits = IngressLimits {
        body_bytes: 64,
        concurrent_bytes: 21,
        ..small_limits()
    };
    let relay = Relay::new(AMPLE, limits).expect("the relay starts");
    let fits = relay.post(&[b'x'; 21]).await.expect("the router answers");
    assert_eq!(fits.status(), StatusCode::ACCEPTED, "the budget is usable");
    let response = relay.post(&[b'x'; 22]).await.expect("the router answers");
    assert_eq!(
        code_of(response).await.expect("a problem document"),
        (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large".to_owned()),
        "the total is never exceeded"
    );
}

#[tokio::test]
async fn reports_leave_a_full_relay_unchanged() {
    let limits = QueueLimits {
        deliveries: 1,
        ..AMPLE
    };
    let relay = Relay::new(limits, small_limits()).expect("the relay starts");
    relay.post(BODY).await.expect("the router answers");
    let before = relay.service.depth().await.expect("the depth is readable");
    for (router, path, expected) in [
        (&relay.ingress, "/healthz", StatusCode::NO_CONTENT),
        (&relay.consumer, "/metrics", StatusCode::OK),
    ] {
        let request = Request::get(path).body(Body::empty());
        let answer = router
            .clone()
            .oneshot(request.expect("the request is valid"))
            .await;
        let status = answer.expect("the router answers").status();
        assert_eq!(status, expected, "{path} answers");
    }
    let after = relay.service.depth().await.expect("the depth is readable");
    assert_eq!(after, before, "the queue is unchanged");
    assert_eq!(
        relay.service.lifecycle().status(),
        Status::Running,
        "it keeps running"
    );
}

#[tokio::test]
async fn storage_failure_is_never_acknowledged() {
    let disk = PowerLossDisk::default();
    let relay = Relay::on_disk(disk.clone(), AMPLE, small_limits()).expect("the relay starts");
    disk.fail_after(0);
    let response = relay.post(BODY).await.expect("the router answers");
    assert_eq!(
        code_of(response).await.expect("a problem document"),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable".to_owned()
        ),
        "GitHub sees a failure"
    );
    assert_eq!(
        relay.service.lifecycle().status(),
        Status::Failed,
        "a restart is needed"
    );
    let health = Request::get("/healthz").body(Body::empty());
    let answer = relay
        .ingress
        .oneshot(health.expect("the request is valid"))
        .await
        .expect("the router answers");
    assert_eq!(
        answer.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "health reports the failure"
    );
}

#[rstest]
#[case::events("GET", "/v1/events")]
#[case::receipts("POST", "/v1/receipts/7f0c2f0e-6d0b-4c1c-9a3a-0b8f2c6f4f55/ack")]
#[case::metrics("GET", "/metrics")]
#[tokio::test]
async fn consumer_routes_are_absent(#[case] method: &str, #[case] path: &str) {
    let relay = Relay::new(AMPLE, small_limits()).expect("the relay starts");
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty());
    let response = relay
        .ingress
        .oneshot(request.expect("the request is valid"))
        .await
        .expect("the router answers");
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "the public listener does not serve {path}"
    );
}
