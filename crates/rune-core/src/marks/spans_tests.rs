use std::time::Duration;

use super::super::{marks, notes, test_scope};
use super::*;

const SLOTS: &[(&str, &str)] = &[
    ("test.wake.1.begin", "test.wake.1.end"),
    ("test.wake.2.begin", "test.wake.2.end"),
];

#[test]
fn off_by_default_records_nothing() {
    let _scope = test_scope();
    assert!(!spans_on());
    let begin = span_start();
    assert!(begin.is_none(), "an off span must not read the clock");
    span_end(begin, ("test.step.begin", "test.step.end"));
    span_note("test.step", "installed");
    first_input("key");
    assert_eq!(next_span(SLOTS), None);
    assert!(marks().is_empty());
    assert!(notes().is_empty());
}

#[test]
fn on_records_begin_end_pair_and_note() {
    let _scope = test_scope();
    record_spans();
    assert!(spans_on());
    let begin = span_start();
    assert!(begin.is_some());
    span_end(begin, ("test.step.begin", "test.step.end"));
    span_note("test.step", "installed");
    let all = spans();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name, "test.step");
    assert_eq!(Some(all[0].begin), begin);
    assert!(all[0].end >= all[0].begin);
    assert_eq!(notes(), vec![("test.step", "installed")]);
}

#[test]
fn timed_returns_the_step_s_value_and_times_it_only_while_on() {
    let _scope = test_scope();
    assert_eq!(timed(("test.t.begin", "test.t.end"), || 7), 7);
    assert!(spans().is_empty());
    record_spans();
    assert_eq!(timed(("test.t.begin", "test.t.end"), || 8), 8);
    assert_eq!(
        spans().iter().map(|s| s.name).collect::<Vec<_>>(),
        ["test.t"]
    );
}

#[test]
fn first_reach_wins_for_spans() {
    let _scope = test_scope();
    record_spans();
    let first = crate::time::now();
    span_end(Some(first), ("test.step.begin", "test.step.end"));
    span_end(
        Some(first + Duration::from_millis(5)),
        ("test.step.begin", "test.step.end"),
    );
    let all = spans();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].begin, first);
}

#[test]
fn next_span_walks_slots_then_stops() {
    let _scope = test_scope();
    record_spans();
    assert_eq!(next_span(SLOTS), Some(SLOTS[0]));
    span_end(span_start(), SLOTS[0]);
    assert_eq!(next_span(SLOTS), Some(SLOTS[1]));
    span_end(span_start(), SLOTS[1]);
    assert_eq!(next_span(SLOTS), None);
}

#[test]
fn first_input_marks_once_with_its_kind() {
    let _scope = test_scope();
    record_spans();
    first_input("press");
    first_input("key");
    assert_eq!(
        marks()
            .iter()
            .filter(|(n, _)| *n == "startup.input.first")
            .count(),
        1
    );
    assert_eq!(notes(), vec![("startup.input.first", "press")]);
}

#[test]
fn pair_spans_matches_by_step_and_orders_by_begin() {
    let t0 = crate::time::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let marks = [
        ("gpu.begin", at(0)),
        ("startup.b.end", at(9)),
        ("startup.b.begin", at(4)),
        ("startup.a.begin", at(1)),
        ("startup.a.end", at(3)),
        ("startup.open.begin", at(5)),
        ("startup.a.begin.end", at(8)),
    ];
    let spans = pair_spans(&marks);
    let names: Vec<_> = spans.iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        ["startup.a", "startup.b"],
        "unpaired begins are left out"
    );
    assert_eq!(spans[0].duration(), Duration::from_millis(2));
    assert_eq!(spans[1].duration(), Duration::from_millis(5));
    assert!(spans[1].contains(at(6)));
    assert!(!spans[1].contains(at(10)));
}

#[test]
fn nested_span_recorded_first_still_sorts_inside() {
    let t0 = crate::time::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    // An inner step ends (and is recorded) before its outer step is.
    let marks = [
        ("inner.begin", at(2)),
        ("inner.end", at(4)),
        ("outer.begin", at(1)),
        ("outer.end", at(6)),
    ];
    let spans = pair_spans(&marks);
    assert_eq!(
        spans.iter().map(|s| s.name).collect::<Vec<_>>(),
        ["outer", "inner"]
    );
    assert!(spans[0].contains(spans[1].begin) && spans[0].contains(spans[1].end));
}
