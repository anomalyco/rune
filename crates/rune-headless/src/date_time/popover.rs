//! Pre-wired popover coordination handle ([`DatePickerPopover`]) and embedding config shared
//! between [`DateField`](super::DateField), [`DateTimeField`](super::DateTimeField), and
//! [`DatePicker`](super::DatePicker).

use std::any::Any;
use std::rc::Rc;

use rune::{El, Tx, TxHandler};

use super::bind::{LegacyCloseFn, SelectFn};
use super::calendar::DisabledDateFn;
use super::labels::DateLabels;
use super::picker::DatePicker;
use super::picker_state::DatePickerState;
use super::value::{DateValue, Weekday};
use crate::{Dismiss, OptionalLens, Placement, Popover};

/// Pre-wired popover coordination handle returned by [`DateField::build_parts`](super::DateField::build_parts)
/// and [`DateTimeField::build_parts`](super::DateTimeField::build_parts).
///
/// Lets styled wrappers (including `rune-kit` and custom design systems) mount the calendar inside
/// their own popover surface while reusing the exact keys, placement, close-and-refocus callback,
/// and pre-wired [`DatePicker`] builder.
pub struct DatePickerPopover {
    popover_key: String,
    calendar_key: String,
    picker_btn_key: String,
    label: String,
    placement: Placement,
    open: bool,
    year_navigation: bool,
    on_close: Option<TxHandler>,
    on_close_any: Option<LegacyCloseFn>,
    picker: Option<DatePicker>,
}

impl DatePickerPopover {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        popover_key: String,
        calendar_key: String,
        picker_btn_key: String,
        label: String,
        placement: Placement,
        open: bool,
        year_navigation: bool,
        on_close: Option<TxHandler>,
        on_close_any: Option<LegacyCloseFn>,
        picker: Option<DatePicker>,
    ) -> Self {
        Self {
            popover_key,
            calendar_key,
            picker_btn_key,
            label,
            placement,
            open,
            year_navigation,
            on_close,
            on_close_any,
            picker,
        }
    }

    /// Popover key (`"{prefix}-popover"`).
    pub fn popover_key(&self) -> &str {
        &self.popover_key
    }

    /// Embedded calendar key (`"{prefix}-calendar"`).
    pub fn calendar_key(&self) -> &str {
        &self.calendar_key
    }

    /// Trigger button key (`"{prefix}-picker"`).
    pub fn picker_button_key(&self) -> &str {
        &self.picker_btn_key
    }

    /// Accessible dialog label for the popover.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Preferred floating placement relative to the field.
    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// Whether the calendar popover is currently open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the embedded [`DatePicker`] shows previous/next year header buttons.
    pub fn shows_year_navigation(&self) -> bool {
        self.year_navigation
    }

    /// Shows or hides the previous/next year header buttons on the embedded [`DatePicker`]
    /// (default `true`).
    pub fn year_navigation(mut self, show: bool) -> Self {
        self.year_navigation = show;
        if let Some(picker) = self.picker.take() {
            self.picker = Some(picker.year_navigation(show));
        }
        self
    }

    /// Takes the pre-wired headless [`DatePicker`] when the popover is open.
    pub fn take_picker(&mut self) -> Option<DatePicker> {
        self.picker.take()
    }

    /// Returns the legacy `&mut dyn Any` close-and-refocus handler when bound via generic
    /// `on_edit<S>`. Prefer [`Self::close_tx_handler`], which also works with `on_edit_lens`.
    pub fn close_handler(&self) -> Option<Rc<dyn Fn(&mut (dyn Any + 'static), &mut Tx)>> {
        self.on_close_any.clone()
    }

    /// Returns the type-erased [`TxHandler`] close-and-refocus handler (`close_picker()` + focus
    /// trigger button) for both generic `on_edit<S>` and erased `on_edit_lens` bindings.
    pub fn close_tx_handler(&self) -> Option<TxHandler> {
        self.on_close.clone()
    }

    /// Builds a non-modal [`Dismiss`] wired to close the popover and return focus to the button.
    pub fn dismiss(&self, scrim_key: impl Into<String>, escape: bool) -> Option<Dismiss> {
        let close = self.on_close.clone()?;
        Some(if escape {
            Dismiss::non_modal_handler(scrim_key, close)
        } else {
            Dismiss::outside_only_handler(scrim_key, close)
        })
    }

    /// Mounts this popover using headless [`Popover`] with `trigger` and optional `content`
    /// (defaulting to the unstyled embedded [`DatePicker`] when `content` is `None`).
    pub fn build_popover(mut self, trigger: El, content: Option<El>, layer: &mut Vec<El>) -> El {
        let mut pop = Popover::new(&self.popover_key)
            .trigger(trigger)
            .label(self.label.clone())
            .placement(self.placement)
            .modal(false)
            .open(self.open);
        if let Some(close) = self.on_close.clone() {
            pop = pop.on_close_handler(close);
        }
        if self.open {
            let body = content.or_else(|| self.picker.take().map(DatePicker::build));
            if let Some(body) = body {
                pop = pop.content(body);
            }
        }
        pop.build(layer)
    }
}

/// Configuration for embedding a pre-erased [`DatePicker`] inside [`DateField`](super::DateField)
/// or [`DateTimeField`](super::DateTimeField).
pub(crate) struct DatePickerEmbed {
    pub key: String,
    pub label: Option<String>,
    pub labels: Option<DateLabels>,
    pub today: Option<DateValue>,
    pub min: Option<DateValue>,
    pub max: Option<DateValue>,
    pub first_day_of_week: Weekday,
    pub is_disabled: Option<DisabledDateFn>,
    pub year_navigation: bool,
    pub lens: Option<OptionalLens<DatePickerState>>,
    pub on_select: Option<SelectFn<DateValue>>,
    pub on_escape: Option<TxHandler>,
}
