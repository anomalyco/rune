//! System and accessibility preference synchronization for [`PopupHost`] popups.
//!
//! - Hosts connected via `App::popup_host` / `SharedWindowSpec::popup_host` mirror the parent
//!   window's live [`SharedPopupSystemSettings`] snapshot on open and on every subsequent change.
//! - Standalone native hosts (such as `PopupHost::for_window` / `bind_overlay` driven manually via
//!   `poll_events` or `poll_shared`) sample OS preferences on popup creation and refresh cached
//!   desktop preferences on poll, matching native windows and overlays without affecting simulated
//!   or mock headless tests.

#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::RuntimeCore;
#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::api::shared_popup::SharedPopupSystemSettings;

use super::PopupHost;
use super::content::PopupContent;

/// Samples OS accessibility, accent, and scroll-bar preferences onto a freshly created standalone
/// native popup runtime, matching `window/host/init.rs` and `overlay/init.rs`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn refresh_native_popup_preferences(core: &mut RuntimeCore) {
    crate::input::host_events::refresh_accessibility_preferences(core);
    core.set_system_accent(crate::platform::accent::current_for(core.env.system_dark));
    core.set_system_scroll_bars_state(crate::platform::scroll_bars::current());
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn refresh_native_popup_preferences(_core: &mut RuntimeCore) {}

/// Refreshes lock-free cached desktop preferences onto an already-open standalone native popup
/// runtime (mirroring `window/host/events/paint.rs` with zero disk, registry, or D-Bus I/O).
/// Returns `true` when any preference change dirtied the popup's view.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn refresh_cached_native_popup_preferences(core: &mut RuntimeCore) -> bool {
    let mut changed = false;
    let prev_accent = core.system_accent();
    let next_accent = crate::platform::accent::current_for(core.env.system_dark);
    if next_accent != prev_accent {
        core.set_system_accent(next_accent);
        changed = true;
    }
    let prev_bars = core.system_scroll_bars_state();
    let next_bars = crate::platform::scroll_bars::current();
    if next_bars != prev_bars {
        core.set_system_scroll_bars_state(next_bars);
        changed = true;
    }
    changed |= core.set_system_text_scale(crate::platform::text_scale::cached());
    #[cfg(target_os = "macos")]
    {
        changed |= core.sync_os_hour_cycle(crate::platform::hour_cycle::cached());
    }
    #[cfg(target_os = "windows")]
    {
        changed |= core.sync_windows_tablet_mode_if_changed();
        changed |= core.sync_windows_languages_if_changed();
        changed |= core.sync_windows_hour_cycle_if_changed();
    }
    #[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
    {
        let prev_blink = core.host.system_caret_blink;
        crate::platform::caret_blink::sync_if_overridden(core);
        if core.host.system_caret_blink != prev_blink
            && (core.focused_input().is_some() || core.caret_browsing_focused_host().is_some())
        {
            changed = true;
        }
    }
    #[cfg(target_os = "linux")]
    {
        changed |= core.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
        changed |=
            core.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
        let has_contrast = core.system_contrast().is_some();
        changed |= core.set_system_increased_contrast(
            crate::platform::preferences::increased_contrast_with(has_contrast),
        );
        changed |=
            core.set_system_double_click_interval(crate::platform::preferences::double_click_interval());
        if core.set_system_caret_blink(crate::platform::caret_blink::current())
            && (core.focused_input().is_some() || core.caret_browsing_focused_host().is_some())
        {
            changed = true;
        }
        changed |= core.sync_os_hour_cycle(crate::platform::hour_cycle::cached());
    }
    changed
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn refresh_cached_native_popup_preferences(_core: &mut RuntimeCore) -> bool {
    false
}

impl PopupHost {
    /// Applies per-host defaults (trackpad scroll multiplier, clipboard client, and parent/OS
    /// system preferences) to a freshly constructed [`PopupContent`].
    pub(super) fn configure_content(&self, content: &mut PopupContent) {
        content
            .core_mut()
            .set_trackpad_scroll_multiplier(self.trackpad_scroll_multiplier);
        self.clipboard.configure(content);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let core = content.core_mut();
            if let Some(settings) = self.parent_settings.as_deref() {
                let _ = core.apply_shared_popup_system_settings(settings);
            } else if self.backend.is_native() {
                refresh_native_popup_preferences(core);
            }
        }
    }

    /// Mirrors the parent window's system and accessibility preferences onto this host and every
    /// currently open popup, marking changed popups dirty so they rebuild on the same turn.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn sync_parent_system_settings(&mut self, settings: SharedPopupSystemSettings) {
        if self.parent_settings.as_deref() == Some(&settings) {
            return;
        }
        let prev_dark = self.parent_settings.as_deref().map(|s| s.system_dark);
        if prev_dark != Some(settings.system_dark) {
            self.set_system_dark(settings.system_dark);
        }
        let mut any_changed = false;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut()
                && content
                    .core_mut()
                    .apply_shared_popup_system_settings(&settings)
            {
                content.mark_dirty();
                entry.frame_wait.on_new_work();
                any_changed = true;
            }
        }
        if any_changed {
            self.reset_frame_retry();
        }
        self.parent_settings = Some(Box::new(settings));
    }

    /// Refreshes cached desktop preferences for open popups owned by a standalone native
    /// `PopupHost` (not connected via `App::popup_host`). No-op for connected hosts and for
    /// simulated/mock headless backends.
    pub(super) fn refresh_standalone_native_preferences(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.parent_settings.is_some() || !self.backend.is_native() || self.entries.is_empty()
            {
                return;
            }
            let mut any_changed = false;
            for entry in self.entries.values_mut() {
                if let Some(content) = entry.content.as_deref_mut()
                    && refresh_cached_native_popup_preferences(content.core_mut())
                {
                    content.mark_dirty();
                    entry.frame_wait.on_new_work();
                    any_changed = true;
                }
            }
            if any_changed {
                self.reset_frame_retry();
            }
        }
    }

    #[cfg(all(
        any(test, feature = "test-hooks"),
        not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)]
    pub fn sample_native_preferences_for_test(
        &mut self,
        id: super::super::types::PopupId,
        cached_only: bool,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        let Some(content) = entry.content.as_deref_mut() else {
            return false;
        };
        if cached_only {
            let changed = refresh_cached_native_popup_preferences(content.core_mut());
            if changed {
                content.mark_dirty();
                entry.frame_wait.on_new_work();
                self.reset_frame_retry();
            }
            changed
        } else {
            refresh_native_popup_preferences(content.core_mut());
            true
        }
    }
}
