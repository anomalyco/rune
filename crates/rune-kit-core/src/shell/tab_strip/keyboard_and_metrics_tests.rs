//! Tests for [`TabStrip`] keyboard reorder (`Alt+Arrow` / `Alt+Shift+Arrow`, RTL, partitions),
//! [`TabStripMetrics`] / [`TabStrip::tab_radius`], and [`TabStrip::scroll_bar`] /
//! [`TabStrip::scroll_bar_styled`].

use rune::{Direction, El, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, col};

use super::*;
use crate::{Radius, ScrollBarStyle, TabStripMetrics};

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

#[test]
fn tab_strip_keyboard_reorder_alt_and_alt_shift_respects_partitions_and_rtl() {
    struct App {
        tabs: Vec<(&'static str, &'static str, bool)>,
        active: usize,
        dir: Direction,
        enabled: bool,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let items = s.tabs.iter().map(|&(id, title, pinned)| TabItem::new(id, title).pinned(pinned));
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(items)
            .active(s.tabs.get(s.active).map(|t| t.0))
            .viewport_width(Some(400.0))
            .keyboard_reorder(s.enabled)
            .on_reorder(|a: &mut App, r, _| {
                let item = a.tabs.remove(r.from);
                a.tabs.insert(r.to, item);
                a.active = r.to;
            })
            .build(&k);
        col().dir(s.dir).size(400.0, 60.0).child(strip)
    }

    let init = App {
        tabs: vec![("p", "Pinned", true), ("a", "Alpha", false), ("b", "Beta", false), ("c", "Gamma", false)],
        active: 1,
        dir: Direction::Ltr,
        enabled: true,
    };
    let mut rt = Runtime::new(init, view, (400.0, 60.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Focus Alpha (`t-a`) and press Alt+Right -> moves to index 2.
    rt.update(|_, tx| tx.focus("t-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "b", "a", "c"]);

    // Alt+Shift+Right moves to index 3.
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, shift: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "b", "c", "a"]);

    // Alt+Left twice returns to index 1; a third Alt+Left stays blocked by the pinned partition.
    for _ in 0..3 {
        rt.key(KeyEvent { key: Key::Left, mods: Mods { alt: true, ..Mods::default() } });
        settle(&mut rt);
    }
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "a", "b", "c"]);

    // In RTL, Alt+Left moves forward (1 -> 2) and Alt+Right moves backward (2 -> 1).
    rt.update(|s, _| s.dir = Direction::Rtl);
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("t-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Left, mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "b", "a", "c"]);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, shift: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "a", "b", "c"]);

    // Disabling `keyboard_reorder(false)` leaves order untouched.
    rt.update(|s, _| {
        s.dir = Direction::Ltr;
        s.enabled = false;
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("t-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "a", "b", "c"]);
}

#[test]
fn tab_strip_radius_follows_metrics_square_and_override() {
    let k_default = Kit::neutral(true);
    assert_eq!(TabStripMetrics::kit(&k_default).radius, 6.0);

    let mut k_square = Kit::neutral(true);
    k_square.radius = Radius::square();
    assert_eq!(TabStripMetrics::kit(&k_square).radius, 0.0);

    struct App {
        square: bool,
        metrics_override: Option<f32>,
        builder_override: Option<f32>,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        if s.square {
            k.radius = Radius::square();
        }
        if let Some(r) = s.metrics_override {
            k.metrics.tab_strip = Some(TabStripMetrics { radius: r });
        }
        let mut strip = TabStrip::<App>::new("strip", TabOrientation::Horizontal)
            .tabs([TabItem::new("a", "Alpha")])
            .active(Some("a"))
            .viewport_width(Some(240.0));
        if let Some(r) = s.builder_override {
            strip = strip.tab_radius(r);
        }
        col().size(240.0, 48.0).child(strip.build(&k))
    }

    let pill_radius = |app: App| -> f32 {
        let mut rt = Runtime::new(app, view, (240.0, 48.0), Env::new(true, 1.0));
        let snap = rt.frame_snapshot(0.0);
        let idx = rt
            .elements()
            .iter()
            .position(|e| e.path.ends_with("/t-a/pill"))
            .expect("pill element");
        snap.snapshot
            .commands
            .iter()
            .find_map(|cmd| match cmd {
                PaintCommand::Fill { element_index: Some(ei), shape, .. } if *ei == idx => Some(shape.radii[0]),
                _ => None,
            })
            .expect("pill fill rect")
    };

    assert!((pill_radius(App { square: false, metrics_override: None, builder_override: None }) - 6.0).abs() < 1e-3);
    assert!(pill_radius(App { square: true, metrics_override: None, builder_override: None }).abs() < 1e-3);
    assert!((pill_radius(App { square: true, metrics_override: Some(3.0), builder_override: None }) - 3.0).abs() < 1e-3);
    assert!((pill_radius(App { square: false, metrics_override: Some(3.0), builder_override: Some(9.0) }) - 9.0).abs() < 1e-3);
}

#[test]
fn tab_strip_scroll_bar_and_styled_top_edge_attach_cleanly() {
    fn horiz_view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..12).map(|i| TabItem::new(format!("t{i}"), format!("Tab Number {i}")));
        let style = ScrollBarStyle::from_kit(&k).top().always_visible();
        col().size(200.0, 48.0).child(
            TabStrip::<()>::new("hstrip", TabOrientation::Horizontal)
                .tabs(tabs)
                .overflow(TabOverflow::Scroll { fade_width: 0.0 })
                .viewport_width(Some(200.0))
                .scroll_bar_styled(style)
                .build(&k),
        )
    }

    let mut rt = Runtime::new((), horiz_view, (200.0, 48.0), Env::new(true, 1.0));
    settle(&mut rt);
    let track = find_el(&rt, "scroll-bar").expect("horizontal top scroll-bar track");
    assert!(track.rect[2] > 0.0, "overflowing horizontal tab strip should draw top scroll bar: {:?}", track.rect);
    assert!(track.rect[1].abs() < 0.5, "top() scroll bar should sit at y=0: {:?}", track.rect);

    fn vert_view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..20).map(|i| TabItem::new(format!("v{i}"), format!("Vertical {i}")));
        col().size(180.0, 120.0).child(
            TabStrip::<()>::new("vstrip", TabOrientation::Vertical)
                .tabs(tabs)
                .scroll_bar(true)
                .build(&k),
        )
    }

    let mut vrt = Runtime::new((), vert_view, (180.0, 120.0), Env::new(true, 1.0));
    vrt.set_system_scroll_bars(rune::ScrollBars::Always);
    settle(&mut vrt);
    let vtrack = find_el(&vrt, "scroll-bar").expect("vertical tab strip scroll-bar track");
    assert!(vtrack.rect[3] > 0.0, "overflowing vertical tab strip should draw scroll bar: {:?}", vtrack.rect);
}

