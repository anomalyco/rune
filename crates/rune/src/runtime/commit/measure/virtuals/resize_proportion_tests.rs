use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSource, ScrollSpec, col, el, row};

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> Option<&'a crate::runtime::Node> {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key))
}

fn target_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).map(|i| rt.node_target(i))
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = node_by_key(rt, key).expect("scroll viewport");
    rt.scroll.scrolls.get(&n.id).map_or(0.0, |s| s.offset)
}

fn scroll_max<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = node_by_key(rt, key).expect("scroll viewport");
    rt.scroll.scrolls.get(&n.id).map_or(0.0, |s| s.max)
}

fn scroll_x_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = node_by_key(rt, key).expect("scroll viewport");
    rt.scroll.scrolls.get(&n.id).map_or(0.0, |s| s.x.offset)
}

fn mounted_rows<S: 'static>(rt: &Runtime<S>, prefix: &str) -> Vec<(String, f32, f32)> {
    let mut rows: Vec<_> = rt
        .tree
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let k = n.key.as_deref()?;
            let y = rt.node_target(i)[1];
            k.starts_with(prefix).then(|| (k.to_owned(), y, y + rt.geom().h(n)))
        })
        .collect();
    rows.sort_by(|a, b| a.1.total_cmp(&b.1));
    rows
}

/// Asserts that mounted rows under `prefix` cover every vertical point inside `[offset, offset + vp_h]`
/// (modulo inter-row `gap`) so frame 0 paints zero blank regions.
fn assert_viewport_covered<S: 'static>(
    rt: &Runtime<S>,
    scroll_key: &str,
    row_prefix: &str,
    gap: f32,
) {
    let vp = node_by_key(rt, scroll_key).expect("scroll viewport");
    let vp_top = target_by_key(rt, scroll_key).unwrap()[1];
    let vp_h = rt.geom().h(vp);
    let off = scroll_offset(rt, scroll_key) as f32;
    let view_lo = vp_top + off;
    let view_hi = view_lo + vp_h;
    let rows = mounted_rows(rt, row_prefix);
    assert!(!rows.is_empty(), "expected mounted rows covering [{view_lo}, {view_hi}]");
    let mut cursor = view_lo;
    for &(_, top, bot) in &rows {
        if bot <= cursor {
            continue;
        }
        assert!(
            top <= cursor + gap + 0.5,
            "blank gap in viewport [{view_lo}, {view_hi}]: uncovered [{cursor}, {top}], mounted={rows:?}",
        );
        cursor = cursor.max(bot);
        if cursor >= view_hi - 0.5 {
            break;
        }
    }
    assert!(
        cursor >= view_hi - gap - 0.5,
        "blank tail in viewport [{view_lo}, {view_hi}]: covered only up to {cursor}, mounted={rows:?}",
    );
}

fn expected_total(heights: &[f32], gap: f32) -> f32 {
    let sum: f32 = heights.iter().sum();
    sum + heights.len().saturating_sub(1) as f32 * gap
}

