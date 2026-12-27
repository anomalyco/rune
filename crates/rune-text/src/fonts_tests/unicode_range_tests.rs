//! Unit tests for CSS `@font-face { unicode-range }` face restrictions (`FontFace`,
//! `add_font_bytes_with`, `FontConfig::with_font_face`, `TestFaceRegistry::add_font_with`, and
//! `OnDemandState::url_unicode_ranges`).

use rune_core::tok::TextStyle;

use crate::fonts::full_faces::TestFaceRegistry;
use crate::fonts::on_demand::{LazyFont, OnDemandState};
use crate::fonts_tests::system_fonts::tests::make_test_font;
use crate::{FontConfig, FontFace, PositionedItem, TextSystem};

fn make_sized_test_font(family: &str, codepoints: &[char], advance_units: u16) -> Vec<u8> {
    let base = make_test_font(family, codepoints, false);
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num);
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = [rec[0], rec[1], rec[2], rec[3]];
        let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        tables.push((tag, base[off..off + len].to_vec()));
    }
    let hhea_metrics = tables
        .iter()
        .find(|(t, _)| t == b"hhea")
        .map(|(_, d)| u16::from_be_bytes([d[34], d[35]]) as usize)
        .unwrap_or(1);
    if let Some((_, hmtx)) = tables.iter_mut().find(|(t, _)| t == b"hmtx") {
        for i in 0..hhea_metrics {
            let at = i * 4;
            if at + 2 <= hmtx.len() {
                hmtx[at..at + 2].copy_from_slice(&advance_units.to_be_bytes());
            }
        }
    }
    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn face_bytes_for_byte<'a>(layout: &'a crate::BrokenParagraph, byte: usize) -> &'a [u8] {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if run.text_range().contains(&byte) {
                return run.font().blob.data();
            }
        }
    }
    panic!("no glyph run covering byte {byte}");
}

#[test]
fn two_builds_of_one_family_split_by_unicode_range_in_either_order() {
    // Both builds cover Latin, Greek, and Cyrillic under the same family name.
    let all_cps = [' ', 'A', 'B', 'α', 'Ω', 'Б', 'я'];
    let build_a = make_sized_test_font("SplitBrand", &all_cps, 500);
    let build_b = make_sized_test_font("SplitBrand", &all_cps, 900);
    assert_ne!(build_a, build_b);

    let latin_face = FontFace::new().unicode_ranges([0x0000..=0x024F]);
    let greek_cyr_face = FontFace::new().unicode_ranges([0x0370..=0x03FF, 0x0400..=0x04FF]);
    let style = TextStyle::new(16.0, 400.0);
    let sample = "AB αΩ Бя";

    for a_first in [true, false] {
        let mut cfg = FontConfig::new()
            .bundled_fonts(false)
            .families("SplitBrand", "SplitBrand")
            .system_fonts(false);
        cfg = if a_first {
            cfg.with_font_face(build_a.clone(), latin_face.clone())
                .with_font_face(build_b.clone(), greek_cyr_face.clone())
        } else {
            cfg.with_font_face(build_b.clone(), greek_cyr_face.clone())
                .with_font_face(build_a.clone(), latin_face.clone())
        };
        let mut ts = TextSystem::with_config(cfg);

        let layout = ts.layout_rich(sample, &[], style, 1.0, None);
        for (byte, ch) in sample.char_indices() {
            if ch == ' ' {
                continue;
            }
            let got = face_bytes_for_byte(&layout, byte);
            let want = if (ch as u32) <= 0x024F {
                build_a.as_slice()
            } else {
                build_b.as_slice()
            };
            assert_eq!(
                got, want,
                "a_first={a_first}: char {ch:?} (U+{:04X}) picked the wrong build",
                ch as u32
            );
        }

        // Plain-ASCII fast path must also respect unicode-range when build B is registered first.
        let ascii = ts.layout_rich("AB", &[], style, 1.0, None);
        assert_eq!(
            face_bytes_for_byte(&ascii, 0),
            build_a.as_slice(),
            "a_first={a_first}: plain ASCII must select build A"
        );
    }
}

#[test]
fn font_face_normalizes_and_merges_ranges() {
    #[allow(clippy::reversed_empty_ranges)]
    let inverted = 0x0080..=0x0040;
    let face = FontFace::new().unicode_ranges([
        0x0400..=0x04FF,
        0x0041..=0x005A,
        0x005B..=0x0060,
        0x0050..=0x0055,
        inverted,
        0x10_FF00..=0x20_0000,
    ]);
    assert!(!face.is_unrestricted());
    assert_eq!(face.ranges(), &[0x0041..=0x0060, 0x0400..=0x04FF, 0x10_FF00..=0x10_FFFF]);
    assert!(face.matches_char('A'));
    assert!(face.matches_char('`'));
    assert!(!face.matches_char('a'));
    assert!(face.matches_char('Б'));
    assert!(FontFace::new().is_unrestricted());
    assert!(FontFace::new().matches_char('漢'));
}

#[test]
fn on_demand_url_unicode_ranges_merges_and_respects_unrestricted_rules() {
    let mut state = OnDemandState::default();
    assert!(state.register(
        LazyFont::for_family("Brand", "split.woff2").with_unicode_ranges([0x0370..=0x03FF])
    ));
    assert!(state.register(
        LazyFont::for_family("Brand", "split.woff2").with_unicode_ranges([0x0400..=0x04FF])
    ));
    // Adjacent ranges merge into one interval.
    assert_eq!(state.url_unicode_ranges("split.woff2"), vec![0x0370..=0x04FF]);

    // Adding an unrestricted rule for the same URL removes the post-load restriction.
    assert!(state.register(LazyFont::for_family("Brand", "split.woff2")));
    assert!(state.url_unicode_ranges("split.woff2").is_empty());
    assert!(state.url_unicode_ranges("missing.woff2").is_empty());
}

#[test]
fn runtime_registry_keeps_unicode_ranges_additively() {
    let all_cps = ['A', 'α'];
    let build_a = make_sized_test_font("RegSplit", &all_cps, 500);
    let build_b = make_sized_test_font("RegSplit", &all_cps, 900);
    let reg = TestFaceRegistry::new();
    let fams_b = reg.add_font_with(build_b.clone(), FontFace::new().unicode_ranges([0x0370..=0x03FF]));
    let fams_a = reg.add_font_with(build_a.clone(), FontFace::new().unicode_ranges([0x0000..=0x024F]));
    assert_eq!(fams_b, vec!["RegSplit".to_owned()]);
    assert_eq!(fams_a, vec!["RegSplit".to_owned()]);

    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .families("RegSplit", "RegSplit")
            .system_fonts(false),
    );
    ts.font_state.isolated = false;
    assert!(reg.follow(&mut ts.font_state, ("RegSplit", "RegSplit")));
    ts.flush_font_effects();
    ts.font_state.isolated = true;

    let style = TextStyle::new(16.0, 400.0);
    let sample = "Aα";
    let layout = ts.layout_rich(sample, &[], style, 1.0, None);
    assert_eq!(face_bytes_for_byte(&layout, 0), build_a.as_slice());
    assert_eq!(face_bytes_for_byte(&layout, sample.find('α').unwrap()), build_b.as_slice());
}
