//! Each metric follows the events it counts.

use axum::{
    body::Body,
    http::{HeaderValue, Request, StatusCode},
};
use crystal::{
    adapters::http::{IngressLimits, consumer_router, ingress_router},
    domain::{ReceiptId, WebhookSecret},
    queue::DeliveryQueue,
    service::RelayService,
};
use http_body_util::BodyExt;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusRecorder};
use time::OffsetDateTime;
use tower::ServiceExt;

use crate::{
    power_loss::PowerLossDisk,
    queue_model::record_size,
    support::{AMPLE, Relay, SECRET, TestResult, delivery, open, signed_request},
};

/// Returns a fixed time, 90 seconds after `support::delivery` was received.
fn ninety_seconds_later() -> OffsetDateTime {
    OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(90)
}

/// Builds a relay over `queue` whose metrics `recorder` holds.
fn relay(queue: impl DeliveryQueue, recorder: &PrometheusRecorder) -> TestResult<Relay> {
    let secret = WebhookSecret::new(SECRET)?;
    let service = RelayService::new(queue, secret, ninety_seconds_later, ReceiptId::random);
    Ok(Relay {
        ingress: ingress_router(service.clone(), IngressLimits::default()),
        consumer: consumer_router(service.clone(), recorder.handle()),
        service,
    })
}

/// Checks that `/metrics` contains exactly each of the `expected` lines.
async fn expect_metrics(relay: &Relay, expected: &[&str]) {
    let request = Request::get("/metrics").body(Body::empty());
    let answer = relay
        .consumer
        .clone()
        .oneshot(request.expect("the request is valid"))
        .await
        .expect("the router answers");
    assert_eq!(answer.status(), StatusCode::OK, "the metrics are served");
    let body = answer.into_body().collect().await.expect("a whole body");
    let bytes = body.to_bytes();
    let text = std::str::from_utf8(&bytes).expect("metrics are text");
    for line in expected {
        assert!(
            text.lines().any(|found| found == *line),
            "missing {line} in:\n{text}"
        );
    }
}

// Each test runs on one thread, so a thread's recorder sees all of its events.

#[tokio::test]
async fn queue_gauges_measure_what_is_stored() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let queue = open(PowerLossDisk::default(), AMPLE).expect("the queue opens");
    let stored = delivery(vec![7; 100]);
    queue.enqueue(&stored).expect("the delivery is stored");
    let relay = relay(queue, &recorder).expect("the relay starts");
    let bytes = format!("crystal_queue_bytes {}", record_size(&stored));
    let expected = [
        "crystal_queue_deliveries 1",
        "crystal_queue_oldest_age_seconds 90",
        &bytes,
    ];
    expect_metrics(&relay, &expected).await;

    let receipt = stored.receipt().to_string();
    relay.acknowledge(&receipt).await.expect("an answer");
    let emptied = [
        "crystal_queue_deliveries 0",
        "crystal_queue_oldest_age_seconds 0",
        "crystal_queue_bytes 0",
    ];
    expect_metrics(&relay, &emptied).await;
}

#[tokio::test]
async fn stream_gauge_rises_and_falls() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let queue = open(PowerLossDisk::default(), AMPLE).expect("the queue opens");
    let relay = relay(queue, &recorder).expect("the relay starts");
    let events = relay.events().await.expect("the stream opens");
    expect_metrics(&relay, &["crystal_streams_active 1"]).await;
    drop(events);
    expect_metrics(&relay, &["crystal_streams_active 0"]).await;
}

#[tokio::test]
async fn acknowledgements_are_counted_by_outcome() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let queue = open(PowerLossDisk::default(), AMPLE).expect("the queue opens");
    let stored = delivery(Vec::new());
    queue.enqueue(&stored).expect("the delivery is stored");
    let relay = relay(queue, &recorder).expect("the relay starts");
    let known = stored.receipt().to_string();
    let unknown = ReceiptId::random().to_string();
    for receipt in [
        &known, &known, &known, &unknown, &unknown, &unknown, &unknown,
    ] {
        relay.acknowledge(receipt).await.expect("an answer");
    }
    let expected = [
        r#"crystal_acknowledgements_total{outcome="removed"} 1"#,
        r#"crystal_acknowledgements_total{outcome="repeated"} 2"#,
        r#"crystal_acknowledgements_total{outcome="unknown"} 4"#,
    ];
    expect_metrics(&relay, &expected).await;
}

#[tokio::test]
async fn deliveries_are_counted_by_result() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let queue = open(PowerLossDisk::default(), AMPLE).expect("the queue opens");
    let relay = relay(queue, &recorder).expect("the relay starts");
    relay.post(b"first").await.expect("an answer");
    relay.post(b"second").await.expect("an answer");
    let mut forged = signed_request(b"third").expect("the request is valid");
    let signature = format!("sha256={}", "00".repeat(32));
    forged.headers_mut().insert(
        "x-hub-signature-256",
        HeaderValue::from_str(&signature).expect("a valid header"),
    );
    let answer = relay.ingress.clone().oneshot(forged).await;
    let status = answer.expect("the router answers").status();
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the forgery is refused");
    let expected = [
        "crystal_deliveries_accepted_total 2",
        r#"crystal_deliveries_rejected_total{reason="invalid_signature"} 1"#,
    ];
    expect_metrics(&relay, &expected).await;
}
