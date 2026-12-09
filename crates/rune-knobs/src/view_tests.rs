use super::*;
use crate::Knob;
use rune::{Cx, Env, Runtime};

struct T {
    knobs: Knobs,
}
const L: Knob = Knob::new("Left size", 0.0, 10.0, 5.0);
const I: Knob = Knob::new("Inner gap", 0.0, 1.0, 0.5);
const R: Knob = Knob::new("Right pad", 0.0, 40.0, 20.0);
const GROUPS: &[Group] = &[Group::new("Left", "left", &[L]), Group::new("Inner", "inner", &[I]), Group::new("Right", "right", &[R])];

fn view(s: &T, _: &mut Cx<T>) -> El {
    el().key("root")
        .w_full()
        .h_full()
        .child(
            row()
                .key("cols")
                .w_full()
                .h_full()
                .child(col().key("left").w(400.0).h_full().child(el().key("inner").w(200.0).h(200.0).mt(100.0).ml(100.0)))
                .child(col().key("right").grow(1.0).h_full()),
        )
        .child(layer(&s.knobs, GROUPS, Style::dark(), |s: &mut T| &mut s.knobs))
}

fn settle(rt: &mut Runtime<T>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn click(rt: &mut Runtime<T>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
    rt.pointer_move(x, y);
    settle(rt);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn press(rt: &mut Runtime<T>, key: rune::Key, shift: bool) {
    let mut ev = rune::KeyEvent { key, mods: Default::default() };
    ev.mods.shift = shift;
    rt.key(ev);
    settle(rt);
}

#[test]
fn hover_outlines_the_smallest_region_and_a_click_opens_its_knobs() {
    let mut s = T { knobs: Knobs::default() };
    s.knobs.show();
    s.knobs.pick_region();
    let mut rt = Runtime::new(s, view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);
    for (x, y, want) in [(150.0, 150.0, "Inner"), (50.0, 600.0, "Left"), (600.0, 500.0, "Right")] {
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert_eq!(rt.state.knobs.hover.as_deref(), Some(want), "at {x},{y}");
        assert!(rt.find("knobs-outline").is_some());
    }
    rt.pointer_move(150.0, 150.0);
    settle(&mut rt);
    rt.pointer_down(150.0, 150.0);
    rt.pointer_up(150.0, 150.0);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));
    assert!(rt.find("knobs-knob-0").is_some());

    click(&mut rt, "knobs-random");
    assert!(rt.state.knobs.values.contains_key("Inner gap"));
    assert!(rt.state.knobs.can_undo());

    click(&mut rt, "knobs-group");
    assert!(rt.find("knobs-group-menu").is_some());
    click(&mut rt, "knobs-group-hit-2");
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Right"));
    assert!(rt.find("knobs-group-menu").is_none());
}

#[test]
fn opens_on_a_group_and_outlines_only_when_hovering_group_picker_rows() {
    let mut s = T { knobs: Knobs::default() };
    s.knobs.show();
    let mut rt = Runtime::new(s, view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(rt.find("knobs-knob-0").is_some(), "first group is open");
    assert!(rt.find("knobs-outline").is_none());
    let (x, y) = rt.find("knobs-knob-0").unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(rt.find("knobs-outline").is_none(), "no outline over a knob");

    click(&mut rt, "knobs-group");
    let (x, y) = rt.find("knobs-group-hit-1").unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.hover.as_deref(), Some("Inner"));
    assert!(rt.find("knobs-outline").is_some());
}

#[test]
fn keyboard_steps_knobs_and_switches_groups() {
    let mut s = T { knobs: Knobs::default() };
    s.knobs.show();
    let mut rt = Runtime::new(s, view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);
    click(&mut rt, "knobs-card");
    let k = |rt: &Runtime<T>| rt.state.knobs.get(&L);
    press(&mut rt, rune::Key::Right, false);
    assert!((k(&rt) - 5.1).abs() < 1e-3, "{}", k(&rt));
    press(&mut rt, rune::Key::Left, true);
    assert!((k(&rt) - 4.1).abs() < 1e-3, "{}", k(&rt));
    press(&mut rt, rune::Key::Tab, false);
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));
    press(&mut rt, rune::Key::Text("[".into()), false);
    assert_eq!(rt.state.knobs.group.as_deref(), Some("Left"));
    press(&mut rt, rune::Key::Escape, false);
    assert!(!rt.state.knobs.open);
}

