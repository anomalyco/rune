use rune::{
    Align, Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, Side, TextEdit,
    TextStyle, col, el, row, text_input,
};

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

fn hbutton(key: impl Into<String>, w: f32) -> El {
    let key = key.into();
    el().key(key.clone())
        .label(key)
        .size(w, 30.0)
        .focusable(true)
        .role("button")
}

fn assert_inside_x(label: &str, child: [f32; 4], container: [f32; 4], margin: f32) {
    assert!(
        child[0] >= container[0] + margin - 0.5
            && child[0] + child[2] <= container[0] + container[2] - margin + 0.5,
        "{label} at {child:?} is not inside {container:?} with horizontal margin {margin}",
    );
}

#[test]
fn tab_reveals_whole_ring_of_padded_focus_within_ring_box() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .children((0..5).map(|i| button(format!("row{i}"), 30.0)))
            .child(
                col()
                    .key("box")
                    .padding(8.0)
                    .focus_within_ring(2.0, 2.0, Color::WHITE)
                    .child(button("field", 30.0).no_focus_ring()),
            )
            .children((0..5).map(|i| button(format!("after{i}"), 30.0)))
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..6 {
        press(&mut rt, Key::Tab);
    }
    assert_eq!(focused_of(&rt).0, "field");
    assert_inside_y("box", rect_of(&rt, "box"), rect_of(&rt, "vp"), 4.0);

    // Scroll past the box, then Shift+Tab back so the top padding and ring must also clear.
    for _ in 0..5 {
        press(&mut rt, Key::Tab);
    }
    for _ in 0..5 {
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        rt.frame(0.0);
    }
    assert_eq!(focused_of(&rt).0, "field");
    assert_inside_y("box", rect_of(&rt, "box"), rect_of(&rt, "vp"), 4.0);

    // Horizontal axis: padded focus_within_ring box inside scroll_x.
    fn hview(_: &(), _: &mut Cx<()>) -> El {
        row()
            .key("hvp")
            .size(100.0, 60.0)
            .scroll_x()
            .children((0..4).map(|i| hbutton(format!("h{i}"), 40.0)))
            .child(
                row()
                    .key("hbox")
                    .padding(8.0)
                    .focus_within_ring(2.0, 2.0, Color::WHITE)
                    .child(hbutton("hfield", 40.0).no_focus_ring()),
            )
            .child(hbutton("hafter", 40.0))
    }

    let mut hrt = Runtime::new((), hview, (100.0, 60.0), Env::new(true, 1.0));
    hrt.frame(0.0);
    hrt.update(|_, tx| tx.focus_and_reveal("hfield", true));
    hrt.frame(0.0);
    assert_eq!(focused_of(&hrt).0, "hfield");
    assert_inside_x("hbox", rect_of(&hrt, "hbox"), rect_of(&hrt, "hvp"), 4.0);
}

