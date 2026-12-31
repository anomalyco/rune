//! Desktop and shared host layer for Rune: [`App`], [`AppSpec`], window/overlay hosts, OS
//! platform backends (macOS, Windows, Linux/Wayland/X11), desktop accessibility adapters
//! (`a11y_host`), GPU device/renderer facade, frame pacing, input host translation, quit/relaunch
//! lifecycle, and lazy hook boundaries for mobile/web targets and desktop-shell modules.
//!
//! Extracted from `crates/rune` (`W0-6c PR 5`) so the host crate compiles in parallel with
//! `rune-runtime-a11y` strictly on top of `rune-runtime` core (zero `rune-runtime-a11y` or
//! `serde`/`serde_json` dependency).

#![deny(unsafe_code)]
#![allow(private_interfaces, private_bounds)]

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
))]
extern crate rune_window as winit;
#[doc(hidden)]
extern crate rune_render_core as rune_render;

#[doc(hidden)]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime::*;

#[doc(hidden)]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub mod a11y {
    pub use rune_runtime::a11y::*;
    pub use rune_runtime::runtime::semantic::host_bridge::env_a11y_disabled;
    #[cfg(feature = "a11y-tree")]
    pub use rune_runtime::runtime::semantic::host_bridge::{Deactivation, Inbox, Shared};
    #[cfg(all(
        feature = "a11y-tree",
        any(
            feature = "test-hooks",
            all(
                feature = "accessibility",
                any(
                    target_os = "windows",
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "android",
                ),
            ),
        ),
    ))]
    pub use rune_runtime::runtime::semantic::host_bridge::{Actions, Activation};

    #[doc(hidden)]
    #[allow(unused_imports)]
    pub mod tree {
        pub use rune_runtime::a11y::tree::*;
        pub use rune_runtime::runtime::semantic::host_bridge::TreeCommitTarget;
    }
}

#[doc(hidden)]
pub mod a11y_host;
pub mod app;
pub mod app_drag;
pub mod clock;
pub mod compose;
pub mod frame;
#[doc(hidden)]
pub mod haptics;
pub mod input;
pub mod overlay;
pub mod platform;
pub mod present;
pub mod quit;
pub mod render;
pub mod text;
#[doc(hidden)]
pub mod watchdog;
#[cfg(not(target_arch = "wasm32"))]
mod watchdog_stack;
#[doc(hidden)]
pub mod web_image;
pub mod window;

#[doc(hidden)]
#[allow(unused_imports)]
pub use input::cursor;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use quit::relaunch;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_core::cold;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_image::pixels;
#[cfg(feature = "media")]
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_media_av::{audio, video};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use runtime::{
    SceneSetup, with_scene_clock, with_scene_setup, with_scene_setup_windows,
};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use window::spec::downcast_scene_windows;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use window::titlebar;

#[doc(hidden)]
#[allow(unused_imports)]
pub mod gpu {
    pub use rune_gpu::*;

    /// Lazily installs the `rune-wgsl` runtime WGSL compiler hook table into `rune-gpu` across all
    /// native backends when `wgsl-compiler` is enabled.
    #[inline]
    pub fn register_wgsl_compiler() {
        rune_render_core::register_wgsl_compiler();
    }

    /// Lazily installs the `rune-wgsl` runtime WGSL compiler hook table for Metal and other native
    /// backends when `wgsl-compiler` is enabled.
    #[inline]
    pub fn register_metal_wgsl_compiler() {
        rune_render_core::register_wgsl_compiler();
    }
}

#[doc(hidden)]
#[allow(unused_imports)]
pub mod live {
    pub use rune_core::live::*;
}