#[test]
fn undo_and_reset_are_disabled_until_there_is_something_to_undo() {
    let mut s = T { knobs: Knobs::default() };
    s.knobs.show();
    assert!(!s.knobs.can_undo() && !s.knobs.can_reset(&GROUPS[0]));
    let mut rt = Runtime::new(s, view, (1000.0, 700.0), Env::new(true, 1.0));
    settle(&mut rt);
    click(&mut rt, "knobs-undo");
    click(&mut rt, "knobs-reset");
    assert!(rt.state.knobs.values.is_empty());
    click(&mut rt, "knobs-random");
    assert!(rt.state.knobs.can_undo() && rt.state.knobs.can_reset(&GROUPS[0]));
    click(&mut rt, "knobs-reset");
    assert!(!rt.state.knobs.can_reset(&GROUPS[0]));
}

#[test]
fn moving_inside_one_region_while_picking_builds_nothing() {
    let mut s = T { knobs: Knobs::default() };
    s.knobs.show();
    s.knobs.pick_region();
    let mut rt = Runtime::new(s, view, (1000.0, 700.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    settle(&mut rt);
    rt.pointer_move(150.0, 150.0);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.hover.as_deref(), Some("Inner"));
    let commits = rt.stats.commits;
    for k in 1..=10 {
        rt.pointer_move(150.0 + k as f32 * 3.0, 150.0 + k as f32);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.stats.commits, commits, "the outline stays put");
    rt.pointer_move(50.0, 600.0);
    settle(&mut rt);
    assert_eq!(rt.state.knobs.hover.as_deref(), Some("Left"), "a new region still outlines");
    assert!(rt.stats.commits > commits);
    let (outline, region) = (rt.find("knobs-outline").unwrap(), rt.find("left").unwrap());
    assert!((outline.0 - region.0).abs() < 0.5 && (outline.1 - region.1).abs() < 0.5);
}

mod scale_and_menus {
    use super::*;

    const SPEED: Knob = Knob::new("Speed", 0.25, 4.0, 1.0).step(0.05);
    const SLOW: Knob = Knob::choice("Slow motion", &["Off", "On"], 0);
    const CAPSULE: Knob = Knob::new("Capsule radius", 0.0, 24.0, 12.0);
    const CHROME_EDGE: Knob = Knob::choice("Chrome border", &["Hairline", "Ring", "None"], 0);
    const DOCK_MAX: Knob = Knob::new("Dock max height", 160.0, 520.0, 320.0).step(8.0);
    const STREAM_PACE: Knob = Knob::new("Stream pace", 0.5, 2.0, 1.0);
    const TABLE_LOOK: Knob = Knob::choice(
        "Table surface",
        &["Flat", "Console v2", "Tonal tray", "Hairline", "Minimal", "Card"],
        1,
    );
    const TABLE_DENSITY: Knob = Knob::choice("Table density", &["Compact", "Balanced", "Roomy"], 1).label("Density");
    const CELL_PAD: Knob = Knob::new("Cell padding", 4.0, 20.0, 10.0).step(1.0);

    const MANY_GROUPS: &[Group] = &[
        Group::new("Global", "left", &[SPEED, SLOW]),
        Group::new("Composer", "inner", &[CAPSULE]),
        Group::new("Composer chrome", "inner", &[CHROME_EDGE]).under("Composer"),
        Group::new("Question dock", "inner", &[DOCK_MAX]),
        Group::new("Timeline", "right", &[STREAM_PACE]),
        Group::new("Timeline spacing", "right", &[L]).under("Timeline"),
        Group::new("Timeline headers", "right", &[I]).under("Timeline"),
        Group::new("Tables", "right", &[TABLE_LOOK, TABLE_DENSITY, CELL_PAD]),
        Group::new("Scroll bar", "right", &[R]),
        Group::new("Tool groups", "right", &[L]),
        Group::new("Working", "right", &[I]),
        Group::new("Terminal", "right", &[R]),
        Group::new("Header", "left", &[L]),
        Group::new("Dividers", "left", &[I]),
        Group::new("Copy", "left", &[R]),
        Group::new("Popover", "left", &[L]),
    ];

    fn many_view(s: &T, _: &mut Cx<T>) -> El {
        el().key("root")
            .w_full()
            .h_full()
            .child(
                row()
                    .key("cols")
                    .w_full()
                    .h_full()
                    .child(col().key("left").w(400.0).h_full().child(el().key("inner").w(200.0).h(200.0)))
                    .child(col().key("right").grow(1.0).h_full()),
            )
            .child(layer(&s.knobs, MANY_GROUPS, Style::dark(), |s: &mut T| &mut s.knobs))
    }

    fn key_rect(rt: &Runtime<T>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no {key}"))
            .rect
    }

    #[test]
    fn searchable_group_picker_handles_many_groups_and_knob_queries_without_layout_shift() {
        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        let mut rt = Runtime::new(s, many_view, (1000.0, 760.0), Env::new(true, 2.0));
        settle(&mut rt);

        let panel_before = key_rect(&rt, "knobs-panel");
        let picker_before = key_rect(&rt, "knobs-group");
        let card_before = key_rect(&rt, "knobs-card");
        assert_eq!(panel_before[2], 300.0);
        assert!(
            picker_before[0] >= panel_before[0]
                && picker_before[0] + picker_before[2] <= panel_before[0] + panel_before[2] + 0.01,
            "group picker stays inside the 300 pt panel: {picker_before:?} vs {panel_before:?}",
        );

        // Opening the group picker mounts all 16 groups out-of-flow with zero panel layout shift.
        click(&mut rt, "knobs-group");
        assert!(rt.find("knobs-group-menu").is_some());
        assert!(rt.find("knobs-group-hit-15").is_some(), "all 16 groups are reachable");
        assert_eq!(key_rect(&rt, "knobs-panel"), panel_before);
        assert_eq!(key_rect(&rt, "knobs-group"), picker_before);
        assert_eq!(key_rect(&rt, "knobs-card"), card_before);

        // Typing filters across group names and knob titles; Enter jumps straight to that knob's group.
        for ch in "cell pad".chars() {
            rt.key(rune::KeyEvent { key: rune::Key::Text(ch.to_string()), mods: Default::default() });
        }
        settle(&mut rt);
        assert_eq!(rt.state.knobs.hover.as_deref(), Some("Tables"), "top match outlines its group");
        press(&mut rt, rune::Key::Enter, false);
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Tables"));
        assert_eq!(rt.state.knobs.cursor, 2, "cursor lands on Cell padding");
        assert!(rt.find("knobs-group-menu").is_none());

        // Focus returns to `knobs-panel` after Enter without an extra click, so `/` reopens the picker.
        press(&mut rt, rune::Key::Text("/".into()), false);
        assert!(rt.find("knobs-group-menu").is_some());
        press(&mut rt, rune::Key::Escape, false);
        assert!(rt.find("knobs-group-menu").is_none());
        assert!(rt.state.knobs.open, "first Esc kept the panel open");
    }

    #[test]
    fn multi_choice_dropdown_opens_without_layout_shift_and_picks_options() {
        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        s.knobs.pick("Tables");
        let mut rt = Runtime::new(s, many_view, (1000.0, 760.0), Env::new(true, 2.0));
        settle(&mut rt);

        // 6-option `Table surface` renders as a compact single-row dropdown trigger; 3-option
        // `Table density` stays an inline segmented control.
        let dropdown_row = key_rect(&rt, "knobs-knob-0");
        let segmented_row = key_rect(&rt, "knobs-knob-1");
        assert_eq!(dropdown_row[3], 36.0);
        assert_eq!(segmented_row[3], 36.0);
        assert!(rt.find("knobs-choice-7-0").is_some(), "dropdown trigger mounted");
        assert!(rt.find("opt-2").is_some(), "segmented option mounted");

        let panel_before = key_rect(&rt, "knobs-panel");
        let card_before = key_rect(&rt, "knobs-card");

        // Opening the dropdown causes zero layout shift.
        click(&mut rt, "knobs-choice-7-0");
        assert!(rt.find("knobs-choice-menu").is_some());
        assert!(rt.find("knobs-opt-5").is_some());
        assert_eq!(key_rect(&rt, "knobs-panel"), panel_before);
        assert_eq!(key_rect(&rt, "knobs-card"), card_before);

        // Clicking an option selects it and closes the menu.
        click(&mut rt, "knobs-opt-3");
        assert_eq!(rt.state.knobs.get(&TABLE_LOOK), 3.0);
        assert!(rt.find("knobs-choice-menu").is_none());

        // Keyboard arrows + Enter and outside click also drive and dismiss the dropdown.
        click(&mut rt, "knobs-choice-7-0");
        press(&mut rt, rune::Key::Down, false);
        press(&mut rt, rune::Key::Enter, false);
        assert_eq!(rt.state.knobs.get(&TABLE_LOOK), 4.0);
        assert!(rt.find("knobs-choice-menu").is_none());

        click(&mut rt, "knobs-choice-7-0");
        assert!(rt.find("knobs-choice-menu").is_some());
        rt.pointer_down(40.0, 40.0);
        rt.pointer_up(40.0, 40.0);
        settle(&mut rt);
        assert!(rt.find("knobs-choice-menu").is_none(), "outside click dismisses dropdown");
        assert!(rt.state.knobs.open, "panel remains open");
    }

    fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    }

    #[test]
    fn group_picker_restores_focus_under_keyboard_focus_only() {
        fn kfo_view(s: &T, cx: &mut Cx<T>) -> El {
            cx.keyboard_focus_only();
            many_view(s, cx)
        }

        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        let mut rt = Runtime::new(s, kfo_view, (1000.0, 760.0), Env::new(true, 2.0));
        settle(&mut rt);

        click(&mut rt, "knobs-group");
        assert_eq!(focused_key(&rt).as_deref(), Some("knobs-group-input"));
        for ch in "cell pad".chars() {
            rt.key(rune::KeyEvent { key: rune::Key::Text(ch.to_string()), mods: Default::default() });
        }
        settle(&mut rt);
        press(&mut rt, rune::Key::Enter, false);
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Tables"));
        assert_eq!(focused_key(&rt).as_deref(), Some("knobs-panel"));

        // Without clicking the panel again, `/` reopens the picker and Esc returns focus to `knobs-panel`.
        press(&mut rt, rune::Key::Text("/".into()), false);
        assert!(rt.find("knobs-group-menu").is_some());
        press(&mut rt, rune::Key::Escape, false);
        assert!(rt.find("knobs-group-menu").is_none());
        assert_eq!(focused_key(&rt).as_deref(), Some("knobs-panel"));

        press(&mut rt, rune::Key::Right, false);
        assert_eq!(rt.state.knobs.get(&CELL_PAD), 11.0);
    }

    #[test]
    fn inline_group_picker_restores_focus_to_playground_slot_and_leaves_digits_to_variants() {
        #[derive(Default)]
        struct P {
            knobs: Knobs,
            variant: usize,
        }

        fn stage(_: &P, _: &mut Cx<P>) -> El {
            el().key("stage").w(120.0).h(80.0)
        }

        fn side_col(s: &P, active: bool, _: &mut Cx<P>) -> El {
            inline(&s.knobs, MANY_GROUPS, Style::dark(), |s: &mut P| &mut s.knobs, active)
        }

        let story = rune::Story::new("Demo/Inline", P::default, stage)
            .variant("First", |s| s.variant = 1)
            .variant("Second", |s| s.variant = 2)
            .side_keys(side_col, crate::side_key(MANY_GROUPS, |s: &mut P| &mut s.knobs));
        let spec = rune::AppSpec::new("InlineTest", (900.0, 640.0), P::default, stage);
        let mut rt = rune::App::new(spec)
            .playground(rune::Playground::new().story(story))
            .headless_runtime((900.0, 640.0), Env::new(true, 1.0));
        rt.open_playground("demo-inline", None);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }

        let send = |rt: &mut Runtime<P>, key: rune::Key| {
            rt.key(rune::KeyEvent { key, mods: Default::default() });
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
        };

        // Move keyboard focus from the playground story list into `playground-slot-0`.
        send(&mut rt, rune::Key::Right);
        assert_eq!(focused_key(&rt).as_deref(), Some("playground-slot-0"));

        // `/` opens Menu::Groups; Enter picks the filtered group and restores focus to `playground-slot-0`.
        send(&mut rt, rune::Key::Text("/".into()));
        assert_eq!(focused_key(&rt).as_deref(), Some("knobs-group-input"));
        for ch in "tables".chars() {
            send(&mut rt, rune::Key::Text(ch.to_string()));
        }
        send(&mut rt, rune::Key::Enter);
        assert_eq!(
            rt.playground_state::<P>().and_then(|s| s.knobs.group.clone()).as_deref(),
            Some("Tables"),
        );
        assert_eq!(focused_key(&rt).as_deref(), Some("playground-slot-0"));

        // Esc from Menu::Groups also restores focus to `playground-slot-0`.
        send(&mut rt, rune::Key::Text("/".into()));
        assert!(rt.find("knobs-group-menu").is_some());
        send(&mut rt, rune::Key::Escape);
        assert!(rt.find("knobs-group-menu").is_none());
        assert_eq!(focused_key(&rt).as_deref(), Some("playground-slot-0"));

        // When no menu is open, `1`–`9` stay available to Playground variants even on a choice row.
        send(&mut rt, rune::Key::Down); // Table density (choice)
        send(&mut rt, rune::Key::Text("2".into()));
        assert_eq!(rt.playground_state::<P>().map(|s| s.variant), Some(2));
    }

    #[test]
    fn keyboard_opens_dropdown_and_digits_pick_choices_in_layer() {
        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        s.knobs.pick("Tables");
        let mut rt = Runtime::new(s, many_view, (1000.0, 760.0), Env::new(true, 2.0));
        settle(&mut rt);

        click(&mut rt, "knobs-head");
        assert_eq!(rt.state.knobs.cursor, 0);

        // Enter opens Shape::Dropdown from the keyboard; Down + Enter picks an option.
        press(&mut rt, rune::Key::Enter, false);
        assert!(rt.find("knobs-choice-menu").is_some());
        press(&mut rt, rune::Key::Down, false);
        press(&mut rt, rune::Key::Enter, false);
        assert_eq!(rt.state.knobs.get(&TABLE_LOOK), 2.0);
        assert!(rt.find("knobs-choice-menu").is_none());

        // Space also opens Shape::Dropdown, and 1–9 selects an option and closes it.
        press(&mut rt, rune::Key::Text(" ".into()), false);
        assert!(rt.find("knobs-choice-menu").is_some());
        press(&mut rt, rune::Key::Text("5".into()), false);
        assert_eq!(rt.state.knobs.get(&TABLE_LOOK), 4.0);
        assert!(rt.find("knobs-choice-menu").is_none());

        // On an inline segmented choice in `layer`, 1–9 picks directly and Enter anchors cleanly.
        press(&mut rt, rune::Key::Down, false);
        assert_eq!(rt.state.knobs.cursor, 1);
        press(&mut rt, rune::Key::Text("3".into()), false);
        assert_eq!(rt.state.knobs.get(&TABLE_DENSITY), 2.0);
        press(&mut rt, rune::Key::Enter, false);
        assert!(rt.find("knobs-choice-7-1").is_some());
        assert!(rt.find("knobs-choice-menu").is_some());
        press(&mut rt, rune::Key::Escape, false);
        assert!(rt.find("knobs-choice-menu").is_none());
    }
}

