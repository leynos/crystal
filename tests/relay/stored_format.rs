//! The database's layout, which outlives any one version of the program.

use crystal::{
    adapters::signature_text,
    domain::{Delivery, DeliveryMetadata, GithubMetadata, ReceiptId},
    queue::{DeliveryQueue, QueueError},
};
use redb::{Database, TableDefinition};
use rstest::rstest;
use time::macros::datetime;
use uuid::uuid;

use crate::{
    power_loss::PowerLossDisk,
    support::{AMPLE, TestResult, open},
};

const DELIVERIES: TableDefinition<u64, (u8, &[u8], &[u8])> = TableDefinition::new("deliveries");
const METADATA: &str = concat!(
    r#"{"receipt_id":"7f0c2f0e-6d0b-4c1c-9a3a-0b8f2c6f4f55","#,
    r#""received_at":"2026-01-02T03:04:05Z","delivery_id":"guid","event":"push","#,
    r#""signature_256":"sha256=757107ea0eb2509fc211221cce984b8a"#,
    r#"37570b6d7586c22c46f4379c8b043e17","hook_id":"42"}"#,
);

/// Returns a disk holding one record of each version, in order.
fn disk_holding(versions: &[u8]) -> TestResult<PowerLossDisk> { disk_with(versions, METADATA) }

fn disk_with(versions: &[u8], metadata: &str) -> TestResult<PowerLossDisk> {
    let disk = PowerLossDisk::default();
    let database = Database::builder().create_with_backend(disk.clone())?;
    let transaction = database.begin_write()?;
    {
        let mut deliveries = transaction.open_table(DELIVERIES)?;
        for (sequence, version) in (0..).zip(versions) {
            deliveries.insert(
                sequence,
                (*version, metadata.as_bytes(), b"body".as_slice()),
            )?;
        }
    }
    transaction.commit()?;
    Ok(disk)
}

#[test]
fn version_1_records_stay_readable() {
    let disk = disk_holding(&[1]).expect("the record is written");
    let queue = open(disk, AMPLE).expect("the queue opens");
    let expected = Delivery {
        metadata: DeliveryMetadata {
            receipt_id: ReceiptId::from(uuid!("7f0c2f0e-6d0b-4c1c-9a3a-0b8f2c6f4f55")),
            received_at: datetime!(2026-01-02 03:04:05 UTC),
            github: GithubMetadata {
                delivery_id: "guid".to_owned(),
                event: "push".to_owned(),
                signature: signature_text::parse(
                    "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17",
                )
                .expect("the digest is well formed"),
                content_type: None,
                hook_id: Some("42".to_owned()),
                installation_target_id: None,
                installation_target_type: None,
            },
        },
        body: "body".into(),
    };
    let head = queue.head().expect("the head is readable");
    assert_eq!(head, Some(expected), "every stored field is restored");
}

#[rstest]
#[case::at_the_head(&[2])]
#[case::behind_known_records(&[1, 1, 2])]
fn later_versions_stop_startup(#[case] versions: &[u8]) {
    let disk = disk_holding(versions).expect("the records are written");
    let error = open(disk, AMPLE).expect_err("the queue does not open");
    assert!(
        matches!(error, QueueError::Corrupt("unsupported record version")),
        "unexpected error: {error:?}"
    );
}

#[test]
fn unreadable_signature_stops_startup() {
    let damaged = METADATA.replace("sha256=75", "sha256=");
    let disk = disk_with(&[1], &damaged).expect("the record is written");
    let error = open(disk, AMPLE).expect_err("the queue does not open");
    assert!(
        matches!(error, QueueError::Corrupt("unreadable signature")),
        "unexpected error: {error:?}"
    );
}
