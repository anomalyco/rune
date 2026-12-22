//! Strict `PaintKeep` parity tests verifying subtree-scoped gating for offscreen subtree pruning,
//! contiguous sibling bulk coalescing, and sparse `SCAN_DYNAMIC_EXCL` clean-own spans.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use super::copy::{reset_sibling_bulk_copy_stats, sibling_bulk_copy_stats};
use super::layout_shift::offscreen::take_offscreen_subtree_skip_ranges;
use super::layout_shift_tests::{assert_triple_parity, make_triple, rgb, step_triple};
use std::cell::Cell;
use std::rc::Rc;

use super::{SCAN_CLEAN, SCAN_DYNAMIC_EXCL, SCAN_KEEP, SCAN_LIFTED_EXCL};
use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use crate::render::Instance;
use crate::{
    Color, Cx, Cycle, DotCycle, DotCycleDot, El, Env, GrowthSpec, LoopSpec, Runtime, ScrollSpec,
    col, el, row,
};

fn key_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn sticky_tail_box(vp_key: &str, h: f32) -> El {
    // Keep the sticky node last among siblings so `layer_paint_order` stays empty (`tree_order == false`).
    col()
        .key(vp_key)
        .w_full()
        .h(h)
        .scroll(ScrollSpec::default())
        .child(el().w_full().h(120.0).fill(rgb(0.09, 0.10, 0.12)))
        .child(
            el().key(format!("{vp_key}-sticky"))
                .w_full()
                .h(16.0)
                .fill(rgb(0.18, 0.24, 0.34))
                .sticky_top(0.0),
        )
}

