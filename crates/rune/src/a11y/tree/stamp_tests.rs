//! Unit tests for `a11y::tree::stamp` cached top-level `El::a11y_clip` subtree ranges (#5095):
//! 1. Bit-exact parity against full-tree `clip_geometry_full` across no-clip, single-clip,
//!    deeply nested clip, adjacent sibling clip, trailing leaf clip, ancestor/descendant scroll,
//!    and paint-only `Live` mutation trees.
//! 2. Steady-frame `StampKey` hits iterate only over cached `clip_ranges` instead of scanning
//!    all `0..nodes.len()` nodes, without double-visiting nested `El::a11y_clip` subtrees.

#[allow(unused_imports)]
use crate::a11y::a11y_ext::*;
use std::ops::Range;

use super::{
    clip_geometry_full, clip_geometry_ranges, compute, last_stamp_stats, urgent_a11y_props_hash,
};
use crate::{Cx, El, Env, Live, Runtime, ScrollSpec, col, el, row, text};

fn cached_clip_ranges<S: 'static>(rt: &Runtime<S>) -> Vec<Range<usize>> {
    rt.core()
        .semantic_view()
        .a11y()
        .and_then(|t| t.stamp_key.as_ref())
        .map_or_else(Vec::new, |k| k.clip_ranges.clone())
}

#[test]
fn no_a11y_clip_caches_empty_ranges_and_scans_zero_clip_nodes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().size(300.0, 200.0);
        for i in 0..100 {
            root = root.child(text(format!("Static {i}")).h(16.0));
        }
        root
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("NoClip");
    let init = rt.a11y_update().expect("initial TreeUpdate");
    assert!(!init.nodes.is_empty());

    let miss = last_stamp_stats();
    assert!(!miss.cache_hit);
    assert_eq!(miss.clip_ranges_count, 0);
    assert_eq!(miss.clip_scan_nodes, 0);
    assert!(cached_clip_ranges(&rt).is_empty());

    // Steady frame hits StampKey and scans zero nodes for both stamp_nodes and clip ranges.
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
    let hit = last_stamp_stats();
    assert!(hit.cache_hit);
    assert_eq!(hit.stamp_scan_nodes, 0);
    assert_eq!(hit.clip_ranges_count, 0);
    assert_eq!(hit.clip_scan_nodes, 0);

    let stamp = compute(&mut rt.core_mut().semantic_host());
    assert_eq!(stamp.clip_geometry, None);
    assert_eq!(stamp.clip_geometry, clip_geometry_full(rt.core().semantic_view()));
}

#[test]
fn steady_frame_scans_only_cached_a11y_clip_ranges_not_full_tree() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().size(320.0, 240.0);
        for i in 0..60 {
            root = root.child(text(format!("Before {i}")).h(16.0));
        }
        root = root.child(
            el().key("clip-vp")
                .a11y_clip()
                .size(160.0, 80.0)
                .child(row().key("c0").role("button").label("A").size(40.0, 20.0))
                .child(row().key("c1").role("button").label("B").size(40.0, 20.0))
                .child(row().key("c2").role("button").label("C").size(40.0, 20.0)),
        );
        for i in 0..60 {
            root = root.child(text(format!("After {i}")).h(16.0));
        }
        root
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let total_nodes = rt.core().semantic_view().live_len();
    assert!(total_nodes >= 125, "expected large tree, got {total_nodes}");

    rt.a11y_activate("SingleClip");
    let init = rt.a11y_update().expect("initial TreeUpdate");
    assert!(!init.nodes.is_empty());

    let ranges = cached_clip_ranges(&rt);
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].len(), 4, "clip viewport plus 3 children");

    let miss = last_stamp_stats();
    assert!(!miss.cache_hit);
    assert_eq!(miss.stamp_scan_nodes, total_nodes);
    assert_eq!(miss.clip_ranges_count, 1);
    assert_eq!(miss.clip_scan_nodes, 4);

    // Steady frame must hit StampKey and scan only the 4 nodes inside the cached clip range.
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
    let hit = last_stamp_stats();
    assert!(hit.cache_hit);
    assert_eq!(hit.stamp_scan_nodes, 0);
    assert_eq!(hit.clip_ranges_count, 1);
    assert_eq!(hit.clip_scan_nodes, 4);
    assert!(hit.clip_scan_nodes < total_nodes / 10);

    let stamp = compute(&mut rt.core_mut().semantic_host());
    let full = clip_geometry_full(rt.core().semantic_view());
    assert!(stamp.clip_geometry.is_some());
    assert_eq!(stamp.clip_geometry, full);
}

