use rune::{Cx, El, Env, Key, KeyEvent, LiveRegion, Mods, Runtime, col, text};

use super::*;
use crate::Button;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn effects(fx: rune::machine::Effects<ToastEffect>) -> Vec<ToastEffect> {
    fx.into_iter().collect()
}

#[test]
fn toast_live_region_status_alert_override_and_relations() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let polite = Toast::new("saved")
            .label("Saved")
            .description("3 files written")
            .content(col().size(240.0, 48.0).child(text("Saved").a11y_hidden()))
            .build();
        let assertive = Toast::alert("failed")
            .label("Export failed")
            .description("Disk full")
            .content(col().size(240.0, 48.0).child(text("Export failed").a11y_hidden()))
            .build();
        let muted = Toast::alert("muted")
            .live_region(LiveRegion::Off)
            .label("Silent alert")
            .content(col().size(240.0, 48.0))
            .build();
        let blank_role = Toast::new("blank")
            .role("   ")
            .labelled_by("blank-title")
            .described_by("blank-desc")
            .content(
                col()
                    .size(240.0, 48.0)
                    .child(text("Sync complete").key("blank-title"))
                    .child(text("Up to date").key("blank-desc")),
            )
            .build();
        let region = ToastRegion::new()
            .pin(None, None, Some(24.0), Some(24.0))
            .gap(10.0)
            .toasts([polite, assertive, muted, blank_role])
            .build();
        crate::root(col(), [region])
    }

    let mut rt = Runtime::new((), view, (640.0, 480.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let region = find_a11y(&tree, "toast-region").expect("region");
    assert_eq!(region["role"], "region");
    assert_eq!(region["name"], "Notifications");

    let saved = find_a11y(&tree, "saved").expect("saved toast");
    assert_eq!(saved["role"], "status");
    assert_eq!(saved["name"], "Saved");
    assert_eq!(saved["description"], "3 files written");
    assert!(has_state(saved, "live-polite"));

    let failed = find_a11y(&tree, "failed").expect("failed toast");
    assert_eq!(failed["role"], "alert");
    assert_eq!(failed["name"], "Export failed");
    assert!(has_state(failed, "live-assertive"));
    assert!(!has_state(failed, "live-polite"));

    let muted = find_a11y(&tree, "muted").expect("muted toast");
    assert_eq!(muted["role"], "alert");
    assert!(!has_state(muted, "live-assertive"));
    assert!(!has_state(muted, "live-polite"));

    let blank = find_a11y(&tree, "blank").expect("blank role toast");
    assert_eq!(blank["role"], "status");
    assert!(has_state(blank, "live-polite"));
    assert_eq!(blank["name"], "Sync complete");
    assert_eq!(blank["description"], "Up to date");
}

#[test]
fn toast_hover_focus_within_and_escape_callbacks_fire() {
    #[derive(Default)]
    struct App {
        hovered: bool,
        focused_within: bool,
        escapes: usize,
    }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        let t = Toast::new("job")
            .label("Running")
            .on_hover_change(|s: &mut App, over, _| s.hovered = over)
            .on_focus_within_change(|s: &mut App, inside, _| s.focused_within = inside)
            .on_escape(|s: &mut App, _| s.escapes += 1)
            .content(
                col()
                    .size(240.0, 56.0)
                    .child(Button::new(text("Undo").size(60.0, 24.0)).label("Undo").build().key("undo")),
            )
            .build();
        let region = ToastRegion::new()
            .key("custom-region")
            .label("Alerts")
            .pin(Some(16.0), Some(16.0), None, None)
            .toast(t)
            .build();
        crate::root(col(), [region])
    }

    let mut rt = Runtime::new(App::default(), view, (480.0, 320.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let region = find_a11y(&tree, "custom-region").expect("custom region");
    assert_eq!(region["name"], "Alerts");

    let rect = find_el(&rt, "job").target;
    rt.pointer_move(rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovered);

    rt.pointer_move(400.0, 280.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.hovered);

    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.focused_within);

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.escapes, 1);
}

