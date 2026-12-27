use rune::col;

use super::*;

#[derive(Default)]
struct App {
    tabs: usize,
    lone: bool,
    drag: TabDragState,
    /// Each tear move's `torn`.
    torn: Vec<bool>,
}

fn view(s: &App, _: &mut rune::Cx<App>) -> El {
    let k = Kit::neutral(true);
    let tabs = (0..s.tabs).map(|i| TabItem::new(format!("tab{i}"), format!("Tab {i}")));
    let strip = TabStrip::new("strip", TabOrientation::Horizontal)
        .tabs(tabs)
        .viewport_width(Some(600.0))
        .drag_state(&s.drag, |s: &mut App| &mut s.drag)
        .tear_out(Some(TearOutSpec { lone: s.lone, ..TearOutSpec::default() }))
        .on_tear_move(|s: &mut App, m, _| s.torn.push(m.torn))
        .build(&k);
    col().size(600.0, 300.0).child(strip)
}

/// Drags the first tab 80 points down, off the strip, and back.
fn drag_off(tabs: usize, lone: bool) -> rune::Runtime<App> {
    let mut rt = rune::Runtime::new(App { tabs, lone, ..App::default() }, view, (600.0, 300.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t-tab0")).expect("the first tab").rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    for dy in [10.0, 40.0, 80.0] {
        rt.pointer_move(x, y + dy);
        rt.frame(1.0 / 60.0);
    }
    rt
}

#[test]
fn a_lone_tab_tears_out_only_when_the_spec_lets_it() {
    let rt = drag_off(1, false);
    assert!(!rt.state.drag.torn_out() && rt.state.torn.is_empty(), "the only tab stays by default");
    let rt = drag_off(1, true);
    assert!(rt.state.drag.torn_out(), "TearOutSpec::lone tears it out");
    assert_eq!(rt.state.torn.last(), Some(&true));
}

#[test]
fn a_tab_among_others_tears_out_either_way() {
    for lone in [false, true] {
        assert!(drag_off(2, lone).state.drag.torn_out(), "lone: {lone}");
    }
}

#[test]
fn a_drag_released_over_its_tab_does_not_swallow_the_next_keyboard_press() {
    #[derive(Default)]
    struct S { drag: TabDragState, selected: Vec<String> }
    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..2).map(|i| TabItem::new(format!("tab{i}"), format!("Tab {i}")));
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(tabs)
            .viewport_width(Some(600.0))
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_select(|s: &mut S, id, _| s.selected.push(id.to_owned()))
            .build(&k);
        col().size(600.0, 300.0).child(strip)
    }
    let mut rt = rune::Runtime::new(S::default(), view, (600.0, 300.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t-tab0")).expect("tab0").rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 20.0, y);
    rt.pointer_move(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["tab0"], "select_early ran on down, drag did not fire a second select");
    rt.state.selected.clear();
    // Focusing tab0 and pressing Space must select it, not be swallowed by a stale drag flag.
    rt.key(rune::KeyEvent { key: rune::Key::Text(" ".into()), mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["tab0"]);
}

#[test]
fn web_a11y_mirror_exposes_tablist_closable_tabs_and_close_buttons() {
    struct State {
        active: String,
        closable: bool,
        hover_none: bool,
        closed: usize,
    }
    fn strip_view(s: &State, _: &mut rune::Cx<State>) -> El {
        TabStrip::new("tabs", TabOrientation::Horizontal)
            .tabs([
                TabItem::new("a", "Alpha").closable(s.closable),
                TabItem::new("b", "Beta").closable(s.closable),
            ])
            .active(Some(&s.active))
            .close_tab_stop(true)
            .hover_none(s.hover_none)
            .on_select(|s: &mut State, id, _| s.active = id.into())
            .on_close(|s: &mut State, _, _| s.closed += 1)
            .build(&Kit::neutral(false))
    }

    for (closable, hover_none, want_closes) in [(true, true, 2usize), (true, false, 2usize), (false, true, 0usize)] {
        let mut rt = rune::Runtime::new(
            State { active: "a".into(), closable, hover_none, closed: 0 },
            strip_view,
            (800.0, 120.0),
            rune::Env::new(false, 1.0),
        );
        rt.frame(0.0);
        for _ in 0..30 { rt.frame(1.0 / 60.0); }

        let items = rune::rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
        let tablist_idx = items.iter().position(|e| e["k"] == "group" && e["o"] == "tablist")
            .unwrap_or_else(|| panic!("missing tablist (closable={closable}, hover_none={hover_none}): {items:?}"));
        assert_eq!(items[tablist_idx]["g"], "div");
        assert_eq!(items[tablist_idx]["t"], "Tabs");

        let tabs: Vec<_> = items.iter().filter(|e| e["k"] == "button" && e["o"] == "tab").collect();
        assert_eq!(tabs.len(), 2, "closable={closable}, hover_none={hover_none}: {items:?}");
        assert_eq!(tabs[0]["t"], "Alpha");
        assert_eq!(tabs[0]["se"], true);
        assert_eq!(tabs[0]["a"], tablist_idx);
        assert_eq!(tabs[1]["t"], "Beta");
        assert_eq!(tabs[1]["se"], false);
        assert_eq!(tabs[1]["a"], tablist_idx);

        let closes: Vec<_> = items.iter().filter(|e| e["k"] == "button" && e.get("o").is_none()).collect();
        assert_eq!(closes.len(), want_closes, "closable={closable}, hover_none={hover_none}: {items:?}");
        for close in closes {
            assert_eq!(close["t"], "Close tab");
            assert_eq!(close.get("a"), items[tablist_idx].get("a"), "close button attaches to the tablist's parent");
        }
    }
}

#[test]
fn tab_width_handles_inverted_and_nan_bounds_without_panicking() {
    let normal = TabOverflow::HORIZONTAL_DEFAULT;
    assert_eq!(normal.tab_width(1000.0, 2, 0, 6.0), 224.0);
    assert_eq!(normal.tab_width(206.0, 2, 0, 6.0), 100.0);
    assert_eq!(normal.tab_width(20.0, 2, 0, 6.0), 28.0);
    assert_eq!(normal.tab_width(400.0, 0, 1, 6.0), 224.0);

    // min_width above max_width: minimum wins (CSS min-width beats max-width).
    let inverted = TabOverflow::ShrinkThenScroll { min_width: 200.0, max_width: 100.0, pinned_width: 36.0, fade_width: 24.0 };
    assert_eq!(inverted.tab_width(500.0, 2, 0, 6.0), 200.0);
    assert_eq!(inverted.tab_width(100.0, 2, 0, 6.0), 200.0);
    assert_eq!(inverted.tab_width(500.0, 0, 0, 6.0), 200.0);

    // NaN in either or both bounds never panics.
    let nan_min = TabOverflow::ShrinkThenScroll { min_width: f32::NAN, max_width: 224.0, pinned_width: 36.0, fade_width: 24.0 };
    assert_eq!(nan_min.tab_width(206.0, 2, 0, 6.0), 100.0);
    assert_eq!(nan_min.tab_width(1000.0, 2, 0, 6.0), 224.0);
    assert_eq!(nan_min.tab_width(400.0, 0, 0, 6.0), 224.0);

    let nan_max = TabOverflow::ShrinkThenScroll { min_width: 28.0, max_width: f32::NAN, pinned_width: 36.0, fade_width: 24.0 };
    assert_eq!(nan_max.tab_width(500.0, 2, 0, 6.0), 28.0);
    assert_eq!(nan_max.tab_width(400.0, 0, 0, 6.0), 28.0);

    let both_nan = TabOverflow::ShrinkThenScroll { min_width: f32::NAN, max_width: f32::NAN, pinned_width: 36.0, fade_width: 24.0 };
    assert_eq!(both_nan.tab_width(206.0, 2, 0, 6.0), 100.0);
    assert_eq!(normal.tab_width(f32::NAN, 2, 0, 6.0), 28.0);

    // Building and laying out a strip with degenerate overflow bounds does not panic.
    for policy in [inverted, nan_min, nan_max] {
        for viewport in [Some(400.0), None] {
            let mut rt = rune::Runtime::new(
                (policy, viewport),
                |&(policy, viewport), _: &mut rune::Cx<_>| {
                    let k = Kit::neutral(true);
                    let strip = TabStrip::<(TabOverflow, Option<f32>)>::new("strip", TabOrientation::Horizontal)
                        .tabs([TabItem::new("a", "Alpha"), TabItem::new("b", "Beta")])
                        .overflow(policy)
                        .viewport_width(viewport)
                        .build(&k);
                    col().size(400.0, 80.0).child(strip)
                },
                (400.0, 80.0),
                rune::Env::new(true, 1.0),
            );
            rt.frame(0.0);
        }
    }
}

#[test]
fn closing_tab_collapses_its_slot_without_overlapping_neighbours() {
    struct S {
        tabs: Vec<&'static str>,
        orientation: TabOrientation,
    }
    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let items = s.tabs.iter().map(|id| TabItem::new(*id, format!("Tab {id}")));
        let strip = TabStrip::<S>::new("strip", s.orientation)
            .tabs(items)
            .viewport_width(Some(600.0))
            .build(&k);
        col().size(600.0, 300.0).child(strip)
    }

    for orientation in [TabOrientation::Horizontal, TabOrientation::Vertical] {
        let mut rt = rune::Runtime::new(
            S { tabs: vec!["a", "b", "c"], orientation },
            view,
            (600.0, 300.0),
            rune::Env::new(true, 1.0),
        );
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        let axis = usize::from(orientation == TabOrientation::Vertical);
        let init_len = rt.presented("t-b").expect("tab b present").0[2 + axis];
        assert!(init_len > 20.0);

        rt.update(|s, _| s.tabs.retain(|id| *id != "b"));
        let mut saw_shrunk = false;
        for f in 0..30 {
            rt.frame(1.0 / 60.0);
            let Some((b, _)) = rt.presented("t-b") else { break };
            let (a, _) = rt.presented("t-a").expect("tab a present");
            let (c, _) = rt.presented("t-c").expect("tab c present");
            assert!(a[axis] + a[2 + axis] <= b[axis] + 0.5, "{orientation:?} f={f}: tab a {:?} overlapped closing tab b {:?}", a, b);
            assert!(b[axis] + b[2 + axis] <= c[axis] + 0.5, "{orientation:?} f={f}: closing tab b {:?} overlapped tab c {:?}", b, c);
            if b[2 + axis] < init_len * 0.7 {
                saw_shrunk = true;
            }
        }
        assert!(saw_shrunk, "{orientation:?}: closing tab should collapse along strip main axis");
        for _ in 0..90 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
        assert!(rt.presented("t-b").is_none(), "{orientation:?}: closed tab unmounts");
        assert!(!rt.frame(1.0 / 60.0), "{orientation:?}: idle after tab close");
    }

    // Verify closing a tab in TabStrip passes rune::motion_gate with zero findings.
    let rt = rune::Runtime::new(
        S { tabs: vec!["a", "b", "c"], orientation: TabOrientation::Horizontal },
        view,
        (600.0, 120.0),
        rune::Env::new(true, 1.0),
    );
    let mut run = rune::motion_gate::Run::new(rt, 120.0);
    run.idle(0.6);
    run.step_n(4);
    run.act("close tab b", |rt| rt.update(|s, _| s.tabs.retain(|id| *id != "b")));
    run.play(1.2);
    run.quiet();
    run.step_n(4);
    rune::motion_gate::gate_rows(vec![("tab-strip/close".to_owned(), Box::new(move || run.rec) as rune::motion_gate::Job)], &[]);
}

/// Four tabs with a break before the first and one before the third.
#[derive(Default)]
struct Broken {
    orientation: TabOrientation,
    drag: TabDragState,
    moves: Vec<(usize, usize)>,
}

/// A vertical break is 20 points high, a horizontal one a point wide.
fn broken_view(s: &Broken, _: &mut rune::Cx<Broken>) -> El {
    let k = Kit::neutral(true);
    let vertical = s.orientation == TabOrientation::Vertical;
    let mark = |key: &'static str| if vertical { rune::el().key(key).w_full().h(20.0) } else { rune::el().key(key).size(1.0, 16.0) };
    let length = if vertical { 20.0 } else { 1.0 };
    let tabs = (0..4).map(|i| TabItem::new(format!("tab{i}"), format!("Tab {i}")));
    let strip = TabStrip::new("strip", s.orientation)
        .tabs(tabs)
        .viewport_width(Some(600.0))
        .breaks([TabBreak::new("head", 0, mark("head"), length), TabBreak::new("mid", 2, mark("mid"), length)])
        .drag_state(&s.drag, |s: &mut Broken| &mut s.drag)
        .on_reorder(|s: &mut Broken, r, _| s.moves.push((r.from, r.to)))
        .build(&k);
    col().size(600.0, 400.0).child(strip)
}

fn broken(orientation: TabOrientation) -> rune::Runtime<Broken> {
    let mut rt = rune::Runtime::new(Broken { orientation, ..Broken::default() }, broken_view, (600.0, 400.0), rune::Env::new(true, 1.0));
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

/// Where the element keyed `key` is laid out.
fn rect_of(rt: &rune::Runtime<Broken>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} is in the strip")).rect
}

#[test]
fn a_break_stands_before_its_tab_with_the_strips_gap_on_each_side() {
    // Across a titlebar: the gap, the break, the gap.
    let rt = broken(TabOrientation::Horizontal);
    let at = |key: &str| rect_of(&rt, key);
    let (head, mid) = (at("head"), at("mid"));
    let tabs: Vec<[f32; 4]> = (0..4).map(|i| at(&format!("t-tab{i}"))).collect();
    let near = |a: f32, b: f32, what: &str| assert!((a - b).abs() < 0.5, "{what}: {a} against {b}");
    near(tabs[0][0], head[0] + 1.0 + 6.0, "the first tab stands a gap after the leading break");
    near(tabs[1][0], tabs[0][0] + tabs[0][2] + 6.0, "tabs with no break between them keep the gap");
    near(mid[0], tabs[1][0] + tabs[1][2] + 6.0, "the break stands a gap after the tab before it");
    near(tabs[2][0], mid[0] + 1.0 + 6.0, "and a gap before the tab after it");
    near(tabs[3][0] + tabs[3][2], 600.0, "the tabs share what the breaks leave of the strip");

    // Down a sidebar a row reaches half the gap toward whatever stands beside it, and the break
    // pads the other half: a 28 point row a gap from the break on either side.
    let rt = broken(TabOrientation::Vertical);
    let at = |key: &str| rect_of(&rt, key);
    let (head, mid) = (at("head"), at("mid"));
    let rows: Vec<[f32; 4]> = (0..4).map(|i| at(&format!("t-tab{i}"))).collect();
    near(rows[0][1], head[1] + 20.0 + 1.5, "the first row reaches up to half a gap under the leading break");
    near(rows[0][3], 1.5 + 28.0 + 1.5, "and is a row with half a gap either side");
    near(rows[1][1], rows[0][1] + rows[0][3], "rows with no break between them touch, as before");
    near(mid[1], rows[1][1] + rows[1][3] + 1.5, "the break stands half a gap under the reach of the row above it");
    near(rows[2][1], mid[1] + 20.0 + 1.5, "and half a gap over the reach of the row under it");
    near(rows[3][3], 1.5 + 28.0, "the last row reaches no further down, as before");
}

#[test]
fn a_drag_stops_at_a_break() {
    for orientation in [TabOrientation::Horizontal, TabOrientation::Vertical] {
        let mut rt = broken(orientation);
        let axis = usize::from(orientation == TabOrientation::Vertical);
        // Drags tab `index` 300 points along the strip, either way, and lets go.
        let drag = |rt: &mut rune::Runtime<Broken>, index: usize, way: f32| {
            let r = rect_of(rt, &format!("t-tab{index}"));
            let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            let mut to = (x, y);
            for step in [10.0, 100.0, 300.0] {
                to = if axis == 0 { (x + way * step, y) } else { (x, y + way * step) };
                rt.pointer_move(to.0, to.1);
                rt.frame(1.0 / 60.0);
            }
            rt.pointer_up(to.0, to.1);
            for _ in 0..40 {
                rt.frame(1.0 / 60.0);
            }
        };
        drag(&mut rt, 0, 1.0);
        assert_eq!(rt.state.moves, [(0, 1)], "{orientation:?}: the first tab goes no further than the break before the third");
        drag(&mut rt, 2, -1.0);
        assert_eq!(rt.state.moves, [(0, 1)], "{orientation:?}: the third tab stays behind the break before it");
        drag(&mut rt, 3, -1.0);
        assert_eq!(rt.state.moves, [(0, 1), (3, 2)], "{orientation:?}: the last tab goes as far as the break before the third");
    }
}

#[test]
fn arrow_keys_cross_a_break() {
    #[derive(Default)]
    struct S {
        vertical: bool,
        drag: TabDragState,
        selected: Vec<String>,
    }
    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..4).map(|i| TabItem::new(format!("tab{i}"), format!("Tab {i}")));
        let (orientation, mark, length) = match s.vertical {
            true => (TabOrientation::Vertical, rune::el().key("mid").w_full().h(20.0), 20.0),
            false => (TabOrientation::Horizontal, rune::el().key("mid").size(1.0, 16.0), 1.0),
        };
        let strip = TabStrip::new("strip", orientation)
            .tabs(tabs)
            .viewport_width(Some(600.0))
            .breaks([TabBreak::new("mid", 2, mark, length)])
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_select(|s: &mut S, id, _| s.selected.push(id.to_owned()))
            .build(&k);
        col().size(600.0, 400.0).child(strip)
    }
    for vertical in [false, true] {
        let mut rt = rune::Runtime::new(S { vertical, ..S::default() }, view, (600.0, 400.0), rune::Env::new(true, 1.0));
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        // A press on the second tab, the last before the break, selects and focuses it.
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t-tab1")).expect("tab1").rect;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected, ["tab1"], "vertical: {vertical}");
        rt.state.selected.clear();
        // The arrow takes the focus, and with it the selection, to the third tab, past the break.
        rt.key(rune::KeyEvent { key: if vertical { rune::Key::Down } else { rune::Key::Right }, mods: rune::Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected, ["tab2"], "vertical: {vertical}: the arrow crosses the break");
        // And back again.
        rt.key(rune::KeyEvent { key: if vertical { rune::Key::Up } else { rune::Key::Left }, mods: rune::Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected, ["tab2", "tab1"], "vertical: {vertical}: and crosses it back");
    }
}

#[test]
fn tab_item_window_drag_moves_and_zooms_window_while_keeping_close_middle_hover_menu_and_focus() {
    use rune::runtime::TitlebarAction;
    use rune::{PointerButton, TextEdit, text_input};

    const DEFER_MOUSE_DRAG: bool =
        cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")));

    struct S {
        drag_only: bool,
        editing: bool,
        edit: TextEdit,
        drag: TabDragState,
        selected: Vec<String>,
        closed: Vec<String>,
        doubled: Vec<String>,
        hovered: Vec<(String, bool)>,
        menus: Vec<String>,
    }

    impl Default for S {
        fn default() -> Self {
            Self {
                drag_only: true,
                editing: false,
                edit: TextEdit::new("Tab 0"),
                drag: TabDragState::default(),
                selected: Vec::new(),
                closed: Vec::new(),
                doubled: Vec::new(),
                hovered: Vec::new(),
                menus: Vec::new(),
            }
        }
    }

    fn view(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut t0 = TabItem::new("tab0", "Tab 0")
            .window_drag(true)
            .decorate(|tab, _| tab.on_secondary_press(|s: &mut S, _, _| s.menus.push("tab0".into())));
        if s.editing {
            t0 = t0.editor(text_input(&s.edit, k.ty.ui_compact).on_edit(|s: &mut S| &mut s.edit).key("tab0-edit"));
        }
        let mut items = vec![t0];
        if !s.drag_only {
            items.push(
                TabItem::new("tab1", "Tab 1")
                    .decorate(|tab, _| tab.on_secondary_press(|s: &mut S, _, _| s.menus.push("tab1".into()))),
            );
        }
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(items)
            .active(Some("tab0"))
            .viewport_width(Some(600.0))
            .drag_state(&s.drag, |s: &mut S| &mut s.drag)
            .on_select(|s: &mut S, id, _| s.selected.push(id.to_owned()))
            .on_close(|s: &mut S, id, _| s.closed.push(id.to_owned()))
            .on_double_click(|s: &mut S, id, _| s.doubled.push(id.to_owned()))
            .on_hover(|s: &mut S, id, inside, _| s.hovered.push((id.to_owned(), inside)))
            .build(&k);
        col().size(600.0, 200.0).child(strip)
    }

    let rect = |rt: &rune::Runtime<S>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect(key).rect
    };

    let mut rt = rune::Runtime::new(S::default(), view, (600.0, 200.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let r = rect(&rt, "t-tab0");
    // Left half of the tab (clear of the 20pt close button at its trailing edge).
    let (tx, ty) = (r[0] + 24.0, r[1] + r[3] / 2.0);

    // 1. Hover fires enter and leave cleanly on a window_drag tab.
    rt.pointer_move(tx, ty);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovered, [("tab0".to_owned(), true)]);

    // 2. Primary press + drag moves the window without selecting or starting a tab drag.
    rt.pointer_down(tx, ty);
    if DEFER_MOUSE_DRAG {
        assert_eq!(rt.take_titlebar_action(), None);
        rt.pointer_move(tx + 12.0, ty);
    }
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag), "window_drag tab emits TitlebarAction::Drag");
    assert_eq!(rt.take_titlebar_action(), None);
    rt.pointer_up(tx + 12.0, ty);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.selected.is_empty(), "window_drag tab omits on_select");
    assert!(rt.state.drag.dragging().is_none(), "window_drag tab omits tab drag");

    // 3. Double-click triggers titlebar double-click (zoom/maximize), not TabStrip::on_double_click.
    rt.frame(1.0);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    let _ = rt.take_titlebar_action();
    rt.pointer_up(tx, ty);
    rt.pointer_down(tx, ty);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick), "window_drag tab emits TitlebarAction::DoubleClick");
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.doubled.is_empty(), "window_drag tab omits on_double_click");

    // 4. Context menu attached via decorate still fires on secondary click.
    rt.secondary_down(tx, ty);
    rt.secondary_up(tx, ty);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.menus, ["tab0"]);

    // 5. Middle-click still closes the tab.
    rt.button_down(tx, ty, PointerButton::Middle);
    rt.button_up(tx, ty, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.closed, ["tab0"]);
    rt.state.closed.clear();

    // 6. Close button inside the tab still closes it and never triggers a window drag.
    let close_r = rect(&rt, "close");
    let (cx, cy) = (close_r[0] + close_r[2] / 2.0, close_r[1] + close_r[3] / 2.0);
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(cx, cy);
    if DEFER_MOUSE_DRAG {
        rt.pointer_move(cx + 12.0, cy);
    }
    assert_eq!(rt.take_titlebar_action(), None, "close button must not drag window");
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.closed, ["tab0"]);

    // 7. Leaving the tab fires hover(false).
    rt.pointer_move(590.0, 190.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovered.last(), Some(&("tab0".to_owned(), false)));

    // 8. Keyboard focus still reaches the tab with role "tab".
    rt.key(rune::KeyEvent { key: rune::Key::Tab, mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    let focused = rt.elements().into_iter().find(|e| e.focused).expect("focused tab");
    assert!(focused.path.ends_with("/t-tab0/pill"), "expected /t-tab0/pill, got {}", focused.path);
    assert_eq!(focused.role, "tab");

    // 9. While inline-editing via editor(...), window_drag is suppressed so clicking focuses the field.
    rt.update(|s, _| s.editing = true);
    rt.frame(1.0 / 60.0);
    let edit_r = rect(&rt, "tab0-edit");
    let (ex, ey) = (edit_r[0] + edit_r[2] / 2.0, edit_r[1] + edit_r[3] / 2.0);
    rt.pointer_move(ex, ey);
    rt.pointer_down(ex, ey);
    if DEFER_MOUSE_DRAG {
        rt.pointer_move(ex + 12.0, ey);
    }
    assert_eq!(rt.take_titlebar_action(), None, "inline editor suppresses window_drag");
    rt.pointer_up(ex, ey);
    rt.frame(1.0 / 60.0);

    // 10. A sibling tab with default window_drag(false) keeps normal select/double-click/drag behaviour.
    rt.update(|s, _| {
        s.editing = false;
        s.drag_only = false;
    });
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let r1 = rect(&rt, "t-tab1");
    let (x1, y1) = (r1[0] + 24.0, r1[1] + r1[3] / 2.0);
    rt.pointer_move(x1, y1);
    rt.pointer_down(x1, y1);
    if DEFER_MOUSE_DRAG {
        rt.pointer_move(x1 + 12.0, y1);
    }
    assert_eq!(rt.take_titlebar_action(), None, "normal tab never emits TitlebarAction::Drag");
    rt.pointer_up(x1, y1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, ["tab1"], "normal tab still selects");

    // Stationary double-click on normal tab triggers on_double_click, not TitlebarAction::DoubleClick.
    // On Linux (`DEFER_MOUSE_DRAG`), the drag move above latches `Held::moved` so that press is a
    // drag rather than click 1; advance past `double_click_interval` and perform a clean pair.
    rt.frame(1.0);
    rt.pointer_down(x1, y1);
    assert_eq!(rt.take_titlebar_action(), None);
    rt.pointer_up(x1, y1);
    rt.pointer_down(x1, y1);
    assert_eq!(rt.take_titlebar_action(), None);
    rt.pointer_up(x1, y1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.doubled, ["tab1"], "normal tab still fires on_double_click");
}

#[test]
fn horizontal_tab_strip_scroll_x_wheel_defaults_on_and_allows_opt_out() {
    use rune::{ScrollSpec, WheelEvent, el};

    struct S {
        scroll_x_wheel: Option<bool>,
    }
    fn strip_in_page(s: &S, _: &mut rune::Cx<S>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..12).map(|i| TabItem::new(format!("t{i}"), format!("Document Tab {i}")));
        let mut strip = TabStrip::<S>::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::Scroll { fade_width: 12.0 })
            .tab_min_width(80.0)
            .viewport_width(Some(240.0))
            .tabs(tabs);
        if let Some(enabled) = s.scroll_x_wheel {
            strip = strip.scroll_x_wheel(enabled);
        }
        col()
            .key("page")
            .size(240.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(col().w_full().h(500.0).child(strip.build(&k)).child(el().w_full().h(400.0)))
    }
    let tab0_rect = |rt: &rune::Runtime<S>| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t-t0")).expect("t-t0").rect
    };

    // Default (true): plain vertical wheel scrolls the overflowing horizontal strip sideways.
    let mut rt = rune::Runtime::new(S { scroll_x_wheel: None }, strip_in_page, (240.0, 120.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let before = tab0_rect(&rt);
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(before[0] + 10.0, before[1] + before[3] * 0.5).notch(true));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let after = tab0_rect(&rt);
    assert!(after[0] < before[0] - 50.0, "default horizontal TabStrip should scroll sideways: before={before:?} after={after:?}");
    assert!((after[1] - before[1]).abs() < 0.5, "enclosing page should stay vertically unmoved: before={before:?} after={after:?}");

    // Opt-out (false): plain vertical wheel leaves the strip unmoved and scrolls the enclosing page.
    let mut rt = rune::Runtime::new(S { scroll_x_wheel: Some(false) }, strip_in_page, (240.0, 120.0), rune::Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let before = tab0_rect(&rt);
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(before[0] + 10.0, before[1] + before[3] * 0.5).notch(true));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let after = tab0_rect(&rt);
    assert!((after[0] - before[0]).abs() < 0.5, "opted-out TabStrip should not scroll sideways: before={before:?} after={after:?}");
    assert!(after[1] < before[1] - 50.0, "enclosing page should scroll vertically on opt-out: before={before:?} after={after:?}");
}