#[test]
fn width_double_and_shrink_preserve_proportion_on_frame_zero_with_zero_idle_commits() {
    for no_anchor in [false, true] {
        struct Deck {
            count: usize,
            no_anchor: bool,
            visible: Option<Range<usize>>,
        }
        const GAP: f32 = 10.0;
        let slide_h = |w: f32| w * 0.5;

        fn view(s: &Deck, cx: &mut Cx<Deck>) -> El {
            let (win_w, _) = cx.window_size();
            let h = win_w * 0.5;
            let mut vp = col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec::default())
                .scroll_resize_proportion(true);
            if s.no_anchor {
                vp = vp.no_scroll_anchor();
            }
            vp.child(
                col()
                    .key("slides")
                    .w_full()
                    .gap(GAP)
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        s.count,
                        400.0,
                        |_: &Deck, i| Cow::Owned(format!("s{i}")),
                        move |_: &Deck, _| el().w_full().h(h),
                    )
                    .virtual_row_heights(move |_: &Deck, _| h)
                    .on_visible_rows(|s: &mut Deck, r| {
                        s.visible = Some(r);
                        false
                    }),
            )
        }

        let mut rt = Runtime::new(
            Deck { count: 50, no_anchor, visible: None },
            view,
            (800.0, 600.0),
            Env::default(),
        );
        rt.frame(0.0);
        let max_800 = f64::from(expected_total(&[slide_h(800.0); 50], GAP) - 600.0);
        assert!((scroll_max(&rt, "scroll") - max_800).abs() < 0.5);

        // Jump to exact 50% down the deck (around slide 24/25) and settle overscan.
        rt.update_if(|_, tx| {
            tx.scroll_to_instant("scroll", 0.0, (max_800 * 0.5) as f32);
            false
        });
        for _ in 0..8 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
        let ratio_before = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");
        assert!((ratio_before - 0.5).abs() < 1e-4, "no_anchor={no_anchor}: {ratio_before}");

        // Double viewport width 800 -> 1600 (doubles every slide's height 400 -> 800).
        let commits_before = rt.commit.commits;
        rt.set_viewport((1600.0, 600.0), 1.0);
        let needs_more = rt.frame(1.0 / 60.0);
        let max_1600 = f64::from(expected_total(&[slide_h(1600.0); 50], GAP) - 600.0);
        assert!((scroll_max(&rt, "scroll") - max_1600).abs() < 0.5);
        let off_1600 = scroll_offset(&rt, "scroll");
        let ratio_1600 = off_1600 / scroll_max(&rt, "scroll");
        assert!(
            (ratio_1600 - ratio_before).abs() < 1e-4,
            "no_anchor={no_anchor}: ratio after 2x resize was {ratio_1600} (off={off_1600}, max={max_1600}), expected {ratio_before}",
        );
        assert_eq!(rt.commit.commits, commits_before + 1, "no_anchor={no_anchor}: single commit on resize frame");
        assert!(node_by_key(&rt, "s24").is_some() || node_by_key(&rt, "s25").is_some(), "mid-deck slide mounted on frame 0");
        assert!(!rt.core().virtual_viewport_uncovered(), "viewport fully covered on frame 0");
        assert_viewport_covered(&rt, "scroll", "s", GAP);
        assert!(!needs_more, "no_anchor={no_anchor}: zero virtual fill frame needed after widen");

        let commits_after_widen = rt.commit.commits;
        for _ in 0..3 {
            assert!(!rt.frame(1.0 / 60.0), "idle frame stays idle after widen");
        }
        assert_eq!(rt.commit.commits, commits_after_widen, "no_anchor={no_anchor}: zero idle follow-up commits after widen");

        // Shrink 4x (1600 -> 400, slide height 800 -> 200) so overscan must mount many new rows at once.
        rt.set_viewport((400.0, 600.0), 1.0);
        let needs_more_shrink = rt.frame(1.0 / 60.0);
        let max_400 = f64::from(expected_total(&[slide_h(400.0); 50], GAP) - 600.0);
        assert!((scroll_max(&rt, "scroll") - max_400).abs() < 0.5);
        let ratio_400 = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");
        assert!(
            (ratio_400 - ratio_before).abs() < 1e-4,
            "no_anchor={no_anchor}: ratio after 4x shrink was {ratio_400}, expected {ratio_before}",
        );
        assert!(!rt.core().virtual_viewport_uncovered(), "viewport covered on shrink frame 0");
        assert_viewport_covered(&rt, "scroll", "s", GAP);
        assert!(!needs_more_shrink, "no_anchor={no_anchor}: full overscan mounted on shrink frame 0 without lazy fill");

        let commits_after_shrink = rt.commit.commits;
        for _ in 0..3 {
            assert!(!rt.frame(1.0 / 60.0), "idle frame stays idle after shrink");
        }
        assert_eq!(rt.commit.commits, commits_after_shrink, "no_anchor={no_anchor}: zero idle follow-up commits after shrink");

        // Round-trip back to 800x600.
        rt.set_viewport((800.0, 600.0), 1.0);
        assert!(!rt.frame(1.0 / 60.0));
        let ratio_back = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");
        assert!((ratio_back - ratio_before).abs() < 1e-4, "round-trip ratio drifted: {ratio_back}");
    }
}

#[test]
fn layout_size_with_toolbar_and_diagonal_resize_preserves_proportion_on_frame_zero() {
    struct Viewer {
        aspects: Vec<f32>,
    }
    const GAP: f32 = 8.0;
    const TOOLBAR_H: f32 = 40.0;

    fn view(s: &Viewer, cx: &mut Cx<Viewer>) -> El {
        let w = cx.layout_size("scroll").map_or(800.0, |[w, _]| w);
        col().w_full().h_full().children([
            el().key("toolbar").w_full().h(TOOLBAR_H),
            col()
                .key("scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .no_scroll_anchor()
                .scroll_resize_proportion(true)
                .child(
                    col()
                        .key("pages")
                        .w_full()
                        .gap(GAP)
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            s.aspects.len(),
                            500.0,
                            |_: &Viewer, i| Cow::Owned(format!("p{i}")),
                            move |s: &Viewer, i| el().w_full().h(w * s.aspects[i]),
                        )
                        .virtual_row_heights(move |s: &Viewer, i| w * s.aspects[i]),
                ),
        ])
    }

    let aspects: Vec<f32> = (0..40).map(|i| if i % 3 == 0 { 0.5 } else { 0.75 }).collect();
    let mut rt = Runtime::new(Viewer { aspects: aspects.clone() }, view, (800.0, 640.0), Env::default());
    rt.frame(0.0);
    let initial_max = scroll_max(&rt, "scroll");
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, (initial_max * 0.62) as f32);
        false
    });
    for _ in 0..8 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let ratio0 = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");

    // Diagonal resize (800x640 -> 1400x940); hits Relayout -> settle_layout_reads -> Rebuild in one commit.
    let commits0 = rt.commit.commits;
    rt.set_viewport((1400.0, 940.0), 1.0);
    let more = rt.frame(1.0 / 60.0);
    let heights_1400: Vec<f32> = aspects.iter().map(|a| 1400.0 * a).collect();
    let expected_max = f64::from(expected_total(&heights_1400, GAP) - (940.0 - TOOLBAR_H));
    assert!((scroll_max(&rt, "scroll") - expected_max).abs() < 1.0);
    let ratio1 = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");
    assert!((ratio1 - ratio0).abs() < 1e-4, "ratio1={ratio1}, ratio0={ratio0}");
    assert_eq!(rt.commit.commits, commits0 + 1);
    assert_viewport_covered(&rt, "scroll", "p", GAP);
    assert!(!more, "zero follow-up fill frames needed after layout_size diagonal resize");

    let commits1 = rt.commit.commits;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.commit.commits, commits1, "zero idle follow-up commits");
}