mod inline_width {
    use super::*;

    const WIDE: Knob = Knob::new("A rather long slider label here", 0.0, 100.0, 50.0).step(1.0);
    const PICK: Knob = Knob::choice("Tint", &["Plain", "Accent", "Raised"], 1);
    const MANY: Knob = Knob::choice(
        "Corner style",
        &["Sharp", "Soft", "Round", "Pill", "Squircle"],
        0,
    );
    const G: &[Group] = &[Group::new("Card", "card", &[L, WIDE, PICK, MANY])];

    struct W {
        knobs: Knobs,
        w: f32,
    }

    fn inline_view(s: &W, _: &mut Cx<W>) -> El {
        row()
            .key("root")
            .w_full()
            .h_full()
            .child(col().key("column").w(s.w).child(inline(
                &s.knobs,
                G,
                Style::dark(),
                |s: &mut W| &mut s.knobs,
                false,
            )))
    }

    fn rects(w: f32) -> Vec<rune::ElementInfo> {
        let mut rt = Runtime::new(
            W {
                knobs: Knobs::default(),
                w,
            },
            inline_view,
            (400.0, 700.0),
            Env::new(true, 1.0),
        );
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        rt.elements()
    }

    fn rect(es: &[rune::ElementInfo], key: &str) -> [f32; 4] {
        es.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no {key}"))
            .rect
    }

