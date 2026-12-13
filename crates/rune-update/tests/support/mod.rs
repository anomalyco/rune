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
