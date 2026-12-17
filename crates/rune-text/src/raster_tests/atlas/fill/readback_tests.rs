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
