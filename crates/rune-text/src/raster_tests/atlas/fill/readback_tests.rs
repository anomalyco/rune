//! Unit tests for GPU-filled atlas mask CPU reference readback (`Atlas::gpu_fills`,
//! `Atlas::gpu_fills_with_unavailable`, and `TextSystem::gpu_fills_reconstructed`).

use std::collections::BTreeMap;

use crate::atlas::fill::Residency;
use crate::{AtlasGlyph, FontSmoothing, GlyphKey, OutlineBacking, TextStyle, TextSystem, outline};

fn setup_windfoil_text(sizes_and_lines: &[(f32, &str)]) -> TextSystem {
    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);

    let mut quads = Vec::new();
    for &(size, line) in sizes_and_lines {
        let style = TextStyle::new(size, 400.0);
        let layout = ts.layout_rich(line, &[], style, 1.0, None);
        quads.clear();
        ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    }
    let queued = ts.atlas.take_fills();
    assert!(!queued.is_empty(), "expected Windfoil GPU fills to be queued and drained");
    ts
}

fn to_mask_map(fills: Vec<(u16, [u32; 4], Vec<u8>)>) -> BTreeMap<(u16, [u32; 4]), Vec<u8>> {
    let count = fills.len();
    let map: BTreeMap<(u16, [u32; 4]), Vec<u8>> = fills
        .into_iter()
        .map(|(page, rect, bytes)| ((page, rect), bytes))
        .collect();
    assert_eq!(map.len(), count, "expected unique (page, rect) slots across filled masks");
    map
}