#[test]
fn responsive_sibling_header_converges_and_preserves_total_overflow_proportion() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        let (w, _) = cx.window_size();
        let header_h = if w >= 1200.0 { 40.0 } else { 320.0 };
        let slide_h = w * 0.4;
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec::default())
            .no_scroll_anchor()
            .scroll_resize_proportion(true)
            .children([
                el().key("banner").w_full().h(header_h),
                col()
                    .key("slides")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        40,
                        320.0,
                        |_: &(), i| Cow::Owned(format!("s{i}")),
                        move |_: &(), _| el().w_full().h(slide_h),
                    )
                    .virtual_row_heights(move |_: &(), _| slide_h),
            ])
    }

    let mut rt = Runtime::new((), view, (800.0, 500.0), Env::default());
    rt.frame(0.0);
    let max0 = scroll_max(&rt, "scroll");
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, (max0 * 0.5) as f32);
        false
    });
    for _ in 0..8 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let ratio0 = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");

    rt.set_viewport((1400.0, 500.0), 1.0);
    let more = rt.frame(1.0 / 60.0);
    let expected_max: f64 = 40.0 + 40.0 * (1400.0 * 0.4) - 500.0;
    assert!((scroll_max(&rt, "scroll") - expected_max).abs() < 0.5);
    let ratio1 = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");
    assert!((ratio1 - ratio0).abs() < 1e-4, "ratio1={ratio1}, ratio0={ratio0}");
    assert_viewport_covered(&rt, "scroll", "s", 0.0);
    assert!(!more);
}

#[test]
fn internal_split_pane_resize_and_explicit_size_preserve_proportion_without_window_resize() {
    struct Split {
        sidebar_w: f32,
    }
    fn view(s: &Split, cx: &mut Cx<Split>) -> El {
        let pane_w = cx.layout_size("scroll").map_or(1000.0 - s.sidebar_w, |[w, _]| w);
        let slide_h = pane_w * 0.5;
        row().w_full().h_full().children([
            el().key("sidebar").w(s.sidebar_w).h_full(),
            col()
                .key("scroll")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .scroll(ScrollSpec::default())
                .no_scroll_anchor()
                .scroll_resize_proportion(true)
                .child(
                    col()
                        .key("slides")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            30,
                            300.0,
                            |_: &Split, i| Cow::Owned(format!("s{i}")),
                            move |_: &Split, _| el().w_full().h(slide_h),
                        )
                        .virtual_row_heights(move |_: &Split, _| slide_h),
                ),
        ])
    }

    let mut rt = Runtime::new(Split { sidebar_w: 400.0 }, view, (1000.0, 500.0), Env::default());
    rt.frame(0.0);
    let max0 = scroll_max(&rt, "scroll");
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, (max0 * 0.4) as f32);
        false
    });
    for _ in 0..8 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let ratio0 = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");

    // Collapse sidebar (pane grows 600 -> 1000 while window stays 1000x500).
    // Commit::Instant snaps the sidebar layout/growth springs while keeping lands() == false
    // so resize_proportion still exercises its !rescaled full-overscan bypass.
    rt.update(|s, tx| {
        s.sidebar_w = 0.0;
        tx.instant();
    });
    let more = rt.frame(1.0 / 60.0);
    let ratio1 = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");
    assert!((ratio1 - ratio0).abs() < 1e-4, "split pane ratio1={ratio1}, ratio0={ratio0}");
    assert_viewport_covered(&rt, "scroll", "s", 0.0);
    assert!(!more);
}

