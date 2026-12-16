//! Focused regression tests for cross-binade horizontal spring glide `KIND_RECT` width invariance
//! and `2.0x` right-aligned `.px(10.0)` virtual badge `ShiftRec::bounds` clearance.

use std::borrow::Cow;

use super::layout_shift_tests::{assert_triple_parity, make_triple, rgb, step_triple};
use crate::render::KIND_RECT;
use crate::{Color, Cx, El, GrowthSpec, ScrollSpec, Spring, TextStyle, col, el, row, text};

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
            if q.params[1] == KIND_RECT && (q.rect[3] - 120.0).abs() < 1e-3 {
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
        rts[1].paint.keep.stats.shifted_hits > 0,
        "1.5x cross-binade 640pt spring glide must reuse via LayoutShift",
    );
}

#[test]
fn right_aligned_px10_virtual_badge_shift_rec_bounds_clearance_2x() {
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
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("badge-000"))
        .expect("missing badge-000");
    let sr = rts[1].paint.keep.shift[badge_idx];
    let safe_right = 960.0 * 2.0 - 3.0;
    assert!(
        sr.bounds[2] < safe_right,
        "2.0x right-aligned .px(10.0) badge ShiftRec::bounds[2] ({}) must clear safe right edge ({safe_right})",
        sr.bounds[2],
    );

    let hits_before = rts[1].paint.keep.stats.shifted_hits;
    for (step, w) in [(0, 1280.0), (1, 960.0)] {
        for r in &mut rts {
            r.set_viewport((w, 320.0), 2.0);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        assert_triple_parity(&rts, &format!("virt-badge-resize step={step} w={w}"));
    }
    assert!(
        rts[1].paint.keep.stats.shifted_hits > hits_before,
        "2.0x .px(10.0) right-aligned virtual badges must reuse via LayoutShift on horizontal resize",
    );
}
fn node_by_key<S: 'static>(rt: &crate::Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn first_deferred_run<S: 'static>(rt: &crate::Runtime<S>) -> (usize, usize, usize) {
    assert!(
        !rt.commit.eager_scroll_cull.is_empty(),
        "expected eager scroll culling to activate",
    );
    let vp = &rt.commit.eager_scroll_cull.viewports()[0];
    let list_idx = vp.list_idx();
    for idx in (list_idx + 1)..rt.tree.nodes.len() {
        if rt.tree.nodes[idx].parent() == Some(list_idx)
            && let Some((start, end)) = vp.unpinned_offscreen_run_at(&rt.tree.nodes, idx)
            && end > start + 1
        {
            return (list_idx, start, end);
        }
    }
    panic!("expected an unpinned deferred offscreen run");
}

fn assert_deferred_inh_parity<S: 'static>(
    copied: &crate::Runtime<S>,
    fresh: &crate::Runtime<S>,
    range: std::ops::Range<usize>,
    label: &str,
) {
    assert_eq!(copied.tree.nodes.len(), fresh.tree.nodes.len(), "{label}: node count differs");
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
            copied.paint.keep.recs[idx].inh,
            fresh.paint.keep.recs[idx].inh,
            "{label}: node {idx} PaintRec::inh differs",
        );
        assert_eq!(
            copied.paint.keep.shift[idx].inh_base,
            fresh.paint.keep.shift[idx].inh_base,
            "{label}: node {idx} ShiftRec::inh_base differs",
        );
        assert_eq!(
            copied.paint.keep.recs[idx].has_marker(),
            fresh.paint.keep.recs[idx].has_marker(),
            "{label}: node {idx} has_marker differs",
        );
    }
}

