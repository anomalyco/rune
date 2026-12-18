//! Once-per-process diagnostic warning when CPU-first rendering is requested without the
//! `cpu-boot` Cargo feature.

use std::sync::atomic::{AtomicBool, Ordering};

use super::CpuFirst;

static MISSING_CPU_BOOT_WARNED: AtomicBool = AtomicBool::new(false);

/// Formats the warning message when `configured` or `env` explicitly requests CPU-first rendering
/// in a build without the `cpu-boot` feature.
///
/// Returns `None` when the default [`CpuFirst::Auto`] is active with no recognized override, or
/// when the resolved mode is [`CpuFirst::Off`].
#[doc(hidden)]
pub fn format_missing_cpu_boot_warning(
    configured: CpuFirst,
    env_name: &str,
    env: Option<&str>,
) -> Option<String> {
    let parsed_env = env.and_then(CpuFirst::parse_env);
    let effective = parsed_env.unwrap_or(configured);
    if effective == CpuFirst::Off {
        return None;
    }
    let source = if let Some(raw) = env.map(str::trim).filter(|_| parsed_env.is_some()) {
        format!("{env_name}={raw}")
    } else if matches!(configured, CpuFirst::Only | CpuFirst::Gpu) {
        format!("CpuFirst::{configured:?}")
    } else {
        return None;
    };
    Some(format!(
        "{source} requests CPU-first rendering, but Rune was compiled without the `cpu-boot` \
         feature; opening directly on the GPU (enable `cpu-boot` on `rune`)"
    ))
}

/// Emits the missing-`cpu-boot` warning at most once per `warned` flag.
///
/// Records `cpu_first.feature_missing` (note `"cpu-boot"`), prints to stderr on non-wasm targets,
/// emits a degraded [`rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback`] diagnostic,
/// and returns `Some(message)` on the first emission so web callers can forward to `console.warn`.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn warn_missing_cpu_boot_with(
    warned: &AtomicBool,
    configured: CpuFirst,
    env_name: &str,
    env: Option<&str>,
) -> Option<String> {
    if warned.load(Ordering::Relaxed) {
        return None;
    }
    let msg = format_missing_cpu_boot_warning(configured, env_name, env)?;
    if warned.swap(true, Ordering::Relaxed) {
        return None;
    }
    crate::marks::mark("cpu_first.feature_missing");
    if !crate::marks::noted("cpu_first.feature_missing") {
        crate::marks::note("cpu_first.feature_missing", "cpu-boot");
    }
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Surface,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
        None,
        &msg,
    );
    Some(msg)
}

/// Emits the missing-`cpu-boot` warning once per process when `cpu-boot` is compiled out and
/// `configured` or `env` explicitly requests CPU-first rendering.
#[doc(hidden)]
pub fn warn_missing_cpu_boot(
    configured: CpuFirst,
    env_name: &str,
    env: Option<&str>,
) -> Option<String> {
    if cfg!(feature = "cpu-boot") {
        return None;
    }
    warn_missing_cpu_boot_with(&MISSING_CPU_BOOT_WARNED, configured, env_name, env)
}
