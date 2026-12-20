use std::cell::Cell;
use std::rc::Rc;

use rune::{Align, Cx, El, Env, Runtime, Side, TextEdit, TextStyle, col, el, text, text_input};

use super::row::{RowHeight, resolve_row_height};
use super::*;
use crate::{Kit, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

#[test]
fn popup_item_height_and_resolve_row_height_precedence() {
    let base = PopupItem::new("a", "Alpha");
    assert_eq!(base.resolved_height(), None);
    let tall = base.height(44.0);
    assert_eq!(tall.resolved_height(), Some(44.0));
    assert_eq!(tall.clone().height(-5.0).resolved_height(), Some(0.0));
    assert_eq!(tall.clone().height(f32::NAN).resolved_height(), None);
    assert_eq!(tall.clone().height(f32::INFINITY).resolved_height(), None);
    assert_eq!(tall.height(f32::NEG_INFINITY).resolved_height(), None);

    assert_eq!(resolve_row_height(None, false, 28.0), RowHeight::Fixed(28.0));
    assert_eq!(resolve_row_height(None, true, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(Some(44.0)), false, 28.0), RowHeight::Fixed(44.0));
    assert_eq!(resolve_row_height(Some(Some(44.0)), true, 28.0), RowHeight::Auto { min: 44.0 });
    assert_eq!(resolve_row_height(Some(Some(-3.0)), false, 28.0), RowHeight::Fixed(0.0));
    assert_eq!(resolve_row_height(Some(Some(f32::NAN)), false, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(None), false, 28.0), RowHeight::Auto { min: 28.0 });
    assert_eq!(resolve_row_height(Some(None), true, 28.0), RowHeight::Auto { min: 28.0 });
}

#[test]
fn auto_row_height_expands_wrapped_custom_label_without_clipping_or_overlap() {
    struct S {
        auto: bool,
        anchored: bool,
        empty: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let items = if s.empty {
            Vec::new()
        } else {
            vec![
                PopupItem::new("wrap", "Wrapped custom label").label_with(
                    text("This custom popup row label is intentionally long enough to wrap cleanly onto at least two lines inside a 340 pt wide popup list.")
                        .key("wrap-lbl")
                        .font(k.ty.ui_compact)
                        .color(k.c.text_base)
                        .wrap(),
                ),
                PopupItem::new("plain", "Single line"),
                PopupItem::new("stack", "Two-line stack").label_with(
                    col()
                        .key("stack-lbl")
                        .gap(2.0)
                        .py(4.0)
                        .child(text("Primary title").font(k.ty.ui_compact).color(k.c.text_base))
                        .child(text("Secondary detail line").font(k.ty.small).color(k.c.text_weak)),
                ),
            ]
        };
        let popup = PopupList::<S>::new("ml", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(340.0)
            .max_height(240.0)
            .auto_row_height(s.auto)
            .items(items)
            .active(Some(0));
        if s.anchored {
            let mut layer = Vec::new();
            popup.build(&k, &mut layer);
            root(
                el().w_full().h_full().child(el().key("anchor").absolute(16.0, 16.0).size(120.0, 24.0)),
                layer,
            )
        } else {
            el().w_full().h_full().child(col().absolute(16.0, 16.0).w(340.0).child(popup.build_list(&k)))
        }
    }

    let row_h = Kit::neutral(true).popup_row_metrics().height;

    // Default (auto_row_height = false) stays fixed at row_h.
    let mut rt_fixed = Runtime::new(
        S { auto: false, anchored: false, empty: false },
        view,
        (420.0, 420.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_fixed);
    for id in ["wrap", "plain", "stack"] {
        let r = live_el(&rt_fixed, &format!("ml-option-{id}")).expect("fixed row");
        assert!((r.rect[3] - row_h).abs() < 0.5, "default row {id} stays at {row_h}, got {}", r.rect[3]);
    }

    // auto_row_height(true) expands multiline labels in both build_list and anchored build.
    for anchored in [false, true] {
        let mut rt = Runtime::new(
            S { auto: true, anchored, empty: false },
            view,
            (420.0, 420.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        let r0 = live_el(&rt, "ml-option-wrap").expect("wrapped row");
        let r1 = live_el(&rt, "ml-option-plain").expect("single-line row");
        let r2 = live_el(&rt, "ml-option-stack").expect("two-line stack row");
        let lbl0 = live_el(&rt, "wrap-lbl").expect("wrapped label element");
        let vp = live_el(&rt, "viewport").expect("viewport");

        assert!(r0.rect[3] > row_h, "anchored={anchored}: wrapped row must expand > {row_h}, got {}", r0.rect[3]);
        assert!(
            lbl0.rect[1] >= r0.rect[1] - 0.05 && lbl0.rect[1] + lbl0.rect[3] <= r0.rect[1] + r0.rect[3] + 0.05,
            "anchored={anchored}: wrapped label {:?} must fit inside row {:?} without clipping",
            lbl0.rect,
            r0.rect,
        );
        assert!((r1.rect[3] - row_h).abs() < 0.5, "anchored={anchored}: single-line row stays at {row_h}, got {}", r1.rect[3]);
        assert!(r2.rect[3] > row_h, "anchored={anchored}: two-line stack must expand > {row_h}, got {}", r2.rect[3]);
        assert!(
            r0.rect[1] + r0.rect[3] <= r1.rect[1] + 0.05,
            "anchored={anchored}: row 0 {:?} must not overlap row 1 {:?}",
            r0.rect,
            r1.rect,
        );
        assert!(
            r1.rect[1] + r1.rect[3] <= r2.rect[1] + 0.05,
            "anchored={anchored}: row 1 {:?} must not overlap row 2 {:?}",
            r1.rect,
            r2.rect,
        );
        let sum = r0.rect[3] + r1.rect[3] + r2.rect[3];
        assert!(
            (vp.rect[3] - sum).abs() < 1.0,
            "anchored={anchored}: viewport height {} should match measured rows sum {sum}",
            vp.rect[3],
        );

        // Transitioning to 0 items collapses viewport cleanly and reveals empty state.
        rt.update(|s, _| s.empty = true);
        settle(&mut rt);
        let vp_empty = live_el(&rt, "viewport").expect("empty viewport");
        let empty = live_el(&rt, "empty").expect("empty state");
        assert!(vp_empty.rect[3] < 0.5, "anchored={anchored}: empty viewport height {}", vp_empty.rect[3]);
        assert_eq!(empty.opacity, 1.0);
        assert!((empty.rect[3] - row_h).abs() < 0.5);
    }
}

#[test]
fn per_item_height_sizes_short_lists_offscreen_scroll_extent_and_precedence() {
    struct ShortApp {
        single_tiny: bool,
        auto: bool,
        with_callback: bool,
        overridden_calls: Cell<usize>,
        fallback_calls: Cell<usize>,
    }
    fn short_view(s: &ShortApp, _: &mut Cx<ShortApp>) -> El {
        let k = Kit::neutral(true);
        let items = if s.single_tiny {
            vec![PopupItem::new("tiny", "Tiny").height(18.0)]
        } else {
            vec![
                PopupItem::new("a", "Tall")
                    .height(44.0)
                    .label_with(el().key("box-a").size(160.0, if s.auto { 62.0 } else { 14.0 })),
                PopupItem::new("b", "Short").height(20.0),
                PopupItem::new("c", "Default"),
            ]
        };
        let mut popup = PopupList::<ShortApp>::new("ih", "")
            .max_height(240.0)
            .auto_row_height(s.auto)
            .items(items);
        if s.with_callback {
            popup = popup.virtual_row_heights(|st: &ShortApp, i| {
                if i < 2 {
                    st.overridden_calls.set(st.overridden_calls.get() + 1);
                } else {
                    st.fallback_calls.set(st.fallback_calls.get() + 1);
                }
                Some(32.0)
            });
        }
        el().w_full().h_full().child(col().absolute(10.0, 10.0).w(260.0).child(popup.build_list(&k)))
    }

    let mut rt = Runtime::new(
        ShortApp {
            single_tiny: false,
            auto: false,
            with_callback: false,
            overridden_calls: Cell::new(0),
            fallback_calls: Cell::new(0),
        },
        short_view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!((live_el(&rt, "ih-option-a").unwrap().rect[3] - 44.0).abs() < 0.5);
    assert!((live_el(&rt, "ih-option-b").unwrap().rect[3] - 20.0).abs() < 0.5);
    assert!((live_el(&rt, "ih-option-c").unwrap().rect[3] - 28.0).abs() < 0.5);
    assert!((live_el(&rt, "viewport").unwrap().rect[3] - 92.0).abs() < 1.0);

    // Explicit PopupItem::height takes precedence and skips virtual_row_heights on those rows; row c uses callback.
    rt.update(|s, _| s.with_callback = true);
    settle(&mut rt);
    assert!((live_el(&rt, "ih-option-a").unwrap().rect[3] - 44.0).abs() < 0.5);
    assert!((live_el(&rt, "ih-option-b").unwrap().rect[3] - 20.0).abs() < 0.5);
    assert!((live_el(&rt, "ih-option-c").unwrap().rect[3] - 32.0).abs() < 0.5);
    assert_eq!(
        rt.state.overridden_calls.get(),
        0,
        "rows with explicit PopupItem::height must not invoke virtual_row_heights",
    );
    assert!(
        rt.state.fallback_calls.get() > 0,
        "rows without PopupItem::height must still fall back to virtual_row_heights",
    );

    // With auto_row_height(true), explicit PopupItem::height acts as a min_h floor.
    rt.update(|s, _| {
        s.with_callback = false;
        s.auto = true;
    });
    settle(&mut rt);
    assert!(live_el(&rt, "ih-option-a").unwrap().rect[3] >= 61.5, "auto_row_height grows past 44 floor to fit 62 box");
    assert!((live_el(&rt, "ih-option-b").unwrap().rect[3] - 20.0).abs() < 0.5, "short row honors 20 floor");

    // Single sub-row_h explicit item does not inflate viewport to default row_h (28 pt).
    rt.update(|s, _| {
        s.single_tiny = true;
        s.auto = false;
    });
    settle(&mut rt);
    assert!((live_el(&rt, "viewport").unwrap().rect[3] - 18.0).abs() < 0.5);

    // Long list with explicit per-item heights: offscreen rows stay unmounted yet total extent is exact.
    struct LongApp {
        active: Option<usize>,
    }
    fn long_view(s: &LongApp, _: &mut Cx<LongApp>) -> El {
        let k = Kit::neutral(true);
        let items: Vec<_> = (0..60)
            .map(|i| {
                let h = if i % 2 == 0 { 44.0 } else { 24.0 };
                PopupItem::new(format!("r-{i}"), format!("Row {i}")).height(h)
            })
            .collect();
        let list = PopupList::<LongApp>::new("lh", "")
            .max_height(168.0)
            .items(items)
            .active(s.active)
            .build_list(&k);
        el().w_full().h_full().child(col().absolute(10.0, 10.0).w(260.0).child(list))
    }

    let mut rt_long = Runtime::new(LongApp { active: Some(0) }, long_view, (360.0, 360.0), Env::new(true, 1.0));
    settle(&mut rt_long);
    assert!(live_el(&rt_long, "lh-option-r-55").is_none(), "offscreen row 55 should not mount initially");
    let rows_box = live_el(&rt_long, "rows").expect("rows container");
    assert!(
        (rows_box.rect[3] - 2040.0).abs() < 1.0,
        "expected exact 60-row extent 2040.0, got {}",
        rows_box.rect[3],
    );
    assert!((live_el(&rt_long, "viewport").unwrap().rect[3] - 168.0).abs() < 1.0);

    rt_long.update(|s, _| s.active = Some(55));
    settle(&mut rt_long);
    let r55 = live_el(&rt_long, "lh-option-r-55").expect("row 55 revealed");
    let vp = live_el(&rt_long, "viewport").expect("viewport");
    assert!((r55.rect[3] - 24.0).abs() < 0.5);
    assert!(
        r55.rect[1] >= vp.rect[1] - 1.0 && r55.rect[1] + r55.rect[3] <= vp.rect[1] + vp.rect[3] + 1.0,
        "revealed row 55 {:?} must lie within viewport {:?}",
        r55.rect,
        vp.rect,
    );
}

#[test]
fn from_count_10_000_auto_and_virtual_row_heights_version_skip_offscreen_and_rescans() {
    struct LazyApp {
        row_builds: Rc<Cell<usize>>,
        height_calls: Rc<Cell<usize>>,
        use_callback: bool,
        auto: bool,
        even_h: f32,
        odd_h: f32,
        version: u64,
        tick: u32,
        active: Option<usize>,
    }
    fn lazy_view(s: &LazyApp, _: &mut Cx<LazyApp>) -> El {
        let _tick = s.tick;
        let k = Kit::neutral(true);
        let builds = s.row_builds.clone();
        let mut popup = PopupList::<LazyApp>::new("big", "")
            .max_height(168.0)
            .auto_row_height(s.auto)
            .active(s.active)
            .from_count(10_000, move |i| {
                builds.set(builds.get() + 1);
                let mut item = PopupItem::new(format!("id-{i}"), format!("Item {i}"));
                if i == 0 {
                    item = item.label_with(el().key("tall-0").size(160.0, 46.0));
                }
                item
            });
        if s.use_callback {
            popup = popup
                .virtual_row_heights(|st: &LazyApp, i| {
                    st.height_calls.set(st.height_calls.get() + 1);
                    if i % 2 == 0 { st.even_h } else { st.odd_h }
                })
                .virtual_row_heights_version(s.version);
        }
        el().w_full().h_full().child(col().absolute(10.0, 10.0).w(280.0).child(popup.build_list(&k)))
    }

    // 1. from_count(10_000) + auto_row_height(true) only builds mounted rows and expands row 0.
    let row_builds = Rc::new(Cell::new(0));
    let height_calls = Rc::new(Cell::new(0));
    let mut rt_auto = Runtime::new(
        LazyApp {
            row_builds: row_builds.clone(),
            height_calls: height_calls.clone(),
            use_callback: false,
            auto: true,
            even_h: 30.0,
            odd_h: 50.0,
            version: 1,
            tick: 0,
            active: Some(0),
        },
        lazy_view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_auto);
    assert!(row_builds.get() < 200, "offscreen rows must never call row_fn (got {})", row_builds.get());
    assert!(live_el(&rt_auto, "big-option-0").unwrap().rect[3] >= 45.5);
    assert!((live_el(&rt_auto, "big-option-1").unwrap().rect[3] - 28.0).abs() < 0.5);

    // 2. from_count(10_000) + virtual_row_heights + virtual_row_heights_version.
    row_builds.set(0);
    height_calls.set(0);
    let mut rt = Runtime::new(
        LazyApp {
            row_builds: row_builds.clone(),
            height_calls: height_calls.clone(),
            use_callback: true,
            auto: false,
            even_h: 30.0,
            odd_h: 50.0,
            version: 1,
            tick: 0,
            active: Some(0),
        },
        lazy_view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(row_builds.get() < 200, "virtual_row_heights must not build offscreen rows (got {})", row_builds.get());
    assert!(
        height_calls.get() < 1_000,
        "initial mount must reconcile lazily instead of scanning all 10_000 rows (got {})",
        height_calls.get(),
    );
    // Pass an explicit vertical scroll offset (0.0) so lazy initial reconciliation settles
    // every row via `ExactNeed::All` before checking the exact 10,000-row total extent.
    rt.update(|_, tx| tx.scroll_to_y("viewport", 0.0));
    settle(&mut rt);
    // 400,000 pt exceeds VIRTUAL_REBASE_THRESHOLD (131,072 pt), so `rows.rect[3]` is rebased to
    // local mounted coordinates; read the authoritative total extent via `scroll_max_f64`.
    let content_h = |rt: &Runtime<LazyApp>| {
        rt.scroll_max_f64("viewport").expect("viewport scroll max").1
            + f64::from(live_el(rt, "viewport").expect("viewport").rect[3])
    };
    assert!((content_h(&rt) - 400_000.0).abs() < 2.0);
    assert!((live_el(&rt, "big-option-0").unwrap().rect[3] - 30.0).abs() < 0.5);
    assert!((live_el(&rt, "big-option-1").unwrap().rect[3] - 50.0).abs() < 0.5);

    // Steady frame with unchanged version skips the 0..10_000 height scan.
    row_builds.set(0);
    height_calls.set(0);
    rt.update(|s, _| s.tick += 1);
    settle(&mut rt);
    assert!(
        height_calls.get() < 200,
        "unchanged virtual_row_heights_version must skip 0..10_000 scan (got {})",
        height_calls.get(),
    );
    assert!(row_builds.get() < 200);

    // Bumping version rescans all 10_000 heights while keeping offscreen row_fn uncalled.
    // Pass an explicit vertical scroll offset (0.0) so lazy large-list reconciliation
    // (`rows > LAZY_RECONCILE_THRESHOLD`) settles every row via `ExactNeed::All` immediately.
    row_builds.set(0);
    height_calls.set(0);
    rt.update(|s, tx| {
        s.even_h = 42.0;
        s.odd_h = 42.0;
        s.version = 2;
        tx.scroll_to_y("viewport", 0.0);
    });
    settle(&mut rt);
    assert!(height_calls.get() >= 10_000, "bumping version must rescan all 10_000 rows (got {})", height_calls.get());
    assert!(row_builds.get() < 200, "rescan must not call row_fn for offscreen rows (got {})", row_builds.get());
    assert!((content_h(&rt) - 420_000.0).abs() < 2.0);
    assert!((live_el(&rt, "big-option-0").unwrap().rect[3] - 42.0).abs() < 0.5);
}

#[test]
fn virtual_row_heights_mixed_some_and_none_auto_measures_none_rows() {
    struct MixApp;
    fn mix_view(_: &MixApp, _: &mut Cx<MixApp>) -> El {
        let k = Kit::neutral(true);
        let list = PopupList::<MixApp>::new("mix", "")
            .max_height(300.0)
            .items([
                PopupItem::new("r0", "Fixed 52"),
                PopupItem::new("r1", "Auto short"),
                PopupItem::new("r2", "Auto tall").label_with(el().key("tall-box").size(140.0, 64.0)),
                PopupItem::new("r3", "Fixed 20"),
            ])
            .virtual_row_heights(|_: &MixApp, i| match i {
                0 => Some(52.0),
                3 => Some(20.0),
                _ => None,
            })
            .build_list(&k);
        el().w_full().h_full().child(col().absolute(10.0, 10.0).w(240.0).child(list))
    }

    let mut rt = Runtime::new(MixApp, mix_view, (320.0, 360.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!((live_el(&rt, "mix-option-r0").unwrap().rect[3] - 52.0).abs() < 0.5);
    assert!((live_el(&rt, "mix-option-r1").unwrap().rect[3] - 28.0).abs() < 0.5);
    assert!(live_el(&rt, "mix-option-r2").unwrap().rect[3] >= 63.5);
    assert!((live_el(&rt, "mix-option-r3").unwrap().rect[3] - 20.0).abs() < 0.5);
}

#[test]
fn tall_row_lower_half_hover_click_preserves_focus_and_active_scrolls_variable_rows() {
    struct S {
        editor: TextEdit,
        active: Option<usize>,
        hovered: Vec<usize>,
        chosen: Vec<String>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let items: Vec<_> = (0..40)
            .map(|i| {
                let mut item = PopupItem::new(format!("item-{i}"), format!("Item {i}"));
                if i % 2 == 0 {
                    item = item.label_with(
                        col()
                            .py(6.0)
                            .gap(4.0)
                            .child(text(format!("Heading {i}")).font(k.ty.ui_compact).color(k.c.text_base))
                            .child(text(format!("Second line detail for row {i}")).font(k.ty.ui_compact).color(k.c.text_weak)),
                    );
                }
                item
            })
            .collect();
        PopupList::<S>::new("hit", "editor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(340.0)
            .max_height(168.0)
            .auto_row_height(true)
            .items(items)
            .active(s.active)
            .on_active(|s: &mut S, i| {
                s.active = Some(i);
                s.hovered.push(i);
            })
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()))
            .build(&k, &mut layer);
        let field = text_input(&s.editor, TextStyle::new(13.0, 400.0))
            .key("editor")
            .absolute(20.0, 20.0)
            .size(220.0, 28.0)
            .single_line()
            .on_edit(|s: &mut S| &mut s.editor);
        root(el().w_full().h_full().child(field), layer)
    }

    let mut editor = TextEdit::new("query");
    editor.focused = true;
    let mut rt = Runtime::new(
        S { editor, active: Some(1), hovered: Vec::new(), chosen: Vec::new() },
        view,
        (420.0, 420.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let r0 = live_el(&rt, "hit-option-item-0").expect("tall row 0");
    assert!(r0.rect[3] > 36.0, "expected tall row > 36 pt, got {}", r0.rect[3]);

    // Hover and click in the lower half (> 28 pt below row top) of tall row 0.
    let lower_x = r0.rect[0] + 24.0;
    let lower_y = r0.rect[1] + r0.rect[3] - 6.0;
    assert!(lower_y - r0.rect[1] > 28.0, "probe point must lie past default 28 pt row height");

    rt.pointer_move(lower_x, lower_y);
    settle(&mut rt);
    assert_eq!(rt.state.hovered, vec![0], "lower half of tall row must fire on_active");
    assert_eq!(rt.state.active, Some(0));

    rt.pointer_down(lower_x, lower_y);
    rt.pointer_up(lower_x, lower_y);
    settle(&mut rt);
    assert_eq!(rt.state.chosen, vec!["item-0"], "lower half of tall row must fire on_choose");
    assert!(rt.state.editor.focused, "clicking lower half of tall row must preserve outside TextEdit focus");

    // Moving active across offscreen variable-height rows reveals them cleanly inside the viewport.
    rt.update(|s, _| s.active = Some(36));
    settle(&mut rt);
    let r36 = live_el(&rt, "hit-option-item-36").expect("offscreen tall row 36 revealed");
    let vp = live_el(&rt, "viewport").expect("viewport");
    assert!(r36.rect[3] > 36.0);
    assert!(r36.visible[3] > 0.0, "row 36 visible rect {:?}", r36.visible);
    assert!(
        r36.rect[1] >= vp.rect[1] - 1.0 && r36.rect[1] + r36.rect[3] <= vp.rect[1] + vp.rect[3] + 1.0,
        "row 36 {:?} must sit inside viewport {:?}",
        r36.rect,
        vp.rect,
    );

    rt.update(|s, _| s.active = Some(0));
    settle(&mut rt);
    let r0_back = live_el(&rt, "hit-option-item-0").expect("row 0 scrolled back into view");
    assert!(r0_back.visible[3] > 0.0, "row 0 visible rect {:?}", r0_back.visible);
}

#[test]
fn from_count_single_item_with_explicit_height_expands_viewport_without_auto_row_height() {
    struct LazySingle {
        tall: bool,
        anchored: bool,
    }
    fn view(s: &LazySingle, _: &mut Cx<LazySingle>) -> El {
        let k = Kit::neutral(true);
        let tall = s.tall;
        let popup = PopupList::<LazySingle>::new("ls", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(280.0)
            .max_height(240.0)
            .from_count(1, move |_| {
                let item = PopupItem::new("only", "Only row");
                if tall { item.height(64.0) } else { item }
            });
        if s.anchored {
            let mut layer = Vec::new();
            popup.build(&k, &mut layer);
            root(
                el().w_full().h_full().child(el().key("anchor").absolute(16.0, 16.0).size(100.0, 24.0)),
                layer,
            )
        } else {
            el().w_full().h_full().child(col().absolute(16.0, 16.0).w(280.0).child(popup.build_list(&k)))
        }
    }

    for anchored in [false, true] {
        let mut rt = Runtime::new(
            LazySingle { tall: true, anchored },
            view,
            (360.0, 360.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        let r0 = live_el(&rt, "ls-option-0").expect("lazy tall row");
        let vp = live_el(&rt, "viewport").expect("viewport");
        assert!((r0.rect[3] - 64.0).abs() < 0.5, "anchored={anchored}: row height {}", r0.rect[3]);
        assert!(
            vp.rect[3] >= 63.5,
            "anchored={anchored}: lazy 64 pt item must expand viewport >= 64 pt without auto_row_height, got {}",
            vp.rect[3],
        );

        // Switching to a default-height lazy row keeps the viewport at default row_h (28 pt).
        rt.update(|s, _| s.tall = false);
        settle(&mut rt);
        let vp_default = live_el(&rt, "viewport").expect("default viewport");
        assert!(
            (vp_default.rect[3] - 28.0).abs() < 0.5,
            "anchored={anchored}: default lazy row viewport {}",
            vp_default.rect[3],
        );
    }
}
