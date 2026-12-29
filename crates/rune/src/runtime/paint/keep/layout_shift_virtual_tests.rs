//! Focused regression tests for cross-binade horizontal spring glide `KIND_RECT` width invariance
//! and `2.0x` right-aligned `.px(10.0)` virtual badge `ShiftRec::bounds` clearance.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::borrow::Cow;

use super::layout_shift::offscreen::take_deferred_cull_skip_ranges;
use super::layout_shift_tests::{assert_triple_parity, make_triple, rgb, step_triple};
use crate::{
    Color, Cx, DotCycle, DotCycleDot, El, GrowthSpec, ScrollSpec, Spring, TextStyle, col, el, row,
    text,
};

#[test]
fn cross_binade_640pt_spring_glide_kind_rect_width_invariant_1_5x() {
    #[derive(Clone)]
    struct GlideState {
        shift_x: f32,
    }

    fn view(s: &GlideState, _: &mut Cx<GlideState>) -> El {
        let card = el()
            .key("card-640")
            .w(640.0)
            .h(80.0)
            .radius(8.0)
            .fill(rgb(0.16, 0.19, 0.24));
        row()
            .w(1200.0)
            .h(240.0)
            .fill(rgb(0.08, 0.09, 0.11))
            .child(
                el().key("pad")
                    .w(s.shift_x)
                    .h(240.0)
                    .motion(Spring::new(0.42, 0.0)),
            )
            .child(
                col()
                    .key("pane")
                    .w(680.0)
                    .h(240.0)
                    .px(20.0)
                    .py(20.0)
                    .motion(Spring::new(0.42, 0.0))
                    .fill(rgb(0.10, 0.11, 0.14))
                    .child(card),
            )
    }

    let mut rts = make_triple(GlideState { shift_x: 0.0 }, view, (1200.0, 240.0), 1.5, true);
    for r in &mut rts {
        r.update(|s, _| s.shift_x = 240.0);
    }

    let expected_w_bits = 960.0_f32.to_bits();
    for step in 1..=62 {
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("cross-binade-640pt-1.5x step={step}");
        assert_triple_parity(&rts, &label);
        let mut found = 0usize;
        for q in &rts[1].instances {
            if q.kind() == Some(crate::render::Kind::Rect) && (q.rect[3] - 120.0).abs() < 1e-3 {
                assert_eq!(
                    q.rect[2].to_bits(),
                    expected_w_bits,
                    "{label}: KIND_RECT width wobbled mid-glide: got {} (expected 960.0)",
                    q.rect[2],
                );
                found += 1;
            }
        }
        assert_eq!(found, 1, "{label}: expected exactly one 640pt card KIND_RECT");
    }
    assert!(
        rts[1].paint.keep.or_init().stats.shifted_hits > 0,
        "1.5x cross-binade 640pt spring glide must reuse via LayoutShift",
    );
}

#[test]
fn right_aligned_px10_virtual_badge_shift_rec_bounds_clearance_2x() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone)]
    struct VirtBadgeState {
        items: Vec<String>,
    }

    fn view(s: &VirtBadgeState, _: &mut Cx<VirtBadgeState>) -> El {
        let list = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.items.len(),
                36.0,
                |s: &VirtBadgeState, i| Cow::Borrowed(s.items[i].as_str()),
                |s: &VirtBadgeState, i| {
                    let badge = text(format!("b-{i}"))
                        .key(format!("badge-{i:03}"))
                        .font(TextStyle::new(12.0, 500.0))
                        .color(Color::WHITE);
                    row()
                        .w_full()
                        .h(36.0)
                        .px(10.0)
                        .center_y()
                        .justify_between()
                        .fill(rgb(0.10, 0.12, 0.16))
                        .child(
                            text(s.items[i].as_str())
                                .font(TextStyle::new(13.0, 400.0))
                                .color(Color::WHITE),
                        )
                        .child(badge)
                },
            );
        col().w_full().h_full().fill(rgb(0.05, 0.06, 0.08)).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let items: Vec<String> = (0..40).map(|i| format!("vrow-{i:03}")).collect();
    let mut rts = make_triple(VirtBadgeState { items }, view, (960.0, 320.0), 2.0, false);
    for _ in 0..30 {
        if !step_triple(&mut rts, 1.0 / 60.0) {
            break;
        }
    }
    assert_triple_parity(&rts, "virt-badge-initial-settled");

    let badge_idx = rts[1]
        .tree
        .find_slot(|n| n.key.as_deref() == Some("badge-000"))
        .expect("missing badge-000");
    let sr = rts[1].paint.keep.or_init().shift[badge_idx];
    let safe_right = 960.0 * 2.0 - 3.0;
    assert!(
        sr.bounds[2] < safe_right,
        "2.0x right-aligned .px(10.0) badge ShiftRec::bounds[2] ({}) must clear safe right edge ({safe_right})",
        sr.bounds[2],
    );

    let hits_before = rts[1].paint.keep.or_init().stats.shifted_hits;
    for (step, w) in [(0, 1280.0), (1, 960.0)] {
        for r in &mut rts {
            r.set_viewport((w, 320.0), 2.0);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        assert_triple_parity(&rts, &format!("virt-badge-resize step={step} w={w}"));
    }
    assert!(
        rts[1].paint.keep.or_init().stats.shifted_hits > hits_before,
        "2.0x .px(10.0) right-aligned virtual badges must reuse via LayoutShift on horizontal resize",
    );
}
fn node_by_key<S: 'static>(rt: &crate::Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn first_deferred_run<S: 'static>(rt: &crate::Runtime<S>) -> (usize, usize, usize) {
    assert!(
        !rt.commit.eager_scroll_cull.is_empty(),
        "expected eager scroll culling to activate",
    );
    let vp = &rt.commit.eager_scroll_cull.viewports()[0];
    let list_idx = vp.list_idx();
    for idx in (list_idx + 1)..rt.tree.live_len() {
        if rt.tree.node(idx).parent() == Some(list_idx)
            && let Some((start, end)) = vp.unpinned_offscreen_run_at_tree(&rt.tree, idx)
            && end > start + 1
        {
            return (list_idx, start, end);
        }
    }
    panic!("expected an unpinned deferred offscreen run");
}

