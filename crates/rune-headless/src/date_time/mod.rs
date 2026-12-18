//! Headless local civil date/time primitives: validated values, proleptic Gregorian calendar grid
//! geometry, segment editing state machines, and unstyled WAI-ARIA `spinbutton`/`grid`/`gridcell`
//! builders for [`TimeField`], [`DateField`], [`DateTimeField`], and [`DatePicker`].

mod bind;
mod calendar;
mod date_field;
mod date_state;
mod dt_field;
mod dt_state;
mod keys;
mod labels;
mod machine;
mod picker;
mod picker_state;
mod popover;
mod range;
mod slots;
mod time_field;
mod time_state;
mod value;
mod wiring;

pub use calendar::{
    CalendarDay, CalendarDayState, CalendarMonth, CalendarNavAction, CalendarNavState,
    CalendarWeekdayState, MonthGrid, day_key, end_of_week, start_of_week,
};
pub use date_field::DateField;
pub use date_state::DateFieldState;
pub use dt_field::DateTimeField;
pub use dt_state::DateTimeFieldState;
pub use keys::picker_key_event;
pub use labels::{
    DateLabels, DayLabelFormatter, GridLabelFormatter, MonthTitleFormatter,
    RangeAnchorAnnouncementFormatter, RangeCellDescriptionFormatter,
    RangeCommitAnnouncementFormatter, RangeGridStatusFormatter,
};
pub use rune::locale::{DateLocaleData, DateLocaleSource, NameWidth};
pub use machine::{
    DateSegment, DateTimeSegment, PickerButtonState, SegmentEditEffect, SegmentEditEvent,
    SegmentEditPhase, SegmentState, TimeSegment, TimeSeparator, date_segments, date_time_segments,
    seg_key, step_segment_phase, time_segments,
};
pub use picker::DatePicker;
pub use picker_state::{
    DatePickerEffect, DatePickerEvent, DatePickerPhase, DatePickerState, DatePopoverPhase,
};
pub use popover::DatePickerPopover;
pub use range::{CalendarRangeState, DateRange, DateSelectionMode, RangeRole};
pub use time_field::TimeField;
pub use time_state::TimeFieldState;
pub use value::{
    DateFieldFormat, DateOrder, DateSep, DateTimeValue, DateValue, HourCycle, ParseDateTimeError,
    TimeValue, Weekday,
};

pub(crate) use slots::DEFAULT_STEP_YEAR;
pub(crate) use value::{MAX_YEAR, MIN_YEAR, SECONDS_PER_DAY};

#[cfg(test)]
#[path = "unit_tests.rs"]
mod unit_tests;

#[cfg(test)]
#[path = "widget_tests.rs"]
mod widget_tests;

#[cfg(test)]
#[path = "range_tests.rs"]
mod range_tests;

#[cfg(test)]
#[path = "picker/range_tests.rs"]
mod picker_range_tests;

#[cfg(test)]
#[path = "locale_paste_tests.rs"]
mod locale_paste_tests;

#[cfg(test)]
#[path = "locale_labels_tests.rs"]
mod locale_labels_tests;

#[cfg(test)]
#[path = "draft_paste_tests.rs"]
mod draft_paste_tests;
