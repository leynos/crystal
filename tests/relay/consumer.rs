//! What a consumer sees on the stream and when it acknowledges.

use std::time::Duration;

use axum::{
    body::Body,
    http::{HeaderValue, Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crystal::{adapters::http::IngressLimits, service::Status};
use proptest::prelude::*;
use rstest::rstest;
use serde_json::json;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::timeout;
use tower::ServiceExt;

use crate::support::{AMPLE, EventReader, ReceivedEvent, Relay, TestResult, sign, signed_request};

const PATIENCE: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_millis(100);

fn relay() -> TestResult<Relay> { Relay::new(AMPLE, IngressLimits::default()) }

/// Waits for an event that must arrive.
async fn expect_event(events: &mut EventReader) -> TestResult<ReceivedEvent> {
    let event = timeout(PATIENCE, events.next()).await??;
    event.ok_or_else(|| "the stream ended".into())
}

/// Checks that a stream sends nothing, which also leaves it waiting.
async fn expect_silence(events: &mut EventReader) {
    let outcome = timeout(QUIET, events.next()).await;
    assert!(outcome.is_err(), "unexpected event: {outcome:?}");
}

fn body_of(event: &ReceivedEvent) -> TestResult<Vec<u8>> {
    let text = event.data.get("body_base64").and_then(|body| body.as_str());
    Ok(STANDARD.decode(text.ok_or("the body is missing")?)?)
}

#[tokio::test]
async fn deliveries_follow_acknowledgements_in_order() {
    let relay = relay().expect("the relay starts");
    relay.post(b"first").await.expect("first is posted");
    relay.post(b"second").await.expect("second is posted");
    let mut events = relay.events().await.expect("the stream opens");

    let first = expect_event(&mut events).await.expect("an event arrives");
    assert_eq!(body_of(&first).expect("a body"), b"first", "oldest first");
    assert!(
        timeout(QUIET, events.next()).await.is_err(),
        "nothing follows an unacknowledged event"
    );

    let status = relay.acknowledge(&first.id).await.expect("an answer");
    assert_eq!(status, StatusCode::NO_CONTENT, "the receipt is accepted");
    let second = expect_event(&mut events).await.expect("an event arrives");
    assert_eq!(
        body_of(&second).expect("a body"),
        b"second",
        "then the next"
    );
}

#[tokio::test]
async fn waiting_stream_receives_a_new_delivery() {
    let relay = relay().expect("the relay starts");
    let mut events = relay.events().await.expect("the stream opens");
    assert!(
        timeout(QUIET, events.next()).await.is_err(),
        "an empty queue sends nothing"
    );
    relay.post(b"late").await.expect("the delivery is posted");
    let event = expect_event(&mut events).await.expect("an event arrives");
    assert_eq!(body_of(&event).expect("a body"), b"late", "it wakes up");
}

#[tokio::test]
async fn reconnecting_repeats_the_same_receipt() {
    let relay = relay().expect("the relay starts");
    relay.post(b"body").await.expect("the delivery is posted");
    let mut lost = relay.events().await.expect("the stream opens");
    let before = expect_event(&mut lost).await.expect("an event arrives");
    drop(lost);
    let mut events = relay.events().await.expect("the stream reopens");
    let after = expect_event(&mut events).await.expect("an event arrives");
    assert_eq!(after, before, "the event is identical");
}

#[tokio::test]
async fn newer_stream_ends_the_older_one() {
    let relay = relay().expect("the relay starts");
    let mut older = relay.events().await.expect("the stream opens");
    expect_silence(&mut older).await;
    let mut newer = relay.events().await.expect("a second stream opens");
    let last = expect_event(&mut older).await.expect("an event arrives");
    assert_eq!(last.name, "superseded", "the older stream is told why");
    let end = older.next().await.expect("the stream is readable");
    assert_eq!(end, None, "the older stream then ends");
    relay.post(b"body").await.expect("the delivery is posted");
    let event = expect_event(&mut newer).await.expect("an event arrives");
    assert_eq!(event.name, "webhook", "the newer stream is served");
}

/// Only opening a stream may end another, and only a command may stop the relay.
#[tokio::test]
async fn measuring_the_queue_changes_nothing() {
    let relay = relay().expect("the relay starts");
    relay.post(b"first").await.expect("first is posted");
    relay.post(b"second").await.expect("second is posted");
    let mut events = relay.events().await.expect("the stream opens");
    let first = expect_event(&mut events).await.expect("an event arrives");
    let before = relay.service.depth().await.expect("the depth is readable");

    let request = Request::get("/metrics").body(Body::empty());
    let answer = relay
        .consumer
        .clone()
        .oneshot(request.expect("the request is valid"))
        .await;
    assert_eq!(
        answer.expect("the router answers").status(),
        StatusCode::OK,
        "the metrics are served"
    );

    let after = relay.service.depth().await.expect("the depth is readable");
    assert_eq!(after, before, "the queue is unchanged");
    assert_eq!(
        relay.service.lifecycle().status(),
        Status::Running,
        "the relay still runs"
    );
    relay.acknowledge(&first.id).await.expect("an answer");
    let second = expect_event(&mut events).await.expect("an event arrives");
    assert_eq!(
        body_of(&second).expect("a body"),
        b"second",
        "the same stream continues"
    );
}

#[tokio::test]
async fn stopping_ends_the_stream() {
    let relay = relay().expect("the relay starts");
    let mut events = relay.events().await.expect("the stream opens");
    expect_silence(&mut events).await;
    relay.service.lifecycle().stop();
    let end = timeout(PATIENCE, events.next())
        .await
        .expect("the stream ends promptly");
    assert_eq!(
        end.expect("the stream is readable"),
        None,
        "no event is sent"
    );
}

#[rstest]
#[case::malformed("not-a-receipt", StatusCode::BAD_REQUEST)]
#[case::unknown("7f0c2f0e-6d0b-4c1c-9a3a-0b8f2c6f4f55", StatusCode::NOT_FOUND)]
#[tokio::test]
async fn other_receipts_remove_nothing(#[case] receipt: &str, #[case] expected: StatusCode) {
    let relay = relay().expect("the relay starts");
    relay.post(b"body").await.expect("the delivery is posted");
    let status = relay.acknowledge(receipt).await.expect("an answer");
    assert_eq!(status, expected, "the receipt is refused");
    let depth = relay.service.depth().await.expect("the depth is readable");
    assert_eq!(depth.deliveries, 1, "the delivery stays");
}

#[tokio::test]
async fn acknowledgement_can_be_repeated() {
    let relay = relay().expect("the relay starts");
    relay.post(b"body").await.expect("the delivery is posted");
    let mut events = relay.events().await.expect("the stream opens");
    let event = expect_event(&mut events).await.expect("an event arrives");
    for attempt in 1..=2 {
        let status = relay.acknowledge(&event.id).await.expect("an answer");
        assert_eq!(status, StatusCode::NO_CONTENT, "attempt {attempt} succeeds");
    }
}

#[tokio::test]
async fn event_carries_the_headers_that_github_sent() {
    let relay = relay().expect("the relay starts");
    let mut request = signed_request(b"{}").expect("the request is valid");
    for (name, value) in [
        ("x-github-hook-id", "1"),
        ("x-github-hook-installation-target-id", "2"),
        ("x-github-hook-installation-target-type", "integration"),
    ] {
        request
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    let answer = relay.ingress.clone().oneshot(request).await;
    assert_eq!(
        answer.expect("the router answers").status(),
        StatusCode::ACCEPTED,
        "the delivery is accepted"
    );
    let mut events = relay.events().await.expect("the stream opens");
    let mut event = expect_event(&mut events).await.expect("an event arrives");
    let fields = event.data.as_object_mut().expect("the data is an object");
    let receipt = fields.remove("receipt_id");
    assert_eq!(
        receipt.as_ref().and_then(|value| value.as_str()),
        Some(event.id.as_str()),
        "the receipt is also the event's identifier"
    );
    let received_at = fields.remove("received_at");
    let text = received_at.as_ref().and_then(|value| value.as_str());
    let depth = relay.service.depth().await.expect("the depth is readable");
    assert_eq!(
        text.and_then(|time| OffsetDateTime::parse(time, &Rfc3339).ok()),
        Some(depth.oldest.expect("the delivery is still stored")),
        "{received_at:?} is the time of acceptance as an RFC 3339 string"
    );
    assert_eq!(
        event.data,
        json!({
            "delivery_id": "guid",
            "event": "push",
            "signature_256": sign(b"{}").expect("signing works"),
            "content_type": "application/json",
            "hook_id": "1",
            "installation_target_id": "2",
            "installation_target_type": "integration",
            "body_base64": "e30=",
        }),
        "the remaining fields are as documented"
    );
}

/// Sends `body` through both listeners.
async fn round_trip(body: &[u8]) -> TestResult<ReceivedEvent> {
    let relay = relay()?;
    relay.post(body).await?;
    expect_event(&mut relay.events().await?).await
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn signed_bytes_arrive_unchanged(body in prop::collection::vec(any::<u8>(), 0..4_096)) {
        let runtime = tokio::runtime::Runtime::new().expect("the runtime starts");
        let event = runtime.block_on(round_trip(&body)).expect("the body is relayed");
        prop_assert_eq!(&body_of(&event).expect("a body"), &body, "the bytes match");
        let signature = event.data.get("signature_256").and_then(|value| value.as_str());
        let expected = sign(&body).expect("signing works");
        prop_assert_eq!(signature, Some(expected.as_str()), "the signature still applies");
    }
}
