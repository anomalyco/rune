//! Snapshot of a parent window's OS accessibility and system preferences propagated to its
//! `PopupHost` child `RuntimeCore`s on open and on live updates.

use crate::platform::caret_blink::CaretBlinkTiming;
use crate::runtime::RuntimeCore;
use crate::{HourCycle, SystemContrast};

/// Copyable snapshot of the system accessibility and preference fields populated by
/// `refresh_accessibility_preferences` (and live host preference updates) on a parent window's
/// [`RuntimeCore`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct SharedPopupSystemSettings {
    pub reduced_motion: bool,
    pub natural_scrolling: Option<bool>,
    pub screen_reader: bool,
    pub a11y_expand_static_text_runs: bool,
    pub caret_blink: Option<CaretBlinkTiming>,
    pub double_click_interval: f64,
    pub contrast: Option<SystemContrast>,
    pub increased_contrast: bool,
    pub text_scale: f32,
    pub reduced_transparency: bool,
    pub bold_text: bool,
    pub button_shapes: bool,
    pub differentiate_without_color: bool,
    pub invert_colors: bool,
    pub full_keyboard_access: bool,
    /// `None` while the parent has not yet resolved or overridden the OS hour cycle, avoiding a
    /// lazy OS query during sync.
    pub hour_cycle: Option<HourCycle>,
}

impl Default for SharedPopupSystemSettings {
    fn default() -> Self {
        Self {
            reduced_motion: false,
            natural_scrolling: None,
            screen_reader: false,
            a11y_expand_static_text_runs: true,
            caret_blink: Some(CaretBlinkTiming::DEFAULT),
            double_click_interval: rune_core::system_prefs::DEFAULT_DOUBLE_CLICK_SECS,
            contrast: None,
            increased_contrast: false,
            text_scale: crate::platform::text_scale::DEFAULT,
            reduced_transparency: false,
            bold_text: false,
            button_shapes: false,
            differentiate_without_color: false,
            invert_colors: false,
            full_keyboard_access: true,
            hour_cycle: None,
        }
    }
}

impl SharedPopupSystemSettings {
    /// Captures the current system preference snapshot from a parent window's [`RuntimeCore`]
    /// without performing any OS queries or allocations.
    #[inline]
    pub fn capture(core: &RuntimeCore) -> Self {
        Self {
            reduced_motion: core.host.system_reduced_motion,
            natural_scrolling: core.host.natural_scrolling,
            screen_reader: core.host.system_screen_reader,
            a11y_expand_static_text_runs: core.host.a11y_expand_static_text_runs,
            caret_blink: core.host.system_caret_blink,
            double_click_interval: core.double_click_interval,
            contrast: core.host.system_contrast,
            increased_contrast: core.host.system_increased_contrast,
            text_scale: core.host.system_text_scale,
            reduced_transparency: core.host.system_reduced_transparency,
            bold_text: core.host.system_bold_text,
            button_shapes: core.host.system_button_shapes,
            differentiate_without_color: core.host.system_differentiate_without_color,
            invert_colors: core.host.system_invert_colors,
            full_keyboard_access: core.kbd.full_keyboard_access,
            hour_cycle: core.host.system_hour_cycle,
        }
    }

    /// Applies this snapshot to a popup's [`RuntimeCore`]. Returns `true` when any setting changed
    /// in a way that requires rebuilding or repainting the popup.
    pub fn apply(&self, core: &mut RuntimeCore) -> bool {
        let mut changed = false;
        changed |= core.set_system_reduced_motion(self.reduced_motion);
        changed |= core.set_natural_scrolling(self.natural_scrolling);
        let sr_changed = core.host.system_screen_reader != self.screen_reader;
        core.set_system_screen_reader(self.screen_reader);
        changed |= sr_changed && core.system_screen_reader_read();
        core.set_a11y_expand_static_text_runs(self.a11y_expand_static_text_runs);
        let blink_changed = core.set_system_caret_blink(self.caret_blink);
        changed |= blink_changed
            && (core.focused_input().is_some() || core.caret_browsing_focused_host().is_some());
        changed |= core.set_system_double_click_interval(self.double_click_interval);
        changed |= core.set_system_contrast(self.contrast);
        changed |= core.set_system_increased_contrast(self.increased_contrast);
        changed |= core.set_system_text_scale(self.text_scale);
        changed |= core.set_system_reduced_transparency(self.reduced_transparency);
        changed |= core.set_bold_text(self.bold_text);
        changed |= core.set_button_shapes(self.button_shapes);
        changed |= core.set_differentiate_without_color(self.differentiate_without_color);
        changed |= core.set_invert_colors(self.invert_colors);
        core.set_full_keyboard_access(self.full_keyboard_access);
        if let Some(cycle) = self.hour_cycle {
            changed |= core.sync_os_hour_cycle(cycle);
        }
        changed
    }
}
