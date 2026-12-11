//! Combined segmented local date and time field ([`DateTimeField`]), backed by
//! [`rune_headless::DateTimeField`] and styled with [`Kit::field_metrics`](crate::Kit).

use rune::{El, Tx};
use rune_headless::{DateSegment, DateTimeSegment, TimeSegment};

use super::picker::{BindPopover, style_picker_button};
use super::segment_ui::{leading_icon, section_divider, separator_el, time_separator_el};
use super::{DateTimeFieldState, DateTimeValue, SegmentedFieldChrome, impl_segmented_field_builders, segments_row};
#[cfg(test)]
use crate::{DateOrder, HourCycle};
use crate::{Kit, glyphs};

/// Combined segmented local date and time field (`role="group"` containing `role="spinbutton"`
/// date and time parts), styled with [`Kit::field_metrics`](crate::Kit).
///
/// Combines calendar date segments (`YYYY-MM-DD`, `MM/DD/YYYY`, or `DD/MM/YYYY`) and time
/// segments (`HH:MM`, optional `:SS`, optional `AM/PM`) in one cohesive control with seamless
/// `Left`/`Right` and `Tab` navigation across the date-time boundary. Attach
/// [`Self::on_date_picker_toggle`] to show a trailing calendar popover trigger button ready for a
/// calendar picker popover.
///
/// ```
/// # use rune_kit_core::{DateTimeField, DateTimeFieldState, DateTimeValue, DateValue, HourCycle, Kit, TimeValue};
/// struct App { due: DateTimeFieldState }
/// # let initial = DateTimeValue::new(DateValue::new(2026, 4, 15).unwrap(), TimeValue::hm(14, 30).unwrap());
/// # let s = App { due: DateTimeFieldState::new(Some(initial)) };
/// # let k = &Kit::neutral(true);
/// let el = DateTimeField::new(&s.due)
///     .label("Due date and time")
///     .hour_cycle(HourCycle::H12)
///     .on_edit(|s: &mut App| &mut s.due)
///     .build(k);
/// # let _ = el;
/// ```
pub struct DateTimeField {
    inner: rune_headless::DateTimeField,
    hour_cycle_set: bool,
    bind_popover: Option<BindPopover>,
    leading_icon: Option<bool>,
    chrome: SegmentedFieldChrome,
}

impl DateTimeField {
    /// Creates a combined date-time field displaying `state`. Defaults to
    /// [`crate::DateOrder::Ymd`], [`Kit::hour_cycle`] (following [`rune::Cx::system_hour_cycle`]
    /// via [`crate::KitCx::kit`]), minute precision, `allow_empty(true)`, and width `Some(260.0)`.
    pub fn new(state: &DateTimeFieldState) -> DateTimeField {
        DateTimeField {
            inner: rune_headless::DateTimeField::new(state),
            hour_cycle_set: false,
            bind_popover: None,
            leading_icon: None,
            chrome: SegmentedFieldChrome::new(260.0),
        }
    }

    impl_segmented_field_builders!(common: DateTimeValue);
    impl_segmented_field_builders!(time);
    impl_segmented_field_builders!(date_picker: DateTimeFieldState);

    /// Reports whether an attached calendar popover is currently open (`aria-expanded`).
    pub fn date_picker_open(mut self, open: bool) -> Self {
        self.inner = self.inner.date_picker_open(open);
        self
    }

    /// Names the mounted calendar popover's key for `aria-controls` on the trigger button.
    pub fn date_picker_controls(mut self, key: impl Into<String>) -> Self {
        self.inner = self.inner.date_picker_controls(key);
        self
    }

    /// Displays a trailing calendar button (`role="button"`, `aria-haspopup="dialog"`) that calls
    /// `f` when pressed, ready to open a calendar popover anchored to this field.
    pub fn on_date_picker_toggle<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.inner = self.inner.on_date_picker_toggle(f);
        self
    }

    /// Builds the combined date-time field element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        self.build_inner(k, None)
    }

    /// Builds the date-time field with a built-in [`crate::DatePicker`] calendar [`crate::Popover`]
    /// pushed into `layer` when open, updating the date while preserving entered time.
    pub fn build_with_picker(self, k: &Kit, layer: &mut Vec<El>) -> El {
        self.build_inner(k, Some(layer))
    }

    fn build_inner(self, k: &Kit, layer: Option<&mut Vec<El>>) -> El {
        let is_focused = self.inner.state_ref().is_focused();
        let state_invalid = self.inner.state_ref().is_invalid();
        let has_picker = layer.is_some() || self.inner.has_custom_picker_toggle();
        let show_leading = self.leading_icon.unwrap_or(!has_picker);
        let prep = self.chrome.prepare(k, state_invalid, has_picker);
        let shell = prep.shell;
        let look = prep.look;
        let style = prep.style;
        let height = prep.height;
        let sep_color = prep.sep_color;
        let kit_btn = k.clone();

        let base = if self.hour_cycle_set {
            self.inner
        } else {
            self.inner.hour_cycle(k.hour_cycle())
        };
        let mut inner = base
            .invalid(prep.invalid)
            .read_only(prep.read_only)
            .disabled(prep.disabled)
            .container(prep.container)
            .segments_container(segments_row(true))
            .section_divider(section_divider(k))
            .render_segment(move |seg| {
                let min_width = match seg.segment {
                    DateTimeSegment::Date(DateSegment::Year) => 36.0,
                    DateTimeSegment::Time(TimeSegment::Period) => 28.0,
                    _ => 22.0,
                };
                look.render(seg, min_width)
            })
            .render_date_separator(move |glyph| separator_el(glyph, style, sep_color))
            .render_time_separator(move |kind| time_separator_el(kind, style, sep_color))
            .render_picker_button(move |btn| style_picker_button(&kit_btn, height, btn.disabled));

        if let Some(label) = prep.label {
            inner = inner.label(label);
        }
        if let Some(desc) = prep.description {
            inner = inner.description(desc);
        }
        if show_leading {
            inner = inner.leading(leading_icon(k, &glyphs::CALENDAR, 14.0));
        }

        let (box_el, popover_spec) = inner.build_parts(layer.is_some());
        shell.finish_with_popover(k, box_el, is_focused, popover_spec, self.bind_popover, layer)
    }
}

#[cfg(test)]
#[path = "date_time_tests.rs"]
mod tests;
