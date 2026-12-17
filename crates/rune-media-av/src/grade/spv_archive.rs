//! Crate-local precompiled SPIR-V 1.3 shader archive (`grade_vulkan.spv`) for `rune-media-av`'s
//! color-grading passes (`grade/pass_*.wgsl`).
//!
//! Registered lazily when `grade` compiles a built-in shader module so binaries that never
//! color-grade frames dead-strip its `.spv` bytes completely under Thin LTO.

#[cfg(any(target_os = "linux", target_os = "android", test))]
#[path = "spv_table.rs"]
pub(crate) mod table;

#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) static LIBRARY: &rune_gpu::AlignedSpv<[u8]> =
    &rune_gpu::AlignedSpv(*include_bytes!("../../shaders/vulkan/grade_vulkan.spv"));

/// Registers `rune-media-av`'s precompiled color-grading SPIR-V 1.3 shader archive with `rune-gpu`.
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
