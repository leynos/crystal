//! Signatures checked without HTTP, and the two text forms at its boundary.

use axum::http::{HeaderValue, StatusCode};
use crystal::{
    adapters::http::IngressLimits,
    domain::{Signature, SignatureError, WebhookSecret},
};
use proptest::prelude::*;
use rstest::rstest;
use tower::ServiceExt;

use crate::support::{AMPLE, Relay, signed_request};

/// The example published in GitHub's webhook documentation.
const SECRET: &[u8] = b"It's a Secret to Everybody";
const BODY: &[u8] = b"Hello, World!";
const DIGEST: &str = "757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

#[test]
fn published_example_is_accepted_and_a_changed_body_is_not() {
    let secret = WebhookSecret::new(SECRET).expect("the secret is usable");
    let signature = Signature::from_hex(DIGEST).expect("the digest is well formed");
    assert_eq!(secret.verify(BODY, &signature), Ok(()), "the body matches");
    assert_eq!(
        secret.verify(b"Hello, World?", &signature),
        Err(SignatureError::Mismatch),
        "a changed body is refused"
    );
}

#[rstest]
#[case::empty("")]
#[case::short("7107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17")]
#[case::long("757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e1700")]
#[case::not_hexadecimal("g57107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17")]
#[case::transport_prefix("sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17")]
fn other_digests_are_malformed(#[case] digits: &str) {
    assert_eq!(
        Signature::from_hex(digits),
        Err(SignatureError::Malformed),
        "{digits:?} is not a digest"
    );
}

proptest! {
    #[test]
    fn digest_text_round_trips(digest in any::<[u8; 32]>()) {
        let signature = Signature::from(digest);
        let text = signature.to_string();
        prop_assert_eq!(&text, &text.to_lowercase(), "the text form is lower case");
        prop_assert_eq!(Signature::from_hex(&text), Ok(signature), "lower case is read");
        prop_assert_eq!(
            Signature::from_hex(&text.to_uppercase()),
            Ok(signature),
            "upper case is read"
        );
    }
}

#[tokio::test]
async fn malformed_signature_is_refused_before_the_body_is_read() {
    let relay = Relay::new(AMPLE, IngressLimits::default()).expect("the relay starts");
    let (mut parts, _) = signed_request(BODY)
        .expect("the request is valid")
        .into_parts();
    parts
        .headers
        .insert("x-hub-signature-256", HeaderValue::from_static("sha256=00"));
    let endless = axum::body::Body::from_stream(futures_util::stream::pending::<
        Result<bytes::Bytes, std::io::Error>,
    >());
    let answer = relay
        .ingress
        .oneshot(axum::http::Request::from_parts(parts, endless))
        .await;
    assert_eq!(
        answer.expect("the router answers").status(),
        StatusCode::UNAUTHORIZED,
        "a body that never ends is not awaited"
    );
}
