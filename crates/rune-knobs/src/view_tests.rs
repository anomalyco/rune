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

mod drag_and_group_switch {
    use super::*;
    use rune::{Cursor, Key, KeyEvent, KeyPlatform, Mods};

    const CHOICES: Knob = Knob::choice(
        "Surface",
        &["Flat", "Soft", "Tonal", "Hairline", "Minimal", "Card"],
        1,
    );
    const DRAG_GROUPS: &[Group] = &[
        Group::new("Left", "left", &[L, CHOICES]),
        Group::new("Inner", "inner", &[I]),
        Group::new("Right", "right", &[R]),
    ];

    fn drag_view(s: &T, _: &mut Cx<T>) -> El {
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
            .child(layer(&s.knobs, DRAG_GROUPS, Style::dark(), |s: &mut T| &mut s.knobs))
    }

    fn key_rect(rt: &Runtime<T>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no {key}"))
            .rect
    }

    fn head_grab_point(rt: &Runtime<T>) -> (f32, f32) {
        let head = key_rect(rt, "knobs-head");
        // Over the title / empty area on the left side of the header, clear of the tool buttons.
        (head[0] + 24.0, head[1] + head[3] * 0.5)
    }

    fn group_chord(ch: char) -> KeyEvent {
        let mods = Mods {
            alt: true,
            ctrl: true,
            cmd: KeyPlatform::current() != KeyPlatform::Mac,
            ..Default::default()
        };
        KeyEvent { key: Key::Text(ch.to_string()), mods }
    }

    #[test]
    fn clamp_panel_offset_keeps_panel_in_margins_and_header_reachable() {
        let layer = (1000.0, 700.0);
        let panel = (300.0, 200.0);
        assert_eq!(clamp_panel_offset([0.0, 0.0], layer, panel), [0.0, 0.0]);
        assert_eq!(clamp_panel_offset([-200.0, 150.0], layer, panel), [-200.0, 150.0]);
        // Left edge clamps to x = MARGIN (default_x = 1000 - 12 - 300 = 688, min_dx = 12 - 688 = -676).
        assert_eq!(clamp_panel_offset([-9999.0, 0.0], layer, panel), [-676.0, 0.0]);
        // Right and top edges clamp to default top-right dock (0, 0).
        assert_eq!(clamp_panel_offset([500.0, -500.0], layer, panel), [0.0, 0.0]);
        // Bottom edge clamps to y = 700 - 12 - 200 = 488 (max_dy = 476).
        assert_eq!(clamp_panel_offset([0.0, 9999.0], layer, panel), [0.0, 476.0]);
        // Non-finite values sanitize to 0.
        assert_eq!(clamp_panel_offset([f32::NAN, f32::INFINITY], layer, panel), [0.0, 0.0]);

        // Slightly narrower than panel + 2*MARGIN centers horizontally (310 -> x = 5, default_x = -2).
        let narrow = clamp_panel_offset([-80.0, 0.0], (310.0, 700.0), panel);
        assert!((narrow[0] - 7.0).abs() < 1e-3, "{narrow:?}");

        // Ultra-narrow window pins left edge to x = 0 so title/drag strip stays reachable (default_x = -112).
        let tiny_w = clamp_panel_offset([-80.0, 0.0], (200.0, 700.0), panel);
        assert!((tiny_w[0] - 112.0).abs() < 1e-3, "{tiny_w:?}");

        // Short window taller than header keeps header at y = MARGIN (dy = 0).
        let short = clamp_panel_offset([0.0, 300.0], (1000.0, 150.0), panel);
        assert_eq!(short, [0.0, 0.0]);

        // Ultra-short window pins header to y = 0 (dy = -MARGIN).
        let tiny_h = clamp_panel_offset([0.0, 300.0], (1000.0, 24.0), panel);
        assert_eq!(tiny_h, [0.0, -MARGIN]);
    }

    #[test]
    fn header_drag_moves_panel_updates_cursor_and_keeps_hit_targets_and_menus_aligned() {
        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
        settle(&mut rt);

        let before = key_rect(&rt, "knobs-panel");
        assert!((before[0] - (1000.0 - MARGIN - W)).abs() < 0.5, "{before:?}");
        assert!((before[1] - MARGIN).abs() < 0.5, "{before:?}");

        let (gx, gy) = head_grab_point(&rt);
        rt.pointer_move(gx, gy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), Cursor::Grab);

