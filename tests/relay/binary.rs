//! The built program keeps its promises across a kill and a restart.

use std::{
    io::Write,
    net::TcpListener,
    process::{Child, Command},
    time::{Duration, Instant},
};

use reqwest::{Client, StatusCode};
use tempfile::TempDir;

use crate::support::{ReceivedEvent, SECRET, TestResult, parse_event, sign};

/// Longest wait for the relay to start. Opening the database syncs the disk,
/// which can take many seconds on a busy machine.
const START_LIMIT: Duration = Duration::from_secs(75);

/// A running relay, killed when dropped.
struct Process {
    child: Child,
    ingress: String,
    consumer: String,
}

impl Drop for Process {
    fn drop(&mut self) {
        // The process may already have exited, which is just as good.
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

fn free_address() -> TestResult<String> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.to_string())
}

/// Starts the program with its state in `directory` and waits for it.
async fn start(directory: &TempDir, client: &Client) -> TestResult<Process> {
    let mut secret = tempfile::NamedTempFile::new_in(directory)?;
    secret.write_all(SECRET)?;
    let (_, secret_path) = secret.keep()?;
    let (ingress, consumer) = (free_address()?, free_address()?);
    let child = Command::new(assert_cmd::cargo::cargo_bin!("crystal"))
        .env("CRYSTAL_INGRESS_ADDRESS", &ingress)
        .env("CRYSTAL_CONSUMER_ADDRESS", &consumer)
        .env("CRYSTAL_DATABASE", directory.path().join("queue.redb"))
        .env("CRYSTAL_WEBHOOK_SECRET_FILE", secret_path)
        // Clearing everything would also lose the coverage tool's settings.
        .env_remove("CRYSTAL_MAX_DELIVERIES")
        .env_remove("CRYSTAL_MAX_BYTES")
        .env_remove("RUST_LOG")
        .spawn()?;
    let mut process = Process {
        child,
        ingress,
        consumer,
    };
    let started = Instant::now();
    while started.elapsed() < START_LIMIT {
        if let Some(status) = process.child.try_wait()? {
            return Err(format!("the relay exited with {status}").into());
        }
        let health = client.get(format!("http://{}/healthz", process.ingress));
        if health.send().await.is_ok() {
            return Ok(process);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("the relay did not start".into())
}

async fn post(process: &Process, client: &Client, body: &'static [u8]) -> TestResult<StatusCode> {
    let request = client
        .post(format!("http://{}/webhooks/github", process.ingress))
        .header("x-hub-signature-256", sign(body)?)
        .header("x-github-delivery", "guid")
        .header("x-github-event", "push")
        .body(body);
    Ok(request.send().await?.status())
}

async fn first_event(process: &Process, client: &Client) -> TestResult<ReceivedEvent> {
    let url = format!("http://{}/v1/events", process.consumer);
    let mut response = client.get(url).send().await?;
    let mut text = String::new();
    while !text.contains("\n\n") {
        let chunk = tokio::time::timeout(Duration::from_secs(10), response.chunk()).await??;
        text.push_str(std::str::from_utf8(&chunk.ok_or("the stream ended")?)?);
    }
    parse_event(&text)
}

async fn acknowledge(process: &Process, client: &Client, id: &str) -> TestResult<StatusCode> {
    let url = format!("http://{}/v1/receipts/{id}/ack", process.consumer);
    Ok(client.post(url).send().await?.status())
}

#[tokio::test]
async fn accepted_delivery_survives_a_kill() {
    let directory = TempDir::new().expect("a temporary directory");
    let client = Client::new();
    let killed = start(&directory, &client).await.expect("the relay starts");
    let status = post(&killed, &client, b"{}").await.expect("an answer");
    assert_eq!(status, StatusCode::ACCEPTED, "the delivery is accepted");
    let before = first_event(&killed, &client).await.expect("an event");
    drop(killed);

    let restarted = start(&directory, &client).await.expect("it restarts");
    let after = first_event(&restarted, &client).await.expect("an event");
    assert_eq!(
        after, before,
        "the same event returns with the same receipt"
    );
    let answer = acknowledge(&restarted, &client, &after.id).await;
    assert_eq!(
        answer.expect("an answer"),
        StatusCode::NO_CONTENT,
        "it can be acknowledged"
    );
    let url = format!("http://{}/metrics", restarted.consumer);
    let metrics = client.get(url).send().await.expect("metrics answer");
    let text = metrics.text().await.expect("metrics are text");
    for expected in [
        "crystal_queue_deliveries 0",
        r#"crystal_acknowledgements_total{outcome="removed"} 1"#,
    ] {
        assert!(text.contains(expected), "missing {expected} in:\n{text}");
    }
}

#[test]
fn missing_secret_file_stops_startup() {
    let directory = TempDir::new().expect("a temporary directory");
    let output = Command::new(assert_cmd::cargo::cargo_bin!("crystal"))
        .env("CRYSTAL_DATABASE", directory.path().join("queue.redb"))
        .env(
            "CRYSTAL_WEBHOOK_SECRET_FILE",
            directory.path().join("missing"),
        )
        .output()
        .expect("the program runs");
    assert!(!output.status.success(), "the relay must not start");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("cannot open the webhook secret"),
        "the reason is missing from: {message}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn termination_ends_an_open_stream_cleanly() {
    let directory = TempDir::new().expect("a temporary directory");
    let client = Client::new();
    let mut process = start(&directory, &client).await.expect("the relay starts");
    let url = format!("http://{}/v1/events", process.consumer);
    let mut stream = client.get(url).send().await.expect("the stream opens");
    let signal = Command::new("kill")
        .args(["-TERM", &process.child.id().to_string()])
        .status()
        .expect("the signal is sent");
    assert!(signal.success(), "kill reported {signal}");
    let end = tokio::time::timeout(Duration::from_secs(5), stream.chunk()).await;
    let chunk = end.expect("the stream ends before the deadline");
    assert_eq!(chunk.expect("a clean end"), None, "no event is sent");
    let status = process.child.wait().expect("the process exits");
    assert!(status.success(), "the relay exited with {status}");
}
