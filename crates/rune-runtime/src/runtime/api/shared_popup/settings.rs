//! System and accessibility preference snapshots mirrored from a parent window's [`RuntimeCore`]
//! onto its `PopupHost` popups so popups see the same settings on open and follow live changes.

use std::rc::Rc;

use crate::runtime::RuntimeCore;

/// Snapshot of host/OS system and accessibility preferences on a parent window's [`RuntimeCore`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct SharedPopupSystemSettings {
    pub system_dark: bool,
    pub system_reduced_motion: bool,
    pub natural_scrolling: Option<bool>,
    pub system_screen_reader: bool,
    pub a11y_expand_static_text_runs: bool,
    pub system_caret_blink: Option<crate::platform::caret_blink::CaretBlinkTiming>,
    pub double_click_interval: f64,
    pub system_contrast: Option<crate::SystemContrast>,
    pub system_increased_contrast: bool,
    pub system_text_scale: f32,
    pub system_reduced_transparency: bool,
    pub bold_text: bool,
    pub button_shapes: bool,
    pub differentiate_without_color: bool,
    pub invert_colors: bool,
    pub full_keyboard_access: bool,
    pub tab_visits_controls: bool,
    pub system_accent: crate::SystemAccent,
    pub system_scroll_bars: rune_core::system_prefs::SystemScrollBars,
    pub system_hour_cycle: Option<crate::HourCycle>,
    pub system_hour_cycle_override: bool,
    pub system_languages: Option<Rc<[String]>>,
    pub system_languages_override: bool,
    pub primary_pointer: crate::runtime::cx::PrimaryPointer,
    pub system_keyboard_cues: bool,
}

impl Default for SharedPopupSystemSettings {
    fn default() -> Self {
        Self {
            system_dark: true,
            system_reduced_motion: false,
            natural_scrolling: None,
            system_screen_reader: false,
            a11y_expand_static_text_runs: true,
            system_caret_blink: Some(crate::platform::caret_blink::CaretBlinkTiming::DEFAULT),
            double_click_interval: 0.5,
            system_contrast: None,
            system_increased_contrast: false,
            system_text_scale: 1.0,
            system_reduced_transparency: false,
            bold_text: false,
            button_shapes: false,
            differentiate_without_color: false,
            invert_colors: false,
            full_keyboard_access: true,
            tab_visits_controls: false,
            system_accent: crate::SystemAccent::DEFAULT,
            system_scroll_bars: rune_core::system_prefs::SystemScrollBars::DEFAULT,
            system_hour_cycle: None,
            system_hour_cycle_override: false,
            system_languages: None,
            system_languages_override: false,
            primary_pointer: crate::runtime::cx::PrimaryPointer::Hover,
            system_keyboard_cues: false,
        }
    }
}

impl RuntimeCore {
    /// Captures the parent window's current system and accessibility preferences for `PopupHost`.
    #[doc(hidden)]
    pub fn snapshot_shared_popup_system_settings(&self) -> SharedPopupSystemSettings {
        SharedPopupSystemSettings {
            system_dark: self.env.system_dark,
            system_reduced_motion: self.host.system_reduced_motion,
            natural_scrolling: self.host.natural_scrolling,
            system_screen_reader: self.host.system_screen_reader,
            a11y_expand_static_text_runs: self.host.a11y_expand_static_text_runs,
            system_caret_blink: self.host.system_caret_blink,
            double_click_interval: self.double_click_interval,
            system_contrast: self.host.system_contrast,
            system_increased_contrast: self.host.system_increased_contrast,
            system_text_scale: self.host.system_text_scale,
            system_reduced_transparency: self.host.system_reduced_transparency,
            bold_text: self.host.system_bold_text,
            button_shapes: self.host.system_button_shapes,
            differentiate_without_color: self.host.system_differentiate_without_color,
            invert_colors: self.host.system_invert_colors,
            full_keyboard_access: self.kbd.full_keyboard_access,
            tab_visits_controls: self.kbd.tab_visits_controls,
            system_accent: self.host.system_accent,
            system_scroll_bars: self.host.scroll_bars.state,
            system_hour_cycle: self.host.system_hour_cycle,
            system_hour_cycle_override: self.host.system_hour_cycle_override,
            system_languages: self.host.system_languages.clone(),
            system_languages_override: self.host.system_languages_override,
            primary_pointer: self.host.primary_pointer,
            system_keyboard_cues: self.kbd.access_keys.system_always_show,
        }
    }

