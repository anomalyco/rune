//! Unit tests for fused spatial draw-chunk hashing, deferred local bounds, and verbatim-copy skips.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;
use rune_motion::NodeId;
use rune_paint::{NO_CLIP, SpatialNode, pack_kind_spatial, unpack_kind_spatial};
use rune_runtime::runtime::paint::spatial::{SpatialEntry, SpatialKind, SpatialTree};

use super::{
    EMPTY_LOCAL_BOUNDS, Instance, Kind, LocalBoundsAcc, PaintKeep, UNBOUNDED_LOCAL_BOUNDS,
    accumulate_inst_local_bounds, active_clean_spans, chunk_digest,
    rebuild_spatial_draw_chunks_inner, try_skip_verbatim_chunk,
};

fn inst_of(kind: Kind, sid: u16, rect: [f32; 4], clip: [f32; 4]) -> Instance {
    let mut i = Instance::zeroed();
    i.params[1] = pack_kind_spatial(kind, sid);
    i.rect = rect;
    i.clip = clip;
    i
}

fn oracle_bounds(slice: &[Instance]) -> [i32; 4] {
    let mut acc = EMPTY_LOCAL_BOUNDS;
    for inst in slice {
        accumulate_inst_local_bounds(&mut acc, inst);
    }
    acc
}

fn fused_bounds(slice: &[Instance]) -> [i32; 4] {
    let mut acc = LocalBoundsAcc::new();
    for inst in slice {
        let (kind, _) = unpack_kind_spatial(inst.params[1]);
        acc.push_inst(inst, kind);
    }
    acc.finish()
}

fn test_spatial_tree(scopes: usize) -> SpatialTree {
    let mut sp = SpatialTree::default();
    sp.entries.push(SpatialEntry::IDENTITY);
    sp.nodes.push(SpatialNode::IDENTITY);
    for idx in 1..=scopes {
        sp.entries.push(SpatialEntry {
            parent: 0,
            node_id: NodeId(idx as u64 * 17),
            node_idx: idx,
            kind: SpatialKind::Scroll,
            ..SpatialEntry::IDENTITY
        });
        sp.nodes.push(SpatialNode::IDENTITY);
    }
    sp.frame_vp = [0.0, 0.0, 400.0, 400.0];
    sp
}

#[test]
fn chunk_digest_detects_bit_flips_signed_zero_and_swaps() {
    let base = [Instance::zeroed(); 2];
    let d0 = chunk_digest(&base);
    assert_eq!(d0, chunk_digest(&base));
    assert_ne!(d0, chunk_digest(&base[..1]));

    // Single-bit flip in every byte (including bit 63 of every u64 lane).
    for byte in [0usize, 7, 8, 15, 16, 23, 24, 31, 63, 127] {
        for bit in [0u8, 7] {
            let mut m = base;
            bytemuck::bytes_of_mut(&mut m[0])[byte] ^= 1u8 << bit;
            assert_ne!(chunk_digest(&m), d0, "missed flip byte={byte} bit={bit}");
        }
    }

    // +0.0 vs -0.0.
    let mut neg = base;
    neg[0].rect[0] = -0.0;
    assert_ne!(chunk_digest(&neg), d0);

    // Swapped instances.
    let mut a = base;
    a[0].rect[0] = 1.0;
    a[1].rect[0] = 2.0;
    let mut b = a;
    b.swap(0, 1);
    assert_ne!(chunk_digest(&a), chunk_digest(&b));

    // Swapped adjacent 64-bit lanes within one instance.
    let mut l1 = base;
    l1[0].rect = [1.0, 2.0, 3.0, 4.0];
    let mut l2 = base;
    l2[0].rect = [3.0, 4.0, 1.0, 2.0];
    assert_ne!(chunk_digest(&l1), chunk_digest(&l2));
}

