//! Direct unit tests for single-probe primary (`get_primary_glided_with_pages`) and cold fallback
//! (`get_fallback_glided_with_pages`) `TextQuads` lookups, plus atlas-swap invalidation via
//! `page_epoch(0)`.

use super::*;

fn glyph_at(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [16.0, 24.0, 0.0, 0.0],
        clip: [0.0, 0.0, 400.0, 400.0],
        fade: [0; 4],
    }
}

fn meta_for(key: u64, origin: [f32; 2], insts: &[Instance]) -> QuadMeta {
    let mut cull = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for inst in insts {
        let (x0, y0) = (inst.rect[0], inst.rect[1]);
        let (x1, y1) = (x0 + inst.rect[2], y0 + inst.rect[3]);
        cull = [cull[0].min(x1), cull[1].min(y1), cull[2].max(x0), cull[3].max(y0)];
        bounds = [bounds[0].min(x0), bounds[1].min(y0), bounds[2].max(x1), bounds[3].max(y1)];
    }
    QuadMeta {
        key,
        origin,
        cull,
        bounds,
        margin: 32.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    }
}

#[test]
fn primary_probe_hits_in_place_blocks_fallback_on_stale_gen_and_delegates_miss_to_fallback() {
    let mut tq = TextQuads::new();
    let clip = [0.0, 0.0, 400.0, 400.0];
    let gens = [7u64; crate::text::MAX_OVERFLOW_PAGES];
    let stale_gens = [8u64; crate::text::MAX_OVERFLOW_PAGES];
    let pages = [(0u16, 96u32)];
    let lid_a: LayoutId = 41;
    let lid_b: LayoutId = 42;
    let lid_x: LayoutId = 43;

    let q_a = vec![glyph_at(10.0, 20.0), glyph_at(18.0, 20.0)];
    let q_b = vec![glyph_at(10.0, 40.0), glyph_at(18.0, 40.0)];
    let q_x = vec![glyph_at(10.0, 10.0)];

    tq.begin_frame();
    tq.insert_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid_a, meta_for(100, [10.0, 20.0], &q_a), UNWINDOWED_CLIP, true, &q_a, &pages, &gens);
    tq.insert_glided_with_pages(NodeId(1), 1, GlideKey::REST, lid_b, meta_for(200, [10.0, 40.0], &q_b), UNWINDOWED_CLIP, true, &q_b, &pages, &gens);

    // 1. Primary slot exact hit returns `Ok(Some(_))` and advances LRU stamp in place.
    tq.begin_frame();
    let stamp_before = tq.stamp;
    let primary = tq.get_primary_glided_with_pages(
        NodeId(1), 0, GlideKey::REST, lid_a, 100, [10.0, 20.0], clip, 1.0, 1.0, &gens, false,
    );
    assert!(matches!(primary, Ok(Some(_))), "primary slot hit must return Ok(Some)");
    assert_eq!(tq.stamp, stamp_before + 1, "primary hit must advance LRU stamp in place");

    // 2. Primary slot matched `(layout, key)` but failed page gen -> `Ok(None)` (must block fallback).
    let stale = tq.get_primary_glided_with_pages(
        NodeId(1), 0, GlideKey::REST, lid_a, 100, [10.0, 20.0], clip, 1.0, 1.0, &stale_gens, false,
    );
    assert!(matches!(stale, Ok(None)), "primary slot with stale page gen must return Ok(None)");

    // 3. Fresh NodeId misses primary -> `Err(())`, then `get_fallback_glided_with_pages` hits `by_layout` donor.
    let miss_primary = tq.get_primary_glided_with_pages(
        NodeId(99), 0, GlideKey::REST, lid_a, 100, [10.0, 52.0], clip, 1.0, 1.0, &gens, false,
    );
    assert!(miss_primary.is_err(), "absent primary slot with non-zero layout must return Err(())");
    let donor_hit = tq.get_fallback_glided_with_pages(
        NodeId(99), 0, GlideKey::REST, lid_a, 100, [10.0, 52.0], clip, 1.0, 1.0, &gens, false,
    );
    let donor_hit = donor_hit.expect("fallback probe must find by_layout donor");
    assert_eq!(donor_hit.delta, [0.0, 32.0]);

    // 4. Multi-piece shift displaces piece 0 (`lid_a`) into `displaced`, then piece 1 hits it via fallback.
    tq.insert_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid_x, meta_for(300, [10.0, 10.0], &q_x), UNWINDOWED_CLIP, true, &q_x, &pages, &gens);
    let displaced_primary = tq.get_primary_glided_with_pages(
        NodeId(1), 1, GlideKey::REST, lid_a, 100, [10.0, 40.0], clip, 1.0, 1.0, &gens, false,
    );
    assert!(displaced_primary.is_err(), "shifted piece with old layout must return Err(()) from primary");
    let displaced_hit = tq.get_fallback_glided_with_pages(
        NodeId(1), 1, GlideKey::REST, lid_a, 100, [10.0, 40.0], clip, 1.0, 1.0, &gens, false,
    );
    let displaced_hit = displaced_hit.expect("fallback probe must find displaced entry");
    assert_eq!(displaced_hit.delta, [0.0, 20.0]);
}