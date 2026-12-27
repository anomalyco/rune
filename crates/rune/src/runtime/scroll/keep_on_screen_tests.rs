#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{col, el};

#[derive(Clone, Copy, Default)]
struct BannerState {
    banner: bool,
    fixed_vp_height: bool,
    anchor: bool,
    stick_bottom: bool,
}

fn banner_view(s: &BannerState, _: &mut Cx<BannerState>) -> El {
    let mut list = col().key("list").w_full();
    for i in 0..30 {
        list = list.child(el().key(format!("row-{i}")).w_full().h(30.0));
    }
    let vp_h = if s.fixed_vp_height || !s.banner { 300.0 } else { 260.0 };
    let mut vp = col()
        .key("scroll")
        .w_full()
        .h(vp_h)
        .scroll(ScrollSpec { stick_bottom: s.stick_bottom })
        .child(list);
    if s.anchor {
        vp = vp.scroll_anchor();
    }
    let mut root = col().key("root").size(300.0, 340.0);
    if s.banner {
        root = root.child(el().key("banner").w_full().h(40.0));
    }
    root.child(vp)
}

fn scroll_offset(rt: &Runtime<BannerState>) -> f64 {
    let id = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("scroll"))
        .unwrap()
        .id;
    rt.scroll.scrolls[&id].offset
}

fn row_top(rt: &Runtime<BannerState>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap()
        .rect[1]
}

#[test]
fn keep_on_screen_holds_window_y_when_banner_shows_and_hides() {
    let mut rt = Runtime::new(BannerState::default(), banner_view, (300.0, 340.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("scroll", 200.0);
    });
    rt.frame(1.0 / 120.0);
    let before = row_top(&rt, "row-9");
    assert!((before - 70.0).abs() < 0.5, "expected row-9 at y=70, got {before}");

    // Showing a 40 pt banner shifts the viewport top down by 40 pt; offset grows by 40 pt.
    rt.update(|s, tx| {
        tx.instant();
        s.banner = true;
        tx.keep_on_screen("row-9");
    });
    rt.frame(1.0 / 120.0);
    assert!((scroll_offset(&rt) - 240.0).abs() < 0.5, "offset={}", scroll_offset(&rt));
    assert!((row_top(&rt, "row-9") - before).abs() < 0.5, "y={}", row_top(&rt, "row-9"));

    // Removing the banner again restores the offset and keeps row-9 at the same window y.
    rt.update(|s, tx| {
        tx.instant();
        s.banner = false;
        tx.keep_on_screen("row-9");
    });
    rt.frame(1.0 / 120.0);
    assert!((scroll_offset(&rt) - 200.0).abs() < 0.5, "offset={}", scroll_offset(&rt));
    assert!((row_top(&rt, "row-9") - before).abs() < 0.5, "y={}", row_top(&rt, "row-9"));
}

#[test]
fn keep_on_screen_clamps_to_new_viewport_top_and_content_bounds() {
    let mut rt = Runtime::new(BannerState::default(), banner_view, (300.0, 340.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("scroll", 200.0);
    });
    rt.frame(1.0 / 120.0);
    // row-7 is at layout y=210, so window y=10 (covered once the 40 pt banner appears).
    rt.update(|s, tx| {
        tx.instant();
        s.banner = true;
        tx.keep_on_screen("row-7");
    });
    rt.frame(1.0 / 120.0);
    assert!((row_top(&rt, "row-7") - 40.0).abs() < 0.5, "y={}", row_top(&rt, "row-7"));
    assert!((scroll_offset(&rt) - 210.0).abs() < 0.5, "offset={}", scroll_offset(&rt));

    // Removing the banner when offset < 40 clamps the offset at 0.
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("scroll", 20.0);
    });
    rt.frame(1.0 / 120.0);
    rt.update(|s, tx| {
        tx.instant();
        s.banner = false;
        tx.keep_on_screen("row-3");
    });
    rt.frame(1.0 / 120.0);
    assert!(scroll_offset(&rt).abs() < 0.5, "offset={}", scroll_offset(&rt));

    // Shifting a fixed-height viewport down while already at max offset stays clamped to max (600).
    let mut rt_max = Runtime::new(
        BannerState { fixed_vp_height: true, ..Default::default() },
        banner_view,
        (300.0, 340.0),
        Env::default(),
    );
    rt_max.frame(0.0);
    rt_max.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("scroll", 600.0);
    });
    rt_max.frame(1.0 / 120.0);
    rt_max.update(|s, tx| {
        tx.instant();
        s.banner = true;
        tx.keep_on_screen("row-25");
    });
    rt_max.frame(1.0 / 120.0);
    assert!((scroll_offset(&rt_max) - 600.0).abs() < 0.5, "offset={}", scroll_offset(&rt_max));
}

#[test]
fn scroll_anchor_stays_viewport_relative_when_viewport_top_moves() {
    let mut rt = Runtime::new(
        BannerState { anchor: true, ..Default::default() },
        banner_view,
        (300.0, 340.0),
        Env::default(),
    );
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_y("scroll", 200.0);
    });
    rt.frame(1.0 / 120.0);
    rt.update(|s, tx| {
        tx.instant();
        s.banner = true;
    });
    rt.frame(1.0 / 120.0);
    assert!((scroll_offset(&rt) - 200.0).abs() < 0.5, "offset={}", scroll_offset(&rt));
    assert!((row_top(&rt, "row-9") - 110.0).abs() < 0.5, "y={}", row_top(&rt, "row-9"));
}
