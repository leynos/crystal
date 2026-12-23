//! Queue storage in a redb database.
//!
//! redb supplies synced commits and crash recovery. This module adds only the
//! order of deliveries and the rules for receipts.

use bytes::Bytes;
use camino::Utf8Path;
use redb::{
    Builder,
    Database,
    ReadableDatabase,
    ReadableTable,
    ReadableTableMetadata,
    StorageBackend,
    Table,
    TableDefinition,
    WriteTransaction,
};

use crate::{
    domain::{Delivery, DeliveryMetadata, ReceiptId},
    queue::{AckOutcome, DeliveryQueue, QueueDepth, QueueError, QueueLimits},
};

/// Format version, JSON metadata and body.
type Record = (u8, &'static [u8], &'static [u8]);

const DELIVERIES: TableDefinition<u64, Record> = TableDefinition::new("deliveries");
const STATE: TableDefinition<&str, u128> = TableDefinition::new("state");

const NEXT_SEQUENCE: &str = "next_sequence";
const PENDING_BYTES: &str = "pending_bytes";
const LAST_ACKNOWLEDGED: &str = "last_acknowledged";

const RECORD_VERSION: u8 = 1;
const CACHE_BYTES: usize = 64 * 1024 * 1024;

/// A [`DeliveryQueue`] stored in one redb database.
#[derive(Debug)]
pub struct RedbQueue {
    database: Database,
    limits: QueueLimits,
}

impl RedbQueue {
    /// Opens the database at `path`, creating or repairing it as needed.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be opened or its head cannot be read.
    pub fn open(path: &Utf8Path, limits: QueueLimits) -> Result<Self, QueueError> {
        let database = builder().create(path.as_std_path()).map_err(storage)?;
        Self::prepare(database, limits)
    }

    /// Opens a database held by `backend`, so tests can inject faults.
    ///
    /// # Errors
    ///
    /// Fails as [`RedbQueue::open`] does.
    pub fn with_backend(
        backend: impl StorageBackend,
        limits: QueueLimits,
    ) -> Result<Self, QueueError> {
        let database = builder().create_with_backend(backend).map_err(storage)?;
        Self::prepare(database, limits)
    }

    /// Creates missing tables and rejects a head this version cannot read.
    fn prepare(database: Database, limits: QueueLimits) -> Result<Self, QueueError> {
        let queue = Self { database, limits };
        let transaction = queue.begin_write()?;
        transaction.open_table(DELIVERIES).map_err(storage)?;
        transaction.open_table(STATE).map_err(storage)?;
        transaction.commit().map_err(storage)?;
        queue.head()?;
        Ok(queue)
    }

    /// Starts a synced transaction that recovers quickly after a crash.
    fn begin_write(&self) -> Result<WriteTransaction, QueueError> {
        let mut transaction = self.database.begin_write().map_err(storage)?;
        transaction.set_quick_repair(true);
        Ok(transaction)
    }

    /// Checks the limits and returns the new total of pending bytes.
    fn admit(&self, stored: u64, pending: u128, added: usize) -> Result<u128, QueueError> {
        let total = pending.saturating_add(added as u128);
        if stored >= self.limits.deliveries || total > u128::from(self.limits.bytes) {
            return Err(QueueError::Full);
        }
        Ok(total)
    }
}

impl DeliveryQueue for RedbQueue {
    fn enqueue(&self, delivery: &Delivery) -> Result<(), QueueError> {
        let metadata = serde_json::to_vec(&delivery.metadata).map_err(storage)?;
        let size = metadata.len().saturating_add(delivery.body.len());
        let transaction = self.begin_write()?;
        {
            let mut deliveries = transaction.open_table(DELIVERIES).map_err(storage)?;
            let mut state = transaction.open_table(STATE).map_err(storage)?;
            let stored = deliveries.len().map_err(storage)?;
            let total = self.admit(stored, read_state(&state, PENDING_BYTES)?, size)?;
            let sequence = u64::try_from(read_state(&state, NEXT_SEQUENCE)?)
                .map_err(|_| QueueError::Corrupt("sequence out of range"))?;
            let record = (RECORD_VERSION, metadata.as_slice(), delivery.body.as_ref());
            deliveries.insert(sequence, record).map_err(storage)?;
            write_state(&mut state, NEXT_SEQUENCE, u128::from(sequence) + 1)?;
            write_state(&mut state, PENDING_BYTES, total)?;
        }
        transaction.commit().map_err(storage)
    }

