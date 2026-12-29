//! Compatibility shim re-exporting `rune_devtools::tooling` (or the `rune-host`-backed public
//! surface when `devtools` is disabled) and mounting retained unit tests.

#[cfg(any(feature = "devtools", all(test, not(target_arch = "wasm32"))))]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::tooling::*;

#[cfg(not(any(feature = "devtools", all(test, not(target_arch = "wasm32")))))]
mod lean {
    pub use crate::app::Args;
    pub use crate::app::args::{DEFAULT_SHUTTER_ANGLE, MAX_SHUTTER_SAMPLES, Shutter};
    pub use crate::app::flags::{FlagSpec, FlagValue, flags};
    pub use crate::app::headless_run::headless_run;
    pub use crate::app::headless_stepper::rgba::{
        HeadlessPixelFormat, HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame,
    };
    pub use crate::app::headless_stepper::stepper::HeadlessStepper;
    pub use crate::app::headless_stepper::timings::{PassTimings, RenderPassTiming};
    pub use crate::app::{
        AppSpec, CaptureEncode, CapturedFrame, CapturedGpuFrame, Chrome, FnFrameSink, FrameSink,
        GpuFrameRequest, GpuFrameSink, HeadlessRun, PointerAction, RELAUNCH_DROPS, ScriptEvent,
        ScriptPoint, TimedEvent, WindowFrame, capture_color_info, extra_args, frame_sink_fn,
        initial_state, is_headless, run, run_windows, run_windows_with, run_windows_with_args,
        run_windows_with_cpu_first, run_with, set_app_id, set_extra_args, try_run_windows_with,
        try_run_windows_with_args, try_run_windows_with_args_report,
        try_run_windows_with_cpu_first, try_run_windows_with_report, without_relaunch_drops,
    };
    pub use rune_host::platform::process_age::process_age;

    /// Reports that agent tooling is not compiled in when `devtools` is disabled.
    pub fn headless<S: 'static>(app: crate::app::App<S>, args: Args) {
        let _ = (app, args);
        crate::app::finish_start(Err(crate::app::StartError::Window(
            crate::app::WITHOUT_TOOLING.into(),
        )));
    }

    /// No-op placeholder for `set_tree_hook` when `devtools` is disabled.
    #[cfg(any(feature = "json", target_arch = "wasm32"))]
    pub fn set_tree_hook(f: impl Fn(&mut rune_json::Value) + Send + Sync + 'static) {
        let _ = f;
    }
}

#[cfg(not(any(feature = "devtools", all(test, not(target_arch = "wasm32")))))]
pub use lean::*;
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