#[test]
fn offscreen_subtree_skip_fires_with_unrelated_sticky_loop_and_retained_layer() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone)]
    struct State {
        tick: u32,
        spacer_tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let dirty = if s.tick % 2 == 0 {
            rgb(0.20, 0.22, 0.26)
        } else {
            rgb(0.26, 0.28, 0.34)
        };
        let spacer_fill = if s.spacer_tick % 2 == 0 {
            rgb(0.08, 0.09, 0.10)
        } else {
            rgb(0.11, 0.12, 0.14)
        };
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.05, 0.06, 0.08))
            .child(sticky_tail_box("other-sticky-vp", 40.0))
            .child(
                row()
                    .w_full()
                    .h(20.0)
                    .child(
                        el().key("other-spinner")
                            .size(12.0, 12.0)
                            .fill(Color::WHITE)
                            .looping(LoopSpec::rotation(1.0)),
                    )
                    .child(
                        el().key("other-retained")
                            .size(16.0, 16.0)
                            .fill(rgb(0.30, 0.20, 0.40))
                            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9101))),
                    ),
            )
            .child(
                col()
                    .key("main-vp")
                    .w_full()
                    .h(120.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("main-list")
                            .w_full()
                            .child(el().key("spacer").w_full().h(400.0).fill(spacer_fill))
                            .child(
                                col().key("off-plain").w_full().h(30.0).fill(dirty).child(
                                    el().key("off-plain-child")
                                        .size(20.0, 10.0)
                                        .fill(Color::WHITE),
                                ),
                            )
                            .child(
                                col()
                                    .key("off-sticky-wrap")
                                    .w_full()
                                    .h(30.0)
                                    .fill(dirty)
                                    .child(
                                        el().key("off-sticky-inner")
                                            .w_full()
                                            .h(12.0)
                                            .fill(Color::WHITE)
                                            .sticky_top(0.0),
                                    ),
                            )
                            .child(
                                col()
                                    .key("off-loop-wrap")
                                    .w_full()
                                    .h(30.0)
                                    .fill(dirty)
                                    .child(
                                        el().key("off-loop-inner")
                                            .size(10.0, 10.0)
                                            .fill(Color::WHITE)
                                            .looping(LoopSpec::rotation(1.0)),
                                    ),
                            ),
                    ),
            )
    }

    let mut rts = make_triple(
        State {
            tick: 0,
            spacer_tick: 0,
        },
        view,
        (320.0, 200.0),
        1.0,
        false,
    );
    rts[1].set_paint_keep_strict(true);
    assert!(rts[1].tree.has_sticky, "expected unrelated sticky node");
    assert!(
        !rts[1].motion.loops_is_empty(),
        "expected unrelated active loop"
    );
    assert!(
        !rts[1].paint.needs_tree_order(),
        "tail sticky nodes must stay in tree order"
    );

    let off_plain = key_idx(&rts[1], "off-plain");
    let off_plain_child = key_idx(&rts[1], "off-plain-child");
    let off_sticky_wrap = key_idx(&rts[1], "off-sticky-wrap");
    let off_sticky_inner = key_idx(&rts[1], "off-sticky-inner");
    let off_loop_wrap = key_idx(&rts[1], "off-loop-wrap");
    let off_loop_inner = key_idx(&rts[1], "off-loop-inner");

    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.tick = 1;
        });
    }
    rts[0].frame(1.0 / 60.0);
    let _ = take_offscreen_subtree_skip_ranges();
    rts[1].frame(1.0 / 60.0);
    let skips = take_offscreen_subtree_skip_ranges();
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);

    assert!(
        skips
            .iter()
            .any(|&(s, e)| s == off_plain && e == off_plain_child + 1),
        "plain offscreen subtree must skip even with sticky/loop/retained elsewhere; got {skips:?}",
    );
    for (name, idx) in [
        ("off-sticky-wrap", off_sticky_wrap),
        ("off-sticky-inner", off_sticky_inner),
        ("off-loop-wrap", off_loop_wrap),
        ("off-loop-inner", off_loop_inner),
    ] {
        assert!(
            skips.iter().all(|&(s, e)| idx < s || idx >= e),
            "{name} must not be skipped by try_skip_offscreen_subtree; got {skips:?}",
        );
    }
    assert_triple_parity(&rts, "offscreen-skip-unrelated-globals");
    assert_eq!(
        rts[1].scroll.sticky_frame, rts[2].scroll.sticky_frame,
        "skipped offscreen subtree must preserve sticky_frame parity",
    );

    // Next frame: switch copied runtime into strict self-verify mode and mutate only the visible
    // spacer so the skipped `off-plain` record is verified against a fresh paint.
    rts[1].set_paint_keep_copies(false);
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.spacer_tick = 1;
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_eq!(
        rts[1].paint_keep_mismatches(),
        0,
        "skipped offscreen record failed strict verify"
    );
    assert_triple_parity(&rts, "offscreen-skip-post-verify");
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn offscreen_subtree_skip_preserves_retained_capture_overscan_and_stamps_slot() {
    #[derive(Clone)]
    struct State {
        tick: u32,
        vis_tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let dirty = if s.tick % 2 == 0 {
            rgb(0.20, 0.25, 0.30)
        } else {
            rgb(0.28, 0.33, 0.40)
        };
        let vis_fill = if s.vis_tick % 2 == 0 {
            rgb(0.14, 0.16, 0.20)
        } else {
            rgb(0.18, 0.20, 0.24)
        };
        let spec = RetainedLayerSpec::new(RetainedLayerId(9104)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 2_500.0), 0.0),
        );
        let mut list = col().key("ret-list").w_full();
        list = list.child(el().key("ret-head").w_full().h(16.0).fill(vis_fill));
        for i in 0..4 {
            list = list.child(
                el().key(format!("rs-{i}"))
                    .w_full()
                    .h(16.0)
                    .fill(rgb(0.16, 0.18, 0.22)),
            );
        }
        list = list
            .child(
                el().key("ret-pad")
                    .w_full()
                    .h(220.0)
                    .fill(rgb(0.10, 0.12, 0.14)),
            )
            .child(
                col()
                    .key("ret-overscan")
                    .w_full()
                    .h(30.0)
                    .fill(dirty)
                    .child(
                        el().key("ret-overscan-child")
                            .size(20.0, 10.0)
                            .fill(Color::WHITE),
                    ),
            )
            .child(
                el().key("ret-gap")
                    .w_full()
                    .h(1_100.0)
                    .fill(rgb(0.08, 0.09, 0.10)),
            )
            .child(
                col().key("ret-far").w_full().h(30.0).fill(dirty).child(
                    el().key("ret-far-child")
                        .size(20.0, 10.0)
                        .fill(Color::WHITE),
                ),
            );

        el().w_full().h_full().fill(rgb(0.04, 0.05, 0.07)).child(
            col()
                .key("ret-vp")
                .absolute(0.0, 0.0)
                .size(200.0, 120.0)
                .fill(rgb(0.05, 0.06, 0.08))
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list)
                .retained_layer(spec),
        )
    }

    let mut rts = make_triple(
        State {
            tick: 0,
            vis_tick: 0,
        },
        view,
        (240.0, 160.0),
        1.0,
        false,
    );
    rts[1].set_paint_keep_strict(true);
    let overscan = key_idx(&rts[1], "ret-overscan");
    let far = key_idx(&rts[1], "ret-far");
    let far_child = key_idx(&rts[1], "ret-far-child");

    assert!(
        rts[1]
            .present_layer_content(RetainedLayerId(9104))
            .is_some(),
        "expected eligible retained scroll capture",
    );
    assert_ne!(
        rts[1].paint.keep.or_init().recs[overscan].capture_slot(),
        0,
        "overscan row must carry non-zero capture slot",
    );

    // Frame 1: mutate `ret-overscan` (below 120pt vp, inside ~1144pt `cull_rect_px`) and `ret-far`
    // (past `cull_rect_px`). Only `ret-far` may skip; `rs-0..rs-3` stay coalesced inside the slot.
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.tick = 1;
        });
    }
    rts[0].frame(1.0 / 60.0);
    let _ = take_offscreen_subtree_skip_ranges();
    reset_sibling_bulk_copy_stats();
    rts[1].frame(1.0 / 60.0);
    let skips = take_offscreen_subtree_skip_ranges();
    let (bulk_copies, absorbed) = sibling_bulk_copy_stats();
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);

    assert!(
        skips.iter().any(|&(s, e)| s == far && e == far_child + 1),
        "row strictly beyond retained cull_rect_px must skip; got {skips:?}",
    );
    assert!(
        skips.iter().all(|&(s, e)| overscan < s || overscan >= e),
        "overscan row inside retained cull_rect_px must NOT be skipped; got {skips:?}",
    );
    assert!(rts[1].paint.seen[overscan], "overscan row must remain seen");
    assert!(!rts[1].paint.seen[far], "far row must remain unseen");
    assert!(
        bulk_copies >= 1 && absorbed >= 4,
        "clean siblings sharing a retained capture slot must coalesce (bulk={bulk_copies}, absorbed={absorbed})",
    );
    let slot_overscan = rts[1].paint.keep.or_init().recs[overscan].capture_slot();
    let slot_far = rts[1].paint.keep.or_init().recs[far].capture_slot();
    let slot_far_child = rts[1].paint.keep.or_init().recs[far_child].capture_slot();
    assert_ne!(
        slot_far, 0,
        "skipped retained row must be stamped and rebased to a live slot"
    );
    assert_eq!(slot_far, slot_overscan);
    assert_eq!(slot_far_child, slot_overscan);
    let c1 = rts[1]
        .present_layer_content(RetainedLayerId(9104))
        .expect("copied content");
    let c2 = rts[2]
        .present_layer_content(RetainedLayerId(9104))
        .expect("fresh content");
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&c1.instances),
        bytemuck::cast_slice::<Instance, u8>(&c2.instances),
        "retained layer instances diverged from fresh paint",
    );
    assert_triple_parity(&rts, "retained-overscan-offscreen-skip");

    // Frame 2: strict self-verify on the stamped skipped record.
    rts[1].set_paint_keep_copies(false);
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.vis_tick = 1;
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_eq!(
        rts[1].paint_keep_mismatches(),
        0,
        "retained skipped record failed strict verify"
    );
    assert_triple_parity(&rts, "retained-overscan-post-verify");
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn sibling_bulk_copy_scoped_with_sticky_retained_and_row_dy() {
    #[derive(Clone)]
    struct State {
        active: usize,
        grow_h: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let items = (0..18).map(|i| {
            let fill = if i == s.active {
                rgb(0.85, 0.35, 0.20)
            } else {
                rgb(0.16, 0.18, 0.22)
            };
            let base = el().key(format!("item-{i}")).w_full().h(10.0).fill(fill);
            match i {
                5 => base.retained_layer(RetainedLayerSpec::new(RetainedLayerId(9103))),
                17 => base.sticky_top(0.0),
                _ => base,
            }
        });
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.04, 0.05, 0.07))
            .child(sticky_tail_box("other-sticky-vp", 40.0))
            .child(
                el().key("other-retained")
                    .size(12.0, 12.0)
                    .fill(rgb(0.30, 0.20, 0.40))
                    .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9102))),
            )
            .child(col().key("rows").w_full().children(items))
            .child(
                col()
                    .key("grow-box")
                    .absolute(0.0, 260.0)
                    .size(200.0, 120.0)
                    .growth(GrowthSpec::default())
                    .child(
                        el().key("g-0")
                            .w_full()
                            .h(s.grow_h)
                            .fill(rgb(0.2, 0.2, 0.2)),
                    )
                    .child(el().key("g-1").w_full().h(16.0).fill(rgb(0.25, 0.25, 0.25)))
                    .child(el().key("g-2").w_full().h(16.0).fill(rgb(0.25, 0.25, 0.25))),
            )
    }

    let mut rts = make_triple(
        State {
            active: 0,
            grow_h: 16.0,
        },
        view,
        (320.0, 400.0),
        1.0,
        false,
    );
    rts[1].set_paint_keep_strict(true);

    // Frame 1: warm `same_topo` and `k.end`.
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.active = 10;
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);

    // Frame 2: mutate `active` 10 -> 11 and start growth on `g-0` so `row_dy` is non-empty on `g-1..g-2`.
    // Clean runs in `rows`: [0..5] (5), [6..10] (4), [12..17] (5) -> 3 bulk copies, 14 absorbed.
    // `item-5` (retained root), `item-17` (sticky), and `g-1..g-2` (row_dy != 0) must not coalesce.
    for r in &mut rts {
        r.update(|s, _| {
            s.active = 11;
            s.grow_h = 48.0;
        });
    }
    rts[0].frame(1.0 / 60.0);
    reset_sibling_bulk_copy_stats();
    rts[1].frame(1.0 / 60.0);
    let (bulk_copies, absorbed) = sibling_bulk_copy_stats();
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);

    let g1 = key_idx(&rts[1], "g-1");
    assert!(rts[1].tree.has_sticky && rts[1].tree.has_retained_layer);
    assert!(
        !rts[1].paint.needs_tree_order(),
        "tail sticky nodes must stay in tree order"
    );
    assert!(
        !rts[1].paint.row_dy.is_empty(),
        "expected active growth row_dy"
    );
    assert_ne!(
        rts[1].paint.row_dy_at(g1),
        0.0,
        "expected g-1 shifted by row_dy"
    );
    assert_eq!(
        bulk_copies, 3,
        "expected 3 coalesced runs separated by retained/dirty/sticky"
    );
    assert_eq!(
        absorbed, 14,
        "expected 14 clean siblings absorbed without crossing barriers"
    );
    assert_eq!(rts[1].paint_keep_mismatches(), 0);
    assert_eq!(rts[1].scroll.sticky_frame, rts[2].scroll.sticky_frame);
    assert_triple_parity(&rts, "sibling-bulk-copy-scoped");

    // Direct guard check: non-zero `row_dy` or `row_phase_pt` on a clean sibling blocks coalescing.
    let item0 = key_idx(&rts[1], "item-0");
    let r0 = rts[1].paint.keep.or_init().prev[item0];
    let n = rts[1].tree.nodes.len();
    assert!(
        rts[1]
            .core()
            .can_coalesce_keep_siblings(item0, item0, r0, r0.inh, 0, false, false)
    );
    rts[1].paint.row_dy.resize(n, 0.0);
    rts[1].paint.row_dy[item0] = 2.0;
    assert!(
        !rts[1]
            .core()
            .can_coalesce_keep_siblings(item0, item0, r0, r0.inh, 0, false, false)
    );
    rts[1].paint.row_dy[item0] = 0.0;
    rts[1].paint.row_phase_pt.resize(n, 0.0);
    rts[1].paint.row_phase_pt[item0] = 0.25;
    assert!(
        !rts[1]
            .core()
            .can_coalesce_keep_siblings(item0, item0, r0, r0.inh, 0, false, false)
    );
}

