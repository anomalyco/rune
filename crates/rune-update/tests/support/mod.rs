//! Shared test support helpers for `rune-update` integration and cross-OS torture suites.

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub mod loopback_feed;
pub mod probe_builder;
pub mod proc_inspect;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Creates a unique temporary sandbox directory under `std::env::temp_dir()`.
pub fn unique_sandbox(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("rune-update-{prefix}-{}-{seq}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("create sandbox dir");
    dir
}

/// Retries a fixture process spawn or execution on transient `ETXTBSY`
/// (`ExecutableFileBusy`), which Linux can return under parallel tests when a
/// sibling thread forks while a freshly written probe binary is still open for
/// writing.
pub fn retry_on_text_busy<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    const DELAYS_MS: [u64; 8] = [5, 10, 20, 40, 80, 120, 200, 300];
    let mut attempt = 0;
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(err)
                if err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt < DELAYS_MS.len() =>
            {
                std::thread::sleep(std::time::Duration::from_millis(DELAYS_MS[attempt]));
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}
