//! Compatibility shim re-exporting [`rune_shell::share`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::share::*;
#[cfg(test)]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
use crate::runtime::Waker;
#[cfg(test)]
#[path = "share/tests.rs"]
mod tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "share"]
pub mod incoming {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::share::incoming::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use crate::app::App;
    #[allow(unused_imports)]
    use crate::open_url::incoming::{Glue, Inbox, Listening};
    #[cfg(test)]
    #[path = "incoming_tests.rs"]
    mod tests;
}
