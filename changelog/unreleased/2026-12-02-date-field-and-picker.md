- **Added `DatePicker`, `DateField`, and built-in calendar popover support for `DateTimeField` in
  `rune-kit`.** `DatePicker` renders an accessible month-grid calendar (`role="grid"`,
  `role="columnheader"`, `role="gridcell"`, `aria-current="date"`) with month/year navigation,
  keyboard arrow/`PageUp`/`PageDown`/`Home`/`End`/`Enter`/`Space`/`Escape` support, `today`
  highlighting, `min`/`max` bounds, custom `is_disabled` predicates, and configurable
  `first_day_of_week` (`Weekday`). `DateField` combines segmented year/month/day keyboard entry
  (defaulting to ISO `YYYY-MM-DD`, with `DateOrder::from_locale` / `.locale(...)` support) with a
  trailing calendar button that opens `DatePicker` in a `Popover`, and
  `DateTimeField::build_with_picker` wires the same calendar popover out of the box while
  preserving entered time.
