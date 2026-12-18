//! Inclusive date ranges ([`DateRange`]), cell role classification ([`RangeRole`]), and two-step
//! anchor/preview/commit selection state ([`CalendarRangeState`]) for [`DatePicker`](super::DatePicker).

use std::borrow::Cow;
use std::fmt;
use std::ops::RangeInclusive;

use super::labels::{DEFAULT_RANGE_CANCELLED, DateLabels, default_range_cell_description};
use super::value::DateValue;

const fn is_after(a: DateValue, b: DateValue) -> bool {
    if a.year() != b.year() {
        a.year() > b.year()
    } else if a.month() != b.month() {
        a.month() > b.month()
    } else {
        a.day() > b.day()
    }
}

/// Selection mode for [`DatePickerState`](super::DatePickerState) and [`DatePicker`](super::DatePicker).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DateSelectionMode {
    /// Single-date selection (the default).
    #[default]
    Single,
    /// Two-pick inclusive range selection (`DateRange { start, end }`) with live hover and
    /// keyboard-focus preview.
    Range,
}

/// Position of a calendar day cell within a committed or previewed [`DateRange`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RangeRole {
    /// Outside any active range (and always used in single-date mode).
    #[default]
    None,
    /// First day of a multi-day range (`start < end`).
    Start,
    /// Interior day strictly between `start` and `end`.
    Middle,
    /// Last day of a multi-day range (`start < end`).
    End,
    /// Both start and end of a single-day range (`start == end`).
    Single,
}

impl RangeRole {
    /// Whether this cell belongs to the active (committed or previewed) range.
    pub const fn is_in_range(self) -> bool {
        !matches!(self, RangeRole::None)
    }

    /// Whether this cell is a range boundary (`Start`, `End`, or `Single`).
    pub const fn is_endpoint(self) -> bool {
        matches!(self, RangeRole::Start | RangeRole::End | RangeRole::Single)
    }

    /// Whether this cell starts the range (`Start` or `Single`).
    pub const fn is_start(self) -> bool {
        matches!(self, RangeRole::Start | RangeRole::Single)
    }

    /// Whether this cell ends the range (`End` or `Single`).
    pub const fn is_end(self) -> bool {
        matches!(self, RangeRole::End | RangeRole::Single)
    }
}

/// Normalized inclusive civil date range (`start <= end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateRange {
    /// Inclusive start date (`start <= end`).
    pub start: DateValue,
    /// Inclusive end date (`end >= start`).
    pub end: DateValue,
}

impl DateRange {
    /// Creates a normalized inclusive range from any two dates, swapping them if `a > b` so
    /// `start <= end` always holds.
    pub const fn new(a: DateValue, b: DateValue) -> DateRange {
        if is_after(a, b) {
            DateRange { start: b, end: a }
        } else {
            DateRange { start: a, end: b }
        }
    }

    /// Creates a single-day range where `start == end == date`.
    pub const fn single(date: DateValue) -> DateRange {
        DateRange { start: date, end: date }
    }

    /// Returns a normalized copy with `start <= end`.
    pub const fn normalized(self) -> DateRange {
        DateRange::new(self.start, self.end)
    }

    /// Whether this range spans exactly one day (`start == end`).
    pub const fn is_single(self) -> bool {
        self.start.year() == self.end.year()
            && self.start.month() == self.end.month()
            && self.start.day() == self.end.day()
    }

    /// Whether `date` falls within `start..=end` (inclusive).
    pub fn contains(self, date: DateValue) -> bool {
        let n = self.normalized();
        date >= n.start && date <= n.end
    }

    /// Classifies `date`'s position within this range (`None`, `Start`, `Middle`, `End`, or `Single`).
    pub fn role(self, date: DateValue) -> RangeRole {
        let n = self.normalized();
        if date < n.start || date > n.end {
            RangeRole::None
        } else if n.start == n.end {
            RangeRole::Single
        } else if date == n.start {
            RangeRole::Start
        } else if date == n.end {
            RangeRole::End
        } else {
            RangeRole::Middle
        }
    }

