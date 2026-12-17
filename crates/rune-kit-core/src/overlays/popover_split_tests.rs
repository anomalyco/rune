use rune::render::{KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE};
use rune::{Align, Color, Cx, El, Env, Key, KeyEvent, Mods, PointerButton, Runtime, Side, Tx, col, el, text};

use super::{DEFAULT_ARROW_SIZE, Popover, arrow_span};
use crate::{Button, Dialog, Kit, Placement, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn target_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    find_el(rt, key).unwrap_or_else(|| panic!("missing element keyed {key:?}")).target
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key { return Some(v); }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = target_of(rt, key);
    click(rt, r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
}

fn press_escape<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(rt);
}

fn approx4(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() <= eps)
}

#[test]
fn split_build_trigger_and_overlay_match_build_a11y_and_escape_clipped_memo_panel() {
    #[derive(Clone, Copy)]
    struct S {
        open: bool,
        split: bool,
        closes: usize,
        popover_escape: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.popover_escape = s.popover_escape;
        let mut layer = Vec::new();
        let make_pop = |open: bool| {
            Popover::new("share")
                .title("Share link")
                .description("Anyone with the link can view")
                .placement(Placement::BottomStart)
                .width(220.0)
                .open(open)
                .on_close(|s: &mut S| { s.open = false; s.closes += 1; })
                .child(Button::new("Copy").on_press(|_: &mut S| {}).build(&k).key("copy-btn"))
        };

        let body = if s.split {
            let open = s.open;
            let km = k.clone();
            let memo_bar = rune::memo("clipped-bar", open, move || {
                let btn = Button::new("Share")
                    .on_press(|s: &mut S| s.open = !s.open)
                    .build(&km)
                    .key("share-btn");
                let trig = Popover::new("share")
                    .trigger(btn)
                    .open(open)
                    .build_trigger(&km);
                col().w(120.0).h(40.0).clip_soft(0.0).child(trig)
            });
            make_pop(s.open).build_overlay(&k, &mut layer);
            col().w_full().h_full().padding(16.0).child(memo_bar)
        } else {
            let btn = Button::new("Share").on_press(|s: &mut S| s.open = !s.open).build(&k).key("share-btn");
            let trig = make_pop(s.open).trigger(btn).build(&k, &mut layer);
            col()
                .w_full()
                .h_full()
                .padding(16.0)
                .child(col().key("clipped-bar").w(120.0).h(40.0).clip_soft(0.0).child(trig))
        };
        root(body, layer)
    }

    // Closed build_overlay pushes nothing into layer.
    let k = Kit::neutral(true);
    let mut closed_layer = Vec::new();
    Popover::new("share").open(false).child(text("hi")).build_overlay(&k, &mut closed_layer);
    assert!(closed_layer.is_empty(), "closed build_overlay must push no elements");

    // Monolithic build vs split build_trigger + build_overlay emit identical a11y JSON.
    for open in [false, true] {
        let mut mono = Runtime::new(
            S { open, split: false, closes: 0, popover_escape: true },
            view,
            (500.0, 400.0),
            Env::new(true, 1.0),
        );
        let mut split = Runtime::new(
            S { open, split: true, closes: 0, popover_escape: true },
            view,
            (500.0, 400.0),
            Env::new(true, 1.0),
        );
        settle(&mut mono);
        settle(&mut split);
        assert_eq!(
            mono.accessibility_json(),
            split.accessibility_json(),
            "open={open}: split build_trigger + build_overlay must match Popover::build a11y tree"
        );
    }

    // Interactive round-trip on split build inside clipped rune::memo bar.
    let mut rt = Runtime::new(
        S { open: false, split: true, closes: 0, popover_escape: true },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert!(!has_state(find_a11y(&tree, "share-btn").unwrap(), "expanded"));
    assert!(find_el(&rt, "share-content").is_none());

    // Open via trigger click.
    click_key(&mut rt, "share-btn");
    assert!(rt.state.open);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "share-btn").unwrap(), "expanded"));
    let pop = target_of(&rt, "share-content");
    let trig = target_of(&rt, "share-trigger");
    // Escapes the 120x40 clipped bar: full 220 pt wide, placed 4 pt below trigger.
    assert!((pop[2] - 220.0).abs() < 0.5, "popover keeps 220 pt width: {pop:?}");
    assert!((pop[1] - (trig[1] + trig[3] + 4.0)).abs() < 0.5, "4 pt below trigger: {pop:?} vs {trig:?}");

    // Focus a control inside popover, press Escape -> closes and returns focus to trigger.
    rt.update(|_, tx| tx.focus("copy-btn", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("copy-btn"));
    press_escape(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("share-btn"));

    // Reopen and close via header close button.
    click_key(&mut rt, "share-btn");
    assert!(rt.state.open);
    click_key(&mut rt, "close");
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 2);

    // Reopen and close via outside press.
    click_key(&mut rt, "share-btn");
    assert!(rt.state.open);
    click(&mut rt, 450.0, 350.0);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 3);
}

