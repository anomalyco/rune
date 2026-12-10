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

#[test]
fn trim_thread_scratch_shrinks_fill_scratch_and_clears_hinters_and_ink_on_idle() {
    fill::inflate_scratch_for_test(4096);
    assert!(
        fill::scratch_capacities_for_test().iter().all(|&c| c >= 4096),
        "inflated scratch capacities must exceed soft trim floors",
    );
    let f = font();
    assert!(skrifa_hinted(&f, 9001, 0, &[], glyph('a'), 15.0, HintKind::Vertical).is_some());
    assert!(hinters_len_for_test() > 0);
    assert!(crate::ink("A", crate::TextStyle::new(14.0, 400.0)).is_some());
    assert!(crate::measure::ink::cache_len_for_test() > 0);

    // Soft trim shrinks all 11 fill scratch vecs to small working floors while keeping hot hinters and ink cache.
    trim_thread_scratch(false);
    let soft_floors = [64, 64, 128, 128, 64, 128, 128, 64, 128, 32, 128];
    for (cap, floor) in fill::scratch_capacities_for_test().into_iter().zip(soft_floors) {
        assert!(cap <= floor, "soft trim must shrink fill scratch cap {cap} <= {floor}");
    }
    assert!(hinters_len_for_test() > 0, "soft trim keeps warm hinting instances");
    assert!(crate::measure::ink::cache_len_for_test() > 0, "soft trim keeps warm ink cache");

    // Idle rest drops all 11 fill scratch vecs, hinting instances, and ink cache entries.
    trim_thread_scratch(true);
    assert_eq!(fill::scratch_capacities_for_test(), [0; 11]);
    assert_eq!(hinters_len_for_test(), 0);
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0);

    // End-to-end: `TextSystem::rest()` invokes `trim_thread_scratch(true)`.
    fill::inflate_scratch_for_test(2048);
    assert!(skrifa_hinted(&f, 9002, 0, &[], glyph('b'), 16.0, HintKind::Vertical).is_some());
    assert!(crate::ink("B", crate::TextStyle::new(14.0, 400.0)).is_some());
    let mut ts = crate::TextSystem::default();
    ts.rest();
    assert_eq!(fill::scratch_capacities_for_test(), [0; 11]);
    assert_eq!(hinters_len_for_test(), 0);
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0);
}
#[test]
fn release_hidden_clears_thread_scratch_and_feature_cache() {
    fill::inflate_scratch_for_test(2048);
    let f = font();
    assert!(skrifa_hinted(&f, 9003, 0, &[], glyph('c'), 16.0, HintKind::Vertical).is_some());
    assert!(crate::ink("C", crate::TextStyle::new(14.0, 400.0)).is_some());

    let mut ts = crate::TextSystem::default();
    let style = crate::TextStyle { features: "'tnum' 1", ..crate::TextStyle::new(14.0, 400.0) };
    let _ = ts.layout_rich("1234", &[], style, 1.0, None);
    assert_eq!(ts.feature_cache.len(), 1);
    assert!(hinters_len_for_test() > 0);
    assert!(crate::measure::ink::cache_len_for_test() > 0);

    ts.release_hidden();
    assert_eq!(ts.feature_cache.len(), 0, "release_hidden must clear feature_cache");
    assert_eq!(fill::scratch_capacities_for_test(), [0; 11], "release_hidden must shrink fill scratch");
    assert_eq!(hinters_len_for_test(), 0, "release_hidden must clear HINTERS");
    assert_eq!(crate::measure::ink::cache_len_for_test(), 0, "release_hidden must clear ink cache");
}
