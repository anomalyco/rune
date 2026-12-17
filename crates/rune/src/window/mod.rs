//! One event loop, independent window lifetime hosts. App/AppHandle and multi-window
//! factories share the same input, rendering, activation and close/reopen paths.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::time::Instant;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use std::sync::Weak;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
#[cfg(test)]
use std::time::Duration;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::{cell::RefCell, rc::Rc};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::application::ApplicationHandler;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::event::{MouseButton, TouchPhase};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::event::{StartCause, WindowEvent};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use raw_window_handle::HasWindowHandle;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::window::Window;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::window::WindowId;

use crate::app::WindowRequest;
#[cfg(test)]
use crate::el::Tx;
#[cfg(all(test, target_os = "linux", feature = "test-gpu-noop"))]
use crate::frame::surface_stats::SurfaceMeter;
use crate::frame::surface_stats::SurfaceStats;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::render::Gpu;
#[cfg(test)]
use crate::runtime::Runtime;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use crate::runtime::{AppDriver, RuntimeCore};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::app::Args;
#[cfg(test)]
use crate::app::Chrome;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::windows::WindowSpec;
use crate::windows::{AnyWindowSpec, Display};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) mod app_drag;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod app_events;
mod backdrop;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) mod chrome;
pub(crate) mod color_scheme;
pub(crate) mod cpu_first;
#[cfg(all(
    any(debug_assertions, test),
    not(target_arch = "wasm32"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(crate) mod dev_state;
pub(crate) mod display_queue;
pub(crate) mod displays;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod driver_bridge;
mod event_loop;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use event_loop::{ExitAction, exit_action};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use host::draw::emit_fast_paths_if_observed;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod file_drop;
pub(crate) mod geometry;
pub(crate) mod handle;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod handler;
mod helpers;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod host;
mod keyboard_dispatch;
mod keys;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "macos", all(test, not(target_arch = "wasm32"))))]
mod macos;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod panic_trap;
pub(crate) mod placement;
mod pointer_dispatch;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod pointer_lock;
mod resize_sync;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) mod retire;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod session_lock;
pub mod spec;
mod startup;
mod state;
mod surface;
mod system_chrome;
pub(crate) mod titlebar;
mod wake;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) mod warm_frame;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) mod wayland_wake;
#[cfg(target_os = "windows")]
mod win32;
pub(crate) mod wm_state;
/// `crate::warm_gpu_cache` on Windows (`win32::handover`).
#[cfg(target_os = "windows")]
pub(crate) fn warm_gpu_cache() -> Result<(), String> {
    win32::handover::warm_gpu_cache()
}

