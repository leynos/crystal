//! `Crystal` application entry point.

/// Application entry point.
#[expect(
    clippy::print_stdout,
    reason = "Greeting is intentional command output on stdout, not diagnostic logging"
)]
fn main() {
    println!("Hello from Crystal!");
}