#[test]
fn explicit_scroll_requests_win_while_other_viewports_and_scroll_x_do_not_suppress() {
    struct Dual {
        log: Rc<RefCell<Vec<(f64, ScrollSource)>>>,
    }
    fn view(s: &Dual, cx: &mut Cx<Dual>) -> El {
        let (w, _) = cx.window_size();
        let deck_w = w - 200.0;
        let slide_h = deck_w * 0.5;
        let log = s.log.clone();
        row().w_full().h_full().children([
            col()
                .key("sidebar")
                .w(200.0)
                .h_full()
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("nav")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            40,
                            40.0,
                            |_: &Dual, i| Cow::Owned(format!("nav{i}")),
                            |_: &Dual, _| el().w_full().h(40.0),
                        ),
                ),
            col()
                .key("deck")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .scroll(ScrollSpec::default())
                .scroll_xy()
                .no_scroll_anchor()
                .scroll_resize_proportion(true)
                .on_scroll_offset(move |pos| {
                    log.borrow_mut().push((f64::from(pos.offset[1]), pos.source));
                })
                .child(
                    col()
                        .key("slides")
                        .w(3000.0)
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            50,
                            400.0,
                            |_: &Dual, i| Cow::Owned(format!("s{i}")),
                            move |_: &Dual, _| el().w_full().h(slide_h),
                        )
                        .virtual_row_heights(move |_: &Dual, _| slide_h),
                ),
        ])
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(Dual { log: log.clone() }, view, (1000.0, 600.0), Env::default());
    rt.frame(0.0);
    let max0 = scroll_max(&rt, "deck");
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("deck", 0.0, (max0 * 0.5) as f32);
        false
    });
    for _ in 0..8 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    log.borrow_mut().clear();

    // Horizontal scroll_to_x on "deck" + scroll_into_view on "sidebar" must NOT suppress deck's vertical proportion!
    rt.set_viewport((1400.0, 600.0), 1.0);
    rt.update_if(|_, tx| {
        tx.scroll_to_x("deck", 120.0);
        tx.scroll_into_view("nav35");
        false
    });
    rt.frame(1.0 / 60.0);
    let ratio = scroll_offset(&rt, "deck") / scroll_max(&rt, "deck");
    assert!((ratio - 0.5).abs() < 1e-4, "unrelated scroll must not suppress proportion: {ratio}");
    assert!((scroll_x_offset(&rt, "deck") - 120.0).abs() < 0.5);
    assert_eq!(log.borrow().last().map(|&(_, src)| src), Some(ScrollSource::Programmatic));

    // Same-frame Tx::scroll_to_instant on "deck" wins over proportional resize.
    rt.set_viewport((1800.0, 600.0), 1.0);
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("deck", 0.0, 250.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!((scroll_offset(&rt, "deck") - 250.0).abs() < 0.5, "scroll_to_instant must win");

    // Move back to 50%, then same-frame Tx::scroll_into_view("s5") wins over proportional resize.
    let max_1800 = scroll_max(&rt, "deck");
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("deck", 0.0, (max_1800 * 0.5) as f32);
        false
    });
    rt.frame(1.0 / 60.0);
    rt.set_viewport((1000.0, 600.0), 1.0);
    rt.update_if(|_, tx| {
        tx.scroll_into_view("s5");
        false
    });
    rt.frame(1.0 / 60.0);
    let s5 = node_by_key(&rt, "s5").expect("s5 mounted after scroll_into_view");
    let off = scroll_offset(&rt, "deck") as f32;
    let s5_y = target_by_key(&rt, "s5").unwrap()[1];
    assert!(s5_y >= off - 0.5 && s5_y + rt.geom().h(s5) <= off + 600.5, "s5 visible");

    // Move back to 50%, then same-frame Tx::scroll_to_bottom_instant wins.
    let max_1000 = scroll_max(&rt, "deck");
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("deck", 0.0, (max_1000 * 0.5) as f32);
        false
    });
    rt.frame(1.0 / 60.0);
    rt.set_viewport((1600.0, 600.0), 1.0);
    rt.update_if(|_, tx| {
        tx.scroll_to_bottom_instant("deck");
        false
    });
    rt.frame(1.0 / 60.0);
    assert!((scroll_offset(&rt, "deck") - scroll_max(&rt, "deck")).abs() < 0.5, "scroll_to_bottom must win");

    // Move back to 50%, then same-frame Tx::scroll_key_to("s10", 40.0) wins.
    let max_1600 = scroll_max(&rt, "deck");
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("deck", 0.0, (max_1600 * 0.5) as f32);
        false
    });
    rt.frame(1.0 / 60.0);
    rt.set_viewport((1000.0, 600.0), 1.0);
    rt.update_if(|_, tx| {
        tx.scroll_key_to("s10", 40.0);
        false
    });
    rt.frame(1.0 / 60.0);
    let s10_expected: f64 = 10.0 * (800.0 * 0.5) - 40.0;
    assert!(
        (scroll_offset(&rt, "deck") - s10_expected).abs() < 1.0,
        "scroll_key_to must win: got {}, expected {s10_expected}",
        scroll_offset(&rt, "deck"),
    );
}

