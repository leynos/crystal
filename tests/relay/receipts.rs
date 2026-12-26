//! A receipt identifies one delivery for as long as the relay relies on it.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::STANDARD};
use crystal::{
    adapters::http::{IngressLimits, consumer_router, ingress_router},
    domain::{Delivery, ReceiptId, WebhookSecret},
    queue::{AckOutcome, DeliveryQueue, QueueError},
    service::{RelayService, Status},
};
use metrics_exporter_prometheus::PrometheusBuilder;
use time::OffsetDateTime;
use tokio::time::timeout;
use uuid::Uuid;

use crate::{
    power_loss::PowerLossDisk,
    support::{AMPLE, EventReader, Relay, SECRET, TestResult, delivery, open},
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

/// Returns receipt 1 twice, then 2, 3 and so on.
fn repeating_once() -> ReceiptId {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let call = NEXT.fetch_add(1, Ordering::SeqCst);
    ReceiptId::from(Uuid::from_u128(u128::from(call.max(1))))
}

/// Builds a relay whose second delivery gets the receipt of the first.
fn relay_that_repeats_once() -> TestResult<Relay> {
    let queue = open(PowerLossDisk::default(), AMPLE)?;
    let secret = WebhookSecret::new(SECRET)?;
    let service = RelayService::new(queue, secret, OffsetDateTime::now_utc, repeating_once);
    let handle = PrometheusBuilder::new().build_recorder().handle();
    Ok(Relay {
        ingress: ingress_router(service.clone(), IngressLimits::default()),
        consumer: consumer_router(service.clone(), handle),
        service,
    })
}

/// Checks that the next event carries `body`, and returns its receipt.
async fn expect_body(events: &mut EventReader, body: &[u8]) -> String {
    let next = timeout(Duration::from_secs(10), events.next()).await;
    let event = next
        .expect("an event arrives in time")
        .expect("the stream is readable")
        .expect("the stream is open");
    let found = event.data.get("body_base64").and_then(|text| text.as_str());
    let expected = STANDARD.encode(body);
    assert_eq!(found, Some(expected.as_str()), "the bodies match");
    event.id
}

#[tokio::test]
async fn refused_receipt_does_not_block_later_deliveries() {
    let relay = relay_that_repeats_once().expect("the relay starts");
    let posts: [(&[u8], StatusCode); 3] = [
        (b"first", StatusCode::ACCEPTED),
        (b"refused", StatusCode::SERVICE_UNAVAILABLE),
        (b"later", StatusCode::ACCEPTED),
    ];
    for (body, expected) in posts {
        let answer = relay.post(body).await.expect("an answer");
        assert_eq!(answer.status(), expected, "only the repeat is refused");
    }
    let lifecycle = relay.service.lifecycle();
    assert_eq!(lifecycle.status(), Status::Running, "storage still works");

    let mut events = relay.events().await.expect("the stream opens");
    let first = expect_body(&mut events, b"first").await;
    let status = relay.acknowledge(&first).await.expect("an answer");
    assert_eq!(status, StatusCode::NO_CONTENT, "the receipt is accepted");
    let later = expect_body(&mut events, b"later").await;
    assert_ne!(later, first, "the receipts differ");
}
