//! Compatibility shim re-exporting [`rune_shell::clipboard`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::clipboard::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{Arc, Once, mpsc};
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
use std::time::Duration;
#[cfg(test)]
#[cfg(any(test, target_arch = "wasm32"))]
#[allow(unused_imports)]
use crate::Runtime;
#[cfg(test)]
#[allow(unused_imports)]
use crate::Waker;
#[cfg(test)]
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
use rune_core::time::Instant;
#[cfg(test)]
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
use rune_core::zeroize::Zeroizing;
#[cfg(test)]
#[path = "clipboard/offer_tests.rs"]
mod offer_tests;
#[cfg(test)]
#[path = "clipboard/tests.rs"]
mod tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "clipboard"]
pub mod watch {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::clipboard::watch::*;
    #[cfg(test)]
    #[path = "watch_tests.rs"]
    mod tests;
}