#[test]
fn tab_item_close_label_overrides_default_and_tab_words_and_ignores_blank() {
    fn view(custom_words: &bool, _: &mut rune::Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let mut strip = TabStrip::<bool>::new("tabs", TabOrientation::Horizontal)
            .tabs(vec![
                TabItem::new("a", "Alpha").close_label("Close Alpha"),
                TabItem::new("b", "Beta"),
                TabItem::new("c", "Gamma").close_label("   "),
            ])
            .on_close(|_: &mut bool, _, _| {});
        if *custom_words {
            strip = strip.words(TabWords { close: "Dismiss tab", ..TabWords::default() });
        }
        col().size(480.0, 48.0).child(strip.build(&k))
    }
    let close_label_of = |rt: &Runtime<bool>, tab_key: &str| {
        let needle = format!("/{tab_key}/");
        rt.elements()
            .into_iter()
            .find(|e| e.path.contains(&needle) && e.role == "button")
            .unwrap_or_else(|| panic!("missing close button for {tab_key}"))
            .label
    };
    let mut rt = Runtime::new(false, view, (480.0, 48.0), Env::new(true, 1.0));
    settle(&mut rt);
    let default_close = rune::labels::label(rune::Label::CloseTab);
    assert_eq!(close_label_of(&rt, "t-a").as_deref(), Some("Close Alpha"));
    assert_eq!(close_label_of(&rt, "t-b").as_deref(), Some(default_close.as_str()));
    assert_eq!(close_label_of(&rt, "t-c").as_deref(), Some(default_close.as_str()));

    rt.update(|s, _| *s = true);
    settle(&mut rt);
    assert_eq!(close_label_of(&rt, "t-a").as_deref(), Some("Close Alpha"));
    assert_eq!(close_label_of(&rt, "t-b").as_deref(), Some("Dismiss tab"));
    assert_eq!(close_label_of(&rt, "t-c").as_deref(), Some("Dismiss tab"));
}

fn find_a11y_by_role<'a>(v: &'a rune::rune_json::Value, role: &str, name: Option<&str>) -> Option<&'a rune::rune_json::Value> {
    if v["role"] == role && name.is_none_or(|n| v["name"] == n) {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y_by_role(c, role, name))
}

fn child_of<S: 'static>(rt: &Runtime<S>, parent: &str, key: &str) -> rune::ElementInfo {
    let needle = format!("/{parent}/");
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && e.path.contains(&needle))
        .unwrap_or_else(|| panic!("missing {key:?} under {parent:?}"))
}

