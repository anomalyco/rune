//! Crate-local precompiled DXBC SM 5.1 shader archive (`media_dx12.dxbc`) for `rune-media`
//! (`video.wgsl`, `dmabuf_format`, and `grade/pass_*.wgsl`).
//!
//! Registered lazily on `SurfaceRenderer` / `GradeRunner` pipeline creation so binaries that
//! never draw video or color-grade frames dead-strip its `.dxbc` bytes completely under Thin LTO.

#[cfg(any(target_os = "windows", test))]
#[path = "dxbc_table.rs"]
pub(crate) mod table;

#[cfg(any(target_os = "windows", test))]
pub(crate) static LIBRARY: &[u8] = include_bytes!("../shaders/dxbc/media_dx12.dxbc");

/// Registers `rune-media`'s precompiled DXBC SM 5.1 shader archive with `rune-gpu`.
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