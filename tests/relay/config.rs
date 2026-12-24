//! Settings are validated before anything starts.

use std::io::Write;

use crystal::config::{Config, ConfigError};
use mockable::MockEnv;
use rstest::rstest;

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

#[rstest]
#[case::plain(b"secret", true)]
#[case::trailing_newline(b"secret\n", true)]
#[case::only_a_newline(b"\n", false)]
#[case::empty(b"", false)]
fn secret_file_is_checked(#[case] contents: &[u8], #[case] is_usable: bool) {
    let mut file = tempfile::NamedTempFile::new().expect("a temporary file");
    file.write_all(contents).expect("the secret is written");
    let mut config = Config::from_env(&environment(("UNUSED", ""))).expect("defaults are valid");
    config.secret_file = file.path().to_str().expect("a UTF-8 path").into();
    let result = config.read_secret();
    assert_eq!(
        result.is_ok(),
        is_usable,
        "contents {contents:?}: {result:?}"
    );
}

#[test]
fn missing_secret_file_is_an_error() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let mut config = Config::from_env(&environment(("UNUSED", ""))).expect("defaults are valid");
    let missing = directory.path().join("missing");
    config.secret_file = missing.to_str().expect("a UTF-8 path").into();
    let error = config.read_secret().expect_err("there is no such file");
    assert!(
        matches!(error, ConfigError::UnreadableSecret(_)),
        "unexpected error: {error:?}"
    );
}