#[test]
fn anchor_key_anchors_overlay_to_external_element_returns_focus_and_resets_on_empty() {
    struct S {
        open: bool,
        custom_anchor: &'static str,
        with_trigger: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.popover_escape = true;
        let mut layer = Vec::new();
        let ext = Button::new("Status")
            .on_press(|s: &mut S| s.open = true)
            .build(&k)
            .key("ext-status")
            .absolute(240.0, 120.0)
            .size(80.0, 28.0);

        let pop = Popover::new("status-pop")
            .label("Status details")
            .anchor_key(s.custom_anchor)
            .placement(Placement::BottomStart)
            .gutter(6.0)
            .width(160.0)
            .open(s.open)
            .on_close(|s: &mut S| s.open = false)
            .child(
                Button::new("Refresh")
                    .on_press(|_: &mut S| {})
                    .build(&k)
                    .key("refresh-btn"),
            );

        let mut canvas = el().w_full().h_full().child(ext);
        if s.with_trigger {
            let inner_face = el().key("inner-face").size(20.0, 20.0);
            let trig_box = el()
                .key("outer-btn")
                .size(90.0, 30.0)
                .padding(5.0)
                .child(inner_face);
            let wrapped = pop.trigger(trig_box).build(&k, &mut layer);
            canvas = canvas.child(el().absolute(20.0, 40.0).child(wrapped));
        } else {
            pop.build_overlay(&k, &mut layer);
        }
        root(canvas, layer)
    }

    // 1. Standalone build_overlay anchored to an independently keyed element.
    let mut rt = Runtime::new(
        S { open: true, custom_anchor: "ext-status", with_trigger: false },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    let ext = target_of(&rt, "ext-status");
    let pop = target_of(&rt, "status-pop-content");
    assert!((pop[0] - ext[0]).abs() < 0.5, "aligned to ext-status x: {pop:?} vs {ext:?}");
    assert!((pop[1] - (ext[1] + ext[3] + 6.0)).abs() < 0.5, "6 pt below ext-status: {pop:?} vs {ext:?}");

    // Escape returns focus directly to ext-status.
    rt.update(|_, tx| tx.focus("refresh-btn", true));
    settle(&mut rt);
    press_escape(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("ext-status"));

    // 2. Popover::build with .trigger(...) + .anchor_key("inner-face") keeps "status-pop-trigger"
    // wrapper key (no duplicate key collision) while anchoring surface to "inner-face".
    rt.update(|s, _| {
        s.with_trigger = true;
        s.custom_anchor = "inner-face";
        s.open = true;
    });
    settle(&mut rt);
    assert!(find_el(&rt, "status-pop-trigger").is_some());
    let face = target_of(&rt, "inner-face");
    let pop = target_of(&rt, "status-pop-content");
    assert!((pop[0] - face[0]).abs() < 0.5, "anchored to inner-face x: {pop:?} vs {face:?}");
    assert!((pop[1] - (face[1] + face[3] + 6.0)).abs() < 0.5, "anchored below inner-face: {pop:?} vs {face:?}");

    // 3. Passing empty string restores default "{key}-trigger" anchoring.
    rt.update(|s, _| s.custom_anchor = "");
    settle(&mut rt);
    let trig = target_of(&rt, "status-pop-trigger");
    let pop = target_of(&rt, "status-pop-content");
    assert!((pop[0] - trig[0]).abs() < 0.5, "restored default trigger x: {pop:?} vs {trig:?}");
    assert!((pop[1] - (trig[1] + trig[3] + 6.0)).abs() < 0.5, "restored default trigger y: {pop:?} vs {trig:?}");
}

#[test]
fn at_virtual_coordinates_honors_placement_gutter_flip_precedence_and_non_finite() {
    #[derive(Clone, Copy)]
    enum Mode {
        At(f32, f32),
        KeyThenAt,
        AtThenKey,
    }
    struct S {
        open: bool,
        mode: Mode,
        placement: Placement,
        gutter: f32,
        closes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.popover_escape = true;
        let mut layer = Vec::new();
        let mut pop = Popover::new("ctx")
            .label("Quick note")
            .placement(s.placement)
            .gutter(s.gutter)
            .width(120.0)
            .padding(0.0)
            .open(s.open)
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            })
            .child(el().w(120.0).h(60.0));
        pop = match s.mode {
            Mode::At(x, y) => pop.at(x, y),
            Mode::KeyThenAt => pop.anchor_key("ext").at(220.0, 140.0),
            Mode::AtThenKey => pop.at(220.0, 140.0).anchor_key("ext"),
        };
        pop.build_overlay(&k, &mut layer);
        root(
            el().w_full().h_full().child(el().key("ext").absolute(40.0, 40.0).size(50.0, 20.0)),
            layer,
        )
    }

    // BottomStart at (200, 150) with gutter 8.
    let mut rt = Runtime::new(
        S { open: true, mode: Mode::At(200.0, 150.0), placement: Placement::BottomStart, gutter: 8.0, closes: 0 },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!((pop[0] - 200.0).abs() < 0.5 && (pop[1] - 158.0).abs() < 0.5, "BottomStart: {pop:?}");
    // Virtual point is a11y_hidden (omitted from accessibility tree).
    assert!(find_a11y(&rt.accessibility_json(), "ctx-point").is_none());

    // Centered Bottom at (200, 150): x = 200 - 60 = 140.
    rt.update(|s, _| {
        s.placement = Placement::Bottom;
        s.gutter = 4.0;
    });
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!((pop[0] - 140.0).abs() < 0.5 && (pop[1] - 154.0).abs() < 0.5, "Bottom: {pop:?}");

    // Top at (200, 150) with gutter 6: bottom edge at 144 -> y = 84.
    rt.update(|s, _| {
        s.placement = Placement::Top;
        s.gutter = 6.0;
    });
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!((pop[0] - 140.0).abs() < 0.5 && (pop[1] + pop[3] - 144.0).abs() < 0.5, "Top: {pop:?}");

    // Right at (200, 150) with gutter 10: x = 210, centered vertically at y = 120.
    rt.update(|s, _| {
        s.placement = Placement::Right;
        s.gutter = 10.0;
    });
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!((pop[0] - 210.0).abs() < 0.5 && (pop[1] - 120.0).abs() < 0.5, "Right: {pop:?}");

    // Flips above near bottom edge.
    rt.update(|s, _| {
        s.mode = Mode::At(200.0, 380.0);
        s.placement = Placement::Bottom;
        s.gutter = 4.0;
    });
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!((pop[1] + pop[3] - 376.0).abs() < 0.5, "flipped above bottom edge: {pop:?}");

    // Last-call-wins precedence between anchor_key and at.
    rt.update(|s, _| {
        s.mode = Mode::KeyThenAt;
        s.placement = Placement::BottomStart;
        s.gutter = 4.0;
    });
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!((pop[0] - 220.0).abs() < 0.5 && (pop[1] - 144.0).abs() < 0.5, "KeyThenAt: {pop:?}");

    rt.update(|s, _| s.mode = Mode::AtThenKey);
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!((pop[0] - 40.0).abs() < 0.5 && (pop[1] - 64.0).abs() < 0.5, "AtThenKey: {pop:?}");

    // Non-finite coordinates clamp safely to (0, 0) without panicking.
    rt.update(|s, _| s.mode = Mode::At(f32::NAN, f32::INFINITY));
    settle(&mut rt);
    let pop = target_of(&rt, "ctx-content");
    assert!(pop.iter().all(|v| v.is_finite()), "finite placement after NaN/Inf: {pop:?}");

    // Outside click dismisses virtual-point popover.
    click(&mut rt, 460.0, 360.0);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
}

