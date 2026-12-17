//! Headless tests for locale-derived date/time formats, unpadded digit entry, per-gap/trailing
//! separators, order-independent builder precedence, and clipboard paste on `DateField`,
//! `TimeField`, `DateTimeField`, and `DatePicker`.

use rune::{ClipboardContent, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::*;
use crate::root;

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

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find_el(rt, key).rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn deliver_paste<S: 'static>(rt: &mut Runtime<S>, text: &str) {
    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 1, "expected one clipboard read request");
    assert!(rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new(text)));
    rt.frame(1.0 / 60.0);
}

#[test]
fn date_field_locale_separators_trailing_and_unpadded_leading_zero() {
    struct App {
        date: DateFieldState,
        locale: &'static str,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let sep_idx = std::cell::Cell::new(0usize);
        let field = DateField::new(&s.date)
            .key("df")
            .locale(s.locale)
            .render_segment(|seg| {
                row().size(28.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
            })
            .render_separator_str(move |sep| {
                let i = sep_idx.get();
                sep_idx.set(i + 1);
                row().key(format!("sep-{i}:{sep}")).child(text(sep.to_owned()).a11y_hidden())
            })
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        root(col().padding(8.0).child(field), layer)
    }

    // Hungarian (`hu-HU`): YMD with `". "` gaps and trailing `"."`, padded month & day.
    let mut rt = Runtime::new(
        App {
            date: DateFieldState::new(DateValue::new(2026, 3, 9)),
            locale: "hu-HU",
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "df-month").unwrap()["value"], "03");
    assert_eq!(find_a11y(&tree, "df-day").unwrap()["value"], "09");
    assert!(rt.find("sep-0:. ").is_some());
    assert!(rt.find("sep-1:. ").is_some());
    assert!(rt.find("sep-2:.").is_some());

    // US (`en-US`): MDY unpadded (`"3"` / `"9"`), while typing `'0'` preserves `"0"` mid-entry.
    rt.update(|s, _| s.locale = "en-US");
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "df-month").unwrap()["value"], "3");
    assert_eq!(find_a11y(&tree, "df-day").unwrap()["value"], "9");
    assert!(rt.find("sep-0:/").is_some());
    assert!(rt.find("sep-1:/").is_some());
    assert!(rt.find("sep-2:.").is_none());

    click_key(&mut rt, "df-month");
    send_key(&mut rt, Key::Text("0".into()), Mods::default());
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "df-month").unwrap()["value"], "0");
    send_key(&mut rt, Key::Text("4".into()), Mods::default());
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 4, 9));
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "df-month").unwrap()["value"], "4");
}

#[test]
fn date_time_and_date_fields_support_clipboard_paste_and_dot_separator() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
        commits: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .locale("de-DE")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.date)
            .on_commit(|s: &mut App, _| s.commits += 1)
            .build(&mut layer);
        let tf = TimeField::new(&s.time)
            .key("tf")
            .locale("en-US")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.time)
            .on_commit(|s: &mut App, _| s.commits += 1)
            .build();
        let dtf = DateTimeField::new(&s.dt)
            .key("dtf")
            .locale("de-DE")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.dt)
            .on_commit(|s: &mut App, _| s.commits += 1)
            .build();
        root(col().padding(8.0).gap(8.0).child(df).child(tf).child(dtf), layer)
    }

    let mut rt = Runtime::new(
        App {
            date: DateFieldState::empty(),
            time: TimeFieldState::empty(),
            dt: DateTimeFieldState::empty(),
            commits: 0,
        },
        view,
        (420.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // DateField paste with Cmd/Ctrl+V in `de-DE` format + BiDi marks.
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "\u{200E}09.03.2026");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 9));

    // Invalid paste leaves value intact without extra commit.
    let prev_commits = rt.state.commits;
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "not-a-date");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 9));
    assert_eq!(rt.state.commits, prev_commits);

    // TimeField paste with Shift+Insert (12-hour AM/PM string).
    click_key(&mut rt, "tf-hour");
    let shift = Mods { shift: true, ..Mods::default() };
    send_key(&mut rt, Key::Insert, shift);
    deliver_paste(&mut rt, "2:45 PM");
    assert_eq!(rt.state.time.value(), TimeValue::hm(14, 45));

    // DateTimeField: typing `.` advances across date segments, and paste accepts `de-DE` date-time.
    click_key(&mut rt, "dtf-day");
    send_key(&mut rt, Key::Text(".".into()), Mods::default());
    assert_eq!(
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
        Some("dtf-month"),
    );
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "15.04.2026 16:20");
    assert_eq!(
        rt.state.dt.value(),
        Some(DateTimeValue::new(
            DateValue::new(2026, 4, 15).unwrap(),
            TimeValue::hm(16, 20).unwrap(),
        )),
    );
}

