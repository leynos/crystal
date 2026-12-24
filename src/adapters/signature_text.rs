//! The text form of a signature: `sha256=` and 64 hexadecimal digits.
//!
//! GitHub's header, stored records and the consumer's events all use it.

use crate::domain::{Signature, SignatureError};

const PREFIX: &str = "sha256=";

/// Reads a signature, accepting digits in either case.
pub(super) fn parse(text: &str) -> Result<Signature, SignatureError> {
    text.strip_prefix(PREFIX)
        .ok_or(SignatureError::Malformed)
        .and_then(Signature::from_hex)
}

/// Writes a signature with lower-case digits, as GitHub does.
pub(super) fn write(signature: &Signature) -> String { format!("{PREFIX}{signature}") }
