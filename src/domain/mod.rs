//! Relay vocabulary: deliveries, receipts and signatures.

mod delivery;
mod signature;

pub use delivery::{Delivery, DeliveryMetadata, GithubMetadata, ReceiptId};
pub use signature::{Signature, SignatureError, WebhookSecret};
