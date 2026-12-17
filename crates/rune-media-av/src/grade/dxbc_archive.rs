//! Crate-local precompiled DXBC SM 5.1 shader archive (`grade_dx12.dxbc`) for `rune-media-av`'s
//! color-grading passes (`grade/pass_*.wgsl`).
//!
//! Registered lazily when `grade` compiles a built-in shader module so binaries that never
//! color-grade frames dead-strip its `.dxbc` bytes completely under Thin LTO.

#[cfg(any(target_os = "windows", test))]
#[path = "dxbc_table.rs"]
pub(crate) mod table;

#[cfg(any(target_os = "windows", test))]
pub(crate) static LIBRARY: &[u8] = include_bytes!("../../shaders/dxbc/grade_dx12.dxbc");

/// Registers `rune-media-av`'s precompiled color-grading DXBC SM 5.1 shader archive with `rune-gpu`.
///
/// Idempotent and zero-cost after the first call; no-op on non-Windows targets.
#[inline]
pub(crate) fn register_builtin_library() {
    #[cfg(target_os = "windows")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            rune_gpu::register_builtin_dxbc_library(LIBRARY, table::ENTRIES);
        });
    }
}