#[test]
fn locale_precedence_is_order_independent_for_hour_cycle_and_first_day() {
    struct App {
        time: TimeFieldState,
        picker: DatePickerState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .padding(8.0)
            .gap(8.0)
            // Explicit hour_cycle BEFORE locale must still beat locale.
            .child(
                TimeField::new(&s.time)
                    .key("t1")
                    .hour_cycle(HourCycle::H24)
                    .locale("en-US")
                    .build(),
            )
            // Locale alone sets H12 for en-US.
            .child(TimeField::new(&s.time).key("t2").locale("en-US").build())
            // Explicit first_day_of_week BEFORE locale must still beat locale.
            .child(
                DatePicker::new(&s.picker)
                    .key("p1")
                    .first_day_of_week(Weekday::Wednesday)
                    .locale("de-DE")
                    .build(),
            )
            // Locale alone sets Monday for de-DE.
            .child(DatePicker::new(&s.picker).key("p2").locale("de-DE").build())
    }

    let mut rt = Runtime::new(
        App {
            time: TimeFieldState::new(TimeValue::hm(14, 30)),
            picker: DatePickerState::new(DateValue::new(2026, 4, 15)),
        },
        view,
        (420.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(rt.find("t1-period").is_none());
    assert!(rt.find("t2-period").is_some());

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "p1-wd-0").unwrap()["name"], "Wednesday");
    assert_eq!(find_a11y(&tree, "p2-wd-0").unwrap()["name"], "Monday");
}

#[test]
fn async_paste_revalidates_read_only_and_partial_dt_paste_settles_typing() {
    struct App {
        date: DateFieldState,
        dt: DateTimeFieldState,
        read_only: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .locale("de-DE")
            .read_only(s.read_only)
            // Backwards-compatible &'static str separator closure still compiles cleanly.
            .render_separator(|sep: &'static str| text(sep).a11y_hidden())
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        let dtf = DateTimeField::new(&s.dt)
            .key("dtf")
            .locale("de-DE")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.dt)
            .build();
        root(col().padding(8.0).gap(8.0).child(df).child(dtf), layer)
    }

    let initial = DateValue::new(2026, 1, 1);
    let mut rt = Runtime::new(
        App {
            date: DateFieldState::new(initial),
            dt: DateTimeFieldState::new(Some(DateTimeValue::new(
                initial.unwrap(),
                TimeValue::hm(10, 0).unwrap(),
            ))),
            read_only: false,
        },
        view,
        (420.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Queue clipboard read while writable, then switch to read_only before completion -> ignored!
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Command('v'), Mods::default());
    rt.update(|s, _| s.read_only = true);
    rt.frame(1.0 / 60.0);
    deliver_paste(&mut rt, "09.03.2026");
    assert_eq!(rt.state.date.value(), initial);

    // Partial date-only paste into DateTimeField mid-typing settles stale typing buffer.
    click_key(&mut rt, "dtf-day");
    send_key(&mut rt, Key::Text("2".into()), Mods::default());
    assert!(matches!(rt.state.dt.phase(), SegmentEditPhase::Typing { .. }));
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "09.03.2026");
    assert!(!matches!(rt.state.dt.phase(), SegmentEditPhase::Typing { .. }));
    assert_eq!(rt.state.dt.date(), DateValue::new(2026, 3, 9));
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "dtf-day").unwrap()["value"], "09");
}