#[test]
fn fast_clean_own_runs_with_sparse_spinner_and_excludes_spinner() {
    #[derive(Clone)]
    struct State {
        active: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.05, 0.06, 0.08))
            .child(
                el().key("spinner")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0)),
            )
            .child(col().key("rows").w_full().children((0..30).map(|i| {
                let fill = if i == s.active {
                    rgb(0.85, 0.35, 0.20)
                } else {
                    rgb(0.16, 0.18, 0.22)
                };
                el().key(format!("c-{i}")).w_full().h(8.0).fill(fill)
            })))
    }

    let env = Env::new(true, 1.0);
    let mut rt_copy = Runtime::new(State { active: 0 }, view, (320.0, 300.0), env);
    let mut rt_fresh = Runtime::new(State { active: 0 }, view, (320.0, 300.0), env);
    rt_copy.set_system_reduced_motion(false);
    rt_fresh.set_system_reduced_motion(false);
    rt_copy.set_paint_keep_strict(true);
    rt_copy.set_paint_keep_copies(true);
    rt_copy.frame(0.0);
    rt_fresh.frame(0.0);

    // Frame 1: warm `same_topo` and `k.end`.
    for r in [&mut rt_copy, &mut rt_fresh] {
        r.update(|s, tx| {
            tx.instant();
            s.active = 10;
        });
    }
    rt_copy.frame(1.0 / 60.0);
    rt_fresh.paint.keep.or_insert().off_once = true;
    rt_fresh.frame(1.0 / 60.0);

    // Frame 2: steady-state commit must stay on `fast_clean_own` while excluding the spinner.
    for r in [&mut rt_copy, &mut rt_fresh] {
        r.update(|s, tx| {
            tx.instant();
            s.active = 11;
        });
    }
    rt_copy.frame(1.0 / 60.0);
    rt_fresh.paint.keep.or_insert().off_once = true;
    rt_fresh.frame(1.0 / 60.0);

    let spinner = key_idx(&rt_copy, "spinner");
    let clean = key_idx(&rt_copy, "c-20");
    let k = rt_copy.paint.keep.or_init();
    assert!(
        !rt_copy.motion.loops_is_empty(),
        "expected active spinner loop"
    );
    assert!(k.last_same_topo_fast, "expected same_topo_known");
    assert!(
        k.last_clean_span_fast,
        "fast_clean_own must stay active with a sparse spinner"
    );
    assert_ne!(
        k.scan_flags[spinner] & SCAN_DYNAMIC_EXCL,
        0,
        "spinner must be marked SCAN_DYNAMIC_EXCL"
    );
    assert_eq!(
        k.scan_flags[spinner] & (SCAN_KEEP | SCAN_CLEAN),
        0,
        "spinner must still miss"
    );
    assert_eq!(
        k.scan_flags[clean] & SCAN_DYNAMIC_EXCL,
        0,
        "clean sibling must stay unmarked"
    );
    assert_ne!(
        k.scan_flags[clean] & SCAN_CLEAN,
        0,
        "clean sibling must stay SCAN_CLEAN"
    );
    assert_eq!(rt_copy.paint_keep_mismatches(), 0);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&rt_copy.instances),
        bytemuck::cast_slice::<Instance, u8>(&rt_fresh.instances),
        "fast_clean_own with spinner must match fresh paint bit-for-bit",
    );
}

