//! Test-only bounded polling: a test waits for a condition, never for a fixed duration.

use std::time::{Duration, Instant};

/// How often a condition is checked. Short enough to keep tests quick, long enough not to spin.
const POLL: Duration = Duration::from_millis(10);

/// Whether `done` comes true within `wait`.
pub async fn until(wait: Duration, mut done: impl AsyncFnMut() -> bool) -> bool {
    let end = Instant::now() + wait;
    loop {
        if done().await {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The blocking form, for tests that drive synchronous processes.
pub fn until_sync(wait: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + wait;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(POLL);
    }
}