    /// Number of inclusive calendar days in this range (`1` for a single-day range).
    pub const fn len_days(self) -> u32 {
        let n = self.normalized();
        (n.start.days_until(n.end) + 1) as u32
    }

    /// Converts this range to a `std::ops::RangeInclusive<DateValue>`.
    pub fn into_inclusive(self) -> RangeInclusive<DateValue> {
        let n = self.normalized();
        n.start..=n.end
    }
}

impl fmt::Display for DateRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.normalized();
        write!(f, "{}..={}", n.start, n.end)
    }
}

/// Two-step date-range selection state tracking the committed [`DateRange`], any in-progress
/// first-pick anchor, and the live hover/focus preview endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalendarRangeState {
    committed: Option<DateRange>,
    anchor: Option<DateValue>,
    hovered: Option<DateValue>,
    preview_focus: Option<DateValue>,
}

impl CalendarRangeState {
    /// Creates range selection state initialized with an optional committed `selected` range
    /// (normalized so `start <= end`).
    pub const fn new(selected: Option<DateRange>) -> CalendarRangeState {
        let committed = match selected {
            Some(r) => Some(r.normalized()),
            None => None,
        };
        CalendarRangeState {
            committed,
            anchor: None,
            hovered: None,
            preview_focus: None,
        }
    }

    /// The last committed inclusive [`DateRange`], if any.
    pub const fn selected(&self) -> Option<DateRange> {
        self.committed
    }

    /// The first-pick anchor date while awaiting the second pick, if selecting.
    pub const fn anchor(&self) -> Option<DateValue> {
        self.anchor
    }

    /// Currently hovered enabled day cell, if any.
    pub const fn hovered(&self) -> Option<DateValue> {
        self.hovered
    }

    /// Currently focused preview target while selecting via keyboard, if any.
    pub const fn preview_focus(&self) -> Option<DateValue> {
        self.preview_focus
    }

    /// `true` after the first pick anchors a start date and before the second pick commits.
    pub const fn is_selecting(&self) -> bool {
        self.anchor.is_some()
    }

    /// Candidate range previewed while awaiting the second pick (`min(anchor, target)..=max(anchor, target)`).
    ///
    /// Returns `None` when no first-pick anchor is active.
    pub fn preview_range(&self) -> Option<DateRange> {
        let anchor = self.anchor?;
        let target = self.hovered.or(self.preview_focus).unwrap_or(anchor);
        Some(DateRange::new(anchor, target))
    }

    /// The range currently displayed by the calendar: the live [`Self::preview_range`] while
    /// selecting, otherwise the committed [`Self::selected`] range.
    pub fn active_range(&self) -> Option<DateRange> {
        self.preview_range().or(self.committed)
    }

    /// Classifies `date` into `(RangeRole, is_preview)` for rendering day cells.
    ///
    /// `is_preview` is `true` only for days inside an in-progress preview range before the second
    /// pick commits.
    pub fn day_role(&self, date: DateValue) -> (RangeRole, bool) {
        if let Some(preview) = self.preview_range() {
            let role = preview.role(date);
            (role, role.is_in_range())
        } else if let Some(committed) = self.committed {
            (committed.role(date), false)
        } else {
            (RangeRole::None, false)
        }
    }

    /// Whether `date` should report `aria-selected="true"`: the pending anchor while selecting, or
    /// every day within the committed range once committed.
    pub fn is_selected(&self, date: DateValue) -> bool {
        if let Some(anchor) = self.anchor {
            date == anchor
        } else if let Some(committed) = self.committed {
            committed.contains(date)
        } else {
            false
        }
    }

    /// Programmatically replaces the committed range and clears any pending anchor or preview.
    pub fn set_selected(&mut self, range: Option<DateRange>) {
        self.committed = range.map(DateRange::normalized);
        self.anchor = None;
        self.preview_focus = None;
        self.hovered = None;
    }

    /// Begins a new range selection anchored at `date`.
    pub fn start_anchor(&mut self, date: DateValue) {
        self.anchor = Some(date);
        self.preview_focus = Some(date);
        self.hovered = None;
    }

