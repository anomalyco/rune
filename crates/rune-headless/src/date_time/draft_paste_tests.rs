//! Headless tests for partial segment draft inspection (`draft`, typed slot accessors,
//! `has_draft`) and per-prefix live-only `PasteSlot` isolation across dry renders, mounted
//! mirrors, and mid-flight writability transitions.

use rune::{ClipboardContent, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

use super::*;
use crate::root;

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect;
    rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn deliver_paste<S: 'static>(rt: &mut Runtime<S>, raw: &str) {
    let reqs = rt.take_clipboard_read_requests();
    assert_eq!(reqs.len(), 1, "expected one clipboard read request");
    assert!(rt.complete_clipboard_read(reqs[0].id, ClipboardContent::new(raw)));
    rt.frame(1.0 / 60.0);
}

fn seg_box<Seg: Copy + Eq>(seg: SegmentState<'_, Seg>) -> El {
    row().size(28.0, 20.0).child(text(seg.display.to_owned()).a11y_hidden())
}

#[test]
fn draft_reads_track_partial_typing_leading_zero_stepping_clear_and_commit() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        let tf = TimeField::new(&s.time)
            .key("tf")
            .hour_cycle(HourCycle::H12)
            .show_seconds(true)
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.time)
            .build();
        let dtf = DateTimeField::new(&s.dt)
            .key("dtf")
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.dt)
            .build();
        root(col().padding(8.0).gap(8.0).child(df).child(tf).child(dtf), layer)
    }

    let mut rt = Runtime::new(
        App {
            date: DateFieldState::empty(),
            time: TimeFieldState::empty(),
            dt: DateTimeFieldState::empty(),
        },
        view,
        (520.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(!rt.state.date.has_draft());
    assert_eq!(rt.state.date.draft(DateSegment::Year), None);
    assert_eq!(rt.state.date.year(), None);
    assert_eq!(rt.state.date.month(), None);
    assert_eq!(rt.state.date.day(), None);
    assert!(!rt.state.time.has_draft());
    assert!(!rt.state.dt.has_draft());

    // Leading '0' into an empty day (min = 1) enters Typing without exposing Some(0).
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Text("0".into()));
    assert_eq!(
        rt.state.date.phase(),
        SegmentEditPhase::Typing { segment: DateSegment::Day, buffer: 0, digits: 1 }
    );
    assert_eq!(rt.state.date.draft(DateSegment::Day), None);
    assert_eq!(rt.state.date.day(), None);
    assert!(rt.state.date.has_draft());
    assert_eq!(rt.state.date.value(), None);

    send_key(&mut rt, Key::Text("7".into()));
    assert_eq!(rt.state.date.draft(DateSegment::Day), Some(7));
    assert_eq!(rt.state.date.day(), Some(7));

    // Leading '0' in month also stays None until stepped.
    click_key(&mut rt, "df-month");
    send_key(&mut rt, Key::Text("0".into()));
    assert_eq!(rt.state.date.draft(DateSegment::Month), None);
    assert_eq!(rt.state.date.month(), None);
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.date.draft(DateSegment::Month), Some(1));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.date.month(), Some(2));

    // Leading '0' in year stays None, Backspace settles it, then typing and Enter commits.
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Text("0".into()));
    assert_eq!(rt.state.date.draft(DateSegment::Year), None);
    assert_eq!(rt.state.date.year(), None);
    send_key(&mut rt, Key::Backspace);
    assert_eq!(rt.state.date.phase(), SegmentEditPhase::Focused { segment: DateSegment::Year });
    for ch in "2026".chars() {
        send_key(&mut rt, Key::Text(ch.to_string()));
    }
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 2, 7));
    assert_eq!(rt.state.date.draft(DateSegment::Year), Some(2026));
    assert_eq!(rt.state.date.year(), Some(2026));
    assert!(rt.state.date.has_draft());

    // Clearing every segment drops has_draft back to false.
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Backspace);
    assert_eq!(rt.state.date.year(), None);
    assert!(rt.state.date.has_draft());
    click_key(&mut rt, "df-month");
    send_key(&mut rt, Key::Backspace);
    assert!(rt.state.date.has_draft());
    click_key(&mut rt, "df-day");
    send_key(&mut rt, Key::Backspace);
    assert!(!rt.state.date.has_draft());

    // TimeFieldState (H12 with seconds): leading '0', canonical 24-hour draft, and AM/PM.
    click_key(&mut rt, "tf-hour");
    send_key(&mut rt, Key::Text("0".into()));
    assert_eq!(rt.state.time.draft(TimeSegment::Hour), None);
    assert!(rt.state.time.has_draft());
    send_key(&mut rt, Key::Text("3".into()));
    assert_eq!(rt.state.time.hour(), Some(3));
    assert_eq!(rt.state.time.is_pm(), Some(false));
    assert_eq!(rt.state.time.draft(TimeSegment::Period), Some(0));
    click_key(&mut rt, "tf-period");
    send_key(&mut rt, Key::Text("p".into()));
    assert_eq!(rt.state.time.hour(), Some(15));
    assert_eq!(rt.state.time.is_pm(), Some(true));
    assert_eq!(rt.state.time.draft(TimeSegment::Period), Some(1));
    click_key(&mut rt, "tf-minute");
    send_key(&mut rt, Key::Text("4".into()));
    send_key(&mut rt, Key::Text("5".into()));
    assert_eq!(rt.state.time.minute(), Some(45));
    assert_eq!(rt.state.time.second(), None);
    assert_eq!(rt.state.time.value(), None);
    click_key(&mut rt, "tf-second");
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.time.second(), Some(0));
    assert_eq!(rt.state.time.draft(TimeSegment::Second), Some(0));
    assert_eq!(rt.state.time.value(), TimeValue::new(15, 45, 0));

    // DateTimeFieldState: date_draft, combined draft, leading '0', and reset.
    click_key(&mut rt, "dtf-day");
    send_key(&mut rt, Key::Text("0".into()));
    assert_eq!(rt.state.dt.draft(DateTimeSegment::Date(DateSegment::Day)), None);
    assert_eq!(rt.state.dt.date_draft(DateSegment::Day), None);
    assert!(rt.state.dt.has_draft());
    send_key(&mut rt, Key::Text("9".into()));
    assert_eq!(rt.state.dt.date_draft(DateSegment::Day), Some(9));
    assert_eq!(rt.state.dt.day(), Some(9));
    assert_eq!(rt.state.dt.year(), None);
    assert_eq!(rt.state.dt.month(), None);
    click_key(&mut rt, "dtf-hour");
    send_key(&mut rt, Key::Text("2".into()));
    send_key(&mut rt, Key::Text("1".into()));
    assert_eq!(rt.state.dt.draft(DateTimeSegment::Time(TimeSegment::Hour)), Some(21));
    assert_eq!(rt.state.dt.value(), None);
    rt.update(|s, _| s.dt.set_value(None));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.dt.has_draft());
}

