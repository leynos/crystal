//! The stored form of a delivery.
//!
//! The database keeps this layout, not the domain's, so a domain type can
//! change without making stored deliveries unreadable. A change here needs a
//! new [`VERSION`].

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use super::signature_text::{self, MalformedSignature};
use crate::{
    domain::{Delivery, DeliveryMetadata, GithubMetadata},
    queue::QueueError,
};

/// Format version, JSON metadata and body.
pub(super) type Record = (u8, &'static [u8], &'static [u8]);

/// The layout that this program writes and reads.
pub(super) const VERSION: u8 = 1;

/// The JSON metadata in a record.
#[derive(Serialize, Deserialize)]
struct StoredMetadata {
    receipt_id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    delivery_id: String,
    event: String,
    signature_256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hook_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installation_target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installation_target_type: Option<String>,
}

impl From<DeliveryMetadata> for StoredMetadata {
    fn from(metadata: DeliveryMetadata) -> Self {
        let github = metadata.github;
        Self {
            receipt_id: metadata.receipt_id.into(),
            received_at: metadata.received_at,
            delivery_id: github.delivery_id,
            event: github.event,
            signature_256: signature_text::write(github.signature),
            content_type: github.content_type,
            hook_id: github.hook_id,
            installation_target_id: github.installation_target_id,
            installation_target_type: github.installation_target_type,
        }
    }
}

impl TryFrom<StoredMetadata> for DeliveryMetadata {
    type Error = MalformedSignature;

    fn try_from(stored: StoredMetadata) -> Result<Self, Self::Error> {
        Ok(Self {
            receipt_id: stored.receipt_id.into(),
            received_at: stored.received_at,
            github: GithubMetadata {
                delivery_id: stored.delivery_id,
                event: stored.event,
                signature: signature_text::parse(&stored.signature_256)?,
                content_type: stored.content_type,
                hook_id: stored.hook_id,
                installation_target_id: stored.installation_target_id,
                installation_target_type: stored.installation_target_type,
            },
        })
    }
}

/// Encodes the metadata part of a record.
pub(super) fn encode_metadata(metadata: &DeliveryMetadata) -> Result<Vec<u8>, QueueError> {
    serde_json::to_vec(&StoredMetadata::from(metadata.clone()))
        .map_err(|error| QueueError::Storage(Box::new(error)))
}

/// Reads a whole record.
pub(super) fn decode(record: (u8, &[u8], &[u8])) -> Result<Delivery, QueueError> {
    Ok(Delivery {
        metadata: decode_metadata(record)?,
        body: Bytes::copy_from_slice(record.2),
    })
}

/// Reads the metadata part of a record.
pub(super) fn decode_metadata(record: (u8, &[u8], &[u8])) -> Result<DeliveryMetadata, QueueError> {
    if record.0 != VERSION {
        return Err(QueueError::Corrupt("unsupported record version"));
    }
    let stored: StoredMetadata =
        serde_json::from_slice(record.1).map_err(|_| QueueError::Corrupt("unreadable metadata"))?;
    DeliveryMetadata::try_from(stored).map_err(|_| QueueError::Corrupt("unreadable signature"))
}
