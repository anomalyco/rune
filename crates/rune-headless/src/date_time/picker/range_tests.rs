//! Focused unit and runtime tests for `#8826` (`DateLabels` range strings, `on_range_cancel`,
//! stale `hovered` clearing + `clear_preview`, multi-month `months(2)` view, `DatePickerState`
//! `PartialEq`/`Eq`, and `min_span` / `max_span` / `allow_disabled_in_range` validation).

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::calendar::DateConstraints;
use super::*;

fn d(year: i32, month: u8, day: u8) -> DateValue {
    DateValue::new(year, month, day).expect("valid date")
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn has_el<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key))
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(rune::a11y::Live::Polite))
                .then(|| n.label().map(str::to_owned))
                .flatten()
        })
        .collect()
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn hover_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    rt.pointer_move(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn commit_cancel_and_clear_anchor_clear_hovered_and_clear_preview_works() {
    let mut range = CalendarRangeState::default();
    range.start_anchor(d(2026, 4, 10));
    range.set_hovered(Some(d(2026, 4, 14)));
    let committed = range.commit_with(d(2026, 4, 12));
    assert_eq!(committed, DateRange::new(d(2026, 4, 10), d(2026, 4, 12)));
    assert_eq!(range.hovered(), None);
    assert_eq!(range.preview_focus(), None);

    range.start_anchor(d(2026, 4, 15));
    range.set_hovered(Some(d(2026, 4, 19)));
    assert!(range.cancel_anchor());
    assert_eq!(range.anchor(), None);
    assert_eq!(range.hovered(), None);
    assert_eq!(range.preview_focus(), None);
    assert_eq!(range.selected(), Some(committed));

    let mut st = DatePickerState::for_month_range(2026, 4);
    assert_eq!(
        st.step(DatePickerEvent::Select(d(2026, 4, 10)), Weekday::Sunday, None, None)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![DatePickerEffect::RangeAnchor(d(2026, 4, 10))]
    );
    assert!(
        st.step(DatePickerEvent::CellHovered(d(2026, 4, 16)), Weekday::Sunday, None, None)
            .is_empty()
    );
    assert_eq!(st.preview_range(), Some(DateRange::new(d(2026, 4, 10), d(2026, 4, 16))));

    // clear_preview drops transient hover/focus preview while keeping the pending anchor.
    st.clear_preview();
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 10)));
    assert_eq!(st.range_state().hovered(), None);
    assert_eq!(st.preview_range(), Some(DateRange::single(d(2026, 4, 10))));

    // clear_range_anchor drops both the anchor and any hovered preview.
    assert!(
        st.step(DatePickerEvent::CellHovered(d(2026, 4, 18)), Weekday::Sunday, None, None)
            .is_empty()
    );
    st.clear_range_anchor();
    assert_eq!(st.range_anchor(), None);
    assert_eq!(st.range_state().hovered(), None);
    assert_eq!(st.preview_range(), None);
}

#[test]
fn date_picker_state_eq_ignores_instance_id_and_tracks_observable_fields() {
    let a = DatePickerState::new_range(Some(DateRange::new(d(2026, 4, 10), d(2026, 4, 12))));
    let mut b = DatePickerState::new_range(Some(DateRange::new(d(2026, 4, 10), d(2026, 4, 12))));
    assert_ne!(a.id(), b.id());
    assert_eq!(a, b);

    b.set_view_month(2026, 5);
    assert_ne!(a, b);
    b.set_view_month(2026, 4);
    b.focus_date(d(2026, 4, 10));
    assert_eq!(a, b);

    assert_eq!(
        b.step(DatePickerEvent::Select(d(2026, 4, 14)), Weekday::Sunday, None, None)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![DatePickerEffect::RangeAnchor(d(2026, 4, 14))]
    );
    assert_ne!(a, b);
}

