//! Split facade integration test harness: desktop `platform` modules and `window::session_lock`.

include!("facade_shim/root.rs");

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/platform"]
pub mod platform {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::*;
    include!("facade_shim/platform_desktop_1.rs");
    include!("facade_shim/platform_desktop_2.rs");
    include!("facade_shim/platform_desktop_3.rs");
    include!("facade_shim/platform_desktop_4.rs");
    include!("facade_shim/platform_desktop_5.rs");
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/window"]
pub mod window {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod session_lock {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::session_lock::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
        #[allow(unused_imports)]
        use super::WakeEvent;
        #[allow(unused_imports)]
        use super::shell_hooks::{self, HandleState, HubCommand, OnSessionLockEvent, SessionLockEvent};
        #[allow(unused_imports)]
        use crate::platform::session_lock_machine::{self, Effect, Event, State};
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[allow(unused_imports)]
        use crate::platform::session_lock::{SessionLockWire, UNLOCK_SYNC_EXIT_TIMEOUT, WireOutcome};
        #[path = "session_lock_tests.rs"]
        mod tests;
    }
}
