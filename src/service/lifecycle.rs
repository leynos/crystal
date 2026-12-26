//! Whether the relay is running, and the commands that end it.

use tokio::sync::watch;

use crate::queue::QueueError;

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

/// The relay's status, shared by everything that reads or changes it.
#[derive(Clone, Debug)]
pub struct Lifecycle(watch::Sender<Status>);

impl Lifecycle {
    pub(super) fn new() -> Self { Self(watch::Sender::new(Status::Running)) }

    /// Returns the current status.
    #[must_use]
    pub fn status(&self) -> Status { *self.0.borrow() }

    /// Ends every stream. A recorded failure is kept.
    pub fn stop(&self) {
        self.0.send_if_modified(|status| {
            let was_running = *status == Status::Running;
            if was_running {
                *status = Status::Stopping;
            }
            was_running
        });
    }

    /// Stops the relay because its storage is unusable.
    ///
    /// The queue still works after refusing a delivery, so a refusal changes
    /// nothing.
    pub fn record_failure(&self, error: &QueueError) {
        if matches!(error, QueueError::Full | QueueError::DuplicateReceipt) {
            return;
        }
        let is_first = self
            .0
            .send_if_modified(|status| std::mem::replace(status, Status::Failed) != Status::Failed);
        if is_first {
            tracing::error!(%error, "storage failed; the relay must restart");
        }
    }

    /// Waits until the relay stops or fails.
    pub async fn stopped(&self) {
        // The sender lives in `self`, so this cannot fail while waiting.
        self.watch()
            .wait_for(|status| *status != Status::Running)
            .await
            .ok();
    }

    /// Observes later changes of the status.
    pub(super) fn watch(&self) -> watch::Receiver<Status> { self.0.subscribe() }
}
