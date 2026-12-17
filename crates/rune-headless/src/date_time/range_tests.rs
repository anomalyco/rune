//! Unit and runtime integration tests for [`DateRange`], [`RangeRole`], [`CalendarRangeState`],
//! and range-selection mode on [`DatePickerState`] and [`DatePicker`].

use std::cell::RefCell;
use std::collections::BTreeMap;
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

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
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
fn date_range_normalizes_order_and_classifies_roles() {
    let fwd = DateRange::new(d(2026, 4, 10), d(2026, 4, 14));
    let rev = DateRange::new(d(2026, 4, 14), d(2026, 4, 10));
    assert_eq!(fwd, rev);
    assert_eq!(fwd.start, d(2026, 4, 10));
    assert_eq!(fwd.end, d(2026, 4, 14));
    assert!(!fwd.is_single());
    assert_eq!(fwd.to_string(), "2026-04-10..=2026-04-14");
    assert_eq!(fwd.into_inclusive(), d(2026, 4, 10)..=d(2026, 4, 14));

    assert_eq!(fwd.role(d(2026, 4, 9)), RangeRole::None);
    assert_eq!(fwd.role(d(2026, 4, 10)), RangeRole::Start);
    assert_eq!(fwd.role(d(2026, 4, 12)), RangeRole::Middle);
    assert_eq!(fwd.role(d(2026, 4, 14)), RangeRole::End);
    assert_eq!(fwd.role(d(2026, 4, 15)), RangeRole::None);

    assert!(!RangeRole::None.is_in_range());
    assert!(RangeRole::Start.is_in_range());
    assert!(RangeRole::Start.is_endpoint());
    assert!(RangeRole::Start.is_start());
    assert!(!RangeRole::Start.is_end());
    assert!(RangeRole::Middle.is_in_range());
    assert!(!RangeRole::Middle.is_endpoint());
    assert!(RangeRole::End.is_endpoint());
    assert!(RangeRole::End.is_end());
    assert!(!RangeRole::End.is_start());

    let single = DateRange::single(d(2026, 4, 15));
    assert!(single.is_single());
    assert_eq!(single.role(d(2026, 4, 15)), RangeRole::Single);
    assert!(RangeRole::Single.is_in_range());
    assert!(RangeRole::Single.is_endpoint());
    assert!(RangeRole::Single.is_start());
    assert!(RangeRole::Single.is_end());
    assert_eq!(single.role(d(2026, 4, 14)), RangeRole::None);
}

#[test]
fn set_selected_clears_hovered_preview() {
    let mut range = CalendarRangeState::default();
    range.start_anchor(d(2026, 4, 10));
    range.set_hovered(Some(d(2026, 4, 15)));
    assert_eq!(range.hovered(), Some(d(2026, 4, 15)));
    assert_eq!(range.preview_range(), Some(DateRange::new(d(2026, 4, 10), d(2026, 4, 15))));

    let replaced = DateRange::new(d(2026, 4, 18), d(2026, 4, 22));
    range.set_selected(Some(replaced));
    assert_eq!(range.selected(), Some(replaced));
    assert_eq!(range.anchor(), None);
    assert_eq!(range.preview_focus(), None);
    assert_eq!(range.hovered(), None);
    assert_eq!(range.preview_range(), None);

    // Clearing selection also drops a stray hover target when no anchor is active.
    range.set_hovered(Some(d(2026, 4, 19)));
    range.set_selected(None);
    assert_eq!(range.selected(), None);
    assert_eq!(range.anchor(), None);
    assert_eq!(range.preview_focus(), None);
    assert_eq!(range.hovered(), None);
    assert_eq!(range.preview_range(), None);

    let mut st = DatePickerState::for_month_range(2026, 4);
    let anchor: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 10)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert_eq!(anchor, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 10))]);
    assert!(
        st.step(DatePickerEvent::CellHovered(d(2026, 4, 15)), Weekday::Sunday, None, None)
            .is_empty()
    );
    assert_eq!(st.range_state().hovered(), Some(d(2026, 4, 15)));

    st.set_selected_range(Some(replaced));
    assert_eq!(st.selected_range(), Some(replaced));
    assert_eq!(st.range_anchor(), None);
    assert_eq!(st.range_state().hovered(), None);
    assert_eq!(st.range_state().preview_focus(), None);
    assert_eq!(st.preview_range(), None);
}

