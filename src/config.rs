//! Settings read once from the environment at startup.

use std::{net::SocketAddr, str::FromStr};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use mockable::Env;
use thiserror::Error;

use crate::{
    domain::{SignatureError, WebhookSecret},
    queue::QueueLimits,
};

const DEFAULT_LIMITS: QueueLimits = QueueLimits {
    deliveries: 10_000,
    bytes: 2 * 1024 * 1024 * 1024,
};

/// Reasons the relay cannot be configured.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// A required variable is not set.
    #[error("{0} is not set")]
    Missing(&'static str),
    /// A variable cannot be parsed.
    #[error("{0} is not valid")]
    Invalid(&'static str),
    /// A listener would be reachable without going through Caddy.
    #[error("{0} must be a loopback address")]
    NotLoopback(&'static str),
    /// The secret file cannot be read.
    #[error("the webhook secret cannot be read")]
    UnreadableSecret(#[source] std::io::Error),
    /// The secret file has no usable content.
    #[error(transparent)]
    UnusableSecret(#[from] SignatureError),
}

/// The relay's settings.
#[derive(Clone, Debug)]
pub struct Config {
    /// Listener that Caddy's public site forwards to.
    pub ingress_address: SocketAddr,
    /// Listener that Caddy's consumer site forwards to.
    pub consumer_address: SocketAddr,
    /// Location of the queue database.
    pub database: Utf8PathBuf,
    /// Location of the webhook secret.
    pub secret_file: Utf8PathBuf,
    /// Bounds on the queue.
    pub limits: QueueLimits,
}

impl Config {
    /// Reads settings from `env`.
    ///
    /// # Errors
    ///
    /// Fails when a variable is missing or invalid, or when a listener address
    /// is not a loopback address.
    pub fn from_env(env: &impl Env) -> Result<Self, ConfigError> {
        Ok(Self {
            ingress_address: loopback(env, "CRYSTAL_INGRESS_ADDRESS", "127.0.0.1:8080")?,
            consumer_address: loopback(env, "CRYSTAL_CONSUMER_ADDRESS", "127.0.0.1:8081")?,
            database: required(env, "CRYSTAL_DATABASE")?.into(),
            secret_file: required(env, "CRYSTAL_WEBHOOK_SECRET_FILE")?.into(),
            limits: QueueLimits {
                deliveries: parsed(env, "CRYSTAL_MAX_DELIVERIES", DEFAULT_LIMITS.deliveries)?,
                bytes: parsed(env, "CRYSTAL_MAX_BYTES", DEFAULT_LIMITS.bytes)?,
            },
        })
    }

    /// Reads the webhook secret, ignoring one trailing line ending.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or holds no secret.
    pub fn read_secret(&self) -> Result<WebhookSecret, ConfigError> {
        let contents = read_file(&self.secret_file).map_err(ConfigError::UnreadableSecret)?;
        let line = contents.strip_suffix(b"\n").unwrap_or(&contents);
        let secret = line.strip_suffix(b"\r").unwrap_or(line);
        Ok(WebhookSecret::new(secret)?)
    }
}

fn read_file(path: &Utf8Path) -> std::io::Result<Vec<u8>> {
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    let parent = path
        .parent()
        .filter(|directory| !directory.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    Dir::open_ambient_dir(parent, ambient_authority())?.read(name)
}

fn required(env: &impl Env, name: &'static str) -> Result<String, ConfigError> {
    env.string(name)
        .filter(|value| !value.is_empty())
        .ok_or(ConfigError::Missing(name))
}

fn parsed<T: FromStr>(env: &impl Env, name: &'static str, default: T) -> Result<T, ConfigError> {
    env.string(name).map_or(Ok(default), |value| {
        value.parse().map_err(|_| ConfigError::Invalid(name))
    })
}

fn loopback(
    env: &impl Env,
    name: &'static str,
    default: &'static str,
) -> Result<SocketAddr, ConfigError> {
    let text = env.string(name).unwrap_or_else(|| default.to_owned());
    let address: SocketAddr = text.parse().map_err(|_| ConfigError::Invalid(name))?;
    if address.ip().is_loopback() {
        Ok(address)
    } else {
        Err(ConfigError::NotLoopback(name))
    }
}
