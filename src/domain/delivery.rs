//! An accepted GitHub delivery and the receipt that identifies it.

use bytes::Bytes;
use time::OffsetDateTime;
use uuid::Uuid;

use super::Signature;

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
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ReceiptId(Uuid);

impl ReceiptId {
    /// Creates a receipt that no earlier delivery has used.
    #[must_use]
    pub fn random() -> Self { Self(Uuid::new_v4()) }

    /// Reads a receipt from its text form.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> { Uuid::parse_str(text).ok().map(Self) }
}

impl From<Uuid> for ReceiptId {
    fn from(value: Uuid) -> Self { Self(value) }
}

impl From<ReceiptId> for Uuid {
    fn from(receipt: ReceiptId) -> Self { receipt.0 }
}

impl std::fmt::Display for ReceiptId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { self.0.fmt(f) }
}

/// What GitHub says about a delivery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GithubMetadata {
    /// GitHub's own delivery identifier, reused when GitHub redelivers.
    pub delivery_id: String,
    /// Event name, such as `check_run`.
    pub event: String,
    /// Proof that GitHub sent the body.
    pub signature: Signature,
    /// Media type of the body.
    pub content_type: Option<String>,
    /// Identifier of the webhook configuration.
    pub hook_id: Option<String>,
    /// Identifier of the resource that owns the webhook.
    pub installation_target_id: Option<String>,
    /// Kind of resource that owns the webhook.
    pub installation_target_type: Option<String>,
}

/// Everything the relay records about a delivery except its body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryMetadata {
    /// Receipt that acknowledges the delivery.
    pub receipt_id: ReceiptId,
    /// When the relay accepted the delivery.
    pub received_at: OffsetDateTime,
    /// Values GitHub supplied.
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
