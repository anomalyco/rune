//! Localizable range-selection accessibility descriptions and live-region announcements on
//! [`DateLabels`].

use std::borrow::Cow;
use std::fmt;
use std::rc::Rc;

use super::DateLabels;
use crate::date_time::range::{CalendarRangeState, DateRange, RangeRole};
use crate::date_time::value::DateValue;

/// Default live-region announcement when `Escape` cancels an in-progress range anchor.
pub(crate) const DEFAULT_RANGE_CANCELLED: &str = "Cancelled range selection";

/// Formatter producing the accessible grid description while selecting or displaying a date range.
pub type RangeGridStatusFormatter = Rc<dyn Fn(&CalendarRangeState, &DateLabels) -> Option<String>>;

/// Formatter producing the accessible description for a calendar day cell in range mode.
pub type RangeCellDescriptionFormatter = Rc<dyn Fn(RangeRole, bool, &DateLabels) -> Option<String>>;

/// Formatter producing the polite announcement when a first-pick range anchor is placed.
pub type RangeAnchorAnnouncementFormatter = Rc<dyn Fn(DateValue, &DateLabels) -> String>;

/// Formatter producing the polite announcement when a date range is committed.
pub type RangeCommitAnnouncementFormatter = Rc<dyn Fn(DateRange, &DateLabels) -> String>;

#[derive(Clone, Default)]
pub(super) struct RangeLabels {
    start: Option<Cow<'static, str>>,
    middle: Option<Cow<'static, str>>,
    end: Option<Cow<'static, str>>,
    single: Option<Cow<'static, str>>,
    start_preview: Option<Cow<'static, str>>,
    middle_preview: Option<Cow<'static, str>>,
    end_preview: Option<Cow<'static, str>>,
    single_preview: Option<Cow<'static, str>>,
    cancelled: Option<Cow<'static, str>>,
    anchor_status_pattern: Option<Cow<'static, str>>,
    selected_pattern: Option<Cow<'static, str>>,
    selected_single_pattern: Option<Cow<'static, str>>,
    anchor_announcement_pattern: Option<Cow<'static, str>>,
    commit_pattern: Option<Cow<'static, str>>,
    commit_single_pattern: Option<Cow<'static, str>>,
    format_grid_status: Option<RangeGridStatusFormatter>,
    format_cell_description: Option<RangeCellDescriptionFormatter>,
    format_anchor_announcement: Option<RangeAnchorAnnouncementFormatter>,
    format_commit_announcement: Option<RangeCommitAnnouncementFormatter>,
}

impl fmt::Debug for RangeLabels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RangeLabels")
            .field("start", &self.start)
            .field("middle", &self.middle)
            .field("end", &self.end)
            .field("single", &self.single)
            .field("start_preview", &self.start_preview)
            .field("middle_preview", &self.middle_preview)
            .field("end_preview", &self.end_preview)
            .field("single_preview", &self.single_preview)
            .field("cancelled", &self.cancelled)
            .field("anchor_status_pattern", &self.anchor_status_pattern)
            .field("selected_pattern", &self.selected_pattern)
            .field("selected_single_pattern", &self.selected_single_pattern)
            .field("anchor_announcement_pattern", &self.anchor_announcement_pattern)
            .field("commit_pattern", &self.commit_pattern)
            .field("commit_single_pattern", &self.commit_single_pattern)
            .field("format_grid_status", &self.format_grid_status.as_ref().map(|_| ".."))
            .field("format_cell_description", &self.format_cell_description.as_ref().map(|_| ".."))
            .field(
                "format_anchor_announcement",
                &self.format_anchor_announcement.as_ref().map(|_| ".."),
            )
            .field(
                "format_commit_announcement",
                &self.format_commit_announcement.as_ref().map(|_| ".."),
            )
            .finish()
    }
}

pub(crate) fn default_range_cell_description(role: RangeRole, preview: bool) -> Option<&'static str> {
    match (role, preview) {
        (RangeRole::None, _) => None,
        (RangeRole::Start, false) => Some("Range start"),
        (RangeRole::Middle, false) => Some("In selected range"),
        (RangeRole::End, false) => Some("Range end"),
        (RangeRole::Single, false) => Some("Range start and end"),
        (RangeRole::Start, true) => Some("Range start preview"),
        (RangeRole::Middle, true) => Some("In range preview"),
        (RangeRole::End, true) => Some("Range end preview"),
        (RangeRole::Single, true) => Some("Range start"),
    }
}

