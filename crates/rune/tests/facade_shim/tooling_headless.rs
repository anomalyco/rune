// Split `tooling::headless` facade module mounted by `tests` harness.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::tooling::headless::*;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use crate::time::Instant;
#[allow(unused_imports)]
use super::*;
#[allow(unused_imports)]
use crate::app::headless_stepper::{rgba, stepper, timings};
#[allow(unused_imports)]
use app::HeadlessApp;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use capture::{OutputSink, rebind_capture_target, report_run_summary, resize_capture_target};
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use chrome::report_traffic_light_overlaps;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use frame::{HeadlessFrame, HeadlessLoop};
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use windows::{WindowPool, await_key_in_pool, fire_in_pool};
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use run_pool::run_headless_pool;
#[path = "../../src/tooling/headless/await_key_tests.rs"]
mod await_key_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/realtime_tests.rs"]
mod realtime_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/open_window_tests.rs"]
mod open_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/shared_window_tests.rs"]
mod shared_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/shared_window_local_tests.rs"]
mod shared_window_local_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/scene_window_tests.rs"]
mod scene_window_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/gpu_sink_tests.rs"]
mod gpu_sink_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/hdr_encode_tests.rs"]
mod hdr_encode_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../../src/tooling/headless/overlay_tests.rs"]
mod overlay_tests;
#[path = "../../src/tooling/headless/stepper_tests.rs"]
mod stepper_tests;
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod app {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::app::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use crate::app::Shared;
    #[allow(unused_imports)]
    use crate::compose::Compositor;
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[allow(unused_imports)]
    use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults};
    #[allow(unused_imports)]
    use crate::runtime::{AppDriver, RuntimeCore, Waker};
    #[allow(unused_imports)]
    use crate::tooling::{Kind, script_input_at};
    #[path = "headless/app_tests.rs"]
    mod tests;
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod capture {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::capture::*;
    #[allow(unused_imports)]
    use std::io::Write;
    #[allow(unused_imports)]
    use rune_json::json;
    #[allow(unused_imports)]
    use crate::tooling::{Args, Ev, Trace};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use crate::tooling::record::DecodedFrame;
    #[allow(unused_imports)]
    use super::frame::{FrameShot, HeadlessLoop};
    #[allow(unused_imports)]
    use super::windows::{HostedWindow, WindowPool};
    #[allow(unused_imports)]
    use super::{Timeline, dims_px, paint_traffic_lights, publish_run};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/capture_tests.rs"]
    mod tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/popup_tests.rs"]
    mod popup_tests;
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod clip {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::clip::*;
    #[allow(unused_imports)]
    use rune_json::{Value, json};
    #[allow(unused_imports)]
    use crate::tooling::{Args, Ev, Kind};
    #[allow(unused_imports)]
    use super::{frame::HeadlessLoop, windows::{HostedWindow, WindowPool}};
    #[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
    #[path = "headless/clip_tests.rs"]
    mod tests;
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod frame {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::frame::*;
    #[allow(unused_imports)]
    use std::cell::{Cell, RefCell};
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use rune_json::Value;
    #[allow(unused_imports)]
    use crate::app::SharedCore;
    #[allow(unused_imports)]
    use crate::render::{Gpu, Offscreen, Renderer};
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use crate::tooling::{Args, Chrome, Shot, Trace, loop_check};
    #[allow(unused_imports)]
    use super::app::HeadlessApp;
    #[cfg(all(test, feature = "frame-profile"))]
    #[path = "headless/frame_tests.rs"]
    mod tests;
    #[path = "headless/settle_tests.rs"]
    mod settle_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod settle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::headless::frame::settle::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_json::{Value, json};
        #[allow(unused_imports)]
        use crate::app::SharedCore;
        #[allow(unused_imports)]
        use crate::frame::host_step::{RenderPrep, StepInfo, prepare_gpu_resources};
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, StageGuard};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::tooling::Shot;
        #[allow(unused_imports)]
        use super::super::HeadlessWake;
        #[allow(unused_imports)]
        use super::super::app::{HeadlessApp, HeadlessRenderArgs};
        #[allow(unused_imports)]
        use super::super::gpu_sink::AcquiredGpuFrame;
        #[allow(unused_imports)]
        use super::{
            FrameShot, HeadlessFrame, HeadlessLoop, PreparedCpuFrame, PreparedGpuFrame,
            PreparedHeadlessFrame, SETTLE_PASSES, take_window_frame,
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "headless/frame/settle_tests.rs"]
        mod settle_tests;
    }
}
#[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", test)))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod inspect {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::inspect::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::frame::clock::FrameClock;
    #[allow(unused_imports)]
    use crate::render::{Gpu, Renderer};
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use crate::tooling::inspect_socket::HostInspectState;
    #[allow(unused_imports)]
    use crate::tooling::inspect_socket::transport::InspectServer;
    #[allow(unused_imports)]
    use crate::tooling::{Args, Length, StartError, dev_tooling_enabled, try_desktop};
    #[allow(unused_imports)]
    use super::HeadlessWake;
    #[allow(unused_imports)]
    use super::gpu_sink::resolve_capture_format;
    #[allow(unused_imports)]
    use super::windows::{HostedWindow, WindowPool};
    #[allow(unused_imports)]
    use dispatch::HeadlessInspectBridge;
    #[allow(unused_imports)]
    use pacing::{
        compute_next_deadline, next_paced_tick, poll_hidden_window, sanitize_tick_dur,
        window_needs_immediate_work, window_should_render_now, window_wants_paced_ticks,
    };
    #[allow(unused_imports)]
    use surface::{WindowSurface, render_window};
    #[path = "headless/inspect_tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod input {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::headless::inspect::input::*;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[allow(unused_imports)]
        use rune_json::json;
        #[allow(unused_imports)]
        use crate::frame::capture::{CaptureKind, CapturedData};
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::MAX_PENDING_SNAPS;
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::protocol::{ERR_CAPTURE, ERR_OVERLOADED, ERR_WINDOW};
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::transport::{
            ReplyHandle, SnapWriteJob, SnapWriter, try_increment_bounded,
        };
        #[allow(unused_imports)]
        use crate::tooling::{
            Ev, Kind, LivePrefs, SyntheticDragOut, cancel_batch_app_drag, dispatch_inspect_runtime_event,
            inspect_event_err, leave_window_on_inspect_switch, step_resize,
        };
        #[allow(unused_imports)]
        use super::super::windows::{HostedWindow, WindowPool, fire_in_pool};
        #[allow(unused_imports)]
        use super::dispatch::find_window_index;
        #[allow(unused_imports)]
        use super::live::{check_headless_event_input_denied, resolve_probed_window_index};
        #[path = "headless/inspect/input_tests.rs"]
        mod tests;
    }
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod plan {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::plan::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use crate::frame::host_step::{draw_ui, prepare_gpu_resources};
    #[allow(unused_imports)]
    use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
    #[allow(unused_imports)]
    use crate::tooling::{Args, StartError, crop, strip};
    #[allow(unused_imports)]
    use parse::{
        BaselineDefaults, PlanCrop, ResolvedShot, ShotSizing, normalize_out_path, parse_plan_json,
        read_plan_source, resolve_shots,
    };
    #[allow(unused_imports)]
    use super::HeadlessWake;
    #[allow(unused_imports)]
    use super::app::HeadlessRenderArgs;
    #[allow(unused_imports)]
    use super::capture::clamped_dims_px;
    #[allow(unused_imports)]
    use super::frame::{SETTLE_PASSES, SettleReadyOutcome, SettleSummary, settle};
    #[allow(unused_imports)]
    use super::windows::HostedWindow;
    #[allow(unused_imports)]
    use super::{paint_traffic_lights, report_traffic_light_overlaps};
    #[path = "headless/plan/tests.rs"]
    mod tests;
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod run_pool {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::run_pool::*;
    #[allow(unused_imports)]
    use super::*;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/run_pool_tests.rs"]
    mod tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/stack_budget_tests.rs"]
    mod stack_budget_tests;
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod shutter {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::shutter::*;
    #[allow(unused_imports)]
    use crate::app::headless_stepper::shutter::f32_to_f16_bits;
    #[path = "headless/shutter/tests.rs"]
    mod tests;
}
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "../../src/tooling"]
pub mod windows {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::headless::windows::*;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use rune_json::{Value, json};
    #[allow(unused_imports)]
    use crate::app::{SharedCore, WindowRequest};
    #[allow(unused_imports)]
    use crate::desktop::displays::VirtualDesktop;
    #[allow(unused_imports)]
    use crate::el::Shell;
    #[allow(unused_imports)]
    use crate::runtime::Env;
    #[allow(unused_imports)]
    use crate::tooling::{Args, runtime_for_configured};
    #[allow(unused_imports)]
    use crate::window::{Life, Sight, WakeEvent};
    #[allow(unused_imports)]
    use crate::WindowHandle;
    #[allow(unused_imports)]
    use super::HeadlessWake;
    #[allow(unused_imports)]
    use super::app::{HeadlessApp, TypedHeadlessApp};
    #[allow(unused_imports)]
    use super::frame::{step_window_frame, take_window_frame};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/windows/focus_tests.rs"]
    mod focus_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/windows/quit_exit_tests.rs"]
    mod quit_exit_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/windows/quit_tests.rs"]
    mod quit_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/windows/target_tests.rs"]
    mod target_tests;
}
