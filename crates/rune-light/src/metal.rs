//! Crate-local precompiled native Metal shader library (`light_native*.metallib`) for `rune-light`.
//!
//! Registered lazily on `LightRenderer` / `GlassRenderer` initialization so binaries that never
//! link or construct `rune-light` dead-strip its `.metallib` bitcode completely under Thin LTO.

#![forbid(unsafe_code)]

#[cfg(any(target_os = "macos", target_os = "ios", test))]
#[path = "metal_table.rs"]
pub(crate) mod table;

#[cfg(target_os = "macos")]
pub(crate) static LIBRARY: &[u8] = include_bytes!("shaders/light_native.metallib");
#[cfg(all(target_os = "ios", not(target_abi = "sim")))]
pub(crate) static LIBRARY: &[u8] = include_bytes!("shaders/light_native_ios.metallib");
#[cfg(all(target_os = "ios", target_abi = "sim"))]
pub(crate) static LIBRARY: &[u8] = include_bytes!("shaders/light_native_ios_sim.metallib");

/// Registers `rune-light`'s precompiled native Metal shader library with `rune-gpu`.
///
/// Idempotent and zero-cost after the first call; no-op on non-Apple targets or when
/// `rune-gpu/metal-backend` is disabled.
#[inline]
pub(crate) fn register_builtin_library() {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            rune_gpu::register_builtin_metal_library(LIBRARY, table::SOURCES, table::FUNCTIONS);
        });
    }
}