#[test]
fn date_labels_range_strings_override_defaults_and_preserve_english_fallback() {
    let defaults = DateLabels::new();
    assert_eq!(defaults.range_cancelled_label(), "Cancelled range selection");
    assert_eq!(defaults.range_cell_description(RangeRole::None, false), None);
    assert_eq!(defaults.range_cell_description(RangeRole::Start, false).as_deref(), Some("Range start"));
    assert_eq!(
        defaults.range_cell_description(RangeRole::End, true).as_deref(),
        Some("Range end preview")
    );
    assert_eq!(
        defaults.range_anchor_announcement(d(2026, 4, 10)),
        "Range start Friday, April 10, 2026. Select end date."
    );
    assert_eq!(
        defaults.range_commit_announcement(DateRange::single(d(2026, 4, 10))),
        "Selected range Friday, April 10, 2026"
    );

    let fr = DateLabels::new()
        .range_start("Début de plage")
        .range_end_preview("Fin de plage (aperçu)")
        .range_cancelled("Sélection de plage annulée")
        .range_anchor_status_pattern("Début {start}, choisissez la fin")
        .range_anchor_announcement_pattern("Début {start}.")
        .range_selected_pattern("Du {start} au {end}")
        .range_selected_single_pattern("Jour {start}");

    let mut range = CalendarRangeState::default();
    range.start_anchor(d(2026, 4, 10));
    assert_eq!(
        fr.range_grid_status(&range).as_deref(),
        Some("Début Friday, April 10, 2026, choisissez la fin")
    );
    assert_eq!(fr.range_anchor_announcement(d(2026, 4, 10)), "Début Friday, April 10, 2026.");
    assert_eq!(fr.range_cell_description(RangeRole::Start, false).as_deref(), Some("Début de plage"));
    assert_eq!(
        fr.range_cell_description(RangeRole::End, true).as_deref(),
        Some("Fin de plage (aperçu)")
    );
    assert_eq!(fr.range_cancelled_label(), "Sélection de plage annulée");

    let committed = range.commit_with(d(2026, 4, 12));
    assert_eq!(
        fr.range_commit_announcement(committed),
        "Du Friday, April 10, 2026 au Sunday, April 12, 2026"
    );
    assert_eq!(
        fr.range_commit_announcement(DateRange::single(d(2026, 4, 10))),
        "Jour Friday, April 10, 2026"
    );
}