#[test]
fn close_button_is_sibling_of_tab_and_excluded_from_roving_arrows() {
    struct App {
        active: &'static str,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs([
                TabItem::new("a", "Alpha").close_label("Close Alpha"),
                TabItem::new("b", "Beta").close_label("Close Beta"),
            ])
            .active(Some(s.active))
            .close_tab_stop(true)
            .viewport_width(Some(480.0))
            .on_select(|s: &mut App, id, _| s.active = if id == "a" { "a" } else { "b" })
            .on_close(|_: &mut App, _, _| {})
            .build(&k);
        col().size(480.0, 60.0).child(strip)
    }

    let mut rt = Runtime::new(App { active: "a" }, view, (480.0, 60.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Wrapper `t-a` is presentational (`role="none"`) and omitted; close button is a sibling of
    // `role="tab"` under `tablist`, never nested inside `role="tab"`.
    let tree = rt.accessibility_json();
    let tablist = find_a11y_by_role(&tree, "tab-list", None).expect("tab-list");
    let children = tablist["children"].as_array().expect("tablist children");
    let roles_names: Vec<(&str, &str)> = children
        .iter()
        .filter_map(|c| Some((c["role"].as_str()?, c["name"].as_str()?)))
        .collect();
    assert_eq!(roles_names, vec![("tab", "Alpha"), ("button", "Close Alpha"), ("tab", "Beta"), ("button", "Close Beta")]);
    for c in children.iter().filter(|c| c["role"] == "tab") {
        assert!(find_a11y_by_role(c, "button", None).is_none(), "close button must not nest inside tab: {c}");
    }

    // Tab enters Alpha; Right arrow skips Close Alpha and moves straight to Beta; Left returns to Alpha.
    let mut t = 2.0 / 60.0;
    let press = |rt: &mut Runtime<App>, t: &mut f64, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        *t += 1.0 / 60.0;
        rt.frame(*t);
    };
    let focused_info = |rt: &Runtime<App>| -> (String, &'static str, Option<String>) {
        let e = rt.elements().into_iter().find(|e| e.focused).expect("focused");
        (e.path, e.role, e.label)
    };
    press(&mut rt, &mut t, Key::Tab);
    assert!(focused_info(&rt).0.ends_with("/t-a/pill"));
    press(&mut rt, &mut t, Key::Right);
    assert!(focused_info(&rt).0.ends_with("/t-b/pill"));
    press(&mut rt, &mut t, Key::Left);
    assert!(focused_info(&rt).0.ends_with("/t-a/pill"));

    // Tab advances off the roving tab onto Close Alpha, then Close Beta (independent Tab stops).
    press(&mut rt, &mut t, Key::Tab);
    let (_, r, l) = focused_info(&rt);
    assert_eq!((r, l.as_deref()), ("button", Some("Close Alpha")));
    press(&mut rt, &mut t, Key::Tab);
    let (_, r, l) = focused_info(&rt);
    assert_eq!((r, l.as_deref()), ("button", Some("Close Beta")));
}

