// Split `window` facade chunk 1 included by `window_host_surface.rs`.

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
    #[path = "host/active_trim_tests.rs"]
    mod active_trim_tests;
    #[path = "host/frame_move_tests.rs"]
    mod frame_move_tests;
    #[path = "host/park_gpu_tests.rs"]
    mod park_gpu_tests;
    #[path = "host/rest_atlas_reclaim_tests.rs"]
    mod rest_atlas_reclaim_tests;
    #[path = "host/rest_tests.rs"]
    mod rest_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod app {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::app::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, atomic::AtomicBool};
        #[allow(unused_imports)]
        use crate::app::Shared;
        #[allow(unused_imports)]
        use crate::app::WindowRequests;
        #[allow(unused_imports)]
        use crate::el::Tx;
        #[allow(unused_imports)]
        use crate::app::shared_runtime::HostRuntime;
        #[allow(unused_imports)]
        use crate::runtime::Runtime;
        #[allow(unused_imports)]
        use crate::overlay::runtime_hooks::shell_presenters::NativeMenuGuard;
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore};
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::shell_hooks::ShortcutsGuard;
        #[path = "host/app/typed_tests.rs"]
        mod typed_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod create {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::create::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Weak, atomic::Ordering};
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use winit::window::Window;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::render::{Gpu, Renderer, SurfaceSetupError, format_window_setup_error};
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::chrome;
        #[allow(unused_imports)]
        use crate::window::chrome::{frame_chrome, place_chrome};
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        #[allow(unused_imports)]
        use crate::window::chrome::float_on_open;
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use crate::window::chrome::{mac, sync_chrome_core, uses_drag_regions};
        #[allow(unused_imports)]
        use crate::window::handle::native_window_number;
        #[allow(unused_imports)]
        use crate::window::state::{FirstFrame, apply_create_plan, create_visible};
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use crate::window::surface::LaunchDrawables;
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        #[allow(unused_imports)]
        use crate::window::surface::native;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::surface::win;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::surface::configure;
        #[allow(unused_imports)]
        use crate::render::loss_latch::TerminalLoss;
        #[allow(unused_imports)]
        use crate::window::surface::{
            Backoff, BackoffEvent, HiddenPace, LoopFrame, Native, Redraw, SurfaceParams, SurfaceRetries, SurfaceStep,
            SURFACE_TRIES, TimerFrame, Win, alpha_pass, build_renderer, configure_surface, drawable_size, max_surface_dim,
            effective_srgb_blend_for_config, rebuild_renderer_core,
        };
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::{covered_draw::CoveredDraw, cpu_frame, handover};
        #[allow(unused_imports)]
        use crate::window::{WakeEvent, sync_screen_origin_core};
        #[cfg(all(test, any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        #[path = "host/create/a11y_tests.rs"]
        mod a11y_tests;
        #[allow(unsafe_code)]
        #[path = "host/create/reattach_tests.rs"]
        mod reattach_tests;
        #[cfg(any(target_os = "macos", test))]
        #[doc(hidden)]
        #[path = "."]
        pub mod mac_post_frame {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::create::mac_post_frame::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[path = "host/create/mac_post_frame_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod surface {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::create::surface::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(target_os = "windows")]
            #[allow(unused_imports)]
            use super::recovery::{
                ReattachTargetInput, ReattachTargetPlan, plan_reattach_target,
                should_fallback_reattach_to_warp_hwnd,
            };
            #[allow(unused_imports)]
            use super::recovery::{report_software_fallback, report_surface_give_up, report_surface_replace_retry};
            #[path = "host/create/surface_tests.rs"]
            mod diagnostic_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod draw {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::draw::*;
        #[allow(unused_imports)]
        use std::sync::atomic::Ordering;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use super::render::{
            FrameProfile, PreparedWindowFrame, prepare_window_render, render_window_frame,
            submit_and_present_window,
        };
        #[allow(unused_imports)]
        use crate::frame::clock::FrameClock;
        #[allow(unused_imports)]
        use crate::frame::host_step::{
            self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
        };
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, FrameStageScope, StageGuard};
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::chrome::sync_platform_core;
        #[allow(unused_imports)]
        use crate::window::handle::native_window_number;
        #[allow(unused_imports)]
        use crate::window::state::{RestEvent, rest};
        #[cfg(not(target_os = "macos"))]
        #[allow(unused_imports)]
        use crate::window::surface::acquire;
        #[allow(unused_imports)]
        use crate::window::surface::{BackoffEvent, Missed, Presented, Win, reblend_core};
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        #[allow(unused_imports)]
        use crate::window::surface::RedrawEvent;
        #[cfg(target_os = "macos")]
        #[allow(unused_imports)]
        use crate::window::surface::{
            TIMER_FRAME, TimeoutCause, acquire_with_cause, configure,
            frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire, upgrade_metal_copy_src,
        };
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::{covered_draw::CoveredDrawEvent, slot};
        #[allow(unused_imports)]
        use quiet::QuietTick;
        #[allow(unused_imports)]
        use missed::{LostPresent, apply_lost_present_core};
        #[allow(unused_imports)]
        use missed::{MissState, apply_missed_core};
        #[allow(unused_imports)]
        use quiet::{UnchangedPacing, quiet_tick_eligible, settle_unchanged_core};
        #[allow(unused_imports)]
        use quiet_app::{
            allows_quiet_app_platform, latch_post_acquire_live_core, note_post_acquire_ready,
            quiet_frame_unchanged_with,
        };
        #[allow(unused_imports)]
        use settle::{evaluate_window_keep_active, window_frame_rests};
        #[path = "host/draw_tests.rs"]
        mod tests;
        #[path = "host/draw/material_gate_tests.rs"]
        mod material_gate_tests;
        #[path = "host/draw/trackpad_pacing_tests.rs"]
        mod trackpad_pacing_tests;
        #[path = "host/draw/quiet_compositor_tests.rs"]
        mod quiet_compositor_tests;
        #[path = "host/draw/display_hz_tests.rs"]
        mod display_hz_tests;
        #[path = "host/draw/skip_tests.rs"]
        mod skip_tests;
        #[path = "host/draw/live_resize_tick_tests.rs"]
        mod live_resize_tick_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod quiet {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::draw::quiet::*;
            #[allow(unused_imports)]
            use super::*;
            #[path = "host/draw/quiet_inline_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod settle {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::draw::settle::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(all(test, not(target_arch = "wasm32")))]
            #[path = "host/draw/settle_drawable_tests.rs"]
            mod settle_drawable_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod settle_pace {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::draw::settle_pace::*;
            #[allow(unused_imports)]
            use super::*;
            #[cfg(any(
                test,
                target_os = "windows",
                all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ),
                ))]
            #[allow(unused_imports)]
            use std::time::Duration;
            #[cfg(any(
                test,
                target_os = "windows",
                all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ),
                ))]
            #[allow(unused_imports)]
            use crate::window::surface::poll_pace::{self, REFRESH_TTL, VSyncGrid};
            #[cfg(any(
                target_os = "windows",
                all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ),
                ))]
            #[allow(unused_imports)]
            use machine::{PresentTiming, SettlePaceAction};
            #[path = "host/draw/settle_pace_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod events {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::events::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod a11y {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::events::a11y::*;
            #[allow(unused_imports)]
            use super::*;
            #[path = "host/events/a11y_inline_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod window {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::events::window::*;
            #[allow(unused_imports)]
            use super::super::*;
            #[allow(unused_imports)]
            use super::*;
            #[path = "host/events/window/geometry_tests.rs"]
            mod geometry_tests;
            #[path = "host/events/window/ime_tests.rs"]
            mod ime_tests;
            #[path = "host/events/window/pointer_tests.rs"]
            mod pointer_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod gpu_loss {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::gpu_loss::*;
        #[allow(unused_imports)]
        use std::sync::{Arc, Weak};
        #[allow(unused_imports)]
        use winit::keyboard::ModifiersState;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use super::create::set_window_alpha;
        #[allow(unused_imports)]
        use crate::render::SurfaceSetupError;
        #[allow(unused_imports)]
        use crate::render::loss_latch::{GpuFailureKind, GpuLossPolicy};
        #[allow(unused_imports)]
        use crate::window::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::file_drop::FileDrop;
        #[allow(unused_imports)]
        use crate::window::surface::{
            BackoffEvent, SurfaceParams, alpha_pass, configure_surface, drawable_size, effective_srgb_blend_for_config, max_surface_dim,
        };
        #[allow(unsafe_code)]
        #[path = "host/gpu_loss_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod lifecycle {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::lifecycle::*;
        #[allow(unused_imports)]
        pub(super) use super::{Host, WindowApp};
        #[allow(unused_imports)]
        pub(super) use crate::window::state::{
            Cover, Found, FrameHoldEffect, FrameHoldEvent, HoldFacts, Life, MinimizeEvent,
            RestEffect, RestEvent, Reveal, RevealEffect, found_for_window, hold, rest,
        };
        #[doc(hidden)]
        #[path = "."]
        pub mod close {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::close::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::window::DriverBridge;
            #[path = "host/lifecycle/close_tests.rs"]
            mod tests;
            #[cfg(all(test, feature = "png"))]
            #[path = "host/lifecycle/close_budget_tests.rs"]
            mod budget_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod offscreen {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::offscreen::*;
            #[allow(unused_imports)]
            use super::*;
            #[path = "host/lifecycle/offscreen_tests.rs"]
            mod offscreen_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod show {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::show::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::window::DriverBridge;
            #[path = "host/lifecycle/show_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod transparency {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::lifecycle::transparency::*;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::WindowBackdrop;
            #[allow(unused_imports)]
            use crate::window::host::create::set_window_alpha;
            #[allow(unused_imports)]
            use crate::window::surface::{
                alpha_pass, configure_checked, effective_srgb_blend_for_config,
                surface_config_with_present_mode,
            };
            #[path = "host/lifecycle/transparency_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod minimized_gpu {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::minimized_gpu::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::gpu::fallback::GpuMode;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        use crate::render::Gpu;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "host/minimized_gpu_inline_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod opacity {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::opacity::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::Ordering;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use super::stepping::FrameMove;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::opacity::{OpacityRequest, should_land_opacity_on_occlude};
        #[path = "host/opacity_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod present {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::present::*;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::window::driver_bridge::DriverBridge;
        #[allow(unused_imports)]
        use crate::PresentedOutcome;
        #[allow(unused_imports)]
        use crate::compose::precheck_pose_arm_stream;
        #[allow(unused_imports)]
        use crate::present::{FrameId, PosePlan, PoseRejectReason};
        #[allow(unused_imports)]
        use crate::render::pose::StagedPoseOp;
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[path = "host/present/lease_tests.rs"]
        mod lease_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod render {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::render::*;
        #[cfg(any(target_os = "macos", feature = "frame-profile"))]
        #[allow(unused_imports)]
        use super::stepping::FrameMove;
        #[allow(unused_imports)]
        use super::{CompositorFrame, Host};
        #[allow(unused_imports)]
        use crate::frame::host_step::{
            RenderPrep, StepInfo, create_frame_encoder, draw_ui, prepare_gpu_resources_with,
        };
        #[allow(unused_imports)]
        use crate::frame::stage::{FrameStage, StageGuard};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use crate::window::surface::damage;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        use crate::window::win32::handover;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use self::quiet_blit::{
            EmptyDamageBlitGate, can_prepare_unchanged_present_blit, has_no_effects,
            try_draw_empty_damage_blit_core, try_draw_unchanged_present_blit_core,
            ui_baseline_ready_for_unchanged_draw,
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[allow(unused_imports)]
        use self::quiet_blit::retained_ready_for_unchanged_blit;
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "host/render/quiet_blit_tests.rs"]
        mod quiet_blit_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod submit {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::window::host::render::submit::*;
            #[allow(unused_imports)]
            use super::*;
            #[path = "host/render/submit_tests.rs"]
            mod submit_tests;
        }
    }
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
        #[path = "host/shared_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shell_requests {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::shell_requests::*;
        #[allow(unused_imports)]
        use winit::event_loop::ActiveEventLoop;
        #[allow(unused_imports)]
        use super::Host;
        #[allow(unused_imports)]
        use crate::window::driver_bridge::DriverBridge;
        #[allow(unused_imports)]
        use crate::window::state::{Rest, RestEvent};
        #[allow(unused_imports)]
        use crate::window::surface::Redraw;
        #[path = "host/shell_requests_tests.rs"]
        mod tests;
    }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod window_script {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::window::host::window_script::*;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use crate::tooling::Ev;
        #[allow(unused_imports)]
        use crate::tooling::window_hooks::WindowScriptCore as WindowScript;
        #[allow(unused_imports)]
        use super::tooling_hooks::{WINDOW_SCRIPT_NO_FRAME as NO_FRAME, WindowScriptTurn as Turn};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, Ordering};
        #[allow(unused_imports)]
        use winit::event::WindowEvent;
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore};
        #[allow(unused_imports)]
        use crate::time::Instant;
        #[allow(unused_imports)]
        use super::tooling_hooks::{WindowScriptSession, WindowScriptTarget};
        #[path = "host/window_script_tests.rs"]
        mod tests;
    }
}
