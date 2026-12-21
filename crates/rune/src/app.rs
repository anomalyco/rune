//! Compatibility shim re-exporting [`rune_host::app`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::app::*;
#[cfg(test)]
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
#[path = "app/remote_notification_tests.rs"]
mod remote_notification_tests;
#[cfg(target_arch = "wasm32")]
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod dev_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::dev_state::*;
    #[cfg(test)]
    #[path = "dev_state_tests.rs"]
    mod tests;
}
