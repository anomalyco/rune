//! Compatibility shim re-exporting [`rune_devtools::tooling`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::tooling::*;
#[cfg(test)]
#[cfg(any(
    not(all(target_arch = "wasm32", not(feature = "tooling"))),
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
#[allow(unused_imports)]
use std::path::PathBuf;
#[cfg(test)]
#[cfg(any(feature = "json", target_arch = "wasm32", test))]
#[allow(unused_imports)]
use rune_json::Value;
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[allow(unused_imports)]
use crate::edit::KeyEvent;
#[cfg(test)]
#[allow(unused_imports)]
use crate::el::El;
#[cfg(test)]
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[allow(unused_imports)]
use crate::el::Tx;
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use crate::runtime::Env;
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::{Cx, Runtime};
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[allow(unused_imports)]
use {crate::edit::{Key, Mods}, crate::render::write_png, crate::runtime::RuntimeCore, rune_json::json};
#[cfg(test)]
#[allow(unused_imports)]
use crate::app::flags;
#[cfg(test)]
#[allow(unused_imports)]
use script::parse_script;
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[allow(unused_imports)]
use trace::r2;
#[cfg(test)]
include!("tooling/parser_tests.rs");
#[cfg(test)]
#[path = "tooling/test_alloc.rs"]
pub(crate) mod test_alloc;
#[cfg(test)]
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tooling/test_png.rs"]
pub(crate) mod test_png;
#[cfg(test)]
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "tooling/args_tests.rs"]
mod args_tests;
#[cfg(test)]
#[path = "tooling/window_tests.rs"]
mod window_tests;
#[cfg(test)]
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "tooling/tests.rs"]
mod tests;
#[cfg(test)]
#[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
#[path = "tooling/tree_at_drag_tests.rs"]
mod tree_at_drag_tests;
#[cfg(test)]
#[path = "tooling/strip_tests.rs"]
mod strip_tests;
#[cfg(test)]
#[path = "tooling/scene_setup_tests.rs"]
mod scene_setup_tests;
#[cfg(test)]
#[path = "tooling/prefer_tests.rs"]
mod prefer_tests;
#[cfg(test)]
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tooling/frame_sink_tests.rs"]
mod frame_sink_tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "tooling"]
pub mod headless {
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
    #[cfg(test)]
    #[path = "headless/await_key_tests.rs"]
    mod await_key_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/realtime_tests.rs"]
    mod realtime_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/open_window_tests.rs"]
    mod open_window_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/shared_window_tests.rs"]
    mod shared_window_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/shared_window_local_tests.rs"]
    mod shared_window_local_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/scene_window_tests.rs"]
    mod scene_window_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/gpu_sink_tests.rs"]
    mod gpu_sink_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/hdr_encode_tests.rs"]
    mod hdr_encode_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "headless/overlay_tests.rs"]
    mod overlay_tests;
    #[cfg(test)]
    #[path = "headless/stepper_tests.rs"]
    mod stepper_tests;
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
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
        #[cfg(test)]
        #[path = "headless/app_tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod capture {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::headless::capture::*;
        #[allow(unused_imports)]
        use std::io::Write;
        #[allow(unused_imports)]
        use rune_json::json;
        #[allow(unused_imports)]
        use crate::tooling::{Args, Ev, Trace};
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
    }
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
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
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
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
        #[cfg(test)]
        #[path = "headless/settle_tests.rs"]
        mod settle_tests;
        #[cfg(test)]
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
    #[cfg(test)]
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", test)))]
    #[doc(hidden)]
    #[path = "."]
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
        #[cfg(test)]
        #[path = "headless/inspect_tests.rs"]
        mod tests;
        #[cfg(test)]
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
            #[cfg(test)]
            #[path = "headless/inspect/input_tests.rs"]
            mod tests;
        }
    }
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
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
        #[cfg(test)]
        #[path = "headless/plan/tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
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
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod shutter {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::headless::shutter::*;
        #[allow(unused_imports)]
        use crate::app::headless_stepper::shutter::f32_to_f16_bits;
        #[cfg(test)]
        #[path = "headless/shutter/tests.rs"]
        mod tests;
    }
    #[cfg(test)]
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "headless/windows/quit_tests.rs"]
        mod quit_tests;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "headless/windows/target_tests.rs"]
        mod target_tests;
    }
}
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "tooling"]
pub mod html {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::html::*;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::runtime::web_export::{ExportNode, page_with_count};
    #[allow(unused_imports)]
    use crate::runtime::web_export::{BODY_MARK, CSS_MARK};
    #[cfg(test)]
    #[path = "html_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)]
#[path = "tooling"]
pub mod trace {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::trace::*;
    #[allow(unused_imports)]
    use std::io::Write;
    #[allow(unused_imports)]
    use rune_core::fx::FxHashMap;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use super::*;
    #[cfg(test)]
    #[path = "trace_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod frame {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::trace::frame::*;
        #[allow(unused_imports)]
        use std::fmt::Write as _;
        #[allow(unused_imports)]
        use std::io::Write;
        #[allow(unused_imports)]
        use rune_core::fx::{FxHashMap, FxHashSet};
        #[allow(unused_imports)]
        use rune_json::{Value, json};
        #[allow(unused_imports)]
        use crate::runtime::Runtime;
        #[allow(unused_imports)]
        use super::{FrameTiming, Trace, r2, r2_f64};
        #[cfg(test)]
        #[path = "trace/frame_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)]
#[path = "tooling"]
pub mod inspect_socket {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::inspect_socket::*;
    #[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
    #[path = "inspect_socket/background_tests.rs"]
    mod background_tests;
    #[cfg(test)]
    #[path = "inspect_socket/hardening_tests.rs"]
    mod hardening_tests;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "inspect_socket/mobile_tests.rs"]
    mod mobile_tests;
    #[cfg(test)]
    #[path = "inspect_socket/tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "inspect_socket/v2_tests.rs"]
    mod v2_tests;
    #[cfg(test)]
    #[cfg(all(
        not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
        any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test),
    ))]
    #[doc(hidden)]
    #[path = "."]
    pub mod desktop_host {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::inspect_socket::desktop_host::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::AtomicUsize;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_json::json;
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use crate::rewind::capture::{
            CaptureOptions, ObservedSurfaceCounts, PrivacyPolicy, prepare_runecap_core,
        };
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::MAX_PENDING_WAITS;
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::protocol::{
            ActionMethod, CaptureSaveMethod, ClockMethod, ClockMode, ERR_ACTION_REJECTED, ERR_CLOCK,
            ERR_INPUT, ERR_INPUT_DENIED, ERR_OVERLOADED, ERR_SHUTDOWN, ERR_STALE_REVISION, ERR_TIMEOUT,
            ERR_WINDOW, FindMethod, InputMethod, Method, RecordStartMethod, SnapMethod,
            WaitCondition, WaitMethod, WindowAppearanceMethod, WindowResizeMethod, hello_result_with_meta,
        };
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::semantic::{ActionDispatchError, SemanticTracker, dispatch_semantic_action};
        #[allow(unused_imports)]
        use crate::tooling::inspect_socket::transport::{
            CaptureWriteJob, IncomingRequest, InspectServer, ReplyHandle,
        };
        #[allow(unused_imports)]
        use crate::tooling::{Kind, dispatch_inspect_window_batch, tree_json_core};
        #[allow(unused_imports)]
        use crate::window::AnyHost;
        #[allow(unused_imports)]
        use crate::window::tooling_hooks::{DesktopInspectBridge, OffscreenFallbackCache};
        #[allow(unused_imports)]
        use hosts::{
            HostWindowSet, attach_live_inspect_clipboard, check_batch_input_denied,
            dispatch_overlay_inspect_batch, enqueue_inspect_snap, find_host_by_key_mut,
            find_overlay_by_key_mut, find_overlay_by_key_ref, find_overlay_with_file_dialog_mut,
            host_ref_at, is_file_dialog_only_batch, next_offscreen_fallback_at, pending_item_settled,
            request_inspect_host_redraw, request_inspect_redraws, resolve_host_index, resolve_host_mut,
            run_inspect_offscreen_fallback, send_window_not_found, summarize_windows, touched_host_keys,
        };
        #[cfg(test)]
        #[doc(hidden)]
        #[path = "."]
        pub mod hosts {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_devtools::tooling::inspect_socket::desktop_host::hosts::*;
            #[allow(unused_imports)]
            use std::path::PathBuf;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicUsize, Ordering};
            #[allow(unused_imports)]
            use rune_json::{Value, json};
            #[allow(unused_imports)]
            use crate::frame::capture::{CaptureKind, CapturedData};
            #[allow(unused_imports)]
            use crate::tooling::inspect_socket::MAX_PENDING_SNAPS;
            #[allow(unused_imports)]
            use crate::tooling::inspect_socket::protocol::{ERR_CAPTURE, ERR_OVERLOADED, ERR_WINDOW};
            #[allow(unused_imports)]
            use crate::tooling::inspect_socket::query::MAX_RESIZE_DIMENSION;
            #[allow(unused_imports)]
            use crate::tooling::inspect_socket::transport::{
                ReplyHandle, SnapWriteJob, SnapWriter, try_increment_bounded,
            };
            #[allow(unused_imports)]
            use crate::tooling::{
                Ev, InspectDismiss, InspectWindowSet, Kind, SyntheticDragOut, dispatch_inspect_one_event,
                tree_json_core,
            };
            #[allow(unused_imports)]
            use crate::window::AnyHost;
            #[allow(unused_imports)]
            use crate::window::tooling_hooks::{InspectHost, OFFSCREEN_FALLBACK_DELAY, OffscreenFallbackCache};
            #[cfg(test)]
            #[path = "inspect_socket/desktop_host/hosts_tests.rs"]
            mod tests;
        }
    }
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
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "tooling"]
pub mod interaction {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::interaction::*;
    #[allow(unused_imports)]
    use std::cell::Cell;
    #[allow(unused_imports)]
    use std::sync::{Arc, OnceLock};
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::frame::profile::{PHASES, Phase};
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use frame::{Built, Effect, Event, Frame, step};
    #[allow(unused_imports)]
    use rollup::Rollup;
    #[cfg(test)]
    #[path = "interaction/tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "interaction/sampler_tests.rs"]
    mod sampler_tests;
    #[cfg(test)]
    #[path = "interaction/frame_tests.rs"]
    mod frame_tests;
    #[cfg(test)]
    #[doc(hidden)]
    #[path = "."]
    pub mod watchdog {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::interaction::watchdog::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use super::stack::{DEPTH, Frame, Raw};
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[cfg(test)]
        #[path = "interaction/watchdog_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "tooling"]
pub mod perf_warn {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::perf_warn::*;
    #[cfg(debug_assertions)]
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[cfg(debug_assertions)]
    #[allow(unused_imports)]
    use std::sync::{Mutex, OnceLock};
    #[cfg(all(test, debug_assertions))]
    #[path = "perf_warn/align_tests.rs"]
    mod align_tests;
    #[cfg(all(test, debug_assertions))]
    #[path = "perf_warn/commits_tests.rs"]
    mod commits_tests;
    #[cfg(all(test, debug_assertions))]
    #[path = "perf_warn/launch_tests.rs"]
    mod launch_tests;
    #[cfg(all(test, debug_assertions))]
    #[path = "perf_warn/tests.rs"]
    mod tests;
    #[cfg(test)]
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    #[path = "."]
    pub mod idle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::tooling::perf_warn::idle::*;
        #[cfg(all(test, debug_assertions))]
        #[path = "perf_warn/idle_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[cfg(feature = "devtools")]
#[doc(hidden)]
#[path = "tooling"]
pub mod preview {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::preview::*;
    #[allow(unused_imports)]
    use std::collections::BTreeMap;
    #[allow(unused_imports)]
    use std::path::Path;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[path = "preview_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)]
#[path = "tooling"]
pub mod record {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::record::*;
    #[allow(unused_imports)]
    use std::collections::VecDeque;
    #[allow(unused_imports)]
    use std::io::Write;
    #[allow(unused_imports)]
    use std::path::{Path, PathBuf};
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, mpsc};
    #[allow(unused_imports)]
    use crate::render::Offscreen;
    #[cfg(test)]
    #[path = "record/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(any(feature = "tooling", feature = "devtools", test))]
#[doc(hidden)]
#[path = "tooling"]
pub mod virtual_desktop {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::virtual_desktop::*;
    #[allow(unused_imports)]
    use crate::desktop::displays::VirtualDesktop;
    #[allow(unused_imports)]
    use crate::render::Gpu;
    #[allow(unused_imports)]
    use crate::tooling::headless_run::WindowFrame;
    #[allow(unused_imports)]
    use crate::tooling::{Args, Kind, StartError};
    #[allow(unused_imports)]
    use crate::tooling::Trace;
    #[allow(unused_imports)]
    use composite::Slot;
    #[cfg(test)]
    #[path = "virtual_desktop/fit_anchor_tests.rs"]
    mod fit_anchor_tests;
    #[cfg(test)]
    #[path = "virtual_desktop/frame_spring_tests.rs"]
    mod frame_spring_tests;
    #[cfg(test)]
    #[path = "virtual_desktop/tests.rs"]
    mod tests;
}
