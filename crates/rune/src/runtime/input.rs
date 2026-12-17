//! Pointer, keyboard, focus, modal, touch, gesture, drag, popup, dialog, IME and hit-test
//! runtime subsystems.
use super::*;

pub(crate) mod action;
pub(super) mod api;
pub(super) mod app_drag;
pub(super) mod app_ime;
pub mod arena;
pub(super) mod autoscroll;
pub(super) mod capture;
pub(super) mod directional_focus;
pub(super) mod drop;
pub(super) mod edge_drag;
pub(crate) mod field_menu;
pub(super) mod file_dialog;
pub(super) mod focus;
pub(super) mod focus_machine;
pub(super) mod gesture;
pub(super) mod help;
pub(super) mod help_look;
pub(super) mod hit;
pub use hit::LargeContentItem;
pub(super) mod hover;
pub(super) mod hover_delay;
pub(super) mod key_releases;
pub(super) mod keymap;
pub(super) mod keys;
pub(super) mod long_press;
pub(super) mod modal_focus;
pub(super) mod modifier_keys;
pub(crate) mod paste;
pub(super) mod physical;
pub(super) mod pointer;
#[cfg(any(target_os = "ios", test))]
pub(crate) use pointer::PointerTarget;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use pointer::InputWarmupScratch;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) use pointer::WarmupStage;
pub(super) mod pointer_lock;
pub(super) mod popup;
pub(super) mod popup_fallback;
pub(super) mod press_repeat;
pub(super) mod press_run;
#[cfg(any(target_os = "linux", test))]
pub(super) mod primary_selection;
pub(super) mod secondary;
pub(super) mod share;
pub(super) mod system_context_menu;
pub(super) mod titlebar;
pub(super) mod touch;
pub(super) mod touch_machine;
pub(super) mod user_presence;

#[cfg(test)]
mod aria_disabled_pressable_tests;
#[cfg(test)]
mod input_cause_tests;
#[cfg(test)]
mod substitutions_tests;

/// Result of routing a logical key press through handlers and built-in fallbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum KeyOutcome {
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
    pub(in crate::runtime) fn consumed(self) -> bool {
        !matches!(self, Self::Ignored | Self::FocusExited)
    }

    #[inline]
    pub(in crate::runtime) fn commits(self) -> bool {
        matches!(self, Self::Handled | Self::FocusExited)
    }
}

/// Like [`Tx::took`], also clearing a speculative `Tx::retained_only` flag when a handler declines
/// its event (`taken == false`) so it cannot leak into a subsequent handler sharing `tx`.
#[inline]
pub(in crate::runtime::input) fn took_tx(taken: bool, tx: &mut Tx) -> bool {
    if !Tx::took(taken, tx)
        && let Some(cold) = tx.cold.as_deref_mut()
    {
        cold.retained_only = false;
    }
    taken
}
