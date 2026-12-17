//! Startup global-shortcut builders on [`App`](super::App).

use rune_el::shortcuts::{DoublePress, GlobalShortcutEvent, Trigger};

use crate::el::Tx;

use super::App;

impl<S: 'static> App<S> {
    /// Register when the app starts, on the same thread and state as its windows.
    /// Errors are reported once to stderr and retained by `AppHandle::take_shortcut_errors`.
    /// Headless scripts register virtually, without connecting to the desktop.
    ///
    /// On Wayland, all startup shortcuts bind together in one GlobalShortcuts portal session.
    /// Each shortcut defaults to its canonical accelerator string as its portal id and
    /// `"Shortcut <chord>"` as its description; use [`Self::global_shortcut_named`] to give it
    /// a custom stable id and user-facing description.
    pub fn global_shortcut(self, accelerator: &str, handler: fn(&mut S, &mut Tx)) -> Self {
        super::shell_hooks::shortcut_pending_press(
            &self.shared.shortcuts,
            accelerator.parse().map(Trigger::Chord),
            None,
            handler,
        );
        self
    }

    /// Register a startup global shortcut with a stable desktop `id` and a user-facing
    /// `description` shown in Wayland's GlobalShortcuts consent dialog and desktop Settings.
    ///
    /// A blank `id` falls back to the canonical accelerator string; a blank `description` falls
    /// back to `"Shortcut <chord>"`. Other platforms ignore `id` and `description`.
    pub fn global_shortcut_named(
        self,
        accelerator: &str,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: fn(&mut S, &mut Tx),
    ) -> Self {
        super::shell_hooks::shortcut_pending_press(
            &self.shared.shortcuts,
            accelerator.parse().map(Trigger::Chord),
            Some((id.into(), description.into())),
            handler,
        );
        self
    }

    /// Register a startup global shortcut that reports both press and release phases (for
    /// hold-to-talk). Unregistering while held synthesizes a clean `ShortcutPhase::Released`.
    pub fn global_shortcut_hold(
        self,
        accelerator: &str,
        handler: fn(&mut S, GlobalShortcutEvent, &mut Tx),
    ) -> Self {
        super::shell_hooks::shortcut_pending_phase(
            &self.shared.shortcuts,
            accelerator.parse().map(Trigger::Chord),
            None,
            handler,
        );
        self
    }

    /// Like [`Self::global_shortcut_hold`], with a stable desktop `id` and user-facing
    /// `description` for Wayland's GlobalShortcuts portal.
    pub fn global_shortcut_hold_named(
        self,
        accelerator: &str,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: fn(&mut S, GlobalShortcutEvent, &mut Tx),
    ) -> Self {
        super::shell_hooks::shortcut_pending_phase(
            &self.shared.shortcuts,
            accelerator.parse().map(Trigger::Chord),
            Some((id.into(), description.into())),
            handler,
        );
        self
    }

    /// Register a startup modifier double-press shortcut (for example `ShortcutModifier::Alt`
    /// or `DoublePress::new(ShortcutModifier::RightAlt).within(Duration::from_millis(300))`).
    ///
    /// Fires when the modifier is tapped twice within its interval without any intervening key.
    /// Wayland's GlobalShortcuts portal has no modifier-only API and reports
    /// `ShortcutError::Unsupported` via `take_shortcut_errors`.
    pub fn global_double_press(
        self,
        trigger: impl Into<DoublePress>,
        handler: fn(&mut S, &mut Tx),
    ) -> Self {
        super::shell_hooks::shortcut_pending_press(
            &self.shared.shortcuts,
            Ok(Trigger::DoublePress(trigger.into())),
            None,
            handler,
        );
        self
    }

    /// Like [`Self::global_double_press`], delivering
    /// [`ShortcutPhase::Pressed`](crate::ShortcutPhase::Pressed) when the second tap starts and
    /// [`ShortcutPhase::Released`](crate::ShortcutPhase::Released) when the modifier is released
    /// (hold-to-talk after double-tap).
    pub fn global_double_press_hold(
        self,
        trigger: impl Into<DoublePress>,
        handler: fn(&mut S, GlobalShortcutEvent, &mut Tx),
    ) -> Self {
        super::shell_hooks::shortcut_pending_phase(
            &self.shared.shortcuts,
            Ok(Trigger::DoublePress(trigger.into())),
            None,
            handler,
        );
        self
    }

    /// Let `global_shortcut` and `register_shortcut` take a chord without ⌘, ⌃ or ⌥ (Ctrl, Alt
    /// or Super elsewhere), such as Space or ⇧A, which then can't be typed in any app. By
    /// default those fail with `InvalidAccelerator`; F1–F24 and Print Screen are always allowed
    /// alone.
    pub fn allow_unmodified_shortcuts(self) -> Self {
        super::shell_hooks::shortcut_allow_unmodified(&self.shared.shortcuts.core);
        self
    }
}
