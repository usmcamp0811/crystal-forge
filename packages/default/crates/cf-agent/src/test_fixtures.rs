//! Writes executable test fixtures without exposing a writable descriptor.
//!
//! CONCURRENCY: Linux refuses to execute a file that any process holds open
//! for writing (`ETXTBSY`). Tests run on threads of one process, and a child
//! spawned by any test inherits every descriptor open at that moment until it
//! calls exec, so a fixture written in-process can stay open for writing in
//! another test's child while this test executes it. Only a short-lived
//! `/bin/sh` child opens the file here, and the call waits for it to exit.
//! The same helper and its reproduction are in cf-server
//! (`test_utils::executable`).

use std::path::Path;
use std::process::Command;

/// Creates `path` with `contents` and mode 0700, as a separate process.
///
/// # Panics
///
/// Panics when `/bin/sh` cannot run or the write fails.
pub(crate) fn write_executable(path: &Path, contents: &str) {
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
