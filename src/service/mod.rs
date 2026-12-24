//! The relay's rules: verify, store, release in order, and acknowledge.

use std::sync::Arc;

use bytes::Bytes;
use thiserror::Error;
use time::OffsetDateTime;
use tokio::sync::watch;

use crate::{
    domain::{
        Delivery,
        DeliveryMetadata,
        GithubMetadata,
        ReceiptId,
        Signature,
        SignatureError,
        WebhookSecret,
    },
    queue::{AckOutcome, DeliveryQueue, QueueDepth, QueueError},
};

/// Whether the relay is accepting work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    /// Requests are served.
    Running,
    /// A shutdown was requested.
    Stopping,
    /// Storage failed, so the process must restart to reopen it.
    Failed,
}

/// Reasons a delivery is not accepted.
#[derive(Debug, Error)]
pub enum AcceptError {
    /// The signature is malformed or wrong.
    #[error(transparent)]
    Signature(#[from] SignatureError),
    /// The queue refused the delivery.
    #[error(transparent)]
    Queue(#[from] QueueError),
}

/// Something a stream must tell its consumer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StreamItem {
    /// The delivery to process and acknowledge.
    Delivery(Box<Delivery>),
    /// Another stream took over. This is the last item.
    Superseded,
}

/// State that waiting streams observe.
#[derive(Clone, Copy, Debug)]
struct Signals {
    status: Status,
    stored: u64,
    acknowledged: u64,
    active_stream: u64,
}

/// Queue access shared with blocking tasks, which can outlive a request.
struct Shared {
    queue: Box<dyn DeliveryQueue>,
    signals: watch::Sender<Signals>,
}

impl Shared {
    /// Records an unusable store. A full queue is an ordinary refusal.
    fn note_failure(&self, error: &QueueError) {
        if matches!(error, QueueError::Full) {
            return;
        }
        tracing::error!(%error, "storage failed; the relay must restart");
        self.signals
            .send_modify(|signals| signals.status = Status::Failed);
    }

    fn enqueue(&self, delivery: &Delivery) -> Result<(), QueueError> {
        self.queue.enqueue(delivery)?;
        self.signals
            .send_modify(|signals| signals.stored = signals.stored.wrapping_add(1));
        Ok(())
    }

    fn acknowledge(&self, receipt: ReceiptId) -> Result<AckOutcome, QueueError> {
        let outcome = self.queue.acknowledge(receipt)?;
        if outcome == AckOutcome::Removed {
            self.signals.send_modify(|signals| {
                signals.acknowledged = signals.acknowledged.wrapping_add(1);
            });
        }
        Ok(outcome)
    }
}

/// Accepts deliveries and releases them to one consumer.
#[derive(Clone)]
pub struct RelayService {
    shared: Arc<Shared>,
    secret: WebhookSecret,
    now: fn() -> OffsetDateTime,
    new_receipt: fn() -> ReceiptId,
}

impl RelayService {
    /// Creates a service over `queue`.
    ///
    /// `now` supplies the time. `new_receipt` must never repeat a receipt.
    pub fn new(
        queue: impl DeliveryQueue,
        secret: WebhookSecret,
        now: fn() -> OffsetDateTime,
        new_receipt: fn() -> ReceiptId,
    ) -> Self {
        let (signals, _) = watch::channel(Signals {
            status: Status::Running,
            stored: 0,
            acknowledged: 0,
            active_stream: 0,
        });
        Self {
            shared: Arc::new(Shared {
                queue: Box::new(queue),
                signals,
            }),
            secret,
            now,
            new_receipt,
        }
    }

    /// Verifies and durably stores a delivery.
    ///
    /// Dropping the returned future does not undo a commit already started.
    ///
    /// # Errors
    ///
    /// Fails when the signature does not cover `body` or the queue refuses it.
    pub async fn accept(
        &self,
        github: GithubMetadata,
        body: Bytes,
    ) -> Result<ReceiptId, AcceptError> {
        let signature = Signature::parse(&github.signature_256)?;
        self.secret.verify(&body, &signature)?;
        let receipt = (self.new_receipt)();
        let metadata = DeliveryMetadata {
            receipt_id: receipt,
            received_at: (self.now)(),
            github,
        };
        let delivery = Delivery { metadata, body };
        self.blocking(move |shared| shared.enqueue(&delivery))
            .await?;
        Ok(receipt)
    }

