//! The text form of a signature: `sha256=` and 64 hexadecimal digits.
//!
//! GitHub's header, stored records and the consumer's events all use it.

use thiserror::Error;

use crate::domain::Signature;

const PREFIX: &str = "sha256=";

/// Text that is not `sha256=` and 64 hexadecimal digits.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
#[error("signature is malformed")]
pub struct MalformedSignature;

/// Reads a signature, accepting digits in either case.
///
/// # Errors
///
/// Fails for any other shape.
///
/// # Examples
///
/// ```
/// use crystal::adapters::signature_text::{MalformedSignature, parse, write};
///
/// let text = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
/// assert_eq!(
///     parse(text).map(write).as_deref(),
///     Ok(text),
///     "it round-trips"
/// );
/// assert_eq!(
///     parse("sha1=00"),
///     Err(MalformedSignature),
///     "others are refused"
/// );
/// ```
pub fn parse(text: &str) -> Result<Signature, MalformedSignature> {
    let digits = text.strip_prefix(PREFIX).ok_or(MalformedSignature)?;
    let mut digest = [0; 32];
    hex::decode_to_slice(digits, &mut digest).map_err(|_| MalformedSignature)?;
    Ok(digest.into())
}

/// Writes a signature with lower-case digits, as GitHub does. See [`parse`].
#[must_use]
pub fn write(signature: Signature) -> String {
    let digest: [u8; 32] = signature.into();
    format!("{PREFIX}{}", hex::encode(digest))
}
