//! Writes executable test fixtures without exposing a writable descriptor.
//!
//! CONCURRENCY: Linux refuses to execute a file while any process holds it
//! open for writing (`ETXTBSY`). The test harness runs tests on threads of one
//! process, and a child process spawned by any test inherits every descriptor
//! the process holds at that moment; `FD_CLOEXEC` closes it only when that
//! child calls exec. A fixture written with `std::fs::write` is therefore
//! briefly open for writing in the test process, and a concurrently spawned
//! child can keep it open until after the fixture is executed.
//! `handlers::api::builders::tests::evaluator_fixture_reproduces_inherited_cloexec_writer`
//! reproduces this deterministically.
//!
//! [`write_executable`] lets a short-lived `/bin/sh` child, the only process
//! that ever opens the fixture for writing, create the file, and waits for it
//! to exit. No descriptor exists for another child to inherit, so executing
//! the fixture afterwards cannot fail with `ETXTBSY`.

use std::path::Path;
use std::process::Command;

/// Creates `path` with `contents` and mode 0700, as a separate process.
///
/// # Panics
///
/// Panics when `/bin/sh` cannot run or the write fails.
pub fn write_executable(path: &Path, contents: &str) {
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg("printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"")
        .arg("write-executable-fixture")
        .arg(contents)
        .arg(path)
        .status()
        .expect("fixture writer child should run");
    assert!(status.success(), "fixture writer child should succeed");
}