        // Press switches to Grabbing; dragging moves the panel 1:1.
        rt.pointer_down(gx, gy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), Cursor::Grabbing);
        rt.pointer_move(gx - 380.0, gy + 240.0);
        settle(&mut rt);
        assert_eq!(rt.cursor(), Cursor::Grabbing);
        rt.pointer_up(gx - 380.0, gy + 240.0);
        settle(&mut rt);
        assert_eq!(rt.cursor(), Cursor::Grab);

        let after = key_rect(&rt, "knobs-panel");
        assert!((after[0] - (before[0] - 380.0)).abs() < 0.5, "x: {after:?} vs {before:?}");
        assert!((after[1] - (before[1] + 240.0)).abs() < 0.5, "y: {after:?} vs {before:?}");
        assert_eq!(rt.state.knobs.panel_offset(), [-380.0, 240.0]);

        // Slider inside the moved panel hit-tests at its new position.
        let slider = key_rect(&rt, "knobs-knob-0");
        assert!(slider[0] >= after[0] && slider[0] < before[0]);
        let sy = slider[1] + slider[3] * 0.5;
        let sx = slider[0] + slider[2] * 0.8;
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        settle(&mut rt);
        assert!(rt.state.knobs.get(&L) > 7.5, "slider hit at new rect: {}", rt.state.knobs.get(&L));

        // Choice dropdown anchors at the panel's new position and selects an option cleanly.
        let trigger = key_rect(&rt, "knobs-choice-0-1");
        click(&mut rt, "knobs-choice-0-1");
        let choice_menu = key_rect(&rt, "knobs-choice-menu");
        assert!(
            ((choice_menu[0] + choice_menu[2]) - (trigger[0] + trigger[2])).abs() <= 2.0,
            "choice menu aligns to moved trigger: menu={choice_menu:?} trigger={trigger:?}"
        );
        assert!(
            choice_menu[0] < before[0],
            "choice menu moved with panel instead of staying at top-right: {choice_menu:?}"
        );
        click(&mut rt, "knobs-opt-4");
        assert_eq!(rt.state.knobs.get(&CHOICES), 4.0);
        assert!(rt.find("knobs-choice-menu").is_none());

        // Group picker anchors at the moved trigger and switches groups cleanly.
        let picker = key_rect(&rt, "knobs-group");
        click(&mut rt, "knobs-group");
        let group_menu = key_rect(&rt, "knobs-group-menu");
        assert!(
            (group_menu[0] - picker[0]).abs() <= 2.0,
            "group menu aligns to moved picker: menu={group_menu:?} picker={picker:?}"
        );
        click(&mut rt, "knobs-group-hit-1");
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));

        // Offset persists across close + reopen within the session.
        rt.state.knobs.close();
        settle(&mut rt);
        rt.state.knobs.show();
        settle(&mut rt);
        let reopened = key_rect(&rt, "knobs-panel");
        assert!((reopened[0] - after[0]).abs() < 0.5, "{reopened:?} vs {after:?}");
        assert!((reopened[1] - after[1]).abs() < 0.5, "{reopened:?} vs {after:?}");
    }

    #[test]
    fn header_controls_never_start_drag_and_drag_start_closes_open_menu() {
        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
        settle(&mut rt);

        let before = key_rect(&rt, "knobs-panel");

        // Disabled tool button (knobs-undo) neither shows Grab nor starts dragging.
        let (ux, uy) = rt.find("knobs-undo").unwrap();
        rt.pointer_move(ux, uy);
        rt.frame(1.0 / 60.0);
        assert_ne!(rt.cursor(), Cursor::Grab, "disabled undo must not show Grab");
        rt.pointer_down(ux, uy);
        rt.pointer_move(ux - 100.0, uy + 80.0);
        rt.pointer_up(ux - 100.0, uy + 80.0);
        settle(&mut rt);
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
        assert_eq!(key_rect(&rt, "knobs-panel"), before);

        // Enabled tool button (knobs-random) neither shows Grab nor drags, and still runs its click.
        let (rx, ry) = rt.find("knobs-random").unwrap();
        rt.pointer_move(rx, ry);
        rt.frame(1.0 / 60.0);
        assert_ne!(rt.cursor(), Cursor::Grab, "enabled random must not show Grab");
        click(&mut rt, "knobs-random");
        assert!(rt.state.knobs.can_undo());
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);

        // Starting a drag while a menu is open closes the menu so nothing floats detached.
        rt.state.knobs.open_groups(DRAG_GROUPS);
        assert!(rt.state.knobs.menu_open());
        rt.state.knobs.step_panel_drag(PanelDragEvent::Down { clamped: [0.0, 0.0] });
        assert!(!rt.state.knobs.menu_open());
        rt.state.knobs.step_panel_drag(PanelDragEvent::Move {
            dx: -120.0,
            dy: 60.0,
            bounds: Some(((1000.0, 700.0), (300.0, 200.0))),
        });
        assert_eq!(rt.state.knobs.panel_offset(), [-120.0, 60.0]);
        // Cancelling a drag restores the pre-drag offset.
        rt.state.knobs.step_panel_drag(PanelDragEvent::Up { cancelled: true });
        assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0]);
        assert!(!rt.state.knobs.is_dragging_panel());
    }

    #[test]
    fn shrinking_window_clamps_panel_and_drag_starts_without_jump() {
        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
        settle(&mut rt);

        let (gx, gy) = head_grab_point(&rt);
        rt.pointer_down(gx, gy);
        rt.pointer_move(gx - 500.0, gy + 360.0);
        rt.pointer_up(gx - 500.0, gy + 360.0);
        settle(&mut rt);

        // Shrink window smaller than the dragged offset: panel clamps inside 12 pt margins.
        rt.set_viewport((460.0, 340.0), 1.0);
        settle(&mut rt);
        let shrunk = key_rect(&rt, "knobs-panel");
        assert!(shrunk[0] >= MARGIN - 0.5, "clamped left: {shrunk:?}");
        assert!(shrunk[0] + shrunk[2] <= 460.0 - MARGIN + 0.5, "clamped right: {shrunk:?}");
        assert!(shrunk[1] >= MARGIN - 0.5, "clamped top: {shrunk:?}");
        assert!(shrunk[1] + shrunk[3] <= 340.0 - MARGIN + 0.5, "clamped bottom: {shrunk:?}");

        // Dragging right by 40 pt from the clamped left edge moves right immediately (zero dead-zone).
        let (sgx, sgy) = head_grab_point(&rt);
        rt.pointer_down(sgx, sgy);
        rt.pointer_move(sgx + 40.0, sgy);
        rt.pointer_up(sgx + 40.0, sgy);
        settle(&mut rt);
        let nudged = key_rect(&rt, "knobs-panel");
        assert!((nudged[0] - (shrunk[0] + 40.0)).abs() < 0.5, "{nudged:?} vs {shrunk:?}");

        // Ultra-narrow window pins left edge to 0 so header stays reachable.
        rt.set_viewport((220.0, 340.0), 1.0);
        settle(&mut rt);
        let tiny = key_rect(&rt, "knobs-panel");
        assert!(tiny[0].abs() < 0.5, "header left stays at 0 in tiny window: {tiny:?}");
    }

    #[test]
    fn double_click_header_resets_to_top_right_respecting_reduce_motion() {
        for reduced_motion in [false, true] {
            let mut s = T { knobs: Knobs::default() };
            s.knobs.show();
            let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
            rt.set_system_reduced_motion(reduced_motion);
            settle(&mut rt);
            let home = key_rect(&rt, "knobs-panel");

            let (gx, gy) = head_grab_point(&rt);
            rt.pointer_down(gx, gy);
            rt.pointer_move(gx - 260.0, gy + 180.0);
            rt.pointer_up(gx - 260.0, gy + 180.0);
            settle(&mut rt);
            assert_eq!(rt.state.knobs.panel_offset(), [-260.0, 180.0]);

            // Double-click inside the header grab area.
            let (hx, hy) = head_grab_point(&rt);
            rt.pointer_down(hx, hy);
            rt.pointer_up(hx, hy);
            rt.frame(0.05);
            rt.pointer_down(hx, hy);
            rt.pointer_up(hx, hy);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.knobs.panel_offset(), [0.0, 0.0], "reduced={reduced_motion}");

            if reduced_motion {
                let snapped = key_rect(&rt, "knobs-panel");
                assert!((snapped[0] - home[0]).abs() < 0.5, "instant snap x: {snapped:?} vs {home:?}");
                assert!((snapped[1] - home[1]).abs() < 0.5, "instant snap y: {snapped:?} vs {home:?}");
            } else {
                rt.settle_all();
                rt.frame(1.0 / 60.0);
                let landed = key_rect(&rt, "knobs-panel");
                assert!((landed[0] - home[0]).abs() < 0.5, "settled x: {landed:?} vs {home:?}");
                assert!((landed[1] - home[1]).abs() < 0.5, "settled y: {landed:?} vs {home:?}");
            }
        }
    }

    #[test]
    fn inline_panel_has_no_drag_handle_or_floating_steppers() {
        fn inline_only(s: &T, _: &mut Cx<T>) -> El {
            col().w(300.0).child(inline(&s.knobs, DRAG_GROUPS, Style::dark(), |s: &mut T| &mut s.knobs, false))
        }
        let mut rt = Runtime::new(T { knobs: Knobs::default() }, inline_only, (400.0, 500.0), Env::new(true, 1.0));
        settle(&mut rt);
        assert!(rt.find("knobs-head-drag").is_none());
        assert!(rt.find("knobs-group-prev").is_none());
        assert!(rt.find("knobs-group-next").is_none());
    }

    #[test]
    fn group_steppers_and_key_groups_shortcut_cycle_and_wrap_without_stealing_typing() {
        let mut s = T { knobs: Knobs::default() };
        s.knobs.show();
        let mut rt = Runtime::new(s, drag_view, (1000.0, 700.0), Env::new(true, 1.0));
        settle(&mut rt);

        let panel = key_rect(&rt, "knobs-panel");
        let next_r = key_rect(&rt, "knobs-group-next");
        assert!(next_r[0] + next_r[2] <= panel[0] + panel[2] + 0.01, "{next_r:?} vs {panel:?}");

        // Next stepper cycles forward and wraps around.
        click(&mut rt, "knobs-group-next");
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Inner"));
        click(&mut rt, "knobs-group-next");
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Right"));
        click(&mut rt, "knobs-group-next");
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Left"));

        // Prev stepper wraps backwards from first to last.
        click(&mut rt, "knobs-group-prev");
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Right"));

        // Focused panel also accepts `⌃⌥[` / `⌃⌥]` (`Ctrl+Alt+[` / `Ctrl+Alt+]`).
        click(&mut rt, "knobs-head");
        rt.key(group_chord(']'));
        settle(&mut rt);
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Left"));
        rt.key(group_chord('['));
        settle(&mut rt);
        assert_eq!(rt.state.knobs.group.as_deref(), Some("Right"));

        // `key_groups` works globally while open, and ignores plain typing and Cmd+Shift+[/].
        let mut k = Knobs::default();
        assert!(!crate::key_groups(&mut k, DRAG_GROUPS, &group_chord(']')), "ignored while closed");
        k.show();
        assert!(crate::key_groups(&mut k, DRAG_GROUPS, &group_chord(']')));
        assert_eq!(k.group.as_deref(), Some("Inner"));
        assert!(crate::key_groups(&mut k, DRAG_GROUPS, &group_chord('[')));
        assert_eq!(k.group.as_deref(), Some("Left"));
        let plain_bracket = KeyEvent { key: Key::Text("]".into()), mods: Mods::default() };
        assert!(!crate::key_groups(&mut k, DRAG_GROUPS, &plain_bracket), "never steals plain typing");
        let cmd_shift = Mods { cmd: true, shift: true, ..Default::default() };
        assert!(
            !crate::key_groups(&mut k, DRAG_GROUPS, &KeyEvent { key: Key::Text("]".into()), mods: cmd_shift }),
            "never steals tab switching"
        );
    }
}