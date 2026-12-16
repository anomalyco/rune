//! Crate-local precompiled SPIR-V 1.3 shader archive (`light_vulkan.spv`) for `rune-light`.
//!
//! Registered lazily on `LightRenderer` / `GlassRenderer` initialization so binaries that never
//! link or construct `rune-light` dead-strip its `.spv` bytes completely under Thin LTO.

#![forbid(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "android", test))]
#[path = "spv_table.rs"]
pub(crate) mod table;

#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) static LIBRARY: &rune_gpu::AlignedSpv<[u8]> =
    &rune_gpu::AlignedSpv(*include_bytes!("shaders/light_vulkan.spv"));

/// Registers `rune-light`'s precompiled SPIR-V 1.3 shader archive with `rune-gpu`.
///
/// Idempotent and zero-cost after the first call; no-op on non-Vulkan targets.
#[inline]
pub(crate) fn register_builtin_library() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            rune_gpu::register_builtin_spv_library(LIBRARY, table::ENTRIES);
        });
    }
}