#[test]
fn toast_stack_coalescing_promotion_tick_and_dismiss() {
    let mut stack = ToastStack::<&str>::default();

    // First toast schedules WakeAt(5.0).
    let fx = effects(stack.step(ToastEvent::Shown {
        key: "save".into(),
        options: "v1",
        secs: Some(5.0),
        now: 1.0,
    }));
    assert_eq!(fx, vec![ToastEffect::WakeAt(6.0)]);
    assert_eq!(stack.entries().len(), 1);
    assert_eq!(stack.front().map(|e| (e.id, e.options)), Some((1, "v1")));

    // Showing same key while in front updates in place, refreshes timer, and pulses.
    let fx = effects(stack.step(ToastEvent::Shown {
        key: "save".into(),
        options: "v2",
        secs: Some(5.0),
        now: 2.0,
    }));
    assert_eq!(fx, vec![ToastEffect::Pulse(1), ToastEffect::WakeAt(7.0)]);
    assert_eq!(stack.entries().len(), 1);
    assert_eq!(stack.front().map(|e| (e.id, e.options)), Some((1, "v2")));

    // Adding a persistent toast keeps earliest running timer.
    let fx = effects(stack.step(ToastEvent::Shown {
        key: "offline".into(),
        options: "persist",
        secs: None,
        now: 2.5,
    }));
    assert_eq!(fx, vec![ToastEffect::WakeAt(7.0)]);
    assert_eq!(stack.entries().len(), 2);
    assert_eq!(stack.front().map(|e| e.timer), Some(ToastTimer::Forever));

    // Re-showing buried "save" promotes it to the front as a new toast id.
    let fx = effects(stack.step(ToastEvent::Shown {
        key: "save".into(),
        options: "v3",
        secs: Some(3.0),
        now: 3.0,
    }));
    assert_eq!(fx, vec![ToastEffect::WakeAt(6.0)]);
    assert_eq!(stack.entries().len(), 2);
    assert_eq!(stack.front().map(|e| (e.id, e.options)), Some((3, "v3")));

    // Tick at 6.0 closes id 3; persistent id 2 remains.
    let fx = effects(stack.step(ToastEvent::Tick { now: 6.0 }));
    assert_eq!(fx, vec![ToastEffect::Closed(3)]);
    assert_eq!(stack.entries().len(), 1);
    assert_eq!(stack.entries()[0].id, 2);

    // Dismissing by None clears all remaining entries.
    let fx = effects(stack.step(ToastEvent::Dismissed { id: None, now: 6.5 }));
    assert_eq!(fx, vec![]);
    assert!(stack.entries().is_empty());
}

