use rune::{
    Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, col, el, row,
};

const SCROLL: ScrollSpec = ScrollSpec {
    stick_bottom: false,
};

#[derive(Clone, Copy)]
enum Override {
    ShelfX(f32),
    StopShelf,
    ShelfScopedReveal,
    ShelfFlingX,
    PageY(f32),
    Both(f32, f32),
}

fn card(key: impl Into<String>, w: f32, h: f32) -> El {
    let key = key.into();
    el().key(key.clone())
        .label(key)
        .size(w, h)
        .focusable(true)
        .no_focus_ring()
        .role("button")
}

fn press_tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent {
        key: Key::Tab,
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

fn assert_inside_x(label: &str, child: [f32; 4], container: [f32; 4]) {
    assert!(
        child[0] >= container[0] - 0.5
            && child[0] + child[2] <= container[0] + container[2] + 0.5,
        "{label} at {child:?} is not horizontally inside {container:?}",
    );
}

fn assert_inside_y(label: &str, child: [f32; 4], container: [f32; 4]) {
    assert!(
        child[1] >= container[1] - 0.5
            && child[1] + child[3] <= container[1] + container[3] + 0.5,
        "{label} at {child:?} is not vertically inside {container:?}",
    );
}

fn shelf_page_view(mode: &Override, cx: &mut Cx<Override>) -> El {
    cx.reduced_motion(true);
    let mode = *mode;
    let target = card("target", 50.0, 30.0).on_focus_change(move |_: &mut Override, focused, tx| {
        if !focused {
            return;
        }
        match mode {
            Override::ShelfX(x) => tx.scroll_to_x("shelf", x),
            Override::StopShelf => tx.stop_scroll("shelf"),
            Override::ShelfScopedReveal => tx.scroll_into_view_in("shelf", "lead"),
            Override::ShelfFlingX => tx.fling("shelf", [400.0, 0.0]),
            Override::PageY(y) => tx.scroll_to_y("page", y),
            Override::Both(x, y) => {
                tx.scroll_to_x("shelf", x);
                tx.scroll_to_y("page", y);
            }
        }
    });
    let shelf = row()
        .key("shelf")
        .size(120.0, 40.0)
        .scroll_x()
        .child(el().key("lead").size(50.0, 30.0))
        .child(el().size(150.0, 30.0))
        .child(target)
        .child(el().size(100.0, 30.0));
    col()
        .key("page")
        .size(200.0, 100.0)
        .scroll(SCROLL)
        .child(card("top", 120.0, 30.0))
        .child(el().size(200.0, 180.0))
        .child(shelf)
        .child(el().size(200.0, 80.0))
}

#[test]
fn tab_horizontal_shelf_scroll_still_reveals_page_vertically() {
    for (mode, expected_x) in [
        (Override::ShelfX(15.0), 15.0),
        (Override::StopShelf, 0.0),
        (Override::ShelfScopedReveal, 0.0),
    ] {
        let mut rt = Runtime::new(mode, shelf_page_view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("top", true));
        rt.frame(0.0);
        press_tab(&mut rt);

        let (key, rect) = focused_of(&rt);
        assert_eq!(key, "target");
        assert!(
            (rt.scroll_offset_f64("shelf").unwrap().0 - expected_x).abs() < 0.5,
            "shelf x = {}, want {expected_x}",
            rt.scroll_offset_f64("shelf").unwrap().0,
        );
        assert_inside_y("target", rect, rect_of(&rt, "page"));
    }

    // A horizontal fling on the shelf also leaves the vertical page reveal intact.
    let mut rt = Runtime::new(
        Override::ShelfFlingX,
        shelf_page_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("top", true));
    rt.frame(0.0);
    press_tab(&mut rt);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert_inside_y("target", rect, rect_of(&rt, "page"));
}

#[test]
fn tab_vertical_page_scroll_still_reveals_shelf_horizontally() {
    let mut rt = Runtime::new(
        Override::PageY(12.0),
        shelf_page_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("top", true));
    rt.frame(0.0);
    press_tab(&mut rt);

    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert!((rt.scroll_offset_f64("page").unwrap().1 - 12.0).abs() < 0.5);
    assert_inside_x("target", rect, rect_of(&rt, "shelf"));
}

#[test]
fn tab_both_axes_override_skips_both_reveals() {
    let mut rt = Runtime::new(
        Override::Both(15.0, 12.0),
        shelf_page_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("top", true));
    rt.frame(0.0);
    press_tab(&mut rt);

    assert_eq!(focused_of(&rt).0, "target");
    assert!((rt.scroll_offset_f64("shelf").unwrap().0 - 15.0).abs() < 0.5);
    assert!((rt.scroll_offset_f64("page").unwrap().1 - 12.0).abs() < 0.5);
}

#[test]
fn tx_focus_and_reveal_yields_per_axis_across_nested_and_xy_viewports() {
    // Same-handler horizontal scroll on a shelf still reveals inner and outer vertical viewports.
    fn nested_view(_: &(), _: &mut Cx<()>) -> El {
        let shelf = row()
            .key("shelf")
            .size(120.0, 40.0)
            .scroll_x()
            .child(el().size(200.0, 30.0))
            .child(card("target", 50.0, 30.0));
        let inner_y = col()
            .key("inner_y")
            .size(200.0, 60.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 120.0))
            .child(shelf);
        col()
            .key("outer_y")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().size(200.0, 150.0))
            .child(inner_y)
    }

    let mut rt = Runtime::new((), nested_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_x("shelf", 20.0);
        tx.focus_and_reveal("target", true);
    });
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert!((rt.scroll_offset_f64("shelf").unwrap().0 - 20.0).abs() < 0.5);
    assert_inside_y("target", rect, rect_of(&rt, "inner_y"));
    assert_inside_y("target", rect, rect_of(&rt, "outer_y"));

    // Callback-driven horizontal scroll during `Tx::focus_and_reveal` also yields only on X.
    let mut crt = Runtime::new(
        Override::ShelfX(18.0),
        shelf_page_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    crt.frame(0.0);
    crt.update(|_, tx| tx.focus_and_reveal("target", true));
    crt.frame(0.0);
    // Focus reveal skipped X immediately while the callback's `scroll_to_x` waits in `pending`,
    // and still scrolled the page vertically on the focusing frame.
    let (key, rect) = focused_of(&crt);
    assert_eq!(key, "target");
    let shelf_x1 = crt.scroll_offset_f64("shelf").unwrap().0;
    assert!(shelf_x1.abs() < 0.5, "frame 1 shelf x = {shelf_x1}, want 0.0");
    assert_inside_y("target", rect, rect_of(&crt, "page"));
    crt.frame(0.0);
    let shelf_x2 = crt.scroll_offset_f64("shelf").unwrap().0;
    assert!((shelf_x2 - 18.0).abs() < 0.5, "frame 2 shelf x = {shelf_x2}, want 18.0");
    assert_inside_y("target", focused_of(&crt).1, rect_of(&crt, "page"));

    // Two-axis `scroll_xy` viewport: overriding X still reveals Y, and overriding Y still reveals X.
    fn xy_view(_: &(), _: &mut Cx<()>) -> El {
        let content = col()
            .size(400.0, 400.0)
            .child(el().size(400.0, 220.0))
            .child(row().child(el().size(220.0, 30.0)).child(card("cell", 50.0, 30.0)));
        col().key("board").size(120.0, 100.0).scroll_xy().child(content)
    }

    let mut xrt = Runtime::new((), xy_view, (120.0, 100.0), Env::new(true, 1.0));
    xrt.frame(0.0);
    xrt.update(|_, tx| {
        tx.scroll_to_x("board", 10.0);
        tx.focus_and_reveal("cell", true);
    });
    xrt.frame(0.0);
    let (key, rect) = focused_of(&xrt);
    assert_eq!(key, "cell");
    assert!((xrt.scroll_offset_f64("board").unwrap().0 - 10.0).abs() < 0.5);
    assert_inside_y("cell", rect, rect_of(&xrt, "board"));

    let mut yrt = Runtime::new((), xy_view, (120.0, 100.0), Env::new(true, 1.0));
    yrt.frame(0.0);
    yrt.update(|_, tx| {
        tx.scroll_to_y("board", 14.0);
        tx.focus_and_reveal("cell", true);
    });
    yrt.frame(0.0);
    let (key, rect) = focused_of(&yrt);
    assert_eq!(key, "cell");
    assert!((yrt.scroll_offset_f64("board").unwrap().1 - 14.0).abs() < 0.5);
    assert_inside_x("cell", rect, rect_of(&yrt, "board"));
}