#[test]
fn async_paste_uses_latest_tightened_bounds_and_disabled_predicate() {
    struct App {
        date: DateFieldState,
        max: Option<DateValue>,
        block_mar9: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut f = DateField::new(&s.date)
            .key("df")
            .locale("de-DE")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.date);
        if let Some(max) = s.max {
            f = f.max(max);
        }
        if s.block_mar9 {
            let blocked = DateValue::new(2026, 3, 9).unwrap();
            f = f.is_date_disabled(move |d| d == blocked);
        }
        root(col().padding(8.0).child(f.build(&mut layer)), layer)
    }

    let initial = DateValue::new(2026, 1, 1);
    let mut rt = Runtime::new(
        App {
            date: DateFieldState::new(initial),
            max: DateValue::new(2026, 12, 31),
            block_mar9: false,
        },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Queue paste while max is Dec 31, tighten max to Mar 5 before completion -> clamps to Mar 5!
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Command('v'), Mods::default());
    rt.update(|s, _| s.max = DateValue::new(2026, 3, 5));
    rt.frame(1.0 / 60.0);
    deliver_paste(&mut rt, "09.03.2026");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 5));

    // Queue paste while Mar 9 is allowed, then disable Mar 9 before completion -> rejected!
    rt.update(|s, _| s.max = DateValue::new(2026, 12, 31));
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Command('v'), Mods::default());
    rt.update(|s, _| s.block_mar9 = true);
    rt.frame(1.0 / 60.0);
    deliver_paste(&mut rt, "09.03.2026");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 5));

    // Replacing the field state mid-async read (even if the replacement field is focused at the
    // same key) must never apply the stale clipboard paste into the replacement field!
    let replacement = DateValue::new(2026, 6, 15);
    rt.update(|s, _| s.block_mar9 = false);
    rt.frame(1.0 / 60.0);
    send_key(&mut rt, Key::Command('v'), Mods::default());
    rt.update(move |s, _| s.date = DateFieldState::new(replacement));
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "df-day");
    deliver_paste(&mut rt, "09.03.2026");
    assert_eq!(rt.state.date.value(), replacement);
}