#[test]
fn optional_arrow_renders_flips_clamps_uses_surface_colors_and_hides_when_disabled() {
    // Pure arrow_span clamping & degenerate pill edge check.
    assert_eq!(arrow_span(100.0, 6.0, 0.0, Align::Center, None), None);
    assert_eq!(arrow_span(100.0, 6.0, -3.0, Align::Center, None), None);
    assert_eq!(arrow_span(100.0, 6.0, f32::NAN, Align::Center, None), None);
    assert_eq!(arrow_span(20.0, 20.0, 6.0, Align::Center, None), None);
    assert_eq!(arrow_span(100.0, 6.0, 6.0, Align::Center, Some(2.0)), Some((12.0, 6.0)));
    assert_eq!(arrow_span(100.0, 6.0, 6.0, Align::Center, Some(99.0)), Some((88.0, 6.0)));

    struct S {
        anchor_pos: (f32, f32),
        anchor_size: (f32, f32),
        placement: Placement,
        gutter: f32,
        arrow: Option<bool>,
        arrow_size: Option<f32>,
        size_before_arrow: bool,
        surface_fill: Option<Color>,
        use_at: Option<(f32, f32)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut pop = Popover::new("tip")
            .label("Coach mark")
            .placement(s.placement)
            .gutter(s.gutter)
            .width(180.0)
            .padding(0.0)
            .open(true)
            .child(el().w(180.0).h(60.0));
        if let Some((x, y)) = s.use_at {
            pop = pop.at(x, y);
        } else {
            pop = pop.anchor_key("target");
        }
        if s.size_before_arrow {
            if let Some(sz) = s.arrow_size {
                pop = pop.arrow_size(sz);
            }
            if let Some(on) = s.arrow {
                pop = pop.arrow(on);
            }
        } else {
            if let Some(on) = s.arrow {
                pop = pop.arrow(on);
            }
            if let Some(sz) = s.arrow_size {
                pop = pop.arrow_size(sz);
            }
        }
        if let Some(fill) = s.surface_fill {
            pop = pop.surface_fill(fill);
        }
        pop.build_overlay(&k, &mut layer);
        root(
            el().w_full().h_full().child(
                el().key("target")
                    .absolute(s.anchor_pos.0, s.anchor_pos.1)
                    .size(s.anchor_size.0, s.anchor_size.1),
            ),
            layer,
        )
    }

    let k = Kit::neutral(true);

    let base_state = || S {
        anchor_pos: (220.0, 180.0),
        anchor_size: (40.0, 24.0),
        placement: Placement::Bottom,
        gutter: 4.0,
        arrow: None,
        arrow_size: None,
        size_before_arrow: false,
        surface_fill: None,
        use_at: None,
    };

    // Default (no arrow), arrow(false), arrow_size without arrow(true), and zero/neg/NaN sizes all hide arrow.
    for (arrow, arrow_size) in [
        (None, None),
        (Some(false), None),
        (None, Some(8.0)),
        (Some(true), Some(0.0)),
        (Some(true), Some(-4.0)),
        (Some(true), Some(f32::NAN)),
    ] {
        let mut st = base_state();
        st.arrow = arrow;
        st.arrow_size = arrow_size;
        let mut rt = Runtime::new(st, view, (600.0, 440.0), Env::new(true, 1.0));
        settle(&mut rt);
        assert!(find_el(&rt, "arrow").is_none(), "arrow={arrow:?} size={arrow_size:?} must hide arrow");
        assert_eq!(rt.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);
        let pop = target_of(&rt, "tip-content");
        assert!((pop[1] - (180.0 + 24.0 + 4.0)).abs() < 0.5, "gap stays gutter=4 when arrow hidden: {pop:?}");
    }

    // All 4 sides with default arrow(true): offsets by DEFAULT_ARROW_SIZE (6 pt), tip stays 4 pt from anchor.
    for (placement, side) in [
        (Placement::Bottom, Side::Bottom),
        (Placement::Top, Side::Top),
        (Placement::Left, Side::Left),
        (Placement::Right, Side::Right),
    ] {
        let mut st = base_state();
        st.placement = placement;
        st.arrow = Some(true);
        let mut rt = Runtime::new(st, view, (600.0, 440.0), Env::new(true, 1.0));
        settle(&mut rt);
        let trig = target_of(&rt, "target");
        let pop = target_of(&rt, "tip-content");
        let arr = target_of(&rt, "arrow");
        assert!(find_a11y(&rt.accessibility_json(), "arrow").is_none(), "arrow must stay a11y_hidden");
        match side {
            Side::Bottom => {
                assert!((pop[1] - (trig[1] + trig[3] + 4.0 + DEFAULT_ARROW_SIZE)).abs() < 0.5);
                assert!((arr[1] - (trig[1] + trig[3] + 4.0)).abs() < 0.5, "top arrow tip keeps gutter=4: {arr:?}");
            }
            Side::Top => {
                assert!((pop[1] + pop[3] + 4.0 + DEFAULT_ARROW_SIZE - trig[1]).abs() < 0.5);
                assert!((arr[1] + arr[3] + 4.0 - trig[1]).abs() < 0.5, "bottom arrow tip keeps gutter=4: {arr:?}");
            }
            Side::Right => {
                assert!((pop[0] - (trig[0] + trig[2] + 4.0 + DEFAULT_ARROW_SIZE)).abs() < 0.5);
                assert!((arr[0] - (trig[0] + trig[2] + 4.0)).abs() < 0.5, "left arrow tip keeps gutter=4: {arr:?}");
            }
            Side::Left => {
                assert!((pop[0] + pop[2] + 4.0 + DEFAULT_ARROW_SIZE - trig[0]).abs() < 0.5);
                assert!((arr[0] + arr[2] + 4.0 - trig[0]).abs() < 0.5, "right arrow tip keeps gutter=4: {arr:?}");
            }
        }
        let card = rt.instances.iter().find(|i| i.params[1] == KIND_RECT && (i.rect[2] - 180.0).abs() < 0.5 && (i.rect[3] - 60.0).abs() < 0.5).expect("popover card rect");
        let tris: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).collect();
        assert!(tris.iter().any(|t| approx4(t.fill, card.fill, 1e-3)), "arrow fill matching {:?} missing in {tris:?}", card.fill);
        let border_legs: Vec<_> = rt.instances.iter().filter(|i| (i.params[1] == KIND_SEGMENT || i.params[1] == KIND_TRIANGLE) && approx4(i.fill, card.border, 1e-3)).collect();
        let (tip, base0, base1) = match side {
            Side::Bottom => ([arr[0] + arr[2] * 0.5, arr[1]], [arr[0], arr[1] + arr[3]], [arr[0] + arr[2], arr[1] + arr[3]]),
            Side::Top => ([arr[0] + arr[2] * 0.5, arr[1] + arr[3]], [arr[0], arr[1]], [arr[0] + arr[2], arr[1]]),
            Side::Right => ([arr[0], arr[1] + arr[3] * 0.5], [arr[0] + arr[2], arr[1]], [arr[0] + arr[2], arr[1] + arr[3]]),
            Side::Left => ([arr[0] + arr[2], arr[1] + arr[3] * 0.5], [arr[0], arr[1]], [arr[0], arr[1] + arr[3]]),
        };
        let near = |p: [f32; 2], q: [f32; 2]| (p[0] - q[0]).abs() <= 2.0 && (p[1] - q[1]).abs() <= 2.0;
        let (mut has_leg0, mut has_leg1) = (false, false);
        for leg in &border_legs {
            let pts: &[[f32; 2]] = if leg.params[1] == KIND_SEGMENT { &[[leg.radii[0], leg.radii[1]], [leg.radii[2], leg.radii[3]]] } else { &[[leg.radii[0], leg.radii[1]], [leg.radii[2], leg.radii[3]], [leg.uv[0], leg.uv[1]]] };
            let t = pts.iter().any(|&p| near(p, tip));
            has_leg0 |= t && pts.iter().any(|&p| near(p, base0));
            has_leg1 |= t && pts.iter().any(|&p| near(p, base1));
        }
        assert!(has_leg0 && has_leg1, "side={side:?}: arrow border must cover both tip-to-base legs ({tip:?} -> {base0:?} / {base1:?}, {} prims)", border_legs.len());
    }

    // Order independence of arrow_size(8.0) before vs after arrow(true).
    for size_before_arrow in [false, true] {
        let mut st = base_state();
        st.arrow = Some(true);
        st.arrow_size = Some(8.0);
        st.size_before_arrow = size_before_arrow;
        let mut rt = Runtime::new(st, view, (600.0, 440.0), Env::new(true, 1.0));
        settle(&mut rt);
        let arr = target_of(&rt, "arrow");
        assert!((arr[2] - 16.0).abs() < 0.5, "order={size_before_arrow}: width 2*8=16, got {arr:?}");
        let pop = target_of(&rt, "tip-content");
        assert!((pop[1] - (180.0 + 24.0 + 4.0 + 8.0)).abs() < 0.5);
    }

    // Side flip: Bottom near bottom edge flips to Top -> arrow moves to bottom edge pointing down.
    let mut st = base_state();
    st.anchor_pos = (220.0, 390.0);
    st.placement = Placement::Bottom;
    st.arrow = Some(true);
    let mut rt = Runtime::new(st, view, (600.0, 440.0), Env::new(true, 1.0));
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!(pop[1] + pop[3] < 390.0, "flipped above anchor: {pop:?}");
    assert!((arr[1] + arr[3] - (390.0 - 4.0)).abs() < 0.5, "arrow flipped to bottom edge: {arr:?} vs {pop:?}");

    // Cross-axis shift clamping near left edge: arrow stays inside corner radius.
    let mut st = base_state();
    st.anchor_pos = (4.0, 120.0);
    st.anchor_size = (8.0, 20.0);
    st.placement = Placement::Bottom;
    st.arrow = Some(true);
    let mut rt = Runtime::new(st, view, (600.0, 440.0), Env::new(true, 1.0));
    settle(&mut rt);
    let pop = target_of(&rt, "tip-content");
    let arr = target_of(&rt, "arrow");
    assert!(arr[0] >= pop[0] + k.radius.md - 0.05, "arrow left edge clamped inside corner radius: {arr:?} vs {pop:?}");

    // Opaque vs translucent custom surface_fill: opaque includes seam cover rect, translucent omits it.
    let opaque = Color { r: 0.2, g: 0.4, b: 0.7, a: 1.0 };
    let translucent = Color { r: 0.2, g: 0.4, b: 0.7, a: 0.6 };
    for (fill, expect_seam, msg) in [
        (opaque, 1usize, "opaque arrow emits 1pt border seam cover rect"),
        (translucent, 0usize, "translucent arrow omits seam cover rect to avoid double-blending"),
    ] {
        let mut st = base_state();
        st.arrow = Some(true);
        st.surface_fill = Some(fill);
        let mut rt_c = Runtime::new(st, view, (600.0, 440.0), Env::new(true, 1.0));
        settle(&mut rt_c);
        let card = rt_c.instances.iter().find(|i| i.params[1] == KIND_RECT && (i.rect[2] - 180.0).abs() < 0.5).unwrap();
        let tri = rt_c.instances.iter().find(|i| i.params[1] == KIND_TRIANGLE).unwrap();
        assert!(approx4(tri.fill, card.fill, 1e-3), "tri {:?} != card {:?}", tri.fill, card.fill);
        let seams = rt_c.instances.iter().filter(|i| i.params[1] == KIND_RECT && approx4(i.fill, card.fill, 1e-3) && i.rect[3] <= 1.5).count();
        assert_eq!(seams, expect_seam, "{msg}");
    }

    // Arrow with at(x, y) centers directly on x.
    let mut st = base_state();
    st.arrow = Some(true);
    st.use_at = Some((260.0, 140.0));
    let mut rt_at = Runtime::new(st, view, (600.0, 440.0), Env::new(true, 1.0));
    settle(&mut rt_at);
    let arr = target_of(&rt_at, "arrow");
    assert!(((arr[0] + arr[2] * 0.5) - 260.0).abs() < 0.5, "arrow centered on virtual x=260: {arr:?}");
}