pub use backdrop::WindowBackdrop;
pub use color_scheme::ColorScheme;
#[cfg(target_os = "macos")]
pub(crate) use color_scheme::{MacSystemDarkCache, resolve_macos_system_dark};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use color_scheme::{
    ThemePlatform, resolve_theme_changed_dark, resolve_window_dark, sync_window_theme,
    window_theme_for_platform,
};
pub(crate) use color_scheme::{app_color_scheme, set_app_color_scheme_state};
pub use cpu_first::CpuFirst;
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(unused_imports))]
pub(crate) use cpu_first::WebStart;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use driver_bridge::DriverBridge;
#[cfg(test)]
pub(crate) use event_loop::finish_run;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub use event_loop::run;
pub(crate) use event_loop::run_windows;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use file_drop::{DROP_SAMPLE, FileDrop, FileStep};
pub use handle::{Attention, WindowHandle};
pub use keyboard_dispatch::KeyboardDispatch;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use keyboard_dispatch::should_redraw_after_polled_keys;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use keyboard_dispatch::step_immediate_input_core;
#[cfg(any(test, target_arch = "wasm32", unix))]
pub(crate) use keys::consumed_from;
#[cfg(test)]
pub(crate) use keys::map_key;
#[cfg(any(
    test,
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
pub(crate) use keys::pick_typed_text;
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(crate) use keys::typed_text;
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) use keys::web_key_base_str;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) use keys::{
    consumed_mods_for_key, key_base_from, key_without_modifiers_ref, map_key_event_with_mods,
    map_mods, platform_text,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
pub(crate) use keys::map_key_event;
#[cfg(all(test, not(any(target_os = "ios", target_os = "android"))))]
#[allow(unused_imports)]
pub(crate) use keys::key_base;
pub use pointer_dispatch::PointerDispatch;
pub use resize_sync::ResizeSync;
#[cfg(target_os = "windows")]
pub(crate) use resize_sync::{
    ResizeSyncFlags as Win32ResizeSyncFlags, ResizeSyncSignal as Win32ResizeSyncSignal,
    syscommand_is_size as win32_syscommand_is_size,
};
pub(crate) use state::frame;
pub use state::frame::FrameLanded;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use state::heap_trim::test_support as heap_trim_test;
pub(crate) use state::hold as frame_hold;
pub(crate) use state::opacity;
pub(crate) use state::rest;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use state::{FrameHoldEffect, FrameHoldEvent, FrameHoldState, HoldFacts};
pub(crate) use state::{Rest, RestEffect, RestEvent};
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
pub(crate) use state::{Life, Sight};
pub(crate) use state::{Minimize, MinimizeEvent};
#[cfg(all(test, target_os = "macos"))]
pub(crate) use surface::COPY_SRC_IDLE_FRAMES;
pub use surface::{WideColorBlend, WideColorDepth};
pub use system_chrome::{Orientations, ScreenEdges, StatusBarStyle, SystemChrome};
#[cfg(all(test, target_os = "linux", feature = "test-gpu-noop"))]
use surface::acquire;
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test))]
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use surface::{PendingSurfaceResize, should_defer_surface_configure};
#[cfg(target_arch = "wasm32")]
pub(crate) use surface::configure_then;
#[cfg_attr(
    not(any(
        test,
        target_os = "windows",
        target_os = "linux",
        target_arch = "wasm32"
    )),
    allow(unused_imports)
)]
pub(crate) use surface::cpu_takes_atlases_back;
pub(crate) use surface::damage;
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
pub(crate) use surface::frame_cap;
#[cfg(target_os = "macos")]
pub(crate) use surface::native::Prime;
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
pub(crate) use surface::FRAME_LATENCY;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use surface::{
    effective_frame_latency, present_mode, resolve_present_mode, surface_config_from_caps,
};
#[cfg(target_os = "android")]
pub(crate) use surface::{surface_config, surface_config_with_present_mode};
#[cfg(all(test, target_os = "macos"))]
pub(crate) use surface::surface_config_with;
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
pub(crate) use surface::{apply_wide_color_depth, surface_config_with_latency};
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
pub(crate) use surface::acquire_checked_capped;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use surface::window_frame_latency;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use surface::{
    Backoff, BackoffEffect, BackoffEvent, ConfigureError, HiddenPace, acquire_checked,
    blend_target, configure, effective_srgb_blend_for_config, frame_latency, is_wide_color_config,
    poll_timer_deadline_core, reblend_core, surface_generation, timer_deadline_core,
    timer_wants_frame_core,
};
#[cfg(test)]
pub(crate) use surface::{
    ConfigureErrorKind, HIDDEN_REFRESH, OCCLUDED_MAX, OCCLUDED_RETRY, TIMEOUT_RETRY,
    TIMER_FRAME_STALL, TimerFrame, classify_scope_error, timer_deadline, timer_wants_frame,
    wall_wake_deadline,
};
#[cfg(target_os = "macos")]
pub(crate) use surface::{HiddenDrawable, HiddenDrawableEffect, HiddenDrawableEvent};
#[cfg(target_os = "macos")]
pub(crate) use surface::{
    MetalAlpha, frame_needs_under_alpha, sync_metal_alpha_before_acquire, upgrade_metal_alpha,
};
#[cfg(target_vendor = "apple")]
pub(crate) use surface::{
    MetalCopySrc, frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire,
    upgrade_metal_copy_src,
};
pub(crate) use surface::{Missed, Presented, TIMER_FRAME, rebuild_renderer_core};
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
pub(crate) use surface::PresentedSurface;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use surface::{
    SurfaceParams, alpha_pass, build_renderer, configure_surface, drawable_size, max_surface_dim,
};
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    any(target_os = "macos", target_os = "ios", target_os = "android"),
    allow(unused_imports)
)]
pub(crate) use surface::{pacing_for_present_mode, poll_pace};
#[cfg(target_os = "macos")]
pub(crate) use surface::{wide_color_space_of, window_frame_latency_if_known};
#[cfg(target_os = "windows")]
pub(crate) use win32::resize_sync::valid_rects as win32_valid_rects;
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
pub(crate) use surface::Win32ClockKind;
#[cfg(target_os = "windows")]
pub(crate) use win32::compositor_pace::CompositorPace;
#[cfg(target_os = "windows")]
pub(crate) use win32::slot;

#[cfg(test)]
use chrome::uses_drag_regions;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use host::Host;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use host::app::{TypedWindowApp, WindowApp, memory_warning_app};
#[cfg(test)]
use host::setup_waker;
#[cfg(test)]
use state::{WakeFacts, WakeWork};
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use surface::LaunchDrawables;
#[cfg(test)]
use surface::{SurfaceRetries, composing};

/// Records a presented frame and wakes Windows' deferred ICU word segmenter on the first one.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn frame_presented() {
    if crate::marks::presented() {
        #[cfg(target_os = "windows")]
        crate::platform::win32::segmenter::first_frame_presented();
    }
}

// The loop's pieces live in their own modules; these names stay where every host and the
// loop itself already reach them.
#[cfg(test)]
pub(crate) use helpers::covered_step;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::window) use helpers::gesture_step;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) use helpers::pointer_button;
#[cfg(any(target_arch = "wasm32", all(test, target_os = "windows")))]
pub(crate) use helpers::touch_core_at;
#[cfg(test)]
pub(crate) use helpers::winit_force_to_pressure;
#[cfg(target_os = "macos")]
pub(crate) use helpers::screen_origin;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use helpers::{
    backing_scale, is_wayland, sync_screen_origin_core, touch_core,
};
pub(in crate::window) use startup::Factory;
#[cfg(test)]
pub(in crate::window) use startup::collect_startup_errors;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use startup::{Start, start, start_shared};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(in crate::window) use startup::{Windows, start_all};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use wake::AnyHost;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use helpers::screen_origin_for;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use wake::ParkedGpuInfo;
pub(crate) use wake::{WakeEvent, WakeGate};

#[path = "types/desktop_pointer_types.rs"]
pub(crate) mod desktop_pointer_types;
#[path = "types/taskbar_types.rs"]
pub(crate) mod taskbar_types;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "host/shell_hooks.rs"]
pub(crate) mod shell_hooks;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use host::tooling_hooks;
#[cfg(all(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test
    ),
))]
#[path = "host/tooling_hooks.rs"]
pub(crate) mod tooling_hooks;

#[cfg(test)]
mod dispatch_env_tests;
#[cfg(test)]
mod gpu_surface_tests;
#[cfg(test)]
mod tests;