#[test]
fn state_machine_forward_reverse_single_day_and_escape() {
    let mut st = DatePickerState::for_month_range(2026, 4);
    assert!(st.is_range_mode());
    assert_eq!(st.selected_range(), None);
    assert_eq!(st.range_anchor(), None);

    // Forward two-pick with hover preview.
    let eff1: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 10)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert_eq!(eff1, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 10))]);
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 10)));
    assert_eq!(st.selected_range(), None);
    assert_eq!(st.preview_range(), Some(DateRange::single(d(2026, 4, 10))));

    // Hover Apr 15 -> preview spans Apr 10..=Apr 15.
    let eff_h: Vec<_> = st
        .step(DatePickerEvent::CellHovered(d(2026, 4, 15)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert!(eff_h.is_empty());
    assert_eq!(st.preview_range(), Some(DateRange::new(d(2026, 4, 10), d(2026, 4, 15))));
    assert_eq!(st.range_state().day_role(d(2026, 4, 10)), (RangeRole::Start, true));
    assert_eq!(st.range_state().day_role(d(2026, 4, 12)), (RangeRole::Middle, true));
    assert_eq!(st.range_state().day_role(d(2026, 4, 15)), (RangeRole::End, true));
    assert_eq!(st.range_state().day_role(d(2026, 4, 16)), (RangeRole::None, false));

    // Second pick commits Apr 10..=Apr 15.
    let eff2: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 15)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    let expected_fwd = DateRange::new(d(2026, 4, 10), d(2026, 4, 15));
    assert_eq!(eff2, vec![DatePickerEffect::RangeSelected(expected_fwd)]);
    assert_eq!(st.selected_range(), Some(expected_fwd));
    assert_eq!(st.range_anchor(), None);
    assert_eq!(st.preview_range(), None);
    assert_eq!(st.range_state().day_role(d(2026, 4, 12)), (RangeRole::Middle, false));

    // Reverse two-pick: anchor Apr 20, hover Apr 12 -> normalized preview Apr 12..=Apr 20.
    let eff3: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 20)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert_eq!(eff3, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 20))]);
    let eff_hr: Vec<_> = st
        .step(DatePickerEvent::CellHovered(d(2026, 4, 12)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert!(eff_hr.is_empty());
    assert_eq!(st.preview_range(), Some(DateRange::new(d(2026, 4, 12), d(2026, 4, 20))));
    assert_eq!(st.range_state().day_role(d(2026, 4, 12)), (RangeRole::Start, true));
    assert_eq!(st.range_state().day_role(d(2026, 4, 20)), (RangeRole::End, true));

    // Escape cancels the pending anchor and restores previous committed range.
    let esc1: Vec<_> = st
        .step(DatePickerEvent::Escape, Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert_eq!(esc1, vec![DatePickerEffect::RangeCancelled]);
    assert_eq!(st.range_anchor(), None);
    assert_eq!(st.selected_range(), Some(expected_fwd));

    // Second Escape with no pending anchor dismisses.
    let esc2: Vec<_> = st
        .step(DatePickerEvent::Escape, Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert_eq!(esc2, vec![DatePickerEffect::Dismiss]);

    // Reverse commit: anchor Apr 22, second pick Apr 18 -> normalized Apr 18..=Apr 22.
    let anchor_rev: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 22)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert_eq!(anchor_rev, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 22))]);
    let commit_rev: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 18)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    let expected_rev = DateRange { start: d(2026, 4, 18), end: d(2026, 4, 22) };
    assert_eq!(commit_rev, vec![DatePickerEffect::RangeSelected(expected_rev)]);
    assert_eq!(st.selected_range(), Some(expected_rev));

    // Single-day range: pick Apr 15 twice.
    let single_1: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 15)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    assert_eq!(single_1, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 15))]);
    let single_2: Vec<_> = st
        .step(DatePickerEvent::Select(d(2026, 4, 15)), Weekday::Sunday, None, None)
        .into_iter()
        .collect();
    let expected_single = DateRange::single(d(2026, 4, 15));
    assert_eq!(single_2, vec![DatePickerEffect::RangeSelected(expected_single)]);
    assert_eq!(st.range_state().day_role(d(2026, 4, 15)), (RangeRole::Single, false));
}

