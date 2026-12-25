//! What the relay promises while a storage operation is still running.

use std::{
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use crystal::{
    adapters::http::IngressLimits,
    domain::{Delivery, ReceiptId},
    queue::{AckOutcome, DeliveryQueue, QueueDepth, QueueError},
    service::{RelayService, Status, StreamItem},
};
use http_body_util::BodyExt;
use rstest::rstest;
use tokio::{sync::Notify, time::timeout};
use tower::ServiceExt;

use crate::{
    power_loss::PowerLossDisk,
    read_failure::BrokenQueue,
    support::{AMPLE, Relay, TestResult, open},
};

const PATIENCE: Duration = Duration::from_secs(10);
const BODY: &[u8] = &[b'x'; 64];

/// Holds storage operations back while it is closed.
#[derive(Default)]
struct Gate {
    is_closed: Mutex<bool>,
    opened: Condvar,
    reached: Notify,
}

impl Gate {
    fn close(&self) {
        *self
            .is_closed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
    }

    fn open(&self) {
        *self
            .is_closed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = false;
        self.opened.notify_all();
    }

    /// Announces an operation, then waits while the gate is closed.
    fn pass(&self) {
        self.reached.notify_one();
        let guard = self
            .is_closed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // The limit only keeps a failed test from hanging.
        drop(
            self.opened
                .wait_timeout_while(guard, PATIENCE, |is_closed| *is_closed),
        );
    }
}

/// A queue whose reads and commits pass a gate.
struct GatedQueue<Q> {
    queue: Q,
    gate: Arc<Gate>,
}

impl<Q: DeliveryQueue> DeliveryQueue for GatedQueue<Q> {
    fn enqueue(&self, delivery: &Delivery) -> Result<(), QueueError> {
        self.gate.pass();
        self.queue.enqueue(delivery)
    }

    fn head(&self) -> Result<Option<Delivery>, QueueError> {
        let head = self.queue.head();
        self.gate.pass();
        head
    }

    fn acknowledge(&self, receipt: ReceiptId) -> Result<AckOutcome, QueueError> {
        self.queue.acknowledge(receipt)
    }

    fn depth(&self) -> Result<QueueDepth, QueueError> {
        self.gate.pass();
        self.queue.depth()
    }
}

/// Starts a relay whose memory budget fits exactly one `BODY`.
fn gated_relay() -> TestResult<(Relay, Arc<Gate>)> { gated_relay_on(PowerLossDisk::default()) }

fn gated_relay_on(disk: PowerLossDisk) -> TestResult<(Relay, Arc<Gate>)> {
    let gate = Arc::new(Gate::default());
    let queue = GatedQueue {
        queue: open(disk, AMPLE)?,
        gate: Arc::clone(&gate),
    };
    let limits = IngressLimits {
        body_bytes: 64,
        concurrent_bytes: 64,
        body_timeout: Duration::from_millis(100),
        commit_timeout: Duration::from_millis(100),
    };
    Ok((Relay::over(queue, limits)?, gate))
}

#[tokio::test]
async fn unfinished_commit_keeps_its_share_of_the_memory_budget() {
    let (relay, gate) = gated_relay().expect("the relay starts");
    gate.close();
    let slow = relay.post(BODY).await.expect("the router answers");
    assert_eq!(
        slow.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "GitHub is not kept waiting for the commit"
    );
    let next = relay.post(BODY).await.expect("the router answers");
    assert_eq!(
        next.status(),
        StatusCode::REQUEST_TIMEOUT,
        "the stalled body still occupies the budget"
    );

    gate.open();
    let released = timeout(PATIENCE, async {
        while relay.post(BODY).await?.status() != StatusCode::ACCEPTED {}
        TestResult::Ok(())
    });
    released
        .await
        .expect("the budget is released when the commit ends")
        .expect("the router answers");
}

#[tokio::test]
async fn commit_that_fails_after_its_request_stops_the_relay() {
    let disk = PowerLossDisk::default();
    let (relay, gate) = gated_relay_on(disk.clone()).expect("the relay starts");
    gate.close();
    let slow = relay.post(BODY).await.expect("the router answers");
    assert_eq!(
        slow.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "the request ends before its commit"
    );
    let lifecycle = relay.service.lifecycle();
    assert_eq!(
        lifecycle.status(),
        Status::Running,
        "nothing has failed yet"
    );
    disk.fail_after(0);
    gate.open();
    timeout(PATIENCE, lifecycle.stopped())
        .await
        .expect("the failure is noticed although nobody waits for it");
    assert_eq!(lifecycle.status(), Status::Failed, "a restart is needed");
}

#[rstest]
#[case::stream("/v1/events")]
#[case::metrics("/metrics")]
#[tokio::test]
async fn read_that_fails_after_its_request_stops_the_relay(#[case] path: &str) {
    let gate = Arc::new(Gate::default());
    let queue = GatedQueue {
        queue: BrokenQueue,
        gate: Arc::clone(&gate),
    };
    let relay = Relay::over(queue, IngressLimits::default()).expect("the relay starts");
    gate.close();
    let request = Request::get(path)
        .body(Body::empty())
        .expect("the request is valid");
    let answer = relay.consumer.clone().oneshot(request);
    let client = tokio::spawn(async move {
        let response = answer.await.expect("the router answers");
        response.into_body().collect().await
    });
    timeout(PATIENCE, gate.reached.notified())
        .await
        .expect("the read starts");

    client.abort();
    let ended = client.await.expect_err("the client does not finish");
    assert!(ended.is_cancelled(), "the client leaves during the read");
    let lifecycle = relay.service.lifecycle();
    assert_eq!(
        lifecycle.status(),
        Status::Running,
        "nothing has failed yet"
    );
    gate.open();
    timeout(PATIENCE, lifecycle.stopped())
        .await
        .expect("the failure is noticed although nobody waits for it");
    assert_eq!(lifecycle.status(), Status::Failed, "a restart is needed");
}

/// Something that ends a stream.
#[derive(Clone, Copy, Debug)]
enum Ending {
    NewerStream,
    Stop,
}

impl Ending {
    fn apply(self, service: &RelayService) {
        match self {
            Self::NewerStream => drop(service.take_over_stream()),
            Self::Stop => service.lifecycle().stop(),
        }
    }
}

#[rstest]
#[case::replaced(Ending::NewerStream, Some(StreamItem::Superseded))]
#[case::stopped(Ending::Stop, None)]
#[tokio::test]
async fn stream_ended_during_a_read_sends_nothing_more(
    #[case] ending: Ending,
    #[case] expected: Option<StreamItem>,
) {
    let (relay, gate) = gated_relay().expect("the relay starts");
    relay.post(BODY).await.expect("the delivery is posted");
    // Forget the commit, so that the next notice comes from the read.
    gate.reached.notified().await;
    gate.close();

    let mut stream = relay.service.take_over_stream();
    let reading = tokio::spawn(async move { stream.next().await });
    gate.reached.notified().await;
    ending.apply(&relay.service);
    gate.open();

    let item = timeout(PATIENCE, reading).await.expect("the read ends");
    assert_eq!(
        item.expect("the stream does not panic")
            .expect("storage works"),
        expected,
        "{ending:?} takes effect before the delivery is sent"
    );
}