#[test]
fn toast_stack_pause_on_hover_press_hold_hotkey_and_page_hidden() {
    let mut stack = ToastStack::<&str>::default();
    assert_eq!(
        effects(stack.step(ToastEvent::Shown {
            key: "a".into(),
            options: "A",
            secs: Some(4.0),
            now: 0.0,
        })),
        vec![ToastEffect::WakeAt(4.0)]
    );
    assert_eq!(
        effects(stack.step(ToastEvent::Shown {
            key: "b".into(),
            options: "B",
            secs: Some(10.0),
            now: 0.0,
        })),
        vec![ToastEffect::WakeAt(4.0)]
    );

    // PointerOver expands stack and pauses timers with exact remaining duration.
    assert_eq!(effects(stack.step(ToastEvent::PointerOver { now: 1.5 })), vec![]);
    assert_eq!(stack.stack(), ToastStackState::Expanded);
    assert!(stack.stack().expanded());
    assert_eq!(stack.entries()[0].timer, ToastTimer::Paused { left: 2.5 });
    assert_eq!(stack.entries()[1].timer, ToastTimer::Paused { left: 8.5 });
    assert_eq!(stack.next_due(), None);

    // Ticking while paused does not close anything.
    assert_eq!(effects(stack.step(ToastEvent::Tick { now: 100.0 })), vec![]);
    assert_eq!(stack.entries().len(), 2);

    // Press held while pointer leaves keeps stack Held { left: true } and paused.
    assert_eq!(effects(stack.step(ToastEvent::Pressed { now: 5.0 })), vec![]);
    assert_eq!(stack.stack(), ToastStackState::Held { left: false });
    assert_eq!(effects(stack.step(ToastEvent::PointerLeft { now: 5.5 })), vec![]);
    assert_eq!(stack.stack(), ToastStackState::Held { left: true });

    // Releasing outside collapses and resumes timers from now + left.
    assert_eq!(
        effects(stack.step(ToastEvent::Released { now: 10.0 })),
        vec![ToastEffect::WakeAt(12.5)]
    );
    assert_eq!(stack.stack(), ToastStackState::Collapsed);
    assert_eq!(stack.entries()[0].timer, ToastTimer::Running { due: 12.5 });
    assert_eq!(stack.entries()[1].timer, ToastTimer::Running { due: 18.5 });

    // Page::Hidden pauses while collapsed; Page::Shown resumes.
    assert_eq!(
        effects(stack.step(ToastEvent::Page { page: ToastPage::Hidden, now: 11.0 })),
        vec![]
    );
    assert_eq!(stack.page(), ToastPage::Hidden);
    assert_eq!(stack.entries()[0].timer, ToastTimer::Paused { left: 1.5 });
    assert_eq!(
        effects(stack.step(ToastEvent::Page { page: ToastPage::Shown, now: 20.0 })),
        vec![ToastEffect::WakeAt(21.5)]
    );

    // Hotkey expands, dismissing down to 1 entry auto-collapses and resumes timer.
    assert_eq!(effects(stack.step(ToastEvent::Hotkey { now: 20.5 })), vec![]);
    assert_eq!(stack.stack(), ToastStackState::Expanded);
    assert_eq!(
        effects(stack.step(ToastEvent::Dismissed { id: Some(1), now: 21.0 })),
        vec![ToastEffect::WakeAt(28.0)]
    );
    assert_eq!(stack.stack(), ToastStackState::Collapsed);

    // Escape collapses an expanded stack.
    assert_eq!(effects(stack.step(ToastEvent::Hotkey { now: 22.0 })), vec![]);
    assert_eq!(stack.stack(), ToastStackState::Expanded);
    assert_eq!(
        effects(stack.step(ToastEvent::Escape { now: 23.0 })),
        vec![ToastEffect::WakeAt(29.0)]
    );
    assert_eq!(stack.stack(), ToastStackState::Collapsed);
}

#[test]
fn toast_stack_place_collapsed_and_expanded_geometry() {
    let mut stack = ToastStack::<u8>::default();
    for i in 1..=4 {
        assert_eq!(
            effects(stack.step(ToastEvent::Shown {
                key: format!("k{i}"),
                options: i,
                secs: None,
                now: 0.0,
            })),
            vec![]
        );
    }
    let heights = |id: u64| match id {
        1 => 40.0,
        2 => 50.0,
        3 => 60.0,
        4 => 70.0,
        _ => 0.0,
    };

    // Collapsed: newest (id 4) is index 0, behind ones peek by PEEK, shrink by SHRINK, hide behind VISIBLE=3.
    let p4 = stack.place(4, heights).expect("front");
    assert_eq!(p4, ToastPlacement { lift: 0.0, scale: 1.0, height: 70.0, content: true, visible: true, index: 0 });
    let p3 = stack.place(3, heights).expect("second");
    assert_eq!(p3, ToastPlacement { lift: PEEK, scale: 1.0 - SHRINK, height: 70.0, content: false, visible: true, index: 1 });
    let p1 = stack.place(1, heights).expect("fourth");
    assert!(!p1.visible && p1.index == 3);
    assert!(stack.place(999, heights).is_none());

    // Expanded: every toast uses its own height, scale 1.0, content shown, lift = sum(front height + GAP).
    assert_eq!(effects(stack.step(ToastEvent::PointerOver { now: 1.0 })), vec![]);
    let e3 = stack.place(3, heights).expect("second expanded");
    assert_eq!(e3, ToastPlacement { lift: 70.0 + GAP, scale: 1.0, height: 60.0, content: true, visible: true, index: 1 });
    let e2 = stack.place(2, heights).expect("third expanded");
    assert_eq!(e2, ToastPlacement { lift: (70.0 + GAP) + (60.0 + GAP), scale: 1.0, height: 50.0, content: true, visible: true, index: 2 });
}