#[test]
fn padded_focus_within_ring_box_clears_scroll_margin() {
    #[derive(Clone, Copy)]
    struct Spec {
        vp_h: f32,
        margin: f32,
        pad: f32,
        ring_w: f32,
        ring_off: f32,
    }

    fn view(s: &Spec, _: &mut Cx<Spec>) -> El {
        col()
            .key("vp")
            .size(200.0, s.vp_h)
            .scroll(SCROLL)
            .scroll_margin(s.margin)
            .children((0..5).map(|i| button(format!("before{i}"), 30.0)))
            .child(
                col()
                    .key("box")
                    .padding(s.pad)
                    .focus_within_ring(s.ring_w, s.ring_off, Color::WHITE)
                    .child(button("field", 30.0).no_focus_ring()),
            )
            .children((0..5).map(|i| button(format!("after{i}"), 30.0)))
    }

    // scroll_margin (12) exceeds ring reach (4): the padded box clears 12 on both scroll directions.
    let spec = Spec { vp_h: 100.0, margin: 12.0, pad: 8.0, ring_w: 2.0, ring_off: 2.0 };
    let mut rt = Runtime::new(spec, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_and_reveal("field", false));
    rt.frame(0.0);
    assert_eq!(focused_of(&rt).0, "field");
    assert_inside_y("box down", rect_of(&rt, "box"), rect_of(&rt, "vp"), 12.0);

    rt.update(|_, tx| tx.focus_and_reveal("after4", false));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_and_reveal("field", false));
    rt.frame(0.0);
    assert_inside_y("box up", rect_of(&rt, "box"), rect_of(&rt, "vp"), 12.0);

    // Ring reach (3 + 5 = 8) exceeds scroll_margin (4): the larger ring reach wins from the box.
    let wide_ring = Spec { vp_h: 100.0, margin: 4.0, pad: 8.0, ring_w: 3.0, ring_off: 5.0 };
    let mut wrt = Runtime::new(wide_ring, view, (200.0, 100.0), Env::new(true, 1.0));
    wrt.frame(0.0);
    wrt.update(|_, tx| tx.focus_and_reveal("field", false));
    wrt.frame(0.0);
    assert_inside_y("box wide ring", rect_of(&wrt, "box"), rect_of(&wrt, "vp"), 8.0);

    // Tight viewport: box (50) + ring (2*4) fits in 60, while box + scroll_margin (2*12) does not.
    // The control and the box's ring stay unclipped.
    let tight = Spec { vp_h: 60.0, margin: 12.0, pad: 10.0, ring_w: 2.0, ring_off: 2.0 };
    let mut trt = Runtime::new(tight, view, (200.0, 60.0), Env::new(true, 1.0));
    trt.frame(0.0);
    trt.update(|_, tx| tx.focus_and_reveal("field", false));
    trt.frame(0.0);
    assert_inside_y("tight field", rect_of(&trt, "field"), rect_of(&trt, "vp"), 0.0);
    assert_inside_y("tight box ring", rect_of(&trt, "box"), rect_of(&trt, "vp"), 4.0);

    // Horizontal axis: padded box clears scroll_margin on scroll_x.
    fn hview(_: &(), _: &mut Cx<()>) -> El {
        row()
            .key("hvp")
            .size(120.0, 60.0)
            .scroll_x()
            .scroll_margin(12.0)
            .children((0..4).map(|i| hbutton(format!("h{i}"), 40.0)))
            .child(
                row()
                    .key("hbox")
                    .padding(8.0)
                    .focus_within_ring(2.0, 2.0, Color::WHITE)
                    .child(hbutton("hfield", 40.0).no_focus_ring()),
            )
            .children((0..2).map(|i| hbutton(format!("ha{i}"), 40.0)))
    }
    let mut hrt = Runtime::new((), hview, (120.0, 60.0), Env::new(true, 1.0));
    hrt.frame(0.0);
    hrt.update(|_, tx| tx.focus_and_reveal("hfield", false));
    hrt.frame(0.0);
    assert_inside_x("hbox", rect_of(&hrt, "hbox"), rect_of(&hrt, "hvp"), 12.0);

    // Oversized box with scroll_margin: middle control stays clear of the margin; bottom control
    // also keeps the box's bottom edge clear of scroll_margin.
    fn tall_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .scroll_margin(12.0)
            .child(el().size(200.0, 40.0))
            .child(
                col()
                    .key("tall")
                    .padding(8.0)
                    .focus_within_ring(2.0, 2.0, Color::WHITE)
                    .child(button("top_btn", 30.0).no_focus_ring())
                    .child(el().size(200.0, 120.0))
                    .child(button("mid_btn", 30.0).no_focus_ring())
                    .child(el().size(200.0, 120.0))
                    .child(button("bot_btn", 30.0).no_focus_ring()),
            )
            .child(el().size(200.0, 40.0))
    }
    let mut lrt = Runtime::new((), tall_view, (200.0, 100.0), Env::new(true, 1.0));
    lrt.frame(0.0);
    lrt.update(|_, tx| tx.focus_and_reveal("mid_btn", false));
    lrt.frame(0.0);
    assert_inside_y("mid_btn", rect_of(&lrt, "mid_btn"), rect_of(&lrt, "vp"), 12.0);
    lrt.update(|_, tx| tx.focus_and_reveal("bot_btn", false));
    lrt.frame(0.0);
    let vp = rect_of(&lrt, "vp");
    let tall = rect_of(&lrt, "tall");
    assert_inside_y("bot_btn", rect_of(&lrt, "bot_btn"), vp, 12.0);
    assert!(
        tall[1] + tall[3] <= vp[1] + vp[3] - 12.0 + 0.5,
        "bottom of tall box {tall:?} should clear scroll_margin inside {vp:?}",
    );
}

