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
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el};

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
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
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
    let nodes = &core.tree.nodes;
    let inh_scratch = &core.paint.inh_scratch;
    for (idx, n) in nodes.iter().enumerate() {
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
                cur = nodes[c].parent();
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
        offset: [0.0; 2], offset_pt: [0.0; 2], clip: NO_CLIP,
    });
    sp.prev_scopes.push(PrevSpatialScope {
        node_id: NodeId(7), parent: 0, kind: SpatialKind::Scroll, outline_glide: false,
        populated_local_rect: prev, cull_local_rect: prev,
        offset: [0.0; 2], offset_pt: [0.0; 2], clip: [0.0, 0.0, 400.0, 200.0],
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