const TEST_DOT_STOPS: &[(f32, f32)] = &[(0.0, 1.0), (0.5, 0.2), (1.0, 1.0)];
const TEST_DOTS: &[DotCycleDot] = &[DotCycleDot {
    x: 4.0,
    y: 4.0,
    size: 2.0,
    radius: 0.5,
    still: 0.5,
    cycle: Some(Cycle {
        period: 1.0,
        phase: 0.0,
        stops: TEST_DOT_STOPS,
        still: 0.5,
        fps: 30.0,
    }),
}];

fn test_dot_spinner(key: &'static str) -> El {
    el().key(key)
        .size(12.0, 12.0)
        .pixel_snap(false)
        .dot_cycle(DotCycle {
            view: 12.0,
            color: Color::WHITE,
            fps: 30.0,
            dots: TEST_DOTS,
            essential: false,
        })
}

fn build_triple_non_commit<S: 'static>(rts: &mut [Runtime<S>; 3], dt: f64) {
    for r in rts.iter_mut() {
        r.clock += dt;
        r.paint.keep.or_insert().frame += 1;
    }
    let _ = rts[0].build();
    let _ = rts[1].build();
    rts[2].paint.keep.or_insert().off_once = true;
    let _ = rts[2].build();
}

#[test]
fn global_gates_scoped_with_versioned_shape_raised_node_and_dot_cycle() {
    #[derive(Clone)]
    struct State {
        active: u32,
        show_raise: bool,
        rev: Rc<Cell<u64>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let badge = el()
            .key("raised-badge")
            .size(16.0, 16.0)
            .fill(rgb(0.90, 0.25, 0.20));
        let badge = if s.show_raise { badge.raise() } else { badge };
        let rev = Rc::clone(&s.rev);
        let spark = crate::memo("spark", 0u8, move || {
            let rev_c = Rc::clone(&rev);
            el().key("spark")
                .size(80.0, 12.0)
                .fill(rgb(0.10, 0.12, 0.16))
                .shape_with_rev(rev, move |[_w, h], _, sh| {
                    let bars = (rev_c.get() % 3) + 1;
                    let mut out = sh;
                    for b in 0..bars {
                        out = out.rect(
                            [b as f32 * 10.0, 2.0, 6.0, (h - 4.0).max(2.0)],
                            rgb(0.20, 0.72, 0.44),
                        );
                    }
                    out
                })
        });
        let ticker_fill = if s.active % 2 == 0 {
            rgb(0.25, 0.45, 0.85)
        } else {
            rgb(0.85, 0.55, 0.20)
        };
        let mut rows = col().key("rows").w_full();
        for i in 0..6 {
            rows = rows.child(el().key(format!("row-{i}")).w_full().h(8.0).fill(rgb(0.16, 0.18, 0.22)));
        }
        rows = rows.child(
            row()
                .key("spin-row")
                .w_full()
                .h(14.0)
                .child(test_dot_spinner("dot-spinner")),
        );
        for i in 6..12 {
            rows = rows.child(el().key(format!("row-{i}")).w_full().h(8.0).fill(rgb(0.16, 0.18, 0.22)));
        }
        rows = rows.child(el().key("ticker").w_full().h(10.0).fill(ticker_fill));
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.05, 0.06, 0.08))
            .child(badge)
            .child(spark)
            .child(rows)
    }

    let rev = Rc::new(Cell::new(0u64));
    let mut rts = make_triple(
        State {
            active: 0,
            show_raise: true,
            rev: Rc::clone(&rev),
        },
        view,
        (320.0, 400.0),
        1.0,
        false,
    );

    // Frame 1: warm `k.end`, `same_topo`, and `prev_dot_cycles`.
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.active = 1;
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_triple_parity(&rts, "scoped-gates-warm");

    // Frame 2: same-topology commit with `shape_with_rev`, `.raise()`, `tree_order`, and `DotCycle`.
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.active = 2;
        });
    }
    reset_sibling_bulk_copy_stats();
    step_triple(&mut rts, 1.0 / 30.0);
    let (bulk_copies, absorbed) = sibling_bulk_copy_stats();
    let badge_idx = key_idx(&rts[1], "raised-badge");
    let spark_idx = key_idx(&rts[1], "spark");
    let row0_idx = key_idx(&rts[1], "row-0");
    {
        let k = rts[1].paint.keep.or_init();
        assert!(rts[1].tree.has_raise, "expected active .raise() node");
        assert!(rts[1].paint.needs_tree_order(), "expected tree_order == true");
        assert!(rts[1].tree.has_versioned_shapes(), "expected versioned shape");
        assert!(!k.prev_dot_cycles.is_empty(), "expected recorded prev_dot_cycles");
        assert!(k.last_same_topo_fast, "expected same_topo_known");
        assert!(
            k.last_clean_span_fast,
            "fast_clean_own must stay active with shape_with_rev, .raise(), and DotCycle",
        );
        assert_ne!(k.scan_flags[badge_idx] & SCAN_LIFTED_EXCL, 0);
        assert_eq!(k.scan_flags[row0_idx] & SCAN_LIFTED_EXCL, 0);
        assert_ne!(k.scan_flags[row0_idx] & SCAN_CLEAN, 0);
        assert_ne!(k.scan_flags[spark_idx] & SCAN_CLEAN, 0);
    }
    assert_eq!(bulk_copies, 2, "expected 2 bulk runs around spin-row");
    assert_eq!(absorbed, 12, "expected all 12 clean sibling rows absorbed");
    assert_triple_parity(&rts, "scoped-gates-commit");

    // Non-commit frames: the first syncs `prev_paint_epoch` past `rts[2]`'s Frame 2 commit; the
    // second hits `fast_clean_own` without any commit while ticking the `DotCycle` clock.
    build_triple_non_commit(&mut rts, 1.0 / 30.0);
    assert_triple_parity(&rts, "scoped-gates-non-commit-sync");
    let gen_before = rts[1].tree.nodes_gen();
    build_triple_non_commit(&mut rts, 1.0 / 30.0);
    assert_eq!(rts[1].tree.nodes_gen(), gen_before);
    {
        let k = rts[1].paint.keep.or_init();
        assert!(k.last_same_topo_fast, "non-commit frame must hit same_topo_known");
        assert!(k.last_clean_span_fast, "non-commit frame must hit fast_clean_own");
        assert!(k.last_kept >= 12, "non-commit frame must keep clean subtrees");
    }
    assert_triple_parity(&rts, "scoped-gates-non-commit-hit");

    // Non-commit revision bump on `shape_with_rev`: `fast_clean_own` stays active for the tree
    // while the versioned shape leaf is excluded, misses `SCAN_CLEAN`, and repaints cleanly.
    rev.set(1);
    build_triple_non_commit(&mut rts, 1.0 / 30.0);
    {
        let k = rts[1].paint.keep.or_init();
        assert!(k.last_clean_span_fast, "versioned shape rev bump must keep fast_clean_own active");
        assert_eq!(k.scan_flags[spark_idx] & SCAN_CLEAN, 0, "bumped shape_with_rev must repaint");
        assert_ne!(k.scan_flags[row0_idx] & SCAN_CLEAN, 0, "unrelated row must stay clean");
    }
    assert_triple_parity(&rts, "scoped-gates-rev-bump");

    // Dropping `.raise()` must transition cleanly back to non-lifted `fast_clean_own`.
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.show_raise = false;
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_triple_parity(&rts, "scoped-gates-drop-raise");
    build_triple_non_commit(&mut rts, 1.0 / 60.0);
    build_triple_non_commit(&mut rts, 1.0 / 60.0);
    assert!(
        rts[1].paint.keep.or_init().last_clean_span_fast,
        "fast_clean_own must resume after dropping .raise()",
    );
    assert_triple_parity(&rts, "scoped-gates-post-drop-raise");
}

