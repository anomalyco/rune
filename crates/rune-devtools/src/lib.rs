//! Development tooling, headless rendering, virtual desktop compositing, live inspect socket,
//! interaction telemetry, performance warnings, rewind capture/viewer, motion-lint gate,
//! playground storybook, and hot-reload runtime support for Rune.
//!
//! Extracted from `crates/rune` (`W0-6c PR 3b`) on top of `rune-host`, `rune-runtime-a11y`, and
//! `rune-runtime-paint` with zero `rune-shell`, `rune-render-core`, `rune-render-fx`, `serde`, or
//! `serde_json` dependencies so devtools compiles in parallel with `rune-shell` and independently
//! of the top-level `rune` facade.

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
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
))]
extern crate rune_window as winit;

#[doc(hidden)]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub(crate) use rune_host::*;

#[cfg(any(
    not(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        test,
        feature = "test-hooks",
    )),
    all(
        target_arch = "wasm32",
        feature = "devtools",
        not(any(feature = "tooling", feature = "hot", test, feature = "test-hooks")),
    ),
))]
#[path = "tooling/devtools.rs"]
mod devtools;
#[cfg(all(
    debug_assertions,
    feature = "json",
    not(any(feature = "devtools", test, feature = "test-hooks")),
))]
#[path = "tooling/devtools_json_stubs.rs"]
#[allow(dead_code)]
mod devtools_json_stubs;

#[cfg(feature = "hot")]
pub mod hot;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(feature = "devtools", not(target_arch = "wasm32")),
    test,
    feature = "test-hooks",
))]
pub mod motion_gate;
#[cfg(all(
    not(any(feature = "tooling", feature = "hot", test, feature = "test-hooks")),
    any(
        not(any(feature = "devtools", all(debug_assertions, feature = "json"))),
        all(target_arch = "wasm32", feature = "devtools"),
    ),
))]
#[doc(hidden)]
pub use devtools::motion_gate;
#[cfg(all(
    debug_assertions,
    feature = "json",
    not(any(feature = "tooling", feature = "hot", feature = "devtools", test, feature = "test-hooks")),
))]
#[doc(hidden)]
pub use devtools_json_stubs::motion_gate;

#[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
pub mod playground;
#[cfg(not(any(
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
    feature = "test-hooks",
)))]
#[doc(hidden)]
pub use devtools::playground;
#[cfg(all(
    debug_assertions,
    feature = "json",
    not(any(feature = "devtools", test, feature = "test-hooks")),
))]
#[doc(hidden)]
pub use devtools_json_stubs::playground;

#[cfg(any(
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
    feature = "test-hooks",
))]
pub mod rewind;
#[cfg(not(any(
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
    feature = "test-hooks",
)))]
#[doc(hidden)]
pub use devtools::rewind;

pub mod tooling;

#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use playground::Playground;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_runtime_a11y::a11y;
#[doc(hidden)]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub(crate) mod runtime {
    pub use rune_host::runtime::*;
    pub use rune_runtime_a11y::runtime::web_export;
}
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use tooling::virtual_desktop as desktop;
#[cfg(feature = "media")]
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_media_av::{PlayerState, audio, video};

#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_core::color::{
    Color, hex, oklch, oklch_mapped, oklch_wide, oklcha, oklcha_mapped, oklcha_wide,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_core::{
    cold, color, diagnostic, dirs, env, latest, locale, machine, marks, network, prefs, selector,
    sync, task, theme, time, tok, tracked,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_el::shortcuts::Shortcut;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_el::{labels, memo, states};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::app::{
    App, AppHandle, AppSpec, CaptureEncode, CapturedFrame, CapturedGpuFrame, Chrome, CloseResponse,
    FnFrameSink, FrameSink, GpuFrameRequest, GpuFrameSink, QuitResponse, ServiceInput, extra_args,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::edit::{
    Clause, Ime, Key, KeyEvent, KeyModifierState, KeySide, MediaKey, Modifier, Mods, TextEdit,
    TextSubstitutions,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::el::motion::MotionIntent;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::el::{
    Align, Cursor, Drag, El, OverlayTarget, Phase, PointerEvent, PointerKind, PointerMetrics,
    PressActivation, ScrollSpec, Tx, TxHandler, col, el, icon, row, spacer, text, text_input,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::frame::after_presented::PresentedOutcome;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::frame::capture::CaptureError;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::frame::surface_stats::SurfaceStats;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::input::canvas_input::{
    GesturePhase, MagnifyEvent, PointerButton, RotateEvent, TouchEvent, WheelEvent,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::input::physical_input::{KeyFallback, PhysicalInput};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::overlay::options::{
    DisplayId, DisplayTarget, NativeDisplayId, OverlayPlacement,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::overlay::{OverlaySpec, ScreenEdge};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::platform::scroll_bars::ScrollBars;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::quit::{QuitCleanup, QuitReason};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::render::RendererKind;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::runtime::{
    Cx, ElementInfo, Env, Occluder, Runtime, SceneClock, SceneSetup, Waker, with_scene_clock,
    with_scene_setup, with_scene_setup_windows,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::text::FontSmoothing;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::window::spec::{
    self as windows, AnyWindowSpec, Display, MacWindowOptions, ResizeAnchor, RunOptions,
    SharedWindowSpec, WindowOptions, WindowSpec,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::window::titlebar::{ChromeInsets, Titlebar};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::window::{ColorScheme, CpuFirst, FrameLanded, WindowHandle};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_image as image;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_motion::Spring;
