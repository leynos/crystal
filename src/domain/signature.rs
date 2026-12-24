//! Verification of GitHub's HMAC-SHA256 signatures.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use thiserror::Error;

const DIGEST_BYTES: usize = 32;

/// Reasons a signature is not accepted.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum SignatureError {
    /// The digest is not 64 hexadecimal digits.
    #[error("signature is malformed")]
    Malformed,
    /// The signature does not match the body.
    #[error("signature does not match the body")]
    Mismatch,
    /// A secret must contain at least one byte.
    #[error("webhook secret is empty")]
    EmptySecret,
}

/// An HMAC-SHA256 digest that claims to cover a body.
///
/// Its text form is the digest in lower-case hexadecimal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Signature([u8; DIGEST_BYTES]);

impl Signature {
    /// Reads a digest written as 64 hexadecimal digits in either case.
    ///
    /// # Errors
    ///
    /// Returns [`SignatureError::Malformed`] for any other shape.
    pub fn from_hex(digits: &str) -> Result<Self, SignatureError> {
        let mut digest = [0; DIGEST_BYTES];
        hex::decode_to_slice(digits, &mut digest).map_err(|_| SignatureError::Malformed)?;
        Ok(Self(digest))
    }
}

impl From<[u8; DIGEST_BYTES]> for Signature {
    fn from(digest: [u8; DIGEST_BYTES]) -> Self { Self(digest) }
}

impl std::fmt::Display for Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

/// The secret shared with GitHub. Its debug form never shows the value.
#[derive(Clone)]
pub struct WebhookSecret(Hmac<Sha256>);

impl WebhookSecret {
    /// Prepares a secret for verification.
    ///
    /// # Errors
    ///
    /// Returns [`SignatureError::EmptySecret`] when `secret` is empty, because
    /// anyone can sign with an empty key.
    pub fn new(secret: &[u8]) -> Result<Self, SignatureError> {
        if secret.is_empty() {
            return Err(SignatureError::EmptySecret);
        }
        Hmac::new_from_slice(secret)
            .map(Self)
            .map_err(|_| SignatureError::EmptySecret)
    }

    /// Checks in constant time that `signature` covers `body`.
    ///
    /// # Errors
    ///
    /// Returns [`SignatureError::Mismatch`] when it does not.
    ///
    /// # Examples
    ///
    /// ```
    /// use crystal::domain::{Signature, SignatureError, WebhookSecret};
    ///
    /// # fn main() -> Result<(), SignatureError> {
    /// // The example published in GitHub's webhook documentation.
    /// let secret = WebhookSecret::new(b"It's a Secret to Everybody")?;
    /// let signature =
    ///     Signature::from_hex("757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17")?;
    /// secret.verify(b"Hello, World!", &signature)?;
    /// assert_eq!(
    ///     secret.verify(b"Hello, World?", &signature),
    ///     Err(SignatureError::Mismatch),
    ///     "a changed body is refused",
    /// );
    /// # Ok(())
    /// # }
    /// ```
    pub fn verify(&self, body: &[u8], signature: &Signature) -> Result<(), SignatureError> {
        self.0
            .clone()
            .chain_update(body)
            .verify_slice(&signature.0)
            .map_err(|_| SignatureError::Mismatch)
    }
}

impl std::fmt::Debug for WebhookSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WebhookSecret(redacted)")
    }
}