#[test]
fn sibling_bulk_copy_respects_tree_order_paint_order_and_unsorted_dot_cycles() {
    #[derive(Clone)]
    struct State {
        active: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ticker_fill = if s.active % 2 == 0 {
            rgb(0.25, 0.45, 0.85)
        } else {
            rgb(0.85, 0.55, 0.20)
        };
        let mut rows = col().key("rows").w_full();
        for i in 0..4 {
            rows = rows.child(el().key(format!("r-{i}")).w_full().h(8.0).fill(rgb(0.16, 0.18, 0.22)));
        }
        rows = rows.child(
            row()
                .key("r-reordered")
                .w_full()
                .h(14.0)
                .paint_order(-1)
                .child(test_dot_spinner("spin-reordered")),
        );
        for i in 4..6 {
            rows = rows.child(el().key(format!("r-{i}")).w_full().h(8.0).fill(rgb(0.16, 0.18, 0.22)));
        }
        rows = rows.child(
            row()
                .key("r-spin")
                .w_full()
                .h(14.0)
                .child(test_dot_spinner("spin-mid")),
        );
        for i in 6..8 {
            rows = rows.child(el().key(format!("r-{i}")).w_full().h(8.0).fill(rgb(0.16, 0.18, 0.22)));
        }
        rows = rows.child(
            row()
                .key("r-early")
                .w_full()
                .h(14.0)
                .paint_order(-2)
                .child(test_dot_spinner("spin-early")),
        );
        for i in 8..11 {
            rows = rows.child(el().key(format!("r-{i}")).w_full().h(8.0).fill(rgb(0.16, 0.18, 0.22)));
        }
        rows = rows.child(el().key("ticker").w_full().h(10.0).fill(ticker_fill));
        col().w_full().h_full().fill(rgb(0.05, 0.06, 0.08)).child(rows)
    }

    let mut rts = make_triple(State { active: 0 }, view, (320.0, 400.0), 1.0, false);
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.active = 1;
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);

    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.active = 2;
        });
    }
    reset_sibling_bulk_copy_stats();
    step_triple(&mut rts, 1.0 / 30.0);
    let (bulk_copies, absorbed) = sibling_bulk_copy_stats();
    let k = rts[1].paint.keep.or_init();
    assert!(rts[1].paint.needs_tree_order());
    assert_eq!(k.prev_dot_cycles.len(), 3);
    assert!(
        k.prev_dot_cycles.windows(2).any(|w| w[0].node > w[1].node),
        "expected unsorted prev_dot_cycles under paint_order reordering",
    );
    assert_eq!(bulk_copies, 4, "expected 4 bulk runs split by paint_order and DotCycle barriers");
    assert_eq!(absorbed, 11, "expected all 11 normal sibling rows absorbed");
    assert_triple_parity(&rts, "tree-order-unsorted-dot-cycles");
}