#[test]
fn state_machine_respects_disabled_dates_and_min_max_clamping() {
    let constraints = DateConstraints::normalized(
        Some(d(2026, 4, 10)),
        Some(d(2026, 4, 20)),
        Some(Rc::new(|date| matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday))),
    );
    let mut st = DatePickerState::with_range_focus(None, d(2026, 4, 15));

    // Out-of-bounds and weekend anchors are refused.
    assert!(
        st.step_with_constraints(DatePickerEvent::Select(d(2026, 4, 9)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert!(
        st.step_with_constraints(DatePickerEvent::Select(d(2026, 4, 18)), Weekday::Sunday, &constraints)
            .is_empty()
    );
    assert_eq!(st.range_anchor(), None);

    // Anchor on Friday Apr 17.
    let anchor: Vec<_> = st
        .step_with_constraints(DatePickerEvent::Select(d(2026, 4, 17)), Weekday::Sunday, &constraints)
        .into_iter()
        .collect();
    assert_eq!(anchor, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 17))]);

    // Hovering disabled Saturday Apr 18 does not preview Saturday as an endpoint.
    let hover_dis: Vec<_> = st
        .step_with_constraints(DatePickerEvent::CellHovered(d(2026, 4, 18)), Weekday::Sunday, &constraints)
        .into_iter()
        .collect();
    assert!(hover_dis.is_empty());
    assert_eq!(st.range_state().hovered(), None);
    assert_eq!(st.preview_range(), Some(DateRange::single(d(2026, 4, 17))));

    // Moving right by keyboard lands on disabled Saturday (discoverable) without setting it as
    // preview end, and Enter refuses commit.
    let move_sat: Vec<_> = st
        .step_with_constraints(DatePickerEvent::MoveDays(1), Weekday::Sunday, &constraints)
        .into_iter()
        .collect();
    assert_eq!(move_sat, vec![DatePickerEffect::FocusDate(d(2026, 4, 18))]);
    assert_eq!(st.preview_range(), Some(DateRange::single(d(2026, 4, 17))));
    assert!(
        st.step_with_constraints(DatePickerEvent::Select(d(2026, 4, 18)), Weekday::Sunday, &constraints)
            .is_empty()
    );

    // Moving past max (Apr 20) clamps to Apr 20 (Monday, enabled) and updates keyboard preview.
    let move_clamped: Vec<_> = st
        .step_with_constraints(DatePickerEvent::MoveDays(7), Weekday::Sunday, &constraints)
        .into_iter()
        .collect();
    assert_eq!(move_clamped, vec![DatePickerEffect::FocusDate(d(2026, 4, 20))]);
    assert_eq!(st.preview_range(), Some(DateRange::new(d(2026, 4, 17), d(2026, 4, 20))));

    // Moving before min (Apr 10) clamps to Apr 10 (Friday, enabled) for reverse keyboard preview.
    let move_min: Vec<_> = st
        .step_with_constraints(DatePickerEvent::MoveDays(-30), Weekday::Sunday, &constraints)
        .into_iter()
        .collect();
    assert_eq!(move_min, vec![DatePickerEffect::FocusDate(d(2026, 4, 10))]);
    assert_eq!(st.preview_range(), Some(DateRange::new(d(2026, 4, 10), d(2026, 4, 17))));
}

