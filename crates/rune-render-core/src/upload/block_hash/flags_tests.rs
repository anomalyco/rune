//! Pure CPU unit tests for parallel per-block `BLOCK_FLAG_*` tracking, adaptive bulk-dirty hash
//! bypass, direct-prepare hook resolution timing, and empty-occlusion preservation on
//! `Baseline::Hashes`.

#![forbid(unsafe_code)]

use std::mem::size_of;

use bytemuck::Zeroable;

use crate::{
    Blend, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP,
};

use super::super::image_fast::SpanImageScan;
use super::super::occlude::{Occlusion, tail_breaks_empty_occlusion};
use super::super::write::hash::{
    direct_prepare_hooks_to_register, finalize_hash_diff, resolve_direct_prepare_hook_presence,
};
use super::{
    BLOCK, BLOCK_FLAG_BACKDROP_BLUR, BLOCK_FLAG_COMPACT_GLYPH, BLOCK_FLAG_LAYER,
    BLOCK_FLAG_MAY_OCCLUDE, BULK_DIRTY_MIN_BLOCKS, BlockDigest, BulkDirtyState,
    classify_block_flags, diff_with_hashes_spans, hash_block_batch_and_flags,
};

fn small_rect(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 20.0, 14.0],
        fill: [0.2, 0.4, 0.8, 1.0],
        radii: [3.0; 4],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn large_rect(x: f32, y: f32, alpha: f32) -> Instance {
    Instance {
        rect: [x, y, 128.0, 128.0],
        fill: [0.2, 0.4, 0.8, alpha],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 8.0, 12.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn inline_layer() -> Instance {
    Instance::begin_layer([0.0, 0.0, 200.0, 200.0], NO_CLIP, LayerSpec::default())
}

fn translucent_layer() -> Instance {
    Instance::begin_layer(
        [0.0, 0.0, 200.0, 200.0],
        NO_CLIP,
        LayerSpec {
            opacity: 0.5,
            ..LayerSpec::default()
        },
    )
}

fn plus_lighter_layer() -> Instance {
    Instance::begin_layer(
        [0.0, 0.0, 200.0, 200.0],
        NO_CLIP,
        LayerSpec {
            blend: Blend::PlusLighter,
            ..LayerSpec::default()
        },
    )
}

fn backdrop_blur(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 80.0, 40.0],
        params: [0.0, KIND_BACKDROP_BLUR, 8.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn effect(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 40.0, 40.0],
        params: [0.0, KIND_EFFECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn block_digest_stays_24_bytes_and_flags_update_on_add_remove_and_shrink() {
    assert_eq!(size_of::<BlockDigest>(), 24);

    let mut frame: Vec<Instance> = (0..3 * BLOCK).map(|i| small_rect(i as f32, 0.0)).collect();
    let mut hashes = Vec::new();
    let mut flags = Vec::new();
    let mut spans = Vec::new();

    let res = diff_with_hashes_spans(&mut hashes, &mut flags, None, &frame, 0, |s, sc| {
        spans.push((s, sc));
    });
    assert_eq!(flags, vec![0, 0, 0]);
    assert_eq!(res.frame_flags, 0);
    assert_eq!(spans, vec![(0..3 * BLOCK, SpanImageScan::ProvenNone)]);

    // Pure inline layer in block 1 sets only BLOCK_FLAG_LAYER (not MAY_OCCLUDE).
    frame[BLOCK + 3] = inline_layer();
    spans.clear();
    let res = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |s, sc| {
            spans.push((s, sc));
        },
    );
    assert_eq!(flags, vec![0, BLOCK_FLAG_LAYER, 0]);
    assert_eq!(res.frame_flags, BLOCK_FLAG_LAYER);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].0, BLOCK..2 * BLOCK);

    // Non-inline layer also sets BLOCK_FLAG_MAY_OCCLUDE.
    frame[BLOCK + 3] = translucent_layer();
    let res = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(flags, vec![0, BLOCK_FLAG_LAYER | BLOCK_FLAG_MAY_OCCLUDE, 0]);
    assert_eq!(res.frame_flags, BLOCK_FLAG_LAYER | BLOCK_FLAG_MAY_OCCLUDE);

    // Cross-block glyphs at the block 0 / block 1 boundary set BLOCK_FLAG_COMPACT_GLYPH in both,
    // and backdrop blur + large opaque rect in block 2 set their respective bits.
    frame[BLOCK - 1] = glyph(10.0, 0.0);
    frame[BLOCK] = glyph(18.0, 0.0);
    frame[2 * BLOCK + 5] = backdrop_blur(20.0, 20.0);
    frame[2 * BLOCK + 9] = large_rect(0.0, 0.0, 1.0);
    let res = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(flags[0], BLOCK_FLAG_COMPACT_GLYPH);
    assert_eq!(
        flags[1],
        BLOCK_FLAG_LAYER | BLOCK_FLAG_MAY_OCCLUDE | BLOCK_FLAG_COMPACT_GLYPH
    );
    assert_eq!(flags[2], BLOCK_FLAG_BACKDROP_BLUR | BLOCK_FLAG_MAY_OCCLUDE);
    assert_eq!(
        res.frame_flags,
        BLOCK_FLAG_LAYER
            | BLOCK_FLAG_BACKDROP_BLUR
            | BLOCK_FLAG_COMPACT_GLYPH
            | BLOCK_FLAG_MAY_OCCLUDE
    );
    // `classify_block_flags` and `hash_block_batch_and_flags` agree on every block.
    for (b, chunk) in frame.chunks(BLOCK).enumerate() {
        assert_eq!(classify_block_flags(chunk), flags[b]);
        assert_eq!(hash_block_batch_and_flags(chunk).2, flags[b]);
    }

    // Translucent large rect does not set MAY_OCCLUDE; shrinking drops block 2's backdrop blur.
    frame[2 * BLOCK + 9] = large_rect(0.0, 0.0, 0.5);
    let res = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(flags[2], BLOCK_FLAG_BACKDROP_BLUR);
    assert_eq!(
        res.frame_flags & BLOCK_FLAG_BACKDROP_BLUR,
        BLOCK_FLAG_BACKDROP_BLUR
    );

    let prev_len = frame.len();
    frame.truncate(2 * BLOCK);
    let res = diff_with_hashes_spans(&mut hashes, &mut flags, None, &frame, prev_len, |_, _| {});
    assert_eq!(flags.len(), 2);
    assert_eq!(res.frame_flags & BLOCK_FLAG_BACKDROP_BLUR, 0);

    // Clearing parallel flags (e.g. after idle demotion) backfills exact flags on an unchanged frame.
    let expected_flags = flags.clone();
    flags.clear();
    let res = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(flags, expected_flags);
    assert_eq!(res.outcome.uploaded_instances, 0);
    assert_eq!(
        res.frame_flags,
        BLOCK_FLAG_LAYER | BLOCK_FLAG_MAY_OCCLUDE | BLOCK_FLAG_COMPACT_GLYPH
    );

    // Removing the special instances clears every flag back to 0.
    frame[BLOCK - 1] = small_rect(0.0, 0.0);
    frame[BLOCK] = small_rect(1.0, 0.0);
    frame[BLOCK + 3] = small_rect(2.0, 0.0);
    let res = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(flags, vec![0, 0]);
    assert_eq!(res.frame_flags, 0);
}

#[test]
fn adaptive_bulk_dirty_bypass_triggers_after_two_frames_and_recovers_on_stop() {
    let n = BULK_DIRTY_MIN_BLOCKS * BLOCK;
    let mut frame: Vec<Instance> = (0..n).map(|i| small_rect(i as f32, 0.0)).collect();
    let mut hashes = Vec::new();
    let mut flags = Vec::new();
    let mut bulk = BulkDirtyState::default();

    // Frame 0: initial fill (shared_blocks == 0, does not increment bulk-dirty streak).
    let r0 = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        Some(&mut bulk),
        &frame,
        0,
        |_, _| {},
    );
    assert_eq!(hashes.len(), BULK_DIRTY_MIN_BLOCKS);
    assert_eq!(r0.outcome.uploaded_instances, n as u64);

    // One bulk-dirty frame (3/4 > 50%) followed by a single dirty block (1/4) resets the streak.
    for b in [0, 1, 2] {
        frame[b * BLOCK].rect[1] += 1.0;
    }
    let mut spans = Vec::new();
    let _ = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        Some(&mut bulk),
        &frame,
        n,
        |s, _| spans.push(s),
    );
    assert_eq!(hashes.len(), BULK_DIRTY_MIN_BLOCKS);
    assert_eq!(spans, vec![0..3 * BLOCK]);

    frame[0].rect[1] += 1.0;
    spans.clear();
    let _ = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        Some(&mut bulk),
        &frame,
        n,
        |s, _| spans.push(s),
    );
    assert_eq!(spans, vec![0..BLOCK]);

    // Two consecutive >50% dirty frames stay on incremental hashing, then arm the bypass probe.
    for _ in 0..2 {
        for b in [0, 1, 3] {
            frame[b * BLOCK].rect[1] += 2.0;
        }
        spans.clear();
        let _ = diff_with_hashes_spans(
            &mut hashes,
            &mut flags,
            Some(&mut bulk),
            &frame,
            n,
            |s, _| spans.push(s),
        );
        assert_eq!(hashes.len(), BULK_DIRTY_MIN_BLOCKS);
        assert_eq!(spans, vec![0..2 * BLOCK, 3 * BLOCK..4 * BLOCK]);
    }

    // Third bulk-dirty frame (all blocks shifted, plus a layer scrolling in) activates bypass:
    // clears hashes/flags, streams one full span, and still reports the layer flag.
    for inst in &mut frame {
        inst.rect[1] -= 4.0;
    }
    frame[BLOCK + 2] = inline_layer();
    spans.clear();
    let rb = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        Some(&mut bulk),
        &frame,
        n,
        |s, _| spans.push(s),
    );
    assert!(
        hashes.is_empty(),
        "bulk-dirty bypass must clear stale digests"
    );
    assert!(
        flags.is_empty(),
        "bulk-dirty bypass must clear parallel flags with digests"
    );
    assert_eq!(spans, vec![0..n]);
    assert!(rb.outcome.rebatch);
    assert_eq!(rb.outcome.uploaded_instances, n as u64);
    assert_eq!(rb.frame_flags, BLOCK_FLAG_LAYER);

    // Scrolling stops (identical frame): probe matches, exits bypass, and rebuilds hashes/flags.
    let rs = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        Some(&mut bulk),
        &frame,
        n,
        |_, _| {},
    );
    assert_eq!(hashes.len(), BULK_DIRTY_MIN_BLOCKS);
    assert_eq!(flags.len(), BULK_DIRTY_MIN_BLOCKS);
    assert_eq!(rs.frame_flags, BLOCK_FLAG_LAYER);

    // Subsequent identical steady frame uploads zero instances.
    let steady = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        Some(&mut bulk),
        &frame,
        n,
        |_, _| {},
    );
    assert_eq!(steady.outcome.uploaded_instances, 0);
    assert_eq!(steady.outcome.uploaded_spans, 0);
    assert_eq!(steady.frame_flags, BLOCK_FLAG_LAYER);
}