fn format_one(pattern: Option<&str>, default_prefix: &str, default_suffix: &str, day: &str) -> String {
    match pattern {
        Some(pat) => pat.replace("{start}", day),
        None => format!("{default_prefix}{day}{default_suffix}"),
    }
}

fn format_two(pattern: Option<&str>, start: &str, end: &str) -> String {
    match pattern {
        Some(pat) => pat.replace("{start}", start).replace("{end}", end),
        None => format!("Selected range {start} to {end}"),
    }
}

impl DateLabels {
    fn range_mut(&mut self) -> &mut RangeLabels {
        self.range.get_or_insert_with(Default::default)
    }

    /// Accessible description for a committed range-start day cell (default `"Range start"`).
    pub fn range_start(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().start = Some(label.into());
        self
    }

    /// Accessible description for a committed interior day cell (default `"In selected range"`).
    pub fn range_middle(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().middle = Some(label.into());
        self
    }

    /// Accessible description for a committed range-end day cell (default `"Range end"`).
    pub fn range_end(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().end = Some(label.into());
        self
    }

    /// Accessible description for a committed single-day range cell (default `"Range start and end"`).
    pub fn range_single(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().single = Some(label.into());
        self
    }

    /// Accessible description for a previewed range-start cell (default `"Range start preview"`).
    pub fn range_start_preview(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().start_preview = Some(label.into());
        self
    }

    /// Accessible description for a previewed interior cell (default `"In range preview"`).
    pub fn range_middle_preview(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().middle_preview = Some(label.into());
        self
    }

    /// Accessible description for a previewed range-end cell (default `"Range end preview"`).
    pub fn range_end_preview(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().end_preview = Some(label.into());
        self
    }

    /// Accessible description for a previewed single-day anchor cell (default `"Range start"`).
    pub fn range_single_preview(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().single_preview = Some(label.into());
        self
    }

    /// Polite announcement emitted when `Escape` cancels an in-progress range anchor
    /// (default `"Cancelled range selection"`).
    pub fn range_cancelled(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().cancelled = Some(label.into());
        self
    }

