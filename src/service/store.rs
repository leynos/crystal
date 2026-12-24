//! Queue access away from the async executor, and notice of each change.

use std::sync::Arc;

use tokio::sync::watch;

use crate::{
    domain::{Delivery, ReceiptId},
    queue::{AckOutcome, DeliveryQueue, QueueDepth, QueueError},
};

/// How often the queue has changed, which waiting streams observe.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Changes {
    pub(super) stored: u64,
    pub(super) acknowledged: u64,
}

struct Inner {
    queue: Box<dyn DeliveryQueue>,
    changes: watch::Sender<Changes>,
}

/// The queue, shared with blocking tasks that can outlive a request.
#[derive(Clone)]
pub(super) struct Store(Arc<Inner>);

impl Store {
    pub(super) fn new(queue: impl DeliveryQueue) -> Self {
        Self(Arc::new(Inner {
            queue: Box::new(queue),
            changes: watch::Sender::new(Changes::default()),
        }))
    }

    /// Observes later changes of the queue.
    pub(super) fn watch(&self) -> watch::Receiver<Changes> { self.0.changes.subscribe() }

    /// Appends a delivery. This blocks, so call it within [`Store::run`].
    pub(super) fn enqueue(&self, delivery: &Delivery) -> Result<(), QueueError> {
        self.0.queue.enqueue(delivery)?;
        self.0
            .changes
            .send_modify(|changes| changes.stored = changes.stored.wrapping_add(1));
        Ok(())
    }

    /// Removes the head. This blocks, so call it within [`Store::run`].
    pub(super) fn acknowledge(&self, receipt: ReceiptId) -> Result<AckOutcome, QueueError> {
        let outcome = self.0.queue.acknowledge(receipt)?;
        if outcome == AckOutcome::Removed {
            self.0.changes.send_modify(|changes| {
                changes.acknowledged = changes.acknowledged.wrapping_add(1);
            });
        }
        Ok(outcome)
    }

    /// Reads the oldest delivery, and changes nothing.
    pub(super) async fn head(&self) -> Result<Option<Delivery>, QueueError> {
        self.run(|store| store.0.queue.head()).await
    }

    /// Measures the queue, and changes nothing.
    pub(super) async fn depth(&self) -> Result<QueueDepth, QueueError> {
        self.run(|store| store.0.queue.depth()).await
    }

    /// Runs an operation away from the async executor.
    ///
    /// Dropping the returned future does not stop an operation that has begun.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Self) -> Result<T, QueueError> + Send + 'static,
    ) -> Result<T, QueueError> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || operation(&store))
            .await
            .unwrap_or_else(|error| Err(QueueError::Storage(Box::new(error))))
    }
}