#[test]
fn yields_to_touch_scroll_sticky_bottom_scroll_anchor_and_disabled_default() {
    struct Cfg {
        enable: bool,
        stick: bool,
        anchor: bool,
        with_heights: bool,
    }
    fn view(c: &Cfg, cx: &mut Cx<Cfg>) -> El {
        let (w, _) = cx.window_size();
        let h = w * 0.5;
        let mut vp = col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: c.stick });
        if c.anchor {
            vp = vp.scroll_anchor();
        } else {
            vp = vp.no_scroll_anchor();
        }
        if c.enable {
            vp = vp.scroll_resize_proportion(true);
        }
        let mut list = col()
            .key("slides")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                50,
                400.0,
                |_: &Cfg, i| Cow::Owned(format!("s{i}")),
                move |_: &Cfg, _| el().w_full().h(h),
            );
        if c.with_heights {
            list = list.virtual_row_heights(move |_: &Cfg, _| h);
        }
        vp.child(list)
    }

    // 1. Default (disabled) with no_scroll_anchor keeps old absolute pixel offset.
    let mut rt = Runtime::new(
        Cfg { enable: false, stick: false, anchor: false, with_heights: true },
        view,
        (800.0, 600.0),
        Env::default(),
    );
    rt.frame(0.0);
    let off0 = scroll_max(&rt, "scroll") * 0.5;
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroll", 0.0, off0 as f32); false });
    rt.frame(1.0 / 60.0);
    rt.set_viewport((1600.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert!((scroll_offset(&rt, "scroll") - off0).abs() < 0.5, "default off must not rescale");

    // 2. stick_bottom ignores scroll_resize_proportion.
    let mut rt_stick = Runtime::new(
        Cfg { enable: true, stick: true, anchor: false, with_heights: true },
        view,
        (800.0, 600.0),
        Env::default(),
    );
    rt_stick.frame(0.0);
    rt_stick.update_if(|_, tx| { tx.scroll_to_instant("scroll", 0.0, off0 as f32); false });
    rt_stick.frame(1.0 / 60.0);
    rt_stick.set_viewport((1600.0, 600.0), 1.0);
    rt_stick.frame(1.0 / 60.0);
    assert!((scroll_offset(&rt_stick, "scroll") - off0).abs() < 0.5, "stick_bottom must not rescale");

    // 3. Explicit El::scroll_anchor ignores scroll_resize_proportion.
    let mut rt_anchor = Runtime::new(
        Cfg { enable: true, stick: false, anchor: true, with_heights: true },
        view,
        (800.0, 600.0),
        Env::default(),
    );
    rt_anchor.frame(0.0);
    rt_anchor.update_if(|_, tx| { tx.scroll_to_instant("scroll", 0.0, off0 as f32); false });
    rt_anchor.frame(1.0 / 60.0);
    let ratio_anchor_target: f64 = 0.5 * (50.0 * 800.0 - 600.0);
    rt_anchor.set_viewport((1600.0, 600.0), 1.0);
    rt_anchor.frame(1.0 / 60.0);
    // Anchor holds row 24 top (19_200 + 100 = 19_300), NOT proportional 19_700.
    assert!(
        (scroll_offset(&rt_anchor, "scroll") - ratio_anchor_target).abs() > 100.0,
        "scroll_anchor must keep anchor instead of scaling proportionally: {}",
        scroll_offset(&rt_anchor, "scroll"),
    );

    // 4. Without virtual_row_heights, does not rescale against estimates.
    let mut rt_no_h = Runtime::new(
        Cfg { enable: true, stick: false, anchor: false, with_heights: false },
        view,
        (800.0, 600.0),
        Env::default(),
    );
    rt_no_h.frame(0.0);
    rt_no_h.update_if(|_, tx| { tx.scroll_to_instant("scroll", 0.0, 5000.0); false });
    rt_no_h.frame(1.0 / 60.0);
    rt_no_h.set_viewport((1600.0, 600.0), 1.0);
    rt_no_h.frame(1.0 / 60.0);
    assert!((scroll_offset(&rt_no_h, "scroll") - 5000.0).abs() < 0.5, "without virtual_row_heights must not rescale");

    // 5. Active touch drag yields cleanly.
    let mut rt_touch = Runtime::new(
        Cfg { enable: true, stick: false, anchor: false, with_heights: true },
        view,
        (800.0, 600.0),
        Env::default(),
    );
    rt_touch.frame(0.0);
    rt_touch.update_if(|_, tx| { tx.scroll_to_instant("scroll", 0.0, off0 as f32); false });
    rt_touch.frame(1.0 / 60.0);
    let sid = node_by_key(&rt_touch, "scroll").unwrap().id;
    let started = rt_touch.touch_scroll_start(200.0, 200.0);
    assert_eq!(rt_touch.touch_scroll_pan(200.0, 200.0, false, started), (Some(sid), false));
    rt_touch.touch_scroll_move(sid, -20.0);
    let touched_off = scroll_offset(&rt_touch, "scroll");
    rt_touch.set_viewport((1600.0, 600.0), 1.0);
    rt_touch.frame(1.0 / 60.0);
    assert!(
        (scroll_offset(&rt_touch, "scroll") - touched_off).abs() < 0.5,
        "active touch scroll must yield: got {}, expected {touched_off}",
        scroll_offset(&rt_touch, "scroll"),
    );
    rt_touch.touch_scroll_end(Some(sid), 0.0);
}

#[test]
fn boundary_positions_zero_max_and_fixed_viewport_inside_resizing_window() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        let (w, _) = cx.window_size();
        let h = w * 0.5;
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec::default())
            .no_scroll_anchor()
            .scroll_resize_proportion(true)
            .child(
                col()
                    .key("slides")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        10,
                        100.0,
                        |_: &(), i| Cow::Owned(format!("s{i}")),
                        move |_: &(), _| el().w_full().h(h),
                    )
                    .virtual_row_heights(move |_: &(), _| h),
            )
    }

    // Start with content shorter than viewport (old_max == 0): no NaN when growing into overflow.
    let mut rt = Runtime::new((), view, (100.0, 800.0), Env::default());
    rt.frame(0.0);
    assert_eq!(scroll_max(&rt, "scroll"), 0.0);
    rt.set_viewport((800.0, 800.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_offset(&rt, "scroll"), 0.0);
    assert!(scroll_offset(&rt, "scroll").is_finite());

    // Exact bottom (proportion == 1.0) stays at exact new bottom.
    let m = scroll_max(&rt, "scroll");
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroll", 0.0, m as f32); false });
    rt.frame(1.0 / 60.0);
    rt.set_viewport((1600.0, 800.0), 1.0);
    assert!(!rt.frame(1.0 / 60.0));
    assert!((scroll_offset(&rt, "scroll") - scroll_max(&rt, "scroll")).abs() < 0.5);

    // Shrink back until content fits (new_max == 0): clamps to 0.0 cleanly.
    rt.set_viewport((100.0, 800.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_max(&rt, "scroll"), 0.0);
    assert_eq!(scroll_offset(&rt, "scroll"), 0.0);

    // Fixed-size viewport inside a resizing window whose heights also changed: must NOT rescale!
    fn fixed_view(_: &(), cx: &mut Cx<()>) -> El {
        let (w, _) = cx.window_size();
        let h = w * 0.5;
        el().w_full().h_full().child(
            el().w(400.0).h(500.0).child(
                col()
                    .key("fixed_scroll")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec::default())
                    .no_scroll_anchor()
                    .scroll_resize_proportion(true)
                    .child(
                        col()
                            .key("slides")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                30,
                                400.0,
                                |_: &(), i| Cow::Owned(format!("s{i}")),
                                move |_: &(), _| el().w_full().h(h),
                            )
                            .virtual_row_heights(move |_: &(), _| h),
                    ),
            ),
        )
    }
    let mut rt_fixed = Runtime::new((), fixed_view, (800.0, 600.0), Env::default());
    rt_fixed.frame(0.0);
    rt_fixed.update_if(|_, tx| { tx.scroll_to_instant("fixed_scroll", 0.0, 5000.0); false });
    rt_fixed.frame(1.0 / 60.0);
    rt_fixed.set_viewport((1600.0, 600.0), 1.0);
    rt_fixed.frame(1.0 / 60.0);
    assert!(
        (scroll_offset(&rt_fixed, "fixed_scroll") - 5000.0).abs() < 0.5,
        "unresized viewport inside resizing window must restore pre-resize offset, got {}",
        scroll_offset(&rt_fixed, "fixed_scroll"),
    );
}

