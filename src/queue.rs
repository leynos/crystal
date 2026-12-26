//! The storage port: an ordered, durable queue with one outstanding head.

use thiserror::Error;
use time::OffsetDateTime;

use crate::domain::{Delivery, ReceiptId};

/// Result of acknowledging a receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AckOutcome {
    /// The head was removed.
    Removed,
    /// The receipt was the most recent one removed, so nothing changed.
    AlreadyRemoved,
    /// The receipt is neither the head nor the most recent one removed.
    Unknown,
}

/// How much the queue holds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QueueDepth {
    /// Number of stored deliveries.
    pub deliveries: u64,
    /// Total size of their records.
    pub bytes: u64,
    /// When the head was accepted.
    pub oldest: Option<OffsetDateTime>,
}

/// Largest amount the queue may hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueueLimits {
    /// Greatest number of deliveries.
    pub deliveries: u64,
    /// Greatest total record size.
    pub bytes: u64,
}

/// Failures reported by a queue.
#[derive(Debug, Error)]
pub enum QueueError {
    /// Accepting the delivery would exceed a limit. The queue still works.
    #[error("queue is full")]
    Full,
    /// The receipt identifies another delivery. The queue still works.
    #[error("receipt is already in use")]
    DuplicateReceipt,
    /// Stored data cannot be interpreted.
    #[error("stored data is not usable: {0}")]
    Corrupt(&'static str),
    /// The storage engine failed and must be reopened.
    #[error("storage failed")]
    Storage(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Ordered, durable storage for deliveries.
///
/// Implementations may block. A successful `enqueue` or `acknowledge` must
/// survive a crash or loss of power that happens after it returns.
pub trait DeliveryQueue: Send + Sync + 'static {
    /// Appends a delivery whose receipt is not in use.
    ///
    /// A receipt is in use while its delivery is stored, and while it is the
    /// most recent one removed.
    ///
    /// # Errors
    ///
    /// Returns [`QueueError::Full`] at a limit, [`QueueError::DuplicateReceipt`]
    /// for a receipt in use, or another variant when storage is unusable.
    fn enqueue(&self, delivery: &Delivery) -> Result<(), QueueError>;

    /// Returns the oldest delivery without removing it.
    ///
    /// This changes nothing. The caller decides what follows from a failure.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable.
    fn head(&self) -> Result<Option<Delivery>, QueueError>;

    /// Removes the head if `receipt` identifies it.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable.
    fn acknowledge(&self, receipt: ReceiptId) -> Result<AckOutcome, QueueError>;

    /// Reports how much is stored.
    ///
    /// This changes nothing. The caller decides what follows from a failure.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable.
    fn depth(&self) -> Result<QueueDepth, QueueError>;
}
