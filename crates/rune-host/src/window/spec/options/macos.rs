//! macOS panel policy and `NSWindow.CollectionBehavior` helpers for [`MacWindowOptions`].

use super::MacWindowOptions;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
use super::{
    LAUNCHER_PANEL_COLLECTION_BEHAVIOR, OVERLAY_PANEL_COLLECTION_BEHAVIOR, RejoinAction,
    sanitize_collection_behavior,
};

/// Ordered AppKit and Core Animation operations executed for a [`RejoinAction`].
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RejoinStep {
    OrderOut,
    ClearBehavior,
    /// Flush the Core Animation transaction so WindowServer observes the cleared `Default` mask
    /// instead of coalescing `Default` -> restored mask into a no-op within the same turn.
    FlushTransaction,
    RestoreBehavior,
}

/// Expands a [`RejoinAction`] into the exact ordered steps `presentation::rejoin_spaces` runs.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)]
pub const fn rejoin_spaces_steps(action: RejoinAction) -> &'static [RejoinStep] {
    match action {
        RejoinAction::None => &[],
        RejoinAction::OrderOut => &[RejoinStep::OrderOut],
        RejoinAction::ResetAllSpaces { order_out: false } => &[
            RejoinStep::ClearBehavior,
            RejoinStep::FlushTransaction,
            RejoinStep::RestoreBehavior,
        ],
        RejoinAction::ResetAllSpaces { order_out: true } => &[
            RejoinStep::OrderOut,
            RejoinStep::ClearBehavior,
            RejoinStep::FlushTransaction,
            RejoinStep::RestoreBehavior,
        ],
    }
}

/// Effective [`OverlayInput`](crate::OverlayInput) for an ordinary window adopted into a
/// non-activating `NSPanel`, given whether the window currently accepts pointer hit-testing.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)]
pub const fn adopted_panel_input(accepts_hittest: bool) -> crate::OverlayInput {
    if accepts_hittest {
        crate::OverlayInput::All
    } else {
        crate::OverlayInput::None
    }
}

impl MacWindowOptions {
    /// Sets whether a [`Self::nonactivating_panel`] may take keyboard focus.
    ///
    /// Defaults to [`KeyPolicy::OnDemand`](crate::KeyPolicy::OnDemand), so existing panels and
    /// launchers can still become the key window without activating the app. Pass
    /// [`KeyPolicy::None`](crate::KeyPolicy::None) for floating panels such as drag sources or
    /// tool palettes that must keep accepting clicks and drags (`ignoresMouseEvents == false`)
    /// while leaving keyboard focus in the active window (`canBecomeKeyWindow == false`).
    /// [`KeyPolicy::Exclusive`](crate::KeyPolicy::Exclusive) behaves like `OnDemand` on macOS.
    ///
    /// Retained across native recreation and shared windows. Ignored when
    /// [`Self::nonactivating_panel`] is `false` and on other platforms.
    ///
    /// ```no_run
    /// use rune::{KeyPolicy, MacWindowOptions};
    ///
    /// let opts = MacWindowOptions::default()
    ///     .nonactivating_panel(true)
    ///     .key_policy(KeyPolicy::None);
    /// let _ = opts;
    /// ```
    pub fn key_policy(mut self, policy: crate::KeyPolicy) -> Self {
        self.panel_keys = Some(policy);
        self
    }

    /// Effective [`KeyPolicy`](crate::KeyPolicy) for a non-activating panel (`OnDemand` by
    /// default).
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub const fn panel_key_policy(&self) -> crate::KeyPolicy {
        match self.panel_keys {
            Some(policy) => policy,
            None => crate::KeyPolicy::OnDemand,
        }
    }

    /// Effective AppKit `NSWindow.CollectionBehavior` bit mask for a non-activating panel.
    ///
    /// Explicit [`Self::collection_behavior`] overrides take precedence; otherwise launcher
    /// panels (`WindowOptions::launcher_panel()`) default to `MoveToActiveSpace` (without
    /// `CanJoinAllSpaces`) so exiting a full-screen Space cannot strand them on a stale
    /// desktop Space, while non-launcher panels keep `CanJoinAllSpaces`.
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub const fn panel_collection_behavior(&self) -> usize {
        match self.collection_behavior {
            Some(bits) => sanitize_collection_behavior(bits),
            None if self.launcher => LAUNCHER_PANEL_COLLECTION_BEHAVIOR,
            None => OVERLAY_PANEL_COLLECTION_BEHAVIOR,
        }
    }

    /// Sanitized explicit AppKit `NSWindow.CollectionBehavior` override for an ordinary
    /// window, if the caller specified one.
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub const fn window_collection_behavior(&self) -> Option<usize> {
        match self.collection_behavior {
            Some(bits) => Some(sanitize_collection_behavior(bits)),
            None => None,
        }
    }
}