#[test]
fn async_paste_drops_on_unmount_and_isolates_identical_prefixes_across_runtimes() {
    struct App {
        date: DateFieldState,
        mounted: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let content = if s.mounted {
            DateField::new(&s.date)
                .key("shared-df")
                .locale("de-DE")
                .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
                .on_edit(|s: &mut App| &mut s.date)
                .build(&mut layer)
        } else {
            row().key("empty")
        };
        root(col().padding(8.0).child(content), layer)
    }

    // 1. Unmounting a focused field mid-async paste drops the paste cleanly (even if remounted).
    let initial = DateValue::new(2026, 2, 10);
    let mut rt_unmount = Runtime::new(
        App { date: DateFieldState::new(initial), mounted: true },
        view,
        (360.0, 140.0),
        Env::new(true, 1.0),
    );
    rt_unmount.frame(0.0);
    click_key(&mut rt_unmount, "shared-df-day");
    send_key(&mut rt_unmount, Key::Command('v'), Mods::default());
    rt_unmount.update(|s, _| s.mounted = false);
    rt_unmount.frame(1.0 / 60.0);
    deliver_paste(&mut rt_unmount, "09.03.2026");
    assert_eq!(rt_unmount.state.date.value(), initial);

    // 2. Two independent Runtimes sharing the exact same key prefix ("shared-df") do not evict or
    //    interfere with each other's in-flight async clipboard pastes.
    let mut rt_a = Runtime::new(
        App { date: DateFieldState::new(initial), mounted: true },
        view,
        (360.0, 140.0),
        Env::new(true, 1.0),
    );
    let mut rt_b = Runtime::new(
        App { date: DateFieldState::new(initial), mounted: true },
        view,
        (360.0, 140.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    click_key(&mut rt_a, "shared-df-day");
    send_key(&mut rt_a, Key::Command('v'), Mods::default());

    // Mounting/updating rt_b with identical prefix "shared-df" must NOT invalidate rt_a's paste!
    click_key(&mut rt_b, "shared-df-day");
    send_key(&mut rt_b, Key::Command('v'), Mods::default());

    deliver_paste(&mut rt_a, "09.03.2026");
    deliver_paste(&mut rt_b, "15.04.2026");
    assert_eq!(rt_a.state.date.value(), DateValue::new(2026, 3, 9));
    assert_eq!(rt_b.state.date.value(), DateValue::new(2026, 4, 15));
}

#[test]
fn date_field_unpadded_year_draft_preserves_leading_zeros_and_month_padding() {
    struct App {
        date: DateFieldState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .render_segment(|seg| {
                row().size(32.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
            })
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        root(col().padding(8.0).child(df), layer)
    }

    let mut rt = Runtime::new(
        App { date: DateFieldState::empty() },
        view,
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Active year draft renders without leading zeros: "2" -> "20" -> "202" -> "2026".
    click_key(&mut rt, "df-year");
    for (digit, expected) in [("2", "2"), ("0", "20"), ("2", "202"), ("6", "2026")] {
        send_key(&mut rt, Key::Text(digit.into()), Mods::default());
        let tree = rt.accessibility_json();
        assert_eq!(find_a11y(&tree, "df-year").unwrap()["value"], expected);
    }

    // Typed leading zeros remain visible during entry ("0" -> "00" -> "004" -> "0045").
    click_key(&mut rt, "df-year");
    for (digit, expected) in [("0", "0"), ("0", "00"), ("4", "004"), ("5", "0045")] {
        send_key(&mut rt, Key::Text(digit.into()), Mods::default());
        let tree = rt.accessibility_json();
        assert_eq!(find_a11y(&tree, "df-year").unwrap()["value"], expected);
    }

    // Padded month keeps 2-digit width during active typing.
    click_key(&mut rt, "df-month");
    send_key(&mut rt, Key::Text("1".into()), Mods::default());
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "df-month").unwrap()["value"], "01");
}

#[test]
fn date_and_time_fields_swallow_single_separator_after_auto_advance() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .locale("de-DE")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        let tf = TimeField::new(&s.time)
            .key("tf")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.time)
            .build();
        root(col().padding(8.0).gap(8.0).child(df).child(tf), layer)
    }

    let mut rt = Runtime::new(
        App { date: DateFieldState::empty(), time: TimeFieldState::empty() },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Full DMY typing with separators ("24.03.2026") swallows each immediate dot after auto-advance.
    click_key(&mut rt, "df-day");
    for ch in "24.03.2026".chars() {
        send_key(&mut rt, Key::Text(ch.to_string()), Mods::default());
    }
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 24));

    // Partial single-digit advance ("2.3.2026") still works: "2." advances from Typing, "3" auto-advances and swallows ".".
    click_key(&mut rt, "df-day");
    for ch in "2.3.2026".chars() {
        send_key(&mut rt, Key::Text(ch.to_string()), Mods::default());
    }
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 2));

    // Double separator ("24..") swallows the first dot and advances past month on the second.
    click_key(&mut rt, "df-day");
    for ch in "24.".chars() {
        send_key(&mut rt, Key::Text(ch.to_string()), Mods::default());
    }
    assert_eq!(rt.state.date.phase(), SegmentEditPhase::Focused { segment: DateSegment::Month });
    send_key(&mut rt, Key::Text(".".into()), Mods::default());
    assert_eq!(rt.state.date.phase(), SegmentEditPhase::Focused { segment: DateSegment::Year });

    // Key::Right on last segment settles AutoAdvanced into Focused.
    click_key(&mut rt, "df-month");
    send_key(&mut rt, Key::Text("0".into()), Mods::default());
    send_key(&mut rt, Key::Text("4".into()), Mods::default());
    assert_eq!(
        rt.state.date.phase(),
        SegmentEditPhase::AutoAdvanced { segment: DateSegment::Year }
    );
    send_key(&mut rt, Key::Right, Mods::default());
    assert_eq!(rt.state.date.phase(), SegmentEditPhase::Focused { segment: DateSegment::Year });

    // TimeField typing "14:35" swallows the colon after auto-advancing from Hour to Minute.
    click_key(&mut rt, "tf-hour");
    for ch in "14:35".chars() {
        send_key(&mut rt, Key::Text(ch.to_string()), Mods::default());
    }
    assert_eq!(rt.state.time.value(), TimeValue::hm(14, 35));
}

