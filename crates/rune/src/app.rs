//! Compatibility shim re-exporting [`rune_host::app`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::app::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[allow(unused_imports)]
use crate::el::Tx;
#[cfg(test)]
#[cfg(test)]
#[allow(unused_imports)]
use app_args::{app_id_in, set_app_id_in};
#[cfg(test)]
#[cfg(target_arch = "wasm32")]
#[allow(unused_imports)]
use crate::platform::target_hooks::{PendingWebOverlay, WebOverlayDefaults};
#[cfg(test)]
#[path = "app/active_trim_tests.rs"]
mod active_trim_tests;
#[cfg(test)]
#[path = "app/app_hide_tests.rs"]
mod app_hide_tests;
#[cfg(test)]
#[path = "app/app_id_tests.rs"]
mod app_id_tests;
#[cfg(test)]
#[path = "app/remote_notification_tests.rs"]
mod remote_notification_tests;
#[cfg(test)]
#[path = "app/service_tests.rs"]
mod service_tests;
#[cfg(test)]
#[path = "app/memory_tests.rs"]
mod memory_tests;
#[cfg(test)]
#[path = "app/tests.rs"]
mod tests;
#[cfg(all(test, not(target_arch = "wasm32"), not(target_os = "android"), not(target_os = "ios")))]
#[path = "app/try_run_tests.rs"]
mod try_run_tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod config {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::config::*;
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[allow(unused_imports)]
    use rune_el::popup_menu::PopupMenuRequest;
    #[cfg(test)]
    #[path = "config_inline_tests.rs"]
    mod tests;
}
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
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod requests {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::requests::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use std::num::NonZeroU64;
    #[allow(unused_imports)]
    use std::sync::{Mutex, Weak};
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[cfg(test)]
    #[path = "drain_tests.rs"]
    mod drain_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod saved_state {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::saved_state::*;
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[cfg(test)]
    #[path = "saved_state_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod web_island {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::web_island::*;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[allow(unused_imports)]
    use crate::edit::KeyEvent;
    #[allow(unused_imports)]
    use crate::el::{El, Tx};
    #[allow(unused_imports)]
    use crate::runtime::Cx;
    #[cfg(test)]
    #[path = "web_island_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod headless_run {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::headless_run::*;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use std::sync::RwLock;
    #[cfg(not(test))]
    #[allow(unused_imports)]
    use std::sync::atomic::AtomicBool;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[allow(unused_imports)]
    use crate::edit::KeyEvent;
    #[cfg(test)]
    #[path = "headless_run_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod shared_runtime {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::shared_runtime::*;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod headless {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::shared_runtime::headless::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use super::SharedWindowDefaults;
        #[allow(unused_imports)]
        use super::window_parts::shared_window_parts;
        #[allow(unused_imports)]
        use crate::runtime::driver::HeadlessSharedDriver;
        #[allow(unused_imports)]
        use crate::runtime::{Env, Runtime, RuntimeCore, RuntimeHooks};
        #[allow(unused_imports)]
        use crate::{CloseResponse, KeyEvent, SharedWindowSpec, Tx, WindowHandle};
        #[allow(unused_imports)]
        use secondary::HeadlessSecondaryExt;
        #[cfg(test)]
        #[path = "shared_runtime/headless_focus_tests.rs"]
        mod focus_tests;
        #[cfg(test)]
        #[path = "shared_runtime/headless_handle_tests.rs"]
        mod handle_tests;
        #[cfg(test)]
        #[path = "shared_runtime/headless_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod headless_lifecycle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::shared_runtime::headless_lifecycle::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use super::headless::{HeadlessSecondaryOps, HeadlessSharedExt};
        #[allow(unused_imports)]
        use crate::app::{QuitCleanupHook, QuitRequestHook};
        #[allow(unused_imports)]
        use crate::el::Shell;
        #[allow(unused_imports)]
        use crate::quit::cleanup::CleanupBarrier;
        #[allow(unused_imports)]
        use crate::quit::{ScopedQuit, with_scoped_quit};
        #[allow(unused_imports)]
        use crate::runtime::Runtime;
        #[allow(unused_imports)]
        use crate::runtime::driver::HeadlessLifecycleDriver;
        #[allow(unused_imports)]
        use crate::{CloseResponse, QuitCleanupStatus, QuitReason, QuitResponse, Tx};
        #[cfg(test)]
        #[path = "shared_runtime/headless_on_ready_tests.rs"]
        mod on_ready_tests;
        #[cfg(test)]
        #[path = "shared_runtime/headless_quit_cleanup_tests.rs"]
        mod quit_cleanup_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "app"]
pub mod headless_stepper {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::app::headless_stepper::*;
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod stepper {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::app::headless_stepper::stepper::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use crate::app::App;
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[allow(unused_imports)]
        use super::rgba::HeadlessStepperConfig;
        #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
        #[allow(unused_imports)]
        use std::{cell::RefCell, rc::Rc, time::Duration};
        #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
        #[allow(unused_imports)]
        use crate::{
            compose::Compositor,
            el::Tx,
            frame::{encoded::FrameReports, stage::HostObservability},
            render::{
                OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, surface_alpha::AlphaSurface,
            },
            runtime::{Env, Runtime},
            app::{CaptureEncode, FrameSink},
        };
        #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
        #[allow(unused_imports)]
        use super::{
            HeadlessWake,
            gpu_sink::{CapturePlan, GpuSinkDriver, resolve_capture_plan},
            rgba::{HeadlessPixelFormat, LinearRgbaFrame, RgbaFrame},
            timings::{PassTimings, StageAccumulator},
        };
        #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)))]
        #[allow(unused_imports)]
        use super::timings::GpuTimer;
        #[cfg(test)]
        #[path = "headless_stepper/stepper/sinks_tests.rs"]
        mod sinks_tests;
    }
}
