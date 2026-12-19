//! Integration tests for multi-process database behavior.
//!
//! These tests spawn child processes to verify that:
//! 1. Grafeo rejects concurrent opens of the same database path
//! 2. `DatabaseManager`'s advisory lock prevents a second process from managing
//!    the same project directory

use std::process::Command;

use elastane_engine::DatabaseManager;

/// Helper: returns the path to the current test binary so we can re-exec it
/// with a specific test function via `--exact`.
fn test_binary() -> std::path::PathBuf {
    std::env::current_exe().expect("cannot determine test binary path")
}

// ── Grafeo dual-open behavior ───────────────────────────────────

/// Child entry point: opens a GrafeoDB at the path given by `GRAFEO_TEST_DB_PATH`
/// and writes to it. Panics when the open fails.
#[test]
fn grafeo_child_open_db() {
    let Some(db_path) = std::env::var_os("GRAFEO_TEST_DB_PATH") else {
        // Not the child invocation — skip.
        return;
    };

    let db = grafeo::GrafeoDB::open(std::path::Path::new(&db_path)).expect("child: failed to open database");
    let session = db.session();
    session
        .execute("INSERT (:ChildNode {name: 'from_child'})")
        .expect("child: failed to insert");
}

/// Documents that Grafeo **rejects** a second OS process that opens a database
/// path another process holds open for writing.
///
/// Observed: `GrafeoDB::open()` succeeds in the parent. The child fails with an
/// error that says the database file cannot be locked. Elastane's
/// `DatabaseManager` advisory lock still guards the whole project directory,
/// which holds more than one database file.
#[test]
fn grafeo_dual_open_same_path() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test.db");

    // Parent opens the database first.
    let db = grafeo::GrafeoDB::open(&db_path).expect("parent: failed to open database");
    let session = db.session();
    session
        .execute("INSERT (:ParentNode {name: 'from_parent'})")
        .expect("parent: failed to insert");

    // Spawn child process that also opens the same path.
    let output = Command::new(test_binary())
        .arg("--exact")
        .arg("grafeo_child_open_db")
        .arg("--nocapture")
        .env("GRAFEO_TEST_DB_PATH", &db_path)
        .output()
        .expect("failed to spawn child process");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    eprintln!("--- grafeo dual-open result ---");
    eprintln!("child exit status: {}", output.status);
    eprintln!("child stdout: {stdout}");
    eprintln!("child stderr: {stderr}");

    // Grafeo locks the database file — the child fails.
    assert!(
        !output.status.success(),
        "expected child to fail opening a database the parent holds, \
         but it succeeded. stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("cannot be locked"),
        "the child's error should say the file cannot be locked: {stderr}"
    );
}

// ── DatabaseManager advisory lock across processes ──────────────

/// Child entry point: tries to open a DatabaseManager at the path given by
/// `DB_MANAGER_TEST_PATH`. Exits 0 on success, non-zero on error.
#[test]
fn database_manager_child_open() {
    let Some(base_dir) = std::env::var_os("DB_MANAGER_TEST_PATH") else {
        return;
    };

    let path = std::path::Path::new(&base_dir);
    match DatabaseManager::open(path) {
        Ok(_mgr) => {
            // Managed to acquire lock — this is unexpected when parent holds it.
            eprintln!("child: successfully opened DatabaseManager (unexpected)");
        }
        Err(e) => {
            eprintln!("child: DatabaseManager::open failed as expected: {e}");
            std::process::exit(1);
        }
    }
}

/// Verifies that `DatabaseManager`'s advisory lock prevents a second OS process
/// from managing the same project directory.
#[test]
fn database_manager_lock_prevents_second_process() {
    let tmp = tempfile::tempdir().unwrap();
    let _mgr = DatabaseManager::open(tmp.path()).unwrap();

    let output = Command::new(test_binary())
        .arg("--exact")
        .arg("database_manager_child_open")
        .arg("--nocapture")
        .env("DB_MANAGER_TEST_PATH", tmp.path())
        .output()
        .expect("failed to spawn child process");

    let stderr = String::from_utf8_lossy(&output.stderr);
    eprintln!("--- advisory lock result ---");
    eprintln!("child exit status: {}", output.status);
    eprintln!("child stderr: {stderr}");

    assert!(
        !output.status.success(),
        "expected child to fail acquiring lock held by parent, \
         but it succeeded. stderr={stderr}"
    );
    assert!(stderr.contains("lock"), "error message should mention lock: {stderr}");
}

/// A forked child must not prolong the manager's lock after its owner drops it.
/// The child only holds inherited descriptors; it never opens the database.
#[cfg(unix)]
#[test]
fn database_manager_releases_lock_before_forked_child_exits() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    let tmp = tempfile::tempdir().unwrap();
    let manager = DatabaseManager::open(tmp.path()).unwrap();
    let (mut parent, child) = UnixStream::pair().unwrap();
    let parent_fd = parent.as_raw_fd();
    let child_fd = child.as_raw_fd();

    // SAFETY: the child uses only async-signal-safe libc calls and exits without running Rust destructors.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        // SAFETY: both descriptors came from the live socket pair; the one-byte buffers remain valid for each call.
        unsafe {
            libc::close(parent_fd);
            let ready = [1_u8];
            if libc::write(child_fd, ready.as_ptr().cast(), ready.len()) != 1 {
                libc::_exit(1);
            }
            let mut release = [0_u8];
            let received = libc::read(child_fd, release.as_mut_ptr().cast(), release.len());
            libc::_exit(if received == 1 { 0 } else { 2 });
        }
    }

    drop(child);
    let mut ready = [0_u8];
    parent.read_exact(&mut ready).unwrap();
    drop(manager);

    let reopened = DatabaseManager::open(tmp.path());
    let release = parent.write_all(&[1]);
    let mut status = 0;
    // SAFETY: pid identifies the child created above, and status is a valid writable wait-status buffer.
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };

    release.unwrap();
    assert_eq!(waited, pid);
    assert_eq!(status, 0, "child failed before releasing its inherited descriptors");
    assert!(
        reopened.is_ok(),
        "manager drop must release its lock while the child lives: {:?}",
        reopened.as_ref().err()
    );
}
