//! Platform-neutral file handles re-exported from `rune_transfer::file_handle`, plus the
//! `wasm32` JavaScript bridge registration wired to `/src/platform/web/bridge.js`.

#[cfg(any(
    target_os = "android",
    target_os = "ios",
    all(test, not(target_arch = "wasm32"))
))]
pub(crate) use rune_transfer::file_handle::read_file_range;
pub use rune_transfer::file_handle::{FileHandle, FileHandleProvider};
#[cfg(test)]
pub(super) use rune_transfer::file_handle::{MAX_JS_SAFE_INT, web_slice_bounds};

#[cfg(target_arch = "wasm32")]
pub(crate) fn register_web_ops() {
    rune_transfer::file_handle::register_web_ops(rune_transfer::file_handle::FileHandleWebOps {
        picked_file: js::picked_file,
        release_picked_file: js::release_picked_file,
        read_picked_file: js::read_picked_file,
        read_picked_file_range: js::read_picked_file_range,
        write_picked_file: js::write_picked_file,
    });
}

#[cfg(target_arch = "wasm32")]
pub(crate) mod js {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(module = "/src/platform/web/bridge.js")]
    extern "C" {
        #[wasm_bindgen(js_name = claimPickedFile)]
        pub(crate) fn claim_picked_file(id: u32) -> bool;
        #[wasm_bindgen(js_name = pickedFile)]
        pub(super) fn picked_file(id: u32) -> JsValue;
        #[wasm_bindgen(js_name = releasePickedFile)]
        pub(super) fn release_picked_file(id: u32);
        #[wasm_bindgen(js_name = readPickedFile)]
        pub(super) fn read_picked_file(id: u32) -> js_sys::Promise;
        #[wasm_bindgen(js_name = readPickedFileRange)]
        pub(super) fn read_picked_file_range(id: u32, start: f64, end: f64) -> js_sys::Promise;
        #[wasm_bindgen(js_name = writePickedFile)]
        pub(super) fn write_picked_file(id: u32, bytes: &js_sys::Uint8Array) -> js_sys::Promise;
    }
}
