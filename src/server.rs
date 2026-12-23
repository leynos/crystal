//! Runs both listeners until shutdown or a storage failure.

use std::{future::Future, time::Duration};

use metrics_exporter_prometheus::PrometheusHandle;
use thiserror::Error;
use tokio::net::TcpListener;

use crate::{
    adapters::http::{IngressLimits, consumer_router, ingress_router},
    service::{RelayService, Status},
};

const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// Reasons the relay stops with an error.
#[derive(Debug, Error)]
pub enum ServerError {
    /// A listener failed.
    #[error("a listener failed")]
    Listener(#[from] std::io::Error),
    /// Storage must be reopened by a new process.
    #[error("storage failed")]
    Storage,
}

/// The sockets that Caddy forwards to.
#[derive(Debug)]
pub struct Listeners {
    /// Receives requests from the public site.
    pub ingress: TcpListener,
    /// Receives requests from the site that checks client certificates.
    pub consumer: TcpListener,
}

/// Serves requests until `shutdown` completes, then drains connections.
///
/// # Errors
///
/// Returns [`ServerError::Storage`] after a storage failure, so that a
/// supervisor restarts the process and the database is reopened.
pub async fn run(
    service: RelayService,
    listeners: Listeners,
    metrics: PrometheusHandle,
    shutdown: impl Future<Output = ()>,
) -> Result<(), ServerError> {
    let ingress = axum::serve(
        listeners.ingress,
        ingress_router(service.clone(), IngressLimits::default()),
    )
    .with_graceful_shutdown(stopped(service.clone()));
    let consumer = axum::serve(
        listeners.consumer,
        consumer_router(service.clone(), metrics),
    )
    .with_graceful_shutdown(stopped(service.clone()));
    tokio::select! {
        result = async { tokio::try_join!(ingress, consumer) } => { result?; }
        () = stop_after(&service, shutdown) => {
            tracing::warn!("connections were still open at the shutdown deadline");
        }
    }
    if service.status() == Status::Failed {
        return Err(ServerError::Storage);
    }
    Ok(())
}

async fn stopped(service: RelayService) { service.stopped().await; }

/// Completes when draining has taken too long.
async fn stop_after(service: &RelayService, shutdown: impl Future<Output = ()>) {
    tokio::select! {
        () = shutdown => service.stop(),
        () = service.stopped() => {}
    }
    tokio::time::sleep(SHUTDOWN_GRACE).await;
}
