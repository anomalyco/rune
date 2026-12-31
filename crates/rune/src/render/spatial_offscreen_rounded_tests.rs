//! Parity and unit tests for offscreen rounded-clip suppression under `SpatialNode` (`NO_CLIP`),
//! clip-only `VisualCold` offscreen subtree skipping, and zero-output `PaintKeep` reuse across
//! shifted `SpatialTree::cull_local_rect` windows.

#![forbid(unsafe_code)]

use rune_motion::NodeId;
use rune_paint::{Instance, NO_CLIP};
use rune_runtime::runtime::paint::inh;
use rune_runtime::runtime::paint::spatial::{
    PrevSpatialScope, SpatialEntry, SpatialKind, SpatialTree,
    rect_disjoint_from_cull, with_spatial_nodes_enabled,
};
use rune_runtime_paint::runtime::paint::keep::layout_shift::offscreen::take_offscreen_subtree_skip_ranges;
use rune_runtime_paint::runtime::paint::keep::shift::HAS_OWN_INH_HANDLE;

use super::cpu_boot::{self, Scene, Target};
use crate::runtime::paint::PaintSlotExt as _;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el, row, text};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn palette(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(0.16 + 0.10 * k, 0.82 - 0.09 * k, 0.24 + 0.08 * ((i % 5) as f32))
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let core = rt.core();
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), CLEAR)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops());
    let sn = core.spatial_nodes();
    if !sn.is_empty() {
        scene = scene.spatial_nodes(sn);
    }
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn key_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn assert_instances_byte_eq<S: 'static>(a: &Runtime<S>, b: &Runtime<S>, label: &str) {
    let ba = bytemuck::cast_slice::<Instance, u8>(&a.core().instances);
    let bb = bytemuck::cast_slice::<Instance, u8>(&b.core().instances);
    assert_eq!(ba.len(), bb.len(), "{label}: instance byte count differs");
    assert_eq!(ba, bb, "{label}: instances are not byte-identical");
    assert_eq!(a.core().paint.seen, b.core().paint.seen, "{label}: seen differs");
}

fn assert_own_inh_flag_invariant<S: 'static>(rt: &Runtime<S>, label: &str) {
    let core = rt.core();
    let k = core.paint.keep.or_init();
    let tree = &core.tree;
    let inh_scratch = &core.paint.inh_scratch;
    for (idx, n) in tree.iter_slot_nodes() {
        let h = inh_scratch[idx];
        let differs = match n.parent() {
            Some(p) => {
                let ph = inh_scratch[p];
                h.cold != ph.cold || h.clip_id != ph.clip_id || h.mod_id != ph.mod_id
            }
            None => h.cold != 0 || h.clip_id != inh::CLIP_DEFAULT || h.mod_id != 0,
        };
        if differs {
            let mut cur = Some(idx);
            while let Some(c) = cur {
                if k.recs[c].keep() {
                    assert_ne!(
                        k.shift[c].extra_flags & HAS_OWN_INH_HANDLE,
                        0,
                        "{label}: node {idx} differs from parent inh but ancestor {c} lacks HAS_OWN_INH_HANDLE",
                    );
                }
                cur = tree.node(c).parent();
            }
        }
    }
}

