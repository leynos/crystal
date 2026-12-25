//! One consumer's stream, and its takeover by a newer one.

use tokio::sync::watch;

use super::{
    RelayService,
    Status,
    store::{Changes, Store},
};
use crate::{
    domain::{Delivery, ReceiptId},
    queue::QueueError,
};

/// Something a stream must tell its consumer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StreamItem {
    /// The delivery to process and acknowledge.
    Delivery(Box<Delivery>),
    /// Another stream took over. This is the last item.
    Superseded,
}

/// Names the one stream that may send deliveries.
#[derive(Clone)]
pub(super) struct ActiveStream(watch::Sender<u64>);

impl ActiveStream {
    pub(super) fn new() -> Self { Self(watch::Sender::new(0)) }

    /// Makes a new stream the active one and returns its number.
    fn replace(&self) -> u64 {
        let mut number = 0;
        self.0.send_modify(|active| {
            *active = active.wrapping_add(1);
            number = *active;
        });
        number
    }
}

/// The delivery a stream has sent and is waiting to see acknowledged.
#[derive(Clone, Copy)]
struct Outstanding {
    receipt: ReceiptId,
    acknowledged: u64,
}

/// One consumer's ordered view of the queue.
///
/// Only one is active. [`RelayService::take_over_stream`] creates one, and so
/// ends the previous one.
pub struct Subscription {
    // Keeps every sender alive, so waiting on the receivers cannot fail.
    service: RelayService,
    changes: watch::Receiver<Changes>,
    status: watch::Receiver<Status>,
    active: watch::Receiver<u64>,
    number: u64,
    outstanding: Option<Outstanding>,
    is_finished: bool,
}

impl Subscription {
    pub(super) fn take_over(service: RelayService) -> Self {
        let number = service.active_stream.replace();
        Self {
            changes: service.store.watch(),
            status: service.lifecycle.watch(),
            active: service.active_stream.0.subscribe(),
            service,
            number,
            outstanding: None,
            is_finished: false,
        }
    }

    /// Waits for the next item, or returns `None` once the stream has ended.
    ///
    /// The next delivery follows only after the previous one is acknowledged.
    /// Dropping the returned future loses nothing.
    ///
    /// # Errors
    ///
    /// Fails when storage is unusable, which ends this stream and stops the
    /// relay, even if the returned future has been dropped.
    pub async fn next(&mut self) -> Result<Option<StreamItem>, QueueError> {
        while !self.is_finished {
            // Marking the changes as seen before reading the queue means that a
            // change made during the read wakes the wait below.
            let seen = *self.changes.borrow_and_update();
            let read = self
                .next_delivery(seen.acknowledged)
                .await
                .inspect_err(|_| self.is_finished = true)?;
            // The relay can stop, or another stream take over, during the read.
            let status = *self.status.borrow_and_update();
            let active = *self.active.borrow_and_update();
            if status != Status::Running {
                self.is_finished = true;
            } else if active != self.number {
                self.is_finished = true;
                tracing::info!("stream superseded");
                return Ok(Some(StreamItem::Superseded));
            } else if let Some(delivery) = read {
                return Ok(Some(StreamItem::Delivery(Box::new(delivery))));
            } else {
                self.changed().await;
            }
        }
        Ok(None)
    }

    /// Waits for anything that could give the stream something to do.
    async fn changed(&mut self) {
        tokio::select! {
            _ = self.changes.changed() => {}
            _ = self.status.changed() => {}
            _ = self.active.changed() => {}
        }
    }

    /// Reads the head unless it is still waiting for its acknowledgement.
    async fn next_delivery(&mut self, acknowledged: u64) -> Result<Option<Delivery>, QueueError> {
        let previous = self.outstanding;
        if previous.is_some_and(|sent| sent.acknowledged == acknowledged) {
            return Ok(None);
        }
        let Some(delivery) = self.service.run_or_stop(Store::head).await? else {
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
