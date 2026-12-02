//! The hinting instance a face's glyphs share at one size.

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

fn font() -> skrifa::FontRef<'static> {
    skrifa::FontRef::new(INTER).unwrap()
}

fn glyph(ch: char) -> u16 {
    use skrifa::MetadataProvider;
    font().charmap().map(ch).unwrap().to_u32() as u16
}

fn made() -> usize {
    HINTERS_MADE.get()
}

#[test]
fn a_faces_glyphs_at_one_size_share_one_hinting_instance() {
    let f = font();
    let before = made();
    for ch in "Lightsof".chars() {
        assert!(skrifa_hinted(&f, 1, 0, &[], glyph(ch), 13.0, HintKind::Vertical).is_some(), "{ch}");
    }
    assert_eq!(made() - before, 1, "eight glyphs, one instance");
    // Another size, another font and the other hinting modes each take their own.
    skrifa_hinted(&f, 1, 0, &[], glyph('L'), 14.0, HintKind::Vertical).unwrap();
    skrifa_hinted(&f, 2, 0, &[], glyph('L'), 13.0, HintKind::Vertical).unwrap();
    skrifa_hinted(&f, 1, 0, &[], glyph('L'), 13.0, HintKind::Auto).unwrap();
    skrifa_hinted(&f, 1, 0, &[], glyph('L'), 13.0, HintKind::TrueType).unwrap();
    assert_eq!(made() - before, 5);
    skrifa_hinted(&f, 1, 0, &[], glyph('i'), 13.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, 5, "the first one is still kept");
}

#[test]
fn a_kept_hinting_instance_draws_what_a_new_one_draws() {
    let f = font();
    // A new thread has kept nothing: each of its outlines comes from an instance made for it.
    let fresh = |ch: char| std::thread::spawn(move || skrifa_hinted(&font(), 3, 0, &[], glyph(ch), 13.0, HintKind::Vertical).unwrap()).join().unwrap();
    for ch in ['g', 'L', 'g', 'o', 'L'] {
        let kept = skrifa_hinted(&f, 3, 0, &[], glyph(ch), 13.0, HintKind::Vertical).unwrap();
        assert_eq!(format!("{kept:?}"), format!("{:?}", fresh(ch)), "{ch}");
    }
}

#[test]
fn the_stalest_hinting_instance_goes_when_one_more_than_the_thread_keeps_is_made() {
    let f = font();
    let before = made();
    for size in 0..HINTERS_KEPT {
        skrifa_hinted(&f, 4, 0, &[], glyph('a'), 10.0 + size as f32, HintKind::Vertical).unwrap();
    }
    // The first is used again, so the second is now the stalest.
    skrifa_hinted(&f, 4, 0, &[], glyph('b'), 10.0, HintKind::Vertical).unwrap();
    skrifa_hinted(&f, 4, 0, &[], glyph('a'), 40.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 1);
    skrifa_hinted(&f, 4, 0, &[], glyph('a'), 10.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 1, "the one used last stayed");
    skrifa_hinted(&f, 4, 0, &[], glyph('a'), 11.0, HintKind::Vertical).unwrap();
    assert_eq!(made() - before, HINTERS_KEPT + 2, "the stalest went");
}
