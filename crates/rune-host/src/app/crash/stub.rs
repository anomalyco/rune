//! No-op native crash capture backend for targets without signal/SEH capture (such as `wasm32`,
//! iOS, Android, and other Unix variants).

use std::path::Path;

#[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
pub(super) fn install(_report_path: &Path) -> bool {
    false
}

pub(super) fn refresh_modules() {}