    #[test]
    fn rows_stay_inside_the_column_at_240_and_300() {
        for w in [200.0, 240.0, 300.0] {
            let es = rects(w);
            let card = rect(&es, "knobs-card");
            assert!(
                card[0] >= 0.0 && card[0] + card[2] <= w + 0.01,
                "card in {w}: {card:?}"
            );
            for e in es
                .iter()
                .filter(|e| e.path.contains("knobs-card") && e.key.is_some())
            {
                let r = e.rect;
                assert!(
                    r[0] >= card[0] - 0.01 && r[0] + r[2] <= card[0] + card[2] + 0.01,
                    "{:?} at {w}: {r:?} vs {card:?}",
                    e.key
                );
            }
        }
    }

    #[test]
    fn the_slider_track_is_usable_and_grows_with_the_column() {
        let mut last = 0.0;
        for w in [200.0, 240.0, 300.0] {
            let es = rects(w);
            let track = rect(&es, "knobs-knob-0");
            assert!(track[2] > 100.0, "{w}: {track:?}");
            assert!(track[2] > last, "{w}");
            last = track[2];
            let fill = es
                .iter()
                .find(|e| e.path.contains("knobs-knob-0") && e.key.as_deref() == Some("fill"))
                .unwrap()
                .rect;
            assert!(
                (fill[2] - track[2] * 0.5).abs() < 0.6,
                "fill is the value's share of the track at {w}: {fill:?}"
            );
        }
    }

