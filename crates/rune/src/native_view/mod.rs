//! Compatibility shim re-exporting [`rune_shell::native_view`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::native_view::*;
#[cfg(target_arch = "wasm32")]
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(test, target_arch = "wasm32")))]
#[doc(hidden)]
#[path = "."]
pub mod web {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::native_view::web::*;
    #[cfg(test)]
    #[path = "web/plan_tests.rs"]
    mod plan_tests;
}