#[test]
fn deferred_cull_run_preserves_descendant_inh_across_clipped_dimmed_hover_group_and_zero_opacity_rows()
{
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
        col().w_full().h_full().fill(rgb(0.04, 0.05, 0.07)).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children(rows),
        )
    }

    let mut rts = make_triple((), view, (640.0, 240.0), 1.0, false);
    let (list_idx, run_start, run_end) = first_deferred_run(&rts[1]);
    let r71 = node_by_key(&rts[1], "row-71");
    let c71 = node_by_key(&rts[1], "child-71");
    let c72 = node_by_key(&rts[1], "child-72");
    let c73 = node_by_key(&rts[1], "child-73");
    let c74 = node_by_key(&rts[1], "child-74");
    assert!(run_start <= r71 && c74 < run_end, "expected rows 71..=74 inside deferred run");
    for &(name, idx) in &[("row-71", r71), ("child-71", c71), ("child-72", c72), ("child-73", c73), ("child-74", c74)] {
        assert_ne!(
            rts[1].paint.keep.shift[idx].flags & super::shift::SHIFT_OFF,
            0,
            "{name} must qualify for SHIFT_OFF so the deferred skip exercises it",
        );
    }

    let mut max_unshifted = 0usize;
    for (step, pos) in [(1, (20.0, 17.0)), (2, (20.0, 17.0)), (3, (500.0, 17.0)), (4, (500.0, 17.0))] {
        for r in &mut rts {
            r.pointer_move(pos.0, pos.1);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("deferred-inh-preserve step={step}");
        assert_triple_parity(&rts, &label);
        assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.nodes.len(), &label);
        let parent_clip = rts[1].paint.inh_clips_of(&rts[1].paint.inh_scratch[list_idx]);
        let clip71 = rts[1].paint.inh_clips_of(&rts[1].paint.inh_scratch[c71]);
        assert!(clip71.0[2] < parent_clip.0[2], "{label}: clipped row child lost inner clip");
        assert_eq!(rts[1].paint.inh_scratch[c72].opacity.to_bits(), 0.5_f32.to_bits(), "{label}: dimmed leaf lost opacity");
        assert!(rts[1].paint.inh_cold_of(&rts[1].paint.inh_scratch[c73]).group_hidden, "{label}: hover-group child lost group_hidden");
        assert_eq!(rts[1].paint.inh_scratch[c74].opacity.to_bits(), 0.0_f32.to_bits(), "{label}: zero-opacity child lost opacity");
        max_unshifted = max_unshifted.max(rts[1].paint.keep.unshifted_kept);
    }
    assert!(
        max_unshifted >= run_end - run_start,
        "expected deferred cull run ({} nodes) to be bulk-skipped, max unshifted_kept={max_unshifted}",
        run_end - run_start,
    );

    for r in &mut rts {
        r.update(|_, tx| tx.scroll_to_y("vp", 70.0 * 34.0));
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_triple_parity(&rts, "deferred-inh-preserve post-scroll");
    assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.nodes.len(), "deferred-inh-preserve post-scroll");
}

#[test]
fn deferred_cull_run_stops_at_row_boundary_on_outer_clip_resize_when_row_modifies_inh() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..100).map(|i| {
            let base = row()
                .key(format!("row-{i}"))
                .w(240.0)
                .h(34.0)
                .fill(rgb(0.10, 0.12, 0.16));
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
        col().w_full().h_full().fill(rgb(0.04, 0.05, 0.07)).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children(rows),
        )
    }

    let mut rts = make_triple((), view, (640.0, 240.0), 1.0, false);
    let (list_idx, run_start, run_end) = first_deferred_run(&rts[1]);
    let r70 = node_by_key(&rts[1], "row-70");
    let m70 = node_by_key(&rts[1], "mod-70");
    let r71 = node_by_key(&rts[1], "row-71");
    let m71 = node_by_key(&rts[1], "mod-71-leaf");
    let m72 = node_by_key(&rts[1], "mod-72-leaf");
    let m73 = node_by_key(&rts[1], "mod-73-leaf");
    assert!(run_start < r70 && m73 < run_end, "expected plain prefix before row-70 and modifying rows inside deferred run");
    assert_ne!(
        rts[1].paint.keep.shift[m70].flags & super::shift::SHIFT_OFF,
        0,
        "mod-70 must carry SHIFT_OFF so the !same_parent_inh guard rejects row-70",
    );

    for &w in &[480.0_f32, 180.0, 640.0] {
        for r in &mut rts {
            r.set_viewport((w, 240.0), 1.0);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        let label = format!("deferred-inh-resize w={w}");
        assert_triple_parity(&rts, &label);
        assert_deferred_inh_parity(&rts[1], &rts[2], 0..rts[1].tree.nodes.len(), &label);
        assert!(
            rts[1].paint.keep.unshifted_kept >= r70 - run_start,
            "{label}: plain prefix ({} nodes) should still bulk-skip on outer clip resize, got {}",
            r70 - run_start,
            rts[1].paint.keep.unshifted_kept,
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
                rts[1].paint.keep.recs[m71].inh,
                rts[1].paint.keep.recs[r71].inh,
                "{label}: mod-71-leaf must retain its clipped PaintRec::inh distinct from row-71",
            );
        }
        assert!(rts[1].paint.inh_cold_of(&rts[1].paint.inh_scratch[m72]).group_hidden, "{label}: mod-72-leaf lost group_hidden");
        assert_eq!(rts[1].paint.inh_scratch[m73].opacity.to_bits(), 0.0_f32.to_bits(), "{label}: mod-73-leaf lost opacity");
    }
}
