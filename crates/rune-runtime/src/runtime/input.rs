//! Pointer, keyboard, focus, modal, touch, gesture, drag, popup, dialog, IME and hit-test
//! runtime subsystems.
use super::*;

#[doc(hidden)] pub mod action;
#[doc(hidden)] pub mod api;
#[doc(hidden)] pub mod app_drag;
#[doc(hidden)] pub mod app_ime;
pub mod arena;
#[doc(hidden)] pub mod autoscroll;
#[doc(hidden)] pub mod capture;
#[doc(hidden)] pub mod directional_focus;
#[doc(hidden)] pub mod drop;
#[doc(hidden)] pub mod edge_drag;
#[doc(hidden)] pub mod field_menu;
#[doc(hidden)] pub mod file_dialog;
#[doc(hidden)] pub mod focus;
#[doc(hidden)] pub mod focus_machine;
#[doc(hidden)] pub mod gesture;
#[doc(hidden)] pub mod help;
#[doc(hidden)] pub mod help_look;
#[doc(hidden)] pub mod hit;
pub use hit::LargeContentItem;
#[doc(hidden)] pub mod hover;
#[doc(hidden)] pub mod hover_delay;
#[doc(hidden)] pub mod key_releases;
#[doc(hidden)] pub mod keymap;
#[doc(hidden)] pub mod keys;
#[doc(hidden)] pub mod long_press;
#[doc(hidden)] pub mod modal_focus;
#[doc(hidden)] pub mod modifier_keys;
#[doc(hidden)] pub mod paste;
#[doc(hidden)] pub mod physical;
#[doc(hidden)] pub mod pointer;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use pointer::PointerTarget;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)] pub use pointer::InputWarmupScratch;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use pointer::WarmupStage;
#[doc(hidden)] pub mod pointer_lock;
#[doc(hidden)] pub mod popup;
#[doc(hidden)] pub mod popup_fallback;
#[doc(hidden)] pub mod press_repeat;
#[doc(hidden)] pub mod press_run;
#[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod primary_selection;
#[doc(hidden)] pub mod secondary;
#[doc(hidden)] pub mod share;
#[doc(hidden)] pub mod system_context_menu;
#[doc(hidden)] pub mod titlebar;
#[doc(hidden)] pub mod touch;
#[doc(hidden)] pub mod touch_machine;
#[doc(hidden)] pub mod user_presence;


/// Result of routing a logical key press through handlers and built-in fallbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeyOutcome {
    /// Nothing took the key.
    Ignored,
    /// Built-in keyboard scrolling took the key without running an app handler or changing
    /// view state: the key is consumed, and no view commit is needed.
    Scrolled,
    /// Built-in runtime handling (such as selectable-text Cmd+A / Cmd+C) took the key without
    /// running an app handler or mutating state: consumed, and no view commit is needed.
    Local,
    /// Tab reached a boundary under `preserve_host_focus(true)` and released Rune focus back to
    /// the host page: commit the blur/callbacks while leaving the key unconsumed so the browser
    /// advances DOM focus natively.
    FocusExited,
    /// A handler or state-changing action took the key.
    Handled,
}

impl KeyOutcome {
    #[inline]
    #[doc(hidden)] pub fn consumed(self) -> bool {
        !matches!(self, Self::Ignored | Self::FocusExited)
    }

    #[inline]
    #[doc(hidden)] pub fn commits(self) -> bool {
        matches!(self, Self::Handled | Self::FocusExited)
    }
}
