//! Compatibility shim re-exporting [`rune_host::quit`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::quit::*;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::sync::{Arc, Mutex};
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "quit/tests.rs"]
#[allow(unsafe_code)]
mod tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "quit"]
pub mod cleanup {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::quit::cleanup::*;
    #[allow(unused_imports)]
    use std::fmt;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "cleanup_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "quit"]
pub mod relaunch {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::quit::relaunch::*;
    #[cfg(test)]
    #[path = "relaunch_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "quit"]
pub mod request {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::quit::request::*;
    #[allow(unused_imports)]
    use super::{After, Loop, QuitReason};
    #[cfg(test)]
    #[path = "request_tests.rs"]
    mod tests;
}