#[test]
fn unpack_kind_spatial_and_fused_bounds_match_oracle() {
    for raw_k in 0..=15u8 {
        if let Some(kind) = Kind::from_u8(raw_k) {
            for sid in [0u16, 1, 7, 255] {
                let inst = inst_of(kind, sid, [1.0, 2.0, 3.0, 4.0], NO_CLIP);
                assert_eq!(unpack_kind_spatial(inst.params[1]), (inst.kind(), inst.spatial_id()));
            }
        }
    }
    for v in [
        0.0f32,
        -0.0,
        1.5,
        99.0,
        -1.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::from_bits(rune_paint::SPATIAL_PARAMS_TAG),
        f32::from_bits(rune_paint::SPATIAL_PARAMS_TAG | (1 << 4) | 15),
    ] {
        assert_eq!(unpack_kind_spatial(v), (Kind::from_f32(v), rune_paint::unpack_spatial_id(v)));
    }

    let mut rounded = inst_of(Kind::Rect, 1, [10.0, 10.0, 20.0, 20.0], NO_CLIP);
    rounded.radii = [4.0; 4];
    let mut soft = inst_of(Kind::Rect, 1, [10.0, 10.0, 20.0, 20.0], NO_CLIP);
    soft.params[2] = 3.0;
    let mut soft_nan = soft;
    soft_nan.params[2] = f32::NAN;
    let mut banded = inst_of(Kind::Rect, 1, [10.0, 10.0, 50.0, 50.0], NO_CLIP);
    banded.uv = [2.0, 3.0, -15.0, 20.0];
    let mut rot_glyph = inst_of(Kind::Glyph, 1, [12.0, 14.0, 8.0, 12.0], NO_CLIP);
    rot_glyph.params[0] = 0.7;
    let mut unknown = Instance::zeroed();
    unknown.params[1] = 99.0;
    unknown.rect = [0.0, 0.0, 10.0, 10.0];
    unknown.clip = NO_CLIP;

    let cases = [
        inst_of(Kind::Rect, 0, [5.0, 6.0, 10.0, 12.0], NO_CLIP),
        inst_of(Kind::Rect, 2, [5.0, 6.0, 10.0, 12.0], [8.0, 8.0, 12.0, 15.0]),
        inst_of(Kind::Rect, 2, [5.0, 6.0, 10.0, 12.0], [8.25, 8.0, 12.75, 15.0]),
        inst_of(Kind::Rect, 1, [5.25, 6.5, 10.0, 12.0], NO_CLIP),
        inst_of(Kind::Rect, 0, [0.0, 0.0, 0.0, 10.0], NO_CLIP),
        inst_of(Kind::Rect, 0, [0.0, 0.0, -5.0, 10.0], NO_CLIP),
        inst_of(Kind::Rect, 0, [0.0, 0.0, -0.5, 10.0], NO_CLIP),
        inst_of(Kind::Rect, 0, [0.0, 0.0, 10.0, 10.0], [5.0, 5.0, 5.0, 10.0]),
        inst_of(Kind::Rect, 0, [0.0, 0.0, 10.0, 10.0], [10.5, 0.0, 20.0, 10.0]),
        inst_of(Kind::Rect, 0, [0.0, 0.0, 10.0, 10.0], [20.0, 0.0, 30.0, 10.0]),
        inst_of(Kind::Rect, 0, [0.0, 0.0, 10.0, 10.0], [f32::NAN, 0.0, 10.0, 10.0]),
        inst_of(Kind::Rect, 0, [0.0, 0.0, 0.0, 0.0], [f32::NAN, 0.0, 10.0, 10.0]),
        inst_of(Kind::Rect, 0, [f32::NAN, 0.0, 10.0, 10.0], NO_CLIP),
        inst_of(
            Kind::Rect,
            0,
            [10.0, 10.0, 20.0, 20.0],
            [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY],
        ),
        inst_of(Kind::Rect, 0, [1.0e8, 0.0, 20.0, 20.0], [0.0, 0.0, 2.0e8, 20.0]),
        inst_of(Kind::Rect, 0, [f32::NEG_INFINITY, 0.0, f32::INFINITY, 10.0], NO_CLIP),
        inst_of(Kind::Glyph, 1, [3.2, 4.8, 7.1, 9.3], [0.0, 0.0, 20.0, 20.0]),
        inst_of(Kind::Shadow, 1, [10.0, 10.0, 20.0, 20.0], NO_CLIP),
        rounded,
        soft,
        soft_nan,
        banded,
        rot_glyph,
        unknown,
    ];
    for (idx, inst) in cases.iter().enumerate() {
        assert_eq!(fused_bounds(&[*inst]), oracle_bounds(&[*inst]), "case {idx}");
    }
    let finite = &cases[..10];
    assert_eq!(fused_bounds(finite), oracle_bounds(finite));
    assert_eq!(fused_bounds(&[cases[0], cases[10]]), UNBOUNDED_LOCAL_BOUNDS);
    assert_eq!(fused_bounds(&[cases[0], unknown]), UNBOUNDED_LOCAL_BOUNDS);
}

