//! Journey #8 — `serve` SIGTERM graceful shutdown.
//!
//! Cross-crate wiring: the `serve` command's tokio signal handler reacts
//! to `SIGTERM`, axum drains in-flight requests, the `DatabaseManager`
//! drops, and the advisory lock is released.
//!
//! Scope guard: this test asserts on exit timing, the graceful-shutdown
//! log line, and the post-exit ability to re-acquire the advisory lock.
//! It does NOT assert on admin-plane behavior during the drain window.

use std::time::{Duration, Instant};

use elastane_e2e::{Project, ServeChild, tempdir};
use elastane_engine::DatabaseManager;

#[test]
fn sigterm_completes_within_five_seconds_and_releases_lock() {
    let tmp = tempdir();
    let project = Project::bootstrap(tmp.path());

    let mut serve = ServeChild::spawn(&project);
    serve.wait_until_ready().expect("serve becomes ready");

    // Brief delay so the startup log lands before SIGTERM. The drain
    // thread captures lines as they're written; without this pause the
    // race between "socket bound" and "startup log flushed to the pipe"
    // can leave the buffer empty when SIGTERM lands during the same
    // tokio scheduler tick.
    std::thread::sleep(Duration::from_millis(200));

    let t0 = Instant::now();
    serve.send_sigterm().expect("send SIGTERM");

    let status = serve
        .wait_with_timeout(Duration::from_secs(5))
        .expect("serve exits within 5s of SIGTERM");
    let elapsed = t0.elapsed();

    assert!(
        elapsed < Duration::from_secs(5),
        "graceful shutdown took {:?}, expected < 5s",
        elapsed,
    );
    let stderr_bytes = serve.stderr_buffer();
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    assert!(
        stderr.contains("received SIGTERM; shutting down gracefully"),
        "expected graceful-shutdown log line in stderr; got: {stderr}",
    );
    let _ = status;

    // Lock must be released — re-opening the DatabaseManager succeeds
    // without contending the advisory lock.
    let _reopened = DatabaseManager::open_existing(project.db_dir()).expect("re-acquire advisory lock after shutdown");
}
