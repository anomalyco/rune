use rune::a11y::{Action, ActionData};
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::*;

struct Harness {
    time: TimeFieldState,
    cycle: HourCycle,
    show_seconds: bool,
    minute_step: u8,
    second_step: u8,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
    allow_empty: bool,
    read_only: bool,
    disabled: bool,
    rtl: bool,
    changes: Vec<Option<TimeValue>>,
    commits: Vec<Option<TimeValue>>,
    focus_events: Vec<bool>,
}

impl Harness {
    fn with(val: Option<TimeValue>) -> Self {
        Harness {
            time: TimeFieldState::new(val),
            cycle: HourCycle::H24,
            show_seconds: false,
            minute_step: 1,
            second_step: 1,
            min: None,
            max: None,
            allow_empty: true,
            read_only: false,
            disabled: false,
            rtl: false,
            changes: Vec::new(),
            commits: Vec::new(),
            focus_events: Vec::new(),
        }
    }
}

fn view(s: &Harness, _: &mut Cx<Harness>) -> El {
    let k = Kit::neutral(true);
    let mut tf = TimeField::new(&s.time)
        .key("tf")
        .label("Alarm time")
        .description("Local wall-clock time")
        .hour_cycle(s.cycle)
        .show_seconds(s.show_seconds)
        .minute_step(s.minute_step)
        .second_step(s.second_step)
        .allow_empty(s.allow_empty)
        .read_only(s.read_only)
        .disabled(s.disabled)
        .on_edit(|s: &mut Harness| &mut s.time)
        .on_change(|s: &mut Harness, v| s.changes.push(v))
        .on_commit(|s: &mut Harness, v| s.commits.push(v))
        .on_focus_change(|s: &mut Harness, f, _| s.focus_events.push(f));
    if let Some(min) = s.min {
        tf = tf.min(min);
    }
    if let Some(max) = s.max {
        tf = tf.max(max);
    }
    let mut root = col()
        .padding(16.0)
        .gap(12.0)
        .child(tf.build(&k))
        .child(rune::el().key("after").size(80.0, 24.0).focusable(true));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn mount(s: Harness) -> Runtime<Harness> {
    let mut rt = Runtime::new(s, view, (360.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    for child in node.get("children").and_then(|c| c.as_array()).into_iter().flatten() {
        if let Some(found) = find_a11y(child, key) {
            return Some(found);
        }
    }
    None
}

fn a11y_val<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<String> {
    let tree = rt.accessibility_json();
    find_a11y(&tree, key)?.get("value")?.as_str().map(str::to_owned)
}

fn el_info<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn focus_seg(rt: &mut Runtime<Harness>, key: &str) {
    let r = el_info(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut Runtime<Harness>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn type_str(rt: &mut Runtime<Harness>, s: &str) {
    for ch in s.chars() {
        send_key(rt, Key::Text(ch.to_string()));
    }
}

#[test]
fn twenty_four_hour_digit_entry_auto_advances_and_clamps() {
    let mut rt = mount(Harness::with(None));
    focus_seg(&mut rt, "tf-hour");
    assert!(rt.state.time.is_focused());

    // Typing 1 then 4 sets 14 and auto-advances to minute.
    type_str(&mut rt, "14");
    assert_eq!(rt.state.time.value(), None, "still missing minute");
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-minute"));

    // Typing 3 then 5 sets minute 35 and emits complete TimeValue.
    type_str(&mut rt, "35");
    assert_eq!(rt.state.time.value(), TimeValue::hm(14, 35));
    assert_eq!(rt.state.changes.last().copied().flatten(), TimeValue::hm(14, 35));

    // Typing single digit >= 3 in hour commits immediately and advances.
    send_key(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-hour"));
    type_str(&mut rt, "7");
    assert_eq!(rt.state.time.value(), TimeValue::hm(7, 35));
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-minute"));

    // Typing 2 then 9 in 24h hour clamps to 23 and advances.
    send_key(&mut rt, Key::Left);
    type_str(&mut rt, "29");
    assert_eq!(rt.state.time.value(), TimeValue::hm(23, 35));
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-minute"));
}

#[test]
fn twelve_hour_am_pm_editing_and_cycle_switch_preserves_time() {
    let mut h = Harness::with(TimeValue::hm(14, 30));
    h.cycle = HourCycle::H12;
    let mut rt = mount(h);

    // 14:30 displays as 02:30 PM.
    assert_eq!(a11y_val(&rt, "tf-hour").as_deref(), Some("02"));
    assert_eq!(a11y_val(&rt, "tf-minute").as_deref(), Some("30"));
    assert_eq!(a11y_val(&rt, "tf-period").as_deref(), Some("PM"));

    // Toggle period with "a" -> 02:30 AM (02:30).
    focus_seg(&mut rt, "tf-period");
    type_str(&mut rt, "a");
    assert_eq!(rt.state.time.value(), TimeValue::hm(2, 30));
    assert_eq!(a11y_val(&rt, "tf-period").as_deref(), Some("AM"));

    // Up/Down toggles AM <-> PM.
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), TimeValue::hm(14, 30));
    assert_eq!(a11y_val(&rt, "tf-period").as_deref(), Some("PM"));

    // Switching 12h -> 24h preserves exact canonical value (14:30).
    rt.update(|s, _| s.cycle = HourCycle::H24);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.time.value(), TimeValue::hm(14, 30));
    assert_eq!(a11y_val(&rt, "tf-hour").as_deref(), Some("14"));

    // Switching back to 12h and typing 1 then 2 in AM -> 00:30.
    rt.update(|s, _| s.cycle = HourCycle::H12);
    rt.frame(1.0 / 60.0);
    focus_seg(&mut rt, "tf-period");
    type_str(&mut rt, "a");
    focus_seg(&mut rt, "tf-hour");
    type_str(&mut rt, "12");
    assert_eq!(rt.state.time.value(), TimeValue::hm(0, 30));

    // Typing 1 then 5 in 12h hour clamps to 12.
    focus_seg(&mut rt, "tf-hour");
    type_str(&mut rt, "15");
    assert_eq!(rt.state.time.value(), TimeValue::hm(0, 30));
}

#[test]
fn up_down_stepping_wraps_unbounded_and_respects_steps_and_seconds() {
    let mut h = Harness::with(TimeValue::new(23, 45, 50));
    h.show_seconds = true;
    h.minute_step = 15;
    h.second_step = 10;
    let mut rt = mount(h);

    // Hour wraps 23 -> 0 and 0 -> 23.
    focus_seg(&mut rt, "tf-hour");
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), TimeValue::new(0, 45, 50));
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.time.value(), TimeValue::new(23, 45, 50));

    // Right moves to minute; minute_step=15 wraps 45 -> 0 -> 15.
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-minute"));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), TimeValue::new(23, 0, 50));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), TimeValue::new(23, 15, 50));

    // Colon jumps to seconds; second_step=10 wraps 50 -> 0.
    type_str(&mut rt, ":");
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-second"));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.value(), TimeValue::new(23, 15, 0));

    // Home/End jump segment to min/max.
    send_key(&mut rt, Key::End);
    assert_eq!(rt.state.time.value(), TimeValue::new(23, 15, 59));
    send_key(&mut rt, Key::Home);
    assert_eq!(rt.state.time.value(), TimeValue::new(23, 15, 0));
}