#[test]
fn date_time_field_consumes_space_after_date_auto_advance_and_keeps_ordinary_hour_space() {
    struct App {
        dt: DateTimeFieldState,
        bubbled: Vec<Key>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let dtf = DateTimeField::new(&s.dt)
            .key("dtf")
            .locale("de-DE")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.dt)
            .build();
        col()
            .padding(8.0)
            .on_key(|s: &mut App, ev: &KeyEvent, _| {
                s.bubbled.push(ev.key.clone());
                false
            })
            .child(dtf)
    }

    let mut rt = Runtime::new(
        App { dt: DateTimeFieldState::empty(), bubbled: Vec::new() },
        view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Typing "24.03.2026 14:30" swallows "." after Day/Month, consumes " " after Year into Hour
    // (without bubbling to parent on_key), and swallows ":" after Hour into Minute.
    click_key(&mut rt, "dtf-day");
    for ch in "24.03.2026 14:30".chars() {
        send_key(&mut rt, Key::Text(ch.to_string()), Mods::default());
    }
    assert_eq!(
        rt.state.dt.value(),
        Some(DateTimeValue::new(
            DateValue::new(2026, 3, 24).unwrap(),
            TimeValue::hm(14, 30).unwrap(),
        ))
    );
    assert!(rt.state.bubbled.is_empty(), "expected space separator to be consumed, got {:?}", rt.state.bubbled);

    // Ordinary space when Hour is Focused (not AutoAdvanced) must not advance out of Hour.
    click_key(&mut rt, "dtf-hour");
    send_key(&mut rt, Key::Text(" ".into()), Mods::default());
    assert_eq!(
        rt.state.dt.phase(),
        SegmentEditPhase::Focused { segment: DateTimeSegment::Time(TimeSegment::Hour) }
    );
    assert_eq!(rt.state.bubbled, vec![Key::Text(" ".into())]);
}

#[test]
fn auto_advance_records_phase_before_on_change_replaces_field() {
    struct App {
        date: DateFieldState,
        mounted: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let content = if s.mounted {
            DateField::new(&s.date)
                .key("df")
                .locale("de-DE")
                .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
                .on_edit(|s: &mut App| &mut s.date)
                .on_change(|s: &mut App, _| {
                    s.date = DateFieldState::empty();
                    s.mounted = false;
                })
                .build(&mut layer)
        } else {
            row().key("empty")
        };
        root(col().padding(8.0).child(content), layer)
    }

    let mut rt = Runtime::new(
        App { date: DateFieldState::new(DateValue::new(2026, 1, 1)), mounted: true },
        view,
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Typing '4' into Day completes Day and triggers on_change (which replaces & unmounts the
    // field). The replacement state's phase must stay Idle rather than being overwritten with
    // AutoAdvanced(Month).
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Text("4".into()), Mods::default());
    assert!(!rt.state.mounted);
    assert_eq!(rt.state.date.phase(), SegmentEditPhase::Idle);
}

#[test]
fn on_paste_rejected_fires_only_for_live_rejected_pastes() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
        read_only: bool,
        rejected: Vec<String>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let blocked = DateValue::new(2026, 3, 9).unwrap();
        let df = DateField::new(&s.date)
            .key("df")
            .locale("de-DE")
            .read_only(s.read_only)
            .is_date_disabled(move |d| d == blocked)
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.date)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(format!("date:{raw}")))
            .build(&mut layer);
        let tf = TimeField::new(&s.time)
            .key("tf")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.time)
            .on_paste_rejected_handler(std::rc::Rc::new(|s, raw, _| {
                s.downcast::<App>().rejected.push(format!("time:{raw}"));
            }))
            .build();
        let dtf = DateTimeField::new(&s.dt)
            .key("dtf")
            .locale("de-DE")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.dt)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(format!("dt:{raw}")))
            .build();
        root(col().padding(8.0).gap(8.0).child(df).child(tf).child(dtf), layer)
    }

    let mut rt = Runtime::new(
        App {
            date: DateFieldState::empty(),
            time: TimeFieldState::empty(),
            dt: DateTimeFieldState::empty(),
            read_only: false,
            rejected: Vec::new(),
        },
        view,
        (420.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Unparseable & disabled-date pastes on DateField invoke on_paste_rejected.
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "not-a-date");
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "09.03.2026");

    // Relaxed spaces & unpadded ISO pastes are accepted (no rejection callback).
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "10. 3. 2026");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 10));
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "2026-3-11");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 3, 11));

    // Mid-flight read_only guard suppresses on_paste_rejected for stale paste.
    send_key(&mut rt, Key::Command('v'), Mods::default());
    rt.update(|s, _| s.read_only = true);
    rt.frame(1.0 / 60.0);
    deliver_paste(&mut rt, "stale-ro");
    rt.update(|s, _| s.read_only = false);
    rt.frame(1.0 / 60.0);

    // Mid-flight blur suppresses on_paste_rejected.
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Command('v'), Mods::default());
    click_key(&mut rt, "tf-hour");
    deliver_paste(&mut rt, "stale-blur");

    // TimeField rejected paste fires on_paste_rejected_handler.
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "bad-time");

    // DateTimeField: valid partial date-only paste does NOT trigger on_paste_rejected,
    // while invalid paste does.
    click_key(&mut rt, "dtf-day");
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "10.03.2026");
    assert_eq!(rt.state.dt.date(), DateValue::new(2026, 3, 10));
    send_key(&mut rt, Key::Command('v'), Mods::default());
    deliver_paste(&mut rt, "garbage");

    assert_eq!(
        rt.state.rejected,
        vec![
            "date:not-a-date".to_owned(),
            "date:09.03.2026".to_owned(),
            "time:bad-time".to_owned(),
            "dt:garbage".to_owned(),
        ]
    );
}