    #[test]
    fn a_choice_with_many_or_wide_options_collapses_to_a_single_row_dropdown() {
        let wide = rects(300.0);
        let narrow = rects(200.0);
        // 5-option `MANY` is always a single-row dropdown.
        assert_eq!(rect(&wide, "knobs-knob-3")[3], 36.0);
        assert_eq!(rect(&narrow, "knobs-knob-3")[3], 36.0);
        // 3-option `PICK` fits segmented at 300 pt, and collapses to a single-row dropdown at 200 pt.
        assert!(wide.iter().any(|e| e.key.as_deref() == Some("opt-1")));
        assert!(narrow.iter().any(|e| e.key.as_deref() == Some("knobs-choice-0-2")));
        assert_eq!(rect(&narrow, "knobs-knob-2")[3], 36.0);

        // An inactive inline panel renders no 1–9 digit badges even after keyboard interaction.
        let knobs = Knobs { kbd: true, cursor: 2, ..Default::default() };
        let mut rt = Runtime::new(W { knobs, w: 300.0 }, inline_view, (400.0, 700.0), Env::new(true, 1.0));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("digit")));
    }

    #[test]
    fn the_floating_panel_keeps_its_300_points() {
        let mut s = T {
            knobs: Knobs::default(),
        };
        s.knobs.show();
        let mut rt = Runtime::new(s, view, (1000.0, 700.0), Env::new(true, 1.0));
        settle(&mut rt);
        let p = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("knobs-panel"))
            .unwrap()
            .rect;
        assert_eq!(p[2], 300.0);
    }
}

