//! Accepted work survives power loss at any point.

use crystal::{
    domain::Delivery,
    queue::{AckOutcome, DeliveryQueue, QueueError},
};
use proptest::prelude::*;
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
use rstest::rstest;

use crate::{
    power_loss::PowerLossDisk,
    support::{AMPLE, TestResult, delivery, open},
};

const PROBE: TableDefinition<u64, u64> = TableDefinition::new("probe");

/// Shows that the simulated disk really loses commits that are not synced.
#[rstest]
#[case::synced(Durability::Immediate, true)]
#[case::unsynced(Durability::None, false)]
fn simulated_power_loss_drops_only_unsynced_commits(
    #[case] durability: Durability,
    #[case] should_survive: bool,
) -> TestResult {
    let disk = PowerLossDisk::default();
    let database = Database::builder().create_with_backend(disk.clone())?;
    let setup = database.begin_write()?;
    setup.open_table(PROBE)?;
    setup.commit()?;

    let mut transaction = database.begin_write()?;
    transaction.set_durability(durability)?;
    transaction.open_table(PROBE)?.insert(1, 1)?;
    transaction.commit()?;

    let recovered = Database::builder().create_with_backend(disk.after_power_loss(0))?;
    let survived = recovered.begin_read()?.open_table(PROBE)?.get(1)?.is_some();
    if survived != should_survive {
        return Err(format!("survived: {survived}, expected: {should_survive}").into());
    }
    Ok(())
}

/// Removes and returns everything in order.
fn drain(queue: &impl DeliveryQueue) -> Result<Vec<Delivery>, QueueError> {
    let mut drained = Vec::new();
    while let Some(head) = queue.head()? {
        queue.acknowledge(head.receipt())?;
        drained.push(head);
    }
    Ok(drained)
}

/// Runs enqueues and acknowledgements until the disk fails.
///
/// Returns the state promised to callers, and the state that the interrupted
/// operation would have produced.
fn run_until_failure(
    disk: &PowerLossDisk,
    steps: &[Option<u8>],
) -> Result<(Vec<Delivery>, Vec<Delivery>), QueueError> {
    let queue = open(disk.clone(), AMPLE)?;
    let mut promised: Vec<Delivery> = Vec::new();
    for step in steps {
        let mut attempted = promised.clone();
        let outcome = if let Some(byte) = step {
            let added = delivery(vec![*byte; 3_000]);
            attempted.push(added.clone());
            queue.enqueue(&added)
        } else if promised.is_empty() {
            Ok(())
        } else {
            let receipt = attempted.remove(0).receipt();
            queue.acknowledge(receipt).map(|_: AckOutcome| ())
        };
        if outcome.is_err() {
            return Ok((promised, attempted));
        }
        promised = attempted;
    }
    Ok((promised.clone(), promised))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn completed_operations_survive_power_loss(
        steps in prop::collection::vec(prop::option::weighted(0.7, any::<u8>()), 1..12),
        operations in 0_u32..160,
        survivors: u64,
    ) {
        let disk = PowerLossDisk::default();
        drop(open(disk.clone(), AMPLE).expect("a new queue opens"));
        disk.fail_after(operations);

        let (promised, attempted) = run_until_failure(&disk, &steps).unwrap_or_default();

        let recovered = open(disk.after_power_loss(survivors), AMPLE)
            .expect("the queue reopens after power loss");
        let found = drain(&recovered).expect("the recovered queue is readable");
        prop_assert!(
            found == promised || found == attempted,
            "found {} deliveries; {} were promised",
            found.len(),
            promised.len()
        );
    }
}
