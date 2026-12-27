//! Unit tests for per-font-family size adjustment (`family_size_adjust`, CSS `size-adjust`),
//! including colour emoji fonts and plain-ASCII primary families.

use rune_core::tok::TextStyle;

use crate::fonts_tests::system_fonts::tests::make_test_font;
use crate::{
    Alignment, FontConfig, Keep, LineHeightMode, PositionedItem, TextInput, TextSystem,
    clear_family_size_adjust, font_epoch, set_family_size_adjust,
};

fn make_sized_test_font(
    family: &str,
    codepoints: &[char],
    is_color: bool,
    advance_units: u16,
) -> Vec<u8> {
    let base = make_test_font(family, codepoints, is_color);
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

fn run_for_byte(layout: &crate::BrokenParagraph, byte: usize) -> (f32, f32) {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if run.text_range().contains(&byte) {
                return (run.font_size(), run.advance());
            }
        }
    }
    panic!("no glyph run covering byte {byte}");
}

#[test]
fn emoji_family_size_adjust_scales_draw_size_and_advance_without_changing_line_height() {
    let emoji_bytes = make_sized_test_font("Test Color Emoji", &['😀'], true, 1000);
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(true)
            .with_font(emoji_bytes)
            .families("Inter", "IBM Plex Mono")
            .emoji_family("Test Color Emoji")
            .system_fonts(false),
    );
    let style = TextStyle::new(15.0, 400.0);
    let text = "Hi 😀";
    let emoji_byte = text.find('😀').unwrap();

    for scale in [1.0_f32, 2.0_f32] {
        ts.clear_all_family_size_adjust();
        let base = ts.layout_rich(text, &[], style, scale, None);
        let base_m = base.get(0).unwrap().metrics();
        let (base_latin_sz, base_latin_adv) = run_for_byte(&base, 0);
        let (base_emoji_sz, base_emoji_adv) = run_for_byte(&base, emoji_byte);
        assert!((base_emoji_sz - 15.0 * scale).abs() < 1e-3, "got {base_emoji_sz}");
        assert!((base_emoji_adv - 15.0 * scale).abs() < 1e-3, "got {base_emoji_adv}");

        assert!(ts.set_family_size_adjust("Test Color Emoji", 1.2));
        assert!(!ts.set_family_size_adjust("  test color emoji ", 1.2));
        assert_eq!(ts.family_size_adjust("TEST COLOR EMOJI"), Some(1.2));

        let scaled = ts.layout_rich(text, &[], style, scale, None);
        let scaled_m = scaled.get(0).unwrap().metrics();
        let (latin_sz, latin_adv) = run_for_byte(&scaled, 0);
        let (emoji_sz, emoji_adv) = run_for_byte(&scaled, emoji_byte);

        assert!((latin_sz - base_latin_sz).abs() < 1e-3);
        assert!((latin_adv - base_latin_adv).abs() < 1e-3);
        assert!((emoji_sz - 18.0 * scale).abs() < 1e-3, "expected 18pt*{scale}, got {emoji_sz}");
        assert!(
            (emoji_adv - base_emoji_adv * 1.2).abs() < 1e-3,
            "expected {}, got {emoji_adv}",
            base_emoji_adv * 1.2
        );
        // Compare against the unadjusted emoji line: `make_test_font` inherits IBM Plex Mono's
        // taller `hhea` metrics than Inter, so the routed emoji span already shifts the unadjusted
        // 2x line box relative to plain "Hi".
        assert_eq!(scaled_m.line_height.to_bits(), base_m.line_height.to_bits());
        assert_eq!(scaled_m.ascent.to_bits(), base_m.ascent.to_bits());
        assert_eq!(scaled_m.descent.to_bits(), base_m.descent.to_bits());
        assert_eq!(scaled_m.baseline.to_bits(), base_m.baseline.to_bits());
    }

    // FontMetrics line-height mode also preserves the run's own unadjusted line box.
    ts.clear_all_family_size_adjust();
    let fm_base = ts.layout_input(
        &TextInput {
            line_height_mode: LineHeightMode::FontMetrics,
            ..TextInput::plain(text, &[], style)
        },
        1.0,
        None,
        Alignment::Start,
        Keep::Owned,
    );
    assert!(ts.set_family_size_adjust("Test Color Emoji", 1.2));
    let fm_scaled = ts.layout_input(
        &TextInput {
            line_height_mode: LineHeightMode::FontMetrics,
            ..TextInput::plain(text, &[], style)
        },
        1.0,
        None,
        Alignment::Start,
        Keep::Owned,
    );
    assert_eq!(
        fm_scaled.get(0).unwrap().metrics().line_height.to_bits(),
        fm_base.get(0).unwrap().metrics().line_height.to_bits(),
    );

    // Setting 1.0 (or invalid values) clears the adjustment cleanly.
    assert!(ts.set_family_size_adjust("Test Color Emoji", 1.0));
    assert_eq!(ts.family_size_adjust("Test Color Emoji"), None);
    assert!(!ts.set_family_size_adjust("Test Color Emoji", f32::NAN));
    assert!(!ts.set_family_size_adjust("Test Color Emoji", 0.0));
    assert!(!ts.set_family_size_adjust("Test Color Emoji", -1.5));
    let restored = ts.layout_rich(text, &[], style, 1.0, None);
    let (restored_sz, restored_adv) = run_for_byte(&restored, emoji_byte);
    assert!((restored_sz - 15.0).abs() < 1e-3);
    assert!((restored_adv - 15.0).abs() < 1e-3);
}

#[test]
fn primary_ascii_family_size_adjust_bypasses_unscaled_fast_path() {
    let latin = make_sized_test_font("AdjustSans", &['A', 'B', 'C', ' '], false, 600);
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .with_font(latin)
            .families("AdjustSans", "AdjustSans")
            .family_size_adjust("AdjustSans", 1.25)
            .system_fonts(false),
    );
    let style = TextStyle::new(16.0, 400.0);
    let scaled = ts.layout_rich("ABC", &[], style, 1.0, None);
    let (sz, adv) = run_for_byte(&scaled, 0);
    assert!((sz - 20.0).abs() < 1e-3, "expected 20.0, got {sz}");
    // 3 glyphs * (600 / 1000) * 16.0 * 1.25 = 36.0
    assert!((adv - 36.0).abs() < 1e-3, "expected 36.0, got {adv}");
    let scaled_lh = scaled.get(0).unwrap().metrics().line_height;

    assert!(ts.clear_family_size_adjust("AdjustSans"));
    let plain = ts.layout_rich("ABC", &[], style, 1.0, None);
    let (plain_sz, plain_adv) = run_for_byte(&plain, 0);
    assert!((plain_sz - 16.0).abs() < 1e-3);
    assert!((plain_adv - 28.8).abs() < 1e-3);
    assert_eq!(scaled_lh.to_bits(), plain.get(0).unwrap().metrics().line_height.to_bits());
}

#[test]
fn thread_local_family_size_adjust_advances_font_epoch() {
    let _guard = crate::with_families("Inter", "IBM Plex Mono");
    clear_family_size_adjust();
    let e0 = font_epoch();
    set_family_size_adjust("Inter", 1.15);
    let e1 = font_epoch();
    assert_ne!(e0, e1, "set_family_size_adjust must advance font_epoch");
    clear_family_size_adjust();
    assert_ne!(font_epoch(), e1, "clear_family_size_adjust must advance font_epoch");
}