#[test]
fn tab_outer_scroll_into_view_in_key_preview_still_reveals_inner_rows() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.reduced_motion(true);
        let inner = col()
            .key("inner")
            .size(200.0, 70.0)
            .scroll(SCROLL)
            .on_key_preview(|_: &mut (), _, tx| {
                tx.scroll_into_view_in("outer", "inner");
                false
            })
            .children((0..20).map(|i| card(format!("row-{i}"), 200.0, 28.0)));
        col()
            .key("outer")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(el().key("header").size(200.0, 60.0))
            .child(inner)
            .child(el().size(200.0, 80.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("row-0", true));
    rt.frame(0.0);
    for i in 1..20 {
        press_tab(&mut rt);
        let (key, rect) = focused_of(&rt);
        assert_eq!(key, format!("row-{i}"));
        let inner = rect_of(&rt, "inner");
        let outer = rect_of(&rt, "outer");
        assert_inside_y(&key, rect, inner);
        assert_inside_y("inner", inner, outer);
    }
}

#[test]
fn nested_vertical_overrides_are_scoped_per_viewport() {
    #[derive(Clone, Copy)]
    enum NestedY {
        None,
        OuterY(f32),
        StopOuter,
        OuterRevealOnFocusWithin,
        InnerY(f32),
        Both(f32, f32),
    }

    fn view(mode: &NestedY, cx: &mut Cx<NestedY>) -> El {
        cx.reduced_motion(true);
        let mode = *mode;
        let target = card("target", 160.0, 30.0).on_focus_change(move |_: &mut NestedY, focused, tx| {
            if !focused {
                return;
            }
            match mode {
                NestedY::None | NestedY::OuterRevealOnFocusWithin => {}
                NestedY::OuterY(y) => tx.scroll_to_y("outer", y),
                NestedY::StopOuter => tx.stop_scroll("outer"),
                NestedY::InnerY(y) => tx.scroll_to_y("inner", y),
                NestedY::Both(outer_y, inner_y) => {
                    tx.scroll_to_y("outer", outer_y);
                    tx.scroll_to_y("inner", inner_y);
                }
            }
        });
        let inner = col()
            .key("inner")
            .size(200.0, 60.0)
            .scroll(SCROLL)
            .on_focus_within_change(move |_: &mut NestedY, within, tx| {
                if within && matches!(mode, NestedY::OuterRevealOnFocusWithin) {
                    tx.scroll_into_view_in("outer", "inner");
                }
            })
            .child(el().size(200.0, 120.0))
            .child(target)
            .child(el().size(200.0, 80.0));
        col()
            .key("outer")
            .size(200.0, 100.0)
            .scroll(SCROLL)
            .child(card("top", 160.0, 30.0))
            .child(el().size(200.0, 120.0))
            .child(inner)
            .child(el().size(200.0, 200.0))
    }

    // Outer scroll or stop on Tab yields only on `outer`; `inner` still reveals `target`.
    for (mode, expected_outer) in [(NestedY::OuterY(12.0), 12.0), (NestedY::StopOuter, 0.0)] {
        let mut rt = Runtime::new(mode, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("top", true));
        rt.frame(0.0);
        press_tab(&mut rt);

        let (key, rect) = focused_of(&rt);
        assert_eq!(key, "target");
        assert!((rt.scroll_offset_f64("outer").unwrap().1 - expected_outer).abs() < 0.5);
        assert_inside_y("target", rect, rect_of(&rt, "inner"));
    }

    // `on_focus_within_change` revealing `inner` inside `outer` still reveals `target` in `inner`.
    let mut rt = Runtime::new(
        NestedY::OuterRevealOnFocusWithin,
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("top", true));
    rt.frame(0.0);
    press_tab(&mut rt);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert_inside_y("target", rect, rect_of(&rt, "inner"));
    assert_inside_y("inner", rect_of(&rt, "inner"), rect_of(&rt, "outer"));

    // Inner scroll on Tab yields only on `inner`; `outer` still brings `inner` into view without
    // overshooting toward the clipped `target`.
    let mut rt = Runtime::new(NestedY::InnerY(12.0), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("top", true));
    rt.frame(0.0);
    press_tab(&mut rt);
    assert_eq!(focused_of(&rt).0, "target");
    assert!((rt.scroll_offset_f64("inner").unwrap().1 - 12.0).abs() < 0.5);
    assert_inside_y("inner", rect_of(&rt, "inner"), rect_of(&rt, "outer"));

    // Overriding both nested vertical viewports preserves both handler offsets.
    let mut rt = Runtime::new(
        NestedY::Both(12.0, 15.0),
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("top", true));
    rt.frame(0.0);
    press_tab(&mut rt);
    assert_eq!(focused_of(&rt).0, "target");
    assert!((rt.scroll_offset_f64("outer").unwrap().1 - 12.0).abs() < 0.5);
    assert!((rt.scroll_offset_f64("inner").unwrap().1 - 15.0).abs() < 0.5);

    // Same-handler `Tx::focus_and_reveal` also yields per viewport in both directions.
    let mut rt = Runtime::new(NestedY::None, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_y("outer", 14.0);
        tx.focus_and_reveal("target", true);
    });
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert!((rt.scroll_offset_f64("outer").unwrap().1 - 14.0).abs() < 0.5);
    assert_inside_y("target", rect, rect_of(&rt, "inner"));

    let mut rt = Runtime::new(NestedY::None, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_y("inner", 100.0);
        tx.focus_and_reveal("target", true);
    });
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert!((rt.scroll_offset_f64("inner").unwrap().1 - 100.0).abs() < 0.5);
    assert_inside_y("inner", rect_of(&rt, "inner"), rect_of(&rt, "outer"));
    assert_inside_y("target", rect, rect_of(&rt, "outer"));
}