#[test]
fn origin_stack_truncate_on_offscreen_bailout_and_fast_rect_parity() {
    use rune_motion::snap::SnapScale;
    use rune_runtime_paint::runtime::paint::build::pose::PresentedOriginStack;
    use super::layout_shift::offscreen::{offscreen_edges_rect_px, offscreen_node_rect_px};

    let s = 1.052_083_4_f32;
    let mut rt = Runtime::new(0u8, |tick, _| {
        col().key("root").size(200.0, 200.0)
            .child(el().key("vis").size(200.0, 260.0).shrink_by(0.0).fill(rgb(0.1, 0.1, 0.1 + 0.1 * f32::from(*tick))))
            .child(col().key("off").size(100.0, 40.0).shrink_by(0.0)
                .child(col().key("ok-child").size(40.0, 10.0).child(el().key("ok-grand").size(10.0, 5.0)))
                .child(el().key("bad-child").size(40.0, 10.0).opacity(0.5)))
    }, (200.0, 200.0), Env::new(true, s));
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    // Frame 1: run `keep_begin` with `k.on == true` so `k.end` is populated for `same_topo`.
    rt.update(|tick, tx| { tx.instant(); *tick = 1; });
    rt.frame(1.0 / 60.0);
    let (root_i, off_i, grand_i) = (key_idx(&rt, "root"), key_idx(&rt, "off"), key_idx(&rt, "ok-grand"));
    let core = rt.core_mut();
    let (root_id, off_id, grand_id) = (core.tree.node(root_i).id, core.tree.node(off_i).id, core.tree.node(grand_i).id);
    let p0 = core.scene.presented(off_id).expect("off presented");
    assert!(p0.rect.y >= 250.0);
    let n_nodes = core.tree.nodes.len();
    {
        let k = core.paint.keep.or_insert();
        (k.recording, k.on, k.in_lifted) = (true, true, false);
        k.recs[off_i].set_keep(true);
        let end = k.end[off_i] as usize;
        assert_eq!(end, off_i + 4);
        if k.scan_flags.len() < n_nodes { k.scan_flags.resize(n_nodes, SCAN_KEEP); }
        for f in &mut k.scan_flags[off_i..end] { *f |= SCAN_KEEP; }
    }
    let (pinh, snap, vp) = (core.paint.inh_scratch[root_i], SnapScale::new(s), [0.0, 0.0, 200.0 * s, 200.0 * s]);
    let pinh_clips = core.paint.inh_clips_of(&pinh);
    let mut origins = PresentedOriginStack::new();
    origins.seed(root_i, root_id, [11.0, 22.0], 0);
    assert!(origins.get(&core.scene, off_i, off_id, Some(root_i), true).is_some());
    for raw_blur in [0.0_f32, 2.0] {
        assert!(core.try_skip_offscreen_subtree(off_i, &p0, raw_blur, &mut origins, &pinh, pinh_clips, None, pinh.cold, pinh.clip_id, vp, s, snap, false).is_none());
        assert_eq!((origins.len(), origins.top_is(off_i)), (2, true));
    }
    assert!(origins.get_offscreen(&core.scene, grand_i, grand_id, Some(999), false, 2).is_some());
    assert_eq!((origins.len(), origins.top_is(off_i)), (2, true));
    origins.truncate(1);
    assert_eq!((origins.len(), origins.top_is(root_i)), (1, true));

    // Bit-exact `offscreen_edges_rect_px` fast path vs `offscreen_node_rect_px` (incl. ULP & 2^22).
    let (n, geom) = (core.tree.node(off_i), core.geom());
    for sc in [1.0_f32, 1.052_083_4, 1.25, 2.0] {
        let ss = SnapScale::new(sc);
        let hi_x = 8_380_080.0_f32 / ss.q();
        for &(x, y, w, h, dx, dy, rh) in &[
            (-0.0, -0.0, 100.0, 40.0, 0.0, 0.0, -1.0),
            (12.0 * 0.37, 1.0, 123.45, 40.0, 0.0, 0.0, -1.0),
            (hi_x, -hi_x, 100.0, 40.0, 0.0, 0.0, -1.0),
            (f32::NAN, 5.0, 100.0, 40.0, 0.0, 0.0, -1.0),
            (10.25, 20.5, 100.0, 40.0, 1.5, -0.5, 32.0),
        ] {
            let raw = ss.snap_edges_raw([x, y, x + w, y + h]);
            let mut p = p0;
            p.rect = rune_motion::Rect::from_edges(raw[0], raw[1], raw[2], raw[3]);
            let (rr, rsr) = offscreen_node_rect_px(&p, n, geom, dx, dy, rh, sc);
            let (fr, fsr) = offscreen_edges_rect_px(p.rect, raw, n, geom, dx, dy, rh, ss, true);
            assert_eq!(fr.map(f32::to_bits), rr.map(f32::to_bits), "sc={sc} x={x}");
            assert_eq!(fsr.map(f32::to_bits), rsr.map(f32::to_bits), "sc={sc} x={x}");
        }
    }
}
