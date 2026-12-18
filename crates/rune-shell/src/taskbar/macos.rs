//! macOS Dock icon badge state machine and single `NSDockTile` writer.
//!
//! Both per-window badges ([`crate::WindowHandle::set_taskbar`]) and the app-wide override
//! ([`crate::taskbar::set_badge`] / [`crate::taskbar::set_app_badge`]) flow through
//! [`DockBadgeState`] so opening, updating, or closing a window can never overwrite an active
//! app-wide override, switching between counts and a dot writes the new label in a single
//! `setBadgeLabel:` call with no cleared intermediate frame, and clearing the override restores
//! the live per-window aggregate immediately.

use rune_core::fx::FxHashMap;

use crate::taskbar::AppBadge;

/// Unicode bullet (`U+2022`) displayed on `NSDockTile.badgeLabel` for [`AppBadge::Dot`].
#[doc(hidden)] pub const DOT_BADGE_LABEL: &str = "•";

/// Normalizes `Some(AppBadge::Count(0))` to `None`.
#[doc(hidden)] pub const fn normalize_badge(badge: Option<AppBadge>) -> Option<AppBadge> {
    match badge {
        Some(AppBadge::Count(0)) | None => None,
        Some(other) => Some(other),
    }
}

/// Formats a resolved Dock badge for `NSDockTile.badgeLabel`:
/// - `None` or `Some(AppBadge::Count(0))` clears the badge (`None`).
/// - `Some(AppBadge::Count(n))` (`n > 0`) displays `n.to_string()`.
/// - `Some(AppBadge::Dot)` displays `"•"` (`U+2022`).
#[doc(hidden)] pub fn badge_label_for(badge: Option<AppBadge>) -> Option<String> {
    match normalize_badge(badge) {
        None => None,
        Some(AppBadge::Count(count)) => Some(count.to_string()),
        Some(AppBadge::Dot) => Some(DOT_BADGE_LABEL.to_owned()),
    }
}

/// Pure badge-resolution state machine backing macOS's single Dock badge writer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct DockBadgeState {
    /// Active normalized per-window badges (`Count(n > 0)` or `Dot`), keyed by `u64::from(WindowId)`.
    #[doc(hidden)] pub windows: FxHashMap<u64, AppBadge>,
    /// Optional app-wide override (`Some(Count(0))` hides; `Some(Count(n))` shows `n`;
    /// `Some(Dot)` shows `"•"`; `None` uses the live window aggregate).
    #[doc(hidden)] pub app_override: Option<AppBadge>,
}