#[test]
fn unwired_dry_renders_before_after_same_key_and_mounted_mirrors_preserve_in_flight_paste() {
    struct App {
        date: DateFieldState,
        time: TimeFieldState,
        dt: DateTimeFieldState,
        show_unwired_mirror: bool,
        show_wired_mirror: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut scratch = Vec::new();
        let _ = DateField::new(&s.date).key("df").build(&mut scratch);
        let df = DateField::new(&s.date)
            .key("df")
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        let _ = DateField::new(&s.date).key("df").read_only(true).disabled(true).build(&mut scratch);
        let tf = TimeField::new(&s.time)
            .key("tf")
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.time)
            .build();
        let dtf = DateTimeField::new(&s.dt)
            .key("dtf")
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.dt)
            .build();
        let mut body = col().padding(8.0).gap(8.0).child(df).child(tf).child(dtf);
        if s.show_unwired_mirror {
            body = body.child(
                DateField::new(&s.date).key("df-unwired").render_segment(seg_box).build(&mut layer),
            );
        }
        if s.show_wired_mirror {
            body = body.child(
                DateField::new(&s.date)
                    .key("df-wired")
                    .render_segment(seg_box)
                    .on_edit(|s: &mut App| &mut s.date)
                    .build(&mut layer),
            );
        }
        root(body, layer)
    }

    let mut rt = Runtime::new(
        App {
            date: DateFieldState::empty(),
            time: TimeFieldState::empty(),
            dt: DateTimeFieldState::empty(),
            show_unwired_mirror: true,
            show_wired_mirror: true,
        },
        view,
        (520.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Dry renders before/after with the same key and unmounting sibling mirrors keep paste alive.
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Command('v'));
    rt.update(|s, _| {
        s.show_unwired_mirror = false;
        s.show_wired_mirror = false;
    });
    rt.frame(1.0 / 60.0);
    let mut scratch = Vec::new();
    let _ = DateField::new(&rt.state.date).key("df").build(&mut scratch);
    let _ = DateField::new(&rt.state.date).build(&mut scratch);
    deliver_paste(&mut rt, "2026-08-19");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 8, 19));

    // Unwired TimeField and DateTimeField dry renders with matching keys also preserve pastes.
    click_key(&mut rt, "tf-hour");
    send_key(&mut rt, Key::Command('v'));
    let _ = TimeField::new(&rt.state.time).key("tf").build();
    deliver_paste(&mut rt, "09:42");
    assert_eq!(rt.state.time.value(), TimeValue::hm(9, 42));

    click_key(&mut rt, "dtf-year");
    send_key(&mut rt, Key::Command('v'));
    let _ = DateTimeField::new(&rt.state.dt).key("dtf").build();
    deliver_paste(&mut rt, "2026-11-05");
    assert_eq!(rt.state.dt.date(), DateValue::new(2026, 11, 5));
}

