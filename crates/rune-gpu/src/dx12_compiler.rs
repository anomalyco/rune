//! Windows DX12 shader compiler selection: dynamic DXC by explicit full path when the app names
//! its `dxcompiler.dll` (`set_dxc_path`) or ships it beside its executable, and FXC
//! (`d3dcompiler_47.dll`) otherwise.
//!
//! Passing a bare DLL name lets Windows' DLL search order (including `PATH` and the current
//! working directory) load an unrelated app's incompatible `dxcompiler.dll` and crash the first
//! shader compile. Resolving only an absolute path to a file (the app's, or inside the running
//! executable's directory) prevents `PATH` lookups, leaves apps that do not ship DXC on FXC
//! unchanged, and probes the filesystem at most once per process during GPU initialization
//! (never in the frame loop).
//!
//! If dynamic DXC still fails to initialize a DX12 instance (for example a corrupt, wrong-arch,
//! or incompatible `dxcompiler.dll`), [`create_with_fxc_fallback`] retries immediately with
//! `wgpu::Dx12Compiler::Fxc`, latching FXC process-wide and queuing the degraded diagnostic
//! strictly after the FXC retry succeeds so launch never stalls on an empty instance and
//! unrelated DX12 init failures never poison the DXC latch.

use std::sync::atomic::{AtomicBool, Ordering};

/// File name of the redistributable DirectX Shader Compiler DLL looked up beside the executable.
pub const DXC_DLL: &str = "dxcompiler.dll";

/// The compiler [`pick`] chose, once.
#[cfg(target_os = "windows")]
static COMPILER: std::sync::OnceLock<crate::Dx12Compiler> = std::sync::OnceLock::new();

/// The `dxcompiler.dll` the app named with [`set_dxc_path`], or none once [`pick`] looked first:
/// whichever sets it first wins, so a path `set_dxc_path` accepted is the one `pick` uses.
#[cfg(target_os = "windows")]
static APP_DXC: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

/// Latched process-wide once dynamic DXC fails to initialize a DX12 instance and an FXC retry
/// succeeds, so subsequent [`pick`] calls return FXC directly without retrying the failing DLL.
static FXC_FALLBACK: AtomicBool = AtomicBool::new(false);

/// First dynamic-DXC fallback notice recorded while an internal GPU init lock may be held;
/// flushed once outside locks by [`flush_fallback_notice`].
#[cfg(target_os = "windows")]
static FALLBACK_NOTICE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Whether [`FALLBACK_NOTICE`] has already been emitted to stderr and diagnostics.
#[cfg(target_os = "windows")]
static FALLBACK_REPORTED: AtomicBool = AtomicBool::new(false);

/// Names the `dxcompiler.dll` to compile DX12 shaders with, for an app that keeps it somewhere
/// other than beside its executable (a single-file app that unpacks it into its cache folder).
/// It's used instead of the one beside the executable, under the same rules: an absolute path to
/// a file, else FXC. Call it before the GPU starts: once [`pick`] has chosen, or after a first
/// call, it changes nothing and returns `false`.
#[cfg(target_os = "windows")]
pub fn set_dxc_path(path: impl Into<std::path::PathBuf>) -> bool {
    APP_DXC.set(Some(path.into())).is_ok()
}

/// Picks the DX12 shader compiler once for the current process.
///
/// On Windows, returns `wgpu::Dx12Compiler::DynamicDxc` with the explicit full path to
/// `dxcompiler.dll` when the app named it with `set_dxc_path` or, without one, when that file
/// sits directly in the running executable's directory, and `wgpu::Dx12Compiler::Fxc` otherwise.
/// Once a dynamic DXC DLL fails to initialize a DX12 instance and an FXC retry succeeds, returns
/// `wgpu::Dx12Compiler::Fxc` for the rest of the process. The filesystem check is cached per
/// process via `OnceLock` so GPU re-creation never re-stats disk and the frame loop performs no
/// file I/O.
///
/// Outside Windows, always returns `wgpu::Dx12Compiler::Fxc` with no filesystem access.
pub fn pick() -> crate::Dx12Compiler {
    pick_with_latch(&FXC_FALLBACK, || {
        #[cfg(target_os = "windows")]
        {
            COMPILER
                .get_or_init(|| match APP_DXC.get_or_init(|| None) {
                    Some(dll) => from_dll(dll),
                    None => from_exe(std::env::current_exe().ok().as_deref()),
                })
                .clone()
        }
        #[cfg(not(target_os = "windows"))]
        {
            crate::Dx12Compiler::Fxc
        }
    })
}

/// Resolves the effective DX12 shader compiler, returning `Fxc` immediately when `latch` is set
/// and otherwise invoking `resolve`.
pub(crate) fn pick_with_latch(
    latch: &AtomicBool,
    resolve: impl FnOnce() -> crate::Dx12Compiler,
) -> crate::Dx12Compiler {
    if latch.load(Ordering::Acquire) {
        return crate::Dx12Compiler::Fxc;
    }
    resolve()
}

/// Creates a DX12 instance with `compiler`, retrying once with `wgpu::Dx12Compiler::Fxc` when
/// `compiler` is `DynamicDxc` and `is_ready` reports that DX12 did not initialize.
///
/// Runs `on_fallback` with the failed `dxc_path` strictly after the FXC retry succeeds
/// (`is_ready(&fallback)` is true), so an unrelated DX12 initialization failure that also fails
/// under FXC neither latches FXC process-wide nor queues a misleading fallback diagnostic.
pub fn create_with_fxc_fallback<I>(
    compiler: crate::Dx12Compiler,
    mut build: impl FnMut(crate::Dx12Compiler) -> I,
    is_ready: impl Fn(&I) -> bool,
    on_fallback: impl FnOnce(&str),
) -> I {
    let dxc_path = match &compiler {
        crate::Dx12Compiler::DynamicDxc { dxc_path } => Some(dxc_path.clone()),
        _ => None,
    };
    let first = build(compiler);
    if is_ready(&first) {
        return first;
    }
    let Some(dxc_path) = dxc_path else {
        return first;
    };
    let fallback = build(crate::Dx12Compiler::Fxc);
    if is_ready(&fallback) {
        on_fallback(&dxc_path);
    }
    fallback
}