#[test]
fn min_max_bounds_clamp_steps_and_validate_typed_draft_until_commit() {
    let mut h = Harness::with(TimeValue::hm(9, 30));
    h.min = TimeValue::hm(9, 0);
    h.max = TimeValue::hm(17, 0);
    let mut rt = mount(h);

    // Stepping below min clamps to 09:00.
    focus_seg(&mut rt, "tf-hour");
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.time.value(), TimeValue::hm(9, 0));
    assert!(!rt.state.time.is_invalid());

    // Typing out-of-range hour (20) marks invalid without replacing accepted value until commit.
    type_str(&mut rt, "20");
    assert!(rt.state.time.is_invalid());
    assert_eq!(rt.state.time.value(), TimeValue::hm(9, 0));

    // Pressing Enter clamps to max (17:00) and clears invalid.
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.time.is_invalid());
    assert_eq!(rt.state.time.value(), TimeValue::hm(17, 0));
    assert_eq!(rt.state.commits.last().copied().flatten(), TimeValue::hm(17, 0));

    // Typing out-of-range hour (07) and blurring out clamps to min (09:00).
    focus_seg(&mut rt, "tf-hour");
    type_str(&mut rt, "07");
    assert!(rt.state.time.is_invalid());
    focus_seg(&mut rt, "after");
    assert!(!rt.state.time.is_invalid());
    assert_eq!(rt.state.time.value(), TimeValue::hm(9, 0));
}

#[test]
fn tab_and_rtl_navigation_and_clearing_behave_cleanly() {
    let mut h = Harness::with(TimeValue::hm(8, 15));
    h.cycle = HourCycle::H12;
    let mut rt = mount(h);

    // Tab walks Hour -> Minute -> Period -> after.
    focus_seg(&mut rt, "tf-hour");
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-minute"));
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-period"));
    send_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));
    assert!(!rt.state.time.is_focused());
    assert_eq!(rt.state.focus_events, vec![true, false]);

    // Backspace clears segment when allow_empty is true.
    focus_seg(&mut rt, "tf-minute");
    send_key(&mut rt, Key::Backspace);
    assert_eq!(rt.state.time.value(), None);
    assert_eq!(a11y_val(&rt, "tf-minute").as_deref(), Some("empty"));

    // RTL reverses Left/Right direction.
    rt.update(|s, _| s.rtl = true);
    rt.frame(1.0 / 60.0);
    focus_seg(&mut rt, "tf-hour");
    send_key(&mut rt, Key::Left);
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-minute"));
}