#[test]
fn direct_prepare_hooks_fire_on_exact_frame_layer_or_backdrop_blur_appears() {
    let mut frame: Vec<Instance> = (0..3 * BLOCK).map(|i| small_rect(i as f32, 0.0)).collect();
    let mut hashes = Vec::new();
    let mut flags = Vec::new();

    let decide = |frame_flags: Option<u8>,
                  has_layers: bool,
                  effects: &[(u32, Instance)],
                  need_l: bool,
                  need_bb: bool,
                  cohort: bool| {
        let (has_l, has_bb) =
            resolve_direct_prepare_hook_presence(frame_flags, has_layers, effects, need_bb);
        direct_prepare_hooks_to_register(need_l, need_bb, has_l, has_bb, cohort)
    };

    // Frame 0 & 1: plain rects never request either hook.
    let r0 = diff_with_hashes_spans(&mut hashes, &mut flags, None, &frame, 0, |_, _| {});
    assert_eq!(
        decide(Some(r0.frame_flags), false, &[], true, true, false),
        (false, false)
    );

    frame[5].rect[0] += 3.0;
    let r1 = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(
        decide(Some(r1.frame_flags), false, &[], true, true, false),
        (false, false)
    );

    // Frame 2: Kind::Layer appears in block 2 -> fires layer hook on this exact frame.
    frame[2 * BLOCK + 4] = inline_layer();
    let r2 = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(
        decide(Some(r2.frame_flags), false, &[], true, true, false),
        (true, false)
    );
    assert_eq!(
        decide(Some(r2.frame_flags), false, &[], false, true, false),
        (false, false)
    );

    // Frame 3: Kind::BackdropBlur appears in block 1 -> fires backdrop-blur hook on this exact frame.
    frame[BLOCK + 1] = backdrop_blur(0.0, 0.0);
    let r3 = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(
        decide(Some(r3.frame_flags), false, &[], true, true, false),
        (true, true)
    );
    assert_eq!(
        decide(Some(r3.frame_flags), false, &[], false, true, false),
        (false, true)
    );

    // Frame 4: removing both drops both hook requests unless blur_cohort is populated.
    frame[2 * BLOCK + 4] = small_rect(0.0, 0.0);
    frame[BLOCK + 1] = small_rect(1.0, 0.0);
    let r4 = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    assert_eq!(
        decide(Some(r4.frame_flags), false, &[], true, true, false),
        (false, false)
    );
    assert_eq!(
        decide(Some(r4.frame_flags), false, &[], true, true, true),
        (true, false)
    );

    // Shadow fallback (`frame_flags == None`): reads batch metadata (`has_layers` + `effects`).
    let fx_only = [(0u32, effect(0.0, 0.0))];
    let with_bb = [(0u32, effect(0.0, 0.0)), (1u32, backdrop_blur(4.0, 4.0))];
    assert_eq!(
        decide(None, false, &fx_only, true, true, false),
        (false, false)
    );
    assert_eq!(
        decide(None, true, &fx_only, true, true, false),
        (true, false)
    );
    assert_eq!(
        decide(None, false, &with_bb, true, true, false),
        (false, true)
    );
}

