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
#[cfg(any(test, feature = "test-hooks"))]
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
#[cfg(any(test, feature = "test-hooks"))]
use crate::el::Tx;
#[cfg(all(any(test, feature = "test-hooks"), target_os = "linux", feature = "test-gpu-noop"))]
use crate::frame::surface_stats::SurfaceMeter;
use crate::frame::surface_stats::SurfaceStats;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::render::Gpu;
#[cfg(any(test, feature = "test-hooks"))]
use crate::runtime::Runtime;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use crate::runtime::{AppDriver, RuntimeCore};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::app::Args;
#[cfg(any(test, feature = "test-hooks"))]
use crate::app::Chrome;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::windows::WindowSpec;
use crate::windows::{AnyWindowSpec, Display};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod app_drag;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod app_events;
#[doc(hidden)] pub mod backdrop;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod chrome;
#[doc(hidden)] pub mod color_scheme;
#[doc(hidden)] pub mod cpu_first;
#[cfg(all(
    any(debug_assertions, test, feature = "test-hooks"),
    not(target_arch = "wasm32"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub mod dev_state;
#[doc(hidden)] pub mod display_queue;
#[doc(hidden)] pub mod displays;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod driver_bridge;
#[doc(hidden)] pub mod event_loop;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use event_loop::{ExitAction, exit_action};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use host::draw::emit_fast_paths_if_observed;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod file_drop;
#[doc(hidden)] pub mod geometry;
#[doc(hidden)] pub mod handle;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod handler;
#[doc(hidden)] pub mod helpers;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod host;
#[doc(hidden)] pub mod keyboard_dispatch;
#[doc(hidden)] pub mod keys;
#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod linux;
#[cfg(any(target_os = "macos", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub mod macos;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod panic_trap;
#[doc(hidden)] pub mod placement;
#[doc(hidden)] pub mod pointer_dispatch;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod pointer_lock;
#[doc(hidden)] pub mod resize_sync;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod retire;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod session_lock;
pub mod spec;
#[doc(hidden)] pub mod startup;
#[doc(hidden)] pub mod state;
#[doc(hidden)] pub mod surface;
#[doc(hidden)] pub mod system_chrome;
#[doc(hidden)] pub mod titlebar;
#[doc(hidden)] pub mod wake;
#[cfg(any(target_os = "linux", target_os = "windows"))]
#[doc(hidden)] pub mod warm_frame;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod wayland_wake;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win32;
#[doc(hidden)] pub mod wm_state;
/// `crate::warm_gpu_cache` on Windows (`win32::handover`).
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn warm_gpu_cache() -> Result<(), String> {
    win32::handover::warm_gpu_cache()
}

pub use backdrop::WindowBackdrop;
pub use color_scheme::ColorScheme;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use color_scheme::{MacSystemDarkCache, resolve_macos_system_dark};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use color_scheme::{
    ThemePlatform, resolve_theme_changed_dark, resolve_window_dark, sync_window_theme,
    window_theme_for_platform,
};
#[doc(hidden)] pub use color_scheme::{app_color_scheme, set_app_color_scheme_state};
pub use cpu_first::CpuFirst;
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(unused_imports))]
#[doc(hidden)] pub use cpu_first::WebStart;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use driver_bridge::DriverBridge;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use event_loop::finish_run;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub use event_loop::run;
#[doc(hidden)] pub use event_loop::run_windows;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use file_drop::{DROP_SAMPLE, FileDrop, FileStep};
pub use handle::{Attention, WindowHandle};
pub use keyboard_dispatch::KeyboardDispatch;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use keyboard_dispatch::should_redraw_after_polled_keys;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use keyboard_dispatch::step_immediate_input_core;
#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32", unix))]
#[doc(hidden)] pub use keys::consumed_from;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use keys::map_key;
#[cfg(any(
    test, feature = "test-hooks",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[doc(hidden)] pub use keys::pick_typed_text;
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub use keys::typed_text;
#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
#[doc(hidden)] pub use keys::web_key_base_str;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use keys::{
    consumed_mods_for_key, key_base_from, key_without_modifiers_ref, map_key_event_with_mods,
    map_mods, platform_text,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use keys::map_key_event;