#[test]
fn non_blocking_dismiss_passes_clicks_through_supports_tx_escape_and_caller_any_press() {
    struct NonCloneTag(u32);
    struct S {
        open: bool,
        non_blocking: bool,
        with_close: bool,
        use_tx: bool,
        non_blocking_before_close: bool,
        popover_escape: bool,
        closes: usize,
        toolbar_clicks: usize,
        inside_clicks: usize,
        caller_any_presses: usize,
        bg_wheels: usize,
        bg_secondary: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.popover_escape = s.popover_escape;
        let mut layer = Vec::new();
        let bg = el()
            .key("bg")
            .absolute(0.0, 0.0)
            .size(500.0, 360.0)
            .on_wheel(|s: &mut S, _, _| { s.bg_wheels += 1; true })
            .on_secondary_press(|s: &mut S, _, _| s.bg_secondary += 1);
        let toolbar = Button::new("Tool")
            .on_press(|s: &mut S| s.toolbar_clicks += 1)
            .build(&k)
            .key("toolbar-btn")
            .absolute(16.0, 16.0)
            .size(90.0, 32.0);
        let after = Button::new("After")
            .on_press(|_: &mut S| {})
            .build(&k)
            .key("after-btn")
            .absolute(16.0, 64.0)
            .size(90.0, 32.0);

        let mut pop = Popover::new("nb")
            .title("Inspector")
            .anchor_key("anchor")
            .placement(Placement::BottomStart)
            .width(180.0)
            .open(s.open)
            .child(
                Button::new("Inside")
                    .on_press(|s: &mut S| s.inside_clicks += 1)
                    .build(&k)
                    .key("inside-btn"),
            );
        if s.non_blocking_before_close {
            pop = pop.non_blocking_dismiss(s.non_blocking);
        }
        if s.with_close {
            if s.use_tx {
                let tag = NonCloneTag(7);
                pop = pop.on_close_tx(move |s: &mut S, tx: &mut Tx| {
                    assert_eq!(tag.0, 7);
                    s.open = false;
                    s.closes += 1;
                    tx.focus("after-btn", true);
                });
            } else {
                pop = pop.on_close(|s: &mut S| {
                    s.open = false;
                    s.closes += 1;
                });
            }
        }
        if !s.non_blocking_before_close {
            pop = pop.non_blocking_dismiss(s.non_blocking);
        }
        pop.build_overlay(&k, &mut layer);
        if let Some(surface) = layer.pop() {
            layer.push(surface.on_any_press(|s: &mut S, _: PointerButton, _, _| {
                s.caller_any_presses += 1;
            }));
        }

        root(
            el().size(500.0, 360.0)
                .child(bg)
                .child(toolbar)
                .child(after)
                .child(el().key("anchor").absolute(220.0, 40.0).size(80.0, 24.0)),
            layer,
        )
    }

    // 1. Default blocking mode mounts scrim and swallows outside toolbar click.
    let mut rt = Runtime::new(
        S {
            open: true,
            non_blocking: false,
            with_close: true,
            use_tx: false,
            non_blocking_before_close: true,
            popover_escape: true,
            closes: 0,
            toolbar_clicks: 0,
            inside_clicks: 0,
            caller_any_presses: 0,
            bg_wheels: 0,
            bg_secondary: 0,
        },
        view,
        (500.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    assert!(find_el(&rt, "nb-scrim").is_some());
    click_key(&mut rt, "toolbar-btn");
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.toolbar_clicks, 0, "blocking scrim swallows toolbar click");

    // 2. non_blocking_dismiss(true) works regardless of call order relative to on_close.
    for before in [true, false] {
        rt.update(|s, _| {
            s.open = true;
            s.non_blocking = true;
            s.non_blocking_before_close = before;
            s.use_tx = false;
            s.closes = 0;
            s.toolbar_clicks = 0;
            s.inside_clicks = 0;
            s.caller_any_presses = 0;
        });
        settle(&mut rt);
        assert!(find_el(&rt, "nb-scrim").is_none(), "before={before}: no scrim mounted");
        assert!(find_a11y(&rt.accessibility_json(), "dismiss-observer").is_none());

        // Inside click fires button without dismissing, and caller on_any_press still runs.
        click_key(&mut rt, "inside-btn");
        assert!(rt.state.open, "inside click must not dismiss");
        assert_eq!(rt.state.inside_clicks, 1);
        assert_eq!(rt.state.closes, 0);
        assert_eq!(rt.state.caller_any_presses, 1);

        // Close button fires on_close exactly once (observer must NOT double-fire).
        click_key(&mut rt, "close");
        assert!(!rt.state.open);
        assert_eq!(rt.state.closes, 1, "close button must fire on_close once");

        // Outside click closes popover AND passes through to toolbar button in same click.
        rt.update(|s, _| s.open = true);
        settle(&mut rt);
        click_key(&mut rt, "toolbar-btn");
        assert!(!rt.state.open, "before={before}: outside click closes popover");
        assert_eq!(rt.state.closes, 2);
        assert_eq!(rt.state.toolbar_clicks, 1, "before={before}: outside click passes through");
    }

    // 3. Outside wheel and secondary press pass straight through.
    rt.update(|s, _| {
        s.open = true;
        s.bg_wheels = 0;
        s.bg_secondary = 0;
    });
    settle(&mut rt);
    rt.wheel_event(rune::WheelEvent::new(0.0, -30.0).at(40.0, 250.0));
    settle(&mut rt);
    assert!(rt.state.bg_wheels >= 1, "outside wheel passes through: bg={:?} pop={:?}", find_el(&rt, "bg").map(|e| e.target), find_el(&rt, "nb-content").map(|e| e.target));
    rt.secondary_down(40.0, 250.0);
    rt.secondary_up(40.0, 250.0);
    settle(&mut rt);
    assert!(!rt.state.open, "secondary press outside closes popover");
    assert_eq!(rt.state.bg_secondary, 1, "secondary press passes through");

    // 4. on_close_tx (non-Clone closure) runs Tx in same commit + respects Escape.
    rt.update(|s, _| {
        s.open = true;
        s.use_tx = true;
        s.closes = 0;
        s.popover_escape = false;
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("inside-btn", true));
    settle(&mut rt);
    press_escape(&mut rt);
    assert!(rt.state.open, "Escape ignored when popover_escape = false");

    rt.update(|s, _| s.popover_escape = true);
    settle(&mut rt);
    press_escape(&mut rt);
    assert!(!rt.state.open, "Escape closes non-blocking popover when popover_escape = true");
    assert_eq!(rt.state.closes, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("after-btn"));

    // 5. Without on_close, non_blocking_dismiss(true) is a clean no-op (no scrim, no observer).
    rt.update(|s, _| {
        s.open = true;
        s.with_close = false;
    });
    settle(&mut rt);
    assert!(find_el(&rt, "nb-scrim").is_none());
    assert!(find_el(&rt, "dismiss-observer").is_none());
}

#[test]
fn split_anchor_key_and_at_preserve_modal_dialog_dismissal_invariants_4155() {
    #[derive(Clone, Copy, Debug)]
    enum Variant {
        SplitAfterDialog,
        SplitBeforeDialog,
        AnchorKeyAfterDialog,
        AnchorKeyBeforeDialog,
    }
    struct S {
        variant: Variant,
        dialog_open: bool,
        pop_open: bool,
        non_blocking: bool,
        bg_pop_open: bool,
        dialog_clicks: usize,
        dialog_wheels: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut root_layer = Vec::new();
        let mut after_layer = Vec::new();

        // Background non-blocking popover behind modal dialog must stay isolated.
        let bg_trig = Popover::new("bg-pop")
            .trigger(el().key("bg-trig").size(40.0, 20.0))
            .open(s.bg_pop_open)
            .non_blocking_dismiss(true)
            .on_close(|s: &mut S| s.bg_pop_open = false)
            .child(el().w(80.0).h(40.0))
            .build(&k, &mut root_layer);

        let dlg_other = Button::new("Dialog action")
            .on_press(|s: &mut S| s.dialog_clicks += 1)
            .build(&k)
            .key("dlg-other");

        let make_overlay = || {
            Popover::new("dlg-pop")
                .label("Dialog popover")
                .placement(Placement::BottomStart)
                .width(160.0)
                .open(s.pop_open)
                .modal_wheel_outside(true)
                .non_blocking_dismiss(s.non_blocking)
                .on_close(|s: &mut S| s.pop_open = false)
                .child(el().key("pop-plain").w(120.0).h(40.0))
        };

        let trigger_slot = match s.variant {
            Variant::SplitAfterDialog => {
                make_overlay().build_overlay(&k, &mut after_layer);
                Popover::new("dlg-pop")
                    .trigger(Button::new("Open").on_press(|s: &mut S| s.pop_open = true).build(&k))
                    .open(s.pop_open)
                    .build_trigger(&k)
            }
            Variant::SplitBeforeDialog => {
                // Mount overlay BEFORE dialog/trigger in root_layer to stress forward-ref lifting.
                make_overlay().build_overlay(&k, &mut root_layer);
                Popover::new("dlg-pop")
                    .trigger(Button::new("Open").on_press(|s: &mut S| s.pop_open = true).build(&k))
                    .open(s.pop_open)
                    .build_trigger(&k)
            }
            Variant::AnchorKeyAfterDialog => {
                make_overlay().anchor_key("ext-dlg-btn").build_overlay(&k, &mut after_layer);
                Button::new("Open").on_press(|s: &mut S| s.pop_open = true).build(&k).key("ext-dlg-btn")
            }
            Variant::AnchorKeyBeforeDialog => {
                make_overlay().anchor_key("ext-dlg-btn").build_overlay(&k, &mut root_layer);
                Button::new("Open").on_press(|s: &mut S| s.pop_open = true).build(&k).key("ext-dlg-btn")
            }
        };

        Dialog::new("dlg", "Settings")
            .open(s.dialog_open)
            .width(420.0)
            .height(300.0)
            .click_outside(true)
            .on_close(|s: &mut S| s.dialog_open = false)
            .child(
                col()
                    .w_full()
                    .h_full()
                    .padding(16.0)
                    .gap(16.0)
                    .on_wheel(|s: &mut S, _, _| { s.dialog_wheels += 1; true })
                    .child(trigger_slot)
                    .child(el().w_full().h(120.0))
                    .child(dlg_other),
            )
            .build(&k, &mut root_layer);
        root_layer.extend(after_layer);

        root(col().w_full().h_full().padding(16.0).child(bg_trig), root_layer)
    }

    for variant in [
        Variant::SplitAfterDialog,
        Variant::SplitBeforeDialog,
        Variant::AnchorKeyAfterDialog,
        Variant::AnchorKeyBeforeDialog,
    ] {
        let mut rt = Runtime::new(
            S {
                variant,
                dialog_open: true,
                pop_open: true,
                non_blocking: false,
                bg_pop_open: true,
                dialog_clicks: 0,
                dialog_wheels: 0,
            },
            view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        // Plain surface press stays inside popover via dialog_focus_shield().
        click_key(&mut rt, "pop-plain");
        assert!(rt.state.pop_open && rt.state.dialog_open, "{variant:?}: plain press must not dismiss");

        // Click inside dialog outside popover dismisses popover only (swallows dialog click).
        click_key(&mut rt, "dlg-other");
        assert!(!rt.state.pop_open && rt.state.dialog_open, "{variant:?}: dialog click dismisses popover only");
        assert_eq!(rt.state.dialog_clicks, 0, "{variant:?}: blocking scrim swallows dialog button click");
        assert!(rt.state.bg_pop_open, "{variant:?}: background popover untouched behind modal dialog");

        // Reopen; click outside both dismisses popover first, second click dismisses dialog.
        rt.update(|s, _| s.pop_open = true);
        settle(&mut rt);
        click(&mut rt, 10.0, 10.0);
        assert!(!rt.state.pop_open && rt.state.dialog_open, "{variant:?}: first outside click closes popover only");
        assert!(rt.state.bg_pop_open, "{variant:?}: background popover stays open");

        // Reopen; modal_wheel_outside closes popover and forwards wheel to dialog body.
        rt.update(|s, _| { s.pop_open = true; s.dialog_wheels = 0; });
        settle(&mut rt);
        let r = target_of(&rt, "dlg-other");
        rt.wheel(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5, -40.0);
        settle(&mut rt);
        assert!(!rt.state.pop_open && rt.state.dialog_open, "{variant:?}: wheel closes popover only");
        assert!(rt.state.dialog_wheels >= 1, "{variant:?}: wheel forwarded into dialog body");

        // non_blocking_dismiss(true) inside modal dialog: clicking dialog button closes popover
        // AND triggers dialog button while keeping dialog and background popover open.
        rt.update(|s, _| { s.pop_open = true; s.non_blocking = true; s.dialog_clicks = 0; });
        settle(&mut rt);
        click_key(&mut rt, "dlg-other");
        assert!(!rt.state.pop_open && rt.state.dialog_open, "{variant:?}: non-blocking closes popover only");
        assert_eq!(rt.state.dialog_clicks, 1, "{variant:?}: non-blocking passes click to dialog button");
        assert!(rt.state.bg_pop_open, "{variant:?}: background non-blocking popover stays inert behind modal dialog");

        // Subsequent outside click closes the modal dialog without disturbing background popover.
        click(&mut rt, 10.0, 10.0);
        assert!(!rt.state.dialog_open && rt.state.bg_pop_open, "{variant:?}: second click closes dialog only");
    }
}
