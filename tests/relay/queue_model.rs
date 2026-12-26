//! The queue behaves like a simple in-memory list, across restarts.

use std::collections::VecDeque;

use crystal::{
    adapters::redb_queue::RedbQueue,
    domain::{Delivery, ReceiptId},
    queue::{AckOutcome, DeliveryQueue, QueueError, QueueLimits},
};
use proptest::prelude::*;

use crate::{
    power_loss::PowerLossDisk,
    support::{delivery, open},
};

const LIMITS: QueueLimits = QueueLimits {
    deliveries: 4,
    bytes: 2_500,
};

#[derive(Clone, Debug)]
enum Step {
    Enqueue(usize),
    EnqueueKnownReceipt,
    AcknowledgeHead,
    AcknowledgeSecond,
    RepeatLast,
    AcknowledgeUnknown,
    Restart,
    LosePower(u64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0_usize..1_000).prop_map(Step::Enqueue),
        1 => Just(Step::EnqueueKnownReceipt),
        3 => Just(Step::AcknowledgeHead),
        1 => Just(Step::AcknowledgeSecond),
        1 => Just(Step::RepeatLast),
        1 => Just(Step::AcknowledgeUnknown),
        1 => Just(Step::Restart),
        1 => any::<u64>().prop_map(Step::LosePower),
    ]
}

/// The expected contents, in order.
#[derive(Default)]
struct Model {
    waiting: VecDeque<Delivery>,
    last: Option<ReceiptId>,
}

impl Model {
    fn bytes(&self) -> u64 { self.waiting.iter().map(record_size).sum() }

    /// Returns a receipt that is in use, if there is one.
    fn receipt_in_use(&self) -> Option<ReceiptId> {
        self.waiting.back().map(Delivery::receipt).or(self.last)
    }

    fn has_room_for(&self, added: &Delivery) -> bool {
        self.waiting.len() < 4 && self.bytes() + record_size(added) <= LIMITS.bytes
    }

    fn acknowledge(&mut self, receipt: ReceiptId) -> AckOutcome {
        if self.waiting.front().map(Delivery::receipt) == Some(receipt) {
            self.waiting.pop_front();
            self.last = Some(receipt);
            AckOutcome::Removed
        } else if self.last == Some(receipt) {
            AckOutcome::AlreadyRemoved
        } else {
            AckOutcome::Unknown
        }
    }

    fn receipt_for(&self, step: &Step) -> ReceiptId {
        let known = match step {
            Step::AcknowledgeHead => self.waiting.front().map(Delivery::receipt),
            Step::AcknowledgeSecond => self.waiting.get(1).map(Delivery::receipt),
            Step::RepeatLast => self.last,
            _ => None,
        };
        known.unwrap_or_else(ReceiptId::random)
    }
}

/// Returns the stored size of a delivery built by `support::delivery`.
pub fn record_size(delivery: &Delivery) -> u64 {
    let digest = "00".repeat(32);
    let before_digest = concat!(
        r#"{"receipt_id":"00000000-0000-0000-0000-000000000000","#,
        r#""received_at":"1970-01-01T00:00:00Z","delivery_id":"guid","event":"push","#,
        r#""signature_256":"sha256="#,
    );
    let after_digest = r#"","content_type":"application/json"}"#;
    (before_digest.len() + digest.len() + after_digest.len() + delivery.body.len()) as u64
}

struct Subject {
    disk: PowerLossDisk,
    queue: RedbQueue,
}

impl Subject {
    fn new(disk: PowerLossDisk) -> Result<Self, QueueError> {
        let queue = open(disk.clone(), LIMITS)?;
        Ok(Self { disk, queue })
    }

    fn restarted(self) -> Result<Self, QueueError> {
        drop(self.queue);
        // After a clean close nothing is left unsynced, so nothing is lost.
        Self::new(self.disk.after_power_loss(u64::MAX))
    }

    fn after_power_loss(self, survivors: u64) -> Result<Self, QueueError> {
        Self::new(self.disk.after_power_loss(survivors))
    }
}

fn enqueue(subject: &Subject, model: &mut Model, length: usize) -> Result<(), TestCaseError> {
    let added = delivery(vec![7; length]);
    let result = subject.queue.enqueue(&added);
    if model.has_room_for(&added) {
        prop_assert!(result.is_ok(), "a delivery within the limits is stored");
        model.waiting.push_back(added);
    } else {
        prop_assert!(
            matches!(result, Err(QueueError::Full)),
            "limits are enforced"
        );
    }
    Ok(())
}

fn enqueue_known_receipt(subject: &Subject, model: &Model) -> Result<(), TestCaseError> {
    let Some(receipt) = model.receipt_in_use() else {
        return Ok(());
    };
    let mut repeated = delivery(Vec::new());
    repeated.metadata.receipt_id = receipt;
    let result = subject.queue.enqueue(&repeated);
    let is_expected = if model.has_room_for(&repeated) {
        matches!(result, Err(QueueError::DuplicateReceipt))
    } else {
        matches!(result, Err(QueueError::Full))
    };
    prop_assert!(is_expected, "a receipt in use is refused: {:?}", result);
    Ok(())
}

fn check(subject: &Subject, model: &Model) -> Result<(), TestCaseError> {
    let head = subject.queue.head().expect("the head is readable");
    prop_assert_eq!(head.as_ref(), model.waiting.front(), "the oldest is first");
    let depth = subject.queue.depth().expect("the depth is readable");
    prop_assert_eq!(
        depth.deliveries,
        model.waiting.len() as u64,
        "count matches"
    );
    prop_assert_eq!(depth.bytes, model.bytes(), "size matches");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn queue_matches_the_model(steps in prop::collection::vec(step(), 1..40)) {
        let mut subject = Subject::new(PowerLossDisk::default()).expect("a new queue opens");
        let mut model = Model::default();
        for step in steps {
            match step {
                Step::Enqueue(length) => enqueue(&subject, &mut model, length)?,
                Step::EnqueueKnownReceipt => enqueue_known_receipt(&subject, &model)?,
                Step::Restart => subject = subject.restarted().expect("the queue reopens"),
                Step::LosePower(survivors) => {
                    subject = subject
                        .after_power_loss(survivors)
                        .expect("the queue recovers");
                }
                other => {
                    let receipt = model.receipt_for(&other);
                    let outcome = subject
                        .queue
                        .acknowledge(receipt)
                        .expect("acknowledgement is processed");
                    prop_assert_eq!(outcome, model.acknowledge(receipt), "outcome matches");
                }
            }
            check(&subject, &model)?;
        }
    }
}