#[test]
fn focus_within_ring_larger_than_viewport_prioritizes_control_and_ignores_outer_ring() {
    fn tall_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 40.0))
            .child(
                col()
                    .key("tall")
                    .padding(8.0)
                    .focus_within_ring(2.0, 2.0, Color::WHITE)
                    .child(button("top_btn", 30.0).no_focus_ring())
                    .child(el().size(200.0, 120.0))
                    .child(button("mid_btn", 30.0).no_focus_ring())
                    .child(el().size(200.0, 120.0))
                    .child(button("bot_btn", 30.0).no_focus_ring()),
            )
            .child(el().size(200.0, 40.0))
    }

    let mut rt = Runtime::new((), tall_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Top control and top ring edge (40 - 4 = 36) are already visible: no scroll.
    rt.update(|_, tx| tx.focus_and_reveal("top_btn", true));
    rt.frame(0.0);
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);
    assert_inside_y("top_btn", rect_of(&rt, "top_btn"), rect_of(&rt, "vp"), 0.0);

    // Middle control cannot fit with either ring edge: the control itself stays fully visible.
    rt.update(|_, tx| tx.focus_and_reveal("mid_btn", true));
    rt.frame(0.0);
    assert_inside_y("mid_btn", rect_of(&rt, "mid_btn"), rect_of(&rt, "vp"), 0.0);

    // Bottom control fits with the bottom ring edge: both the control and bottom ring edge show.
    rt.update(|_, tx| tx.focus_and_reveal("bot_btn", true));
    rt.frame(0.0);
    let vp = rect_of(&rt, "vp");
    assert_inside_y("bot_btn", rect_of(&rt, "bot_btn"), vp, 0.0);
    let tall = rect_of(&rt, "tall");
    assert!(
        tall[1] + tall[3] + 4.0 <= vp[1] + vp[3] + 0.5,
        "bottom ring of tall box {tall:?} should clear viewport {vp:?}",
    );

    // A focus_within_ring drawn outside the viewport adds no margin inside it.
    fn outer_ring_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .padding(20.0)
            .focus_within_ring(4.0, 4.0, Color::WHITE)
            .child(
                col()
                    .key("vp")
                    .size(200.0, 100.0)
                    .scroll(SCROLL)
                    .children((0..6).map(|i| button(format!("r{i}"), 30.0).no_focus_ring())),
            )
    }

    let mut ort = Runtime::new((), outer_ring_view, (240.0, 140.0), Env::new(true, 1.0));
    ort.frame(0.0);
    ort.update(|_, tx| tx.focus_and_reveal("r3", true));
    ort.frame(0.0);
    assert!((ort.scroll_offset_f64("vp").unwrap().1 - 20.0).abs() < 0.5);
}

#[test]
fn tx_focus_and_reveal_scrolls_nested_viewports_on_both_axes_and_scopes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let strip = row()
            .key("inner_x")
            .size(120.0, 40.0)
            .scroll_x()
            .children((0..6).map(|i| {
                hbutton(format!("cell{i}"), 50.0).focus_ring(2.0, 2.0, Color::WHITE)
            }));
        let inner_y = col()
            .key("inner_y")
            .size(200.0, 60.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 120.0))
            .child(strip)
            .child(el().size(200.0, 40.0));
        let outer_y = col()
            .key("outer_y")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 150.0))
            .child(inner_y)
            .child(el().size(200.0, 40.0));
        col().size(200.0, 200.0).child(outer_y)
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_and_reveal("cell4", true));
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "cell4");
    assert_inside_x(&key, rect, rect_of(&rt, "inner_x"), 4.0);
    assert_inside_y(&key, rect, rect_of(&rt, "inner_y"), 4.0);
    assert_inside_y(&key, rect, rect_of(&rt, "outer_y"), 4.0);

    // Scoped `Tx::focus_in_and_reveal` targets the matching ancestor's repeated key.
    fn scoped_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(col().key("sec_a").child(button("pick", 30.0)))
            .child(el().size(200.0, 150.0))
            .child(col().key("sec_b").child(button("pick", 30.0)))
    }

    let mut srt = Runtime::new((), scoped_view, (200.0, 100.0), Env::new(true, 1.0));
    srt.frame(0.0);
    srt.update(|_, tx| tx.focus_in_and_reveal("sec_b", "pick", true));
    srt.frame(0.0);
    let (key, rect) = focused_of(&srt);
    assert_eq!(key, "pick");
    assert_inside_y("sec_b/pick", rect, rect_of(&srt, "sec_b"), 0.0);
    assert_inside_y("sec_b/pick", rect, rect_of(&srt, "vp"), 0.0);
}

