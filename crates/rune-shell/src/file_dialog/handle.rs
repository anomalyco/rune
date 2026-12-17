//! Platform-neutral file handles re-exported from `rune_transfer::file_handle`, plus `wasm32`
//! dispatch through `rune_host::platform::target_hooks`.

#[cfg(any(
    target_os = "android",
    target_os = "ios",
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))
))]
#[doc(hidden)] pub use rune_transfer::file_handle::read_file_range;
pub use rune_transfer::file_handle::{FileHandle, FileHandleProvider};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_transfer::file_handle::{MAX_JS_SAFE_INT, web_slice_bounds};

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn register_web_ops() {
    rune_host::platform::target_hooks::ensure_registered();
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod js {
    #[doc(hidden)] pub fn claim_picked_file(id: u32) -> bool {
        rune_host::platform::target_hooks::web_claim_picked_file(id)
    }
}