#[test]
fn inactive_icon_only_close_is_at_and_tab_accessible_without_stealing_pointer_clicks() {
    struct App {
        active: &'static str,
        selected: Vec<String>,
        closed: Vec<String>,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll { min_width: 44.0, max_width: 44.0, pinned_width: 36.0, fade_width: 0.0 })
            .viewport_width(Some(200.0))
            .active(Some(s.active))
            .close_tab_stop(true)
            .tabs([
                TabItem::new("a", "Alpha").close_label("Close Alpha"),
                TabItem::new("b", "Beta").close_label("Close Beta"),
            ])
            .on_select(|s: &mut App, id, _| s.selected.push(id.to_owned()))
            .on_close(|s: &mut App, id, _| s.closed.push(id.to_owned()))
            .build(&k);
        col().size(200.0, 60.0).child(strip).child(rune::el().key("after").size(20.0, 20.0).focusable(true))
    }

    let mut rt = Runtime::new(App { active: "a", selected: vec![], closed: vec![] }, view, (200.0, 60.0), Env::new(true, 1.0));
    settle(&mut rt);

    let host = child_of(&rt, "t-b", "close-host");
    assert_eq!(host.rect[2], 0.0);
    assert_eq!(host.rect[3], 0.0);
    assert!(child_of(&rt, "t-b", "close").opacity < 0.01, "hidden at rest");
    let tree = rt.accessibility_json();
    assert!(find_a11y_by_role(&tree, "button", Some("Close Beta")).is_some(), "exposed in a11y tree: {tree}");

    // Hover and click exact center of inactive 44 pt tab: selects Beta, does NOT close it.
    let rb = child_of(&rt, "t-b", "pill").rect;
    let (bx, by) = (rb[0] + rb[2] / 2.0, rb[1] + rb[3] / 2.0);
    let mut t = 2.0 / 60.0;
    rt.pointer_move(bx, by);
    t += 1.0 / 60.0;
    rt.frame(t);
    assert!(child_of(&rt, "t-b", "close").opacity < 0.01, "stays hidden under pointer hover");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(rt.state.selected, ["b"]);
    assert!(rt.state.closed.is_empty(), "must not intercept pointer click: {:?}", rt.state.closed);

    // Move pointer away and also click exact close-host origin (x, top).
    rt.state.selected.clear();
    rt.pointer_move(host.rect[0], host.rect[1]);
    t += 1.0 / 60.0;
    rt.frame(t);
    assert!(child_of(&rt, "t-b", "close").opacity < 0.01);
    rt.pointer_down(host.rect[0], host.rect[1]);
    rt.pointer_up(host.rect[0], host.rect[1]);
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(rt.state.selected, ["b"]);
    assert!(rt.state.closed.is_empty());

    // Tab onto Close Beta (keeping `a` active): close becomes visible, Space invokes on_close, Tab away hides it.
    rt.pointer_move(195.0, 55.0);
    rt.pointer_down(195.0, 55.0);
    rt.pointer_up(195.0, 55.0);
    t += 1.0 / 60.0;
    rt.frame(t);
    for _ in 0..3 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        t += 1.0 / 60.0;
        rt.frame(t);
    }
    let focused = rt.elements().into_iter().find(|e| e.focused).expect("focused close");
    assert_eq!((focused.role, focused.label.as_deref()), ("button", Some("Close Beta")));
    assert!(child_of(&rt, "t-b", "close").opacity > 0.99, "visible when Tab-focused");
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(rt.state.closed, ["b"]);

    // Blur back onto `after`: close hides again.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    t += 1.0 / 60.0;
    rt.frame(t);
    assert!(child_of(&rt, "t-b", "close").opacity < 0.01, "vanishes on blur");

    // Assistive Action::Click also invokes on_close while inactive and hidden.
    rt.state.closed.clear();
    assert!(rt.accessibility_action_by_role("button", "Close Beta", rune::a11y::Action::Click, None).unwrap());
    t += 1.0 / 60.0;
    rt.frame(t);
    assert_eq!(rt.state.closed, ["b"]);
}

#[test]
fn pointer_close_and_middle_click_fire_once_on_normal_and_active_icon_only_tabs() {
    struct App {
        max_w: f32,
        closed: Vec<String>,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .overflow(TabOverflow::ShrinkThenScroll { min_width: 44.0, max_width: s.max_w, pinned_width: 36.0, fade_width: 0.0 })
            .viewport_width(Some(320.0))
            .active(Some("a"))
            .tabs([TabItem::new("a", "Alpha"), TabItem::new("b", "Beta")])
            .on_close(|a: &mut App, id, _| a.closed.push(id.to_owned()))
            .build(&k);
        col().size(320.0, 60.0).child(strip)
    }
    fn run(max_w: f32) {
        let mut rt = Runtime::new(App { max_w, closed: vec![] }, view, (320.0, 60.0), Env::new(true, 1.0));
        settle(&mut rt);
        let mut t = 2.0 / 60.0;
        let cr = child_of(&rt, "t-a", "close").rect;
        let (cx, cy) = (cr[0] + cr[2] / 2.0, cr[1] + cr[3] / 2.0);
        rt.pointer_move(cx, cy);
        t += 1.0 / 60.0;
        rt.frame(t);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        t += 1.0 / 60.0;
        rt.frame(t);
        assert_eq!(rt.state.closed, ["a"], "max_w={max_w}: primary click on close");

        rt.state.closed.clear();
        rt.button_down(cx, cy, rune::PointerButton::Middle);
        rt.button_up(cx, cy, rune::PointerButton::Middle);
        t += 1.0 / 60.0;
        rt.frame(t);
        assert_eq!(rt.state.closed, ["a"], "max_w={max_w}: middle click on close fires once");

        rt.state.closed.clear();
        let pr = child_of(&rt, "t-a", "pill").rect;
        let (px, py) = (pr[0] + 6.0, pr[1] + pr[3] / 2.0);
        rt.pointer_move(px, py);
        rt.button_down(px, py, rune::PointerButton::Middle);
        rt.button_up(px, py, rune::PointerButton::Middle);
        t += 1.0 / 60.0;
        rt.frame(t);
        assert_eq!(rt.state.closed, ["a"], "max_w={max_w}: middle click on pill fires once");
    }
    run(140.0);
    run(44.0);
}