    /// Template for the grid status description while a range anchor is pending; supports `{start}`
    /// (default `"Range start {start}, select end date"`).
    pub fn range_anchor_status_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().anchor_status_pattern = Some(pattern.into());
        self
    }

    /// Template for the grid status description when a multi-day range is selected; supports
    /// `{start}` and `{end}` (default `"Selected range {start} to {end}"`).
    pub fn range_selected_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().selected_pattern = Some(pattern.into());
        self
    }

    /// Template for the grid status description when a single-day range is selected; supports
    /// `{start}` (default `"Selected range {start}"`).
    pub fn range_selected_single_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().selected_single_pattern = Some(pattern.into());
        self
    }

    /// Template for the polite announcement emitted when a range anchor is placed; supports
    /// `{start}` (default `"Range start {start}. Select end date."`).
    pub fn range_anchor_announcement_pattern(
        mut self,
        pattern: impl Into<Cow<'static, str>>,
    ) -> Self {
        self.range_mut().anchor_announcement_pattern = Some(pattern.into());
        self
    }

    /// Template for the polite announcement emitted when a multi-day range is committed; supports
    /// `{start}` and `{end}`. Falls back to [`Self::range_selected_pattern`] when unset.
    pub fn range_commit_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().commit_pattern = Some(pattern.into());
        self
    }

    /// Template for the polite announcement emitted when a single-day range is committed; supports
    /// `{start}`. Falls back to [`Self::range_selected_single_pattern`] when unset.
    pub fn range_commit_single_pattern(mut self, pattern: impl Into<Cow<'static, str>>) -> Self {
        self.range_mut().commit_single_pattern = Some(pattern.into());
        self
    }

    /// Supplies a custom formatter for the range calendar grid's accessible status description.
    pub fn format_range_grid_status(
        mut self,
        f: impl Fn(&CalendarRangeState, &DateLabels) -> Option<String> + 'static,
    ) -> Self {
        self.range_mut().format_grid_status = Some(Rc::new(f));
        self
    }

    /// Supplies a custom formatter for a range-mode calendar day cell's accessible description.
    pub fn format_range_cell_description(
        mut self,
        f: impl Fn(RangeRole, bool, &DateLabels) -> Option<String> + 'static,
    ) -> Self {
        self.range_mut().format_cell_description = Some(Rc::new(f));
        self
    }

    /// Supplies a custom formatter for the polite announcement emitted on range anchor placement.
    pub fn format_range_anchor_announcement(
        mut self,
        f: impl Fn(DateValue, &DateLabels) -> String + 'static,
    ) -> Self {
        self.range_mut().format_anchor_announcement = Some(Rc::new(f));
        self
    }

    /// Supplies a custom formatter for the polite announcement emitted on range commit.
    pub fn format_range_commit_announcement(
        mut self,
        f: impl Fn(DateRange, &DateLabels) -> String + 'static,
    ) -> Self {
        self.range_mut().format_commit_announcement = Some(Rc::new(f));
        self
    }

    /// Announcement text emitted when `Escape` cancels an in-progress range anchor.
    pub fn range_cancelled_label(&self) -> &str {
        self.range
            .as_deref()
            .and_then(|r| r.cancelled.as_deref())
            .unwrap_or(DEFAULT_RANGE_CANCELLED)
    }

    /// Formats the accessible description for a range-mode day cell with `role` and `preview`.
    pub fn range_cell_description(&self, role: RangeRole, preview: bool) -> Option<Cow<'_, str>> {
        if let Some(r) = self.range.as_deref() {
            if let Some(f) = &r.format_cell_description {
                return f(role, preview, self).map(Cow::Owned);
            }
            let custom = match (role, preview) {
                (RangeRole::None, _) => return None,
                (RangeRole::Start, false) => r.start.as_deref(),
                (RangeRole::Middle, false) => r.middle.as_deref(),
                (RangeRole::End, false) => r.end.as_deref(),
                (RangeRole::Single, false) => r.single.as_deref(),
                (RangeRole::Start, true) => r.start_preview.as_deref(),
                (RangeRole::Middle, true) => r.middle_preview.as_deref(),
                (RangeRole::End, true) => r.end_preview.as_deref(),
                (RangeRole::Single, true) => r.single_preview.as_deref(),
            };
            if let Some(text) = custom {
                return Some(Cow::Borrowed(text));
            }
        }
        default_range_cell_description(role, preview).map(Cow::Borrowed)
    }

    /// Formats the accessible grid status description for `range`.
    pub fn range_grid_status(&self, range: &CalendarRangeState) -> Option<String> {
        let r = self.range.as_deref();
        if let Some(f) = r.and_then(|r| r.format_grid_status.as_ref()) {
            return f(range, self);
        }
        if let Some(anchor) = range.anchor() {
            let day = self.day_label(anchor);
            Some(format_one(
                r.and_then(|r| r.anchor_status_pattern.as_deref()),
                "Range start ",
                ", select end date",
                &day,
            ))
        } else if let Some(committed) = range.selected() {
            let start = self.day_label(committed.start);
            if committed.is_single() {
                Some(format_one(
                    r.and_then(|r| r.selected_single_pattern.as_deref()),
                    "Selected range ",
                    "",
                    &start,
                ))
            } else {
                let end = self.day_label(committed.end);
                Some(format_two(r.and_then(|r| r.selected_pattern.as_deref()), &start, &end))
            }
        } else {
            None
        }
    }

    /// Formats the polite announcement emitted when `anchor` starts a range selection.
    pub fn range_anchor_announcement(&self, anchor: DateValue) -> String {
        let r = self.range.as_deref();
        if let Some(f) = r.and_then(|r| r.format_anchor_announcement.as_ref()) {
            return f(anchor, self);
        }
        let day = self.day_label(anchor);
        format_one(
            r.and_then(|r| r.anchor_announcement_pattern.as_deref()),
            "Range start ",
            ". Select end date.",
            &day,
        )
    }

    /// Formats the polite announcement emitted when `range` is committed.
    pub fn range_commit_announcement(&self, range: DateRange) -> String {
        let r = self.range.as_deref();
        if let Some(f) = r.and_then(|r| r.format_commit_announcement.as_ref()) {
            return f(range, self);
        }
        let start = self.day_label(range.start);
        if range.is_single() {
            let pat = r.and_then(|r| {
                r.commit_single_pattern.as_deref().or(r.selected_single_pattern.as_deref())
            });
            format_one(pat, "Selected range ", "", &start)
        } else {
            let end = self.day_label(range.end);
            let pat = r.and_then(|r| r.commit_pattern.as_deref().or(r.selected_pattern.as_deref()));
            format_two(pat, &start, &end)
        }
    }
}
