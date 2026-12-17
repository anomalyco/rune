//! Unit tests for inline `BrokenParagraph` glyph-mask storage (`BrokenGlyph`, `PackedMask`,
//! `MaskEpochStamp`, and `#7662`'s `32,768`-glyph pre-admission cap).

use std::cell::Cell;

use super::{
    BrokenGlyph, BrokenRunMeta, MASK_COLOR, MASK_EMPTY, MASK_PLACED, MASK_UNKNOWN,
    MAX_INLINE_GLYPHS, MaskEpochStamp, PackedMask,
};
use crate::atlas::{AtlasGlyph, ColorGlyph};
use crate::TextSystem;
use rune_core::tok::TextStyle;

#[test]
fn inline_struct_sizes_match_contract() {
    assert_eq!(std::mem::size_of::<BrokenGlyph>(), 16);
    assert_eq!(std::mem::size_of::<BrokenRunMeta>(), 16);
    assert_eq!(std::mem::size_of::<Cell<PackedMask>>(), 8);
    assert_eq!(std::mem::size_of::<Cell<MaskEpochStamp>>(), 104);
}

#[test]
fn packed_mask_roundtrips_atlas_empty_color_and_rejects_oversized() {
    let g = AtlasGlyph {
        x: 2045,
        y: 1980,
        w: 128,
        h: 64,
        left: -32,
        top: 47,
        page: 7,
        lcd: true,
    };
    let packed = PackedMask::pack_atlas(g, [59, 3], 7).expect("in-range mask packs");
    assert_eq!(packed.state(), MASK_PLACED);
    assert_eq!(packed.page(), 7);
    let key = PackedMask::bucket_sub_key(7, [59, 3]).unwrap();
    assert!(packed.matches_bucket_sub(key));
    assert!(!packed.matches_bucket_sub(PackedMask::bucket_sub_key(6, [59, 3]).unwrap()));
    let unpacked = packed.unpack_atlas();
    assert_eq!((unpacked.x, unpacked.y, unpacked.w, unpacked.h), (g.x, g.y, g.w, g.h));
    assert_eq!((unpacked.left, unpacked.top, unpacked.page, unpacked.lcd), (g.left, g.top, g.page, g.lcd));

    // Oversized display glyph returns None -> stays UNKNOWN and falls through to Atlas::map.
    let huge = AtlasGlyph { w: 129, ..g };
    assert!(PackedMask::pack_atlas(huge, [0, 0], 0).is_none());
    assert!(PackedMask::pack_atlas(AtlasGlyph { h: 65, ..g }, [0, 0], 0).is_none());
    assert!(PackedMask::pack_atlas(AtlasGlyph { left: -33, ..g }, [0, 0], 0).is_none());
    assert!(PackedMask::pack_atlas(AtlasGlyph { top: 48, ..g }, [0, 0], 0).is_none());

    // EMPTY roundtrip.
    let empty = PackedMask::pack_empty([12, 2], 5).expect("empty packs");
    assert_eq!(empty.state(), MASK_EMPTY);
    assert!(empty.matches_bucket_sub(PackedMask::bucket_sub_key(5, [12, 2]).unwrap()));

    // COLOR roundtrip.
    let c = ColorGlyph { index: 123_456, used: true, left: -24, top: 64, w: 96, h: 96 };
    let pc = PackedMask::pack_color(c).expect("color packs");
    assert_eq!(pc.state(), MASK_COLOR);
    let uc = pc.unpack_color();
    assert_eq!((uc.index, uc.left, uc.top, uc.w, uc.h), (c.index, c.left, c.top, c.w, c.h));

    assert_eq!(PackedMask::UNKNOWN.state(), MASK_UNKNOWN);
}