#[test]
fn spatial_offscreen_rounded_scroll_overscan_parity_and_reuse() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full().gap(8.0);
        for i in 0..40 {
            let card = match i % 3 {
                0 => col()
                    .key(format!("card-{i}"))
                    .w_full()
                    .h(60.0)
                    .shrink_by(0.0)
                    .padding(1.0)
                    .border(1.0, rgb(0.32, 0.36, 0.44))
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(
                        el().key(format!("hdr-{i}"))
                            .w_full()
                            .h(20.0)
                            .shrink_by(0.0)
                            .clip_corners([5.0, 5.0, 0.0, 0.0])
                            .fill(palette(i)),
                    )
                    .child(
                        el().key(format!("body-{i}"))
                            .size(180.0, 20.0)
                            .shrink_by(0.0)
                            .fill(palette(i + 2)),
                    ),
                1 => col()
                    .key(format!("card-{i}"))
                    .w_full()
                    .h(60.0)
                    .shrink_by(0.0)
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .fill(rgb(0.14, 0.16, 0.22))
                    .child(
                        el().key(format!("body-{i}"))
                            .size(220.0, 28.0)
                            .shrink_by(0.0)
                            .fill(palette(i + 1)),
                    ),
                _ => col()
                    .key(format!("card-{i}"))
                    .w_full()
                    .h(60.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.10, 0.12, 0.15))
                    .child(
                        el().key(format!("body-{i}"))
                            .size(140.0, 24.0)
                            .shrink_by(0.0)
                            .fill(palette(i + 3)),
                    ),
            };
            list = list.child(card);
        }
        col()
            .size(400.0, 200.0)
            .child(col().key("vp").size(400.0, 200.0).scroll(ScrollSpec::default()).child(list))
    }

    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let mut strict = mk(true);
    let mut copy = mk(true);
    let mut fresh = mk(true);
    let mut ref_off = mk(false);
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);

    assert_eq!(strict.spatial_nodes().len(), 2, "scrollport must stay on sid=1");
    assert_eq!(copy.spatial_nodes().len(), 2, "copy scrollport must stay on sid=1");

    let card0 = key_idx(&strict, "card-0");
    let card30 = key_idx(&strict, "card-30");
    let card39 = key_idx(&strict, "card-39");
    assert!(
        strict.core().paint.inh_cold_of(&strict.core().paint.inh_scratch[card0]).rounded.is_some(),
        "visible rounded card must retain inh_cold.rounded",
    );
    assert_eq!(
        strict.core().paint.inh_cold_of(&strict.core().paint.inh_scratch[card30]).rounded,
        None,
        "far-offscreen rounded card under NO_CLIP must clear inh_cold.rounded",
    );

    let mut t = 2.0 / 60.0;
    let mut saw_cull_shift_reuse = false;
    for y in [480.0_f32, 960.0, 1440.0, 2520.0, 1440.0, 480.0, 0.0] {
        let prev_builds = copy.core().paint.spatial.full_builds;
        let prev_cull = copy.core().paint.spatial.entries[1].cull_local_rect;
        with_spatial_nodes_enabled(true, || {
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, y);
                    false
                });
            }
            strict.frame(t);
            copy.frame(t);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(t);
        });
        with_spatial_nodes_enabled(false, || {
            ref_off.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, y);
                false
            });
            ref_off.frame(t);
        });

        let label = format!("y={y}");
        assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: PaintKeep mismatch");
        assert_eq!(copy.spatial_nodes().len(), 2, "{label}: sid=1 must not spill");
        assert_instances_byte_eq(&copy, &fresh, &label);
        assert_own_inh_flag_invariant(&copy, &label);
        let px_copy = render_cpu(&copy, 400, 200);
        let px_fresh = render_cpu(&fresh, 400, 200);
        let px_ref = render_cpu(&ref_off, 400, 200);
        assert_eq!(max_channel_diff(&px_copy, &px_fresh), 0, "{label}: copy vs fresh pixels");
        assert_eq!(max_channel_diff(&px_copy, &px_ref), 0, "{label}: copy vs non-spatial pixels");

        let cur_cull = copy.core().paint.spatial.entries[1].cull_local_rect;
        if copy.core().paint.spatial.full_builds > prev_builds && cur_cull != prev_cull {
            assert!(
                copy.core().paint.keep.or_init().last_kept > 0,
                "{label}: expected offscreen empty reuse across cull_local_rect shift",
            );
            saw_cull_shift_reuse = true;
        }
        t += 1.0 / 60.0;
    }
    assert!(saw_cull_shift_reuse, "expected at least one overscan-miss cull_local_rect shift");
    assert!(copy.core().paint.seen[card0], "card-0 must repaint when scrolled back to top");
    assert!(!copy.core().paint.seen[card39], "card-39 must be unseen at top");
}