#[test]
fn span_and_disabled_interior_constraints_gate_preview_and_commit() {
    assert_eq!(DateRange::single(d(2026, 4, 10)).len_days(), 1);
    assert_eq!(DateRange::new(d(2026, 4, 14), d(2026, 4, 10)).len_days(), 5);

    let constraints = DateConstraints::normalized(
        None,
        None,
        Some(Rc::new(|date| date == d(2026, 4, 18))),
    )
    .with_range_rules(Some(3), Some(5), false);

    let mut st = DatePickerState::for_month_range(2026, 4);
    let eff: Vec<_> = st
        .step_with_constraints(DatePickerEvent::Select(d(2026, 4, 10)), Weekday::Sunday, &constraints)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 10))]);

    // Too short (2 days < min_span 3): refused for both hover preview and commit.
    assert!(
        st.step_with_constraints(DatePickerEvent::CellHovered(d(2026, 4, 11)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert_eq!(st.range_state().hovered(), None);
    assert!(
        st.step_with_constraints(DatePickerEvent::Select(d(2026, 4, 11)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 10)));

    // Too long (7 days > max_span 5, no disabled interior day): refused.
    assert!(
        st.step_with_constraints(DatePickerEvent::CellHovered(d(2026, 4, 16)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert_eq!(st.range_state().hovered(), None);
    assert!(
        st.step_with_constraints(DatePickerEvent::Select(d(2026, 4, 16)), Weekday::Sunday, &constraints)
            .is_empty()
    );

    // Crosses disabled Apr 18 with allow_disabled_in_range(false): refused even when span <= 5.
    st.clear_range_anchor();
    assert_eq!(
        st.step_with_constraints(DatePickerEvent::Select(d(2026, 4, 16)), Weekday::Sunday, &constraints)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![DatePickerEffect::RangeAnchor(d(2026, 4, 16))]
    );
    assert!(
        st.step_with_constraints(DatePickerEvent::CellHovered(d(2026, 4, 19)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert_eq!(st.range_state().hovered(), None);
    assert!(
        st.step_with_constraints(DatePickerEvent::Select(d(2026, 4, 19)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 16)));

    // Valid 5-day reverse span (Apr 12..=Apr 16, no disabled interior day): commits and clears hovered.
    assert!(
        st.step_with_constraints(DatePickerEvent::CellHovered(d(2026, 4, 12)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert_eq!(st.range_state().hovered(), Some(d(2026, 4, 12)));
    let committed: Vec<_> = st
        .step_with_constraints(DatePickerEvent::Select(d(2026, 4, 12)), Weekday::Sunday, &constraints)
        .into_iter()
        .collect();
    assert_eq!(
        committed,
        vec![DatePickerEffect::RangeSelected(DateRange::new(d(2026, 4, 12), d(2026, 4, 16)))]
    );
    assert_eq!(st.range_state().hovered(), None);
}

#[test]
fn on_range_cancel_localized_labels_and_dual_month_view() {
    struct App {
        picker: DatePickerState,
        cancelled: usize,
        escapes: usize,
        committed: Vec<DateRange>,
        roving: Rc<RefCell<Vec<DateValue>>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let roving = Rc::clone(&s.roving);
        roving.borrow_mut().clear();
        let labels = DateLabels::new()
            .range_start("Inicio")
            .range_single_preview("Inicio")
            .range_cancelled("Rango cancelado")
            .range_anchor_status_pattern("Inicio {start}");
        col().padding(8.0).child(
            DatePicker::new(&s.picker)
                .key("dp")
                .months(2)
                .labels(labels)
                .on_edit(|s: &mut App| &mut s.picker)
                .on_range_cancel(|s: &mut App, _| s.cancelled += 1)
                .on_escape(|s: &mut App, _| s.escapes += 1)
                .on_select_range(|s: &mut App, r| s.committed.push(r))
                .render_day(move |info| {
                    if info.roving {
                        roving.borrow_mut().push(info.day.date);
                    }
                    row()
                        .size(24.0, 22.0)
                        .child(text(info.day.date.day().to_string()).a11y_hidden())
                })
                .render_empty_cell(|| row().size(24.0, 22.0))
                .build(),
        )
    }

    let roving = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            picker: DatePickerState::for_month_range(2026, 4),
            cancelled: 0,
            escapes: 0,
            committed: Vec::new(),
            roving: Rc::clone(&roving),
        },
        view,
        (600.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // visible_months returns consecutive months and stops at 9999-12.
    assert_eq!(
        rt.state.picker.visible_months(2),
        vec![CalendarMonth { year: 2026, month: 4 }, CalendarMonth { year: 2026, month: 5 }]
    );
    assert_eq!(
        DatePickerState::for_month_range(9999, 12).visible_months(2),
        vec![CalendarMonth { year: 9999, month: 12 }]
    );

    // Both April and May grids render side by side without duplicate outside-month day keys.
    assert!(has_el(&rt, "dp-grid"));
    assert!(has_el(&rt, "dp-month-1-grid"));
    assert!(has_el(&rt, "dp-heading"));
    assert!(has_el(&rt, "dp-month-1-heading"));
    assert!(has_el(&rt, &day_key("dp", d(2026, 4, 28))));
    assert!(has_el(&rt, &day_key("dp", d(2026, 5, 3))));
    assert!(!has_el(&rt, &day_key("dp", d(2026, 3, 30))));

    // Exactly one roving tab stop across both months.
    assert_eq!(*roving.borrow(), vec![d(2026, 4, 1)]);

    // Anchor Apr 28, hover May 3 in pane 1 -> view stays on April, localized status applies.
    click_key(&mut rt, &day_key("dp", d(2026, 4, 28)));
    assert_eq!(rt.state.picker.view_month(), CalendarMonth { year: 2026, month: 4 });
    assert_eq!(
        find_el(&rt, "dp-grid").description.as_deref(),
        Some("Inicio Tuesday, April 28, 2026")
    );
    assert_eq!(find_el(&rt, &day_key("dp", d(2026, 4, 28))).description.as_deref(), Some("Inicio"));

    hover_key(&mut rt, &day_key("dp", d(2026, 5, 3)));
    assert_eq!(rt.state.picker.preview_range(), Some(DateRange::new(d(2026, 4, 28), d(2026, 5, 3))));

    // Escape invokes on_range_cancel (not on_escape), clears hover, and announces localized text.
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.cancelled, 1);
    assert_eq!(rt.state.escapes, 0);
    assert_eq!(rt.state.picker.range_anchor(), None);
    assert_eq!(rt.state.picker.range_state().hovered(), None);
    assert!(polite_announcements(&rt).iter().any(|m| m.contains("Rango cancelado")));

    // Second Escape fires on_escape.
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.cancelled, 1);
    assert_eq!(rt.state.escapes, 1);

    // Clicking May 3 inside dual-month view keeps leading month on April (no jump).
    click_key(&mut rt, &day_key("dp", d(2026, 4, 28)));
    click_key(&mut rt, &day_key("dp", d(2026, 5, 3)));
    assert_eq!(rt.state.picker.view_month(), CalendarMonth { year: 2026, month: 4 });
    assert_eq!(rt.state.committed, vec![DateRange::new(d(2026, 4, 28), d(2026, 5, 3))]);
    assert_eq!(
        find_el(&rt, &day_key("dp", d(2026, 4, 28)))
            .description
            .as_deref(),
        Some("Inicio")
    );
}

#[test]
fn range_disabled_scan_is_o1_without_predicate_and_bounded_with_predicate() {
    use std::cell::Cell;

    use super::calendar::MAX_DISABLED_SCAN_DAYS;

    // Without a custom predicate (only min/max), interior validation is O(1) for any span.
    let bounded = DateConstraints::normalized(Some(d(2000, 1, 1)), Some(d(2100, 12, 31)), None)
        .with_range_rules(None, None, false);
    assert!(bounded.is_valid_range_end(d(2000, 1, 1), d(2100, 12, 31)));
    assert!(!bounded.is_valid_range_end(d(2000, 1, 1), d(2101, 1, 1)));

    let unbounded =
        DateConstraints::normalized(None, None, None).with_range_rules(None, None, false);
    assert!(unbounded.is_valid_range_end(d(1, 1, 1), d(9999, 12, 31)));

    // With a custom predicate, max_span and MAX_DISABLED_SCAN_DAYS short-circuit in O(1) with 0 calls.
    let calls = Rc::new(Cell::new(0u32));
    let calls_ref = Rc::clone(&calls);
    let pred: Rc<dyn Fn(DateValue) -> bool> = Rc::new(move |date| {
        calls_ref.set(calls_ref.get() + 1);
        date == d(2026, 4, 11)
    });

    let capped_max = DateConstraints::normalized(None, None, Some(Rc::clone(&pred)))
        .with_range_rules(None, Some(10), false);
    assert!(!capped_max.is_valid_range_end(d(2000, 1, 1), d(2100, 12, 31)));
    assert_eq!(calls.get(), 0);

    let strict = DateConstraints::normalized(None, None, Some(Rc::clone(&pred)))
        .with_range_rules(None, None, false);
    let start = d(2026, 4, 10);
    let at_cap = start
        .add_days((MAX_DISABLED_SCAN_DAYS - 1) as i32)
        .expect("at cap");
    let over_cap = start
        .add_days(MAX_DISABLED_SCAN_DAYS as i32)
        .expect("over cap");
    assert!(!strict.is_valid_range_end(start, over_cap));
    assert_eq!(calls.get(), 0);

    // Same-day (1 call), adjacent (2 calls), and 3-day crossing disabled Apr 11 (3 calls).
    assert!(strict.is_valid_range_end(d(2026, 4, 10), d(2026, 4, 10)));
    assert_eq!(calls.get(), 1);
    calls.set(0);
    assert!(strict.is_valid_range_end(d(2026, 4, 12), d(2026, 4, 13)));
    assert_eq!(calls.get(), 2);
    calls.set(0);
    assert!(!strict.is_valid_range_end(d(2026, 4, 10), d(2026, 4, 12)));
    assert_eq!(calls.get(), 3);

    // Exact cap still scans and rejects when Apr 11 is inside, without failing on over-cap.
    calls.set(0);
    assert!(!strict.is_valid_range_end(start, at_cap));
    assert_eq!(calls.get(), 3);

    // With allow_disabled_in_range(true), a 100-year span checks only the two endpoints.
    let relaxed =
        DateConstraints::normalized(None, None, Some(pred)).with_range_rules(None, None, true);
    calls.set(0);
    assert!(relaxed.is_valid_range_end(d(2000, 1, 1), d(2100, 12, 31)));
    assert_eq!(calls.get(), 2);
}