#[test]
fn writable_to_read_only_and_back_mid_flight_still_drops_stale_paste() {
    struct App {
        date: DateFieldState,
        read_only: bool,
        disabled: bool,
        rejected: Vec<String>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .read_only(s.read_only)
            .disabled(s.disabled)
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.date)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(raw.to_owned()))
            .build(&mut layer);
        root(col().padding(8.0).child(df), layer)
    }

    let initial = DateValue::new(2026, 1, 1);
    let mut rt = Runtime::new(
        App {
            date: DateFieldState::new(initial),
            read_only: false,
            disabled: false,
            rejected: Vec::new(),
        },
        view,
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Toggling read_only true -> false mid-flight bumps mount_gen and drops the stale paste.
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Command('v'));
    rt.update(|s, _| s.read_only = true);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.read_only = false);
    rt.frame(1.0 / 60.0);
    deliver_paste(&mut rt, "2026-06-15");
    assert_eq!(rt.state.date.value(), initial);
    assert!(rt.state.rejected.is_empty());

    // Toggling disabled true -> false mid-flight (even after re-focusing) also drops it.
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Command('v'));
    rt.update(|s, _| s.disabled = true);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.disabled = false);
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "df-year");
    deliver_paste(&mut rt, "2026-06-16");
    assert_eq!(rt.state.date.value(), initial);
    assert!(rt.state.rejected.is_empty());

    // A fresh paste after returning to writable succeeds.
    send_key(&mut rt, Key::Command('v'));
    deliver_paste(&mut rt, "2026-09-21");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 9, 21));
}

#[test]
fn many_concurrent_mounted_prefixes_never_evict_earlier_active_mount() {
    struct App {
        date: DateFieldState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut body = col().padding(8.0).gap(2.0);
        for i in 0..18 {
            body = body.child(
                DateField::new(&s.date)
                    .key(format!("df-{i}"))
                    .render_segment(seg_box)
                    .on_edit(|s: &mut App| &mut s.date)
                    .build(&mut layer),
            );
        }
        root(body, layer)
    }

    let mut rt = Runtime::new(
        App { date: DateFieldState::empty() },
        view,
        (360.0, 520.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Dropped wired dry renders under distinct keys are pruned on the next rebuild instead of
    // accumulating or evicting any of the 18 live mounted prefixes.
    let mut scratch = Vec::new();
    for i in 0..20 {
        let _ = DateField::new(&rt.state.date)
            .key(format!("dry-{i}"))
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut scratch);
    }
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.date.paste.entry_count(), 18);

    click_key(&mut rt, "df-0-year");
    send_key(&mut rt, Key::Command('v'));
    deliver_paste(&mut rt, "2026-05-12");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 5, 12));

    click_key(&mut rt, "df-17-year");
    send_key(&mut rt, Key::Command('v'));
    deliver_paste(&mut rt, "2026-06-13");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 6, 13));
}