/// Formats the diagnostic message emitted once when dynamic DXC fails to initialize DX12 and Rune
/// falls back to FXC (`d3dcompiler_47.dll`).
#[cold]
#[inline(never)]
#[cfg_attr(not(any(target_os = "windows", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
pub(crate) fn format_fxc_fallback_message(dxc_path: &str) -> String {
    format!(
        "DX12 dynamic DXC failed to initialize from {dxc_path:?}; falling back to FXC (d3dcompiler_47.dll)"
    )
}

/// Emits a `ShaderPrecompiledFallback` degraded diagnostic and stderr notice for a dynamic-DXC to
/// FXC fallback. Must be called outside internal GPU initialization locks (`GPU_INIT`).
#[cold]
#[inline(never)]
#[cfg_attr(not(any(target_os = "windows", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
pub(crate) fn emit_fxc_fallback_notice(message: &str) {
    eprintln!("rune-gpu: {message}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
        None,
        message,
    );
}

/// Latches `latch` to FXC and records the first fallback notice in `notice` without invoking any
/// diagnostic hooks (safe to call while holding internal GPU locks). Returns `true` on the first
/// transition from DXC to FXC.
#[cfg_attr(not(any(target_os = "windows", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
pub(crate) fn record_fxc_fallback_in(
    latch: &AtomicBool,
    notice: &std::sync::OnceLock<String>,
    dxc_path: &str,
) -> bool {
    let first = !latch.swap(true, Ordering::AcqRel);
    if first {
        if let Err(duplicate) = notice.set(format_fxc_fallback_message(dxc_path)) {
            drop(duplicate);
        }
    }
    first
}

/// Flushes a recorded fallback notice at most once, passing the message to `emit` outside locks.
#[cfg_attr(not(any(target_os = "windows", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
pub(crate) fn flush_fallback_notice_in(
    notice: &std::sync::OnceLock<String>,
    reported: &AtomicBool,
    emit: impl FnOnce(&str),
) -> bool {
    let Some(message) = notice.get() else {
        return false;
    };
    if reported.swap(true, Ordering::AcqRel) {
        return false;
    }
    emit(message);
    true
}

/// Whether `instance` successfully initialized a DX12 HAL backend on Windows.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub fn instance_has_dx12(instance: &crate::Instance) -> bool {
    // SAFETY: borrows wgpu's DX12 HAL instance solely to check whether DX12 initialized.
    unsafe { instance.as_hal::<wgpu::hal::api::Dx12>() }.is_some()
}

/// Latches process-wide FXC fallback and queues the diagnostic notice for [`flush_fallback_notice`]
/// to emit once internal GPU locks are released.
#[cfg(target_os = "windows")]
pub fn latch_fxc_fallback(dxc_path: &str) {
    record_fxc_fallback_in(&FXC_FALLBACK, &FALLBACK_NOTICE, dxc_path);
}

/// Emits any queued dynamic-DXC fallback notice to stderr and diagnostics once per process.
/// Callers holding `GPU_INIT` or `MADE_INSTANCES` must call this only after releasing those locks.
#[cfg(target_os = "windows")]
pub fn flush_fallback_notice() {
    flush_fallback_notice_in(&FALLBACK_NOTICE, &FALLBACK_REPORTED, emit_fxc_fallback_notice);
}

/// Resolves the DX12 shader compiler for a given executable path without consulting `PATH` or the
/// current working directory.
///
/// Returns `wgpu::Dx12Compiler::DynamicDxc` only when `exe` has an absolute parent directory
/// containing a regular file named `dxcompiler.dll` whose full path is valid UTF-8. In every
/// other case (missing `exe`, relative path, missing DLL, or directory named `dxcompiler.dll`)
/// returns `wgpu::Dx12Compiler::Fxc`.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_exe(exe: Option<&std::path::Path>) -> crate::Dx12Compiler {
    let Some(exe_dir) = exe.and_then(std::path::Path::parent) else {
        return crate::Dx12Compiler::Fxc;
    };
    from_exe_dir(exe_dir)
}

/// Resolves the DX12 shader compiler for a given executable directory.
///
/// Rejects any non-absolute directory so `wgpu-hal` is never handed a bare DLL name or relative
/// path that Windows' loader could satisfy from `PATH` or the current working directory.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_exe_dir(exe_dir: &std::path::Path) -> crate::Dx12Compiler {
    if !exe_dir.is_absolute() {
        return crate::Dx12Compiler::Fxc;
    }
    from_dll(&exe_dir.join(DXC_DLL))
}

/// Resolves the DX12 shader compiler for a `dxcompiler.dll` path: `DynamicDxc` only for an
/// absolute path to a regular file that is valid UTF-8, `Fxc` otherwise.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_dll(dll: &std::path::Path) -> crate::Dx12Compiler {
    if !dll.is_absolute() || !dll.is_file() {
        return crate::Dx12Compiler::Fxc;
    }
    match dll.to_str() {
        Some(dxc_path) => crate::Dx12Compiler::DynamicDxc {
            dxc_path: dxc_path.to_owned(),
        },
        None => crate::Dx12Compiler::Fxc,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "dx12_compiler_tests.rs"]
mod tests;