#[test]
fn oversized_paragraph_exceeding_32768_glyphs_leaves_inline_buffers_empty_and_streams_cleanly() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let big = "a".repeat(MAX_INLINE_GLYPHS + 16);
    let layout = ts.layout_rich(&big, &[], style, 1.0, None);
    assert!(!layout.has_inline_glyphs(), "inline storage starts unpopulated before first paint");
    assert_eq!(layout.inline_glyphs.borrow().broken_glyphs.capacity(), 0);

    // Cached emission falls back transparently to streaming with 0 B inline storage.
    let mut cached = Vec::new();
    let mut direct = Vec::new();
    ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [0.0, 0.0], 1.0, false, &mut cached);
    assert!(!layout.has_inline_glyphs(), "paragraphs above 32,768 glyphs must skip inline storage");
    {
        let ig = layout.inline_glyphs.borrow();
        assert_eq!(ig.broken_glyphs.capacity(), 0);
        assert_eq!(ig.glyph_masks.capacity(), 0);
        assert_eq!(ig.broken_runs.capacity(), 0);
    }
    ts.glyphs_in_lines(&layout, 0..layout.len(), [0.0, 0.0], 1.0, false, &mut direct);
    assert_eq!(cached.len(), direct.len());
    assert!(cached.len() > MAX_INLINE_GLYPHS);
}

#[test]
fn shared_broken_paragraph_invalidates_masks_across_fresh_text_systems() {
    let mut ts1 = TextSystem::default();
    let mut ts2 = TextSystem::default();
    assert_ne!(
        ts1.atlas.owner_id, ts2.atlas.owner_id,
        "each Atlas/TextSystem must have a unique monotonic owner_id",
    );

    // Pre-populate ts2's atlas so identical glyphs land at different shelf UV coordinates than ts1.
    let warmup = ts2.layout_rich("WWWWWWWW", &[], TextStyle::new(24.0, 700.0), 1.0, None);
    let mut scratch = Vec::new();
    ts2.glyphs_in_lines(&warmup, 0..warmup.len(), [0.0, 0.0], 1.0, false, &mut scratch);

    let style = TextStyle::new(14.0, 400.0);
    let shared = ts1.layout_rich("Hello owner_id!", &[], style, 1.0, None);
    assert!(!shared.has_inline_glyphs(), "inline glyph storage must populate lazily on first paint");
    assert_eq!(shared.inline_glyph_id(0), 0, "inline_glyph_id must not panic before first paint");

    let mut q1 = Vec::new();
    ts1.glyphs_in_lines_cached(&shared, 0..shared.len(), [0.0, 0.0], 1.0, true, &mut q1);
    assert!(shared.has_inline_glyphs());
    assert!(!q1.is_empty());
    assert_eq!(shared.mask_stamp.get().owner_id, ts1.atlas.owner_id);
    assert!(shared.placed_inline_mask_count() > 0);

    // Replaying the exact same Rc<BrokenParagraph> into a second fresh TextSystem must invalidate
    // ts1's cached masks and rasterize/place into ts2's atlas instead of reusing ts1's UVs.
    let before_ts2_rasterized = ts2.atlas.rasterized();
    let mut q2_cached = Vec::new();
    ts2.glyphs_in_lines_cached(&shared, 0..shared.len(), [0.0, 0.0], 1.0, true, &mut q2_cached);
    assert_eq!(shared.mask_stamp.get().owner_id, ts2.atlas.owner_id);
    assert!(
        ts2.atlas.rasterized() > before_ts2_rasterized,
        "second TextSystem must rasterize glyphs into its own atlas instead of reusing ts1's slots",
    );

    let mut q2_direct = Vec::new();
    ts2.glyphs_in_lines(&shared, 0..shared.len(), [0.0, 0.0], 1.0, true, &mut q2_direct);
    let sig = |qs: &[crate::GlyphQuad]| {
        qs.iter()
            .map(|q| {
                (
                    q.rect.map(f32::to_bits),
                    q.uv.map(f32::to_bits),
                    q.color,
                    q.lcd,
                    q.byte,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sig(&q2_cached),
        sig(&q2_direct),
        "cached replay on ts2 must match ts2's direct emission bit-for-bit",
    );
    assert_ne!(
        sig(&q2_cached),
        sig(&q1),
        "ts2's atlas UVs must not alias ts1's atlas UVs",
    );
}