#[test]
fn yields_to_keep_on_screen_active_glide_and_ignores_non_resize_zoom() {
    struct ZoomDeck {
        zoom: f32,
        log: Rc<RefCell<Vec<(f32, ScrollSource)>>>,
    }
    fn view(s: &ZoomDeck, cx: &mut Cx<ZoomDeck>) -> El {
        let (w, _) = cx.window_size();
        let h = w * 0.5 * s.zoom;
        let log = s.log.clone();
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec::default())
            .scroll_resize_proportion(true)
            .on_scroll_offset(move |pos| log.borrow_mut().push((pos.offset[1], pos.source)))
            .child(
                col()
                    .key("slides")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        50,
                        400.0,
                        |_: &ZoomDeck, i| Cow::Owned(format!("s{i}")),
                        move |_: &ZoomDeck, _| el().w_full().h(h),
                    )
                    .virtual_row_heights(move |_: &ZoomDeck, _| h),
            )
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        ZoomDeck { zoom: 1.0, log: log.clone() },
        view,
        (800.0, 600.0),
        Env::default(),
    );
    rt.frame(0.0);
    let max0 = scroll_max(&rt, "scroll"); // 50*400 - 600 = 19_400
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, (max0 * 0.5) as f32); // 9_700 (100px into s24)
        false
    });
    for _ in 0..8 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    // 1. Non-resize zoom change (800x600 stays 800x600): keeps normal row-top anchor (19_300),
    // NOT proportional 19_700.
    rt.update(|s, _| s.zoom = 2.0);
    rt.frame(1.0 / 60.0);
    assert!(
        (scroll_offset(&rt, "scroll") - 19_300.0).abs() < 1.0,
        "non-resize zoom must keep row anchor 19300, got {}",
        scroll_offset(&rt, "scroll"),
    );

    // 2. Pure resize reports ScrollSource::Programmatic once with rescaled offset.
    let ratio_before = scroll_offset(&rt, "scroll") / scroll_max(&rt, "scroll");
    log.borrow_mut().clear();
    rt.set_viewport((400.0, 600.0), 1.0);
    assert!(!rt.frame(1.0 / 60.0));
    let expected = (ratio_before * scroll_max(&rt, "scroll")) as f32;
    let last = log.borrow().last().copied().expect("on_scroll_offset fired");
    assert_eq!(last.1, ScrollSource::Programmatic);
    assert!((last.0 - expected).abs() < 1.0, "got {}, expected {expected}", last.0);

    // 3. Same-frame Tx::keep_on_screen wins over proportional resize.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 9_700.0); // 100px into s24 (h=400 at w=400, zoom=2)
        false
    });
    rt.frame(1.0 / 60.0);
    rt.set_viewport((800.0, 600.0), 1.0);
    rt.update_if(|_, tx| {
        tx.keep_on_screen("s24");
        false
    });
    rt.frame(1.0 / 60.0);
    let s24 = target_by_key(&rt, "s24").expect("s24 mounted");
    let screen_y = s24[1] - scroll_offset(&rt, "scroll") as f32;
    assert!((screen_y - (-100.0)).abs() < 1.5, "keep_on_screen must hold s24 at -100, got {screen_y}");

    // 4. Active programmatic glide started before resize is not hijacked (on no_scroll_anchor).
    fn glide_view(_: &(), cx: &mut Cx<()>) -> El {
        let (w, _) = cx.window_size();
        let h = w * 0.5;
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec::default())
            .no_scroll_anchor()
            .scroll_resize_proportion(true)
            .child(
                col()
                    .key("slides")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        50,
                        400.0,
                        |_: &(), i| Cow::Owned(format!("s{i}")),
                        move |_: &(), _| el().w_full().h(h),
                    )
                    .virtual_row_heights(move |_: &(), _| h),
            )
    }
    let mut rt_glide = Runtime::new((), glide_view, (800.0, 600.0), Env::default());
    rt_glide.frame(0.0);
    rt_glide.update_if(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 9_700.0);
        false
    });
    rt_glide.frame(1.0 / 60.0);
    rt_glide.update_if(|_, tx| {
        tx.scroll_to("scroll", 0.0, 1_000.0);
        false
    });
    rt_glide.frame(1.0 / 60.0);
    let sid = node_by_key(&rt_glide, "scroll").unwrap().id;
    assert!(rt_glide.scroll.scrolls[&sid].glide().is_some(), "glide should be active");
    rt_glide.set_viewport((1600.0, 600.0), 1.0);
    rt_glide.frame(1.0 / 60.0);
    for _ in 0..180 {
        if !rt_glide.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(
        (scroll_offset(&rt_glide, "scroll") - 1_000.0).abs() < 1.0,
        "active glide must finish at 1000, got {}",
        scroll_offset(&rt_glide, "scroll"),
    );
}