#[test]
fn spatial_offscreen_dirty_clip_only_rounded_skips_and_verifies() {
    #[derive(Clone)]
    struct State {
        card_tick: u32,
        spacer_tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spacer_bg = if s.spacer_tick % 2 == 0 { rgb(0.08, 0.09, 0.11) } else { rgb(0.11, 0.13, 0.16) };
        let leaf_bg = if s.card_tick % 2 == 0 { rgb(0.22, 0.55, 0.85) } else { rgb(0.85, 0.35, 0.28) };
        col().size(400.0, 200.0).child(
            col().key("vp").size(400.0, 200.0).scroll(ScrollSpec::default()).child(
                col().key("list").w_full()
                    .child(el().key("spacer").w_full().h(800.0).shrink_by(0.0).fill(spacer_bg))
                    .child(
                        col().key("off-card").size(360.0, 60.0).shrink_by(0.0)
                            .padding(1.0)
                            .border(1.0, rgb(0.3, 0.35, 0.4))
                            .radius(6.0)
                            .clip_rounded(6.0)
                            .fill(rgb(0.14, 0.16, 0.20))
                            .child(
                                col().key("off-hdr").size(358.0, 20.0).shrink_by(0.0)
                                    .clip_corners([5.0, 5.0, 0.0, 0.0])
                                    .child(el().key("off-leaf").size(120.0, 12.0).shrink_by(0.0).fill(leaf_bg)),
                            ),
                    ),
            ),
        )
    }

    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(State { card_tick: 0, spacer_tick: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let mut copy = mk(true);
    let mut fresh = mk(true);
    let mut ref_off = mk(false);
    copy.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    assert_eq!(copy.spatial_nodes().len(), 2);

    let card_idx = key_idx(&copy, "off-card");
    let leaf_idx = key_idx(&copy, "off-leaf");
    with_spatial_nodes_enabled(true, || {
        for rt in [&mut copy, &mut fresh] {
            rt.update(|s, tx| { tx.instant(); s.card_tick = 1; });
        }
        let _ = take_offscreen_subtree_skip_ranges();
        copy.frame(2.0 / 60.0);
        let skips = take_offscreen_subtree_skip_ranges();
        assert!(
            skips.iter().any(|&(a, b)| a == card_idx && b == leaf_idx + 1),
            "expected clip-only rounded offscreen card to skip; got {skips:?}",
        );
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(2.0 / 60.0);
    });
    assert_instances_byte_eq(&copy, &fresh, "dirty-skip");
    assert_own_inh_flag_invariant(&copy, "dirty-skip");

    // Verify skipped clip-only record bit-for-bit against a fresh paint under strict mode.
    copy.set_paint_keep_copies(false);
    with_spatial_nodes_enabled(true, || {
        copy.update(|s, tx| { tx.instant(); s.spacer_tick = 1; });
        copy.frame(3.0 / 60.0);
    });
    assert_eq!(copy.paint_keep_mismatches(), 0, "skipped clip-only record failed strict verify");

    // Reveal the card and confirm pixels match non-spatial reference.
    with_spatial_nodes_enabled(true, || {
        copy.update_if(|_, tx| { tx.scroll_to_instant("vp", 0.0, 760.0); false });
        copy.frame(4.0 / 60.0);
    });
    with_spatial_nodes_enabled(false, || {
        ref_off.update(|s, tx| { tx.instant(); s.card_tick = 1; s.spacer_tick = 1; tx.scroll_to_instant("vp", 0.0, 760.0); });
        ref_off.frame(4.0 / 60.0);
    });
    assert!(copy.core().paint.seen[card_idx], "revealed rounded card must be seen");
    assert_eq!(max_channel_diff(&render_cpu(&copy, 400, 200), &render_cpu(&ref_off, 400, 200)), 0);
}

#[test]
fn cull_shift_reuse_rejects_intersecting_and_unbounded_cull() {
    let mut sp = SpatialTree::default();
    let prev = [0.0, -100.0, 400.0, 300.0];
    let cur = [0.0, 380.0, 400.0, 780.0];
    sp.entries.push(SpatialEntry::IDENTITY);
    sp.entries.push(SpatialEntry {
        parent: 0,
        node_id: NodeId(7),
        node_idx: 1,
        kind: SpatialKind::Scroll,
        cull_local_rect: cur,
        ..SpatialEntry::IDENTITY
    });
    sp.prev_scopes.push(PrevSpatialScope {
        node_id: NodeId(0), parent: 0, kind: SpatialKind::Scroll, outline_glide: false,
        populated_local_rect: [0.0; 4], cull_local_rect: [0.0; 4],
        offset: [0.0; 2], offset_pt: [0.0; 2], base_y_pt: 0.0, clip: NO_CLIP,
    });
    sp.prev_scopes.push(PrevSpatialScope {
        node_id: NodeId(7), parent: 0, kind: SpatialKind::Scroll, outline_glide: false,
        populated_local_rect: prev, cull_local_rect: prev,
        offset: [0.0; 2], offset_pt: [0.0; 2], base_y_pt: 0.0, clip: [0.0, 0.0, 400.0, 200.0],
    });
    sp.prev_had_spatial = true;
    sp.prev_node_sid = vec![0, 0, 1];
    sp.active_stack.push((1, 1));

    assert_eq!(sp.active_cull_local_rect(), Some(cur));
    assert!(!sp.can_reuse_keep_node(2, 2));
    assert_eq!(sp.keep_cull_shifted_rects(2, 2), Some((prev, cur)));
    assert!(!rect_disjoint_from_cull([0.0, 400.0, 400.0, 460.0], cur, 3.0));
    assert!(!rect_disjoint_from_cull([0.0, 782.0, 400.0, 840.0], cur, 3.0));
    assert!(rect_disjoint_from_cull([0.0, 784.0, 400.0, 840.0], cur, 3.0));
    assert!(!rect_disjoint_from_cull([0.0, f32::NAN, 400.0, 900.0], cur, 3.0));

    // Open, empty, or non-finite cull rects and non-Scroll scopes must fail closed.
    for bad in [NO_CLIP, [0.0; 4], [0.0, f32::NAN, 400.0, 780.0], [0.0, f32::NEG_INFINITY, 400.0, 780.0]] {
        sp.entries[1].cull_local_rect = bad;
        assert_eq!(sp.active_cull_local_rect(), None, "bad={bad:?}");
        assert!(!sp.can_reuse_keep_node(2, 2), "bad={bad:?}");
        assert_eq!(sp.keep_cull_shifted_rects(2, 2), None, "bad={bad:?}");
    }
    sp.entries[1].cull_local_rect = cur;
    sp.entries[1].kind = SpatialKind::Sticky;
    sp.prev_scopes[1].kind = SpatialKind::Sticky;
    assert!(!sp.can_reuse_keep_node(2, 2));
    assert_eq!(sp.keep_cull_shifted_rects(2, 2), None);

    sp.entries[1].kind = SpatialKind::Scroll;
    sp.prev_scopes[1].kind = SpatialKind::Scroll;
    sp.entries[1].cull_local_rect = prev;
    assert!(sp.can_reuse_keep_node(2, 2));
    assert_eq!(sp.keep_cull_shifted_rects(2, 2), None);
}

fn assert_skip_rec_and_inh_parity<S: 'static>(
    copy: &Runtime<S>,
    fresh: &Runtime<S>,
    ranges: &[(usize, usize)],
    label: &str,
) {
    let (cp, fp) = (&copy.core().paint, &fresh.core().paint);
    let (ck, fk) = (cp.keep.or_init(), fp.keep.or_init());
    assert_eq!(cp.drawn.len(), fp.drawn.len(), "{label}: drawn len");
    for (idx, (&d1, &d2)) in cp.drawn.iter().zip(&fp.drawn).enumerate() {
        assert_eq!(d1.map(f32::to_bits), d2.map(f32::to_bits), "{label}: drawn[{idx}]");
    }
    for &(start, end) in ranges {
        for j in start..end {
            assert!(!cp.seen[j], "{label}: skipped node {j} marked seen");
            let (r1, r2) = (ck.recs[j], fk.recs[j]);
            assert_eq!(r1.inst_len, 0, "{label}: skipped PaintRec[{j}] must be empty");
            assert_eq!(r1.epoch, copy.core().tree.node(j).epoch, "{label}: copy PaintRec[{j}].epoch");
            assert_eq!(r2.epoch, fresh.core().tree.node(j).epoch, "{label}: fresh PaintRec[{j}].epoch");
            assert_eq!(
                (
                    r1.id, r1.own, r1.inh, r1.parent_slot, r1.subtree_len, r1.inst_start,
                    r1.extra_base_and_slot, r1.inst_len, r1.range_mask, r1.flags,
                ),
                (
                    r2.id, r2.own, r2.inh, r2.parent_slot, r2.subtree_len, r2.inst_start,
                    r2.extra_base_and_slot, r2.inst_len, r2.range_mask, r2.flags,
                ),
                "{label}: PaintRec[{j}] mismatch",
            );
            let (s1, s2) = (ck.shift[j], fk.shift[j]);
            assert_eq!(
                (
                    s1.inh_base,
                    s1.bounds.map(f32::to_bits),
                    s1.cull.map(f32::to_bits),
                    s1.flags,
                    s1.contain,
                    s1.extra_flags,
                ),
                (
                    s2.inh_base,
                    s2.bounds.map(f32::to_bits),
                    s2.cull.map(f32::to_bits),
                    s2.flags,
                    s2.contain,
                    s2.extra_flags,
                ),
                "{label}: ShiftRec[{j}] mismatch",
            );
            let (h1, h2) = (cp.inh_scratch[j], fp.inh_scratch[j]);
            assert_eq!(
                (
                    h1.opacity.to_bits(),
                    h1.dx.to_bits(),
                    h1.dy.to_bits(),
                    h1.rigid.map(f32::to_bits),
                    h1.flags,
                ),
                (
                    h2.opacity.to_bits(),
                    h2.dx.to_bits(),
                    h2.dy.to_bits(),
                    h2.rigid.map(f32::to_bits),
                    h2.flags,
                ),
                "{label}: Inh[{j}] scalar mismatch",
            );
            assert!(h1.scale_motion == h2.scale_motion, "{label}: Inh[{j}] scale_motion");
            assert!(cp.inh_mod_of(&h1).eq_bits(fp.inh_mod_of(&h2)), "{label}: InhMod[{j}]");
            let (c1, c2) = (cp.inh_clips_of(&h1), fp.inh_clips_of(&h2));
            assert_eq!(
                (c1.0.map(f32::to_bits), c1.1.map(f32::to_bits)),
                (c2.0.map(f32::to_bits), c2.1.map(f32::to_bits)),
                "{label}: InhClips[{j}]",
            );
            assert!(cp.inh_cold_of(&h1) == fp.inh_cold_of(&h2), "{label}: InhCold[{j}]");
        }
    }
}

fn spans_cover(ranges: &[(usize, usize)], idx: usize) -> bool {
    ranges.iter().any(|&(s, e)| idx >= s && idx < e)
}

#[test]
fn cross_fade_and_non_spatial_scroll_offscreen_skip_parity() {
    const DT: f64 = 1.0 / 60.0;
    #[derive(Clone)]
    struct State {
        open: bool,
        delay: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        if !s.open {
            return col()
                .key("start-page")
                .size(400.0, 200.0)
                .fill(rgb(0.06, 0.07, 0.09))
                .child(el().key("start-box").size(80.0, 24.0).fill(rgb(0.2, 0.3, 0.4)));
        }
        let mut list = col()
            .key("list")
            .w_full()
            .child(el().key("spacer").w_full().h(800.0).shrink_by(0.0).fill(rgb(0.08, 0.09, 0.11)))
            .child(
                col()
                    .key("off-plain")
                    .w_full()
                    .h(30.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.12, 0.16, 0.22))
                    .child(el().key("off-plain-leaf").size(60.0, 12.0).fill(rgb(0.3, 0.5, 0.7))),
            )
            .child(
                col()
                    .key("off-txt-wrap")
                    .w_full()
                    .h(20.0)
                    .shrink_by(0.0)
                    .child(text("Offscreen heading").key("off-txt")),
            )
            .child(
                col()
                    .key("off-code")
                    .size(360.0, 60.0)
                    .shrink_by(0.0)
                    .border(0.5, rgb(0.3, 0.35, 0.4))
                    .border_layout()
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .fill(rgb(0.14, 0.16, 0.20))
                    .child(
                        col()
                            .key("off-code-hdr")
                            .size(350.0, 20.0)
                            .shrink_by(0.0)
                            .clip_corners([5.0, 5.0, 0.0, 0.0])
                            .child(el().key("off-code-leaf").size(100.0, 12.0).fill(palette(1))),
                    ),
            )
            .child(
                col()
                    .key("off-table")
                    .size(360.0, 60.0)
                    .shrink_by(0.0)
                    .clip_rounded(6.0)
                    .fill(rgb(0.11, 0.13, 0.17))
                    .child(el().key("off-table-cell").size(120.0, 20.0).fill(palette(2))),
            );
        // Push node count past MIN_BANK_NODES (64) to exercise BankStamp capture parity in debug.
        for k in 0..20 {
            list = list.child(
                col()
                    .key(format!("tail-{k}"))
                    .w_full()
                    .h(40.0)
                    .shrink_by(0.0)
                    .child(el().key(format!("tail-a-{k}")).size(10.0, 10.0))
                    .child(el().key(format!("tail-b-{k}")).size(10.0, 10.0)),
            );
        }
        let viewer = col()
            .key("viewer")
            .size(400.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(list);
        if s.delay > 0.0 { viewer.enter_delay(s.delay) } else { viewer }
    }

    for (spatial, delay) in [(true, 0.0_f32), (false, 0.0), (false, 0.1)] {
        let mk = || {
            with_spatial_nodes_enabled(spatial, || {
                let mut rt = Runtime::new(
                    State { open: false, delay },
                    view,
                    (400.0, 200.0),
                    Env::new(true, 1.0),
                );
                rt.set_system_reduced_motion(false);
                rt.frame(0.0);
                rt.frame(DT);
                rt
            })
        };
        let (mut strict, mut copy, mut fresh) = (mk(), mk(), mk());
        strict.set_paint_keep_strict(true);
        copy.set_paint_keep_strict(true);
        copy.set_paint_keep_copies(true);

        let tag = format!("spatial={spatial} delay={delay}");
        let skips = with_spatial_nodes_enabled(spatial, || {
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.update(|s, _| s.open = true);
            }
            strict.frame(DT);
            let _ = take_offscreen_subtree_skip_ranges();
            copy.frame(DT);
            let skips = take_offscreen_subtree_skip_ranges();
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(DT);
            skips
        });
        assert_eq!(strict.paint_keep_mismatches(), 0, "{tag}: f1 strict mismatch");
        assert!(!copy.core().scene.exiting().is_empty(), "{tag}: expected exiting start-page");
        let list_i = key_idx(&copy, "list");
        let pinh = copy.core().paint.inh_scratch[list_i];
        assert!(copy.core().paint.inh_cold_of(&pinh).in_scroll, "{tag}: expected in_scroll");
        if delay > 0.0 {
            assert_eq!(pinh.opacity.to_bits(), 0.0_f32.to_bits(), "{tag}: expected opacity 0");
            assert_ne!(pinh.mod_id, 0, "{tag}: expected opacity-only InhMod at opacity 0");
        } else {
            assert!(pinh.opacity > 0.001 && pinh.opacity < 1.0, "{tag}: opacity={}", pinh.opacity);
        }
        let plain_i = key_idx(&copy, "off-plain");
        let txt_i = key_idx(&copy, "off-txt-wrap");
        let code_i = key_idx(&copy, "off-code");
        let table_i = key_idx(&copy, "off-table");
        for (name, idx) in [
            ("off-plain", plain_i),
            ("off-txt-wrap", txt_i),
            ("off-code", code_i),
            ("off-table", table_i),
        ] {
            assert!(spans_cover(&skips, idx), "{tag}: {name} did not skip; got {skips:?}");
        }
        assert_instances_byte_eq(&copy, &fresh, &tag);
        assert_skip_rec_and_inh_parity(&copy, &fresh, &skips, &tag);
        assert_own_inh_flag_invariant(&copy, &tag);
        assert_eq!(max_channel_diff(&render_cpu(&copy, 400, 200), &render_cpu(&fresh, 400, 200)), 0);

        // Step fade frames and confirm skipped subtrees reuse cleanly without mismatches.
        let mut saw_fade_reuse = false;
        for step in 2..=12 {
            with_spatial_nodes_enabled(spatial, || {
                strict.frame(DT);
                copy.frame(DT);
                fresh.core_mut().paint.keep.or_insert().off_once = true;
                fresh.frame(DT);
            });
            let st_tag = format!("{tag} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{st_tag}: strict mismatch");
            assert_instances_byte_eq(&copy, &fresh, &st_tag);
            assert_own_inh_flag_invariant(&copy, &st_tag);
            if copy.core().paint.keep.or_init().last_kept > 0 {
                saw_fade_reuse = true;
            }
        }
        if delay == 0.0 {
            assert!(saw_fade_reuse, "{tag}: expected reuse across subsequent fade frames");
        }

        // Complete the fade, scroll to reveal the previously skipped cards, and check pixels.
        with_spatial_nodes_enabled(spatial, || {
            for _ in 0..180 {
                strict.frame(DT);
                let moving = copy.frame(DT);
                fresh.frame(DT);
                if !moving {
                    break;
                }
            }
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.update_if(|_, tx| {
                    tx.scroll_to_instant("viewer", 0.0, 800.0);
                    false
                });
            }
            strict.frame(DT);
            copy.frame(DT);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(DT);
        });
        assert_eq!(strict.paint_keep_mismatches(), 0, "{tag}: post-scroll strict mismatch");
        assert!(copy.core().paint.seen[plain_i], "{tag}: off-plain must paint after scroll");
        assert!(copy.core().paint.seen[code_i], "{tag}: off-code must paint after scroll");
        assert!(copy.core().paint.seen[table_i], "{tag}: off-table must paint after scroll");
        assert_instances_byte_eq(&copy, &fresh, &format!("{tag} post-scroll"));
        assert_eq!(max_channel_diff(&render_cpu(&copy, 400, 200), &render_cpu(&fresh, 400, 200)), 0);
    }
}

