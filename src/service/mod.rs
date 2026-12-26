//! The relay's rules: verify, store, release in order, and acknowledge.
//!
//! [`RelayService`] accepts and acknowledges deliveries. [`Subscription`]
//! releases them in order to one consumer, and [`Lifecycle`] decides when the
//! relay ends.

mod lifecycle;
mod store;
mod stream;

use std::time::Duration;

use bytes::Bytes;
use thiserror::Error;
use time::OffsetDateTime;

pub use self::{
    lifecycle::{Lifecycle, Status},
    stream::{StreamItem, Subscription},
};
use self::{store::Store, stream::ActiveStream};
use crate::{
    domain::{
        Delivery,
        DeliveryMetadata,
        GithubMetadata,
        ReceiptId,
        SignatureError,
        WebhookSecret,
    },
    queue::{AckOutcome, DeliveryQueue, QueueDepth, QueueError},
};

/// Reasons a delivery is not accepted.
#[derive(Debug, Error)]
pub enum AcceptError {
    /// The signature does not cover the body.
    #[error(transparent)]
    Signature(#[from] SignatureError),
    /// The queue refused the delivery.
    #[error(transparent)]
    Queue(#[from] QueueError),
}

/// Accepts deliveries and releases them to one consumer.
#[derive(Clone)]
pub struct RelayService {
    store: Store,
    active_stream: ActiveStream,
    lifecycle: Lifecycle,
    secret: WebhookSecret,
    now: fn() -> OffsetDateTime,
    new_receipt: fn() -> ReceiptId,
}

impl RelayService {
    /// Creates a service over `queue`.
    ///
    /// `now` supplies the time and `new_receipt` the receipts. The queue refuses
    /// a delivery whose receipt is in use. It does not remember older receipts,
    /// so `new_receipt` should never repeat one.
    pub fn new(
        queue: impl DeliveryQueue,
        secret: WebhookSecret,
        now: fn() -> OffsetDateTime,
        new_receipt: fn() -> ReceiptId,
    ) -> Self {
        Self {
            store: Store::new(queue),
            active_stream: ActiveStream::new(),
            lifecycle: Lifecycle::new(),
            secret,
            now,
            new_receipt,
        }
    }

    /// Verifies and durably stores a delivery.
    ///
    /// Dropping the returned future does not undo a commit already started. A
    /// storage failure stops the relay.
    ///
    /// # Errors
    ///
    /// Fails when the signature does not cover `body` or the queue refuses it.
    pub async fn accept(
        &self,
        github: GithubMetadata,
        body: Bytes,
    ) -> Result<ReceiptId, AcceptError> {
        self.secret.verify(&body, &github.signature)?;
        let receipt = (self.new_receipt)();
        let metadata = DeliveryMetadata {
            receipt_id: receipt,
            received_at: (self.now)(),
            github,
        };
        let delivery = Delivery { metadata, body };
        self.run_or_stop(move |store| store.enqueue(&delivery))
            .await?;
        Ok(receipt)
    }

    /// Removes the outstanding delivery if `receipt` identifies it.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable, which stops the relay.
    pub async fn acknowledge(&self, receipt: ReceiptId) -> Result<AckOutcome, QueueError> {
        self.run_or_stop(move |store| store.acknowledge(receipt))
            .await
    }

    /// Opens a stream and ends the one that was open before.
    #[must_use]
    pub fn take_over_stream(&self) -> Subscription { Subscription::take_over(self.clone()) }

    /// Reports how much is stored, and changes nothing.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable, which does not stop the relay. Use
    /// [`RelayService::check_storage`] when it should.
    pub async fn depth(&self) -> Result<QueueDepth, QueueError> {
        self.store.run(Store::depth).await
    }

    /// Measures the queue to find out whether storage still works.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable, which stops the relay even if the
    /// returned future has been dropped.
    pub async fn check_storage(&self) -> Result<QueueDepth, QueueError> {
        self.run_or_stop(Store::depth).await
    }

    /// Checks storage repeatedly, so that a failure stops even an idle relay.
    ///
    /// Completes only when a check has failed and the relay has stopped.
    pub async fn check_storage_every(&self, period: Duration) {
        while self.check_storage().await.is_ok() {
            tokio::time::sleep(period).await;
        }
    }

    /// Returns the time by the relay's clock.
    #[must_use]
    pub fn now(&self) -> OffsetDateTime { (self.now)() }

    /// Returns the status and the commands that end the relay.
    #[must_use]
    pub const fn lifecycle(&self) -> &Lifecycle { &self.lifecycle }

    /// Uses the queue, and stops the relay if storage fails.
    async fn run_or_stop<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Store) -> Result<T, QueueError> + Send + 'static,
    ) -> Result<T, QueueError> {
        let lifecycle = self.lifecycle.clone();
        // The caller may stop waiting, so the task records its own failure. Only
        // a panic is left to record afterwards.
        self.store
            .run(move |store| operation(store).inspect_err(|error| lifecycle.record_failure(error)))
            .await
            .inspect_err(|error| self.lifecycle.record_failure(error))
    }
}