#[test]
fn nested_horizontal_overrides_are_scoped_per_viewport() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.reduced_motion(true);
        let inner = row()
            .key("inner_x")
            .size(80.0, 40.0)
            .scroll_x()
            .child(el().size(140.0, 30.0))
            .child(card("target", 40.0, 30.0))
            .child(el().size(80.0, 30.0));
        row()
            .key("outer_x")
            .size(120.0, 40.0)
            .scroll_x()
            .child(el().size(160.0, 40.0))
            .child(inner)
            .child(el().size(200.0, 40.0))
    }

    let mut rt = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_x("outer_x", 10.0);
        tx.focus_and_reveal("target", true);
    });
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert!((rt.scroll_offset_f64("outer_x").unwrap().0 - 10.0).abs() < 0.5);
    assert_inside_x("target", rect, rect_of(&rt, "inner_x"));

    let mut rt = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_x("inner_x", 110.0);
        tx.focus_and_reveal("target", true);
    });
    rt.frame(0.0);
    let (key, rect) = focused_of(&rt);
    assert_eq!(key, "target");
    assert!((rt.scroll_offset_f64("inner_x").unwrap().0 - 110.0).abs() < 0.5);
    assert_inside_x("inner_x", rect_of(&rt, "inner_x"), rect_of(&rt, "outer_x"));
    assert_inside_x("target", rect, rect_of(&rt, "outer_x"));
}