#[test]
fn verbatim_copy_spans_skip_and_invalidate_conservatively() {
    let stamp = (7, 11, 0, 5);
    let mut k = PaintKeep::default();
    k.record_clean_inst_span(0, 0, 4);
    assert!(k.clean_inst_spans.is_empty());

    k.prev_instances_stamp = stamp;
    k.record_clean_inst_span(0, 0, 2);
    k.record_clean_inst_span(2, 2, 3);
    k.record_clean_inst_span(6, 10, 4);
    assert_eq!(k.clean_inst_spans, vec![(0, 0, 5), (6, 10, 4)]);
    k.invalidate_clean_inst_spans_from(8);
    assert_eq!(k.clean_inst_spans, vec![(0, 0, 5), (6, 10, 2)]);
    k.invalidate_clean_inst_spans_from(3);
    assert_eq!(k.clean_inst_spans, vec![(0, 0, 3)]);
    k.clear_clean_inst_spans();
    assert!(k.clean_inst_spans.is_empty());
    assert_eq!(k.prev_instances_stamp, (0, 0, 0, 0));

    let mut sp = test_spatial_tree(2);
    let prev_insts = vec![
        inst_of(Kind::Rect, 0, [0.0, 0.0, 10.0, 10.0], NO_CLIP),
        inst_of(Kind::Rect, 1, [1.0, 2.0, 12.0, 12.0], NO_CLIP),
        inst_of(Kind::Glyph, 1, [3.0, 4.0, 6.0, 8.0], NO_CLIP),
        inst_of(Kind::Rect, 2, [5.0, 5.0, 20.0, 20.0], NO_CLIP),
        inst_of(Kind::Rect, 2, [9.0, 9.0, 4.0, 4.0], NO_CLIP),
    ];
    rebuild_spatial_draw_chunks_inner(&prev_insts, &mut sp, stamp, &[], None);
    let base_chunks = sp.draw_chunks.clone();
    let saved_prev = sp.prev_draw_chunks.clone();
    assert_eq!(
        saved_prev.iter().map(|c| (c.start, c.len)).collect::<Vec<_>>(),
        vec![(0, 1), (1, 2), (3, 2)]
    );

    // Gate checks on active_clean_spans.
    k.instances = prev_insts.clone();
    k.prev_instances_stamp = stamp;
    k.recording = true;
    k.record_clean_inst_span(0, 0, 5);
    assert_eq!(active_clean_spans(&sp, Some(&k), stamp), &[(0, 0, 5)]);
    assert!(active_clean_spans(&sp, Some(&k), (0, 0, 0, 0)).is_empty());
    assert!(active_clean_spans(&sp, Some(&k), (7, 12, 0, 5)).is_empty());
    sp.retry_count = 1;
    assert!(active_clean_spans(&sp, Some(&k), stamp).is_empty());
    sp.retry_count = 0;
    k.swapped_from_bank = true;
    assert!(active_clean_spans(&sp, Some(&k), stamp).is_empty());
    k.swapped_from_bank = false;
    k.recording = false;
    assert!(active_clean_spans(&sp, Some(&k), stamp).is_empty());
    k.recording = true;
    k.off_once = true;
    assert!(active_clean_spans(&sp, Some(&k), stamp).is_empty());
    k.off_once = false;

    // Full verbatim copy skips chunk 1 and produces identical DrawChunks and revisions.
    let mut cursor = 0;
    assert!(try_skip_verbatim_chunk(&prev_insts, &saved_prev, &k.clean_inst_spans, &mut cursor, 1, 1, 1).is_some());
    let mut sp_skip = test_spatial_tree(2);
    sp_skip.prev_draw_chunks = saved_prev.clone();
    sp_skip.next_chunk_rev = sp.next_chunk_rev;
    rebuild_spatial_draw_chunks_inner(&prev_insts, &mut sp_skip, (8, 12, 0, 5), &k.clean_inst_spans, Some(&prev_insts));
    assert_eq!(sp_skip.draw_chunks, base_chunks);

    // Mutating chunk 2 after invalidation keeps earlier chunks unchanged and bumps chunk 2.
    let mut mutated = prev_insts.clone();
    mutated[4].rect[0] = 42.0;
    k.invalidate_clean_inst_spans_from(4);
    let mut sp_mut = test_spatial_tree(2);
    sp_mut.prev_draw_chunks = saved_prev.clone();
    sp_mut.next_chunk_rev = sp.next_chunk_rev;
    rebuild_spatial_draw_chunks_inner(&mutated, &mut sp_mut, (8, 13, 0, 5), &k.clean_inst_spans, Some(&prev_insts));
    assert_eq!(sp_mut.draw_chunks[0], base_chunks[0]);
    assert_eq!(sp_mut.draw_chunks[1], base_chunks[1]);
    assert_ne!(sp_mut.draw_chunks[2].revision, base_chunks[2].revision);

    // Partial span or mid-chunk start cannot skip.
    let mut c_part = 0;
    assert!(try_skip_verbatim_chunk(&prev_insts, &saved_prev, &[(1, 1, 1)], &mut c_part, 1, 1, 1).is_none());
    let mut c_mid = 0;
    assert!(try_skip_verbatim_chunk(&prev_insts, &saved_prev, &[(2, 2, 1)], &mut c_mid, 1, 2, 1).is_none());

    // Appending an instance with the same sid blocks the trailing-boundary skip.
    let mut extended = prev_insts.clone();
    extended.push(inst_of(Kind::Rect, 2, [30.0, 30.0, 5.0, 5.0], NO_CLIP));
    let mut c_ext = 0;
    assert!(try_skip_verbatim_chunk(&extended, &saved_prev, &[(0, 0, 5)], &mut c_ext, 2, 3, 2).is_none());
    let mut sp_ext = test_spatial_tree(2);
    sp_ext.prev_draw_chunks = saved_prev.clone();
    sp_ext.next_chunk_rev = sp.next_chunk_rev;
    rebuild_spatial_draw_chunks_inner(&extended, &mut sp_ext, (9, 13, 0, 6), &[(0, 0, 5)], Some(&prev_insts));
    assert_eq!(sp_ext.draw_chunks[0].revision, base_chunks[0].revision);
    assert_eq!(sp_ext.draw_chunks[1].revision, base_chunks[1].revision);
    assert_ne!(sp_ext.draw_chunks[2].revision, base_chunks[2].revision);
    assert_eq!(sp_ext.draw_chunks[2].range, 3..6);

    // Appending an ineligible Kind::Layer still fails closed even after skipping earlier chunks.
    let mut layered = prev_insts.clone();
    layered.push(inst_of(Kind::Layer, 0, [0.0, 0.0, 10.0, 10.0], NO_CLIP));
    let mut sp_layer = test_spatial_tree(2);
    sp_layer.prev_draw_chunks = saved_prev.clone();
    sp_layer.next_chunk_rev = sp.next_chunk_rev;
    rebuild_spatial_draw_chunks_inner(&layered, &mut sp_layer, (9, 14, 0, 6), &[(0, 0, 5)], Some(&prev_insts));
    assert!(sp_layer.draw_chunks.is_empty());
    assert!(sp_layer.has_layer_effects_in_chunks);

    // LoopSpatialPatch invalidation (`len == usize::MAX`) blocks skipping.
    let mut patched_prev = saved_prev;
    patched_prev[1].start = usize::MAX;
    patched_prev[1].len = usize::MAX;
    let mut c_loop = 0;
    assert!(try_skip_verbatim_chunk(&prev_insts, &patched_prev, &[(0, 0, 5)], &mut c_loop, 1, 1, 1).is_none());
}