#[test]
fn nested_and_sibling_a11y_clip_ranges_avoid_double_visit_and_match_full_scan() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().size(400.0, 400.0);
        for i in 0..40 {
            root = root.child(text(format!("Lead {i}")).h(14.0));
        }
        // Top-level clip #1 (8 nodes total): contains sibling and 3-level nested clips.
        let clip_a = el()
            .key("clip-a")
            .a11y_clip()
            .size(160.0, 100.0)
            .child(row().key("a-leaf").role("button").label("A0").size(40.0, 16.0))
            .child(
                el().key("clip-a-inner-1")
                    .a11y_clip()
                    .size(120.0, 60.0)
                    .child(row().key("a-inner-leaf").role("button").label("A1").size(30.0, 16.0))
                    .child(
                        el().key("clip-a-deep")
                            .a11y_clip()
                            .size(80.0, 30.0)
                            .child(
                                row()
                                    .key("a-deep-leaf")
                                    .role("button")
                                    .label("A2")
                                    .size(20.0, 16.0),
                            ),
                    ),
            )
            .child(
                el().key("clip-a-inner-2")
                    .a11y_clip()
                    .size(60.0, 30.0)
                    .child(
                        row()
                            .key("a-inner-2-leaf")
                            .role("button")
                            .label("A3")
                            .size(20.0, 16.0),
                    ),
            );
        // Adjacent top-level clip #2 (3 nodes total): starts immediately where clip_a ends.
        let clip_b = el()
            .key("clip-b")
            .a11y_clip()
            .size(100.0, 50.0)
            .child(row().key("b-leaf-0").role("button").label("B0").size(40.0, 16.0))
            .child(row().key("b-leaf-1").role("button").label("B1").size(40.0, 16.0));
        root = root.child(clip_a).child(clip_b);
        for i in 0..30 {
            root = root.child(text(format!("Mid {i}")).h(14.0));
        }
        // Trailing leaf top-level clip #3 (1 node total) at the end of the node slice.
        root = root.child(el().key("clip-c").a11y_clip().size(40.0, 20.0));
        root
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let total_nodes = rt.core().semantic_view().slot_cap();
    assert!(total_nodes >= 80);

    rt.a11y_activate("NestedAndSiblingClips");
    let init = rt.a11y_update().expect("initial TreeUpdate");
    assert!(!init.nodes.is_empty());

    let ranges = cached_clip_ranges(&rt);
    assert_eq!(ranges.len(), 3, "only top-level clip subtrees should be cached: {ranges:?}");
    assert_eq!(ranges[0].len(), 8);
    assert_eq!(ranges[1].len(), 3);
    assert_eq!(ranges[2].len(), 1);
    assert_eq!(ranges[0].end, ranges[1].start, "adjacent sibling clips stay disjoint");
    assert!(ranges[1].end < ranges[2].start, "middle static nodes must be skipped");
    assert_eq!(ranges[2].end, total_nodes, "trailing leaf clip closes at nodes.len()");

    // Steady frame visits each clipped node exactly once (8 + 3 + 1 = 12), skipping all 70 static nodes.
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
    let hit = last_stamp_stats();
    assert!(hit.cache_hit);
    assert_eq!(hit.stamp_scan_nodes, 0);
    assert_eq!(hit.clip_ranges_count, 3);
    assert_eq!(hit.clip_scan_nodes, 12);

    let view = rt.core().semantic_view();
    let expected = clip_geometry_full(view);
    assert!(expected.is_some());
    assert_eq!(clip_geometry_ranges(view, &ranges), expected);
    assert_eq!(compute(&mut rt.core_mut().semantic_host()).clip_geometry, expected);
}