#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_image as image;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_core::color::{
    Color, hex, oklch, oklch_mapped, oklch_wide, oklcha, oklcha_mapped, oklcha_wide,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_core::{
    BackGestureEvent, BackSwipeEdge, BlendMode, ColorMatrix, DateFieldFormat, DateOrder, DateSep,
    DecimalSymbols, Diagnostic, DiagnosticCode, DiagnosticGuard, DiagnosticSeverity,
    DiagnosticSubsystem, HourCycle, InputConversionMode, InputSource, MAX_DIAGNOSTIC_MESSAGE_BYTES, NetworkKind, NetworkStatus,
    Selector, SelectorInvalidator, Weekday, back_gesture, blend_mode, clear_diagnostic_hook, color,
    color_matrix, diagnostic, dirs, env, gradient, growth, hour_cycle, input_source, latest, locale, machine,
    marks, network, on_diagnostic, prefs, selector, sync, tap_diagnostics, task, theme, time, tok,
    tracked,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_el::file_dialog::{FileDialogKind, FileDialogOptions};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_el::labels::{Label, set_labels};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_el::shortcuts::{
    DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, GlobalShortcutEvent, PhysicalKeyCode, Shortcut,
    ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_el::states::{StateAccess, StateRef};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_el::{labels, states};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_image::{
    AnimationControl, BlockFormat, Blocks, ColorGamut, ColorInfo, FrameRgba, GpuBudget, GpuStats,
    Image, ImageCache, ImageError, ImageFilter, ImageId, ImageLimits,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_motion::{
    Anim, AnimExt, AnimLoop, AnimPlayback, AnimRate, Beat, Blend, Clock, CubicBezier, Curve, Decay,
    Easing, Edge, Effect, Keyframe, Keyframes, LayoutAnim, LoopKind, LoopSpec, ManualClock,
    MotionEvent, NodeId, Phase as PresencePhase, PlaybackClock, PlaybackSample, Presented, PropId,
    Reveal, Sequence, ShadowBeat, ShadowSequence, Spring, SpringPair, Stagger, StaggerFrom,
    StepPosition, TrackId, Transition, Travel, Vec2, Velocity, VelocityTracker, rubber_band,
    rubber_band_clamp, rubber_band_with,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use edit::{
    Ime, Key, KeyEvent, KeyModifierState, KeySide, MediaKey, Modifier, Mods, TextSubstitutions,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use el::{
    Align, Cursor, CursorImage, Cycle, DotCycle, DotCycleDot, DropFeedback, El, FocusReveal, ImePurpose,
    InputMode, KeyScroll, OptionAsAlt, OverlayTarget, Phase, PointerEvent, PointerKind, PointerMetrics,
    PressActivation, ScrollPhysics, ShaderSpec, SharedScrollPhysics, Tx, TxHandler,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use app::{
    App, AppHandle, AppSpec, CaptureEncode, CapturedFrame, CapturedGpuFrame, Chrome, CloseResponse,
    CrashFrame, CrashKind, CrashReport, FnFrameSink, FocusExit, FrameSink, GpuFallback,
    GpuFallbackStage, GpuFrameRequest, GpuFrameSink, IslandHandle, IslandMemory,
    IslandMemorySharing, MAX_CRASH_REPORTS, MAX_SAVED_STATE_BYTES, PendingCrashReport,
    QuitKeyEvent, QuitKeyResponse, QuitResponse, RELAUNCH_DROPS, RemoteNotificationCompletion, RemoteNotificationFetchResult,
    RuntimeMemory, SavedState, SavedStateRuntime, ServiceInput, SharedIslandMemory,
    StallReport, SurfaceConfigSummary, WebIsland, acknowledge_crash_report,
    acknowledge_crash_report_in, capture_color_info, extra_args, frame_sink_fn, is_headless,
    peek_crash_reports, peek_crash_reports_in,
    run, run_windows, run_windows_with, run_windows_with_args, run_windows_with_cpu_first,
    run_with, set_app_id, take_crash_reports, take_crash_reports_in, try_run_windows_with,
    try_run_windows_with_args,
    try_run_windows_with_args_report, try_run_windows_with_cpu_first, try_run_windows_with_report,
    without_relaunch_drops,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use frame::after_presented::PresentedOutcome;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use frame::capture::{CaptureError, FramePixels, LinearFramePixels};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use frame::encoded::{FrameCacheCounts, FrameEncoded, FrameOutcome, FrameSkip, NativeSurfaceId, SampledSurfaceFrame};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use frame::presented::FramePresented;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use frame::stage::{
    CompletedGpuTime, CrossBoundaryCounts, DamageFastPathSnapshot, DamageWholeReasons,
    FrameAcquireTiming, FrameFastPaths, FrameGate, FrameGpuStats, FrameObservation, FrameStage,
    FrameStageEvent, GpuMeta, LayerTargetAllocEvent, ObservationSpan, PipelineBuildEvent,
    PresentMarginTiming, PresentWorkerTiming, RemountBlockerCounts, RemountFastPathSnapshot, StageBoundary,
    PointerHandled, UploadFastPathSnapshot, UploadRejectCounts, WindowFocusEvent, WindowKeyEvent,
    WindowPointerEvent, WindowPointerKind, damage_area_pct,
};
pub use frame::stage::{
    TouchEncodeSample, TouchEncodedTiming, TouchPresentStatus, TouchPresentTiming,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use frame::surface_stats::{Pacing, SurfaceCounts, SurfaceStats};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use gpu::backend::{GpuBackend, describe as describe_gpu};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use gpu::memory::GpuMemoryPolicy;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use haptics::{Haptic, HapticOutcome, ImpactStrength};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use input::canvas_input::{
    GesturePhase, MagnifyEvent, PointerButton, RotateEvent, TouchEvent, WheelEvent,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use input::chord::{Chord, ChordError, ChordKey, ChordMod, KeyPlatform, Keybind};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use input::keymap::Keymap;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use input::physical_input::{KeyFallback, PhysicalInput};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use input::pointer_input::{
    PointerButtonEvent, PointerGrab, PointerInput, PointerMode, WheelDelta,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use input::window_event::{
    KeyLocation, LogicalKey, NativeKeyCode, PhysicalKey, RawKeyEvent, WindowEvent,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use overlay::options::{
    DisplayId, DisplayTarget, KeyPolicy, NativeDisplayId, OutsideArea, OutsideHoleFrame,
    OutsidePress, OverlayCapabilities, OverlayCreated, OverlayInput, OverlayLevel, OverlayOptions,
    OverlayPlacement, OverlaySupport, PointerEdgePolicy, ResolvedPlacement, WaylandSurface,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use overlay::sizing::ContentSizing;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use overlay::wayland_layer::{ExclusiveZone, WaylandLayer};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use overlay::{Availability, CommittedOutcome, OverlayHandle, OverlaySpec, ScreenEdge};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use pixels::Pixels;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use platform::accent::{SystemAccent, system_accent};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use platform::scroll_bars::ScrollBars;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use platform::shortcuts_inhibit::ShortcutsInhibitStatus;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use quit::{QuitCleanup, QuitCleanupStatus, QuitReason};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use ::raw_window_handle;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use render::gpu_events::{GpuEvent, gpu_ready_instant, on_gpu};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use render::{
    BackdropBlurBatching, BlurPolicy, GpuLossPolicy, PrewarmEffects, RenderTier, RendererKind,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use runtime::{
    Cx, EdrHeadroom, Env, LayoutSeed, Occluder, PanicPhase, PanicReport, Runtime, StaticHtmlError,
    StaticHtmlOptions, StaticHtmlSnapshot, SystemContextMenuTarget, TitlebarAction, TouchPhase,
    Waker, WheelCurve,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use text::{FontSmoothing, ScriptTag};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use titlebar::{ChromeInsets, Titlebar};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use tok::TextStyle;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use window::displays::{DisplayEvent, displays};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use window::geometry::WindowGeometry;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use window::wm_state::{DecorationMode, TiledEdges, WindowActions, WindowManagerState};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use window::{
    Attention, ColorScheme, CpuFirst, FrameLanded, KeyboardDispatch, Orientations, PointerDispatch, ResizeSync,
    ScreenEdges, StatusBarStyle, SystemChrome, WideColorBlend, WideColorDepth, WindowBackdrop,
    WindowHandle, spec as windows,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use windows::{
    AnyWindowSpec, Display, LinuxWindowOptions, MacColorSpace, MacTabbingMode, MacWindowOptions,
    OffscreenPlacement, ResizeAnchor, ResizeEdge, ResizeEdges, RunOptions, SharedWindowSpec, TransientOutcome,
    TransientParent, WindowOptions, WindowPlacement, WindowSpec, WindowsWindowOptions,
};

#[cfg(all(target_arch = "wasm32", feature = "wasm-facade-bootstrap"))]
#[allow(unsafe_code)]
unsafe extern "C-unwind" {
    fn __rune_ensure_el_hooks();
}

/// Triggers the top-level `rune` facade's hook bootstrap on `wasm32` (where `wasm-ld` has no
/// pre-main `.init_array` constructor) when built behind `rune` (`wasm-facade-bootstrap`), or
/// falls back to `rune_runtime::runtime::host_hooks::ensure_el_hooks()` when linked standalone.
///
/// `wasm-facade-bootstrap` is strictly for builds that link the `rune` facade crate; never enable
/// it on standalone `rune-host` WASM binaries or `wasm-ld` will reject `__rune_ensure_el_hooks`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn ensure_wasm_facade_hooks() {
    #[cfg(feature = "wasm-facade-bootstrap")]
    {
        // SAFETY: `wasm-facade-bootstrap` is enabled solely by the top-level `rune` crate, which
        // exports `#[unsafe(no_mangle)] pub extern "C-unwind" fn __rune_ensure_el_hooks()` on
        // `wasm32`. It is idempotent and performs no unsafety across the call boundary.
        #[allow(unsafe_code)]
        unsafe {
            __rune_ensure_el_hooks();
        }
    }
    #[cfg(not(feature = "wasm-facade-bootstrap"))]
    {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
}
