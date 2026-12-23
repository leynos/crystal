//! An accepted GitHub delivery and the receipt that identifies it.

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// Opaque identifier of one accepted delivery.
///
/// # Examples
///
/// ```
/// use crystal::domain::ReceiptId;
///
/// let receipt = ReceiptId::random();
/// assert_eq!(
///     ReceiptId::parse(&receipt.to_string()),
///     Some(receipt),
///     "text form round-trips"
/// );
/// assert_eq!(
///     ReceiptId::parse("not-a-receipt"),
///     None,
///     "other text is refused"
/// );
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReceiptId(Uuid);

impl ReceiptId {
    /// Creates a receipt that no earlier delivery has used.
    #[must_use]
    pub fn random() -> Self { Self(Uuid::new_v4()) }

    /// Reads a receipt from its text form.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> { Uuid::parse_str(text).ok().map(Self) }

    /// Returns the receipt as an integer for storage.
    #[must_use]
    pub const fn as_u128(self) -> u128 { self.0.as_u128() }

    /// Restores a receipt from its stored integer.
    #[must_use]
    pub const fn from_u128(value: u128) -> Self { Self(Uuid::from_u128(value)) }
}

impl std::fmt::Display for ReceiptId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { self.0.fmt(f) }
}

/// Values copied from the headers GitHub sent.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GithubMetadata {
    /// GitHub's own delivery identifier, reused when GitHub redelivers.
    pub delivery_id: String,
    /// Event name, such as `check_run`.
    pub event: String,
    /// `X-Hub-Signature-256` exactly as received.
    pub signature_256: String,
    /// Media type of the body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Identifier of the webhook configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_id: Option<String>,
    /// Identifier of the resource that owns the webhook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_target_id: Option<String>,
    /// Kind of resource that owns the webhook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_target_type: Option<String>,
}

/// Everything the relay records about a delivery except its body.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeliveryMetadata {
    /// Receipt that acknowledges the delivery.
    pub receipt_id: ReceiptId,
    /// When the relay accepted the delivery.
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
    /// Values GitHub supplied.
    #[serde(flatten)]
    pub github: GithubMetadata,
}

/// A delivery whose signature has been verified.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Delivery {
    /// Identity and origin of the delivery.
    pub metadata: DeliveryMetadata,
    /// The exact bytes GitHub signed.
    pub body: Bytes,
}

impl Delivery {
    /// Returns the receipt that acknowledges this delivery.
    #[must_use]
    pub const fn receipt(&self) -> ReceiptId { self.metadata.receipt_id }
}