#[test]
fn mutations_inside_and_outside_a11y_clip_and_scrolls_match_full_scan() {
    struct State {
        pan_inside: Live<[f32; 2]>,
        scale_inside: Live<f32>,
        pan_outside: Live<[f32; 2]>,
        clip_enabled: bool,
        extra_child: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut clip_box = col()
            .key("clip-vp")
            .size(180.0, 110.0)
            .child(
                row()
                    .key("inside-pan")
                    .role("button")
                    .label("Inside Pan")
                    .size(80.0, 20.0)
                    .live_offset(&s.pan_inside),
            )
            .child(
                el().key("inner-clip")
                    .a11y_clip()
                    .size(100.0, 30.0)
                    .child(
                        row()
                            .key("inside-scale")
                            .role("button")
                            .label("Inside Scale")
                            .size(60.0, 20.0)
                            .live_scale(&s.scale_inside),
                    ),
            )
            .child(
                col()
                    .key("inner-scroll")
                    .size(120.0, 40.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        row()
                            .key("inner-scroll-body")
                            .role("region")
                            .label("Inner Body")
                            .size(120.0, 200.0),
                    ),
            );
        if s.extra_child {
            clip_box = clip_box.child(
                row()
                    .key("extra")
                    .role("button")
                    .label("Extra")
                    .size(50.0, 20.0),
            );
        }
        if s.clip_enabled {
            clip_box = clip_box.a11y_clip();
        }

        // Place clip_box at the top of outer-scroll so it is visible in the viewport while
        // the trailing 40 rows provide scroll overflow.
        let mut scroller = col()
            .key("outer-scroll")
            .size(300.0, 140.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(clip_box);
        for i in 0..40 {
            scroller = scroller.child(text(format!("Outer Row {i}")).h(20.0));
        }

        let mut root = col()
            .size(320.0, 320.0)
            .child(scroller)
            .child(el().size(20.0, 20.0).live_offset(&s.pan_outside));
        for i in 0..41 {
            root = root.child(text(format!("Tail {i}")).h(14.0));
        }
        root
    }

    let pan_inside = Live::new([0.0f32, 0.0]);
    let scale_inside = Live::new(1.0f32);
    let pan_outside = Live::new([0.0f32, 0.0]);
    let mut rt = Runtime::new(
        State {
            pan_inside: pan_inside.clone(),
            scale_inside: scale_inside.clone(),
            pan_outside: pan_outside.clone(),
            clip_enabled: true,
            extra_child: false,
        },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let total_nodes = rt.core().semantic_view().live_len();
    assert!(total_nodes >= 90);

    rt.a11y_activate("ClipMutations");
    let init = rt.a11y_update().expect("initial TreeUpdate");
    assert!(!init.nodes.is_empty());

    let ranges = cached_clip_ranges(&rt);
    assert_eq!(ranges.len(), 1, "inner-clip is nested inside clip-vp");
    let clip_len = ranges[0].len();
    assert_eq!(
        clip_len, 6,
        "clip-vp + inside-pan + inner-clip + inside-scale + inner-scroll + inner-scroll-body",
    );

    let s0 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, clip_len);
    assert_eq!(s0.clip_geometry, clip_geometry_full(rt.core().semantic_view()));

    // 1. Paint-only live_offset inside clip: StampKey hits, clip_geometry changes & matches full scan.
    let commits_before = rt.core().semantic_view().commits();
    pan_inside.set([12.0, -4.0]);
    rt.frame(0.0);
    assert_eq!(
        rt.core().semantic_view().commits(),
        commits_before,
        "live_offset must stay paint-only",
    );
    let s1 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, clip_len);
    assert_ne!(s1.clip_geometry, s0.clip_geometry);
    assert_eq!(s1.clip_geometry, clip_geometry_full(rt.core().semantic_view()));
    assert!(rt.a11y_update().is_some(), "live_offset inside clip must emit an a11y update");

    // 2. Paint-only live_scale inside nested clip: StampKey hits, clip_geometry changes & matches full scan.
    scale_inside.set(1.5);
    rt.frame(0.0);
    assert_eq!(
        rt.core().semantic_view().commits(),
        commits_before,
        "live_scale must stay paint-only",
    );
    let s2 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, clip_len);
    assert_ne!(s2.clip_geometry, s1.clip_geometry);
    assert_eq!(s2.clip_geometry, clip_geometry_full(rt.core().semantic_view()));
    assert!(rt.a11y_update().is_some(), "live_scale inside clip must emit an a11y update");

    // 3. Paint-only live_offset outside clip: StampKey hits, clip_geometry stays bit-identical.
    let outside_idx = rt
        .core()
        .semantic_view()
        .iter_slot_nodes()
        .find_map(|(i, n)| (n.key.is_none() && n.parent() == Some(0)).then_some(i))
        .expect("unkeyed live_offset sibling outside clip");
    assert!(!ranges[0].contains(&outside_idx));
    let outside_x_before = rt.core().semantic_view().drawn()[outside_idx][0];
    pan_outside.set([30.0, 15.0]);
    rt.frame(0.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    assert!(
        (rt.core().semantic_view().drawn()[outside_idx][0] - (outside_x_before + 30.0)).abs()
            < 1e-3,
        "outside live_offset node must actually move during paint",
    );
    let s3 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, clip_len);
    assert_eq!(s3.clip_geometry, s2.clip_geometry);
    assert_eq!(s3.clip_geometry, clip_geometry_full(rt.core().semantic_view()));
    assert!(rt.a11y_update().is_none(), "paint-only move outside clip must not emit an a11y update");

    // 4. Ancestor scroll without commit changes clip_geometry via root's ancestor scroll shift.
    let _stale = rt.update_if(|_, tx| {
        tx.scroll_to_instant("outer-scroll", 0.0, 40.0);
        false
    });
    rt.frame(0.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    let s4 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, clip_len);
    assert_ne!(s4.clip_geometry, s3.clip_geometry);
    assert_eq!(s4.clip_geometry, clip_geometry_full(rt.core().semantic_view()));
    assert!(rt.a11y_update().is_some(), "ancestor scroll must update clipped bounds");

    // 5. Inner scroller inside clip without commit changes clip_geometry via node's own scroll shift.
    let _stale = rt.update_if(|_, tx| {
        tx.scroll_to_instant("inner-scroll", 0.0, 25.0);
        false
    });
    rt.frame(0.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    let s5 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, clip_len);
    assert_ne!(s5.clip_geometry, s4.clip_geometry);
    assert_eq!(s5.clip_geometry, clip_geometry_full(rt.core().semantic_view()));
    assert!(rt.a11y_update().is_some(), "inner scroll inside clip must emit an a11y update");

    // 6. Structural commit adding a child inside clip invalidates StampKey and expands range.
    rt.update(|s, _| s.extra_child = true);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    assert!(!last_stamp_stats().cache_hit);
    let expanded = cached_clip_ranges(&rt);
    assert_eq!(expanded.len(), 1);
    assert_eq!(expanded[0].len(), clip_len + 1);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, clip_len + 1);

    // 7. Disabling outer clip exposes only inner-clip as a 2-node top-level range, matching full scan.
    rt.update(|s, _| s.clip_enabled = false);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    assert!(!last_stamp_stats().cache_hit);
    let inner_only = cached_clip_ranges(&rt);
    assert_eq!(inner_only.len(), 1);
    assert_eq!(inner_only[0].len(), 2, "inner-clip + inside-scale");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
    assert!(last_stamp_stats().cache_hit);
    assert_eq!(last_stamp_stats().clip_scan_nodes, 2);
    assert_eq!(
        compute(&mut rt.core_mut().semantic_host()).clip_geometry,
        clip_geometry_full(rt.core().semantic_view()),
    );
}