#[cfg(all(any(test, feature = "test-hooks"), not(any(target_os = "ios", target_os = "android"))))]
#[allow(unused_imports)]
#[doc(hidden)] pub use keys::key_base;
pub use pointer_dispatch::PointerDispatch;
pub use resize_sync::ResizeSync;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use resize_sync::{
    ResizeSyncFlags as Win32ResizeSyncFlags, ResizeSyncSignal as Win32ResizeSyncSignal,
    syscommand_is_size as win32_syscommand_is_size,
};
#[doc(hidden)] pub use state::frame;
pub use state::frame::FrameLanded;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use state::heap_trim::test_support as heap_trim_test;
#[doc(hidden)] pub use state::hold as frame_hold;
#[doc(hidden)] pub use state::opacity;
#[doc(hidden)] pub use state::rest;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use state::{FrameHoldEffect, FrameHoldEvent, FrameHoldState, HoldFacts};
#[doc(hidden)] pub use state::{Rest, RestEffect, RestEvent};
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use state::{Life, Sight};
#[doc(hidden)] pub use state::{Minimize, MinimizeEvent};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
#[doc(hidden)] pub use surface::COPY_SRC_IDLE_FRAMES;
pub use surface::{WideColorBlend, WideColorDepth};
pub use system_chrome::{Orientations, ScreenEdges, StatusBarStyle, SystemChrome};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "linux", feature = "test-gpu-noop"))]
use surface::acquire;
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test, feature = "test-hooks"))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(unused_imports))]
#[doc(hidden)] pub use surface::{PendingSurfaceResize, should_defer_surface_configure};
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use surface::configure_then;
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        target_os = "windows",
        target_os = "linux",
        target_arch = "wasm32"
    )),
    allow(unused_imports)
)]
#[doc(hidden)] pub use surface::cpu_takes_atlases_back;
#[doc(hidden)] pub use surface::damage;
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[doc(hidden)] pub use surface::frame_cap;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use surface::native::Prime;
#[cfg(any(target_os = "android", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub use surface::FRAME_LATENCY;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use surface::{
    effective_frame_latency, present_mode, resolve_present_mode, surface_config_from_caps,
};
#[cfg(target_os = "android")]
#[doc(hidden)] pub use surface::{surface_config, surface_config_with_present_mode};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
#[doc(hidden)] pub use surface::surface_config_with;
#[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")))]
#[doc(hidden)] pub use surface::{apply_wide_color_depth, surface_config_with_latency};
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[doc(hidden)] pub use surface::acquire_checked_capped;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use surface::window_frame_latency;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use surface::{
    Backoff, BackoffEffect, BackoffEvent, ConfigureError, HiddenPace, acquire_checked,
    blend_target, configure, effective_srgb_blend_for_config, frame_latency, is_wide_color_config,
    poll_timer_deadline_core, reblend_core, surface_generation, timer_deadline_core,
    timer_wants_frame_core,
};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use surface::{
    ConfigureErrorKind, HIDDEN_REFRESH, OCCLUDED_MAX, OCCLUDED_RETRY, TIMEOUT_RETRY,
    TIMER_FRAME_STALL, TimerFrame, classify_scope_error, timer_deadline, timer_wants_frame,
    wall_wake_deadline,
};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use surface::{HiddenDrawable, HiddenDrawableEffect, HiddenDrawableEvent};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use surface::{
    MetalAlpha, frame_needs_under_alpha, sync_metal_alpha_before_acquire, upgrade_metal_alpha,
};
#[cfg(target_vendor = "apple")]
#[doc(hidden)] pub use surface::{
    MetalCopySrc, frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire,
    upgrade_metal_copy_src,
};
#[doc(hidden)] pub use surface::{Missed, Presented, TIMER_FRAME, rebuild_renderer_core};
#[cfg(any(target_os = "android", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub use surface::PresentedSurface;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use surface::{
    SurfaceParams, alpha_pass, build_renderer, configure_surface, drawable_size, max_surface_dim,
};
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    any(target_os = "macos", target_os = "ios", target_os = "android"),
    allow(unused_imports)
)]
#[doc(hidden)] pub use surface::{pacing_for_present_mode, poll_pace};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use surface::{wide_color_space_of, window_frame_latency_if_known};
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use win32::resize_sync::valid_rects as win32_valid_rects;
#[cfg(any(target_os = "windows", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub use surface::Win32ClockKind;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use win32::compositor_pace::CompositorPace;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use win32::slot;

#[cfg(any(test, feature = "test-hooks"))]
use chrome::uses_drag_regions;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use host::Host;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use host::app::{TypedWindowApp, WindowApp, memory_warning_app};
#[cfg(any(test, feature = "test-hooks"))]
use host::setup_waker;
#[cfg(any(test, feature = "test-hooks"))]
use state::{WakeFacts, WakeWork};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use surface::LaunchDrawables;
#[cfg(any(test, feature = "test-hooks"))]
use surface::{SurfaceRetries, composing};

/// Records a presented frame and wakes Windows' deferred ICU word segmenter on the first one.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn frame_presented() {
    if crate::marks::presented() {
        #[cfg(target_os = "windows")]
        crate::platform::win32::segmenter::first_frame_presented();
    }
}

/// Like [`frame_presented`], recording [`crate::marks::text_missed`] first when an unresolved
/// async system font fallback job is still pending so animation-only frames that bypass
/// `TextSystem::end_runtime_frame` cannot stamp `text.complete` early.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn frame_presented_for(text_unresolved: bool) {
    if text_unresolved { crate::marks::text_missed(); }
    frame_presented();
}

// The loop's pieces live in their own modules; these names stay where every host and the
// loop itself already reach them.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use helpers::covered_step;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use helpers::gesture_step;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use helpers::pointer_button;
#[cfg(any(target_arch = "wasm32", all(any(test, feature = "test-hooks"), target_os = "windows")))]
#[doc(hidden)] pub use helpers::touch_core_at;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use helpers::winit_force_to_pressure;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use helpers::screen_origin;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use helpers::{
    backing_scale, is_wayland, sync_screen_origin_core, touch_core,
};
#[doc(hidden)] pub use startup::Factory;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use startup::collect_startup_errors;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use startup::{Start, start, start_shared};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use startup::{Windows, start_all};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use wake::AnyHost;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use helpers::screen_origin_for;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use wake::ParkedGpuInfo;
#[doc(hidden)] pub use wake::{WakeEvent, WakeGate};

#[path = "types/desktop_pointer_types.rs"]
#[doc(hidden)] pub mod desktop_pointer_types;
#[path = "types/taskbar_types.rs"]
#[doc(hidden)] pub mod taskbar_types;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[path = "host/shell_hooks.rs"]
#[doc(hidden)] pub mod shell_hooks;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use host::tooling_hooks;
#[cfg(all(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "devtools"),
        test, feature = "test-hooks"
    ),
))]
#[path = "host/tooling_hooks.rs"]
#[doc(hidden)] pub mod tooling_hooks;
