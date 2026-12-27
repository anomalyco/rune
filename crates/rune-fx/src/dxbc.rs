//! Crate-local precompiled DXBC SM 5.1 shader archive (`fx_dx12.dxbc`) for `rune-fx`.
//!
//! Registered lazily on `FxRenderer` / fire-sim pipeline initialization so binaries that never
//! link or construct `rune-fx` dead-strip its `.dxbc` bytes completely under Thin LTO.

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test))]
#[path = "dxbc_table.rs"]
pub(crate) mod table;

#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), test))]
pub(crate) static LIBRARY: &[u8] = include_bytes!("shaders/fx_dx12.dxbc");

/// Registers `rune-fx`'s precompiled DXBC SM 5.1 shader archive with `rune-gpu`.
///
/// Idempotent and zero-cost after the first call; no-op on non-Windows targets.
#[inline]
pub(crate) fn register_builtin_library() {
    #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            rune_gpu::register_builtin_dxbc_library(LIBRARY, table::ENTRIES);
        });
    }
}