#[test]
fn live_layout_tick_reuses_cached_urgent_props_without_recomputing() {
    struct S {
        w: Live<f32>,
        expanded: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 200.0)
            .child(el().key("pane").w(120.0).h(40.0).live_width(&s.w))
            .child(
                el().key("toggle")
                    .role("button")
                    .label("Menu")
                    .expanded(s.expanded)
                    .size(100.0, 24.0),
            )
    }

    let w = Live::new(120.0f32);
    let mut rt = Runtime::new(
        S {
            w: w.clone(),
            expanded: false,
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.a11y_activate("UrgentDecoupled");
    let _ = rt.a11y_update().expect("initial TreeUpdate");
    assert!(last_stamp_stats().urgent_recomputed);
    let s0 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().cache_hit);
    assert!(!last_stamp_stats().urgent_recomputed);

    // Mutate live_width: bumps live_layout_gen without a commit or live_text_gen bump.
    let commits_before = rt.core().semantic_view().commits();
    let layout_before = rt.core().semantic_view().live_layout_gen();
    w.set(180.0);
    rt.frame(0.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    assert_ne!(rt.core().semantic_view().live_layout_gen(), layout_before);

    let s1 = compute(&mut rt.core_mut().semantic_host());
    assert!(
        !last_stamp_stats().cache_hit,
        "live_layout change invalidates StampKeyId"
    );
    assert!(
        !last_stamp_stats().urgent_recomputed,
        "live_layout-only tick must reuse cached urgent_props without re-scanning urgent properties"
    );
    assert_eq!(s1.urgent_props, s0.urgent_props);
    assert_eq!(
        s1.urgent_props,
        urgent_a11y_props_hash(rt.core().semantic_view())
    );

    // Commit changing expanded must recompute urgent_props in the single stamp pass.
    rt.update(|s, _| s.expanded = true);
    rt.frame(0.0);
    let s2 = compute(&mut rt.core_mut().semantic_host());
    assert!(last_stamp_stats().urgent_recomputed);
    assert_ne!(s2.urgent_props, s1.urgent_props);
    assert_eq!(
        s2.urgent_props,
        urgent_a11y_props_hash(rt.core().semantic_view())
    );
}
#[test]
fn part_b3_drawn_gen_and_stamp_parity_across_paint_live_scroll_prune_and_urgent_cache() {
    struct S {
        accent_on: bool,
        show_exiting: bool,
        expanded: bool,
        off: Live<[f32; 2]>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let swatch_color = if s.accent_on {
            crate::Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }
        } else {
            crate::Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 }
        };
        let mut scroller = col()
            .key("scroller")
            .scroll(ScrollSpec::default())
            .size(220.0, 100.0);
        for i in 0..12 {
            scroller = scroller.child(
                text(format!("Row {i}"))
                    .key(format!("r-{i}"))
                    .size(200.0, 24.0),
            );
        }
        let mut root = col()
            .key("root")
            .size(320.0, 260.0)
            .child(el().key("swatch").fill(swatch_color).size(40.0, 40.0))
            .child(
                el().key("mover")
                    .live_offset(&s.off)
                    .size(40.0, 20.0),
            )
            .child(scroller)
            .child(
                el().key("toggle")
                    .role("button")
                    .label("Details")
                    .expanded(s.expanded)
                    .size(100.0, 24.0),
            );
        if s.show_exiting {
            root = root.child(
                text("Leaving")
                    .key("leaving")
                    .transition(crate::Transition::opacity())
                    .size(80.0, 18.0),
            );
        }
        root
    }

    let off = Live::new([0.0f32, 0.0]);
    let mut rt = Runtime::new(
        S {
            accent_on: false,
            show_exiting: true,
            expanded: false,
            off: off.clone(),
        },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.a11y_activate("PartB3");
    let _ = rt.a11y_update().expect("initial TreeUpdate");

    // 1. Paint-only color animation: while animating settles `true -> false`, `drawn_gen` stays
    //    constant (matching `drawn_geometry_sig`) and `a11y_update()` returns `None` without a walk.
    rt.update(|s, tx| {
        s.accent_on = true;
        tx.color_motion(crate::Spring::snappy(0.2, 0.0));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().semantic_view().animating(), "color transition should be animating");
    let _ = rt.a11y_update().expect("commit TreeUpdate");
    let gen_before = rt.core().semantic_view().drawn_gen();
    let sig_before = super::drawn_geometry_sig(rt.core().semantic_view());
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
        if !rt.core().semantic_view().animating() {
            break;
        }
    }
    assert!(!rt.core().semantic_view().animating(), "color animation should settle");
    assert_eq!(rt.core().semantic_view().drawn_gen(), gen_before);
    assert_eq!(super::drawn_geometry_sig(rt.core().semantic_view()), sig_before);
    assert!(
        rt.a11y_update().is_none(),
        "animating true -> false with unchanged drawn_gen must short-circuit to None"
    );

    // 2. `Live` offset mutating `drawn` bumps `drawn_gen` in lockstep with `drawn_geometry_sig`.
    off.set([18.0, 6.0]);
    rt.frame(0.0);
    let gen_after_live = rt.core().semantic_view().drawn_gen();
    assert_ne!(gen_after_live, gen_before, "Live offset must bump drawn_gen");
    assert_ne!(
        super::drawn_geometry_sig(rt.core().semantic_view()),
        sig_before,
        "Live offset must change reference drawn_geometry_sig"
    );

    // 3. `PoseOnly` scroll mutating `drawn` bumps `drawn_gen` and preserves parity.
    let gen_pre_scroll = rt.core().semantic_view().drawn_gen();
    let sig_pre_scroll = super::drawn_geometry_sig(rt.core().semantic_view());
    rt.wheel(110.0, 90.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert_ne!(
        rt.core().semantic_view().drawn_gen(),
        gen_pre_scroll,
        "scroll moving drawn boxes must bump drawn_gen"
    );
    assert_ne!(
        super::drawn_geometry_sig(rt.core().semantic_view()),
        sig_pre_scroll
    );
    let _ = rt.a11y_update().expect("scroll TreeUpdate");

    // 4. `prune_exited` invalidates `Stamp` via `nodes_gen` and `exiting_len`.
    rt.update(|s, _| s.show_exiting = false);
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("exit start TreeUpdate");
    let stamp_exiting = compute(&mut rt.core_mut().semantic_host());
    assert!(stamp_exiting.exiting_len > 0, "expected active exiting node");
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
        let sv = rt.core().semantic_view();
        if sv.exiting_len() == 0 && sv.present_count() == sv.live_len() {
            break;
        }
    }
    let stamp_pruned = compute(&mut rt.core_mut().semantic_host());
    assert_eq!(stamp_pruned.exiting_len, 0);
    assert_ne!(stamp_pruned.nodes_gen, stamp_exiting.nodes_gen);
    assert_ne!(stamp_pruned, stamp_exiting);
    let _ = rt.a11y_update();

    // 5. `dirty_state_for_turn` populates `urgent_cache` so the immediately following
    //    `a11y_update()` (`update_with_revision` -> `stamp::compute`) reuses it without re-folding.
    rt.update(|s, _| s.expanded = true);
    rt.frame(0.0);
    let dirty = super::super::dirty_state_for_turn(rt.core().semantic_view(), false);
    assert!(
        dirty.urgent_semantic_dirty,
        "toggling expanded must classify as urgent_semantic_dirty"
    );
    let _ = rt.a11y_update().expect("expanded TreeUpdate");
    assert!(
        !last_stamp_stats().urgent_recomputed,
        "stamp::compute must reuse urgent_cache populated by dirty_state_for_turn"
    );
    let stamp_final = compute(&mut rt.core_mut().semantic_host());
    let view = rt.core().semantic_view();
    assert_eq!(stamp_final.urgent_props, urgent_a11y_props_hash(view));
    assert_eq!(stamp_final.semantic_content, super::semantic_content_hash(view));
}
