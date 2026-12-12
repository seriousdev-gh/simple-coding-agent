use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// One test case's own, empty, temp directory.
///
/// These directories used to be named after `process::id()` and never
/// cleaned, and Windows recycles PIDs: a test binary then inherited a dead
/// process's leftovers and tripped over files it never made. Measured 2026-12-01
/// under load: `mv_refuses_to_overwrite_an_existing_file` failed on its LAST
/// assertion because the previous owner of that PID had left a `free.txt`
/// behind — the refusal fired correctly, and the assertion that reads as "the
/// tool is broken" was really the shared directory.
///
/// A per-call nonce plus a nanosecond stamp makes the name unrepeatable; the
/// removal covers a name reused from before. Leftovers age out in `Temp`,
/// which is what a temp directory is for.
pub(crate) fn tmp(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nonce = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "sca-test-{tag}-{}-{nanos}-{nonce}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("cannot create the test temp dir");
    dir
}