#[test]
fn unhiding_scrollport_or_ancestor_tab_at_same_window_size_preserves_offset_without_false_resize() {
    for hide_ancestor_tab in [false, true] {
        struct TabDeck { hidden: bool, count: usize, hide_ancestor_tab: bool }
        fn view(s: &TabDeck, cx: &mut Cx<TabDeck>) -> El {
            let h = cx.window_size().0 * 0.5;
            let list = col().key("slides").w_full().growth(GrowthSpec::default()).virtual_rows(
                s.count,
                400.0,
                |_: &TabDeck, i| Cow::Owned(format!("s{i}")),
                move |_: &TabDeck, _| el().w_full().h(h),
            ).virtual_row_heights(move |_: &TabDeck, _| h);
            let vp = col()
                .key("scroll").w_full().h_full()
                .hidden(s.hidden && !s.hide_ancestor_tab)
                .scroll(ScrollSpec::default()).no_scroll_anchor().scroll_resize_proportion(true)
                .child(list);
            let tab = col().key("tab").w_full().h_full().hidden(s.hidden && s.hide_ancestor_tab).child(vp);
            col().w_full().h_full().child(tab)
        }
        let mut rt = Runtime::new(
            TabDeck { hidden: false, count: 50, hide_ancestor_tab },
            view, (800.0, 600.0), Env::default(),
        );
        rt.frame(0.0);
        let target = 9_700.0;
        rt.update_if(|_, tx| { tx.scroll_to_instant("scroll", 0.0, target as f32); false });
        for _ in 0..8 { if !rt.frame(1.0 / 60.0) { break; } }
        assert!((scroll_offset(&rt, "scroll") - target).abs() < 0.5);

        rt.update(|s, _| s.hidden = true);
        rt.frame(1.0 / 60.0);
        rt.core_mut().capture_resize_proportions(&crate::el::Tx::default());
        assert!(rt.commit.resize_proportions.is_empty(), "hide_ancestor_tab={hide_ancestor_tab}");
        assert!((scroll_offset(&rt, "scroll") - target).abs() < 0.5);

        // Reveal at the same window size while content grows 50 -> 100: must not rescale from 0x0.
        rt.update(|s, _| { s.hidden = false; s.count = 100; });
        rt.frame(1.0 / 60.0);
        assert!(
            (scroll_offset(&rt, "scroll") - target).abs() < 0.5,
            "hide_ancestor_tab={hide_ancestor_tab}: got {}, expected {target}",
            scroll_offset(&rt, "scroll"),
        );
    }
}