#[test]
fn offscreen_skip_exiting_parent_and_cap_and_scroll_gates_fail_closed() {
    const DT: f64 = 1.0 / 60.0;
    #[derive(Clone)]
    struct State {
        exits: usize,
        show_kid: bool,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut ex_row = row().key("ex-row").size(400.0, 10.0).shrink_by(0.0);
        for k in 0..s.exits {
            ex_row = ex_row.child(
                el().key(format!("ex-{k}")).size(4.0, 4.0).shrink_by(0.0).fill(Color::WHITE),
            );
        }
        let dirty = if s.tick % 2 == 0 { rgb(0.2, 0.3, 0.4) } else { rgb(0.4, 0.3, 0.2) };
        let mut wrap = col()
            .key("off-wrap")
            .size(360.0, 80.0)
            .shrink_by(0.0)
            .fill(dirty)
            .child(el().key("keep-kid").size(40.0, 20.0).shrink_by(0.0).fill(dirty));
        if s.show_kid {
            wrap = wrap.child(el().key("exit-kid").size(40.0, 20.0).shrink_by(0.0).fill(palette(3)));
        }
        col()
            .size(400.0, 200.0)
            .child(ex_row)
            .child(
                col()
                    .key("vp")
                    .size(400.0, 190.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .child(el().key("spacer").w_full().h(800.0).shrink_by(0.0))
                            .child(wrap)
                            .child(
                                col()
                                    .key("off-clip")
                                    .size(360.0, 50.0)
                                    .shrink_by(0.0)
                                    .border(0.5, rgb(0.3, 0.3, 0.3))
                                    .border_layout()
                                    .clip_rounded(6.0)
                                    .fill(dirty),
                            )
                            .child(
                                col()
                                    .key("off-shadow")
                                    .size(360.0, 50.0)
                                    .shrink_by(0.0)
                                    .clip_rounded(6.0)
                                    .shadow(1.0, 2.0, Color::WHITE)
                                    .fill(dirty),
                            ),
                    ),
            )
    }

    // 1. Exiting child whose parent is inside off-wrap blocks off-wrap while off-clip still skips.
    with_spatial_nodes_enabled(false, || {
        let mk = || {
            let mut rt = Runtime::new(
                State { exits: 0, show_kid: true, tick: 0 },
                view,
                (400.0, 200.0),
                Env::new(true, 1.0),
            );
            rt.set_system_reduced_motion(false);
            rt.frame(0.0);
            rt.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, 800.0);
                false
            });
            rt.frame(DT);
            rt.frame(DT);
            rt
        };
        let (mut strict, mut copy, mut fresh) = (mk(), mk(), mk());
        strict.set_paint_keep_strict(true);
        copy.set_paint_keep_strict(true);
        copy.set_paint_keep_copies(true);
        // Remove exit-kid while it was visible on the prior frame (avoiding unseen_cut),
        // then jump scroll back to 0.0 so off-wrap is off-screen on the same paint pass.
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.update(|s, tx| {
                s.show_kid = false;
                s.tick = 1;
                tx.scroll_to_instant("vp", 0.0, 0.0);
            });
        }
        strict.frame(DT);
        let _ = take_offscreen_subtree_skip_ranges();
        copy.frame(DT);
        let skips = take_offscreen_subtree_skip_ranges();
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(DT);
        let wrap_i = key_idx(&copy, "off-wrap");
        let clip_i = key_idx(&copy, "off-clip");
        let shadow_i = key_idx(&copy, "off-shadow");
        assert_eq!(copy.core().scene.exiting().len(), 1);
        let ex_id = copy.core().scene.exiting()[0];
        let ex_i = copy.core().tree.node_index.get(&ex_id).expect("exiting root in node_index");
        assert_eq!(copy.core().tree.node(ex_i).parent(), Some(wrap_i));
        assert!(!spans_cover(&skips, wrap_i), "off-wrap with exiting child must not skip: {skips:?}");
        assert!(spans_cover(&skips, clip_i), "off-clip sibling should skip: {skips:?}");
        assert!(!spans_cover(&skips, shadow_i), "off-shadow must not skip: {skips:?}");
        assert_eq!(strict.paint_keep_mismatches(), 0);
        assert_instances_byte_eq(&copy, &fresh, "exiting-child-parent");
    });

    // 2. 64 unrelated exiting roots skip; 65 fail closed; non-zero scroll blocks is_clip_only.
    for count in [64usize, 65] {
        with_spatial_nodes_enabled(false, || {
            let mut rt = Runtime::new(
                State { exits: count, show_kid: false, tick: 0 },
                view,
                (400.0, 200.0),
                Env::new(true, 1.0),
            );
            rt.set_system_reduced_motion(false);
            rt.set_paint_keep_copies(true);
            rt.frame(0.0);
            rt.frame(DT);
            rt.update(|s, _| {
                s.exits = 0;
                s.tick = 1;
            });
            let _ = take_offscreen_subtree_skip_ranges();
            rt.frame(DT);
            let skips = take_offscreen_subtree_skip_ranges();
            assert_eq!(rt.core().scene.exiting().len(), count);
            let clip_i = key_idx(&rt, "off-clip");
            assert_eq!(
                spans_cover(&skips, clip_i),
                count <= 64,
                "count={count}: skips={skips:?}",
            );
        });
    }

    with_spatial_nodes_enabled(false, || {
        let mut rt = Runtime::new(
            State { exits: 0, show_kid: false, tick: 0 },
            view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_paint_keep_copies(true);
        rt.frame(0.0);
        rt.frame(DT);
        rt.update(|s, tx| {
            tx.instant();
            tx.scroll_to_instant("vp", 0.0, 10.0);
            s.tick = 1;
        });
        let _ = take_offscreen_subtree_skip_ranges();
        rt.frame(DT);
        let skips = take_offscreen_subtree_skip_ranges();
        let clip_i = key_idx(&rt, "off-clip");
        assert!(!spans_cover(&skips, clip_i), "non-zero scroll must block clip-only skip: {skips:?}");

        // Direct call fail-closed checks on bad opacity, non-opacity InhMod, and exiting state.
        use rune_motion::snap::SnapScale;
        use rune_runtime_paint::runtime::paint::build::pose::{OffscreenFail, PresentedOriginStack};
        use rune_runtime_paint::runtime::paint::keep::SCAN_KEEP;
        use rune_runtime_paint::runtime::paint::keep::layout_shift::offscreen::PaintKeepLayoutShiftOffscreenCoreExt as _;
        let list_i = key_idx(&rt, "list");
        let exit_slot = key_idx(&rt, "off-shadow");
        let core = rt.core_mut();
        let clip_id = core.tree.node(clip_i).id;
        let p0 = core.scene_presented(clip_id).expect("presented");
        {
            let k = core.paint.keep.or_insert();
            (k.recording, k.on, k.in_lifted) = (true, true, false);
            k.recs[clip_i].set_keep(true);
            let n = core.tree.slot_cap();
            if k.scan_flags.len() < n {
                k.scan_flags.resize(n, SCAN_KEEP);
            }
            k.scan_flags[clip_i] |= SCAN_KEEP;
        }
        let base_pinh = inh::Inh::default();
        let clips = core.paint.inh_clips_of(&base_pinh);
        let snap = SnapScale::new(1.0);
        let vp = [0.0, 0.0, 400.0, 200.0];
        let mut origins = PresentedOriginStack::new();
        for bad_op in [-0.0_f32, -0.1, 1.1, f32::NAN] {
            let mut pinh = base_pinh;
            pinh.opacity = bad_op;
            assert!(
                core.try_skip_offscreen_subtree(
                    clip_i, &p0, 0.0, &mut origins, &pinh, clips, None, 0, 0, vp, 1.0, snap, false, &mut OffscreenFail::NONE,
                )
                .is_none(),
                "bad_op={bad_op:?}",
            );
        }
        let bad_mod_id = core.paint.store_inh_mod(
            0,
            inh::InhMod { scale: 2.0, ..inh::InhMod::DEFAULT },
        );
        let mut mod_pinh = core.paint.inh_scratch[list_i];
        mod_pinh.mod_id = bad_mod_id;
        let mod_clips = core.paint.inh_clips_of(&mod_pinh);
        assert!(
            core.try_skip_offscreen_subtree(
                clip_i, &p0, 0.0, &mut origins, &mod_pinh, mod_clips, None, mod_pinh.cold,
                mod_pinh.clip_id, vp, 1.0, snap, false, &mut OffscreenFail::NONE,
            )
            .is_none(),
            "non-opacity InhMod must fail closed",
        );
        // Simulate exiting_count() > 0 while scene.exiting() is empty.
        core.tree.set_slot_exiting_for_test(exit_slot, true);
        core.tree.mark_topo_synced();
        assert!(core.tree.exiting_count() > 0 && core.scene.exiting().is_empty());
        let ok_pinh = inh::Inh::default();
        assert!(
            core.try_skip_offscreen_subtree(
                clip_i, &p0, 0.0, &mut origins, &ok_pinh, clips, None, 0, 0, vp, 1.0, snap, false, &mut OffscreenFail::NONE,
            )
            .is_none(),
            "exiting_count() > 0 with empty scene.exiting must fail closed",
        );
        core.tree.set_slot_exiting_for_test(exit_slot, false);
        core.tree.mark_topo_synced();
        core.scene.remove(clip_id);
        assert!(
            core.try_skip_offscreen_subtree(
                clip_i, &p0, 0.0, &mut origins, &ok_pinh, clips, None, 0, 0, vp, 1.0, snap, false, &mut OffscreenFail::NONE,
            )
            .is_none(),
            "exiting root inside subtree must fail closed",
        );
    });
}
