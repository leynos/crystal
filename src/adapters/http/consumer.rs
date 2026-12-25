//! The consumer listener, which streams deliveries and takes receipts.

use std::{convert::Infallible, time::Duration};

use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{
        IntoResponse,
        Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{Stream, stream};
use metrics_exporter_prometheus::PrometheusHandle;
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use super::problem::Problem;
use crate::{
    adapters::signature_text,
    domain::{Delivery, DeliveryMetadata, ReceiptId},
    queue::{AckOutcome, QueueDepth},
    service::{RelayService, Status, StreamItem, Subscription},
};

const KEEP_ALIVE: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct Metrics {
    service: RelayService,
    handle: PrometheusHandle,
}

/// Builds the routes for the consumer listener.
pub fn router(service: RelayService, handle: PrometheusHandle) -> Router {
    let metrics = Metrics {
        service: service.clone(),
        handle,
    };
    Router::new()
        .route("/v1/events", get(events))
        .route("/v1/receipts/{receipt}/ack", post(acknowledge))
        .with_state(service)
        .merge(
            Router::new()
                .route("/metrics", get(render_metrics))
                .with_state(metrics),
        )
}

/// The JSON document in a `webhook` event, as the `OpenAPI` description defines.
#[derive(Serialize)]
struct Payload<'a> {
    receipt_id: String,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    delivery_id: &'a str,
    event: &'a str,
    signature_256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_type: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hook_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installation_target_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installation_target_type: Option<&'a str>,
    body_base64: String,
}

impl<'a> From<&'a Delivery> for Payload<'a> {
    fn from(delivery: &'a Delivery) -> Self {
        let DeliveryMetadata {
            receipt_id,
            received_at,
            github,
        } = &delivery.metadata;
        Self {
            receipt_id: receipt_id.to_string(),
            received_at: *received_at,
            delivery_id: &github.delivery_id,
            event: &github.event,
            signature_256: signature_text::write(github.signature),
            content_type: github.content_type.as_deref(),
            hook_id: github.hook_id.as_deref(),
            installation_target_id: github.installation_target_id.as_deref(),
            installation_target_type: github.installation_target_type.as_deref(),
            body_base64: STANDARD.encode(&delivery.body),
        }
    }
}

/// Counts a stream as active for as long as it exists.
struct ActiveStream(Subscription);

impl ActiveStream {
    fn new(subscription: Subscription) -> Self {
        metrics::gauge!("crystal_streams_active").increment(1.0);
        Self(subscription)
    }
}

impl Drop for ActiveStream {
    fn drop(&mut self) { metrics::gauge!("crystal_streams_active").decrement(1.0); }
}

/// Opens the consumer's stream, which takes over from any earlier one.
async fn events(State(service): State<RelayService>) -> Response {
    if service.lifecycle().status() != Status::Running {
        return Problem::StorageUnavailable.into_response();
    }
    let events = event_stream(ActiveStream::new(service.take_over_stream()));
    let keep_alive = KeepAlive::new().interval(KEEP_ALIVE).text("keep-alive");
    let body = Sse::new(events).keep_alive(keep_alive);
    ([(header::CACHE_CONTROL, "no-store")], body).into_response()
}

/// Encodes each item, and ends when there is no more to send.
///
/// A client sees a storage failure as the end of its stream. The lifecycle has
/// already logged it.
fn event_stream(active: ActiveStream) -> impl Stream<Item = Result<Event, Infallible>> {
    stream::unfold(active, |mut stream| async move {
        let item = stream.0.next().await.ok()??;
        Some((Ok(encode(&item)?), stream))
    })
}

/// Encodes an item, or ends the stream if it cannot be represented.
fn encode(item: &StreamItem) -> Option<Event> {
    match item {
        StreamItem::Delivery(delivery) => encode_delivery(delivery),
        StreamItem::Superseded => Some(Event::default().event("superseded").data("{}")),
    }
}

fn encode_delivery(delivery: &Delivery) -> Option<Event> {
    let payload = Payload::from(delivery);
    Event::default()
        .event("webhook")
        .id(&payload.receipt_id)
        .json_data(payload)
        .inspect_err(|error| tracing::error!(%error, "delivery cannot be encoded"))
        .ok()
}

async fn acknowledge(
    State(service): State<RelayService>,
    Path(text): Path<String>,
) -> Result<StatusCode, Problem> {
    let receipt = Uuid::parse_str(&text)
        .map(ReceiptId::from)
        .map_err(|_| Problem::InvalidReceipt)?;
    let outcome = service.acknowledge(receipt).await?;
    let (label, response) = match outcome {
        AckOutcome::Removed => ("removed", Ok(StatusCode::NO_CONTENT)),
        AckOutcome::AlreadyRemoved => ("repeated", Ok(StatusCode::NO_CONTENT)),
        AckOutcome::Unknown => ("unknown", Err(Problem::UnknownReceipt)),
    };
    metrics::counter!("crystal_acknowledgements_total", "outcome" => label).increment(1);
    tracing::info!(%receipt, outcome = label, "receipt handled");
    response
}

/// Renders every metric, after checking and measuring the queue.
///
/// The check stops the relay when the queue is unreadable. A restart may repair
/// storage before GitHub sends the next delivery.
async fn render_metrics(State(metrics): State<Metrics>) -> Result<String, Problem> {
    let depth = metrics.service.check_storage().await?;
    record_depth(&depth, metrics.service.now());
    Ok(metrics.handle.render())
}

/// Publishes the queue's size and the age of its head.
#[expect(
    clippy::cast_precision_loss,
    reason = "gauges are floating point, and the limits keep both values exact"
)]
fn record_depth(depth: &QueueDepth, now: OffsetDateTime) {
    let age = depth
        .oldest
        .map_or(0.0, |oldest| (now - oldest).as_seconds_f64().max(0.0));
    metrics::gauge!("crystal_queue_deliveries").set(depth.deliveries as f64);
    metrics::gauge!("crystal_queue_bytes").set(depth.bytes as f64);
    metrics::gauge!("crystal_queue_oldest_age_seconds").set(age);
}
