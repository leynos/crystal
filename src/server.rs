//! Runs both listeners until shutdown or a storage failure.

use std::{future::Future, time::Duration};

use axum::Router;
use thiserror::Error;
use tokio::net::TcpListener;

use crate::service::{Lifecycle, RelayService, Status};

const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// Time between checks that storage still works.
const STORAGE_CHECK_PERIOD: Duration = Duration::from_secs(60);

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

/// A socket that Caddy forwards to, and the routes served on it.
#[derive(Debug)]
pub struct Site {
    /// Accepts connections from Caddy.
    pub listener: TcpListener,
    /// Answers their requests.
    pub router: Router,
}

/// The relay's two sites.
#[derive(Debug)]
pub struct Sites {
    /// Serves the public site.
    pub ingress: Site,
    /// Serves the site that checks client certificates.
    pub consumer: Site,
}

/// Serves requests until `shutdown` completes, then drains connections.
///
/// It also checks storage every minute, because an idle relay would otherwise
/// find a failure only when GitHub sends the next delivery.
///
/// # Errors
///
/// Returns [`ServerError::Storage`] after a storage failure, so that a
/// supervisor restarts the process and the database is reopened.
pub async fn run(
    service: &RelayService,
    sites: Sites,
    shutdown: impl Future<Output = ()>,
) -> Result<(), ServerError> {
    let lifecycle = service.lifecycle();
    let serve = |site: Site| {
        axum::serve(site.listener, site.router).with_graceful_shutdown(stopped(lifecycle.clone()))
    };
    let ingress = serve(sites.ingress);
    let consumer = serve(sites.consumer);
    tokio::select! {
        result = async { tokio::try_join!(ingress, consumer) } => { result?; }
        () = stop_after(service, shutdown) => {
            tracing::warn!("connections were still open at the shutdown deadline");
        }
    }
    if lifecycle.status() == Status::Failed {
        return Err(ServerError::Storage);
    }
    Ok(())
}

async fn stopped(lifecycle: Lifecycle) { lifecycle.stopped().await; }

/// Completes when draining has taken too long.
async fn stop_after(service: &RelayService, shutdown: impl Future<Output = ()>) {
    let lifecycle = service.lifecycle();
    tokio::select! {
        () = shutdown => lifecycle.stop(),
        () = lifecycle.stopped() => {}
        () = service.check_storage_every(STORAGE_CHECK_PERIOD) => {}
    }
    tokio::time::sleep(SHUTDOWN_GRACE).await;
}