#[test]
fn range_commit_revalidates_anchor_against_live_constraints() {
    let mut st = DatePickerState::for_month_range(2026, 4);

    // 1. Anchor Apr 10, then tighten `min` past the anchor before the second pick.
    let anchor1: Vec<_> = st
        .step(
            DatePickerEvent::Select(d(2026, 4, 10)),
            Weekday::Sunday,
            Some(d(2026, 4, 1)),
            Some(d(2026, 4, 30)),
        )
        .into_iter()
        .collect();
    assert_eq!(anchor1, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 10))]);
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 10)));

    // Second pick Apr 15 under tightened min (Apr 12) must reject the stale anchor and restart
    // cleanly at Apr 15 rather than emitting an invalid range.
    let restart_min: Vec<_> = st
        .step(
            DatePickerEvent::Select(d(2026, 4, 15)),
            Weekday::Sunday,
            Some(d(2026, 4, 12)),
            Some(d(2026, 4, 30)),
        )
        .into_iter()
        .collect();
    assert_eq!(restart_min, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 15))]);
    assert_eq!(st.selected_range(), None);
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 15)));
    assert_eq!(st.preview_range(), Some(DateRange::single(d(2026, 4, 15))));

    // Following valid pick commits cleanly from the restarted anchor.
    let commit1: Vec<_> = st
        .step(
            DatePickerEvent::Select(d(2026, 4, 18)),
            Weekday::Sunday,
            Some(d(2026, 4, 12)),
            Some(d(2026, 4, 30)),
        )
        .into_iter()
        .collect();
    let expected1 = DateRange::new(d(2026, 4, 15), d(2026, 4, 18));
    assert_eq!(commit1, vec![DatePickerEffect::RangeSelected(expected1)]);
    assert_eq!(st.selected_range(), Some(expected1));
    assert_eq!(st.range_anchor(), None);

    // 2. Anchor Apr 25, then tighten `max` below the anchor before the second pick.
    let anchor2: Vec<_> = st
        .step(
            DatePickerEvent::Select(d(2026, 4, 25)),
            Weekday::Sunday,
            Some(d(2026, 4, 1)),
            Some(d(2026, 4, 30)),
        )
        .into_iter()
        .collect();
    assert_eq!(anchor2, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 25))]);

    let restart_max: Vec<_> = st
        .step(
            DatePickerEvent::Select(d(2026, 4, 17)),
            Weekday::Sunday,
            Some(d(2026, 4, 1)),
            Some(d(2026, 4, 20)),
        )
        .into_iter()
        .collect();
    assert_eq!(restart_max, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 17))]);
    assert_eq!(st.selected_range(), Some(expected1));
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 17)));

    let commit2: Vec<_> = st
        .step(
            DatePickerEvent::Select(d(2026, 4, 19)),
            Weekday::Sunday,
            Some(d(2026, 4, 1)),
            Some(d(2026, 4, 20)),
        )
        .into_iter()
        .collect();
    let expected2 = DateRange::new(d(2026, 4, 17), d(2026, 4, 19));
    assert_eq!(commit2, vec![DatePickerEffect::RangeSelected(expected2)]);
    assert_eq!(st.selected_range(), Some(expected2));

    // 3. Anchor Apr 14, then disable Apr 14 via custom predicate before the second pick.
    let open = DateConstraints::normalized(None, None, None);
    let anchor3: Vec<_> = st
        .step_with_constraints(DatePickerEvent::Select(d(2026, 4, 14)), Weekday::Sunday, &open)
        .into_iter()
        .collect();
    assert_eq!(anchor3, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 14))]);

    let disable_anchor = DateConstraints::normalized(
        None,
        None,
        Some(Rc::new(|date| date == d(2026, 4, 14))),
    );
    let restart_disabled: Vec<_> = st
        .step_with_constraints(
            DatePickerEvent::Select(d(2026, 4, 16)),
            Weekday::Sunday,
            &disable_anchor,
        )
        .into_iter()
        .collect();
    assert_eq!(restart_disabled, vec![DatePickerEffect::RangeAnchor(d(2026, 4, 16))]);
    assert_eq!(st.selected_range(), Some(expected2));
    assert_eq!(st.range_anchor(), Some(d(2026, 4, 16)));
    assert_eq!(st.preview_range(), Some(DateRange::single(d(2026, 4, 16))));

    let commit3: Vec<_> = st
        .step_with_constraints(
            DatePickerEvent::Select(d(2026, 4, 18)),
            Weekday::Sunday,
            &disable_anchor,
        )
        .into_iter()
        .collect();
    let expected3 = DateRange::new(d(2026, 4, 16), d(2026, 4, 18));
    assert_eq!(commit3, vec![DatePickerEffect::RangeSelected(expected3)]);
    assert_eq!(st.selected_range(), Some(expected3));
    assert_eq!(st.range_anchor(), None);
}