    /// Completes the active selection with `date`, normalizing `start <= end`, and stores it as
    /// the committed range.
    pub fn commit_with(&mut self, date: DateValue) -> DateRange {
        let anchor = self.anchor.take().unwrap_or(date);
        let range = DateRange::new(anchor, date);
        self.committed = Some(range);
        self.preview_focus = None;
        self.hovered = None;
        range
    }

    /// Performs one two-step pick on `date`: first pick anchors `start` and returns `None`; second
    /// pick normalizes and commits `Some(DateRange { start, end })`.
    pub fn pick(&mut self, date: DateValue) -> Option<DateRange> {
        if self.anchor.is_none() {
            self.start_anchor(date);
            None
        } else {
            Some(self.commit_with(date))
        }
    }

    /// Cancels an in-progress anchor (leaving any previously committed range intact). Returns
    /// `true` if an anchor was active and cancelled.
    pub fn cancel_anchor(&mut self) -> bool {
        if self.anchor.take().is_some() {
            self.preview_focus = None;
            self.hovered = None;
            true
        } else {
            false
        }
    }

    /// Clears any in-progress anchor and transient preview without changing the committed range.
    pub fn clear_anchor(&mut self) {
        self.anchor = None;
        self.preview_focus = None;
        self.hovered = None;
    }

    /// Updates the pointer-hovered date used for range preview.
    pub fn set_hovered(&mut self, date: Option<DateValue>) {
        self.hovered = date;
    }

    /// Clears the hovered date if it matches `date`.
    pub fn clear_hovered(&mut self, date: DateValue) {
        if self.hovered == Some(date) {
            self.hovered = None;
        }
    }

    /// Updates the keyboard-focus preview endpoint while an anchor is active, clearing any stale
    /// pointer hover target so keyboard navigation updates the preview immediately.
    pub fn set_preview_focus(&mut self, date: Option<DateValue>) {
        if self.anchor.is_some() {
            self.preview_focus = date;
            self.hovered = None;
        }
    }

    /// Clears transient hover and keyboard preview endpoints without changing the committed range
    /// or anchor.
    pub fn clear_preview(&mut self) {
        self.hovered = None;
        self.preview_focus = None;
    }
}

pub(crate) fn range_grid_status(
    range: &CalendarRangeState,
    labels: Option<&DateLabels>,
) -> Option<String> {
    if let Some(l) = labels {
        return l.range_grid_status(range);
    }
    if let Some(anchor) = range.anchor() {
        Some(format!("Range start {}, select end date", anchor.full_label()))
    } else if let Some(committed) = range.selected() {
        if committed.is_single() {
            Some(format!("Selected range {}", committed.start.full_label()))
        } else {
            Some(format!(
                "Selected range {} to {}",
                committed.start.full_label(),
                committed.end.full_label(),
            ))
        }
    } else {
        None
    }
}

pub(crate) fn range_cell_description(
    role: RangeRole,
    preview: bool,
    labels: Option<&DateLabels>,
) -> Option<Cow<'_, str>> {
    if let Some(l) = labels {
        return l.range_cell_description(role, preview);
    }
    default_range_cell_description(role, preview).map(Cow::Borrowed)
}

pub(crate) fn range_anchor_announcement(anchor: DateValue, labels: Option<&DateLabels>) -> String {
    if let Some(l) = labels {
        return l.range_anchor_announcement(anchor);
    }
    format!("Range start {}. Select end date.", anchor.full_label())
}

pub(crate) fn range_commit_announcement(range: DateRange, labels: Option<&DateLabels>) -> String {
    if let Some(l) = labels {
        return l.range_commit_announcement(range);
    }
    if range.is_single() {
        format!("Selected range {}", range.start.full_label())
    } else {
        format!("Selected range {} to {}", range.start.full_label(), range.end.full_label())
    }
}

pub(crate) fn range_cancelled_announcement(labels: Option<&DateLabels>) -> &str {
    labels.map_or(DEFAULT_RANGE_CANCELLED, DateLabels::range_cancelled_label)
}