#[test]
fn tx_focus_and_reveal_skips_visible_and_focused_and_yields_to_handler_scroll() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .children((0..10).map(|i| button(format!("r{i}"), 30.0).no_focus_ring()))
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Already in view: scrolls nothing.
    rt.update(|_, tx| tx.focus_and_reveal("r1", true));
    rt.frame(0.0);
    assert_eq!(focused_of(&rt).0, "r1");
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);

    // Already focused, even after scrolling off screen: scrolls nothing.
    rt.update(|_, tx| tx.scroll_to_y("vp", 180.0));
    rt.frame(0.0);
    assert!((rt.scroll_offset_f64("vp").unwrap().1 - 180.0).abs() < 0.5);
    rt.update(|_, tx| tx.focus_and_reveal("r1", true));
    rt.frame(0.0);
    assert!((rt.scroll_offset_f64("vp").unwrap().1 - 180.0).abs() < 0.5);

    // Same-handler `scroll_to_y` wins over `focus_and_reveal`.
    rt.update(|_, tx| {
        tx.scroll_to_y("vp", 12.0);
        tx.focus_and_reveal("r9", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_of(&rt).0, "r9");
    assert!((rt.scroll_offset_f64("vp").unwrap().1 - 12.0).abs() < 0.5);

    // Same-handler `scroll_into_view` also wins over `focus_and_reveal`.
    rt.update(|_, tx| {
        tx.scroll_into_view("r0");
        tx.focus_and_reveal("r8", true);
    });
    rt.frame(0.0);
    assert_eq!(focused_of(&rt).0, "r8");
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);
}

#[test]
fn tx_focus_and_reveal_defers_to_reveal_caret_on_focus() {
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.reduced_motion(true);
        col()
            .key("vp")
            .size(300.0, 160.0)
            .scroll(SCROLL)
            .child(
                text_input(&s.edit, TextStyle::new(13.0, 400.0).lh(20.0))
                    .key("field")
                    .label("Notes")
                    .w_full()
                    .on_edit(|s: &mut State| &mut s.edit)
                    .reveal_caret_on_focus(true),
            )
    }

    let text = (0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    let mut rt = Runtime::new(State { edit: TextEdit::new(text) }, view, (300.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);

    // Caret starts at the end of the 40-line field: reveals the caret near the bottom.
    rt.update(|_, tx| tx.focus_and_reveal("field", true));
    rt.frame(1.0 / 120.0);
    assert!(rt.scroll_offset_f64("vp").unwrap().1 > 500.0);

    // Move caret to line 0 while scrolled to the bottom: reveals line 0 back at the top.
    rt.update(|s, tx| {
        s.edit.set_caret(0);
        tx.blur();
        tx.scroll_to_y("vp", 9999.0);
    });
    rt.frame(1.0 / 120.0);
    assert!(rt.scroll_offset_f64("vp").unwrap().1 > 500.0);
    rt.update(|_, tx| tx.focus_and_reveal("field", true));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);
}

#[test]
fn tx_focus_and_reveal_in_popover_scrolls_only_popover_list() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pop_list = col()
            .key("pop_list")
            .size(150.0, 60.0)
            .scroll(SCROLL)
            .children((0..6).map(|i| button(format!("p{i}"), 30.0).no_focus_ring()));
        let pop = col()
            .key("pop")
            .anchored("trigger", Side::Bottom, Align::Start, 4.0)
            .child(pop_list);
        let doc = col()
            .key("doc")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 60.0))
            .child(button("trigger", 30.0))
            .child(pop)
            .child(el().size(200.0, 300.0));
        col().size(200.0, 300.0).child(doc)
    }

    let mut rt = Runtime::new((), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_and_reveal("p5", true));
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "p5");
    assert_eq!(rt.scroll_offset_f64("doc").unwrap().1, 0.0);
    assert!((rt.scroll_offset_f64("pop_list").unwrap().1 - 120.0).abs() < 0.5);
    assert_inside_y("p5", rect, rect_of(&rt, "pop_list"), 0.0);
}