#[test]
fn read_only_and_disabled_refuse_edits() {
    let mut h = Harness::with(TimeValue::hm(10, 20));
    h.read_only = true;
    let mut rt = mount(h);
    focus_seg(&mut rt, "tf-hour");
    send_key(&mut rt, Key::Up);
    type_str(&mut rt, "15");
    send_key(&mut rt, Key::Backspace);
    assert_eq!(rt.state.time.value(), TimeValue::hm(10, 20));
    // Navigation still works in read-only mode.
    send_key(&mut rt, Key::Right);
    assert_eq!(focused_key(&rt).as_deref(), Some("tf-minute"));

    let mut d = Harness::with(TimeValue::hm(10, 20));
    d.disabled = true;
    let mut rtd = mount(d);
    focus_seg(&mut rtd, "tf-hour");
    assert!(!rtd.state.time.is_focused());
}

#[test]
fn a11y_roles_labels_and_accesskit_actions_work() {
    let mut h = Harness::with(TimeValue::new(9, 15, 30));
    h.cycle = HourCycle::H12;
    h.show_seconds = true;
    let mut rt = mount(h);

    let group = el_info(&rt, "tf");
    assert_eq!(group.role, "group");
    assert_eq!(group.label.as_deref(), Some("Alarm time"));

    assert_eq!(el_info(&rt, "tf-hour").role, "spinbutton");
    assert_eq!(el_info(&rt, "tf-hour").label.as_deref(), Some("Hour"));
    assert_eq!(el_info(&rt, "tf-minute").role, "spinbutton");
    assert_eq!(el_info(&rt, "tf-minute").label.as_deref(), Some("Minute"));
    assert_eq!(el_info(&rt, "tf-second").role, "spinbutton");
    assert_eq!(el_info(&rt, "tf-second").label.as_deref(), Some("Second"));
    assert_eq!(el_info(&rt, "tf-period").role, "spinbutton");
    assert_eq!(el_info(&rt, "tf-period").label.as_deref(), Some("AM/PM"));

    // AccessKit Increment on Hour and SetValue on Minute.
    assert!(rt.accessibility_action("tf-hour", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.time.value(), TimeValue::new(10, 15, 30));

    assert!(rt.accessibility_action("tf-minute", Action::SetValue, Some(ActionData::NumericValue(45.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.time.value(), TimeValue::new(10, 45, 30));

    assert!(rt.accessibility_action("tf-period", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.time.value(), TimeValue::new(22, 45, 30));
}

#[test]
fn two_unkeyed_time_fields_keep_navigation_isolated() {
    struct Two {
        start: TimeFieldState,
        end: TimeFieldState,
    }
    fn two_view(s: &Two, _: &mut Cx<Two>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(12.0)
            .gap(12.0)
            .child(TimeField::new(&s.start).on_edit(|s: &mut Two| &mut s.start).build(&k))
            .child(TimeField::new(&s.end).on_edit(|s: &mut Two| &mut s.end).build(&k))
    }
    let mut rt = Runtime::new(
        Two {
            start: TimeFieldState::new(TimeValue::hm(9, 0)),
            end: TimeFieldState::new(TimeValue::hm(17, 0)),
        },
        two_view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Click second field's hour segment and press Right: focus stays in second field.
    let end_hour_key = format!("time-{}-hour", rt.state.end.id());
    let end_min_key = format!("time-{}-minute", rt.state.end.id());
    let r = el_info(&rt, &end_hour_key).rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.end.is_focused());
    assert!(!rt.state.start.is_focused());

    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&rt).as_deref(), Some(end_min_key.as_str()));
    assert!(rt.state.end.is_focused());
    assert!(!rt.state.start.is_focused());
}

#[test]
fn time_field_defaults_to_system_hour_cycle_and_honors_explicit_override() {
    use crate::KitCx;

    struct SysTime {
        auto_time: TimeFieldState,
        fixed_time: TimeFieldState,
    }

    fn sys_view(s: &SysTime, cx: &mut Cx<SysTime>) -> El {
        let k = cx.kit();
        col()
            .padding(12.0)
            .gap(12.0)
            .child(
                TimeField::new(&s.auto_time)
                    .key("auto")
                    .on_edit(|s: &mut SysTime| &mut s.auto_time)
                    .build(&k),
            )
            .child(
                TimeField::new(&s.fixed_time)
                    .key("fixed")
                    .hour_cycle(HourCycle::H24)
                    .on_edit(|s: &mut SysTime| &mut s.fixed_time)
                    .build(&k),
            )
    }

    let mut rt = Runtime::new(
        SysTime {
            auto_time: TimeFieldState::new(TimeValue::hm(15, 30)),
            fixed_time: TimeFieldState::new(TimeValue::hm(15, 30)),
        },
        sys_view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );

    // 12-hour system setting: auto field shows AM/PM period segment, fixed field stays 24h.
    rt.set_system_hour_cycle(HourCycle::H12);
    rt.frame(0.0);
    assert!(rt.find("auto-period").is_some(), "auto TimeField must show period segment in H12");
    assert!(rt.find("fixed-period").is_none(), "explicit .hour_cycle(H24) must stay 24h");

    // Live switch to 24-hour system setting: auto field drops AM/PM without restart.
    rt.set_system_hour_cycle(HourCycle::H24);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("auto-period").is_none(), "auto TimeField must hide period segment in H24");
    assert!(rt.find("fixed-period").is_none());
}
