//! Compatibility shim re-exporting [`rune_devtools::tooling`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::tooling::*;
#[cfg(any(target_os = "ios", target_os = "android"))]
#[cfg(test)]
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)]
#[path = "tooling"]
pub mod inspect_socket {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::inspect_socket::*;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "inspect_socket/mobile_tests.rs"]
    mod mobile_tests;
    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod mobile {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::inspect_socket::mobile::*;
        #[allow(unused_imports)]
        use std::net::SocketAddr;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, AtomicUsize};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_json::{Value, json};
        #[allow(unused_imports)]
        use crate::rewind::capture::PrivacyPolicy;
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore, Waker};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::tooling::tree_json_core;
        #[allow(unused_imports)]
        use super::protocol::{
            A11yAuditMethod, ERR_GUARD_REQUIRED, ERR_OVERLOADED, ERR_RECORDING, ERR_SHUTDOWN, ERR_TIMEOUT,
            ERR_WINDOW, FindMethod, Method, TreeDiffMethod, WaitCondition, hello_result_for_transport,
        };
        #[allow(unused_imports)]
        use super::query::{AppearancePatch, eval_a11y_audit, eval_find};
        #[allow(unused_imports)]
        use super::transport::loopback::LoopbackEndpoint;
        #[allow(unused_imports)]
        use super::transport::{IncomingRequest, InspectServer, ReplyHandle};
        #[allow(unused_imports)]
        use super::{HostInspectState, MAX_PENDING_WAITS};
        #[cfg(test)]
        #[path = "inspect_socket/mobile/mobile_policy_tests.rs"]
        mod mobile_policy_tests;
    }
}
#[cfg(all(test, any(target_os = "ios", target_os = "android")))]
#[allow(dead_code)]
#[path = "tooling/test_png.rs"]
pub(crate) mod test_png;