#[test]
fn focusing_element_taller_than_viewport_keeps_nearest_edge_in_view() {
    fn view(lead: &f32, _: &mut Cx<f32>) -> El {
        col()
            .key("page")
            .size(200.0, 300.0)
            .scroll(SCROLL)
            .child(el().size(200.0, *lead))
            .child(button("editor", 1500.0))
            .child(el().size(200.0, 400.0))
    }

    let run = |lead: f32, start_y: f64, focus: fn(&mut Runtime<f32>)| -> (f64, f32) {
        let mut rt = Runtime::new(lead, view, (200.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        if start_y > 0.0 {
            rt.update(|_, tx| tx.scroll_to_y("page", start_y as f32));
            rt.frame(1.0 / 60.0);
        }
        focus(&mut rt);
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        (rt.scroll_offset_f64("page").unwrap().1, rect_of(&rt, "editor")[1])
    };

    let via_tx = |rt: &mut Runtime<f32>| {
        rt.update(|_, tx| tx.focus_and_reveal("editor", true));
    };
    let via_tab = |rt: &mut Runtime<f32>| {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    };

    // Start already in view at y=20: both Tx::focus_and_reveal and Tab keep the start in view.
    for (label, focus) in [("tx", via_tx as fn(&mut Runtime<f32>)), ("tab", via_tab)] {
        let (offset, top) = run(20.0, 0.0, focus);
        assert!((0.0..=20.0).contains(&top), "{label}: expected start in view, got top={top} offset={offset}");
    }

    // Completely below the viewport: aligns start to the viewport top instead of jumping to end.
    let (offset, top) = run(400.0, 0.0, via_tx);
    assert!((offset - 400.0).abs() < 0.5 && top.abs() < 0.5, "below: top={top} offset={offset}");

    // Already covering the viewport: does not scroll.
    let (offset, _) = run(20.0, 500.0, via_tx);
    assert!((offset - 500.0).abs() < 0.5, "covering: offset={offset}");

    // End in view while start is far above: aligns end to the viewport bottom.
    let (offset, top) = run(20.0, 1400.0, via_tx);
    assert!((offset - 1220.0).abs() < 0.5 && (top + 1500.0 - 300.0).abs() < 0.5, "end in view: top={top} offset={offset}");
}

#[test]
fn tx_focus_when_shown_and_reveal_waits_and_reveals_on_mount() {
    #[derive(Default)]
    struct State {
        tick: u32,
        show_late: bool,
        show_scoped: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut vp = col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .scroll_margin(10.0)
            .child(col().key("row-a").child(button("cell", 30.0)))
            .children((0..8).map(|i| button(format!("r{i}"), 30.0)));
        if s.show_late {
            vp = vp.child(button("late", 30.0).focus_ring(2.0, 2.0, Color::WHITE));
        }
        if s.show_scoped {
            vp = vp.child(col().key("row-b").child(button("cell", 30.0)));
        }
        let _ = s.tick;
        vp
    }

    // Waits across multiple commits, then focuses and reveals on the frame the element mounts.
    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus_when_shown_and_reveal("late", false));
    rt.frame(0.0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);

    rt.update(|s, _| s.show_late = true);
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "late");
    assert_inside_y("late", rect, rect_of(&rt, "vp"), 0.0);

    // Already-shown element focuses and reveals immediately, matching Tx::focus_and_reveal.
    rt.update(|_, tx| tx.focus_when_shown_and_reveal("r0", true));
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "r0");
    assert_inside_y("r0", rect, rect_of(&rt, "vp"), 10.0);

    // Scoped variant waits for the matching ancestor scope instead of hitting an earlier sibling.
    rt.update(|_, tx| tx.focus_when_shown_in_and_reveal("row-b", "cell", true));
    rt.frame(0.0);
    assert_eq!(focused_of(&rt).0, "r0");
    rt.update(|s, _| s.show_scoped = true);
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "cell");
    assert_inside_y("row-b/cell", rect, rect_of(&rt, "vp"), 0.0);
    assert!(rt.scroll_offset_f64("vp").unwrap().1 > 150.0);

    // Plain Tx::focus_when_shown keeps its non-scrolling behavior.
    let mut plain = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    plain.frame(0.0);
    plain.update(|_, tx| tx.focus_when_shown("late", false));
    plain.frame(0.0);
    plain.update(|s, _| s.show_late = true);
    plain.frame(0.0);
    assert_eq!(focused_of(&plain).0, "late");
    assert_eq!(plain.scroll_offset_f64("vp").unwrap().1, 0.0);
}