    /// Applies parent-window system and accessibility preferences (other than `system_dark`, which
    /// `PopupHost::set_system_dark` owns alongside `PopupContent::last_dark`) onto this popup
    /// `RuntimeCore`. Returns `true` when any applied setting dirtied the view or active caret.
    #[doc(hidden)]
    pub fn apply_shared_popup_system_settings(
        &mut self,
        settings: &SharedPopupSystemSettings,
    ) -> bool {
        let mut changed = false;
        changed |= self.set_system_reduced_motion(settings.system_reduced_motion);
        changed |= self.set_natural_scrolling(settings.natural_scrolling);
        if self.host.system_screen_reader != settings.system_screen_reader {
            self.set_system_screen_reader(settings.system_screen_reader);
            if self.system_screen_reader_read() {
                changed = true;
            }
        }
        self.set_a11y_expand_static_text_runs(settings.a11y_expand_static_text_runs);
        if self.set_system_caret_blink(settings.system_caret_blink)
            && (self.focused_input().is_some() || self.caret_browsing_focused_host().is_some())
        {
            changed = true;
        }
        changed |= self.set_system_double_click_interval(settings.double_click_interval);
        changed |= self.set_system_contrast(settings.system_contrast);
        changed |= self.set_system_increased_contrast(settings.system_increased_contrast);
        changed |= self.set_system_text_scale(settings.system_text_scale);
        changed |= self.set_system_reduced_transparency(settings.system_reduced_transparency);
        changed |= self.set_bold_text(settings.bold_text);
        changed |= self.set_button_shapes(settings.button_shapes);
        changed |= self.set_differentiate_without_color(settings.differentiate_without_color);
        changed |= self.set_invert_colors(settings.invert_colors);
        self.set_full_keyboard_access(settings.full_keyboard_access);
        self.set_tab_visits_controls(settings.tab_visits_controls);
        if self.host.set_system_accent(settings.system_accent) {
            self.commit.dirty = true;
            changed = true;
        }
        if self.host.set_system_scroll_bars_state(settings.system_scroll_bars) {
            self.commit.dirty = true;
            changed = true;
        }
        if let Some(cycle) = settings.system_hour_cycle {
            if settings.system_hour_cycle_override {
                changed |= self.set_system_hour_cycle(cycle);
            } else {
                self.host.system_hour_cycle_override = false;
                if self.host.set_os_hour_cycle(cycle) {
                    self.commit.dirty = true;
                    changed = true;
                }
            }
        } else if self.host.system_hour_cycle.is_some() || self.host.system_hour_cycle_override {
            self.host.system_hour_cycle = None;
            self.host.system_hour_cycle_override = false;
            self.host.languages_gen = self.host.languages_gen.wrapping_add(1);
            self.commit.dirty = true;
            changed = true;
        }
        if self.host.system_languages.as_deref() != settings.system_languages.as_deref()
            || self.host.system_languages_override != settings.system_languages_override
        {
            let vis_changed =
                self.host.system_languages.as_deref() != settings.system_languages.as_deref();
            self.host.system_languages = settings.system_languages.clone();
            self.host.system_languages_override = settings.system_languages_override;
            if vis_changed {
                self.host.languages_gen = self.host.languages_gen.wrapping_add(1);
                self.commit.dirty = true;
                changed = true;
            }
        }
        if self.host.set_primary_pointer(settings.primary_pointer) && self.host.primary_pointer_read
        {
            self.commit.dirty = true;
            changed = true;
        }
        if self.kbd.access_keys.set_system_always_show(settings.system_keyboard_cues) {
            self.commit.dirty = true;
            changed = true;
        }
        changed
    }
}