#[test]
fn toast_stack_guards_non_finite_timers_clocks_and_placement() {
    let mut stack = ToastStack::<&str>::default();

    // Non-finite `secs` and overflowing `now + secs` become `Forever`.
    for (key, secs, now) in [
        ("nan-s", Some(f64::NAN), 1.0),
        ("inf-s", Some(f64::INFINITY), 1.0),
        ("ninf-s", Some(f64::NEG_INFINITY), 1.0),
        ("ovf", Some(1e308), f64::MAX),
    ] {
        assert_eq!(
            effects(stack.step(ToastEvent::Shown { key: key.into(), options: key, secs, now })),
            vec![]
        );
        assert_eq!(stack.front().map(|e| e.timer), Some(ToastTimer::Forever));
    }

    // Negative finite `secs` clamps to 0.0 (due immediately at `now`).
    assert_eq!(
        effects(stack.step(ToastEvent::Shown {
            key: "neg".into(),
            options: "neg",
            secs: Some(-3.0),
            now: 10.0,
        })),
        vec![ToastEffect::WakeAt(10.0)]
    );
    assert_eq!(stack.front().map(|e| e.timer), Some(ToastTimer::Running { due: 10.0 }));

    // Non-finite `now` on pause/resume preserves active `Running` due and finite `Paused` left.
    let mut s2 = ToastStack::<&str>::default();
    drop(s2.step(ToastEvent::Shown { key: "t".into(), options: "T", secs: Some(5.0), now: 10.0 }));
    drop(s2.step(ToastEvent::PointerOver { now: f64::NAN }));
    assert_eq!(s2.entries()[0].timer, ToastTimer::Running { due: 15.0 });
    drop(s2.step(ToastEvent::PointerLeft { now: 11.0 }));
    assert_eq!(s2.entries()[0].timer, ToastTimer::Running { due: 15.0 });

    drop(s2.step(ToastEvent::PointerOver { now: 12.0 }));
    assert_eq!(s2.entries()[0].timer, ToastTimer::Paused { left: 3.0 });
    assert_eq!(effects(s2.step(ToastEvent::PointerLeft { now: f64::INFINITY })), vec![]);
    assert_eq!(s2.entries()[0].timer, ToastTimer::Paused { left: 3.0 });
    assert_eq!(s2.next_due(), None);

    // Overflowing `now + left` on resume falls back to `Forever` instead of emitting `WakeAt(Inf)`.
    drop(s2.step(ToastEvent::PointerOver { now: 12.0 }));
    s2.entries_mut()[0].timer = ToastTimer::Paused { left: 1e308 };
    assert_eq!(effects(s2.step(ToastEvent::PointerLeft { now: f64::MAX })), vec![]);
    assert_eq!(s2.entries()[0].timer, ToastTimer::Forever);

    // Injected non-finite `Running` due timestamps are filtered by `next_due` and cleared on `Tick`.
    for bad_due in [f64::NAN, f64::INFINITY] {
        s2.entries_mut()[0].timer = ToastTimer::Running { due: bad_due };
        assert_eq!(s2.next_due(), None);
        assert_eq!(effects(s2.step(ToastEvent::Tick { now: 20.0 })), vec![]);
        assert_eq!(s2.entries()[0].timer, ToastTimer::Forever);
    }

    // Non-finite `Tick` clock does not spuriously expire a finite running timer.
    drop(s2.step(ToastEvent::Shown { key: "ok".into(), options: "OK", secs: Some(5.0), now: 20.0 }));
    let fx = effects(s2.step(ToastEvent::Tick { now: f64::INFINITY }));
    assert_eq!(fx, vec![ToastEffect::WakeAt(25.0)]);
    assert_eq!(s2.entries().len(), 2);

    // `place` sanitizes heights to finite >= 0.0 and clamps collapsed scale to 0.05..=1.0.
    let mut deep = ToastStack::<usize>::default();
    for i in 0..25 {
        drop(deep.step(ToastEvent::Shown {
            key: format!("d{i}"),
            options: i,
            secs: None,
            now: 0.0,
        }));
    }
    let oldest = deep.entries()[0].id;
    let bad_heights = |id: u64| match id % 3 {
        0 => f32::NAN,
        1 => -40.0,
        _ => f32::INFINITY,
    };
    let placed = deep.place(oldest, bad_heights).expect("oldest placed");
    assert_eq!(placed.height, 0.0);
    assert_eq!(placed.scale, 0.05);
    assert!(placed.lift.is_finite());

    drop(deep.step(ToastEvent::PointerOver { now: 1.0 }));
    let expanded = deep.place(oldest, bad_heights).expect("oldest expanded");
    assert_eq!(expanded.height, 0.0);
    assert_eq!(expanded.scale, 1.0);
    assert_eq!(expanded.lift, 24.0 * GAP);
    let huge = deep.place(oldest, |_| f32::MAX).expect("oldest huge expanded");
    assert_eq!(huge.lift, f32::MAX);
    assert!(huge.lift.is_finite());

    // Desynced timers from a non-finite expand/collapse reconcile on the next finite `Tick`.
    let mut s3 = ToastStack::<&str>::default();
    drop(s3.step(ToastEvent::Shown { key: "a".into(), options: "A", secs: Some(5.0), now: 10.0 }));
    let id = s3.entries()[0].id;
    drop(s3.step(ToastEvent::PointerOver { now: f64::NAN }));
    assert_eq!(effects(s3.step(ToastEvent::Tick { now: 110.0 })), vec![]);
    assert_eq!(s3.entries().len(), 1);
    assert_eq!(s3.entries()[0].timer, ToastTimer::Paused { left: 0.0 });
    drop(s3.step(ToastEvent::PointerLeft { now: f64::NAN }));
    assert_eq!(effects(s3.step(ToastEvent::Tick { now: 115.0 })), vec![ToastEffect::Closed(id)]);
    assert!(s3.entries().is_empty());

    drop(s3.step(ToastEvent::Shown { key: "b".into(), options: "B", secs: Some(5.0), now: 120.0 }));
    let id_b = s3.entries()[0].id;
    drop(s3.step(ToastEvent::PointerOver { now: 122.0 }));
    drop(s3.step(ToastEvent::PointerLeft { now: f64::NAN }));
    assert_eq!(effects(s3.step(ToastEvent::Tick { now: 130.0 })), vec![ToastEffect::WakeAt(133.0)]);
    assert_eq!(effects(s3.step(ToastEvent::Tick { now: 133.0 })), vec![ToastEffect::Closed(id_b)]);
}

