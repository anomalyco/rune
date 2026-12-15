use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::*;

struct Harness {
    picker: DatePickerState,
    today: Option<DateValue>,
    min: Option<DateValue>,
    max: Option<DateValue>,
    first_day: Weekday,
    disable_weekends: bool,
    selected_events: Vec<DateValue>,
    escapes: usize,
}

impl Harness {
    fn with(selected: Option<DateValue>) -> Self {
        Harness {
            picker: DatePickerState::new(selected),
            today: None,
            min: None,
            max: None,
            first_day: Weekday::Sunday,
            disable_weekends: false,
            selected_events: Vec::new(),
            escapes: 0,
        }
    }
}

fn view(s: &Harness, _: &mut Cx<Harness>) -> El {
    let k = Kit::neutral(true);
    let mut p = DatePicker::new(&s.picker)
        .key("cal")
        .first_day_of_week(s.first_day)
        .on_edit(|s: &mut Harness| &mut s.picker)
        .on_select(|s: &mut Harness, d| s.selected_events.push(d))
        .on_escape(|s: &mut Harness, _| s.escapes += 1);
    if let Some(t) = s.today {
        p = p.today(t);
    }
    if let Some(min) = s.min {
        p = p.min(min);
    }
    if let Some(max) = s.max {
        p = p.max(max);
    }
    if s.disable_weekends {
        p = p.is_disabled(|d| matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday));
    }
    col().padding(16.0).child(p.build(&k))
}

