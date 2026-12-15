//! Unit tests for the 32-slot `TextQuads` spare buffer ring and `(LayoutId, phase)` secondary
//! quad lookup across virtual-row remounts and multi-paragraph piece shifts.

use super::*;

fn sample_glyph(x: f32, y: f32, style_idx: usize, uv_x: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [style_idx as f32 / 16.0, 0.5, 0.25, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [uv_x, 12.5, 0.0, 0.0],
        clip: [0.0, 0.0, 400.0, 400.0],
        fade: [0; 4],
    }
}

fn meta_for(key: u64, origin: [f32; 2], instances: &[Instance], dyadic: bool) -> QuadMeta {
    let mut cull = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for inst in instances {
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
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [dyadic, dyadic],
        ltr_unindented: true,
    }
}

fn build_row_quads(count: usize, y: f32) -> Vec<Instance> {
    (0..count)
        .map(|i| sample_glyph(10.0 + i as f32 * 8.0, y, i % 4, 10.5 + i as f32))
        .collect()
}

#[test]
fn spare_pool_recycles_25_batch_unmounts_and_drains_to_zero_on_rest() {
    let mut tq = TextQuads::new();
    let row_quads = build_row_quads(12, 20.0);
    let meta = meta_for(7, [10.0, 20.0], &row_quads, true);

    // Populate 25 virtual rows, each allocating all 5 inner `Vec`s (`instances`, `pages`,
    // `page_gens`, `extra_styles`, `extra_uvs`).
    let mut orig_inst_ptrs: HashSet<usize> = HashSet::default();
    let mut orig_style_ptrs: HashSet<usize> = HashSet::default();
    let mut orig_uv_ptrs: HashSet<usize> = HashSet::default();
    for i in 1..=25u64 {
        tq.insert(NodeId(i), 0, LayoutId::default(), meta, true, &row_quads, &[(0, 12)]);
        let (ip, icap) = tq.instance_ptr_and_cap(NodeId(i), 0).unwrap();
        let ((sp, scap), (up, ucap)) = tq.extra_ptrs_and_caps(NodeId(i), 0).unwrap();
        assert!(icap >= 12 && scap >= 3 && ucap >= 12);
        orig_inst_ptrs.insert(ip.addr());
        orig_style_ptrs.insert(sp.addr());
        orig_uv_ptrs.insert(up.addr());
    }
    assert_eq!(orig_inst_ptrs.len(), 25);

    // Batch-unmount all 25 rows: all 25 `SpareBufs` stay warm in the 32-slot pool and are
    // accounted on `rune.runtime.text_quads`.
    for i in 1..=25u64 {
        tq.remove(NodeId(i), 0);
    }
    assert_eq!(tq.len(), 0);
    assert_eq!(tq.bytes(), 0);
    assert_eq!(tq.spare_pool_len(), 25);
    assert!(tq.spare_pool_bytes() > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), tq.retained_bytes());
        assert!(tq.gauge_bytes() >= tq.spare_pool_bytes());
    }

    // Batch-mount 25 fresh rows: every row reuses an existing pooled buffer with 0 reallocs.
    for i in 101..=125u64 {
        tq.insert(NodeId(i), 0, LayoutId::default(), meta, true, &row_quads, &[(0, 12)]);
        let (ip, _) = tq.instance_ptr_and_cap(NodeId(i), 0).unwrap();
        let ((sp, _), (up, _)) = tq.extra_ptrs_and_caps(NodeId(i), 0).unwrap();
        assert!(
            orig_inst_ptrs.contains(&ip.addr()),
            "row {i} must reuse a pooled `instances` allocation"
        );
        assert!(
            orig_style_ptrs.contains(&sp.addr()),
            "row {i} must reuse a pooled `extra_styles` allocation"
        );
        assert!(
            orig_uv_ptrs.contains(&up.addr()),
            "row {i} must reuse a pooled `extra_uvs` allocation"
        );
    }
    assert_eq!(tq.spare_pool_len(), 0);
    assert_eq!(tq.spare_pool_bytes(), 0);

    // Pool cap stays bounded at `MAX_SPARE_SLOTS` (32) and `MAX_SPARE_POOL_BYTES`.
    for i in 201..=240u64 {
        tq.insert(NodeId(i), 0, LayoutId::default(), meta, true, &row_quads, &[(0, 12)]);
    }
    for i in 201..=240u64 {
        tq.remove(NodeId(i), 0);
    }
    assert_eq!(tq.spare_pool_len(), MAX_SPARE_SLOTS);
    assert!(tq.spare_pool_bytes() <= MAX_SPARE_POOL_BYTES);

    // Idle `rest()` drains both the spare pool and all unkept entries to 0 B.
    tq.rest(true, |_| false);
    assert_eq!(tq.len(), 0);
    assert_eq!(tq.bytes(), 0);
    assert_eq!(tq.spare_pool_len(), 0);
    assert_eq!(tq.spare_pool_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), 0);
    }
}

