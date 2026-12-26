//! Builders shared by the relay tests.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use bytes::Bytes;
use crystal::{
    adapters::{
        http::{IngressLimits, consumer_router, ingress_router},
        redb_queue::RedbQueue,
    },
    domain::{Delivery, DeliveryMetadata, GithubMetadata, ReceiptId, Signature, WebhookSecret},
    queue::{DeliveryQueue, QueueError, QueueLimits},
    service::RelayService,
};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use metrics_exporter_prometheus::PrometheusBuilder;
use sha2::Sha256;
use time::OffsetDateTime;
use tower::ServiceExt;

use crate::power_loss::PowerLossDisk;

pub const SECRET: &[u8] = b"test-secret";

pub const AMPLE: QueueLimits = QueueLimits {
    deliveries: 1_000,
    bytes: 1 << 30,
};

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Signs `body` as GitHub does.
pub fn sign(body: &[u8]) -> TestResult<String> {
    let digest = Hmac::<Sha256>::new_from_slice(SECRET)?
        .chain_update(body)
        .finalize();
    Ok(format!("sha256={}", hex::encode(digest.into_bytes())))
}

/// Builds a stored delivery without going through HTTP.
pub fn delivery(body: Vec<u8>) -> Delivery {
    Delivery {
        metadata: DeliveryMetadata {
            receipt_id: ReceiptId::random(),
            received_at: OffsetDateTime::UNIX_EPOCH,
            github: GithubMetadata {
                delivery_id: "guid".to_owned(),
                event: "push".to_owned(),
                signature: Signature::from([0; 32]),
                content_type: Some("application/json".to_owned()),
                hook_id: None,
                installation_target_id: None,
                installation_target_type: None,
            },
        },
        body: Bytes::from(body),
    }
}

/// Both routers over one service.
pub struct Relay {
    pub service: RelayService,
    pub ingress: Router,
    pub consumer: Router,
}

impl Relay {
    pub fn new(limits: QueueLimits, ingress_limits: IngressLimits) -> TestResult<Self> {
        Self::on_disk(PowerLossDisk::default(), limits, ingress_limits)
    }

    pub fn on_disk(
        disk: PowerLossDisk,
        limits: QueueLimits,
        ingress_limits: IngressLimits,
    ) -> TestResult<Self> {
        Self::over(open(disk, limits)?, ingress_limits)
    }

    pub fn over(queue: impl DeliveryQueue, ingress_limits: IngressLimits) -> TestResult<Self> {
        let secret = WebhookSecret::new(SECRET)?;
        let service = RelayService::new(queue, secret, OffsetDateTime::now_utc, ReceiptId::random);
        let handle = PrometheusBuilder::new().build_recorder().handle();
        Ok(Self {
            ingress: ingress_router(service.clone(), ingress_limits),
            consumer: consumer_router(service.clone(), handle),
            service,
        })
    }

    /// Posts a correctly signed delivery.
    pub async fn post(&self, body: &[u8]) -> TestResult<Response> {
        let request = signed_request(body)?;
        Ok(self.ingress.clone().oneshot(request).await?)
    }

    pub async fn acknowledge(&self, receipt: &str) -> TestResult<StatusCode> {
        let request = Request::post(format!("/v1/receipts/{receipt}/ack")).body(Body::empty())?;
        Ok(self.consumer.clone().oneshot(request).await?.status())
    }

    pub async fn events(&self) -> TestResult<EventReader> {
        let request = Request::get("/v1/events").body(Body::empty())?;
        let response = self.consumer.clone().oneshot(request).await?;
        Ok(EventReader {
            body: response.into_body(),
        })
    }
}

/// Builds a correctly signed request.
pub fn signed_request(body: &[u8]) -> TestResult<Request<Body>> {
    Ok(Request::post("/webhooks/github")
        .header("x-hub-signature-256", sign(body)?)
        .header("x-github-delivery", "guid")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header("content-length", body.len())
        .body(Body::from(body.to_vec()))?)
}

pub fn open(disk: PowerLossDisk, limits: QueueLimits) -> Result<RedbQueue, QueueError> {
    RedbQueue::with_backend(disk, limits)
}

/// One event as a client sees it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceivedEvent {
    pub name: String,
    pub id: String,
    pub data: serde_json::Value,
}

/// Splits event text into fields.
pub fn parse_event(text: &str) -> TestResult<ReceivedEvent> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
            .unwrap_or_default()
            .to_owned()
    };
    Ok(ReceivedEvent {
        name: field("event"),
        id: field("id"),
        data: serde_json::from_str(&field("data"))?,
    })
}

/// Reads events from a response body.
pub struct EventReader {
    body: Body,
}

impl EventReader {
    /// Returns the next event, or `None` when the stream ends.
    pub async fn next(&mut self) -> TestResult<Option<ReceivedEvent>> {
        while let Some(frame) = self.body.frame().await {
            let data = frame?.into_data().map_err(|_| "unexpected trailers")?;
            // A comment, which keeps an idle stream open, is not an event.
            if !data.starts_with(b":") {
                return parse_event(std::str::from_utf8(&data)?).map(Some);
            }
        }
        Ok(None)
    }
}
