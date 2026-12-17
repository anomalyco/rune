//! `TextSystem`-backed integration tests for `rune_text_fonts::system_fonts`.

#[cfg(not(target_arch = "wasm32"))]
mod async_load_tests;
mod cjk_mono_tests;
#[cfg(windows)]
mod direct_write_tests;
#[cfg(not(target_arch = "wasm32"))]
mod dispatch_tests;
mod emoji_family_tests;
mod keyboard_tests;
mod named_list_tests;
mod script_fallbacks_tests;
pub(crate) mod tests;
mod warm_tests;
#[cfg(not(target_arch = "wasm32"))]
mod windows_fast_path {
    mod tests;
}