mod zero_rebuild_drag {
    use super::*;
    use rune::Tracked;

    struct TrackedHost {
        knobs: Tracked<Box<Knobs>>,
        lens_calls: usize,
        rtl: bool,
    }

    impl TrackedHost {
        fn open(rtl: bool) -> Self {
            let mut k = Knobs::default();
            k.show();
            Self {
                knobs: Tracked::new(Box::new(k)),
                lens_calls: 0,
                rtl,
            }
        }
    }

    fn counted_lens(s: &mut TrackedHost) -> &mut Knobs {
        s.lens_calls += 1;
        &mut s.knobs
    }

    fn tracked_view(s: &TrackedHost, _: &mut Cx<TrackedHost>) -> El {
        let dir = if s.rtl { Direction::Rtl } else { Direction::Ltr };
        el().key("root")
            .w_full()
            .h_full()
            .dir(dir)
            .child(
                row()
                    .key("cols")
                    .w_full()
                    .h_full()
                    .child(col().key("left").w(400.0).h_full().child(el().key("inner").w(200.0).h(200.0)))
                    .child(col().key("right").grow(1.0).h_full()),
            )
            .child(layer(&s.knobs, GROUPS, Style::dark(), counted_lens))
    }

    fn settle_tracked(rt: &mut Runtime<TrackedHost>) {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn rect_of(rt: &Runtime<TrackedHost>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no {key}"))
            .rect
    }

    fn grab_at(rt: &Runtime<TrackedHost>) -> (f32, f32) {
        let head = rect_of(rt, "knobs-head");
        (head[0] + 24.0, head[1] + head[3] * 0.5)
    }

    #[test]
    fn floating_drag_moves_50_steps_on_live_offset_with_at_most_one_lens_call() {
        let mut rt = Runtime::new(TrackedHost::open(false), tracked_view, (1000.0, 700.0), Env::new(true, 1.0));
        settle_tracked(&mut rt);

        let home = rect_of(&rt, "knobs-panel");
        let (gx, gy) = grab_at(&rt);
        rt.pointer_move(gx, gy);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.cursor(), Cursor::Grab);

        // 1. Accidental click with sub-4pt tremor invokes `lens` 0 times.
        rt.state.lens_calls = 0;
        let v_before_click = Tracked::version(&rt.state.knobs);
        rt.pointer_down(gx, gy);
        rt.frame(1.0 / 120.0);
        rt.pointer_move(gx - 3.0, gy + 2.0);
        rt.frame(1.0 / 120.0);
        rt.pointer_up(gx - 3.0, gy + 2.0);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.lens_calls, 0, "click within DRAG_SLOP must not call lens");
        assert_eq!(Tracked::version(&rt.state.knobs), v_before_click);
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);

        // 2. Press + 50 consecutive `Phase::Move` events (spanning >0.4s so debug live_only_check runs).
        rt.state.lens_calls = 0;
        let v_before_down = Tracked::version(&rt.state.knobs);
        rt.pointer_down(gx, gy);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.lens_calls, 0, "Phase::Down must not call lens");
        assert_eq!(Tracked::version(&rt.state.knobs), v_before_down);

        let mut v_after_promote = None;
        for step in 1..=50 {
            let dx = -5.2 * step as f32; // step 1 is -5.2 pt (past 4 pt DRAG_SLOP); step 50 is -260 pt
            let dy = 3.1 * step as f32; // step 50 is +155 pt
            rt.pointer_move(gx + dx, gy + dy);
            rt.frame(1.0 / 120.0);
            assert_eq!(rt.cursor(), Cursor::Grabbing, "step {step}");
            let cur = rect_of(&rt, "knobs-panel");
            assert!((cur[0] - (home[0] + dx)).abs() < 0.5, "step {step} x: {cur:?} vs {home:?}");
            assert!((cur[1] - (home[1] + dy)).abs() < 0.5, "step {step} y: {cur:?} vs {home:?}");
            if step == 1 {
                assert!(rt.state.lens_calls <= 1, "at most 1 lens call on Pending -> Dragging");
                v_after_promote = Some(Tracked::version(&rt.state.knobs));
            } else {
                assert_eq!(
                    Tracked::version(&rt.state.knobs),
                    v_after_promote.unwrap(),
                    "move {step} must not bump Tracked::version"
                );
            }
        }
        assert!(
            rt.state.lens_calls <= 1,
            "50 consecutive Phase::Move events called lens {} times (expected <= 1)",
            rt.state.lens_calls
        );
        assert!(
            rt.live_only_warnings().is_empty(),
            "unexpected live_only warnings: {:?}",
            rt.live_only_warnings()
        );

        // Release commits final `panel_offset` once and snaps `drag_live` back to zero with no jump.
        let calls_before_up = rt.state.lens_calls;
        rt.pointer_up(gx - 260.0, gy + 155.0);
        settle_tracked(&mut rt);
        assert_eq!(rt.state.lens_calls, calls_before_up + 1, "Phase::Up commits once");
        assert_eq!(rt.cursor(), Cursor::Grab);
        assert_eq!(rt.state.knobs.panel_drag.live().get(), [0.0, 0.0]);
        assert!((rt.state.knobs.panel_offset()[0] - (-260.0)).abs() < 1e-3);
        assert!((rt.state.knobs.panel_offset()[1] - 155.0).abs() < 1e-3);
        let landed = rect_of(&rt, "knobs-panel");
        assert!((landed[0] - (home[0] - 260.0)).abs() < 0.5, "{landed:?} vs {home:?}");
        assert!((landed[1] - (home[1] + 155.0)).abs() < 0.5, "{landed:?} vs {home:?}");

        // 3. Cancel rollback restores pre-drag offset and clears live delta.
        let (mx, my) = grab_at(&rt);
        rt.state.lens_calls = 0;
        rt.pointer_down(mx, my);
        rt.frame(1.0 / 120.0);
        for step in 1..=10 {
            rt.pointer_move(mx - 12.0 * step as f32, my + 8.0 * step as f32);
            rt.frame(1.0 / 120.0);
        }
        assert!(rt.state.lens_calls <= 1);
        assert!((rect_of(&rt, "knobs-panel")[0] - (landed[0] - 120.0)).abs() < 0.5);
        rt.cancel_pointer();
        settle_tracked(&mut rt);
        assert_eq!(rt.state.knobs.panel_drag.live().get(), [0.0, 0.0]);
        assert!((rt.state.knobs.panel_offset()[0] - (-260.0)).abs() < 1e-3);
        assert!((rt.state.knobs.panel_offset()[1] - 155.0).abs() < 1e-3);
        assert!((rect_of(&rt, "knobs-panel")[0] - landed[0]).abs() < 0.5);
        assert!((rect_of(&rt, "knobs-panel")[1] - landed[1]).abs() < 0.5);

        // 4. Clamping across 50 moves past window edges keeps panel inside 12 pt margins.
        let (mx, my) = grab_at(&rt);
        rt.state.lens_calls = 0;
        rt.pointer_down(mx, my);
        rt.frame(1.0 / 120.0);
        for step in 1..=50 {
            rt.pointer_move(mx - 30.0 * step as f32, my + 25.0 * step as f32);
            rt.frame(1.0 / 120.0);
        }
        assert!(rt.state.lens_calls <= 1);
        let clamped_mid = rect_of(&rt, "knobs-panel");
        assert!((clamped_mid[0] - MARGIN).abs() < 0.5, "clamped left: {clamped_mid:?}");
        assert!(
            (clamped_mid[1] + clamped_mid[3] - (700.0 - MARGIN)).abs() < 0.5,
            "clamped bottom: {clamped_mid:?}"
        );
        rt.pointer_up(mx - 1500.0, my + 1250.0);
        settle_tracked(&mut rt);
        assert!((rt.state.knobs.panel_offset()[0] - (MARGIN - home[0])).abs() < 0.5);
        assert!((rect_of(&rt, "knobs-panel")[0] - MARGIN).abs() < 0.5);

        // 5. Double-click header resets back to top-right smoothly without drag-phase lens churn.
        let (cx, cy) = grab_at(&rt);
        let clamped_pos = rect_of(&rt, "knobs-panel");
        rt.state.lens_calls = 0;
        rt.pointer_down(cx, cy);
        rt.pointer_move(cx + 1.0, cy);
        rt.pointer_up(cx + 1.0, cy);
        rt.frame(0.05);
        assert_eq!(rt.state.lens_calls, 0, "first click of double-click makes 0 lens calls");
        rt.pointer_down(cx + 1.0, cy);
        rt.pointer_move(cx, cy + 1.0);
        rt.pointer_up(cx, cy + 1.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.lens_calls, 1, "only on_double_press calls lens once");
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
        let mid_flight = rect_of(&rt, "knobs-panel");
        assert!(mid_flight[0] > clamped_pos[0] + 1.0 && mid_flight[0] < home[0] - 10.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let reset_rect = rect_of(&rt, "knobs-panel");
        assert!((reset_rect[0] - home[0]).abs() < 0.5);
        assert!((reset_rect[1] - home[1]).abs() < 0.5);

        // 6. RTL ancestor keeps drag physical and zero-rebuild across 50 moves.
        let mut rtl_rt = Runtime::new(TrackedHost::open(true), tracked_view, (1000.0, 700.0), Env::new(true, 1.0));
        settle_tracked(&mut rtl_rt);
        let rtl_home = rect_of(&rtl_rt, "knobs-panel");
        assert!((rtl_home[0] - (1000.0 - MARGIN - W)).abs() < 0.5);
        let (rx, ry) = grab_at(&rtl_rt);
        rtl_rt.state.lens_calls = 0;
        rtl_rt.pointer_down(rx, ry);
        rtl_rt.frame(1.0 / 120.0);
        for step in 1..=50 {
            rtl_rt.pointer_move(rx - 4.5 * step as f32, ry + 2.0 * step as f32);
            rtl_rt.frame(1.0 / 120.0);
        }
        assert!(rtl_rt.state.lens_calls <= 1);
        assert!(rtl_rt.live_only_warnings().is_empty());
        let rtl_mid = rect_of(&rtl_rt, "knobs-panel");
        assert!((rtl_mid[0] - (rtl_home[0] - 225.0)).abs() < 0.5, "rtl x uninverted: {rtl_mid:?}");
        assert!((rtl_mid[1] - (rtl_home[1] + 100.0)).abs() < 0.5, "rtl y: {rtl_mid:?}");
        rtl_rt.pointer_up(rx - 225.0, ry + 100.0);
        settle_tracked(&mut rtl_rt);
        assert_eq!(rtl_rt.state.knobs.panel_offset(), [-225.0, 100.0]);
        let rtl_landed = rect_of(&rtl_rt, "knobs-panel");
        assert!((rtl_landed[0] - (rtl_home[0] - 225.0)).abs() < 0.5);
        assert!((rtl_landed[1] - (rtl_home[1] + 100.0)).abs() < 0.5);
    }
}

