//! `Crystal` application entry point.

use std::{io, time::Duration};

use camino::Utf8Path;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, File},
};
use crystal::{
    adapters::{
        http::{IngressLimits, consumer_router, ingress_router},
        redb_queue::RedbQueue,
    },
    config::{Config, read_secret},
    domain::ReceiptId,
    server::{self, Site, Sites},
    service::RelayService,
};
use eyre::WrapErr;
use metrics_exporter_prometheus::PrometheusBuilder;
use mockable::DefaultEnv;
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

/// Longest wait for storage work that is still running when the relay stops.
const STORAGE_GRACE: Duration = Duration::from_secs(5);

fn main() -> eyre::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let config = Config::from_env(&DefaultEnv).wrap_err("invalid configuration")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .wrap_err("cannot start the async runtime")?;
    let result = runtime.block_on(run(config));
    // Dropping the runtime would wait without limit for a stalled commit.
    runtime.shutdown_timeout(STORAGE_GRACE);
    result
}

/// Opens every resource, then serves until a signal arrives.
async fn run(config: Config) -> eyre::Result<()> {
    let metrics = PrometheusBuilder::new()
        .install_recorder()
        .wrap_err("cannot install the metrics recorder")?;
    let secret_file = open_file(&config.secret_file).wrap_err("cannot open the webhook secret")?;
    let secret = read_secret(secret_file)?;
    let queue = RedbQueue::open(&config.database, config.limits)
        .wrap_err_with(|| format!("cannot open {}", config.database))?;
    let service = RelayService::new(queue, secret, OffsetDateTime::now_utc, ReceiptId::random);
    let sites = Sites {
        ingress: Site {
            listener: TcpListener::bind(config.ingress_address)
                .await
                .wrap_err("cannot bind the ingress listener")?,
            router: ingress_router(service.clone(), IngressLimits::default()),
        },
        consumer: Site {
            listener: TcpListener::bind(config.consumer_address)
                .await
                .wrap_err("cannot bind the consumer listener")?,
            router: consumer_router(service.clone(), metrics),
        },
    };
    tracing::info!(
        ingress = %config.ingress_address,
        consumer = %config.consumer_address,
        "relay started"
    );
    server::run(&service, sites, shutdown_signal()).await?;
    tracing::info!("relay stopped");
    Ok(())
}

fn open_file(path: &Utf8Path) -> io::Result<File> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = path
        .parent()
        .filter(|directory| !directory.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    Dir::open_ambient_dir(parent, ambient_authority())?.open(name)
}

/// Completes on an interrupt or, on Unix, a termination signal.
async fn shutdown_signal() {
    tokio::select! {
        () = interrupt() => {}
        () = terminate() => {}
    }
}

async fn interrupt() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "cannot listen for interrupts");
        std::future::pending::<()>().await;
    }
}

#[cfg(unix)]
async fn terminate() {
    use tokio::signal::unix::{SignalKind, signal};

    match signal(SignalKind::terminate()) {
        Ok(mut stream) => {
            stream.recv().await;
        }
        Err(error) => {
            tracing::error!(%error, "cannot listen for termination");
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(not(unix))]
async fn terminate() { std::future::pending::<()>().await; }