#[test]
fn uniform_glyph_run_detects_all_128_byte_flips_and_matches_bounds_oracle() {
    let glyph = |sid: u16, rect: [f32; 4], uv0: [f32; 2], page: f32, clip: [f32; 4]| {
        let mut g = inst_of(Kind::Glyph, sid, rect, clip);
        g.fill = [0.2, 0.4, 0.6, 1.0];
        g.params[2] = page;
        g.params[3] = 1.25;
        g.uv = [uv0[0], uv0[1], 0.0, 0.0];
        g
    };
    let run = [
        glyph(1, [10.0, 20.0, 8.0, 14.0], [4.0, 8.0], 0.0, NO_CLIP),
        glyph(1, [18.0, 20.0, 9.0, 14.0], [16.0, 8.0], 0.0, NO_CLIP),
        glyph(1, [27.0, 20.0, 7.0, 14.0], [32.0, 8.0], 1.0, NO_CLIP),
        glyph(1, [34.0, 20.0, 8.0, 14.0], [48.0, 8.0], 1.0, NO_CLIP),
    ];
    let d0 = chunk_digest(&run);
    assert_eq!(d0, chunk_digest(&run));
    assert_ne!(d0, chunk_digest(&run[..3]));
    assert_ne!(d0, chunk_digest(&run[..1]));

    // Every single byte (0..128) on head and body glyphs affects the digest (breaking runs on the 12 template u64s).
    for idx in [0usize, 1, 2] {
        for byte in 0..128usize {
            for bit in [0u8, 7] {
                let mut m = run;
                bytemuck::bytes_of_mut(&mut m[idx])[byte] ^= 1u8 << bit;
                assert_ne!(chunk_digest(&m), d0, "missed flip idx={idx} byte={byte} bit={bit}");
            }
        }
    }

    // Signed zero distinctions across head and body glyphs (including params[0] = -0.0).
    for idx in [0usize, 1] {
        let mut neg_x = run; neg_x[idx].rect[0] = 0.0;
        let base_z = chunk_digest(&neg_x);
        neg_x[idx].rect[0] = -0.0;
        assert_ne!(chunk_digest(&neg_x), base_z, "rect signed zero idx={idx}");
        let mut neg_rot = run; neg_rot[idx].params[0] = -0.0;
        assert_ne!(chunk_digest(&neg_rot), d0, "params[0] signed zero idx={idx}");
    }

    // Swapping head/body or adjacent body glyphs changes the digest.
    let mut swap01 = run; swap01.swap(0, 1);
    let mut swap12 = run; swap12.swap(1, 2);
    assert_ne!(chunk_digest(&swap01), d0);
    assert_ne!(chunk_digest(&swap12), d0);

    // rebuild_spatial_draw_chunks_inner matches chunk_digest and oracle_bounds across standalone, bracketed, and split runs.
    let mixed = vec![
        inst_of(Kind::Rect, 1, [0.0, 0.0, 4.0, 4.0], NO_CLIP),
        run[0], run[1], run[2], run[3],
        inst_of(Kind::Rect, 1, [50.0, 20.0, 2.0, 14.0], NO_CLIP),
        glyph(2, [5.0, 5.0, 6.0, 8.0], [1.0, 2.0], 0.0, NO_CLIP),
    ];
    let mut sp = test_spatial_tree(2);
    rebuild_spatial_draw_chunks_inner(&mixed, &mut sp, (1, 1, 0, mixed.len()), &[], None);
    assert_eq!(sp.draw_chunks.len(), 2);
    assert_eq!(sp.prev_draw_chunks[0].digest, chunk_digest(&mixed[..6]));
    assert_eq!(sp.draw_chunks[0].local_bounds, oracle_bounds(&mixed[..6]));
    assert_eq!(sp.prev_draw_chunks[1].digest, chunk_digest(&mixed[6..]));
    assert_eq!(sp.draw_chunks[1].local_bounds, oracle_bounds(&mixed[6..]));

    // Edge cases for deferred bounds vs oracle_bounds (rotation, NaN, Inf, LOCAL_COORD_LIMIT, sub-ULP width, negative coords, clip edges).
    let mut rot0 = glyph(1, [10.0, 10.0, 12.0, 16.0], [0.0, 0.0], 0.0, NO_CLIP);
    rot0.params[0] = 0.5;
    let mut rot1 = glyph(1, [24.0, 10.0, 12.0, 16.0], [8.0, 0.0], 0.0, NO_CLIP);
    rot1.params[0] = 0.5;
    let mut unknown = Instance::zeroed();
    unknown.params[1] = 99.0;
    let lim = 1.0e8_f32;
    let tight = [10.0, 10.0, 30.0, 30.0];
    let clim = lim - 16.0;
    let cases = [
        vec![glyph(1, [-40.25, -12.5, 8.5, 10.25], [0.0, 0.0], 0.0, NO_CLIP), glyph(1, [-5.0, 3.0, 6.0, 7.0], [8.0, 0.0], 0.0, NO_CLIP)],
        vec![glyph(1, [12.0, 12.0, 8.0, 8.0], [0.0, 0.0], 0.0, tight), glyph(1, [25.0, 25.0, 10.0, 10.0], [8.0, 0.0], 0.0, tight)],
        vec![glyph(1, [10.0, 10.0, 8.0, 8.0], [0.0, 0.0], 0.0, [5.0, 5.0, 5.0, 20.0]), glyph(1, [20.0, 10.0, 8.0, 8.0], [8.0, 0.0], 0.0, [5.0, 5.0, 5.0, 20.0])],
        vec![glyph(1, [1.0e6, 0.0, 1.0e-3, 10.0], [0.0, 0.0], 0.0, NO_CLIP), glyph(1, [1.0e6, 0.0, 1.0e-3, 10.0], [8.0, 0.0], 0.0, NO_CLIP)],
        vec![glyph(1, [10.0, 10.0, 0.0, 10.0], [0.0, 0.0], 0.0, NO_CLIP), glyph(1, [12.0, 12.0, -4.0, 10.0], [8.0, 0.0], 0.0, NO_CLIP)],
        vec![glyph(1, [10.0, 10.0, 8.0, 8.0], [0.0, 0.0], 0.0, NO_CLIP), glyph(1, [f32::NAN, 10.0, 8.0, 8.0], [8.0, 0.0], 0.0, NO_CLIP)],
        vec![glyph(1, [10.0, 10.0, 8.0, 8.0], [0.0, 0.0], 0.0, NO_CLIP), glyph(1, [f32::INFINITY, 10.0, 8.0, 8.0], [8.0, 0.0], 0.0, NO_CLIP)],
        vec![glyph(1, [lim - 32.0, 0.0, 16.0, 10.0], [0.0, 0.0], 0.0, [-lim, -lim, lim, lim]), glyph(1, [lim - 16.0, 0.0, 16.0, 10.0], [8.0, 0.0], 0.0, [-lim, -lim, lim, lim])],
        vec![glyph(1, [-clim, 0.0, 16.0, 10.0], [0.0, 0.0], 0.0, [-clim, -clim, clim, clim]), glyph(1, [clim - 16.0, 0.0, 16.0, 10.0], [8.0, 0.0], 0.0, [-clim, -clim, clim, clim])],
        vec![rot0, rot1],
        vec![unknown, glyph(0, [10.0, 10.0, 8.0, 8.0], [0.0, 0.0], 0.0, NO_CLIP), glyph(0, [20.0, 10.0, 8.0, 8.0], [8.0, 0.0], 0.0, NO_CLIP)],
    ];
    for (ci, slice) in cases.iter().enumerate() {
        let mut spt = test_spatial_tree(2);
        rebuild_spatial_draw_chunks_inner(slice, &mut spt, (2, ci as u64, 0, slice.len()), &[], None);
        assert_eq!(spt.draw_chunks.len(), 1, "case {ci}");
        assert_eq!(spt.draw_chunks[0].local_bounds, oracle_bounds(slice), "bounds case {ci}");
        assert_eq!(spt.prev_draw_chunks[0].digest, chunk_digest(slice), "digest case {ci}");
    }

    // Ineligible Kind::Layer immediately after a uniform glyph run fails closed.
    let mut with_layer = run.to_vec();
    with_layer.push(inst_of(Kind::Layer, 1, [0.0, 0.0, 10.0, 10.0], NO_CLIP));
    let mut sp_layer = test_spatial_tree(1);
    rebuild_spatial_draw_chunks_inner(&with_layer, &mut sp_layer, (3, 1, 0, with_layer.len()), &[], None);
    assert!(sp_layer.draw_chunks.is_empty() && sp_layer.has_layer_effects_in_chunks);
}