#[test]
fn exiting_proportional_scrollport_is_ignored_and_does_not_block_sibling_bounded_remount() {
    for exit_parent in [false, true] {
        struct PaneApp { show_exit: bool, exit_parent: bool }
        fn view(s: &PaneApp, _: &mut Cx<PaneApp>) -> El {
            let list = col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                400, 28.0,
                |_: &PaneApp, i| Cow::Owned(format!("r-{i}")),
                |_: &PaneApp, _| el().w_full().h(28.0),
            );
            let vp = col().key("vp").size(320.0, 320.0).scroll(ScrollSpec::default()).child(list);
            let mut root = row().size(640.0, 320.0).child(vp);
            if s.show_exit {
                let mut exit_vp = col().key("exit_vp").size(320.0, 320.0).fill(crate::Color::WHITE)
                    .scroll(ScrollSpec::default()).no_scroll_anchor().scroll_resize_proportion(true)
                    .child(el().w_full().h(2_000.0).fill(crate::Color::WHITE));
                if !s.exit_parent { exit_vp = exit_vp.transition(crate::Transition::opacity()); }
                root = root.child(if s.exit_parent {
                    col().key("exit_wrap").size(320.0, 320.0).fill(crate::Color::WHITE).transition(crate::Transition::opacity()).child(exit_vp)
                } else { exit_vp });
            }
            root
        }
        let mut rt = Runtime::new(PaneApp { show_exit: true, exit_parent }, view, (640.0, 320.0), Env::default());
        rt.set_wheel_glide(false);
        rt.frame(0.0);
        rt.update_if(|_, tx| { tx.scroll_to_instant("exit_vp", 0.0, 400.0); false });
        for _ in 0..8 { if !rt.frame(1.0 / 120.0) { break; } }
        let exit_vp_id = node_by_key(&rt, "exit_vp").expect("exit_vp").id;
        let exit_id = if exit_parent { node_by_key(&rt, "exit_wrap").expect("exit_wrap").id } else { exit_vp_id };
        rt.core_mut().capture_resize_proportions(&crate::el::Tx::default());
        assert!(!rt.commit.resize_proportions.is_empty(), "live proportional scrollport captured");

        // 1. Exiting subtree in `0..present_len` is skipped and leaves sibling bounded remount unblocked.
        rt.stats.bounded_remounts = 0;
        rt.stats.remount_cross_boundary_reasons = Default::default();
        let remounts0 = rt.stats.remounts;
        for _ in 0..6 {
            rt.scene.remove(exit_id);
            assert!(matches!(rt.scene.phase(exit_id), Some(super::PresencePhase::Exiting { .. })));
            if exit_parent { assert!(!matches!(rt.scene.phase(exit_vp_id), Some(super::PresencePhase::Exiting { .. }))); }
            rt.core_mut().capture_resize_proportions(&crate::el::Tx::default());
            assert!(rt.commit.resize_proportions.is_empty(), "exiting scrollport skipped: exit_parent={exit_parent}");
            rt.wheel(160.0, 160.0, -400.0);
            rt.frame(1.0 / 120.0);
            if rt.stats.remounts > remounts0 { break; }
        }
        assert!(rt.stats.remounts > remounts0, "sibling scroll must run Remount");
        if rt.commit.layout.supports_subtree_layout() {
            assert!(rt.stats.bounded_remounts > 0, "expected bounded remount: {:?}", rt.stats);
            assert_eq!(rt.stats.remount_cross_boundary_reasons.scrollport_state, 0);
        }

        // 2. Unmounted scrollport sitting in the retained-exit tail `present_len..` is also skipped.
        rt.update(|s, _| s.show_exit = false);
        rt.frame(1.0 / 120.0);
        let tail = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("exit_vp")).expect("tail");
        assert!(tail >= rt.commit.memo.present_len && rt.scroll.scrolls.contains_key(&exit_vp_id));
        rt.core_mut().capture_resize_proportions(&crate::el::Tx::default());
        assert!(rt.commit.resize_proportions.is_empty(), "retained-exit tail skipped: exit_parent={exit_parent}");
    }
}