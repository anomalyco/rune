//! Compatibility shim re-exporting [`rune_host::window`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::window::*;
#[cfg(target_arch = "wasm32")]
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod color_scheme {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::color_scheme::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU8, Ordering};
    #[cfg(test)]
    #[path = "color_scheme_tests.rs"]
    mod tests;
}
