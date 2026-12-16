//! Segmented civil date input ([`DateField`]) with an attached [`DatePicker`](super::DatePicker)
//! [`Popover`](crate::Popover), backed by [`rune_headless::DateField`].

use rune::El;
use rune_headless::DateSegment;

use crate::controls::time_field::picker::{BindPopover, PickerButtonTokens, style_picker_button};
use crate::controls::time_field::segment_ui::{leading_icon, separator_el};
use crate::controls::time_field::{SegmentedFieldChrome, impl_segmented_field_builders, segments_row};
use crate::{DateFieldState, DateValue, Kit, glyphs};

/// Segmented local civil date field (`role="group"` containing `role="spinbutton"` year, month,
/// and day parts) paired with a trailing calendar button that opens a
/// [`DatePicker`](super::DatePicker) inside a [`Popover`](crate::Popover).
///
/// Defaults to ISO `YYYY-MM-DD` ([`crate::DateOrder::Ymd`]) to avoid `MM/DD` vs `DD/MM` ambiguity;
/// pass [`Self::date_order`] or [`Self::locale`] to switch formats.
///
/// ```
/// # use rune_kit_core::{DateField, DateFieldState, DateValue, Kit};
/// struct App { due: DateFieldState }
/// # let s = App { due: DateFieldState::new(DateValue::new(2026, 4, 15)) };
/// # let k = &Kit::neutral(true);
/// # let mut layer = Vec::new();
/// let el = DateField::new(&s.due)
///     .label("Due date")
///     .on_edit(|s: &mut App| &mut s.due)
///     .build(k, &mut layer);
/// # let _ = el;
/// ```
pub struct DateField {
    inner: rune_headless::DateField,
    bind_popover: Option<BindPopover>,
    leading_icon: Option<bool>,
    chrome: SegmentedFieldChrome,
}

impl DateField {
    /// Creates a date field displaying `state`. Defaults to [`crate::DateOrder::Ymd`]
    /// (`YYYY-MM-DD`), `allow_empty(true)`, `show_picker(true)`, [`crate::Placement::BottomStart`],
    /// and width `Some(164.0)`.
    pub fn new(state: &DateFieldState) -> DateField {
        DateField {
            inner: rune_headless::DateField::new(state),
            bind_popover: None,
            leading_icon: None,
            chrome: SegmentedFieldChrome::new(164.0),
        }
    }

    impl_segmented_field_builders!(common: DateValue);
    impl_segmented_field_builders!(date_picker: DateFieldState);

    /// Shows or hides the trailing calendar popover button (default `true`).
    pub fn show_picker(mut self, show: bool) -> Self {
        self.inner = self.inner.show_picker(show);
        self
    }

    /// Builds the date field element and pushes its calendar [`Popover`](crate::Popover) into
    /// `layer` when open.
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
        let is_focused = self.inner.state_ref().is_focused();
        let state_invalid = self.inner.state_ref().is_invalid();
        let show_picker = self.inner.shows_picker();
        let show_leading = self.leading_icon.unwrap_or(!show_picker);
        let prep = self.chrome.prepare(k, state_invalid, show_picker);
        let shell = prep.shell;
        let look = prep.look;
        let style = prep.style;
        let sep_color = prep.sep_color;
        let btn_tokens = PickerButtonTokens::from_kit(k, prep.height);

        let mut inner = self
            .inner
            .invalid(prep.invalid)
            .read_only(prep.read_only)
            .disabled(prep.disabled)
            .container(prep.container)
            .segments_container(segments_row(true))
            .render_segment(move |seg| {
                let min_width = if seg.segment == DateSegment::Year { 36.0 } else { 22.0 };
                look.render(seg, min_width)
            })
            .render_separator_str(move |glyph| separator_el(glyph, style, sep_color))
            .render_picker_button(move |btn| style_picker_button(btn_tokens, btn.disabled));

        if let Some(label) = prep.label {
            inner = inner.label(label);
        }
        if let Some(desc) = prep.description {
            inner = inner.description(desc);
        }
        if show_leading {
            inner = inner.leading(leading_icon(k, &glyphs::CALENDAR, 14.0));
        }

        let (box_el, popover_spec) = inner.build_parts();
        shell.finish_with_popover(k, box_el, is_focused, popover_spec, self.bind_popover, Some(layer))
    }
}

#[cfg(test)]
#[path = "field_tests.rs"]
mod tests;