    /// Removes the outstanding delivery if `receipt` identifies it.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable.
    pub async fn acknowledge(&self, receipt: ReceiptId) -> Result<AckOutcome, QueueError> {
        self.blocking(move |shared| shared.acknowledge(receipt))
            .await
    }

    /// Returns the time by the relay's clock.
    #[must_use]
    pub fn now(&self) -> OffsetDateTime { (self.now)() }

    /// Reports how much is stored.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable. That stops the relay, even though this
    /// only reads, because a restart may repair storage before GitHub sends the
    /// next delivery.
    pub async fn depth(&self) -> Result<QueueDepth, QueueError> {
        self.blocking(|shared| shared.queue.depth()).await
    }

    /// Opens a stream, ending any earlier one.
    #[must_use]
    pub fn subscribe(&self) -> Subscription {
        let mut stream = 0;
        self.shared.signals.send_modify(|signals| {
            signals.active_stream = signals.active_stream.wrapping_add(1);
            stream = signals.active_stream;
        });
        Subscription {
            signals: self.shared.signals.subscribe(),
            service: self.clone(),
            stream,
            outstanding: None,
            is_finished: false,
        }
    }

    /// Returns the current status.
    #[must_use]
    pub fn status(&self) -> Status { self.shared.signals.borrow().status }

    /// Ends every stream. A recorded failure is kept.
    pub fn stop(&self) {
        self.shared.signals.send_modify(|signals| {
            if signals.status == Status::Running {
                signals.status = Status::Stopping;
            }
        });
    }

    /// Waits until the relay stops or fails.
    pub async fn stopped(&self) {
        let mut signals = self.shared.signals.subscribe();
        // The sender lives in `self`, so this cannot fail while waiting.
        signals
            .wait_for(|current| current.status != Status::Running)
            .await
            .ok();
    }

    /// Runs a queue operation away from the async executor.
    async fn blocking<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Shared) -> Result<T, QueueError> + Send + 'static,
    ) -> Result<T, QueueError> {
        let shared = Arc::clone(&self.shared);
        let task = tokio::task::spawn_blocking(move || {
            operation(&shared).inspect_err(|error| shared.note_failure(error))
        });
        task.await.unwrap_or_else(|error| {
            let failure = QueueError::Storage(Box::new(error));
            self.shared.note_failure(&failure);
            Err(failure)
        })
    }
}

/// The delivery a stream has sent and is waiting to see acknowledged.
#[derive(Clone, Copy)]
struct Outstanding {
    receipt: ReceiptId,
    acknowledged: u64,
}

/// One consumer's ordered view of the queue.
pub struct Subscription {
    service: RelayService,
    signals: watch::Receiver<Signals>,
    stream: u64,
    outstanding: Option<Outstanding>,
    is_finished: bool,
}

impl Subscription {
    /// Waits for the next item, or returns `None` once the stream has ended.
    ///
    /// The next delivery follows only after the previous one is acknowledged.
    /// Dropping the returned future loses nothing.
    pub async fn next(&mut self) -> Option<StreamItem> {
        while !self.is_finished {
            // Marking the signals as seen before reading the queue means that a
            // change made during the read wakes the wait below.
            let seen = *self.signals.borrow_and_update();
            let read = self.next_delivery(seen.acknowledged).await;
            // The relay can stop, or another stream take over, during the read.
            let current = *self.signals.borrow();
            if current.status != Status::Running || read.is_err() {
                self.is_finished = true;
            } else if current.active_stream != self.stream {
                self.is_finished = true;
                tracing::info!("stream superseded");
                return Some(StreamItem::Superseded);
            } else if let Ok(Some(delivery)) = read {
                return Some(StreamItem::Delivery(Box::new(delivery)));
            } else if self.signals.changed().await.is_err() {
                self.is_finished = true;
            }
        }
        None
    }

    /// Reads the head unless it is still waiting for its acknowledgement.
    async fn next_delivery(&mut self, acknowledged: u64) -> Result<Option<Delivery>, QueueError> {
        let previous = self.outstanding;
        if previous.is_some_and(|sent| sent.acknowledged == acknowledged) {
            return Ok(None);
        }
        let head = self.service.blocking(|shared| shared.queue.head()).await?;
        let Some(delivery) = head else {
            return Ok(None);
        };
        let receipt = delivery.receipt();
        self.outstanding = Some(Outstanding {
            receipt,
            acknowledged,
        });
        Ok(previous
            .is_none_or(|sent| sent.receipt != receipt)
            .then_some(delivery))
    }
}