#[test]
fn horizontal_tab_strip_reveal_clears_edge_fade_and_clamps_ends() {
    #[derive(Clone, Copy)]
    struct Cfg {
        dir: rune::Direction,
        viewport: f32,
        tabs: usize,
        overflow: Option<TabOverflow>,
    }
    fn strip_view(cfg: &Cfg, _: &mut rune::Cx<Cfg>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..cfg.tabs).map(|i| TabItem::new(format!("tab{i}"), format!("Tab {i}")));
        let mut strip = TabStrip::<Cfg>::new("strip", TabOrientation::Horizontal)
            .tabs(tabs)
            .viewport_width(Some(cfg.viewport));
        if let Some(policy) = cfg.overflow {
            strip = strip.overflow(policy);
        }
        col().size(cfg.viewport, 80.0).dir(cfg.dir).child(strip.build(&k))
    }
    fn rect(rt: &rune::Runtime<Cfg>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
            .rect
    }
    fn reveal(rt: &mut rune::Runtime<Cfg>, tab_key: &'static str) {
        rt.update(move |_, tx| tx.scroll_into_view_in("strip", tab_key));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    }
    fn setup(cfg: Cfg) -> rune::Runtime<Cfg> {
        let mut rt = rune::Runtime::new(cfg, strip_view, (cfg.viewport, 80.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        rt
    }

    // 1. Default horizontal overflow (24 pt fade) in both LTR and RTL.
    let default_fade = TabOverflow::HORIZONTAL_DEFAULT.fade();
    assert_eq!(default_fade, 24.0);
    for rtl in [false, true] {
        let dir = if rtl { rune::Direction::Rtl } else { rune::Direction::Ltr };
        let mut rt = setup(Cfg { dir, viewport: 300.0, tabs: 16, overflow: None });
        let vp = rect(&rt, "strip-scroll");
        let (vp_l, vp_r) = (vp[0], vp[0] + vp[2]);

        // Reveal an off-screen middle tab toward the trailing edge.
        reveal(&mut rt, "t-tab11");
        let mid_end = rect(&rt, "t-tab11");
        let trailing_gap = if rtl { mid_end[0] - vp_l } else { vp_r - (mid_end[0] + mid_end[2]) };
        assert!(
            trailing_gap >= default_fade - 0.5 && trailing_gap <= default_fade + 0.5,
            "{dir:?}: middle tab trailing gap should match fade ({default_fade}), got {trailing_gap} (vp={vp:?}, tab={mid_end:?})"
        );

        // Reveal the very last tab: clamps flush to max (no overshoot past trailing edge).
        reveal(&mut rt, "t-tab15");
        let last = rect(&rt, "t-tab15");
        let last_gap = if rtl { last[0] - vp_l } else { vp_r - (last[0] + last[2]) };
        assert!(
            last_gap.abs() <= 0.5,
            "{dir:?}: last tab should clamp flush to trailing edge, got gap {last_gap} (vp={vp:?}, tab={last:?})"
        );

        // Reveal a middle tab back toward the leading edge.
        reveal(&mut rt, "t-tab3");
        let mid_start = rect(&rt, "t-tab3");
        let leading_gap = if rtl { vp_r - (mid_start[0] + mid_start[2]) } else { mid_start[0] - vp_l };
        assert!(
            leading_gap >= default_fade - 0.5 && leading_gap <= default_fade + 0.5,
            "{dir:?}: middle tab leading gap should match fade ({default_fade}), got {leading_gap} (vp={vp:?}, tab={mid_start:?})"
        );

        // Reveal the very first tab: clamps flush to 0 (leading edge).
        reveal(&mut rt, "t-tab0");
        let first = rect(&rt, "t-tab0");
        let first_gap = if rtl { vp_r - (first[0] + first[2]) } else { first[0] - vp_l };
        assert!(
            first_gap.abs() <= 0.5,
            "{dir:?}: first tab should clamp flush to leading edge, got gap {first_gap} (vp={vp:?}, tab={first:?})"
        );
    }

    // 2. Zero fade stops revealed middle tabs flush with the viewport edges.
    let zero_fade = TabOverflow::ShrinkThenScroll { min_width: 60.0, max_width: 60.0, pinned_width: 36.0, fade_width: 0.0 };
    let mut rt = setup(Cfg { dir: rune::Direction::Ltr, viewport: 240.0, tabs: 10, overflow: Some(zero_fade) });
    let vp = rect(&rt, "strip-scroll");
    reveal(&mut rt, "t-tab5");
    let r5 = rect(&rt, "t-tab5");
    assert!(((vp[0] + vp[2]) - (r5[0] + r5[2])).abs() <= 0.5, "fade=0 trailing flush: vp={vp:?} tab={r5:?}");
    reveal(&mut rt, "t-tab9");
    reveal(&mut rt, "t-tab2");
    let r2 = rect(&rt, "t-tab2");
    assert!((r2[0] - vp[0]).abs() <= 0.5, "fade=0 leading flush: vp={vp:?} tab={r2:?}");

    // 3. Tab wider than viewport - 2 * fade splits the remaining space without oscillating.
    let wide_fit = TabOverflow::ShrinkThenScroll { min_width: 180.0, max_width: 180.0, pinned_width: 36.0, fade_width: 24.0 };
    let mut rt = setup(Cfg { dir: rune::Direction::Ltr, viewport: 200.0, tabs: 5, overflow: Some(wide_fit) });
    let vp = rect(&rt, "strip-scroll");
    reveal(&mut rt, "t-tab2");
    let first_r = rect(&rt, "t-tab2");
    assert!((first_r[0] - vp[0] - 10.0).abs() <= 0.5, "splits remaining margin on left: vp={vp:?} tab={first_r:?}");
    assert!(((vp[0] + vp[2]) - (first_r[0] + first_r[2]) - 10.0).abs() <= 0.5, "splits remaining margin on right: vp={vp:?} tab={first_r:?}");
    reveal(&mut rt, "t-tab2");
    let second_r = rect(&rt, "t-tab2");
    assert!((second_r[0] - first_r[0]).abs() <= 0.5, "repeated reveal stays stable: first={first_r:?} second={second_r:?}");

    // 4. Tab wider than viewport clamps margin to 0 and stays put on repeated reveal.
    let oversized = TabOverflow::ShrinkThenScroll { min_width: 240.0, max_width: 240.0, pinned_width: 36.0, fade_width: 24.0 };
    let mut rt = setup(Cfg { dir: rune::Direction::Ltr, viewport: 200.0, tabs: 5, overflow: Some(oversized) });
    let vp = rect(&rt, "strip-scroll");
    reveal(&mut rt, "t-tab2");
    let over_r = rect(&rt, "t-tab2");
    assert!(((vp[0] + vp[2]) - (over_r[0] + over_r[2])).abs() <= 0.5, "oversized trailing align: vp={vp:?} tab={over_r:?}");
    reveal(&mut rt, "t-tab2");
    let over_r2 = rect(&rt, "t-tab2");
    assert!((over_r2[0] - over_r[0]).abs() <= 0.5, "oversized repeated reveal stays stable: first={over_r:?} second={over_r2:?}");
}

#[test]
fn regular_tab_status_dot_scales_with_text_scale() {
    fn view(scale: &f32, _: &mut rune::Cx<f32>) -> El {
        let k = Kit::neutral(true).with_text_scale(*scale);
        let strip = TabStrip::<f32>::new("strip", TabOrientation::Horizontal)
            .viewport_width(Some(600.0))
            .tabs([TabItem::new("attn", "Attention").status(Some(TabItemStatus::Attention))])
            .build(&k);
        col().size(600.0, 120.0).child(strip)
    }

    for (scale, expected_dot) in [(1.0_f32, 7.0_f32), (2.0_f32, 14.0_f32)] {
        let mut rt = rune::Runtime::new(scale, view, (600.0, 120.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        let els = rt.elements();
        let mark = els
            .iter()
            .find(|e| e.key.as_deref() == Some("status-mark") && e.path.contains("/t-attn/"))
            .unwrap_or_else(|| panic!("missing status-mark under t-attn at scale={scale}"));
        let prefix = format!("{}/", mark.path);
        let dot = els
            .iter()
            .find(|e| e.path.starts_with(&prefix))
            .unwrap_or_else(|| panic!("missing status dot under {} at scale={scale}", mark.path));
        assert!(
            (dot.rect[2] - expected_dot).abs() < 0.01 && (dot.rect[3] - expected_dot).abs() < 0.01,
            "scale={scale}: expected {expected_dot}x{expected_dot} status dot, got {:?}",
            dot.rect
        );
        assert!(
            (dot.radius - expected_dot / 2.0).abs() < 0.01,
            "scale={scale}: expected status dot radius {}, got {}",
            expected_dot / 2.0,
            dot.radius
        );
    }
}

#[test]
fn icon_only_tab_badge_and_cutout_scale_with_text_scale() {
    fn view(scale: &f32, _: &mut rune::Cx<f32>) -> El {
        let k = Kit::neutral(true).with_text_scale(*scale);
        let strip = TabStrip::<f32>::new("strip", TabOrientation::Horizontal)
            .viewport_width(Some(600.0))
            .tabs([TabItem::new("pin", "Pinned").pinned(true).status(Some(TabItemStatus::Attention))])
            .build(&k);
        col().size(600.0, 120.0).child(strip)
    }

    for (scale, expected_avatar, expected_badge, expected_inner, expected_outer) in [
        (1.0_f32, 16.0_f32, 6.0_f32, 4.0_f32, 5.0_f32),
        (2.0_f32, 32.0_f32, 12.0_f32, 8.0_f32, 10.0_f32),
    ] {
        let mut rt = rune::Runtime::new(scale, view, (600.0, 120.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        let els = rt.elements();
        let child = |key: &str| {
            els.iter()
                .find(|e| e.key.as_deref() == Some(key) && e.path.contains("/t-pin/"))
                .unwrap_or_else(|| panic!("missing {key:?} under t-pin at scale={scale}"))
        };
        let avatar = child("avatar");
        let mark = child("mark");
        let badge = child("badge");

        assert!(
            (avatar.rect[2] - expected_avatar).abs() < 0.01 && (avatar.rect[3] - expected_avatar).abs() < 0.01,
            "scale={scale}: expected {expected_avatar}x{expected_avatar} avatar, got {:?}",
            avatar.rect
        );
        assert!(
            (badge.rect[2] - expected_badge).abs() < 0.01 && (badge.rect[3] - expected_badge).abs() < 0.01,
            "scale={scale}: expected {expected_badge}x{expected_badge} badge, got {:?}",
            badge.rect
        );
        assert!(
            (badge.radius - expected_badge / 2.0).abs() < 0.01,
            "scale={scale}: expected badge radius {}, got {}",
            expected_badge / 2.0,
            badge.radius
        );
        let cx = badge.rect[0] + badge.rect[2] / 2.0 - avatar.rect[0];
        let cy = badge.rect[1] + badge.rect[3] / 2.0 - avatar.rect[1];
        assert!(
            (cx - expected_avatar).abs() < 0.01 && cy.abs() < 0.01,
            "scale={scale}: expected badge centered at ({expected_avatar}, 0.0) in avatar, got ({cx}, {cy})"
        );

        let cutout = rt
            .instances
            .iter()
            .find(|i| {
                i.params[1] == rune::render::KIND_LAYER
                    && (i.rect[0] - mark.rect[0]).abs() < 0.5
                    && (i.rect[1] - mark.rect[1]).abs() < 0.5
                    && (i.rect[2] - mark.rect[2]).abs() < 0.5
                    && (i.rect[3] - mark.rect[3]).abs() < 0.5
                    && i.radii[2] > 0.0
            })
            .unwrap_or_else(|| panic!("missing cutout layer for icon-only tab mark at scale={scale}"));
        assert!(
            (cutout.radii[0] - (mark.rect[0] + expected_avatar)).abs() < 0.5
                && (cutout.radii[1] - mark.rect[1]).abs() < 0.5,
            "scale={scale}: expected cutout centered at ({}, {}), got ({}, {})",
            mark.rect[0] + expected_avatar,
            mark.rect[1],
            cutout.radii[0],
            cutout.radii[1]
        );
        assert!(
            (cutout.radii[2] - expected_inner).abs() < 0.01
                && (cutout.radii[3] - expected_outer).abs() < 0.01,
            "scale={scale}: expected cutout radii ({expected_inner}, {expected_outer}), got ({}, {})",
            cutout.radii[2],
            cutout.radii[3]
        );
    }
}
