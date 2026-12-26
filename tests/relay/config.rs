//! Settings are validated before anything starts.

use std::io::Read;

use crystal::{
    adapters::signature_text,
    config::{Config, ConfigError, read_secret},
};
use mockable::MockEnv;
use rstest::rstest;

use crate::support::{TestResult, sign};

const COMPLETE: [(&str, &str); 2] = [
    ("CRYSTAL_DATABASE", "/var/lib/crystal/queue.redb"),
    ("CRYSTAL_WEBHOOK_SECRET_FILE", "/run/secret"),
];

/// Returns an environment holding `COMPLETE`, changed by `change`.
fn environment(change: (&'static str, &'static str)) -> MockEnv {
    let mut env = MockEnv::new();
    env.expect_string().returning(move |name| {
        std::iter::once(change)
            .chain(COMPLETE)
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_owned())
    });
    env
}

#[test]
fn defaults_are_loopback_listeners() {
    let config = Config::from_env(&environment(("UNUSED", ""))).expect("defaults are valid");
    assert_eq!(
        config.ingress_address.to_string(),
        "127.0.0.1:8080",
        "the ingress default is used"
    );
    assert_eq!(
        config.consumer_address.to_string(),
        "127.0.0.1:8081",
        "the consumer default is used"
    );
}

#[rstest]
#[case::no_database(("CRYSTAL_DATABASE", ""), "CRYSTAL_DATABASE is not set")]
#[case::public_consumer(
    ("CRYSTAL_CONSUMER_ADDRESS", "0.0.0.0:8081"),
    "CRYSTAL_CONSUMER_ADDRESS must be a loopback address"
)]
#[case::public_ingress(
    ("CRYSTAL_INGRESS_ADDRESS", "[::]:8080"),
    "CRYSTAL_INGRESS_ADDRESS must be a loopback address"
)]
#[case::bad_limit(("CRYSTAL_MAX_BYTES", "2GiB"), "CRYSTAL_MAX_BYTES is not valid")]
fn bad_settings_are_named(#[case] change: (&'static str, &'static str), #[case] expected: &str) {
    let error = Config::from_env(&environment(change)).expect_err("the setting is refused");
    assert_eq!(
        error.to_string(),
        expected,
        "the message names the variable"
    );
}

/// Reports whether `contents` hold the secret that signs the tests' requests.
fn holds_the_test_secret(contents: &[u8]) -> TestResult<bool> {
    let signature = signature_text::parse(&sign(b"body")?)?;
    let secret = read_secret(contents)?;
    Ok(secret.verify(b"body", &signature).is_ok())
}

#[rstest]
#[case::plain(b"test-secret", true)]
#[case::line_feed(b"test-secret\n", true)]
#[case::carriage_return_and_line_feed(b"test-secret\r\n", true)]
#[case::second_line_ending(b"test-secret\n\n", false)]
#[case::trailing_space(b"test-secret ", false)]
fn one_line_ending_is_ignored(#[case] contents: &[u8], #[case] expected: bool) {
    let matches = holds_the_test_secret(contents).expect("a secret is read");
    assert_eq!(matches, expected, "contents {contents:?}");
}

#[rstest]
#[case::only_a_line_feed(b"\n")]
#[case::empty(b"")]
fn missing_secret_is_an_error(#[case] contents: &[u8]) {
    let error = read_secret(contents).expect_err("there is no secret");
    assert!(
        matches!(error, ConfigError::UnusableSecret(_)),
        "unexpected error: {error:?}"
    );
}

/// A source that cannot be read.
struct Unreadable;

impl Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("the disk failed"))
    }
}

#[test]
fn unreadable_secret_is_an_error() {
    let error = read_secret(Unreadable).expect_err("nothing can be read");
    assert!(
        matches!(error, ConfigError::UnreadableSecret(_)),
        "unexpected error: {error:?}"
    );
}