    fn head(&self) -> Result<Option<Delivery>, QueueError> {
        let transaction = self.database.begin_read().map_err(storage)?;
        let deliveries = transaction.open_table(DELIVERIES).map_err(storage)?;
        let first = deliveries.first().map_err(storage)?;
        first.map(|(_, record)| decode(record.value())).transpose()
    }

    fn acknowledge(&self, receipt: ReceiptId) -> Result<AckOutcome, QueueError> {
        let transaction = self.begin_write()?;
        let outcome = {
            let mut deliveries = transaction.open_table(DELIVERIES).map_err(storage)?;
            let mut state = transaction.open_table(STATE).map_err(storage)?;
            match head_if(&deliveries, receipt)? {
                Some(head) => {
                    deliveries.remove(head.sequence).map_err(storage)?;
                    let pending = read_state(&state, PENDING_BYTES)?.saturating_sub(head.size);
                    write_state(&mut state, PENDING_BYTES, pending)?;
                    write_state(&mut state, LAST_ACKNOWLEDGED, receipt.as_u128())?;
                    AckOutcome::Removed
                }
                None => outcome_for_other(&state, receipt)?,
            }
        };
        if outcome == AckOutcome::Removed {
            transaction.commit().map_err(storage)?;
        } else {
            transaction.abort().map_err(storage)?;
        }
        Ok(outcome)
    }

    fn depth(&self) -> Result<QueueDepth, QueueError> {
        let transaction = self.database.begin_read().map_err(storage)?;
        let deliveries = transaction.open_table(DELIVERIES).map_err(storage)?;
        let state = transaction.open_table(STATE).map_err(storage)?;
        let first = deliveries.first().map_err(storage)?;
        let oldest = first
            .map(|(_, record)| decode_metadata(record.value()))
            .transpose()?
            .map(|metadata| metadata.received_at);
        Ok(QueueDepth {
            deliveries: deliveries.len().map_err(storage)?,
            bytes: u64::try_from(read_state(&state, PENDING_BYTES)?).unwrap_or(u64::MAX),
            oldest,
        })
    }
}

/// Position and size of the record at the front of the queue.
struct Head {
    sequence: u64,
    size: u128,
}

fn builder() -> Builder {
    let mut builder = Builder::new();
    builder.set_cache_size(CACHE_BYTES);
    builder
}

/// Wraps any storage engine failure.
fn storage(error: impl std::error::Error + Send + Sync + 'static) -> QueueError {
    QueueError::Storage(Box::new(error))
}

/// Finds the head, provided that `receipt` identifies it.
fn head_if(
    deliveries: &impl ReadableTable<u64, Record>,
    receipt: ReceiptId,
) -> Result<Option<Head>, QueueError> {
    let Some((sequence, record)) = deliveries.first().map_err(storage)? else {
        return Ok(None);
    };
    let (_, metadata, body) = record.value();
    let matches = decode_metadata(record.value())?.receipt_id == receipt;
    Ok(matches.then(|| Head {
        sequence: sequence.value(),
        size: metadata.len().saturating_add(body.len()) as u128,
    }))
}

/// Classifies a receipt that does not identify the head.
fn outcome_for_other(
    state: &impl ReadableTable<&'static str, u128>,
    receipt: ReceiptId,
) -> Result<AckOutcome, QueueError> {
    let last = state.get(LAST_ACKNOWLEDGED).map_err(storage)?;
    let is_repeat = last.is_some_and(|value| value.value() == receipt.as_u128());
    Ok(if is_repeat {
        AckOutcome::AlreadyRemoved
    } else {
        AckOutcome::Unknown
    })
}

/// Reads a counter that starts at zero.
fn read_state(
    state: &impl ReadableTable<&'static str, u128>,
    name: &str,
) -> Result<u128, QueueError> {
    let value = state.get(name).map_err(storage)?;
    Ok(value.map_or(0, |guard| guard.value()))
}

fn write_state(
    state: &mut Table<'_, &'static str, u128>,
    name: &str,
    value: u128,
) -> Result<(), QueueError> {
    state.insert(name, value).map_err(storage)?;
    Ok(())
}

fn decode(record: (u8, &[u8], &[u8])) -> Result<Delivery, QueueError> {
    Ok(Delivery {
        metadata: decode_metadata(record)?,
        body: Bytes::copy_from_slice(record.2),
    })
}

fn decode_metadata(record: (u8, &[u8], &[u8])) -> Result<DeliveryMetadata, QueueError> {
    if record.0 != RECORD_VERSION {
        return Err(QueueError::Corrupt("unsupported record version"));
    }
    serde_json::from_slice(record.1).map_err(|_| QueueError::Corrupt("unreadable metadata"))
}