#[test]
fn headless_date_picker_and_popover_year_navigation_false_omits_year_buttons() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct App {
        picker: DatePickerState,
        date: DateFieldState,
        nav_seen: Rc<RefCell<Vec<CalendarNavAction>>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        s.nav_seen.borrow_mut().clear();
        let nav_log = Rc::clone(&s.nav_seen);
        let dp = DatePicker::new(&s.picker)
            .key("dp")
            .year_navigation(false)
            .render_nav(move |nav| {
                nav_log.borrow_mut().push(nav.action);
                row().size(20.0, 20.0).child(text(nav.action.default_text()).a11y_hidden())
            })
            .on_edit(|s: &mut App| &mut s.picker)
            .build();
        let (df_el, pop) = DateField::new(&s.date)
            .key("dfp")
            .render_segment(|seg| row().size(28.0, 20.0).child(text(seg.display.to_owned())))
            .on_edit(|s: &mut App| &mut s.date)
            .build_parts();
        let df_mounted = match pop {
            Some(p) => {
                assert!(p.shows_year_navigation());
                let p = p.year_navigation(false);
                assert!(!p.shows_year_navigation());
                p.build_popover(df_el, None, &mut layer)
            }
            None => df_el,
        };
        root(col().padding(8.0).gap(8.0).child(dp).child(df_mounted), layer)
    }

    let d = DateValue::new(2026, 4, 15);
    let nav_seen = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            picker: DatePickerState::new(d),
            date: DateFieldState::new(d),
            nav_seen: Rc::clone(&nav_seen),
        },
        view,
        (420.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // render_nav never receives PrevYear/NextYear and no year button elements exist.
    assert_eq!(*nav_seen.borrow(), vec![CalendarNavAction::PrevMonth, CalendarNavAction::NextMonth]);
    let has_key = |rt: &Runtime<App>, k: &str| rt.elements().iter().any(|e| e.key.as_deref() == Some(k));
    assert!(!has_key(&rt, "dp-prev-year"));
    assert!(!has_key(&rt, "dp-next-year"));
    assert!(has_key(&rt, "dp-prev-month"));
    assert!(has_key(&rt, "dp-next-month"));

    // Shift+PageDown on a day cell still pages years when year buttons are hidden.
    click_key(&mut rt, "dp-day-2026-04-15");
    send_key(&mut rt, Key::PageDown, Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.picker.year(), 2027);

    // DatePickerPopover::year_navigation(false) omits year buttons inside the popover calendar.
    click_key(&mut rt, "dfp-picker");
    assert!(rt.state.date.is_picker_open());
    assert!(!has_key(&rt, "dfp-calendar-prev-year"));
    assert!(!has_key(&rt, "dfp-calendar-next-year"));
    assert!(has_key(&rt, "dfp-calendar-prev-month"));
    assert!(has_key(&rt, "dfp-calendar-next-month"));
}