#[test]
fn tx_focus_when_shown_and_reveal_dropped_requests_do_not_scroll() {
    fn view(show_late: &bool, _: &mut Cx<bool>) -> El {
        let vp = col()
            .key("vp")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .children((0..8).map(|i| button(format!("r{i}"), 30.0)));
        if *show_late { vp.child(button("late", 30.0)) } else { vp }
    }

    let check_dropped = |label: &str, cancel: fn(&mut Runtime<bool>)| {
        let mut rt = Runtime::new(false, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus_when_shown_and_reveal("late", true));
        rt.frame(0.0);
        cancel(&mut rt);
        rt.frame(0.0);
        rt.update(|show, _| *show = true);
        rt.frame(0.0);
        let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        assert_ne!(focused.as_deref(), Some("late"), "{label}: dropped request should not focus");
        assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0, "{label}: dropped request should not scroll");
    };

    check_dropped("key", |rt| rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() }));
    check_dropped("pointer", |rt| {
        rt.pointer_down(10.0, 10.0);
        rt.pointer_up(10.0, 10.0);
    });
    check_dropped("other focus", |rt| rt.update(|_, tx| tx.focus("r0", false)));
}

#[test]
fn tx_focus_when_shown_and_reveal_respects_popover_and_caret_reveal() {
    fn pop_view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut doc = col()
            .key("doc")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 60.0))
            .child(button("trigger", 30.0));
        if *open {
            let pop_list = col()
                .key("pop_list")
                .size(150.0, 60.0)
                .scroll(SCROLL)
                .children((0..6).map(|i| button(format!("p{i}"), 30.0).no_focus_ring()));
            doc = doc.child(
                col()
                    .key("pop")
                    .anchored("trigger", Side::Bottom, Align::Start, 4.0)
                    .child(pop_list),
            );
        }
        col().size(200.0, 300.0).child(doc.child(el().size(200.0, 300.0)))
    }

    let mut prt = Runtime::new(false, pop_view, (200.0, 300.0), Env::new(true, 1.0));
    prt.frame(0.0);
    prt.update(|_, tx| tx.focus_when_shown_and_reveal("p5", true));
    prt.frame(0.0);
    prt.update(|open, _| *open = true);
    prt.frame(0.0);
    let (key, rect) = focused_of(&prt);
    assert_eq!(key, "p5");
    assert_eq!(prt.scroll_offset_f64("doc").unwrap().1, 0.0);
    assert_inside_y("p5", rect, rect_of(&prt, "pop_list"), 0.0);

    struct CaretState {
        show: bool,
        edit: TextEdit,
    }
    fn caret_view(s: &CaretState, cx: &mut Cx<CaretState>) -> El {
        cx.reduced_motion(true);
        let vp = col().key("vp").size(300.0, 160.0).scroll(SCROLL);
        if s.show {
            vp.child(
                text_input(&s.edit, TextStyle::new(13.0, 400.0).lh(20.0))
                    .key("field")
                    .label("Notes")
                    .w_full()
                    .on_edit(|s: &mut CaretState| &mut s.edit)
                    .reveal_caret_on_focus(true),
            )
        } else {
            vp
        }
    }

    let text = (0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    let mut crt = Runtime::new(
        CaretState { show: false, edit: TextEdit::new(text) },
        caret_view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    crt.frame(0.0);
    crt.update(|_, tx| tx.focus_when_shown_and_reveal("field", true));
    crt.frame(1.0 / 120.0);
    crt.update(|s, _| s.show = true);
    crt.frame(1.0 / 120.0);
    assert_eq!(focused_of(&crt).0, "field");
    assert!(crt.scroll_offset_f64("vp").unwrap().1 > 500.0);
}
