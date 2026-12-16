//! Crate-local precompiled DXBC SM 5.1 shader archive (`light_dx12.dxbc`) for `rune-light`.
//!
//! Registered lazily on `LightRenderer` / `GlassRenderer` initialization so binaries that never
//! link or construct `rune-light` dead-strip its `.dxbc` bytes completely under Thin LTO.

#![forbid(unsafe_code)]

#[cfg(any(target_os = "windows", test))]
#[path = "dxbc_table.rs"]
pub(crate) mod table;

#[cfg(any(target_os = "windows", test))]
pub(crate) static LIBRARY: &[u8] = include_bytes!("shaders/light_dx12.dxbc");

/// Registers `rune-light`'s precompiled DXBC SM 5.1 shader archive with `rune-gpu`.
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