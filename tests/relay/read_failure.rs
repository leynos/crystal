//! A failed read stops the relay, so that a restart can reopen storage.

use std::time::Duration;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use crystal::{
    adapters::http::IngressLimits,
    domain::{Delivery, ReceiptId},
    queue::{AckOutcome, DeliveryQueue, QueueDepth, QueueError},
    service::Status,
};
use tokio::time::timeout;
use tower::ServiceExt;

use crate::support::{Relay, TestResult};

/// A queue that can no longer be read.
struct UnreadableQueue;

impl DeliveryQueue for UnreadableQueue {
    fn enqueue(&self, _: &Delivery) -> Result<(), QueueError> { Ok(()) }

    fn head(&self) -> Result<Option<Delivery>, QueueError> { Err(failure()) }

    fn acknowledge(&self, _: ReceiptId) -> Result<AckOutcome, QueueError> {
        Ok(AckOutcome::Unknown)
    }

    fn depth(&self) -> Result<QueueDepth, QueueError> { Err(failure()) }
}

fn failure() -> QueueError {
    QueueError::Storage(Box::new(std::io::Error::other("the disk failed")))
}

fn relay() -> TestResult<Relay> { Relay::over(UnreadableQueue, IngressLimits::default()) }

#[tokio::test]
async fn failed_depth_is_reported_and_stops_the_relay() {
    let relay = relay().expect("the relay starts");
    let result = relay.service.depth().await;
    assert!(
        matches!(result, Err(QueueError::Storage(_))),
        "unexpected result: {result:?}"
    );
    assert_eq!(
        relay.service.status(),
        Status::Failed,
        "a restart is needed"
    );
}

#[tokio::test]
async fn failed_metrics_request_stops_the_relay() {
    let relay = relay().expect("the relay starts");
    let request = Request::get("/metrics").body(Body::empty());
    let answer = relay
        .consumer
        .clone()
        .oneshot(request.expect("the request is valid"))
        .await;
    assert_eq!(
        answer.expect("the router answers").status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "the failure is not hidden"
    );
    assert_eq!(
        relay.service.status(),
        Status::Failed,
        "a restart is needed"
    );
}

#[tokio::test]
async fn failed_head_ends_the_stream_and_stops_the_relay() {
    let relay = relay().expect("the relay starts");
    let mut events = relay.events().await.expect("the stream opens");
    let end = timeout(Duration::from_secs(10), events.next())
        .await
        .expect("the stream ends promptly");
    assert_eq!(
        end.expect("the stream is readable"),
        None,
        "no event is sent"
    );
    assert_eq!(
        relay.service.status(),
        Status::Failed,
        "a restart is needed"
    );
}