#[test]
fn cross_mirror_focus_move_mid_flight_drops_originating_mirrors_paste() {
    struct App {
        date: DateFieldState,
        rejected: Vec<String>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let a = DateField::new(&s.date)
            .key("a")
            .max(DateValue::new(2026, 12, 31).unwrap())
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.date)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(format!("a:{raw}")))
            .build(&mut layer);
        let b = DateField::new(&s.date)
            .key("b")
            .max(DateValue::new(2026, 10, 15).unwrap())
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.date)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(format!("b:{raw}")))
            .build(&mut layer);
        let a_extra = DateField::new(&s.date)
            .key("a-extra")
            .render_segment(seg_box)
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut layer);
        root(col().padding(8.0).gap(8.0).child(a).child(b).child(a_extra), layer)
    }

    let mut rt = Runtime::new(
        App { date: DateFieldState::empty(), rejected: Vec::new() },
        view,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Keeping focus on mirror `a` commits cleanly.
    click_key(&mut rt, "a-year");
    send_key(&mut rt, Key::Command('v'));
    deliver_paste(&mut rt, "2026-10-01");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 10, 1));

    // Moving focus to sibling mirror `b` mid-flight drops `a`'s pending paste even though the
    // shared DateFieldState remains focused.
    send_key(&mut rt, Key::Command('v'));
    click_key(&mut rt, "b-year");
    assert!(rt.state.date.is_focused());
    deliver_paste(&mut rt, "2026-11-02");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 10, 1));
    assert!(rt.state.rejected.is_empty());

    // A mirror whose prefix shares the `a-` leading substring (`a-extra`) also drops `a`'s paste.
    click_key(&mut rt, "a-year");
    send_key(&mut rt, Key::Command('v'));
    click_key(&mut rt, "a-extra-year");
    deliver_paste(&mut rt, "2026-11-03");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 10, 1));
    assert!(rt.state.rejected.is_empty());

    // Moving between segments inside the same mirror `a` still commits.
    click_key(&mut rt, "a-year");
    send_key(&mut rt, Key::Command('v'));
    send_key(&mut rt, Key::Right);
    deliver_paste(&mut rt, "2026-11-04");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 11, 4));
}

#[test]
fn mounted_wired_to_unwired_under_same_key_drops_pending_paste() {
    struct App {
        date: DateFieldState,
        wired: bool,
        rejected: Vec<String>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut df = DateField::new(&s.date)
            .key("df")
            .render_segment(seg_box)
            .on_paste_rejected(|s: &mut App, raw, _| s.rejected.push(raw.to_owned()));
        if s.wired {
            df = df.on_edit(|s: &mut App| &mut s.date);
        }
        root(col().padding(8.0).child(df.build(&mut layer)), layer)
    }

    let initial = DateValue::new(2026, 1, 1);
    let mut rt = Runtime::new(
        App { date: DateFieldState::new(initial), wired: true, rejected: Vec::new() },
        view,
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Dropping `on_edit` under the same key disarms `on_unmount_any` on commit, invalidating the
    // live token so the pending paste is dropped.
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Command('v'));
    rt.update(|s, _| s.wired = false);
    rt.frame(1.0 / 60.0);
    deliver_paste(&mut rt, "2026-06-20");
    assert_eq!(rt.state.date.value(), initial);
    assert!(rt.state.rejected.is_empty());

    // Round-tripping wired -> unwired -> wired mid-flight prunes the dead entry and bumps
    // `mount_gen`, so the stale paste is still dropped even after re-focusing.
    rt.update(|s, _| s.wired = true);
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Command('v'));
    rt.update(|s, _| s.wired = false);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.wired = true);
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "df-year");
    deliver_paste(&mut rt, "2026-06-21");
    assert_eq!(rt.state.date.value(), initial);
    assert!(rt.state.rejected.is_empty());

    // A fresh paste after returning to wired succeeds.
    send_key(&mut rt, Key::Command('v'));
    deliver_paste(&mut rt, "2026-07-22");
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 7, 22));
}

#[test]
fn same_key_wired_dry_render_preserves_in_flight_paste() {
    struct App {
        date: DateFieldState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let df = DateField::new(&s.date)
            .key("df")
            .max(DateValue::new(2026, 8, 15).unwrap())
            .render_segment(seg_box)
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

    // Dropping a same-key wired dry render (as in a non-committing measurement pass) must not
    // expire the mounted entry or overwrite its constraints.
    let dry_render = |date: &DateFieldState| {
        let mut scratch = Vec::new();
        let _ = DateField::new(date)
            .key("df")
            .max(DateValue::new(2026, 1, 2).unwrap())
            .on_edit(|s: &mut App| &mut s.date)
            .build(&mut scratch);
    };
    dry_render(&rt.state.date);
    click_key(&mut rt, "df-year");
    send_key(&mut rt, Key::Command('v'));
    dry_render(&rt.state.date);
    deliver_paste(&mut rt, "2026-08-20");

    // Commits using the still-mounted field's max (2026-08-15), not the dropped dry render's.
    assert_eq!(rt.state.date.value(), DateValue::new(2026, 8, 15));
    assert_eq!(rt.state.date.paste.entry_count(), 1);
}
