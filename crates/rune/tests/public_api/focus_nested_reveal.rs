use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, col, el};

const SCROLL: ScrollSpec = ScrollSpec {
    stick_bottom: false,
};

fn button(key: impl Into<String>, h: f32) -> El {
    let key = key.into();
    el().key(key.clone())
        .label(key)
        .size(200.0, h)
        .focusable(true)
        .role("button")
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(0.0);
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn focused_of<S: 'static>(rt: &Runtime<S>) -> (String, [f32; 4]) {
    let info = rt
        .elements()
        .into_iter()
        .find(|e| e.focused)
        .expect("expected a focused element");
    (info.key.unwrap_or_default(), info.rect)
}

fn assert_inside_y(label: &str, child: [f32; 4], container: [f32; 4], margin: f32) {
    assert!(
        child[1] >= container[1] + margin - 0.5
            && child[1] + child[3] <= container[1] + container[3] - margin + 0.5,
        "{label} at {child:?} is not inside {container:?} with margin {margin}",
    );
}

#[test]
fn tab_reveals_controls_in_nested_scroll_view() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let inner = col()
            .key("inner")
            .size(200.0, 60.0)
            .scroll(SCROLL)
            .children((0..8).map(|i| button(format!("deep{i}"), 30.0)));
        let outer = col()
            .key("outer")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .children((0..5).map(|i| button(format!("lead{i}"), 30.0)))
            .child(inner);
        col().size(200.0, 200.0).child(outer)
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..13 {
        press(&mut rt, Key::Tab);
        let (key, rect) = focused_of(&rt);
        assert_inside_y(&key, rect, rect_of(&rt, "outer"), 0.0);
        if key.starts_with("deep") {
            assert_inside_y(&key, rect, rect_of(&rt, "inner"), 0.0);
        }
    }
}

#[test]
fn tab_reveals_when_inner_scroll_view_is_taller_than_outer() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let inner = col()
            .key("inner")
            .size(200.0, 200.0)
            .scroll(SCROLL)
            .children((0..10).map(|i| button(format!("row{i}"), 30.0)));
        let outer = col()
            .key("outer")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 40.0))
            .child(inner);
        col().size(200.0, 200.0).child(outer)
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..10 {
        press(&mut rt, Key::Tab);
        let (key, rect) = focused_of(&rt);
        assert_inside_y(&key, rect, rect_of(&rt, "inner"), 0.0);
        assert_inside_y(&key, rect, rect_of(&rt, "outer"), 0.0);
    }
}

#[test]
fn arrow_keys_and_f6_reveal_nested_scroll_view() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let inner = col()
            .key("inner")
            .size(200.0, 60.0)
            .scroll(SCROLL)
            .role("list")
            .focus_group()
            .children((0..6).map(|i| button(format!("item{i}"), 30.0)));
        let outer = col()
            .key("outer")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 160.0))
            .child(col().role("main").label("Main").child(inner));
        col()
            .size(200.0, 200.0)
            .child(col().role("banner").label("Top").child(button("top", 30.0)))
            .child(outer)
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    assert_eq!(focused_of(&rt).0, "top");

    // F6 jumps to the `main` landmark inside the nested scroll view.
    press(&mut rt, Key::Function(6));
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "item0");
    assert_inside_y(&key, rect, rect_of(&rt, "inner"), 0.0);
    assert_inside_y(&key, rect, rect_of(&rt, "outer"), 0.0);

    // Arrow keys step through the roving group and keep each item inside both viewports.
    for i in 1..6 {
        press(&mut rt, Key::Down);
        let (key, rect) = focused_of(&rt);
        assert_eq!(key, format!("item{i}"));
        assert_inside_y(&key, rect, rect_of(&rt, "inner"), 0.0);
        assert_inside_y(&key, rect, rect_of(&rt, "outer"), 0.0);
    }
}

#[test]
fn tab_leaves_room_for_focus_ring_and_ancestor_focus_within_ring() {
    fn ring_view(margin: &f32, _: &mut Cx<f32>) -> El {
        let vp = col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .scroll_margin(*margin)
            .children((0..6).map(|i| {
                button(format!("r{i}"), 30.0).focus_ring(2.0, 2.0, Color::WHITE)
            }));
        col().size(200.0, 200.0).child(vp)
    }

    // Ring reach (2 + 2 = 4) beats scroll_margin (0).
    let mut rt = Runtime::new(0.0_f32, ring_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt, Key::Tab); // r0: 0..30
    press(&mut rt, Key::Tab); // r1: 30..60 (already in view, ring included)
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);
    press(&mut rt, Key::Tab); // r2: 60..90 (90 + 4 <= 100, still no scroll)
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);
    press(&mut rt, Key::Tab); // r3: 90..120 -> scrolls to 120 + 4 - 100 = 24
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "r3");
    assert_inside_y(&key, rect, rect_of(&rt, "vp"), 4.0);
    assert!((rt.scroll_offset_f64("vp").unwrap().1 - 24.0).abs() < 0.5);

    // Larger scroll_margin (10) beats ring reach (4).
    let mut rt_margin = Runtime::new(10.0_f32, ring_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_margin.frame(0.0);
    for _ in 0..4 {
        press(&mut rt_margin, Key::Tab);
    }
    assert!((rt_margin.scroll_offset_f64("vp").unwrap().1 - 30.0).abs() < 0.5);

    // Ancestor focus_within_ring (2 + 3 = 5) inside the viewport is also preserved.
    fn within_view(_: &(), _: &mut Cx<()>) -> El {
        let vp = col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .children((0..6).map(|i| {
                col()
                    .size(200.0, 30.0)
                    .focus_within_ring(2.0, 3.0, Color::WHITE)
                    .child(button(format!("w{i}"), 30.0).no_focus_ring())
            }));
        col().size(200.0, 200.0).child(vp)
    }

    let mut rt_within = Runtime::new((), within_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_within.frame(0.0);
    for _ in 0..4 {
        press(&mut rt_within, Key::Tab);
    }
    let (key, rect) = focused_of(&rt_within);
    assert_eq!(key, "w3");
    assert_inside_y(&key, rect, rect_of(&rt_within, "vp"), 5.0);
    assert!((rt_within.scroll_offset_f64("vp").unwrap().1 - 25.0).abs() < 0.5);
}