#[test]
fn headless_range_picker_hover_reverse_keyboard_aria_and_announcements() {
    type DaySnapshot = BTreeMap<DateValue, (RangeRole, bool, bool)>;

    struct App {
        picker: DatePickerState,
        anchors: Vec<DateValue>,
        ranges: Vec<DateRange>,
        escapes: usize,
        snapshot: Rc<RefCell<DaySnapshot>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = Rc::clone(&s.snapshot);
        snap.borrow_mut().clear();
        col().padding(8.0).child(
            DatePicker::new(&s.picker)
                .key("rp")
                .on_edit(|s: &mut App| &mut s.picker)
                .on_range_anchor(|s: &mut App, a| s.anchors.push(a))
                .on_select_range(|s: &mut App, r| s.ranges.push(r))
                .on_escape(|s: &mut App, _| s.escapes += 1)
                .render_day(move |info| {
                    snap.borrow_mut()
                        .insert(info.day.date, (info.range_role, info.range_preview, info.selected));
                    row()
                        .size(28.0, 24.0)
                        .child(text(info.day.date.day().to_string()).a11y_hidden())
                })
                .build(),
        )
    }

    let snapshot = Rc::new(RefCell::new(BTreeMap::new()));
    let mut rt = Runtime::new(
        App {
            picker: DatePickerState::for_month_range(2026, 4),
            anchors: Vec::new(),
            ranges: Vec::new(),
            escapes: 0,
            snapshot: Rc::clone(&snapshot),
        },
        view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Range grid exposes aria-multiselectable.
    let tree = rt.accessibility_json();
    let grid = find_a11y(&tree, "rp-grid").expect("range grid");
    assert!(has_state(grid, "multiselectable"), "expected multiselectable on range grid: {grid}");

    // 1. First click anchors Apr 12 (stays open, announces start).
    click_key(&mut rt, &day_key("rp", d(2026, 4, 12)));
    assert_eq!(rt.state.anchors, vec![d(2026, 4, 12)]);
    assert!(rt.state.ranges.is_empty());
    assert_eq!(rt.state.picker.range_anchor(), Some(d(2026, 4, 12)));
    assert!(
        polite_announcements(&rt)
            .iter()
            .any(|m| m.contains("Range start") && m.contains("April 12, 2026"))
    );
    assert_eq!(
        find_el(&rt, "rp-grid").description.as_deref(),
        Some("Range start Sunday, April 12, 2026, select end date")
    );

    // 2. Hover Apr 16 -> forward preview Apr 12..=Apr 16.
    hover_key(&mut rt, &day_key("rp", d(2026, 4, 16)));
    {
        let s = snapshot.borrow();
        assert_eq!(s.get(&d(2026, 4, 11)), Some(&(RangeRole::None, false, false)));
        assert_eq!(s.get(&d(2026, 4, 12)), Some(&(RangeRole::Start, true, true)));
        assert_eq!(s.get(&d(2026, 4, 14)), Some(&(RangeRole::Middle, true, false)));
        assert_eq!(s.get(&d(2026, 4, 16)), Some(&(RangeRole::End, true, false)));
    }
    assert_eq!(
        find_el(&rt, &day_key("rp", d(2026, 4, 16))).description.as_deref(),
        Some("Range end preview")
    );

    // Leaving the grid clears hover preview back to the single anchored day.
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.picker.preview_range(), Some(DateRange::single(d(2026, 4, 12))));

    // 3. Hover earlier date Apr 8 -> reverse preview normalized to Apr 8..=Apr 12.
    hover_key(&mut rt, &day_key("rp", d(2026, 4, 8)));
    {
        let s = snapshot.borrow();
        assert_eq!(s.get(&d(2026, 4, 8)), Some(&(RangeRole::Start, true, false)));
        assert_eq!(s.get(&d(2026, 4, 10)), Some(&(RangeRole::Middle, true, false)));
        assert_eq!(s.get(&d(2026, 4, 12)), Some(&(RangeRole::End, true, true)));
        assert_eq!(s.get(&d(2026, 4, 14)), Some(&(RangeRole::None, false, false)));
    }

    // 4. Click Apr 8 -> commits normalized reverse range Apr 8..=Apr 12.
    click_key(&mut rt, &day_key("rp", d(2026, 4, 8)));
    let expected = DateRange { start: d(2026, 4, 8), end: d(2026, 4, 12) };
    assert_eq!(rt.state.ranges, vec![expected]);
    assert_eq!(rt.state.picker.selected_range(), Some(expected));
    assert_eq!(rt.state.picker.range_anchor(), None);
    {
        let s = snapshot.borrow();
        assert_eq!(s.get(&d(2026, 4, 8)), Some(&(RangeRole::Start, false, true)));
        assert_eq!(s.get(&d(2026, 4, 10)), Some(&(RangeRole::Middle, false, true)));
        assert_eq!(s.get(&d(2026, 4, 12)), Some(&(RangeRole::End, false, true)));
    }

    // All covered days expose selected semantics and range role descriptions.
    let tree = rt.accessibility_json();
    for day in 8..=12 {
        let key = day_key("rp", d(2026, 4, day));
        assert!(find_el(&rt, &key).item_selected, "expected {key} item_selected");
        let node = find_a11y(&tree, &key).expect("day a11y node");
        assert!(has_state(node, "selected"), "expected selected state on {key}: {node}");
    }
    assert_eq!(find_el(&rt, &day_key("rp", d(2026, 4, 8))).description.as_deref(), Some("Range start"));
    assert_eq!(
        find_el(&rt, &day_key("rp", d(2026, 4, 10))).description.as_deref(),
        Some("In selected range")
    );
    assert_eq!(find_el(&rt, &day_key("rp", d(2026, 4, 12))).description.as_deref(), Some("Range end"));
    assert!(
        polite_announcements(&rt)
            .iter()
            .any(|m| m.contains("Selected range") && m.contains("April 8, 2026") && m.contains("April 12, 2026"))
    );

    // 5. Keyboard cross-month range pick: press Space on Apr 8 (currently focused), PageDown to
    // May 8, Enter to commit Apr 8..=May 8.
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.picker.range_anchor(), Some(d(2026, 4, 8)));
    send_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.picker.month(), 5);
    assert_eq!(rt.state.picker.preview_range(), Some(DateRange::new(d(2026, 4, 8), d(2026, 5, 8))));
    assert_eq!(snapshot.borrow().get(&d(2026, 5, 1)), Some(&(RangeRole::Middle, true, false)));
    assert_eq!(snapshot.borrow().get(&d(2026, 5, 8)), Some(&(RangeRole::End, true, false)));

    send_key(&mut rt, Key::Enter);
    let cross_month = DateRange::new(d(2026, 4, 8), d(2026, 5, 8));
    assert_eq!(rt.state.picker.selected_range(), Some(cross_month));
    assert!(find_el(&rt, &day_key("rp", d(2026, 5, 1))).item_selected);
    assert!(find_el(&rt, &day_key("rp", d(2026, 5, 8))).item_selected);
    assert!(!find_el(&rt, &day_key("rp", d(2026, 5, 9))).item_selected);

    // 6. Escape cancels pending anchor first, then dismisses on second Escape.
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.picker.range_anchor(), Some(d(2026, 5, 8)));
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.picker.range_anchor(), None);
    assert_eq!(rt.state.picker.selected_range(), Some(cross_month));
    assert_eq!(rt.state.escapes, 0);
    assert!(polite_announcements(&rt).iter().any(|m| m.contains("Cancelled range selection")));
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.escapes, 1);
}