#[test]
fn tab_item_controls_description_and_press_on_down_land_on_pill_inside_memo_decorate() {
    #[derive(Default)]
    struct App {
        selected: Vec<String>,
    }
    fn view(_: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let item = TabItem::new("a", "Alpha")
            .status(Some(TabItemStatus::Unread))
            .controls("panel-a")
            .description("Custom tab summary")
            .press_on_down(true)
            .decorate(|slot, _| rune::memo::cached((0x74474, 1), move || slot));
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs([item])
            .select_on_drag_start(false)
            .viewport_width(Some(300.0))
            .on_select(|s: &mut App, id, _| s.selected.push(id.to_owned()))
            .build(&k);
        col().size(300.0, 80.0).child(strip).child(col().key("panel-a").role("tabpanel").size(100.0, 20.0))
    }

    let mut rt = Runtime::new(App::default(), view, (300.0, 80.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let tab = find_a11y_by_role(&tree, "tab", Some("Alpha")).expect("tab Alpha");
    assert_eq!(tab["controls"], rune::rune_json::json!(["panel-a"]));
    assert_eq!(tab["description"], "Custom tab summary");

    let pr = child_of(&rt, "t-a", "pill").rect;
    let (px, py) = (pr[0] + pr[2] / 2.0, pr[1] + pr[3] / 2.0);
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.selected, ["a"], "press_on_down fires on mouse-down");
    rt.pointer_up(px, py);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.selected, ["a"], "release does not duplicate on_select");
}

#[test]
fn press_on_down_with_drag_state_and_select_on_drag_start_fires_on_select_once() {
    #[derive(Default)]
    struct App {
        drag: TabDragState,
        selected: Vec<String>,
        use_decorate: bool,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let b = if s.use_decorate {
            TabItem::new("b", "Beta").decorate(|slot, _| slot.press_on_down())
        } else {
            TabItem::new("b", "Beta").press_on_down(true)
        };
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs([TabItem::new("a", "Alpha"), b])
            .active(Some("a"))
            .viewport_width(Some(320.0))
            .drag_state(&s.drag, |a: &mut App| &mut a.drag)
            .on_select(|a: &mut App, id, _| a.selected.push(id.to_owned()))
            .build(&k);
        col().size(320.0, 60.0).child(strip)
    }

    for use_decorate in [false, true] {
        let mut rt = Runtime::new(App { use_decorate, ..App::default() }, view, (320.0, 60.0), Env::new(true, 1.0));
        settle(&mut rt);
        let r = child_of(&rt, "t-b", "pill").rect;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected, ["b"], "use_decorate={use_decorate}: down selects once");
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected, ["b"], "use_decorate={use_decorate}: up does not duplicate");

        // Subsequent keyboard Space is not swallowed by a stale release swallow_click flag.
        rt.state.selected.clear();
        rt.update(|_, tx| tx.focus("t-b", true));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected, ["b"], "use_decorate={use_decorate}: next Space fires");
    }
}

