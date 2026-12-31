//! Desktop and platform shell integrations for Rune: clipboard, credentials, global desktop
//! pointer observation, drag-out, file dialogs, update handoff, jump lists, login items, message
//! dialogs, native menus, hosted native views, local path and URL opening, anchored popups,
//! popup menus, power/idle events, printing, session lock, share sheets, global shortcuts,
//! Spotlight indexing, system backdrop materials, taskbar badges/progress, and system trays.
//!
//! Extracted from `crates/rune` (`W0-6c PR 3a`) strictly on top of `rune-host` with zero
//! `rune-runtime-a11y`, `rune-runtime-paint`, `rune-render-core`, `rune-render-fx`, `serde`, or
//! `rune-devtools` dependencies so shell integrations compile independently of the top-level
//! `rune` facade and devtools.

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
#[allow(unused_imports, ambiguous_glob_reexports)]
pub(crate) use rune_host::*;

pub mod auth_session;
pub mod clipboard;
pub mod credentials;
#[cfg(feature = "desktop-shell")]
pub mod desktop_pointer;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/desktop_pointer.rs"]
#[doc(hidden)]
pub mod desktop_pointer;
pub mod drag_out;
pub mod file_dialog;
#[cfg(feature = "desktop-shell")]
pub mod handoff;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/handoff.rs"]
#[doc(hidden)]
pub mod handoff;
#[cfg(feature = "desktop-shell")]
pub mod jump_list;
#[cfg(feature = "desktop-shell")]
pub mod login_item;
#[cfg(feature = "desktop-shell")]
pub mod message_dialog;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/message_dialog.rs"]
#[doc(hidden)]
pub mod message_dialog;
#[doc(hidden)]
pub mod native_menu;
pub mod native_view;
#[cfg(feature = "desktop-shell")]
#[doc(hidden)]
pub mod open_path;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/open_path.rs"]
#[doc(hidden)]
pub mod open_path;
#[doc(hidden)]
pub mod open_url;
#[cfg(feature = "desktop-shell")]
pub mod popup;
#[doc(hidden)]
pub mod popup_menu;
#[cfg(feature = "desktop-shell")]
pub mod power;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/power.rs"]
#[doc(hidden)]
pub mod power;
#[cfg(feature = "desktop-shell")]
pub mod privacy;
#[cfg(feature = "desktop-shell")]
pub mod print;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/print.rs"]
#[doc(hidden)]
pub mod print;
#[doc(hidden)]
pub mod session_lock;
pub mod share;
#[doc(hidden)]
pub mod shortcuts;
#[cfg(feature = "desktop-shell")]
pub mod spotlight;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/spotlight.rs"]
#[doc(hidden)]
pub mod spotlight;
#[doc(hidden)]
pub mod system_material;
#[cfg(feature = "desktop-shell")]
pub mod taskbar;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/taskbar.rs"]
#[doc(hidden)]
pub mod taskbar;
#[cfg(feature = "desktop-shell")]
pub mod tray;
#[cfg(not(feature = "desktop-shell"))]
#[path = "desktop_shell_stubs/tray.rs"]
#[doc(hidden)]
pub mod tray;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::quit::relaunch;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_image as image;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_image::pixels;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use pixels::Pixels;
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
pub(crate) use rune_el::el::PointerPress;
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
pub(crate) use rune_el::{labels, states};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::app::{App, AppHandle};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::edit::{
    Ime, Key, KeyEvent, KeyModifierState, KeySide, MediaKey, Modifier, Mods, TextSubstitutions,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::el::{
    Align, Cursor, El, OverlayTarget, Phase, PointerEvent, PointerKind, PointerMetrics,
    PressActivation, Tx, TxHandler,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::input::canvas_input::{
    GesturePhase, MagnifyEvent, PointerButton, RotateEvent, TouchEvent, WheelEvent,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::input::chord::{Chord, ChordError, ChordKey, ChordMod, KeyPlatform, Keybind};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::input::physical_input::{KeyFallback, PhysicalInput};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::input::window_event::{
    KeyLocation, LogicalKey, NativeKeyCode, PhysicalKey, RawKeyEvent, WindowEvent,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::platform::promote_launch_qos;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::render::{
    PrewarmEffects, RendererKind, prewarm_gpu_with, warm_gpu_cache, warm_gpu_with,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::runtime::{Cx, Env, Occluder, Runtime, TouchPhase, Waker};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::window::spec::MacColorSpace;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use rune_host::window::{
    ColorScheme, WideColorBlend, WideColorDepth, WindowBackdrop, WindowHandle,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use native_menu::MenuItem;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use share::SharedContent;
#[doc(hidden)]
#[allow(unused_imports)]
pub(crate) use system_material::{MaterialParams, SystemMaterial};
