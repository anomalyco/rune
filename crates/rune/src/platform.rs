//! Compatibility shim re-exporting [`rune_host::platform`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::platform::*;

#[cfg(target_os = "android")]
pub mod android;
#[cfg(all(test, any(target_os = "ios", target_arch = "wasm32")))]
pub(crate) mod android;
#[cfg(all(test, unix, not(any(target_os = "android", target_os = "ios"))))]
#[path = "platform/android"]
mod android_document {
    pub(super) mod document_file;
    mod document_tests;
}
#[cfg(all(test, unix, not(any(target_os = "android", target_os = "ios"))))]
#[path = "platform/android"]
mod android_logcat {
    mod logcat;
    mod logcat_tests;
}
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
pub mod embed;
#[cfg(any(test, all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows"))))]
pub(crate) mod embed_frame;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod gl_links;
#[cfg(target_os = "ios")]
pub mod ios;
#[cfg(all(test, any(target_os = "android", target_arch = "wasm32")))]
pub(crate) mod ios;
#[cfg(target_arch = "wasm32")]
pub mod web;
#[doc(hidden)]
#[path = "platform/web_math/history.rs"]
pub mod web_history;
#[path = "platform/web_math/service_worker.rs"]
pub mod web_sw;
#[path = "platform/web_math/wasm_worker.rs"]
pub(crate) mod wasm_worker;
#[cfg(target_arch = "wasm32")]
pub(crate) mod web_math;
#[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod network {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::network::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };
    #[allow(unused_imports)]
    use crate::{NetworkKind, NetworkStatus};
    #[cfg(test)]
    #[path = "network/tests.rs"]
    mod tests;
}
#[cfg(target_arch = "wasm32")]
#[cfg(test)]
#[doc(hidden)]
#[path = "platform"]
pub mod shortcuts_inhibit {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::shortcuts_inhibit::*;
    #[cfg(test)]
    #[path = "shortcuts_inhibit/tests.rs"]
    mod tests;
}