#[test]
fn toast_event_derives_and_non_finite_shown_pauses_until_finite_clock() {
    let ev = ToastEvent::Shown { key: "k".into(), options: "msg", secs: Some(5.0), now: 1.0 };
    assert_eq!(ev.clone(), ev);
    assert_ne!(ev, ToastEvent::Dismissed { id: None, now: 1.0 });
    assert!(!format!("{ev:?}").is_empty());

    for bad_now in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut stack = ToastStack::<&str>::default();
        assert_eq!(
            effects(stack.step(ToastEvent::Shown {
                key: "t".into(),
                options: "T",
                secs: Some(5.0),
                now: bad_now,
            })),
            vec![]
        );
        let id = stack.entries()[0].id;
        assert_eq!(stack.entries()[0].timer, ToastTimer::Paused { left: 5.0 });
        assert_eq!(stack.next_due(), None);

        // Next finite clock resumes the paused timer instead of pinning it to `Forever`.
        assert_eq!(
            effects(stack.step(ToastEvent::Tick { now: 10.0 })),
            vec![ToastEffect::WakeAt(15.0)]
        );
        assert_eq!(stack.entries()[0].timer, ToastTimer::Running { due: 15.0 });
        assert_eq!(
            effects(stack.step(ToastEvent::Tick { now: 15.0 })),
            vec![ToastEffect::Closed(id)]
        );
    }
}

#[test]
fn toast_omits_blank_description_and_preserves_described_by() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let t_ws = Toast::new("t-ws")
            .label("Saved")
            .description("   ")
            .described_by("t-hint")
            .content(col().size(200.0, 40.0).child(text("Details").key("t-hint")))
            .build();
        let t_empty = Toast::new("t-empty")
            .label("Done")
            .description("")
            .content(col().size(200.0, 40.0))
            .build();
        col().child(t_ws).child(t_empty)
    }

    let mut rt = Runtime::new((), view, (300.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "t-ws").unwrap()["description"], "Details");
    assert!(find_a11y(&tree, "t-empty").unwrap()["description"].is_null());
}
