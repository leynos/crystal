//! A receipt identifies one delivery for as long as the relay relies on it.

use axum::http::StatusCode;
use crystal::{
    adapters::http::{IngressLimits, consumer_router, ingress_router},
    domain::{Delivery, ReceiptId, WebhookSecret},
    queue::{AckOutcome, DeliveryQueue, QueueError},
    service::{RelayService, Status},
};
use metrics_exporter_prometheus::PrometheusBuilder;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    power_loss::PowerLossDisk,
    support::{AMPLE, Relay, SECRET, TestResult, delivery, open},
};

/// Builds a delivery that has the receipt of `other`.
fn with_receipt_of(other: &Delivery) -> Delivery {
    let mut repeated = delivery(b"repeated".to_vec());
    repeated.metadata.receipt_id = other.receipt();
    repeated
}

fn remove(queue: &impl DeliveryQueue, stored: &Delivery) {
    let outcome = queue.acknowledge(stored.receipt());
    assert_eq!(
        outcome.expect("the queue answers"),
        AckOutcome::Removed,
        "the head is removed"
    );
}

#[test]
fn receipt_in_use_is_refused_until_another_is_removed() {
    let queue = open(PowerLossDisk::default(), AMPLE).expect("the queue opens");
    let (first, second) = (delivery(b"first".to_vec()), delivery(b"second".to_vec()));
    queue.enqueue(&first).expect("first is stored");
    queue.enqueue(&second).expect("second is stored");
    let before = queue.depth().expect("the depth is readable");
    for stored in [&first, &second] {
        let refused = queue.enqueue(&with_receipt_of(stored));
        assert!(
            matches!(refused, Err(QueueError::DuplicateReceipt)),
            "a stored receipt was accepted: {refused:?}"
        );
    }
    let after = queue.depth().expect("the depth is readable");
    assert_eq!(after, before, "a refusal stores nothing");

    remove(&queue, &first);
    let refused = queue.enqueue(&with_receipt_of(&first));
    assert!(
        matches!(refused, Err(QueueError::DuplicateReceipt)),
        "the receipt removed last was accepted: {refused:?}"
    );

    remove(&queue, &second);
    // An older receipt is forgotten, so the table cannot grow without limit.
    let forgotten = queue.enqueue(&with_receipt_of(&first));
    forgotten.expect("a receipt no longer in use is accepted");
}

/// Builds a relay that gives every delivery the same receipt.
fn relay_with_one_receipt() -> TestResult<Relay> {
    let queue = open(PowerLossDisk::default(), AMPLE)?;
    let one = || ReceiptId::from(Uuid::from_u128(1));
    let secret = WebhookSecret::new(SECRET)?;
    let service = RelayService::new(queue, secret, OffsetDateTime::now_utc, one);
    let handle = PrometheusBuilder::new().build_recorder().handle();
    Ok(Relay {
        ingress: ingress_router(service.clone(), IngressLimits::default()),
        consumer: consumer_router(service.clone(), handle),
        service,
    })
}

#[tokio::test]
async fn refused_receipt_does_not_stop_the_relay() {
    let relay = relay_with_one_receipt().expect("the relay starts");
    for expected in [StatusCode::ACCEPTED, StatusCode::SERVICE_UNAVAILABLE] {
        let answer = relay.post(b"body").await.expect("an answer");
        assert_eq!(answer.status(), expected, "only the first is stored");
    }
    let lifecycle = relay.service.lifecycle();
    assert_eq!(lifecycle.status(), Status::Running, "storage still works");
    let mut events = relay.events().await.expect("the stream opens");
    let event = events.next().await.expect("the stream is readable");
    assert!(event.is_some(), "the stored delivery is still released");
}