#[test]
fn single_date_picker_remains_unchanged_without_multiselectable_or_range_roles() {
    struct App {
        picker: DatePickerState,
        selected: Vec<DateValue>,
        seen_roles: Rc<RefCell<Vec<(RangeRole, bool)>>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let roles = Rc::clone(&s.seen_roles);
        roles.borrow_mut().clear();
        col().padding(8.0).child(
            DatePicker::new(&s.picker)
                .key("sp")
                .on_edit(|s: &mut App| &mut s.picker)
                .on_select(|s: &mut App, date| s.selected.push(date))
                .render_day(move |info| {
                    roles.borrow_mut().push((info.range_role, info.range_preview));
                    row()
                        .size(28.0, 24.0)
                        .child(text(info.day.date.day().to_string()).a11y_hidden())
                })
                .build(),
        )
    }

    let seen_roles = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            picker: DatePickerState::new(Some(d(2026, 4, 15))),
            selected: Vec::new(),
            seen_roles: Rc::clone(&seen_roles),
        },
        view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Single-date grid must NOT expose multiselectable.
    let tree = rt.accessibility_json();
    let grid = find_a11y(&tree, "sp-grid").expect("single-date grid");
    assert!(!has_state(grid, "multiselectable"), "single-date grid must not be multiselectable");
    assert!(seen_roles.borrow().iter().all(|&(role, preview)| role == RangeRole::None && !preview));

    // Hover and click commits a single date immediately with no range anchor.
    hover_key(&mut rt, &day_key("sp", d(2026, 4, 18)));
    assert_eq!(rt.state.picker.preview_range(), None);
    click_key(&mut rt, &day_key("sp", d(2026, 4, 18)));
    assert_eq!(rt.state.picker.selected(), Some(d(2026, 4, 18)));
    assert_eq!(rt.state.selected, vec![d(2026, 4, 18)]);
    assert_eq!(rt.state.picker.selected_range(), None);
    assert_eq!(rt.state.picker.range_anchor(), None);
    assert!(find_el(&rt, &day_key("sp", d(2026, 4, 18))).item_selected);
    assert!(!find_el(&rt, &day_key("sp", d(2026, 4, 15))).item_selected);
    assert_eq!(find_el(&rt, &day_key("sp", d(2026, 4, 18))).description, None);
}