impl DockBadgeState {
    /// Aggregates all live per-window badges: a positive saturating sum (`Count(n > 0)`) takes
    /// precedence over `Dot`, which takes precedence over `None`.
    #[doc(hidden)] pub fn window_aggregate(&self) -> Option<AppBadge> {
        let mut sum = 0u32;
        let mut has_dot = false;
        for &badge in self.windows.values() {
            match badge {
                AppBadge::Count(n) => sum = sum.saturating_add(n),
                AppBadge::Dot => has_dot = true,
            }
        }
        if sum > 0 {
            Some(AppBadge::Count(sum))
        } else if has_dot {
            Some(AppBadge::Dot)
        } else {
            None
        }
    }

    /// Effective normalized badge currently owned by the Dock icon (`Count(0)` is normalized to
    /// `None`).
    #[doc(hidden)] pub fn effective_badge(&self) -> Option<AppBadge> {
        match self.app_override {
            Some(override_badge) => normalize_badge(Some(override_badge)),
            None => self.window_aggregate(),
        }
    }

    /// Active app-wide override, if any.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn app_override(&self) -> Option<AppBadge> {
        self.app_override
    }

    /// Sets or clears (`None` / `Some(AppBadge::Count(0))`) a window's badge contribution.
    ///
    /// Returns `Some(effective_badge)` when no app-wide override is active and the resolved Dock
    /// badge changed so the writer updates `NSDockTile` in a single `setBadgeLabel:` call, or
    /// `None` when an app-wide override owns the Dock badge or the resolved badge did not change.
    #[doc(hidden)] pub fn set_window_badge(
        &mut self,
        window_id: u64,
        badge: Option<AppBadge>,
    ) -> Option<Option<AppBadge>> {
        let before = self.effective_badge();
        match normalize_badge(badge) {
            None => {
                self.windows.remove(&window_id);
            }
            Some(normalized) => {
                self.windows.insert(window_id, normalized);
            }
        }
        if self.app_override.is_some() {
            return None;
        }
        let after = self.window_aggregate();
        (after != before).then_some(after)
    }

    /// Removes a closed or released window's badge contribution.
    ///
    /// Returns `Some(effective_badge)` only when removing the window changes the live Dock badge
    /// (the window had an active badge, no app-wide override is active, and the aggregate
    /// changed). Returns `None` otherwise so closing windows while overridden — including the
    /// last window — never disturbs the app-wide badge.
    #[doc(hidden)] pub fn remove_window(&mut self, window_id: u64) -> Option<Option<AppBadge>> {
        let before = self.effective_badge();
        self.windows.remove(&window_id)?;
        let after = self.effective_badge();
        (after != before).then_some(after)
    }

    /// Sets (`Some(badge)`) or clears (`None`) the app-wide override and returns the resolved
    /// badge the Dock tile must display immediately in a single `setBadgeLabel:` call.
    #[doc(hidden)] pub fn set_app_override(&mut self, badge: Option<AppBadge>) -> Option<AppBadge> {
        self.app_override = badge;
        self.effective_badge()
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod runtime {
    use super::{DockBadgeState, badge_label_for};
    use crate::taskbar::{AppBadge, AppBadgeError};
    use rune_objc::app_kit::NSApplication;
    use rune_objc::foundation::NSThread;
    use rune_objc::NSString;
    use std::cell::RefCell;

    thread_local! {
        /// Main-thread state for Rune's single macOS Dock badge writer.
        static STATE: RefCell<DockBadgeState> = RefCell::new(DockBadgeState::default());
    }

    use crate::platform::macos::appearance::existing_shared_app;

    fn write_dock_tile(app: &NSApplication, badge: Option<AppBadge>) {
        let tile = app.dock_tile();
        let label = badge_label_for(badge).map(|text| NSString::from_str(&text));
        tile.set_badge_label(label.as_ref());
    }

    #[doc(hidden)] pub fn set_window_badge(window_id: u64, badge: Option<AppBadge>) {
        if !NSThread::is_main_thread() {
            return;
        }
        let next = STATE.with_borrow_mut(|state| state.set_window_badge(window_id, badge));
        if let Some(effective) = next
            && let Some(app) = existing_shared_app()
        {
            write_dock_tile(&app, effective);
        }
    }

    #[doc(hidden)] pub fn remove_window(window_id: u64) {
        if !NSThread::is_main_thread() {
            return;
        }
        let next = STATE.with_borrow_mut(|state| state.remove_window(window_id));
        if let Some(effective) = next
            && let Some(app) = existing_shared_app()
        {
            write_dock_tile(&app, effective);
        }
    }

    #[doc(hidden)] pub fn set_badge(badge: Option<AppBadge>) -> Result<(), AppBadgeError> {
        if !NSThread::is_main_thread() {
            return Err(AppBadgeError::NotMainThread);
        }
        let Some(app) = existing_shared_app() else {
            return Err(AppBadgeError::NoApplication);
        };
        let effective = STATE.with_borrow_mut(|state| state.set_app_override(badge));
        write_dock_tile(&app, effective);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn set_window_badge(window_id: u64, badge: Option<AppBadge>) {
    runtime::set_window_badge(window_id, badge);
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn remove_window(window_id: u64) {
    runtime::remove_window(window_id);
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn set_badge(badge: Option<AppBadge>) -> Result<(), crate::taskbar::AppBadgeError> {
    runtime::set_badge(badge)
}