#[test]
fn gpu_fills_skips_dropped_cpu_outlines_and_counts_unavailable() {
    let mut ts = setup_windfoil_text(&[(15.0, "Fill drift reference check 0123456789 ABCDEFG!")]);

    let (retained, retained_unavailable) = ts.atlas.gpu_fills_with_unavailable();
    assert_eq!(retained_unavailable, 0);
    assert!(!retained.is_empty());
    assert!(
        retained.iter().any(|(_, _, bytes)| bytes.iter().any(|&b| b > 0)),
        "retained CPU outlines must produce non-blank reference coverage",
    );
    assert_eq!(ts.atlas.gpu_fills().len(), retained.len());
    let filled_count = retained.len();

    // Dropping CPU outline texels via `OutlineBacking::Gpu` must never emit blank zero masks.
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));
    assert_eq!(ts.atlas.outlines.cpu_texel_bytes(), 0);

    assert!(
        ts.atlas.gpu_fills().is_empty(),
        "Atlas::gpu_fills must skip Residency::Filled records whose CPU texels were dropped",
    );
    let (after_drop, drop_unavailable) = ts.atlas.gpu_fills_with_unavailable();
    assert!(after_drop.is_empty());
    assert_eq!(
        drop_unavailable, filled_count,
        "every dropped Residency::Filled entry must be counted in unavailable",
    );

    // Promoting settled `Residency::Filled` masks to `Residency::GpuMask` (releasing `OutlineStore`)
    // must likewise report every settled GPU mask in `unavailable` rather than emitting blanks.
    #[cfg(not(target_arch = "wasm32"))]
    {
        ts.atlas.set_backing(crate::AtlasBacking::Gpu);
        let mut i = 1u32;
        while ts.atlas.outlines.rows() <= outline::OutlineStore::MIN_ROWS {
            assert_ne!(
                ts.atlas
                    .outlines
                    .hint([f64::from(i), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
                0,
            );
            i += 1;
        }
        ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
        ts.rest();
        assert_eq!(ts.atlas.outlines.rows(), 0, "OutlineStore must release after rest()");
        assert!(ts.atlas.has_gpu_masks(), "entries must promote to Residency::GpuMask");

        assert!(ts.atlas.gpu_fills().is_empty());
        let (after_promote, promote_unavailable) = ts.atlas.gpu_fills_with_unavailable();
        assert!(after_promote.is_empty());
        assert_eq!(
            promote_unavailable, filled_count,
            "every settled Residency::GpuMask entry must be counted in unavailable",
        );
    }
}

#[test]
fn gpu_fills_reconstructed_matches_retained_at_nonzero_shelf_coords_and_settled_gpu_mask() {
    // Pack > 2,048 horizontal texels of wide glyphs so `Shelf::alloc` genuinely wraps onto
    // shelf 1+ (`y > 1`), then add small glyphs so both large and small masks land at `x > 1, y > 1`.
    const WIDE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut ts = setup_windfoil_text(&[
        (64.0, WIDE),
        (72.0, WIDE),
        (80.0, WIDE),
        (15.0, "Wrapped shelf check abcdefghijklmnopqrstuvwxyz !@#%&?"),
    ]);

    let (retained, retained_unavailable) = ts.atlas.gpu_fills_with_unavailable();
    assert_eq!(retained_unavailable, 0);
    let max_y = retained.iter().map(|(_, [_, y, _, _], _)| *y).max().unwrap_or(0);
    assert!(
        retained.iter().any(|(_, [x, y, _, _], _)| *x > 1 && *y > 1),
        "test must exercise masks wrapped onto shelf 1+ with non-zero [x, y] (max_y={max_y})",
    );
    let retained_map = to_mask_map(retained);

    // While CPU outlines are retained, `gpu_fills_reconstructed` matches bit-for-bit.
    let (direct, direct_unavailable) = ts.gpu_fills_reconstructed();
    assert_eq!(direct_unavailable, 0);
    assert_eq!(to_mask_map(direct), retained_map);

    // 1. Drop CPU outline texels (`OutlineBacking::Gpu`): on-demand `rebuild_outline_fill` must
    //    reproduce every mask bit-for-bit at its exact `[x, y]` atlas coordinates.
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));
    assert_eq!(ts.atlas.outlines.cpu_texel_bytes(), 0);

    let (rebuilt, rebuilt_unavailable) = ts.gpu_fills_reconstructed();
    assert_eq!(rebuilt_unavailable, 0);
    assert_eq!(
        to_mask_map(rebuilt),
        retained_map,
        "gpu_fills_reconstructed after OutlineBacking::Gpu drop must match retained bytes bit-for-bit",
    );

    // 2. Promote settled `Residency::Filled` entries to `Residency::GpuMask` and release
    //    `OutlineStore`: `reconstruct_gpu_mask_at` must match bit-for-bit at exact `[x, y]`.
    #[cfg(not(target_arch = "wasm32"))]
    {
        ts.atlas.set_backing(crate::AtlasBacking::Gpu);
        let mut i = 1u32;
        while ts.atlas.outlines.rows() <= outline::OutlineStore::MIN_ROWS {
            assert_ne!(
                ts.atlas
                    .outlines
                    .hint([f64::from(i), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
                0,
            );
            i += 1;
        }
        ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
        ts.rest();
        assert_eq!(ts.atlas.outlines.rows(), 0, "OutlineStore must release after rest()");
        assert!(ts.atlas.has_gpu_masks(), "entries must promote to Residency::GpuMask");
        assert!(
            ts.atlas
                .map
                .values()
                .all(|r| matches!(r, Residency::Blank | Residency::GpuMask(_))),
            "all non-blank entries must now be settled Residency::GpuMask",
        );

        let (settled, settled_unavailable) = ts.gpu_fills_reconstructed();
        assert_eq!(settled_unavailable, 0);
        assert_eq!(
            to_mask_map(settled),
            retained_map,
            "gpu_fills_reconstructed for settled Residency::GpuMask must match retained bytes bit-for-bit at non-zero [x, y]",
        );
    }

    // 3. Unresolvable font blob on a `Residency::GpuMask` entry increments `unavailable` cleanly
    //    without corrupting the reconstructed masks for live glyphs.
    let orphan_key = GlyphKey::new(u64::MAX, 0, 1, 16.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let orphan_glyph = AtlasGlyph::new(0, 1, 1, 4, 4, 0, 0, false);
    ts.atlas.map.insert(orphan_key, Residency::GpuMask(orphan_glyph));
    let (with_orphan, orphan_unavailable) = ts.gpu_fills_reconstructed();
    assert_eq!(orphan_unavailable, 1);
    assert_eq!(to_mask_map(with_orphan), retained_map);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn settled_windfoil_gpu_masks_preserve_original_apple_pipeline_and_flag_mixed_pipelines() {
    use crate::ApplePipeline;

    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.set_font_smoothing(FontSmoothing::Windfoil);
    // Render Windfoil with CoreGraphics y-autohinting explicitly disabled (`hint: false`).
    ts.set_apple_pipeline(ApplePipeline { hint: false, ..ApplePipeline::SMOOTHED });
    ts.atlas.outlines.set_support(outline::Support::Drawn);

    let style = TextStyle::new(14.0, 400.0);
    let layout = ts.layout_rich("Windfoil CG hint parity 012345", &[], style, 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    assert!(!ts.atlas.take_fills().is_empty());

    let (retained, retained_unavail) = ts.atlas.gpu_fills_with_unavailable();
    assert_eq!(retained_unavail, 0);
    let settled_count = retained.len();
    assert!(settled_count > 0);
    let retained_map = to_mask_map(retained);

    // Promote `hint: false` Windfoil entries to settled `Residency::GpuMask`.
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));
    ts.atlas.set_backing(crate::AtlasBacking::Gpu);
    let mut i = 1u32;
    while ts.atlas.outlines.rows() <= outline::OutlineStore::MIN_ROWS {
        assert_ne!(
            ts.atlas
                .outlines
                .hint([f64::from(i), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            0,
        );
        i += 1;
    }
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    ts.rest();
    assert_eq!(ts.atlas.outlines.rows(), 0);
    assert!(ts.atlas.has_gpu_masks());

    // 1. Switching to `WindfoilChromium` (changes `self.apple` to `UNSMOOTHED`) AND restoring
    //    default `Windfoil` (`hint: true`) both still reconstruct the settled `hint: false` masks
    //    bit-for-bit using the exact original pipeline recorded on `Atlas`.
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    let (chromium_mode, chromium_unavail) = ts.gpu_fills_reconstructed();
    assert_eq!(chromium_unavail, 0);
    assert_eq!(to_mask_map(chromium_mode), retained_map);

    ts.set_font_smoothing(FontSmoothing::Windfoil);
    assert!(ts.apple_pipeline().hint, "default Windfoil restores hint=true");
    let (restored_default, restored_unavail) = ts.gpu_fills_reconstructed();
    assert_eq!(restored_unavail, 0);
    assert_eq!(
        to_mask_map(restored_default),
        retained_map,
        "settled hint=false GpuMasks must reconstruct with original hint=false after default Windfoil is restored",
    );

    // 2. Rasterizing new Windfoil masks under the restored `hint: true` pipeline alongside the
    //    settled `hint: false` `GpuMask`s marks the atlas mixed: settled `GpuMask`s report
    //    `unavailable` rather than fabricating false drift, while the new `Residency::Filled`
    //    masks still reconstruct cleanly from their own `Fill` records.
    let style_new = TextStyle::new(15.0, 400.0);
    let layout_new = ts.layout_rich("XYZ", &[], style_new, 1.0, None);
    quads.clear();
    ts.glyphs_for_layout(&layout_new, 1.0, [0.0, 0.0], true, &mut quads);
    assert!(!ts.atlas.take_fills().is_empty());
    let (mixed_fills, mixed_unavail) = ts.gpu_fills_reconstructed();
    assert_eq!(
        mixed_unavail, settled_count,
        "conflicting CG pipelines must mark settled GpuMasks unavailable instead of fabricating drift",
    );
    assert!(
        !mixed_fills.is_empty(),
        "newly filled Residency::Filled masks must still reconstruct cleanly from Fill records",
    );
}

const LONG_OUTLINE_SAMPLE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()-_=+[]{}|;:',.<>?/ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõöøùúûüýþÿ";

fn emit_line(ts: &mut TextSystem, size: f32, text: &str) -> Vec<crate::GlyphQuad> {
    let style = TextStyle::new(size, 400.0);
    let layout = ts.layout_rich(text, &[], style, 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], false, &mut quads);
    quads
}

fn quad_to_instance(q: &crate::GlyphQuad, exponent: f32) -> rune_paint::Instance {
    if let Some(o) = q.outline {
        return rune_paint::Instance {
            rect: q.rect,
            radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
            fill: [1.0; 4],
            border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
            params: [0.0, rune_paint::KIND_GLYPH, 0.0, exponent],
            uv: [0.0; 4],
            clip: rune_paint::NO_CLIP,
            fade: [0; 4],
        };
    }
    let page = q.atlas_page() as f32;
    let [ux, uy] = q.atlas_uv();
    rune_paint::Instance {
        rect: q.rect,
        radii: [f32::from(u8::from(q.lcd)), 0.0, 0.0, 0.0],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, rune_paint::KIND_GLYPH, page, exponent],
        uv: [ux, uy, 0.0, 0.0],
        clip: rune_paint::NO_CLIP,
        fade: [0; 4],
    }
}

fn slot_residency(ts: &TextSystem, page: usize, ux: u32, uy: u32) -> Option<Residency> {
    ts.atlas.map.values().copied().find(|r| {
        r.mask()
            .is_some_and(|g| usize::from(g.page) == page && u32::from(g.x) == ux && u32::from(g.y) == uy)
    })
}

fn total_gpu_only_count(ts: &TextSystem) -> u32 {
    (0..ts.atlas.page_count()).map(|p| ts.atlas.gpu_only_count(p)).sum()
}

fn sample_outline_bits(
    store: &outline::OutlineStore,
    inst: &rune_paint::Instance,
) -> Vec<u32> {
    let x0 = (inst.rect[0] - 0.5).ceil();
    let y0 = (inst.rect[1] - 0.5).ceil();
    let w = ((inst.rect[0] + inst.rect[2] - 0.5).ceil() - x0) as u32;
    let h = ((inst.rect[1] + inst.rect[3] - 0.5).ceil() - y0) as u32;
    let (rec, hint, radius) = (inst.border[0] as u32, inst.border[1] as u32, inst.border[2]);
    let (pen_x, pen_y, scale, z) = (inst.radii[0], inst.radii[1], inst.radii[2], inst.radii[3]);
    let hw = 0.5 / z;
    let mut out = Vec::with_capacity((w * h) as usize);
    for row in 0..h {
        let py = y0 + row as f32 + 0.5;
        for col in 0..w {
            let px = x0 + col as f32 + 0.5;
            let local = [(px - pen_x) / z, (pen_y - py) / z];
            out.push(outline::coverage(store, rec, hint, local, scale, radius, hw).to_bits());
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn promote_to_gpu_masks(ts: &mut TextSystem) {
    let mut i = 1u32;
    while ts.atlas.outlines.rows() <= outline::OutlineStore::MIN_ROWS {
        assert_ne!(
            ts.atlas
                .outlines
                .hint([f64::from(i), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            0,
        );
        i += 1;
    }
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    let _ = ts.rest();
    assert_eq!(ts.atlas.outlines.rows(), 0, "OutlineStore must release after rest()");
    assert!(ts.atlas.has_gpu_masks(), "entries must promote to Residency::GpuMask");
}

#[test]
fn materialize_cpu_glyphs_recovers_filled_pending_and_settled_gpu_masks_selectively() {
    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);
    let mut scratch = outline::OutlineStore::default();

    let open_quads = emit_line(&mut ts, 15.0, "Open command palette");
    let qzx_quads = emit_line(&mut ts, 15.0, "QZXWV");
    assert!(!open_quads.is_empty() && !qzx_quads.is_empty());

    assert!(!ts.atlas.take_fills().is_empty());
    let (retained_before, unavail_before) = ts.atlas.gpu_fills_with_unavailable();
    assert_eq!(unavail_before, 0);
    let retained_map = to_mask_map(retained_before);
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));
    ts.atlas.release_cpu_pages();
    assert!(!ts.atlas.has_sparse_masks(0));

    // 1. Materialize only the `Filled` glyphs referenced by `open_insts`.
    let mut open_insts: Vec<_> = open_quads.iter().map(|q| quad_to_instance(q, 1.0)).collect();
    assert!(ts.materialize_cpu_glyphs(&mut open_insts, &mut scratch));
    assert!(!scratch.has_records());
    assert_eq!(ts.atlas.resets(), 0);
    assert_eq!(
        total_gpu_only_count(&ts) as usize,
        ts.atlas.map.values().filter(|r| r.outline_filled()).count(),
    );
    for q in &open_quads {
        let page = q.atlas_page();
        let [uxf, uyf] = q.atlas_uv();
        let (ux, uy) = (uxf as u32, uyf as u32);
        let Some(Residency::Uploaded(g)) = slot_residency(&ts, page, ux, uy) else {
            panic!("expected referenced Filled glyph at ({page}, {ux}, {uy}) to become Uploaded");
        };
        let rect = [ux, uy, u32::from(g.w), u32::from(g.h)];
        assert_eq!(
            ts.atlas.copy_mask_bytes(page, ux, uy, rect[2], rect[3]).as_ref(),
            retained_map.get(&(page as u16, rect)),
        );
    }
    for q in &qzx_quads {
        let page = q.atlas_page();
        let [uxf, uyf] = q.atlas_uv();
        assert!(
            matches!(slot_residency(&ts, page, uxf as u32, uyf as u32), Some(Residency::Filled(..))),
            "unreferenced glyph must stay Residency::Filled",
        );
    }
    // Sparse uploads staged by `write_cpu_fill` must stay append-only (`overwrote == false`).
    let mut upload_scratch = Vec::new();
    let mut uploaded_rects = 0usize;
    let overwrote = ts.atlas.drain_sparse_uploads(0, false, &mut upload_scratch, |_, _, _, _, _| {
        uploaded_rects += 1;
    });
    assert!(uploaded_rects > 0);
    assert!(!overwrote);

    // Steady-state re-call is a no-op with zero atlas mutation.
    let rev_before = ts.atlas.page_content_rev(0);
    assert!(ts.materialize_cpu_glyphs(&mut open_insts, &mut scratch));
    assert_eq!(ts.atlas.page_content_rev(0), rev_before);
    assert_eq!(ts.atlas.resets(), 0);

    // 2. Fresh `Pending` glyphs whose CPU outline records were already dropped (deferred by
    //    `take_cpu_fills`) are materialized selectively without dropping sibling pending fills.
    ts.set_glide([0.0, 0.25]);
    let pending_o = emit_line(&mut ts, 15.0, "O");
    let pending_q = emit_line(&mut ts, 15.0, "Q");
    ts.set_glide([0.0, 0.0]);
    assert!(!pending_o.is_empty() && !pending_q.is_empty());
    assert!(ts.atlas.take_cpu_fills().is_empty());
    assert!(ts.atlas.has_pending_fills());

    let mut pending_o_insts: Vec<_> = pending_o.iter().map(|q| quad_to_instance(q, 1.0)).collect();
    assert!(ts.materialize_cpu_glyphs(&mut pending_o_insts, &mut scratch));
    assert!(ts.atlas.has_pending_fills(), "unreferenced deferred Pending glyph must remain queued");
    for q in &pending_o {
        let (page, [uxf, uyf]) = (q.atlas_page(), q.atlas_uv());
        let Some(Residency::Uploaded(g)) = slot_residency(&ts, page, uxf as u32, uyf as u32) else {
            panic!("expected deferred Pending glyph to become Uploaded");
        };
        let bytes = ts
            .atlas
            .copy_mask_bytes(page, u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h))
            .expect("materialized Pending mask bytes");
        assert!(bytes.iter().any(|&b| b > 0));
    }
    for q in &pending_q {
        let (page, [uxf, uyf]) = (q.atlas_page(), q.atlas_uv());
        assert!(matches!(slot_residency(&ts, page, uxf as u32, uyf as u32), Some(Residency::Pending(..))));
    }
    let mut pending_q_insts: Vec<_> = pending_q.iter().map(|q| quad_to_instance(q, 1.0)).collect();
    assert!(ts.materialize_cpu_glyphs(&mut pending_q_insts, &mut scratch));
    assert!(!ts.atlas.has_pending_fills(), "draining final Pending glyph must clear atlas.fills");
    assert_eq!(ts.atlas.resets(), 0);
    assert_eq!(
        total_gpu_only_count(&ts) as usize,
        ts.atlas.map.values().filter(|r| r.outline_filled()).count(),
    );

    // 3. Settled `Residency::GpuMask` after `rest()` / `promote_settled_outlines`.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut ts2 = TextSystem::default();
        let _ = ts2.set_respect_user_font_smoothing(false);
        ts2.set_font_smoothing(FontSmoothing::WindfoilChromium);
        ts2.atlas.outlines.set_support(outline::Support::Drawn);

        let open2 = emit_line(&mut ts2, 15.0, "Open");
        let qzx2 = emit_line(&mut ts2, 15.0, "QZX");
        let _ = ts2.atlas.take_fills();
        let retained2 = to_mask_map(ts2.atlas.gpu_fills());
        ts2.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
        assert!(!ts2.atlas.outlines.set_backing(OutlineBacking::Gpu));
        ts2.atlas.set_backing(crate::AtlasBacking::Gpu);
        promote_to_gpu_masks(&mut ts2);
        assert!(!ts2.atlas.has_sparse_masks(0));

        let mut open2_insts: Vec<_> = open2.iter().map(|q| quad_to_instance(q, 1.0)).collect();
        assert!(ts2.materialize_cpu_glyphs(&mut open2_insts, &mut scratch));
        assert!(!scratch.has_records());
        assert_eq!(ts2.atlas.resets(), 0);
        for q in &open2 {
            let (page, [uxf, uyf]) = (q.atlas_page(), q.atlas_uv());
            let (ux, uy) = (uxf as u32, uyf as u32);
            let Some(Residency::Uploaded(g)) = slot_residency(&ts2, page, ux, uy) else {
                panic!("expected settled GpuMask glyph at ({page}, {ux}, {uy}) to become Uploaded");
            };
            let rect = [ux, uy, u32::from(g.w), u32::from(g.h)];
            assert_eq!(
                ts2.atlas.copy_mask_bytes(page, ux, uy, rect[2], rect[3]).as_ref(),
                retained2.get(&(page as u16, rect)),
            );
        }
        for q in &qzx2 {
            let (page, [uxf, uyf]) = (q.atlas_page(), q.atlas_uv());
            assert!(matches!(slot_residency(&ts2, page, uxf as u32, uyf as u32), Some(Residency::GpuMask(_))));
        }
        assert_eq!(
            total_gpu_only_count(&ts2) as usize,
            ts2.atlas.map.values().filter(|r| r.outline_filled()).count(),
        );
    }
}

#[test]
fn materialize_cpu_glyphs_uses_scratch_outlines_without_touching_full_shared_atlas() {
    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);
    ts.set_emit(outline::Emit::Outline);

    let style = TextStyle::new(14.0, 400.0);
    let layout = ts.layout_rich("Open", &[], style, 1.0, None);
    let mut quads_1 = Vec::new();
    let mut quads_fade = Vec::new();
    ts.glyphs_for_layout_scaled(&layout, [0.0, 0.0], 1.0, false, &mut quads_1);
    ts.glyphs_for_layout_scaled(&layout, [0.0, 0.0], 0.96, false, &mut quads_fade);
    assert!(!quads_1.is_empty() && !quads_fade.is_empty());
    assert!(quads_1[0].outline.is_some());

    let base = quad_to_instance(&quads_1[0], 1.0);
    let mut shifted_dup = base;
    shifted_dup.rect[0] += 24.0;
    shifted_dup.radii[0] += 24.0;
    let mut zoomed = quad_to_instance(&quads_1[0], 0.72);
    zoomed.radii[3] = 0.75;
    let mut frac = quad_to_instance(&quads_1[0], 1.0);
    frac.rect[0] += 0.37;
    frac.radii[0] += 0.37;
    frac.rect[1] -= 0.25;
    frac.radii[1] -= 0.25;

    // While all CPU outline records remain retained, scratch outlines stay untouched.
    let mut scratch = outline::OutlineStore::default();
    let mut retained_check = [base, zoomed];
    assert!(ts.materialize_cpu_glyphs(&mut retained_check, &mut scratch));
    assert!(!scratch.has_records());
    assert_eq!(retained_check[0].border[0], base.border[0]);
    assert_eq!(retained_check[1].border[0], zoomed.border[0]);

    let expected_zoomed = sample_outline_bits(&ts.atlas.outlines, &zoomed);
    let expected_frac = sample_outline_bits(&ts.atlas.outlines, &frac);
    assert!(expected_zoomed.iter().any(|&b| b != 0));
    assert!(expected_frac.iter().any(|&b| b != 0));

    // Drop CPU outline texels for `Open`, then emit one freshly retained `Z` to exercise mixed
    // retained + dropped direct-outline quads in a single slice.
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));
    assert!(!ts.atlas.outlines.has_cpu_record(base.border[0] as u32, base.border[1] as u32));

    let z_layout = ts.layout_rich("Z", &[], style, 1.0, None);
    let mut quads_z = Vec::new();
    ts.glyphs_for_layout_scaled(&z_layout, [0.0, 0.0], 1.0, false, &mut quads_z);
    ts.set_emit(outline::Emit::Atlas);
    let fresh_z = quad_to_instance(&quads_z[0], 1.0);
    assert!(ts.atlas.outlines.has_cpu_record(fresh_z.border[0] as u32, fresh_z.border[1] as u32));
    let expected_z = sample_outline_bits(&ts.atlas.outlines, &fresh_z);

    // Fill shared atlas page 0 completely and age it to Idle so any `atlas.put` would evict it.
    ts.atlas.release_cpu_pages();
    let filler = vec![1u8; 2046 * 2046];
    assert!(ts.atlas.put(2046, 2046, &filler, 0, 0).is_some());
    ts.atlas.begin_frame(0);
    ts.atlas.begin_frame(0);
    assert_eq!(ts.atlas.page_count(), 1);
    assert_eq!(ts.atlas.resets(), 0);
    let epoch_before = ts.atlas.page_epoch(0);
    let clock_before = ts.atlas.clock();
    let rasterized_before = ts.atlas.rasterized();
    let rev_before = ts.atlas.page_content_rev(0);
    let outline_used_before = ts.atlas.outlines.used_len();

    let mut insts = vec![base, shifted_dup, zoomed, frac, fresh_z];
    insts.extend(quads_fade.iter().map(|q| quad_to_instance(q, 1.0)));
    assert!(ts.materialize_cpu_glyphs(&mut insts, &mut scratch));
    assert!(scratch.has_records());

    // Shared atlas and shared outline store are completely untouched (zero eviction / allocation).
    assert_eq!(ts.atlas.resets(), 0);
    assert_eq!(ts.atlas.page_count(), 1);
    assert_eq!(ts.atlas.page_epoch(0), epoch_before);
    assert_eq!(ts.atlas.clock(), clock_before);
    assert_eq!(ts.atlas.rasterized(), rasterized_before);
    assert_eq!(ts.atlas.page_content_rev(0), rev_before);
    assert_eq!(ts.atlas.outlines.used_len(), outline_used_before);

    // Quads remain direct-outline quads rewritten to share deduplicated records inside `scratch`.
    assert_eq!(insts[0].radii[3], base.radii[3]);
    assert_eq!(insts[0].border[0], insts[1].border[0]);
    assert_eq!(insts[0].border[1], insts[1].border[1]);
    assert_eq!(insts[2].radii[3], 0.75);
    assert_eq!(insts[2].params[3], 0.72);
    assert_eq!(sample_outline_bits(&scratch, &insts[2]), expected_zoomed);
    assert_eq!(sample_outline_bits(&scratch, &insts[3]), expected_frac);
    assert_eq!(sample_outline_bits(&scratch, &insts[4]), expected_z);
    for inst in &insts[5..] {
        assert!(inst.radii[3] > 0.0);
        assert!(scratch.has_cpu_record(inst.border[0] as u32, inst.border[1] as u32));
    }

    // Subsequent call without dropped outlines clears `scratch`.
    let mut only_fresh = [fresh_z];
    assert!(ts.materialize_cpu_glyphs(&mut only_fresh, &mut scratch));
    assert!(!scratch.has_records());
}