#[test]
fn touch_long_press_and_right_click_fire_once_on_decorated_and_memo_tabs() {
    #[derive(Default)]
    struct App {
        drag: TabDragState,
        menus: Vec<String>,
        use_memo: bool,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let item = if s.use_memo {
            TabItem::new("a", "Alpha")
                .on_secondary_press(|a: &mut App, _, _| a.menus.push("a".into()))
                .decorate(|slot, _| rune::memo::cached((0x74474, 2), move || slot))
        } else {
            TabItem::new("a", "Alpha")
                .decorate(|slot, _| slot.on_secondary_press(|a: &mut App, _, _| a.menus.push("a".into())))
        };
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs([item])
            .viewport_width(Some(320.0))
            .drag_state(&s.drag, |a: &mut App| &mut a.drag)
            .on_close(|_: &mut App, _, _| {})
            .build(&k);
        col().size(320.0, 60.0).child(strip)
    }

    for use_memo in [false, true] {
        let mut rt = Runtime::new(App { use_memo, ..App::default() }, view, (320.0, 60.0), Env::new(true, 1.0));
        settle(&mut rt);
        let pr = child_of(&rt, "t-a", "pill").rect;
        let (px, py) = (pr[0] + 12.0, pr[1] + pr[3] / 2.0);
        rt.secondary_down(px, py);
        rt.secondary_up(px, py);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.menus, ["a"], "use_memo={use_memo}: right-click pill fires once");

        rt.state.menus.clear();
        let cr = child_of(&rt, "t-a", "close").rect;
        let (cx, cy) = (cr[0] + cr[2] / 2.0, cr[1] + cr[3] / 2.0);
        rt.pointer_move(cx, cy);
        rt.frame(1.0 / 60.0);
        rt.secondary_down(cx, cy);
        rt.secondary_up(cx, cy);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.menus, ["a"], "use_memo={use_memo}: right-click close fires once");

        rt.state.menus.clear();
        rt.touch(1, rune::TouchPhase::Started, px, py, 0.0);
        assert!(rt.wake_deadline().is_some(), "use_memo={use_memo}: draggable tab must arm touch long-press");
        rt.frame(0.75);
        rt.frame(0.05);
        assert_eq!(rt.state.menus, ["a"], "use_memo={use_memo}: touch long-press fires once");
        rt.touch(1, rune::TouchPhase::Ended, px, py, 0.80);
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn nonclosable_window_drag_pill_thresholds_only_when_slot_handles_client_events() {
    fn pill_wd_raw(root: &El) -> Option<u16> {
        if root.key_ref() == Some("pill") { return Some(root.flags.window_drag_raw()); }
        if let Some(b) = root.cold.memo_ref() && let Some(v) = pill_wd_raw(&b.root) { return Some(v); }
        root.children.iter().find_map(pill_wd_raw)
    }
    let k = Kit::neutral(true);
    let drag = TabDragState::default();
    let bare = TabStrip::<()>::new("s0", TabOrientation::Horizontal)
        .tabs([TabItem::new("a", "A").closable(false).window_drag(true)])
        .viewport_width(Some(200.0))
        .build(&k);
    assert_eq!(pill_wd_raw(&bare), Some(1), "bare nonclosable window_drag stays WindowDrag::Drag");

    let hover = TabStrip::<()>::new("s1", TabOrientation::Horizontal)
        .tabs([TabItem::new("a", "A").closable(false).window_drag(true)])
        .viewport_width(Some(200.0))
        .on_hover(|_: &mut (), _, _, _| {})
        .build(&k);
    assert_eq!(pill_wd_raw(&hover), Some(3), "on_hover upgrades pill to WindowDrag::Thresholded");

    let with_drag = TabStrip::<TabDragState>::new("s2", TabOrientation::Horizontal)
        .tabs([TabItem::new("a", "A").closable(false).window_drag(true)])
        .viewport_width(Some(200.0))
        .drag_state(&drag, |d: &mut TabDragState| d)
        .build(&k);
    assert_eq!(pill_wd_raw(&with_drag), Some(3), "drag_state hover tracking upgrades pill to Thresholded");

    let sec = TabStrip::<()>::new("s3", TabOrientation::Horizontal)
        .tabs([TabItem::new("a", "A").closable(false).window_drag(true).on_secondary_press(|_: &mut (), _, _| {})])
        .viewport_width(Some(200.0))
        .build(&k);
    assert_eq!(pill_wd_raw(&sec), Some(3), "TabItem::on_secondary_press upgrades pill to Thresholded");

    let dec = TabStrip::<()>::new("s4", TabOrientation::Horizontal)
        .tabs([TabItem::new("a", "A").closable(false).window_drag(true).decorate(|s, _| s.on_hover(|_: &mut ()| {}))])
        .viewport_width(Some(200.0))
        .build(&k);
    assert_eq!(pill_wd_raw(&dec), Some(3), "decorated on_hover upgrades pill to Thresholded");

    fn pill_wd_is_thresholded(root: &El) -> Option<bool> {
        if root.key_ref() == Some("pill") { return Some(format!("{:?}", root.window_drag_mode()) == "Thresholded"); }
        if let Some(b) = root.cold.memo_ref() {
            if let Some(v) = pill_wd_is_thresholded(&b.root).or_else(|| b.children.children.iter().find_map(pill_wd_is_thresholded)) {
                return Some(v);
            }
        }
        root.children.iter().find_map(pill_wd_is_thresholded)
    }
    struct MemoApp {
        saw_memo: std::rc::Rc<std::cell::Cell<bool>>,
        saw_thresholded: std::rc::Rc<std::cell::Cell<Option<bool>>>,
        tick: u8,
    }
    fn memo_view(s: &MemoApp, _: &mut rune::Cx<MemoApp>) -> El {
        let k = Kit::neutral(true);
        let saw_memo = std::rc::Rc::clone(&s.saw_memo);
        let saw_thresholded = std::rc::Rc::clone(&s.saw_thresholded);
        let strip = TabStrip::<MemoApp>::new("s5", TabOrientation::Horizontal)
            .tabs([TabItem::new("a", "A").closable(false).window_drag(true).decorate(move |slot, _| {
                let out = rune::memo::cached((0x74474, 3), move || slot.on_hover(|_: &mut MemoApp| {}));
                if out.cold.memo_ref().is_some() {
                    saw_memo.set(true);
                    saw_thresholded.set(pill_wd_is_thresholded(&out));
                }
                out
            })])
            .viewport_width(Some(200.0))
            .build(&k);
        col().size(200.0, 60.0).child(strip)
    }
    let saw_memo = std::rc::Rc::new(std::cell::Cell::new(false));
    let saw_thresholded = std::rc::Rc::new(std::cell::Cell::new(None));
    let mut rt = Runtime::new(
        MemoApp { saw_memo: std::rc::Rc::clone(&saw_memo), saw_thresholded: std::rc::Rc::clone(&saw_thresholded), tick: 0 },
        memo_view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(saw_memo.get(), "decorate must produce a real memo_ref() placeholder inside Runtime");
    assert_eq!(saw_thresholded.get(), Some(true), "memoized decorated window_drag upgrades pill to Thresholded");
    assert!(rt.elements().iter().any(|e| e.path.ends_with("/t-a/pill") && e.role == "tab"));
}

#[test]
fn keyboard_reorder_ignores_nested_tab_strip_and_ancestor_t_key() {
    struct App {
        outer: Vec<&'static str>,
        inner: Vec<&'static str>,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let inner = TabStrip::new("inner", TabOrientation::Horizontal)
            .tabs(s.inner.iter().map(|&id| TabItem::new(id, id)))
            .viewport_width(Some(200.0))
            .keyboard_reorder(true)
            .on_reorder(|a: &mut App, r, _| { let x = a.inner.remove(r.from); a.inner.insert(r.to, x); })
            .build(&k);
        let mut inner_opt = Some(inner);
        let outer = TabStrip::new("outer", TabOrientation::Horizontal)
            .tabs(s.outer.iter().map(|&id| {
                let item = TabItem::new(id, id);
                if id == "a" {
                    let nested = inner_opt.take().unwrap();
                    item.decorate(move |slot, _| {
                        slot.child(nested).child(col().key("extra").child(rune::el().key("pill").size(10.0, 10.0).focusable(true)))
                    })
                } else {
                    item
                }
            }))
            .viewport_width(Some(400.0))
            .keyboard_reorder(true)
            .on_reorder(|a: &mut App, r, _| { let x = a.outer.remove(r.from); a.outer.insert(r.to, x); })
            .build(&k);
        col().key("t-a").size(400.0, 100.0).child(outer)
    }

    let mut rt = Runtime::new(App { outer: vec!["a", "b"], inner: vec!["a", "b"] }, view, (400.0, 100.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Focus inner `t-a/pill`: Alt+Right reorders ONLY inner, not outer.
    rt.update(|_, tx| tx.focus_in("inner-list", "t-a", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inner, ["b", "a"]);
    assert_eq!(rt.state.outer, ["a", "b"]);

    // Focus descendant `extra/pill` inside outer `t-a`: Alt+Right reorders neither strip.
    rt.update(|_, tx| tx.focus_in("extra", "pill", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inner, ["b", "a"]);
    assert_eq!(rt.state.outer, ["a", "b"]);
}

#[test]
fn keyboard_reorder_moving_outer_tab_past_nested_same_id_keeps_focus_on_outer_pill() {
    struct App { outer: Vec<&'static str> }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let inner = TabStrip::<App>::new("inner", TabOrientation::Horizontal)
            .tabs([TabItem::new("a", "Inner A")])
            .viewport_width(Some(120.0))
            .build(&k);
        let mut inner_opt = Some(inner);
        let outer = TabStrip::new("outer", TabOrientation::Horizontal)
            .tabs(s.outer.iter().map(|&id| {
                let item = TabItem::new(id, id);
                if id == "b" {
                    let nested = inner_opt.take().unwrap();
                    item.decorate(move |slot, _| slot.child(nested))
                } else {
                    item
                }
            }))
            .viewport_width(Some(400.0))
            .keyboard_reorder(true)
            .on_reorder(|a: &mut App, r, _| { let x = a.outer.remove(r.from); a.outer.insert(r.to, x); })
            .build(&k);
        col().size(400.0, 100.0).child(outer)
    }
    let mut rt = Runtime::new(App { outer: vec!["a", "b"] }, view, (400.0, 100.0), Env::new(true, 1.0));
    settle(&mut rt);
    let outer_pill_path = rt.elements().into_iter()
        .find(|e| e.path.ends_with("/outer-list/t-a/pill"))
        .expect("outer t-a/pill")
        .path;
    let wrapper_path = outer_pill_path.strip_suffix("/pill").unwrap().to_owned();
    rt.update(move |_, tx| tx.focus_in_path(wrapper_path, "pill", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer, ["b", "a"]);
    let focused = rt.elements().into_iter().find(|e| e.focused).expect("focused after reorder");
    assert_eq!(focused.path, outer_pill_path, "focus must stay on outer t-a/pill, not inner t-a/pill");
}

#[test]
fn keyboard_reorder_unkeyed_outer_wrapper_shifts_hash_index_past_nested_same_id() {
    struct App { outer: Vec<&'static str> }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let inner = TabStrip::<App>::new("inner", TabOrientation::Horizontal)
            .tabs([TabItem::new("a", "Inner A")])
            .viewport_width(Some(120.0))
            .build(&k);
        let mut inner_opt = Some(inner);
        let outer = TabStrip::new("outer", TabOrientation::Horizontal)
            .tabs(s.outer.iter().map(|&id| {
                let item = TabItem::new(id, id);
                if id == "b" {
                    let nested = inner_opt.take().unwrap();
                    item.decorate(move |slot, _| rune::el().child(slot.child(nested)))
                } else {
                    item.decorate(|slot, _| rune::el().child(slot))
                }
            }))
            .viewport_width(Some(400.0))
            .keyboard_reorder(true)
            .on_reorder(|a: &mut App, r, _| { let x = a.outer.remove(r.from); a.outer.insert(r.to, x); })
            .build(&k);
        col().size(400.0, 100.0).child(outer)
    }
    let mut rt = Runtime::new(App { outer: vec!["a", "b"] }, view, (400.0, 100.0), Env::new(true, 1.0));
    settle(&mut rt);
    let outer_a0 = rt.elements().into_iter()
        .find(|e| e.path.ends_with("/outer-list/#0/t-a/pill"))
        .expect("outer #0/t-a/pill")
        .path;
    let wrapper0 = outer_a0.strip_suffix("/pill").unwrap().to_owned();
    let expected_after = outer_a0.replace("/outer-list/#0/t-a/pill", "/outer-list/#1/t-a/pill");
    rt.update(move |_, tx| tx.focus_in_path(wrapper0, "pill", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer, ["b", "a"]);
    let focused = rt.elements().into_iter().find(|e| e.focused).expect("focused after reorder");
    assert_eq!(focused.path, expected_after, "focus must shift to outer #1/t-a/pill, not inner t-a/pill");
}

#[test]
fn decorated_tab_label_and_labelled_by_forward_to_pill() {
    for orientation in [TabOrientation::Horizontal, TabOrientation::Vertical] {
        fn view(orientation: &TabOrientation, _: &mut rune::Cx<TabOrientation>) -> El {
            let k = Kit::neutral(true);
            let mut strip = TabStrip::new("strip", *orientation)
                .tabs([
                    TabItem::new("a", "").closable(false).decorate(|slot, _| slot.label("Report")),
                    TabItem::new("b", "Short").closable(false).decorate(|slot, _| slot.label("Full title")),
                    TabItem::new("c", "Kept").closable(false).decorate(|slot, _| slot),
                    TabItem::new("d", "").closable(false).decorate(|slot, _| slot.labelled_by("ext-lbl")),
                    TabItem::new("e", "Short").closable(false).decorate(|slot, _| slot.labelled_by("ext-lbl-2")),
                ])
                .active(Some("a"))
                .overflow_chevrons(false)
                .on_select(|_: &mut TabOrientation, _, _| {});
            if *orientation == TabOrientation::Horizontal {
                strip = strip.viewport_width(Some(480.0));
            }
            col()
                .size(480.0, 200.0)
                .child(rune::text("Referenced").key("ext-lbl"))
                .child(rune::text("Override ref").key("ext-lbl-2"))
                .child(strip.build(&k))
        }

        let mut rt = Runtime::new(orientation, view, (480.0, 200.0), Env::new(true, 1.0));
        settle(&mut rt);

        for (id, expected) in [("a", "Report"), ("b", "Full title"), ("c", "Kept")] {
            let slot_key = format!("t-{id}");
            let slot = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(slot_key.as_str())).expect("slot");
            assert_eq!(slot.label, None, "{orientation:?}: {slot_key} slot label must be cleared");
            let pill = child_of(&rt, &slot_key, "pill");
            assert_eq!(pill.role, "tab");
            assert_eq!(pill.label.as_deref(), Some(expected), "{orientation:?}: {slot_key}/pill label");
        }

        let tree = rt.accessibility_json();
        for name in ["Report", "Full title", "Kept", "Referenced", "Override ref"] {
            assert!(find_a11y_by_role(&tree, "tab", Some(name)).is_some(), "{orientation:?}: missing tab {name}");
        }

        let unnamed: Vec<_> = rt
            .a11y_audit()
            .into_iter()
            .filter(|issue| issue.rule == rune::A11yAuditRule::UnnamedControl)
            .collect();
        assert!(unnamed.is_empty(), "{orientation:?}: unexpected UnnamedControl issues: {unnamed:?}");
    }
}