/// Static sibling `DotCycle` that populates `PaintKeep::prev_dot_cycles`, keeping
/// `keep_copy_siblings` and `copy_shifted_or_siblings` from absorbing the deferred offscreen run
/// before `try_skip_deferred_cull_run` executes.
fn dot_cycle_coalesce_barrier() -> El {
    const BARRIER_DOTS: &[DotCycleDot] = &[DotCycleDot {
        x: 1.0,
        y: 1.0,
        size: 2.0,
        radius: 0.0,
        still: 1.0,
        cycle: None,
    }];
    el().key("dot-barrier")
        .absolute(0.0, 230.0)
        .size(4.0, 4.0)
        .dot_cycle(DotCycle {
            view: 4.0,
            color: Color::WHITE,
            fps: 1.0,
            dots: BARRIER_DOTS,
            essential: false,
        })
}

fn step_triple_with_skips<S: 'static>(
    rts: &mut [Box<crate::Runtime<S>>; 3],
    dt: f64,
) -> Vec<(usize, usize)> {
    rts[0].frame(dt);
    let _ = take_deferred_cull_skip_ranges();
    rts[1].frame(dt);
    let skips = take_deferred_cull_skip_ranges();
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(dt);
    skips
}

fn assert_no_debug_skips(skips: &[(usize, usize)], label: &str) {
    #[cfg(debug_assertions)]
    assert!(
        skips.is_empty(),
        "{label}: verify pass must not bulk-skip via deferred cull, got {skips:?}",
    );
    #[cfg(not(debug_assertions))]
    let _ = (skips, label);
}

fn assert_deferred_inh_parity<S: 'static>(
    copied: &crate::Runtime<S>,
    fresh: &crate::Runtime<S>,
    range: std::ops::Range<usize>,
    label: &str,
) {
    assert_eq!(copied.tree.live_len(), fresh.tree.live_len(), "{label}: node count differs");
    for idx in range {
        let (h1, h2) = (copied.paint.inh_scratch[idx], fresh.paint.inh_scratch[idx]);
        assert_eq!(h1.opacity.to_bits(), h2.opacity.to_bits(), "{label}: node {idx} opacity");
        assert_eq!(h1.dx.to_bits(), h2.dx.to_bits(), "{label}: node {idx} dx");
        assert_eq!(h1.dy.to_bits(), h2.dy.to_bits(), "{label}: node {idx} dy");
        assert_eq!(h1.rigid.map(f32::to_bits), h2.rigid.map(f32::to_bits), "{label}: node {idx} rigid");
        assert_eq!(h1.flags, h2.flags, "{label}: node {idx} flags");
        assert!(h1.scale_motion == h2.scale_motion, "{label}: node {idx} scale_motion");
        assert!(
            copied.paint.inh_mod_of(&h1).eq_bits(fresh.paint.inh_mod_of(&h2)),
            "{label}: node {idx} InhMod differs",
        );
        let (cl1, cl2) = (copied.paint.inh_clips_of(&h1), fresh.paint.inh_clips_of(&h2));
        assert_eq!(
            (cl1.0.map(f32::to_bits), cl1.1.map(f32::to_bits)),
            (cl2.0.map(f32::to_bits), cl2.1.map(f32::to_bits)),
            "{label}: node {idx} Inh clips differ",
        );
        assert!(
            *copied.paint.inh_cold_of(&h1) == *fresh.paint.inh_cold_of(&h2),
            "{label}: node {idx} InhCold differs",
        );
        assert_eq!(
            copied.paint.drawn_scale_at(idx).to_bits(),
            fresh.paint.drawn_scale_at(idx).to_bits(),
            "{label}: node {idx} drawn_scale differs",
        );
        assert_eq!(
            copied.paint.keep.or_init().recs[idx].inh,
            fresh.paint.keep.or_init().recs[idx].inh,
            "{label}: node {idx} PaintRec::inh differs",
        );
        assert_eq!(
            copied.paint.keep.or_init().shift[idx].inh_base,
            fresh.paint.keep.or_init().shift[idx].inh_base,
            "{label}: node {idx} ShiftRec::inh_base differs",
        );
        assert_eq!(
            copied.paint.keep.or_init().recs[idx].has_marker(),
            fresh.paint.keep.or_init().recs[idx].has_marker(),
            "{label}: node {idx} has_marker differs",
        );
    }
}