#[test]
fn materialize_cpu_glyphs_propagates_failures_atomically_and_handles_edge_quads() {
    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);
    let mut scratch = outline::OutlineStore::default();

    let ok_quads = emit_line(&mut ts, 15.0, "A");
    assert!(!ts.atlas.take_fills().is_empty());
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));
    ts.atlas.release_cpu_pages();
    let ok_inst = quad_to_instance(&ok_quads[0], 1.0);

    // 1. Orphan `GpuMask` bundled with a valid `Filled` glyph fails atomically (no partial commit).
    let orphan_key = GlyphKey::new(u64::MAX, 0, 1, 16.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let orphan_glyph = AtlasGlyph::new(0, 1900, 1900, 4, 4, 0, 0, false);
    ts.atlas.map.insert(orphan_key, Residency::GpuMask(orphan_glyph));
    ts.atlas.inc_gpu_only(0);
    let orphan_inst = rune_paint::Instance {
        rect: [0.0, 0.0, 4.0, 4.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, rune_paint::KIND_GLYPH, 0.0, 1.0],
        uv: [1900.0, 1900.0, 0.0, 0.0],
        clip: rune_paint::NO_CLIP,
        fade: [0; 4],
    };
    let gpu_only_before = ts.atlas.gpu_only_count(0);
    assert!(!ts.materialize_cpu_glyphs(&mut [ok_inst, orphan_inst], &mut scratch));
    assert_eq!(ts.atlas.gpu_only_count(0), gpu_only_before);
    assert_eq!(ts.atlas.resets(), 0);
    let (ok_page, [ok_x, ok_y]) = (ok_quads[0].atlas_page(), ok_quads[0].atlas_uv());
    assert!(matches!(slot_residency(&ts, ok_page, ok_x as u32, ok_y as u32), Some(Residency::Filled(..))));
    assert!(!scratch.has_records());

    // 2. Missing outline record, zero record, and `OUTLINE_MODE_SLUG` all return `false`.
    let make_outline = |rec: f32, mode: f32| rune_paint::Instance {
        rect: [0.0, 0.0, 8.0, 8.0],
        radii: [4.0, 8.0, 0.01, 1.0],
        fill: [1.0; 4],
        border: [rec, 0.0, 0.0, mode],
        params: [0.0, rune_paint::KIND_GLYPH, 0.0, 1.0],
        uv: [0.0; 4],
        clip: rune_paint::NO_CLIP,
        fade: [0; 4],
    };
    let mut missing_outline = [ok_inst, make_outline(999_999.0, 0.0)];
    assert!(!ts.materialize_cpu_glyphs(&mut missing_outline, &mut scratch));
    assert_eq!(ts.atlas.gpu_only_count(0), gpu_only_before);
    assert!(!ts.materialize_cpu_glyphs(&mut [make_outline(0.0, 0.0)], &mut scratch));
    assert!(!ts.materialize_cpu_glyphs(
        &mut [make_outline(1.0, rune_paint::shader_consts::OUTLINE_MODE_SLUG as f32)],
        &mut scratch,
    ));

    // 3. Filtered bordered icon apron `(icon.x, icon.y)` succeeds while adjacent `(x - 1, y)` fails.
    let icon_cov = [200u8; 8 * 8];
    let (icon_g, _) = ts.atlas.put_bordered(8, &icon_cov).expect("put_bordered");
    let icon_apron = rune_paint::Instance {
        rect: [0.0, 0.0, 9.6, 9.6],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, rune_paint::KIND_GLYPH, f32::from(icon_g.page), 1.0],
        uv: [f32::from(icon_g.x), f32::from(icon_g.y), 10.0, 10.0],
        clip: rune_paint::NO_CLIP,
        fade: [0; 4],
    };
    assert!(ts.materialize_cpu_glyphs(&mut [icon_apron], &mut scratch));
    let mut bad_apron = icon_apron;
    bad_apron.uv[0] -= 1.0;
    assert!(!ts.materialize_cpu_glyphs(&mut [bad_apron], &mut scratch));

    // 4. Zero-size bitmap glyph (whitespace) succeeds; unbacked slot on clean GPU page fails.
    let mut ts_clean = TextSystem::default();
    ts_clean.atlas.release_cpu_pages();
    let empty_glyph = rune_paint::Instance {
        rect: [0.0, 0.0, 0.0, 0.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, rune_paint::KIND_GLYPH, 0.0, 1.0],
        uv: [0.0; 4],
        clip: rune_paint::NO_CLIP,
        fade: [0; 4],
    };
    assert!(ts_clean.materialize_cpu_glyphs(&mut [empty_glyph], &mut scratch));
    assert!(!ts_clean.materialize_cpu_glyphs(&mut [orphan_inst], &mut scratch));

    // 5. CPU-backed page validates live `cpu_slots` membership (including bordered icon inner and
    //    filtered apron origins) and rejects both in-bounds unallocated UVs and out-of-bounds rows.
    let mut ts_cpu = TextSystem::default();
    let _ = ts_cpu.set_respect_user_font_smoothing(false);
    ts_cpu.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts_cpu.atlas.outlines.set_support(outline::Support::Drawn);
    let uploaded_g = ts_cpu.atlas.put(4, 4, &[255u8; 16], 0, 0).expect("cpu put");
    let (cpu_icon_g, _) = ts_cpu.atlas.put_bordered(8, &icon_cov).expect("cpu put_bordered");
    let cpu_filled = emit_line(&mut ts_cpu, 15.0, "A");
    let _ = ts_cpu.atlas.take_fills();
    let uploaded_inst = rune_paint::Instance {
        rect: [0.0, 0.0, 4.0, 4.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, rune_paint::KIND_GLYPH, f32::from(uploaded_g.page), 1.0],
        uv: [f32::from(uploaded_g.x), f32::from(uploaded_g.y), 0.0, 0.0],
        clip: rune_paint::NO_CLIP,
        fade: [0; 4],
    };
    let cpu_icon_inner = rune_paint::Instance {
        rect: [0.0, 0.0, 8.0, 8.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, rune_paint::KIND_GLYPH, f32::from(cpu_icon_g.page), 1.0],
        uv: [f32::from(cpu_icon_g.x + 1), f32::from(cpu_icon_g.y + 1), 0.0, 0.0],
        clip: rune_paint::NO_CLIP,
        fade: [0; 4],
    };
    let cpu_icon_apron = rune_paint::Instance {
        uv: [f32::from(cpu_icon_g.x), f32::from(cpu_icon_g.y), 10.0, 10.0],
        ..cpu_icon_inner
    };
    let mut unalloc_in_bounds = uploaded_inst;
    unalloc_in_bounds.uv = [1024.0, 1.0, 0.0, 0.0];
    assert!(ts_cpu.atlas.page_data(0).is_some_and(|d| d.len() >= 2 * crate::ATLAS_SIZE as usize));
    let filled_inst = quad_to_instance(&cpu_filled[0], 1.0);
    let cpu_gpu_only_before = ts_cpu.atlas.gpu_only_count(0);
    assert!(cpu_gpu_only_before > 0);
    assert!(!ts_cpu.materialize_cpu_glyphs(&mut [uploaded_inst, filled_inst, unalloc_in_bounds], &mut scratch));
    assert_eq!(ts_cpu.atlas.gpu_only_count(0), cpu_gpu_only_before);
    assert!(ts_cpu.materialize_cpu_glyphs(
        &mut [uploaded_inst, cpu_icon_inner, cpu_icon_apron, filled_inst],
        &mut scratch,
    ));
    assert_eq!(ts_cpu.atlas.gpu_only_count(0), 0);
    // With `gpu_only_count(0) == 0`, valid slots (including the newly filled glyph) succeed while
    // in-bounds unallocated UVs, unfiltered aprons, non-bordered aprons, and OOB rows all fail.
    assert!(ts_cpu.materialize_cpu_glyphs(
        &mut [uploaded_inst, cpu_icon_inner, cpu_icon_apron, filled_inst],
        &mut scratch,
    ));
    assert!(!ts_cpu.materialize_cpu_glyphs(&mut [unalloc_in_bounds], &mut scratch));
    let mut unfilt_apron = cpu_icon_apron;
    unfilt_apron.uv[2] = 0.0;
    assert!(!ts_cpu.materialize_cpu_glyphs(&mut [unfilt_apron], &mut scratch));
    let mut non_bordered_apron = uploaded_inst;
    non_bordered_apron.uv = [f32::from(uploaded_g.x - 1), f32::from(uploaded_g.y - 1), 4.0, 4.0];
    assert!(!ts_cpu.materialize_cpu_glyphs(&mut [non_bordered_apron], &mut scratch));
    assert!(ts_cpu.atlas.page_data(0).is_some_and(|d| d.len() < 2001 * crate::ATLAS_SIZE as usize));
    let mut oob_inst = uploaded_inst;
    oob_inst.uv[1] = 2000.0;
    assert!(!ts_cpu.materialize_cpu_glyphs(&mut [oob_inst], &mut scratch));
    // Even after a widened `take_dirty_rect` latches `external_data`, unallocated UVs still fail.
    let wide = vec![1u8; 2040 * 10];
    let _ = ts_cpu.atlas.put(2040, 10, &wide, 0, 0);
    let _ = ts_cpu.atlas.take_dirty_rect(0);
    assert!(ts_cpu.materialize_cpu_glyphs(&mut [uploaded_inst, cpu_icon_inner], &mut scratch));
    assert!(!ts_cpu.materialize_cpu_glyphs(&mut [unalloc_in_bounds], &mut scratch));
}

