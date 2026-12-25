//! The public listener, which receives deliveries from GitHub.

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use bytes::Bytes;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

use super::problem::Problem;
use crate::{
    adapters::signature_text,
    domain::GithubMetadata,
    service::{Lifecycle, RelayService, Status},
};

/// Bounds on the work one delivery can cause.
///
/// The defaults leave time to answer within GitHub's ten seconds.
#[derive(Clone, Copy, Debug)]
pub struct IngressLimits {
    /// Largest accepted body, in bytes. `concurrent_bytes` also limits it.
    pub body_bytes: u32,
    /// Largest total of bodies held in memory at once, in bytes. A body counts
    /// until its commit ends, even after the request has been answered.
    pub concurrent_bytes: u32,
    /// Longest wait for a body, including the wait for memory.
    pub body_timeout: Duration,
    /// Longest wait for a commit.
    pub commit_timeout: Duration,
}

impl Default for IngressLimits {
    fn default() -> Self {
        Self {
            body_bytes: 25 * 1024 * 1024,
            concurrent_bytes: 100 * 1024 * 1024,
            body_timeout: Duration::from_secs(5),
            commit_timeout: Duration::from_secs(4),
        }
    }
}

#[derive(Clone)]
struct Ingress {
    service: RelayService,
    limits: IngressLimits,
    budget: Arc<Semaphore>,
}

/// Builds the routes for the public listener.
pub fn router(service: RelayService, limits: IngressLimits) -> Router {
    let lifecycle = service.lifecycle().clone();
    let ingress = Ingress::new(service, limits);
    Router::new()
        .route("/webhooks/github", post(receive))
        .with_state(ingress)
        .merge(
            Router::new()
                .route("/healthz", get(healthz))
                .with_state(lifecycle),
        )
}

/// Reports whether deliveries can be accepted, without touching the disk.
async fn healthz(State(lifecycle): State<Lifecycle>) -> Result<StatusCode, Problem> {
    match lifecycle.status() {
        Status::Running => Ok(StatusCode::NO_CONTENT),
        Status::Stopping | Status::Failed => Err(Problem::StorageUnavailable),
    }
}

/// Accepts one delivery and counts the outcome.
async fn receive(State(ingress): State<Ingress>, request: Request) -> Result<StatusCode, Problem> {
    let outcome = ingress.accept(request).await;
    match outcome {
        Ok(()) => metrics::counter!("crystal_deliveries_accepted_total").increment(1),
        Err(problem) => {
            metrics::counter!("crystal_deliveries_rejected_total", "reason" => problem.code())
                .increment(1);
        }
    }
    outcome.map(|()| StatusCode::ACCEPTED)
}

impl Ingress {
    fn new(service: RelayService, limits: IngressLimits) -> Self {
        let capacity = limits.concurrent_bytes as usize;
        Self {
            service,
            // A larger body could never obtain enough of the budget.
            limits: IngressLimits {
                body_bytes: limits.body_bytes.min(limits.concurrent_bytes),
                ..limits
            },
            budget: Arc::new(Semaphore::new(capacity.min(Semaphore::MAX_PERMITS))),
        }
    }

    async fn accept(&self, request: Request) -> Result<(), Problem> {
        let (parts, body) = request.into_parts();
        let github = github_metadata(&parts.headers)?;
        let length = self.reserved_length(&parts.headers)?;
        let bytes = timeout(self.limits.body_timeout, self.charged_body(body, length))
            .await
            .map_err(|_| Problem::BodyTimeout)??;
        let event = github.event.clone();
        let commit = self.service.accept(github, bytes);
        let receipt = timeout(self.limits.commit_timeout, commit)
            .await
            .map_err(|_| Problem::Busy)??;
        tracing::info!(%receipt, %event, "delivery accepted");
        Ok(())
    }

    /// Returns how much of the memory budget to reserve for this body.
    fn reserved_length(&self, headers: &HeaderMap) -> Result<u32, Problem> {
        let declared = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_else(|| u64::from(self.limits.body_bytes));
        u32::try_from(declared)
            .ok()
            .filter(|length| *length <= self.limits.body_bytes)
            .ok_or(Problem::BodyTooLarge)
    }

    /// Reads a body that holds its share of the budget until it is freed.
    async fn charged_body(&self, body: Body, length: u32) -> Result<Bytes, Problem> {
        let permit = Arc::clone(&self.budget)
            .acquire_many_owned(length)
            .await
            .map_err(|_| Problem::Busy)?;
        let bytes = read_body(body, self.limits.body_bytes).await?;
        Ok(Bytes::from_owner(ChargedBody {
            bytes,
            _permit: permit,
        }))
    }
}

/// A body and its share of the memory budget.
///
/// A commit can outlive the request that started it, so the budget follows the
/// memory and not the request.
struct ChargedBody {
    bytes: Bytes,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for ChargedBody {
    fn as_ref(&self) -> &[u8] { &self.bytes }
}

async fn read_body(body: Body, limit: u32) -> Result<Bytes, Problem> {
    let collected = Limited::new(body, limit as usize).collect().await;
    collected
        .map(http_body_util::Collected::to_bytes)
        .map_err(|error| {
            if error.is::<LengthLimitError>() {
                Problem::BodyTooLarge
            } else {
                Problem::IncompleteBody
            }
        })
}

/// Translates the GitHub headers that a consumer needs.
fn github_metadata(headers: &HeaderMap) -> Result<GithubMetadata, Problem> {
    let signature = text(headers, "x-hub-signature-256")?.ok_or(Problem::InvalidSignature)?;
    Ok(GithubMetadata {
        signature: signature_text::parse(&signature)?,
        delivery_id: text(headers, "x-github-delivery")?.ok_or(Problem::MissingHeader)?,
        event: text(headers, "x-github-event")?.ok_or(Problem::MissingHeader)?,
        content_type: text(headers, "content-type")?,
        hook_id: text(headers, "x-github-hook-id")?,
        installation_target_id: text(headers, "x-github-hook-installation-target-id")?,
        installation_target_type: text(headers, "x-github-hook-installation-target-type")?,
    })
}

fn text(headers: &HeaderMap, name: &str) -> Result<Option<String>, Problem> {
    let value = headers.get(name).map(|value| value.to_str());
    value
        .transpose()
        .map(|found| found.map(str::to_owned))
        .map_err(|_| Problem::InvalidHeader)
}
