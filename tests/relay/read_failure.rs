//! Which failures stop the relay, so that a restart can reopen storage.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use crystal::{
    adapters::http::IngressLimits,
    domain::{Delivery, ReceiptId},
    queue::{AckOutcome, DeliveryQueue, QueueDepth, QueueError},
    server::{self, ServerError, Site, Sites},
    service::Status,
};
use tokio::{net::TcpListener, time::timeout};
use tower::ServiceExt;

use crate::support::{Relay, TestResult};

/// A queue that can be neither read nor acknowledged.
pub struct BrokenQueue;

impl DeliveryQueue for BrokenQueue {
    fn enqueue(&self, _: &Delivery) -> Result<(), QueueError> { Ok(()) }

    fn head(&self) -> Result<Option<Delivery>, QueueError> { Err(failure()) }

    fn acknowledge(&self, _: ReceiptId) -> Result<AckOutcome, QueueError> { Err(failure()) }

    fn depth(&self) -> Result<QueueDepth, QueueError> { Err(failure()) }
}

/// An empty queue whose storage fails once the flag is set.
struct FailsLater(Arc<AtomicBool>);

impl DeliveryQueue for FailsLater {
    fn enqueue(&self, _: &Delivery) -> Result<(), QueueError> { Ok(()) }

    fn head(&self) -> Result<Option<Delivery>, QueueError> { Ok(None) }

    fn acknowledge(&self, _: ReceiptId) -> Result<AckOutcome, QueueError> {
        Ok(AckOutcome::Unknown)
    }

    fn depth(&self) -> Result<QueueDepth, QueueError> {
        if self.0.load(Ordering::SeqCst) {
            return Err(failure());
        }
        Ok(QueueDepth::default())
    }
}

/// Serves `router` on a free port.
async fn site(router: Router) -> std::io::Result<Site> {
    Ok(Site {
        listener: TcpListener::bind("127.0.0.1:0").await?,
        router,
    })
}

fn failure() -> QueueError {
    QueueError::Storage(Box::new(std::io::Error::other("the disk failed")))
}

fn relay() -> TestResult<Relay> { Relay::over(BrokenQueue, IngressLimits::default()) }

#[tokio::test]
async fn failed_depth_does_not_stop_the_relay() {
    let relay = relay().expect("the relay starts");
    relay.service.depth().await.expect_err("the read fails");
    let lifecycle = relay.service.lifecycle();
    assert_eq!(lifecycle.status(), Status::Running, "a query stops nothing");
    let checked = relay.service.check_storage().await;
    checked.expect_err("the check fails");
    assert_eq!(lifecycle.status(), Status::Failed, "the command does");
    lifecycle.stop();
    assert_eq!(lifecycle.status(), Status::Failed, "a failure is kept");
}

#[tokio::test]
async fn failed_acknowledgement_stops_the_relay() {
    let relay = relay().expect("the relay starts");
    let answer = relay.acknowledge(&ReceiptId::random().to_string()).await;
    assert_eq!(
        answer.expect("the router answers"),
        StatusCode::SERVICE_UNAVAILABLE,
        "the failure is not hidden"
    );
    assert_eq!(
        relay.service.lifecycle().status(),
        Status::Failed,
        "a restart is needed"
    );
}

#[tokio::test]
async fn failed_metrics_request_does_not_stop_the_relay() {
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
        relay.service.lifecycle().status(),
        Status::Running,
        "a query stops nothing"
    );
}

#[tokio::test]
async fn failed_check_stops_an_idle_relay() {
    let relay = relay().expect("the relay starts");
    let sites = Sites {
        ingress: site(relay.ingress).await.expect("a free port"),
        consumer: site(relay.consumer).await.expect("a free port"),
    };
    let running = server::run(&relay.service, sites, std::future::pending());
    let result = timeout(Duration::from_secs(5), running)
        .await
        .expect("the relay stops without a request");
    assert!(
        matches!(result, Err(ServerError::Storage)),
        "the reason is lost: {result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn storage_is_checked_again_after_each_period() {
    let failing = Arc::new(AtomicBool::new(false));
    let queue = FailsLater(Arc::clone(&failing));
    let relay = Relay::over(queue, IngressLimits::default()).expect("the relay starts");
    let period = Duration::from_secs(60);
    let mut checks = std::pin::pin!(relay.service.check_storage_every(period));
    let early = timeout(Duration::from_secs(150), checks.as_mut()).await;
    early.expect_err("working storage never ends the checks");
    let lifecycle = relay.service.lifecycle();
    assert_eq!(lifecycle.status(), Status::Running, "nothing has failed");
    failing.store(true, Ordering::SeqCst);
    timeout(Duration::from_secs(61), checks)
        .await
        .expect("the next check finds the failure");
    assert_eq!(lifecycle.status(), Status::Failed, "a restart is needed");
}

#[tokio::test]
async fn failed_head_is_distinct_from_the_end_of_the_stream() {
    let relay = relay().expect("the relay starts");
    let mut stream = relay.service.take_over_stream();
    let error = stream.next().await.expect_err("the read fails");
    assert!(matches!(error, QueueError::Storage(_)), "found {error:?}");
    let end = stream.next().await.expect("nothing more is read");
    assert_eq!(end, None, "the stream has ended");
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
        relay.service.lifecycle().status(),
        Status::Failed,
        "a restart is needed"
    );
}