#[test]
fn materialize_cpu_glyphs_returns_false_when_scratch_outlines_overflow() {
    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);
    ts.set_emit(outline::Emit::Outline);

    let style = TextStyle::new(14.0, 400.0);
    let layout = ts.layout_rich(LONG_OUTLINE_SAMPLE, &[], style, 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout_scaled(&layout, [0.0, 0.0], 0.96, false, &mut quads);
    ts.set_emit(outline::Emit::Atlas);
    assert!(
        ts.atlas.outlines.used_len() > outline::WIDTH as usize,
        "sample must exceed one OutlineStore row so limit_rows(1) overflows",
    );

    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));
    ts.atlas.release_cpu_pages();

    let mut insts: Vec<_> = quads.iter().map(|q| quad_to_instance(q, 1.0)).collect();
    let orig_records: Vec<(u32, u32)> =
        insts.iter().map(|i| (i.border[0].to_bits(), i.border[1].to_bits())).collect();
    let rasterized_before = ts.atlas.rasterized();
    let resets_before = ts.atlas.resets();

    let mut scratch = outline::OutlineStore::default();
    scratch.limit_rows(1);
    assert!(!ts.materialize_cpu_glyphs(&mut insts, &mut scratch));
    assert!(!scratch.has_records());
    assert_eq!(ts.atlas.rasterized(), rasterized_before);
    assert_eq!(ts.atlas.resets(), resets_before);
    let after_records: Vec<(u32, u32)> =
        insts.iter().map(|i| (i.border[0].to_bits(), i.border[1].to_bits())).collect();
    assert_eq!(after_records, orig_records, "instances must stay untouched on scratch overflow");

    scratch.limit_rows(256);
    assert!(ts.materialize_cpu_glyphs(&mut insts, &mut scratch));
    assert!(scratch.has_records());
    assert_eq!(ts.atlas.rasterized(), rasterized_before);
    assert_eq!(ts.atlas.resets(), resets_before);
}