#[test]
fn deferred_cull_run_preserves_descendant_inh_across_clipped_dimmed_hover_group_and_zero_opacity_rows()
{
    // Exercise non-spatial shifted `PaintKeep` reuse so `verify-scroll` runs a paint pass.
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..100).map(|i| {
            let base = row()
                .key(format!("row-{i}"))
                .w(240.0)
                .h(34.0)
                .fill(rgb(0.10, 0.12, 0.16));
            if i == 0 {
                return base.hover_fill(rgb(0.26, 0.38, 0.62));
            }
            // Pin the row right before the deferred run as a nested scroller so sibling bulk
            // coalescing stops before `run_start` and lets `try_skip_deferred_cull_run` run.
            let base = if i == 14 {
                base.scroll(ScrollSpec { stick_bottom: false })
            } else {
                base
            };
            match i % 5 {
                1 => base
                    .clip_x()
                    .child(el().key(format!("child-{i}")).size(40.0, 12.0).fill(Color::WHITE)),
                2 => base.child(
                    el().key(format!("child-{i}"))
                        .size(40.0, 12.0)
                        .opacity(0.5)
                        .fill(Color::WHITE),
                ),
                3 => base.hover_group().child(
                    el().key(format!("child-{i}"))
                        .size(40.0, 12.0)
                        .group_opacity(0.0, 1.0)
                        .fill(Color::WHITE),
                ),
                4 => base
                    .opacity(0.0)
                    .child(el().key(format!("child-{i}")).size(40.0, 12.0).fill(Color::WHITE)),
                _ => base.child(el().key(format!("child-{i}")).size(40.0, 12.0).fill(Color::WHITE)),
            }
        });
        row()
            .w_full()
            .h_full()
            .fill(rgb(0.04, 0.05, 0.07))
            .child(el().grow(1.0).min_w(16.0).h_full())
            .child(
                col()
                    .key("vp")
                    .w(640.0)
                    .h_full()
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children(rows),
            )
            .child(dot_cycle_coalesce_barrier())
    }

    let mut rts = make_triple((), view, (656.0, 240.0), 1.0, false);
    assert!(
        !rts[1].paint.keep.or_init().dot_cycles.is_empty(),
        "barrier sibling must populate dot_cycles to disable sibling coalescing",
    );
    rts[1].set_paint_keep_strict(true);
    let (list_idx, run_start, run_end) = first_deferred_run(&rts[1]);
    assert_eq!(rts[1].paint.drawn[list_idx][0].to_bits(), 16.0_f32.to_bits(), "vp should start at x=16");
    let r71 = node_by_key(&rts[1], "row-71");
    let c71 = node_by_key(&rts[1], "child-71");
    let c72 = node_by_key(&rts[1], "child-72");
    let c73 = node_by_key(&rts[1], "child-73");
    let c74 = node_by_key(&rts[1], "child-74");
    assert!(run_start <= r71 && c74 < run_end, "expected rows 71..=74 inside deferred run");
    for &(name, idx) in &[("row-71", r71), ("child-71", c71), ("child-72", c72), ("child-73", c73), ("child-74", c74)] {
        assert_ne!(
            rts[1].paint.keep.or_init().shift[idx].flags & super::shift::SHIFT_OFF,
            0,
            "{name} must qualify for SHIFT_OFF so the deferred skip exercises it",
        );
    }

    let assert_row_inhs = |rt: &crate::Runtime<()>, label: &str| {
        let parent_clip = rt.paint.inh_clips_of(&rt.paint.inh_scratch[list_idx]);
        let clip71 = rt.paint.inh_clips_of(&rt.paint.inh_scratch[c71]);
        assert!(clip71.0[2] < parent_clip.0[2], "{label}: clipped row child lost inner clip");
        assert_eq!(rt.paint.inh_scratch[c72].opacity.to_bits(), 0.5_f32.to_bits(), "{label}: dimmed leaf lost opacity");
        assert!(rt.paint.inh_cold_of(&rt.paint.inh_scratch[c73]).group_hidden, "{label}: hover-group child lost group_hidden");
        assert_eq!(rt.paint.inh_scratch[c74].opacity.to_bits(), 0.0_f32.to_bits(), "{label}: zero-opacity child lost opacity");
    };

    // Frame 1 (copy): run try_skip_deferred_cull_run over the full deferred offscreen run.
    rts[1].set_paint_keep_copies(true);
    for r in &mut rts {
        r.pointer_move(36.0, 17.0);
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert_eq!(
        skips,
        [(run_start, run_end)],
        "deferred-inh-preserve copy-1: expected exact deferred cull skip range",
    );
    assert!(
        rts[1].paint.keep.or_init().unshifted_kept >= run_end - run_start,
        "deferred-inh-preserve copy-1: expected unshifted_kept >= {}, got {}",
        run_end - run_start,
        rts[1].paint.keep.or_init().unshifted_kept,
    );
    assert_triple_parity(&rts, "deferred-inh-preserve copy-1");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-preserve copy-1");
    assert_row_inhs(&rts[1], "deferred-inh-preserve copy-1");

    // Frame 2 (verify unshifted): flip copied runtime to strict self-check on the very next frame
    // so it directly verifies the records written by try_skip_deferred_cull_run.
    rts[1].set_paint_keep_copies(false);
    for r in &mut rts {
        r.pointer_move(500.0, 17.0);
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert!(rts[1].paint.keep.or_init().frame_paint_passes > 0, "deferred-inh-preserve verify-unshifted: expected paint pass");
    assert_no_debug_skips(&skips, "deferred-inh-preserve verify-unshifted");
    #[cfg(debug_assertions)]
    assert!(
        rts[1].paint.keep.or_init().verify[run_start..run_end].iter().any(|&o| o != super::NONE),
        "deferred-inh-preserve verify-unshifted: copied runtime must self-verify skipped rows",
    );
    assert_eq!(rts[1].paint_keep_mismatches(), 0, "deferred-inh-preserve verify-unshifted: copied runtime mismatch");
    assert_triple_parity(&rts, "deferred-inh-preserve verify-unshifted");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-preserve verify-unshifted");
    assert_row_inhs(&rts[1], "deferred-inh-preserve verify-unshifted");

    // Frame 3 (copy) -> Frame 4 (verify outer shift): translate vp right by +40pt immediately
    // after a deferred bulk-skip frame and self-verify strictly against the skipped records.
    rts[1].set_paint_keep_copies(true);
    for r in &mut rts {
        r.pointer_move(36.0, 17.0);
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert_eq!(
        skips,
        [(run_start, run_end)],
        "deferred-inh-preserve copy-2: expected exact deferred cull skip range",
    );
    assert_triple_parity(&rts, "deferred-inh-preserve copy-2");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-preserve copy-2");
    assert_row_inhs(&rts[1], "deferred-inh-preserve copy-2");

    rts[1].set_paint_keep_copies(false);
    for r in &mut rts {
        r.pointer_move(600.0, 17.0);
        r.set_viewport((696.0, 240.0), 1.0);
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert_eq!(
        rts[1].paint.drawn[list_idx][0].to_bits(),
        56.0_f32.to_bits(),
        "deferred-inh-preserve verify-outer-shift: vp should shift right by 40pt",
    );
    assert!(rts[1].paint.keep.or_init().frame_paint_passes > 0, "deferred-inh-preserve verify-outer-shift: expected paint pass");
    assert_no_debug_skips(&skips, "deferred-inh-preserve verify-outer-shift");
    assert_eq!(rts[1].paint_keep_mismatches(), 0, "deferred-inh-preserve verify-outer-shift: copied runtime mismatch");
    assert_triple_parity(&rts, "deferred-inh-preserve verify-outer-shift");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-preserve verify-outer-shift");
    assert_row_inhs(&rts[1], "deferred-inh-preserve verify-outer-shift");

    // Frame 5 (copy) -> Frame 6 (verify scroll): scroll vp while rows 71..=74 stay offscreen so
    // the copied runtime self-verifies shifted reuse directly against deferred-skip records.
    let (_, run_start, run_end) = first_deferred_run(&rts[1]);
    rts[1].set_paint_keep_copies(true);
    for r in &mut rts {
        r.pointer_move(76.0, 17.0);
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert_eq!(
        skips,
        [(run_start, run_end)],
        "deferred-inh-preserve copy-3: expected exact deferred cull skip range",
    );
    assert_triple_parity(&rts, "deferred-inh-preserve copy-3");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-preserve copy-3");
    assert_row_inhs(&rts[1], "deferred-inh-preserve copy-3");

    rts[1].set_paint_keep_copies(false);
    for r in &mut rts {
        let _ = r.update_if(|_, tx| {
            tx.scroll_to_y("vp", 16.0);
            false
        });
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert!(rts[1].paint.keep.or_init().frame_paint_passes > 0, "deferred-inh-preserve verify-scroll: expected paint pass");
    assert_no_debug_skips(&skips, "deferred-inh-preserve verify-scroll");
    #[cfg(debug_assertions)]
    assert!(
        rts[1].paint.keep.or_init().verify[run_start..run_end].iter().any(|&o| o != super::NONE),
        "deferred-inh-preserve verify-scroll: copied runtime must self-verify shifted skipped rows",
    );
    assert_eq!(rts[1].paint_keep_mismatches(), 0, "deferred-inh-preserve verify-scroll: copied runtime mismatch");
    assert_triple_parity(&rts, "deferred-inh-preserve verify-scroll");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-preserve verify-scroll");
    assert_row_inhs(&rts[1], "deferred-inh-preserve verify-scroll");

    for r in &mut rts {
        let _ = r.update_if(|_, tx| {
            tx.scroll_to_y("vp", 70.0 * 34.0);
            false
        });
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert!(rts[1].paint.keep.or_init().frame_paint_passes > 0, "deferred-inh-preserve post-scroll: expected paint pass");
    assert_no_debug_skips(&skips, "deferred-inh-preserve post-scroll");
    assert_eq!(rts[1].paint_keep_mismatches(), 0, "deferred-inh-preserve post-scroll: copied runtime mismatch");
    assert_triple_parity(&rts, "deferred-inh-preserve post-scroll");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-preserve post-scroll");
}

#[test]
fn deferred_cull_run_stops_at_row_boundary_on_outer_clip_resize_when_row_modifies_inh() {
    // Spatial scroll scopes bail out of `try_skip_deferred_cull_run` when parent `Inh` changes.
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..100).map(|i| {
            let base = row()
                .key(format!("row-{i}"))
                .w(240.0)
                .h(34.0)
                .fill(rgb(0.10, 0.12, 0.16));
            let base = if i == 14 {
                base.scroll(ScrollSpec { stick_bottom: false })
            } else {
                base
            };
            match i {
                70 => base.child(
                    el().key("mod-70")
                        .size(40.0, 12.0)
                        .opacity(0.5)
                        .fill(Color::WHITE),
                ),
                71 => base
                    .clip_x()
                    .child(el().key("mod-71-leaf").size(40.0, 12.0).fill(Color::WHITE)),
                72 => base.hover_group().child(
                    el().key("mod-72-leaf")
                        .size(40.0, 12.0)
                        .group_opacity(0.0, 1.0)
                        .fill(Color::WHITE),
                ),
                73 => base
                    .opacity(0.0)
                    .child(el().key("mod-73-leaf").size(40.0, 12.0).fill(Color::WHITE)),
                _ => base.child(el().key(format!("plain-{i}")).size(40.0, 12.0).fill(Color::WHITE)),
            }
        });
        col()
            .w_full()
            .h_full()
            .fill(rgb(0.04, 0.05, 0.07))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children(rows),
            )
            .child(dot_cycle_coalesce_barrier())
    }

    let mut rts = make_triple((), view, (640.0, 240.0), 1.0, false);
    assert!(
        !rts[1].paint.keep.or_init().dot_cycles.is_empty(),
        "barrier sibling must populate dot_cycles to disable sibling coalescing",
    );
    rts[1].set_paint_keep_strict(true);
    let (list_idx, run_start, run_end) = first_deferred_run(&rts[1]);
    let r70 = node_by_key(&rts[1], "row-70");
    let m70 = node_by_key(&rts[1], "mod-70");
    let r71 = node_by_key(&rts[1], "row-71");
    let m71 = node_by_key(&rts[1], "mod-71-leaf");
    let m72 = node_by_key(&rts[1], "mod-72-leaf");
    let m73 = node_by_key(&rts[1], "mod-73-leaf");
    let r74 = node_by_key(&rts[1], "row-74");
    assert!(
        run_start < r70 && m73 < r74 && r74 < run_end,
        "expected plain prefix before row-70 and modifying rows inside deferred run",
    );
    assert_ne!(
        rts[1].paint.keep.or_init().shift[m70].flags & super::shift::SHIFT_OFF,
        0,
        "mod-70 must carry SHIFT_OFF so the !same_parent_inh guard rejects row-70",
    );

    for &w in &[480.0_f32, 180.0, 640.0] {
        for r in &mut rts {
            r.set_viewport((w, 240.0), 1.0);
        }
        let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
        let label = format!("deferred-inh-resize w={w}");
        assert_eq!(
            skips.first().copied(),
            Some((run_start, r70)),
            "{label}: expected deferred cull skip to stop strictly at row-70 ({run_start}..{r70}), got {skips:?}",
        );
        assert!(
            skips.iter().all(|&(s, e)| e > s && (e <= r70 || s >= r74)),
            "{label}: deferred cull skip must not cover Inh-modifying rows 70..=73 ({r70}..{r74}), got {skips:?}",
        );
        assert_triple_parity(&rts, &label);
        assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), &label);
        assert!(
            rts[1].paint.keep.or_init().unshifted_kept >= r70 - run_start,
            "{label}: plain prefix ({} nodes) should still bulk-skip on outer clip resize, got {}",
            r70 - run_start,
            rts[1].paint.keep.or_init().unshifted_kept,
        );
        let parent_clip = rts[1].paint.inh_clips_of(&rts[1].paint.inh_scratch[list_idx]);
        assert_eq!(rts[1].paint.inh_scratch[m70].opacity.to_bits(), 0.5_f32.to_bits(), "{label}: mod-70 opacity overwritten");
        assert_eq!(
            rts[1].paint.inh_clips_of(&rts[1].paint.inh_scratch[m71]).0[2].to_bits(),
            parent_clip.0[2].min(240.0).to_bits(),
            "{label}: mod-71-leaf clip diverged after outer clip resize",
        );
        if w > 240.0 {
            assert_ne!(
                rts[1].paint.keep.or_init().recs[m71].inh,
                rts[1].paint.keep.or_init().recs[r71].inh,
                "{label}: mod-71-leaf must retain its clipped PaintRec::inh distinct from row-71",
            );
        }
        assert!(rts[1].paint.inh_cold_of(&rts[1].paint.inh_scratch[m72]).group_hidden, "{label}: mod-72-leaf lost group_hidden");
        assert_eq!(rts[1].paint.inh_scratch[m73].opacity.to_bits(), 0.0_f32.to_bits(), "{label}: mod-73-leaf lost opacity");
    }

    rts[1].set_paint_keep_copies(false);
    for r in &mut rts {
        r.set_viewport((520.0, 240.0), 1.0);
    }
    let skips = step_triple_with_skips(&mut rts, 1.0 / 60.0);
    assert!(rts[1].paint.keep.or_init().frame_paint_passes > 0, "deferred-inh-resize verify: expected paint pass");
    assert_no_debug_skips(&skips, "deferred-inh-resize verify");
    assert_eq!(rts[1].paint_keep_mismatches(), 0, "deferred-inh-resize verify: copied runtime mismatch");
    assert_triple_parity(&rts, "deferred-inh-resize verify");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "deferred-inh-resize verify");
}
#[test]
fn clip_fade_scroll_container_skips_strictly_offscreen_subtrees_and_matches_fresh() {
    use super::layout_shift::offscreen::take_offscreen_subtree_skip_ranges;

    #[derive(Clone)]
    struct State {
        tick: u32,
        dirty_barrier: Option<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let dirty = if s.tick % 2 == 0 {
            rgb(0.20, 0.22, 0.26)
        } else {
            rgb(0.28, 0.30, 0.36)
        };
        let rows = (0..100).map(|i| {
            let fill = if i == 0 || i == 90 || s.dirty_barrier == Some(i) {
                dirty
            } else {
                rgb(0.10, 0.12, 0.16)
            };
            row()
                .key(format!("row-{i}"))
                .w(240.0)
                .h(34.0)
                .fill(fill)
                .child(el().key(format!("child-{i}")).size(40.0, 12.0).fill(Color::WHITE))
        });
        col()
            .key("vp")
            .w(240.0)
            .h(240.0)
            .clip_fade(0.0, 12.0, 0.0, 12.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children(rows)
    }

    let mut rts = make_triple(State { tick: 0, dirty_barrier: None }, view, (320.0, 240.0), 1.0, false);
    rts[1].set_paint_keep_strict(true);
    let vp_idx = node_by_key(&rts[1], "vp");
    let vp_cold = rts[1].paint.inh_cold_of(&rts[1].paint.inh_scratch[vp_idx]);
    assert_ne!(vp_cold.fade, [0.0; 4], "expected active clip_fade");
    assert_ne!(vp_cold.paint_fade, [0.0; 4], "expected active paint_fade");

    let r90 = node_by_key(&rts[1], "row-90");
    let c90 = node_by_key(&rts[1], "child-90");

    // Frame 1: scroll and dirty strictly offscreen `row-90`; `try_skip_offscreen_subtree` must skip it.
    for r in &mut rts {
        r.update(|s, tx| {
            s.tick = 1;
            tx.scroll_to_instant("vp", 0.0, 68.0);
            tx.instant();
        });
    }
    rts[0].frame(1.0 / 60.0);
    let _ = take_offscreen_subtree_skip_ranges();
    rts[1].frame(1.0 / 60.0);
    let off_skips = take_offscreen_subtree_skip_ranges();
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);
    assert!(
        off_skips.iter().any(|&(s, e)| s == r90 && e == c90 + 1),
        "dirty offscreen row under clip_fade must skip; got {off_skips:?}",
    );
    assert!(!rts[1].paint.seen[r90]);
    assert_triple_parity(&rts, "clip-fade-scroll-1");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "clip-fade-scroll-1");

    // Frame 2: commit once at the scrolled offset so `eager_scroll_cull` reflects `scroll_y = 68`,
    // then dirty the row immediately before `run_start` so sibling coalescing stops there and
    // `try_skip_deferred_cull_run` runs under `clip_fade`.
    for r in &mut rts {
        r.update(|_, tx| tx.instant());
    }
    step_triple(&mut rts, 1.0 / 60.0);
    let (_, run_start, run_end) = first_deferred_run(&rts[1]);
    let run_row = rts[1].tree.node(run_start)
        .key
        .as_deref()
        .and_then(|k| k.strip_prefix("row-"))
        .and_then(|n| n.parse::<usize>().ok())
        .expect("deferred run must start at a keyed row");
    assert!(run_start + 1 < r90 && c90 < run_end && run_row > 0);
    for r in &mut rts {
        r.update(|s, tx| {
            s.tick = 2;
            s.dirty_barrier = Some(run_row - 1);
            tx.instant();
        });
    }
    rts[0].frame(1.0 / 60.0);
    let _ = take_deferred_cull_skip_ranges();
    let _ = take_offscreen_subtree_skip_ranges();
    rts[1].frame(1.0 / 60.0);
    let def_skips = take_deferred_cull_skip_ranges();
    let off_skips2 = take_offscreen_subtree_skip_ranges();
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);
    assert!(
        def_skips.iter().any(|&(s, e)| s == run_start && e == r90),
        "clean deferred offscreen run under clip_fade must bulk-skip ({run_start}..{r90}); got {def_skips:?}",
    );
    assert!(
        off_skips2.iter().any(|&(s, e)| s == r90 && e == c90 + 1),
        "dirty offscreen row after deferred run under clip_fade must skip; got {off_skips2:?}",
    );
    assert_triple_parity(&rts, "clip-fade-deferred-2");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "clip-fade-deferred-2");

    // Frame 3: scroll further (crossing fade edge) and verify, then self-verify in strict mode.
    for r in &mut rts {
        r.update(|_, tx| {
            tx.scroll_to_instant("vp", 0.0, 200.0);
            tx.instant();
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_triple_parity(&rts, "clip-fade-scroll-3");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "clip-fade-scroll-3");

    rts[1].set_paint_keep_copies(false);
    for r in &mut rts {
        r.update(|s, tx| {
            s.tick = 3;
            tx.instant();
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_eq!(rts[1].paint_keep_mismatches(), 0, "clip-fade self-verify mismatch");
    assert_triple_parity(&rts, "clip-fade-verify-4");
}

#[test]
fn offscreen_plain_icon_zero_and_one_opacity_skip_and_fail_cursor() {
    use super::layout_shift::offscreen::take_offscreen_subtree_skip_ranges;
    use super::shift::{HAS_EFF_OPACITY_SENSITIVE, HAS_OWN_INH_HANDLE};
    use crate::{Icon, icon};

    static MARK_ICON: Icon = Icon {
        name: "offscreen-plain-icon-mark",
        view: 16.0,
        body: r#"<path d="M3 8l3 3 7-7" stroke="currentColor" fill="none"/>"#,
    };

    #[derive(Clone)]
    struct State {
        tick: u32,
        scroll_y: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tint = rgb(0.9, 0.92, 0.95);
        col()
            .key("vp")
            .size(280.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("doc")
                    .w(280.0 - (s.tick as f32))
                    .child(el().key("head").w_full().h(320.0).fill(rgb(0.1, 0.1, 0.12)))
                    .child(
                        col()
                            .key("off-chunk")
                            .w_full()
                            .child(
                                el().key("code")
                                    .w_full()
                                    .h(40.0)
                                    .clip_rounded(6.0)
                                    .fill(rgb(0.14, 0.15, 0.18)),
                            )
                            .child(
                                row()
                                    .key("task-off")
                                    .w_full()
                                    .h(24.0)
                                    .child(
                                        el().key("ctrl-off")
                                            .size(16.0, 16.0)
                                            .center()
                                            .border(1.0, rgb(0.4, 0.4, 0.45))
                                            .child(icon(&MARK_ICON, 10.0).key("mark-off").color(tint).opacity(0.0)),
                                    ),
                            )
                            .child(
                                row()
                                    .key("task-on")
                                    .w_full()
                                    .h(24.0)
                                    .child(
                                        el().key("ctrl-on")
                                            .size(16.0, 16.0)
                                            .center()
                                            .child(icon(&MARK_ICON, 10.0).key("mark-on").color(tint).opacity(1.0)),
                                    ),
                            )
                            .child(
                                el().key("faded-wrap")
                                    .w_full()
                                    .h(20.0)
                                    .child(icon(&MARK_ICON, 10.0).key("mark-one-color").icon_one_color().opacity(0.0)),
                            ),
                    )
                    .child(
                        col()
                            .key("bail-wrap")
                            .w_full()
                            .child(
                                col()
                                    .key("bail-inner")
                                    .w_full()
                                    .child(icon(&MARK_ICON, 10.0).key("mark-half").opacity(0.5)),
                            )
                            .child(el().key("bail-sib-ok").w_full().h(20.0)),
                    )
                    .child(
                        el().key("after-ok")
                            .w_full()
                            .h(24.0)
                            .child(icon(&MARK_ICON, 10.0).key("mark-after").opacity(1.0)),
                    ),
            )
    }

    let mut rts = make_triple(State { tick: 0, scroll_y: 0.0 }, view, (280.0, 200.0), 1.0, false);
    rts[1].set_paint_keep_strict(true);

    let chunk = node_by_key(&rts[1], "off-chunk");
    let mark_one_color = node_by_key(&rts[1], "mark-one-color");
    let mark_off = node_by_key(&rts[1], "mark-off");
    let mark_on = node_by_key(&rts[1], "mark-on");
    let bail_wrap = node_by_key(&rts[1], "bail-wrap");
    let bail_inner = node_by_key(&rts[1], "bail-inner");
    let bail_sib = node_by_key(&rts[1], "bail-sib-ok");
    let after_ok = node_by_key(&rts[1], "after-ok");
    let mark_after = node_by_key(&rts[1], "mark-after");

    for r in &mut rts {
        r.update(|s, tx| {
            s.tick = 1;
            tx.instant();
        });
    }
    rts[0].frame(1.0 / 60.0);
    let _ = take_offscreen_subtree_skip_ranges();
    rts[1].frame(1.0 / 60.0);
    let skips = take_offscreen_subtree_skip_ranges();
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(1.0 / 60.0);

    assert!(
        skips.iter().any(|&(s, e)| s == chunk && e == mark_one_color + 1),
        "offscreen chunk with clip_rounded + opacity(0/1) plain icons must skip ({chunk}..={mark_one_color}); got {skips:?}",
    );
    assert!(
        skips.iter().all(|&(s, e)| bail_wrap < s || bail_wrap >= e)
            && skips.iter().all(|&(s, e)| bail_inner < s || bail_inner >= e),
        "subtree containing opacity(0.5) icon must bail out; got {skips:?}",
    );
    assert!(
        skips.iter().any(|&(s, e)| s == bail_sib && e == bail_sib + 1)
            && skips.iter().any(|&(s, e)| s == after_ok && e == mark_after + 1),
        "disjoint siblings after bailout must still skip; got {skips:?}",
    );

    let k = rts[1].paint.keep.or_init();
    assert_eq!(rts[1].paint.inh_scratch[mark_off].opacity, 0.0);
    assert_eq!(rts[1].paint.inh_scratch[mark_on].opacity, 1.0);
    assert_ne!(k.shift[mark_off].extra_flags & HAS_OWN_INH_HANDLE, 0);
    assert_ne!(k.shift[mark_off].extra_flags & HAS_EFF_OPACITY_SENSITIVE, 0);
    assert_ne!(k.shift[chunk].extra_flags & HAS_EFF_OPACITY_SENSITIVE, 0);
    assert_eq!(k.shift[mark_on].extra_flags & (HAS_OWN_INH_HANDLE | HAS_EFF_OPACITY_SENSITIVE), 0);

    assert_triple_parity(&rts, "offscreen-plain-icon-1");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.live_len(), "offscreen-plain-icon-1");

    // Scroll skipped icons into view and verify strict self-verify parity.
    for r in &mut rts {
        r.update(|s, tx| {
            s.scroll_y = 280.0;
            tx.scroll_to_instant("vp", 0.0, s.scroll_y);
            tx.instant();
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_triple_parity(&rts, "offscreen-plain-icon-2");
    assert_eq!(rts[1].paint_keep_mismatches(), 0, "offscreen plain icon mismatch");
}
