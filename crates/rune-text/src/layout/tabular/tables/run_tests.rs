//! Unit tests for `PosGlyphs` inline storage and heap spill in `tabular::tables::run`.

use super::*;

#[test]
fn pos_glyphs_stays_inline_up_to_12_and_spills_on_13() {
    let mut pg = PosGlyphs::single(GlyphId::new(1));
    assert!(matches!(pg, PosGlyphs::Inline { len: 1, .. }));
    for id in 1..=12u16 {
        pg.push_unique(GlyphId::new(id));
    }
    assert!(matches!(pg, PosGlyphs::Inline { len: 12, .. }));
    // Duplicate at capacity must not spill.
    pg.push_unique(GlyphId::new(6));
    assert!(matches!(pg, PosGlyphs::Inline { len: 12, .. }));
    let expected_inline: Vec<GlyphId> = (1..=12).map(GlyphId::new).collect();
    assert_eq!(&*pg, expected_inline.as_slice());
    assert_eq!(pg.clone().into_iter().collect::<Vec<_>>(), expected_inline);

    pg.push_unique(GlyphId::new(13));
    pg.push_unique(GlyphId::new(13));
    assert!(matches!(pg, PosGlyphs::Heap(_)));
    let expected_heap: Vec<GlyphId> = (1..=13).map(GlyphId::new).collect();
    assert_eq!(&*pg, expected_heap.as_slice());
    let mut borrowed = Vec::new();
    for &g in &pg {
        borrowed.push(g);
    }
    assert_eq!(borrowed, expected_heap);
    assert_eq!(pg.into_iter().collect::<Vec<_>>(), expected_heap);
}