#[test]
fn layout_id_lookup_reuses_across_remount_and_piece_shift_without_stale_positions() {
    let mut tq = TextQuads::new();
    let clip = [0.0, 0.0, 400.0, 400.0];
    let gens = [1u64; crate::text::MAX_OVERFLOW_PAGES];

    let q_p0 = build_row_quads(6, 20.0);
    let q_p1 = build_row_quads(6, 40.0);
    let m_p0 = meta_for(77, [10.0, 20.0], &q_p0, true);
    let m_p1 = meta_for(88, [10.0, 40.0], &q_p1, true);
    let lid_a: LayoutId = 101;
    let lid_b: LayoutId = 102;

    // 1. Virtual row remount under a brand-new NodeId sharing the same cached LayoutId.
    tq.insert_glided_with_pages(NodeId(1), 0, GlideKey::REST, lid_a, m_p0, UNWINDOWED_CLIP, true, &q_p0, &[(0, 6)], &gens);
    let hit = tq
        .get_glided_with_pages(NodeId(200), 0, GlideKey::REST, lid_a, 77, [10.0, 68.0], clip, 1.0, 1.0, &gens, false)
        .expect("fresh NodeId mounting cached LayoutId must hit secondary index");
    assert_eq!(hit.delta, [0.0, 48.0]);

    // Mismatched key, stale atlas page generation, or non-integer shift on non-dyadic entry fail closed.
    assert!(
        tq.get_glided_with_pages(NodeId(200), 0, GlideKey::REST, lid_a, 78, [10.0, 68.0], clip, 1.0, 1.0, &gens, false)
            .is_none(),
        "mismatched style/emit key must miss"
    );
    let stale_gens = [2u64; crate::text::MAX_OVERFLOW_PAGES];
    assert!(
        tq.get_glided_with_pages(NodeId(200), 0, GlideKey::REST, lid_a, 77, [10.0, 68.0], clip, 1.0, 1.0, &stale_gens, false)
            .is_none(),
        "stale atlas page generation must miss"
    );
    let non_dyadic_meta = meta_for(99, [10.0, 20.0], &q_p0, false);
    tq.insert_glided_with_pages(NodeId(2), 0, GlideKey::REST, 103, non_dyadic_meta, UNWINDOWED_CLIP, true, &q_p0, &[(0, 6)], &gens);
    assert!(
        tq.get_glided_with_pages(NodeId(201), 0, GlideKey::REST, 103, 99, [10.3, 20.0], clip, 1.0, 1.0, &gens, false)
            .is_none(),
        "fractional origin shift must fail closed without stale glyph positions"
    );

    // 2. Forward newline insert (`[A, B] -> [X, A, B]`) painted in exact `piece = 0, 1, 2` order:
    //    inserting `X` at piece 0 preserves displaced donor `A` so piece 1 (`A`) and piece 2 (`B`)
    //    both hit within the same paint pass without cascading misses.
    let lid_x: LayoutId = 104;
    let q_x = build_row_quads(5, 20.0);
    let m_x = meta_for(104, [10.0, 20.0], &q_x, true);
    tq.begin_frame();
    tq.insert_glided_with_pages(NodeId(5), 0, GlideKey::REST, lid_a, m_p0, UNWINDOWED_CLIP, true, &q_p0, &[(0, 6)], &gens);
    tq.insert_glided_with_pages(NodeId(5), 1, GlideKey::REST, lid_b, m_p1, UNWINDOWED_CLIP, true, &q_p1, &[(0, 6)], &gens);
    tq.begin_frame();
    assert!(
        tq.get_glided_with_pages(NodeId(5), 0, GlideKey::REST, lid_x, 104, [10.0, 20.0], clip, 1.0, 1.0, &gens, false)
            .is_none()
    );
    tq.insert_glided_with_pages(NodeId(5), 0, GlideKey::REST, lid_x, m_x, UNWINDOWED_CLIP, true, &q_x, &[(0, 5)], &gens);
    let shift1 = tq
        .get_glided_with_pages(NodeId(5), 1, GlideKey::REST, lid_a, 77, [10.0, 40.0], clip, 1.0, 1.0, &gens, false)
        .expect("piece 0 (`A`) displaced by `X` must hit at piece 1 via displaced donor");
    assert_eq!(shift1.delta, [0.0, 20.0]);
    let shift2 = tq
        .get_glided_with_pages(NodeId(5), 2, GlideKey::REST, lid_b, 88, [10.0, 60.0], clip, 1.0, 1.0, &gens, false)
        .expect("piece 1 (`B`) shifted to piece 2 must hit via LayoutId lookup");
    assert_eq!(shift2.delta, [0.0, 20.0]);
    // Next `begin_frame()` recycles transient displaced donors back into `spare_pool`.
    tq.begin_frame();
    assert!(tq.spare_pool_len() >= 1);

    // 3. Exact-slot incomplete entry must NOT fall back to another slot's donor entry.
    tq.insert_glided_with_pages(NodeId(9), 0, GlideKey::REST, lid_a, m_p0, UNWINDOWED_CLIP, false, &q_p0, &[(0, 6)], &gens);
    assert!(
        tq.get_glided_with_pages(NodeId(9), 0, GlideKey::REST, lid_a, 77, [10.0, 20.0], clip, 1.0, 1.0, &gens, false)
            .is_none(),
        "incomplete exact-slot entry must fail closed"
    );

    // 4. `rest()` clears `by_layout` cleanly and brings gauge back to 0.
    tq.rest(true, |_| false);
    assert_eq!(tq.len(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), 0);
    }
}