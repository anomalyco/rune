//! Split facade integration test harness: desktop `platform::{ios, android}`,
//! `embed_frame::prestep_tests`, and cross-module tests referencing `ios`/`android`.
//! On `ios`, `android`, and `wasm32`, these stay mounted inside `rune --lib`.

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
include!("facade_shim/root.rs");

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/platform"]
pub mod platform {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::*;
    #[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
    #[allow(unused_imports)]
    pub(crate) use rune::embed;
    #[doc(hidden)]
    #[path = "."]
    pub(crate) mod embed_frame {
        #[allow(dead_code, unused_imports)]
        #[path = "embed_frame/damage.rs"]
        mod damage;
        #[allow(dead_code, unused_imports)]
        #[path = "embed_frame/inner.rs"]
        mod inner;
        #[allow(dead_code, unused_imports)]
        pub(crate) use self::damage::*;
        #[allow(dead_code, unused_imports)]
        pub(crate) use self::inner::*;
        #[allow(unused_imports)]
        use crate::frame::clock::FrameClock;
        #[allow(unused_imports)]
        use crate::frame::host_step::{self, Acquire, Gate, StepInfo};
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::Missed;
        #[path = "embed_frame_prestep_tests.rs"]
        mod prestep_tests;
    }
    #[allow(dead_code, unused_imports)]
    pub(crate) mod android;
    #[allow(dead_code, unused_imports)]
    pub(crate) mod ios;
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "network/tests.rs"]
        mod tests;
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/app"]
pub mod app {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::*;
    #[path = "remote_notification_tests.rs"]
    mod remote_notification_tests;
}

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/file_dialog"]
pub mod file_dialog {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::file_dialog::*;
    #[path = "photos_tests.rs"]
    mod photos_tests;
}

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod inspect_socket {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::inspect_socket::*;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "inspect_socket/mobile_tests.rs"]
        mod mobile_tests;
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
            #[path = "inspect_socket/mobile/mobile_policy_tests.rs"]
            mod mobile_policy_tests;
        }
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/user_presence"]
pub mod user_presence {
    #[allow(unused_imports)]
    use crate::*;
    pub use rune_el::user_presence::*;
    mod tests;
}

#[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/window"]
pub mod window {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::window::*;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod host {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::*;
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::sync::{Arc, Weak};
        #[allow(unused_imports)]
        use winit::keyboard::ModifiersState;
        #[allow(unused_imports)]
        use super::file_drop::FileDrop;
        #[allow(unused_imports)]
        use super::handle::WindowHandle;
        #[allow(unused_imports)]
        use super::state::{Life, ReopenState, Rest};
        #[allow(unused_imports)]
        use super::surface::Win;
        #[allow(unused_imports)]
        use super::{WakeGate, sync_screen_origin_core};
        #[allow(unused_imports)]
        use crate::frame::clock::FrameClock;
        #[allow(unused_imports)]
        use crate::frame::surface_stats::SurfaceMeter;
        #[allow(unused_imports)]
        use crate::render::{Gpu, Renderer};
        #[allow(unused_imports)]
        use crate::runtime::Waker;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::app::{Args, Chrome};
        #[allow(unused_imports)]
        use crate::windows::WindowOptions;
        #[allow(unused_imports)]
        use init::{HostInit, HostWaker};
        #[doc(hidden)]
        #[path = "."]
        pub mod shared {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::shared::*;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use super::app::TypedWindowApp;
            #[allow(unused_imports)]
            use super::{Host, HostInit, HostWaker, SpecGeometry};
            #[allow(unused_imports)]
            use crate::SharedWindowSpec;
            #[allow(unused_imports)]
            use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
            #[allow(unused_imports)]
            use crate::app::{Args, Shared};
            #[allow(unused_imports)]
            use crate::runtime::{Env, SharedState};
            #[allow(unused_imports)]
            use crate::window::WindowHandle;
            #[allow(unused_imports)]
            use crate::window::shell_hooks::{IncomingListeners, ShortcutsGuard};
            #[path = "host/shared_compositor_tests.rs"]
            mod compositor_tests;
        }
    }
}