fn mount(s: Harness) -> Runtime<Harness> {
    let mut rt = Runtime::new(s, view, (360.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn el_info(rt: &Runtime<Harness>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focused_key(rt: &Runtime<Harness>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click(rt: &mut Runtime<Harness>, key: &str) {
    let r = el_info(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut Runtime<Harness>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

#[test]
fn month_and_year_navigation_buttons_and_bounds() {
    let mut h = Harness::with(DateValue::new(2026, 4, 15));
    h.min = DateValue::new(2026, 3, 1);
    h.max = DateValue::new(2026, 5, 31);
    let mut rt = mount(h);

    // Year navigation is disabled because 2025-04 and 2027-04 are outside [2026-03, 2026-05].
    assert!(!el_info(&rt, "cal-prev-year").focusable);
    assert!(!el_info(&rt, "cal-next-year").focusable);
    assert!(el_info(&rt, "cal-prev-month").focusable);
    assert!(el_info(&rt, "cal-next-month").focusable);

    // Clicking next-month moves to May 2026 and disables next-month.
    click(&mut rt, "cal-next-month");
    assert_eq!(rt.state.picker.year(), 2026);
    assert_eq!(rt.state.picker.month(), 5);
    assert!(!el_info(&rt, "cal-next-month").focusable);

    // Clicking prev-month twice moves to March 2026 and disables prev-month.
    click(&mut rt, "cal-prev-month");
    click(&mut rt, "cal-prev-month");
    assert_eq!(rt.state.picker.month(), 3);
    assert!(!el_info(&rt, "cal-prev-month").focusable);
}

#[test]
fn keyboard_arrows_page_home_end_enter_and_escape() {
    let mut h = Harness::with(DateValue::new(2026, 4, 15));
    h.first_day = Weekday::Monday;
    let mut rt = mount(h);

    // Focus April 15 (Wednesday) via click, then navigate by keyboard.
    click(&mut rt, "cal-day-2026-04-15");
    assert_eq!(rt.state.selected_events, vec![DateValue::new(2026, 4, 15).unwrap()]);

    // Right -> Apr 16, Down -> Apr 23, Left -> Apr 22, Up -> Apr 15.
    send_key(&mut rt, Key::Right, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-16"));
    send_key(&mut rt, Key::Down, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-23"));
    send_key(&mut rt, Key::Left, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-22"));
    send_key(&mut rt, Key::Up, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-15"));

    // Home / End respect Monday-first week (Apr 13..=Apr 19).
    send_key(&mut rt, Key::Home, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-13"));
    send_key(&mut rt, Key::End, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-19"));

    // PageDown -> May 19, PageUp -> Apr 19, Shift+PageDown -> 2027-04-19, Shift+PageUp -> 2026-04-19.
    send_key(&mut rt, Key::PageDown, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-05-19"));
    assert_eq!(rt.state.picker.month(), 5);
    send_key(&mut rt, Key::PageUp, Mods::default());
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-19"));

    let shift = Mods { shift: true, ..Mods::default() };
    send_key(&mut rt, Key::PageDown, shift);
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2027-04-19"));
    assert_eq!(rt.state.picker.year(), 2027);
    send_key(&mut rt, Key::PageUp, shift);
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-19"));

    // Enter selects focused date.
    send_key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.picker.selected(), DateValue::new(2026, 4, 19));
    assert_eq!(rt.state.selected_events.last().copied(), DateValue::new(2026, 4, 19));

    // Escape triggers on_escape.
    send_key(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.escapes, 1);
}

#[test]
fn disabled_dates_min_max_today_and_a11y_grid_roles() {
    let mut h = Harness::with(DateValue::new(2026, 4, 15));
    h.today = DateValue::new(2026, 4, 16);
    h.min = DateValue::new(2026, 4, 10);
    h.max = DateValue::new(2026, 4, 20);
    h.disable_weekends = true;
    let mut rt = mount(h);

    // Grid, columnheader, and gridcell roles.
    assert_eq!(el_info(&rt, "cal-grid").role, "grid");
    assert_eq!(el_info(&rt, "cal-wd-0").role, "columnheader");
    assert_eq!(el_info(&rt, "cal-wd-0").label.as_deref(), Some("Sunday"));
    let sel = el_info(&rt, "cal-day-2026-04-15");
    assert_eq!(sel.role, "gridcell");
    assert_eq!(sel.label.as_deref(), Some("Wednesday, April 15, 2026"));
    assert!(sel.item_selected);

    // Today cell exposes aria-current="date" in accessibility JSON.
    let a11y = rt.accessibility_json().to_string();
    assert!(a11y.contains("Thursday, April 16, 2026"), "expected today label in a11y tree");
    assert!(a11y.contains("\"current\":\"date\""), "expected aria-current=date in a11y tree: {a11y}");

    // Out-of-bounds day (Apr 9) and weekend day (Apr 18, Saturday) cannot be selected by click or Enter.
    click(&mut rt, "cal-day-2026-04-09");
    assert_eq!(rt.state.picker.selected(), DateValue::new(2026, 4, 15));
    click(&mut rt, "cal-day-2026-04-18");
    assert_eq!(rt.state.picker.selected(), DateValue::new(2026, 4, 15));
    assert!(rt.state.selected_events.is_empty());

    // Navigating via keyboard onto a disabled weekend cell and pressing Enter refuses selection.
    click(&mut rt, "cal-day-2026-04-17"); // Friday (enabled)
    assert_eq!(rt.state.picker.selected(), DateValue::new(2026, 4, 17));
    send_key(&mut rt, Key::Right, Mods::default()); // Saturday (disabled)
    assert_eq!(focused_key(&rt).as_deref(), Some("cal-day-2026-04-18"));
    send_key(&mut rt, Key::Enter, Mods::default());
    assert_eq!(rt.state.picker.selected(), DateValue::new(2026, 4, 17));
}

#[test]
fn localized_labels_render_japanese_heading_weekdays_days_and_nav() {
    struct JaApp {
        picker: DatePickerState,
    }
    fn ja_view(s: &JaApp, _: &mut Cx<JaApp>) -> El {
        let k = Kit::neutral(true);
        let ja = DateLabels::new()
            .months(["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"])
            .weekdays_short(["日", "月", "火", "水", "木", "金", "土"])
            .weekdays_full(["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"])
            .month_title_pattern("{year}年{month}")
            .day_label_pattern("{year}年{month}{day}日 ({weekday})")
            .prev_year("前年")
            .prev_month("前月")
            .next_month("翌月")
            .next_year("翌年")
            .calendar("カレンダー");
        col()
            .padding(16.0)
            .child(DatePicker::new(&s.picker).key("jcal").labels(ja).build(&k))
    }

    let d = DateValue::new(2026, 4, 15).unwrap();
    let mut rt = Runtime::new(
        JaApp { picker: DatePickerState::new(Some(d)) },
        ja_view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
    };

    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("2026年4月")));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("日")));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("水")));
    assert_eq!(find("jcal-grid").label.as_deref(), Some("カレンダー, 2026年4月"));
    assert_eq!(find("jcal-prev-year").label.as_deref(), Some("前年"));
    assert_eq!(find("jcal-prev-month").label.as_deref(), Some("前月"));
    assert_eq!(find("jcal-next-month").label.as_deref(), Some("翌月"));
    assert_eq!(find("jcal-next-year").label.as_deref(), Some("翌年"));
    assert_eq!(find("jcal-wd-0").label.as_deref(), Some("日曜日"));
    assert_eq!(find("jcal-wd-3").label.as_deref(), Some("水曜日"));
    assert_eq!(find("jcal-day-2026-04-15").label.as_deref(), Some("2026年4月15日 (水曜日)"));
}

struct RangeHarness {
    picker: DatePickerState,
    min: Option<DateValue>,
    max: Option<DateValue>,
    disable_weekends: bool,
    anchors: Vec<DateValue>,
    ranges: Vec<DateRange>,
    single_selects: Vec<DateValue>,
    escapes: usize,
}

impl RangeHarness {
    fn new(selected: Option<DateRange>, year: i32, month: u8) -> Self {
        let picker = match selected {
            Some(r) => DatePickerState::new_range(Some(r)),
            None => DatePickerState::for_month_range(year, month),
        };
        RangeHarness {
            picker,
            min: None,
            max: None,
            disable_weekends: false,
            anchors: Vec::new(),
            ranges: Vec::new(),
            single_selects: Vec::new(),
            escapes: 0,
        }
    }
}

fn range_view(s: &RangeHarness, _: &mut Cx<RangeHarness>) -> El {
    let k = Kit::neutral(true);
    let mut p = DatePicker::new(&s.picker)
        .key("rcal")
        .on_edit(|s: &mut RangeHarness| &mut s.picker)
        .on_select(|s: &mut RangeHarness, d| s.single_selects.push(d))
        .on_range_anchor(|s: &mut RangeHarness, d| s.anchors.push(d))
        .on_select_range(|s: &mut RangeHarness, r| s.ranges.push(r))
        .on_escape(|s: &mut RangeHarness, _| s.escapes += 1);
    if let Some(min) = s.min {
        p = p.min(min);
    }
    if let Some(max) = s.max {
        p = p.max(max);
    }
    if s.disable_weekends {
        p = p.is_disabled(|d| matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday));
    }
    col().padding(16.0).child(p.build(&k))
}

fn mount_range(s: RangeHarness) -> Runtime<RangeHarness> {
    let mut rt = Runtime::new(s, range_view, (360.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn range_el_info(rt: &Runtime<RangeHarness>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn range_click(rt: &mut Runtime<RangeHarness>, key: &str) {
    let r = range_el_info(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn range_hover(rt: &mut Runtime<RangeHarness>, key: &str) {
    let r = range_el_info(rt, key).rect;
    rt.pointer_move(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
}

fn range_key(rt: &mut Runtime<RangeHarness>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn kit_range_picker_forward_reverse_hover_preview_and_single_day() {
    let mut rt = mount_range(RangeHarness::new(None, 2026, 4));

    // Forward two-click range with hover preview.
    range_click(&mut rt, "rcal-day-2026-04-10");
    assert_eq!(rt.state.anchors, vec![DateValue::new(2026, 4, 10).unwrap()]);
    assert!(rt.state.ranges.is_empty());
    assert!(rt.state.single_selects.is_empty());

    range_hover(&mut rt, "rcal-day-2026-04-14");
    assert_eq!(
        rt.state.picker.preview_range(),
        Some(DateRange::new(
            DateValue::new(2026, 4, 10).unwrap(),
            DateValue::new(2026, 4, 14).unwrap(),
        ))
    );

    range_click(&mut rt, "rcal-day-2026-04-14");
    let fwd = DateRange::new(
        DateValue::new(2026, 4, 10).unwrap(),
        DateValue::new(2026, 4, 14).unwrap(),
    );
    assert_eq!(rt.state.ranges, vec![fwd]);
    for day in 10..=14 {
        assert!(
            range_el_info(&rt, &format!("rcal-day-2026-04-{day:02}")).item_selected,
            "expected Apr {day} to be selected"
        );
    }
    assert!(!range_el_info(&rt, "rcal-day-2026-04-09").item_selected);
    assert!(!range_el_info(&rt, "rcal-day-2026-04-15").item_selected);

    // Reverse two-click range: anchor Apr 22, hover and click earlier Apr 18.
    range_click(&mut rt, "rcal-day-2026-04-22");
    range_hover(&mut rt, "rcal-day-2026-04-18");
    let rev = DateRange {
        start: DateValue::new(2026, 4, 18).unwrap(),
        end: DateValue::new(2026, 4, 22).unwrap(),
    };
    assert_eq!(rt.state.picker.preview_range(), Some(rev));
    range_click(&mut rt, "rcal-day-2026-04-18");
    assert_eq!(rt.state.picker.selected_range(), Some(rev));
    assert_eq!(rt.state.ranges.last().copied(), Some(rev));

    // Single-day range: pick Apr 15 twice.
    range_click(&mut rt, "rcal-day-2026-04-15");
    range_click(&mut rt, "rcal-day-2026-04-15");
    let single = DateRange::single(DateValue::new(2026, 4, 15).unwrap());
    assert_eq!(rt.state.picker.selected_range(), Some(single));
    assert!(range_el_info(&rt, "rcal-day-2026-04-15").item_selected);
    assert_eq!(
        range_el_info(&rt, "rcal-day-2026-04-15").description.as_deref(),
        Some("Range start and end")
    );
    assert!(!range_el_info(&rt, "rcal-day-2026-04-14").item_selected);
    assert!(!range_el_info(&rt, "rcal-day-2026-04-16").item_selected);
}

#[test]
fn kit_range_picker_keyboard_cross_month_and_disabled_bounds() {
    let mut h = RangeHarness::new(None, 2026, 4);
    h.min = DateValue::new(2026, 4, 10);
    h.max = DateValue::new(2026, 5, 10);
    h.disable_weekends = true;
    let mut rt = mount_range(h);

    // Out-of-bounds (Apr 9) and weekend (Apr 18, Saturday) cannot start a range.
    range_click(&mut rt, "rcal-day-2026-04-09");
    range_click(&mut rt, "rcal-day-2026-04-18");
    assert_eq!(rt.state.picker.range_anchor(), None);
    assert!(rt.state.ranges.is_empty());

    // Anchor on Friday Apr 17 via click, move right onto disabled Saturday Apr 18, Enter refused.
    range_click(&mut rt, "rcal-day-2026-04-17");
    assert_eq!(rt.state.picker.range_anchor(), DateValue::new(2026, 4, 17));
    range_key(&mut rt, Key::Right);
    range_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.picker.selected_range(), None);
    assert_eq!(rt.state.picker.range_anchor(), DateValue::new(2026, 4, 17));

    // PageDown clamps to max (May 10, Sunday - disabled), then Left moves to May 8 (Friday - enabled).
    range_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.picker.month(), 5);
    assert_eq!(rt.state.picker.focused(), DateValue::new(2026, 5, 10).unwrap());
    range_key(&mut rt, Key::Left); // May 9 (Saturday, disabled)
    range_key(&mut rt, Key::Left); // May 8 (Friday, enabled)
    let expected = DateRange::new(
        DateValue::new(2026, 4, 17).unwrap(),
        DateValue::new(2026, 5, 8).unwrap(),
    );
    assert_eq!(rt.state.picker.preview_range(), Some(expected));

    // Enter commits the cross-month range.
    range_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.picker.selected_range(), Some(expected));
    assert!(range_el_info(&rt, "rcal-day-2026-05-08").item_selected);
    assert!(range_el_info(&rt, "rcal-day-2026-05-01").item_selected);
    // Disabled weekend day inside the span remains non-selected and aria-disabled.
    assert!(!range_el_info(&rt, "rcal-day-2026-05-02").item_selected);
}

#[test]
fn year_navigation_false_omits_year_buttons_but_keeps_month_and_keyboard_year_paging() {
    struct App {
        picker: DatePickerState,
    }
    fn view_month_only(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().padding(8.0).child(
            DatePicker::new(&s.picker)
                .key("mcal")
                .year_navigation(false)
                .on_edit(|s: &mut App| &mut s.picker)
                .build(&k),
        )
    }

    let mut rt = Runtime::new(
        App { picker: DatePickerState::new(DateValue::new(2026, 4, 15)) },
        view_month_only,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let has = |rt: &Runtime<App>, key: &str| rt.elements().iter().any(|e| e.key.as_deref() == Some(key));
    let click = |rt: &mut Runtime<App>, key: &str| {
        let r = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
            .rect;
        rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.frame(1.0 / 60.0);
    };

    assert!(!has(&rt, "mcal-prev-year"));
    assert!(!has(&rt, "mcal-next-year"));
    assert!(has(&rt, "mcal-prev-month"));
    assert!(has(&rt, "mcal-next-month"));

    click(&mut rt, "mcal-next-month");
    assert_eq!(rt.state.picker.month(), 5);

    click(&mut rt, "mcal-day-2026-05-15");
    rt.key(KeyEvent { key: Key::PageDown, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.picker.year(), 2027);
}
