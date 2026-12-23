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
use tokio::{sync::Semaphore, time::timeout};

use super::problem::Problem;
use crate::{
    domain::GithubMetadata,
    service::{RelayService, Status},
};

const BUDGET_UNIT: u64 = 1024;

/// Bounds on the work one delivery can cause.
///
/// The defaults leave time to answer within GitHub's ten seconds.
#[derive(Clone, Copy, Debug)]
pub struct IngressLimits {
    /// Largest accepted body, in bytes.
    pub body_bytes: u32,
    /// Largest total of bodies being received at once, in bytes.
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
    let budget = Arc::new(Semaphore::new(budget_units(
        limits.concurrent_bytes.max(limits.body_bytes),
    ) as usize));
    let ingress = Ingress {
        service: service.clone(),
        limits,
        budget,
    };
    Router::new()
        .route("/webhooks/github", post(receive))
        .with_state(ingress)
        .merge(
            Router::new()
                .route("/healthz", get(healthz))
                .with_state(service),
        )
}

/// Reports whether deliveries can be accepted, without touching the disk.
async fn healthz(State(service): State<RelayService>) -> Result<StatusCode, Problem> {
    match service.status() {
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
    async fn accept(&self, request: Request) -> Result<(), Problem> {
        let (parts, body) = request.into_parts();
        let github = github_metadata(&parts.headers)?;
        let reserved = self.reservation(&parts.headers)?;
        let receive_body = async {
            let permit = Arc::clone(&self.budget)
                .acquire_many_owned(reserved)
                .await
                .map_err(|_| Problem::Busy)?;
            let bytes = read_body(body, self.limits.body_bytes).await?;
            Ok::<_, Problem>((permit, bytes))
        };
        let (_permit, bytes) = timeout(self.limits.body_timeout, receive_body)
            .await
            .map_err(|_| Problem::BodyTimeout)??;
        let event = github.event.clone();
        let receipt = timeout(
            self.limits.commit_timeout,
            self.service.accept(github, bytes),
        )
        .await
        .map_err(|_| Problem::Busy)??;
        tracing::info!(%receipt, %event, "delivery accepted");
        Ok(())
    }

    /// Returns the share of the memory budget that this body needs.
    fn reservation(&self, headers: &HeaderMap) -> Result<u32, Problem> {
        let declared = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_else(|| u64::from(self.limits.body_bytes));
        u32::try_from(declared)
            .ok()
            .filter(|length| *length <= self.limits.body_bytes)
            .map(budget_units)
            .ok_or(Problem::BodyTooLarge)
    }
}

/// Converts bytes to budget units, charging something for an empty body.
fn budget_units(bytes: u32) -> u32 {
    u32::try_from(u64::from(bytes).max(1).div_ceil(BUDGET_UNIT)).unwrap_or(u32::MAX)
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

/// Copies the GitHub headers that a consumer needs.
fn github_metadata(headers: &HeaderMap) -> Result<GithubMetadata, Problem> {
    Ok(GithubMetadata {
        signature_256: text(headers, "x-hub-signature-256")?.ok_or(Problem::InvalidSignature)?,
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