#[test]
fn finalize_hash_diff_preserves_empty_occlusion_only_when_sound() {
    let mut frame: Vec<Instance> = (0..2 * BLOCK).map(|i| small_rect(i as f32, 0.0)).collect();
    let mut hashes = Vec::new();
    let mut flags = Vec::new();
    let mut occ = Occlusion::default();

    // Invalid occlusion must stay invalidated on the initial frame.
    let mut dirty = Vec::new();
    let mut r0 = diff_with_hashes_spans(&mut hashes, &mut flags, None, &frame, 0, |s, sc| {
        dirty.push((s, sc));
    });
    let (_, _, keep0) = finalize_hash_diff(
        &occ,
        &frame,
        0,
        r0.frame_flags,
        &dirty,
        false,
        true,
        true,
        &mut r0.outcome,
    );
    assert!(!keep0);
    assert!(r0.outcome.invalidate_occlusion);
    occ.ensure_for_test(&frame);
    let rebuilds_after_init = occ.rebuilds;

    // Moving a small rect keeps the valid empty occlusion map without rebuilding.
    frame[3].rect[0] += 5.0;
    dirty.clear();
    let mut r1 = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |s, sc| {
            dirty.push((s, sc));
        },
    );
    let (compact1, _, keep1) = finalize_hash_diff(
        &occ,
        &frame,
        frame.len(),
        r1.frame_flags,
        &dirty,
        false,
        true,
        true,
        &mut r1.outcome,
    );
    assert!(!compact1);
    assert!(keep1);
    assert!(!r1.outcome.invalidate_occlusion);
    occ.keep_empty_for(frame.len());
    occ.ensure_for_test(&frame);
    assert_eq!(occ.rebuilds, rebuilds_after_init);

    // Pure inline layer still preserves empty occlusion.
    frame[BLOCK + 1] = inline_layer();
    assert!(!tail_breaks_empty_occlusion(&frame[BLOCK + 1]));
    dirty.clear();
    let mut r_inline = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |s, sc| {
            dirty.push((s, sc));
        },
    );
    let (_, _, keep_inline) = finalize_hash_diff(
        &occ,
        &frame,
        frame.len(),
        r_inline.frame_flags,
        &dirty,
        false,
        true,
        true,
        &mut r_inline.outcome,
    );
    assert!(keep_inline);
    assert!(!r_inline.outcome.invalidate_occlusion);
    occ.keep_empty_for(frame.len());

    // Disabling layer invalidates empty occlusion.
    frame[BLOCK + 1] = plus_lighter_layer();
    let mut r_dis = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    let (_, _, keep_dis) = finalize_hash_diff(
        &occ,
        &frame,
        frame.len(),
        r_dis.frame_flags,
        &[],
        false,
        true,
        true,
        &mut r_dis.outcome,
    );
    assert!(!keep_dis);
    assert!(r_dis.outcome.invalidate_occlusion);

    // Adding an opaque occluder invalidates empty occlusion; removing it rebuilds once because
    // the prior map recorded `any_occluder = true`.
    frame[BLOCK + 1] = large_rect(0.0, 0.0, 1.0);
    let mut r_occ = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    let (_, _, keep_occ) = finalize_hash_diff(
        &occ,
        &frame,
        frame.len(),
        r_occ.frame_flags,
        &[],
        false,
        true,
        true,
        &mut r_occ.outcome,
    );
    assert!(!keep_occ);
    assert!(r_occ.outcome.invalidate_occlusion);
    occ.invalidate();
    occ.ensure_for_test(&frame);
    let rebuilds_with_occ = occ.rebuilds;

    frame[BLOCK + 1] = small_rect(500.0, 500.0);
    let mut r_clear = diff_with_hashes_spans(
        &mut hashes,
        &mut flags,
        None,
        &frame,
        frame.len(),
        |_, _| {},
    );
    let (_, _, keep_clear) = finalize_hash_diff(
        &occ,
        &frame,
        frame.len(),
        r_clear.frame_flags,
        &[],
        false,
        true,
        true,
        &mut r_clear.outcome,
    );
    assert!(!keep_clear);
    assert!(r_clear.outcome.invalidate_occlusion);
    occ.invalidate();
    occ.ensure_for_test(&frame);
    assert_eq!(occ.rebuilds, rebuilds_with_occ + 1);
}
