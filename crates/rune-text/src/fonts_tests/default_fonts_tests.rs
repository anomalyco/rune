use crate::*;
use crate::PositionedItem;

const PLEX: &[u8] = include_bytes!("../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
const NATIVE: [&[u8]; 3] = [
    include_bytes!("../../../rune-text-fonts/assets/Inter-Regular.ttf"),
    include_bytes!("../../../rune-text-fonts/assets/Inter-Medium.ttf"),
    include_bytes!("../../../rune-text-fonts/assets/Inter-SemiBold.ttf"),
];
const WEB: [&[u8]; 3] = [
    include_bytes!("../../../rune-text-fonts/assets/web/Inter-Regular.ttf"),
    include_bytes!("../../../rune-text-fonts/assets/web/Inter-Medium.ttf"),
    include_bytes!("../../../rune-text-fonts/assets/web/Inter-SemiBold.ttf"),
];

/// Shaping (ligatures, kerning, weights, mono) gives the same glyphs at the same positions.
#[test]
fn web_fonts_shape_like_the_native_ones() {
    let shaped = |fonts: &[&'static [u8]]| {
        let mut ts = TextSystem::new(fonts, ("Inter", "IBM Plex Mono"));
        let mut out = Vec::new();
        for text in ["Rune → office “quotes” fi ffl AVAWAY 1/2 ½ €100", "Ýüñçø Ωμέγα Привет", "fn main() { let x = a != b; } // -> =>"] {
            for style in [TextStyle::new(13.0, 400.0), TextStyle::new(15.0, 500.0), TextStyle::new(24.0, 600.0), TextStyle::new(13.0, 400.0).mono()] {
                let layout = ts.layout_rich(text, &[], style, 2.0, None);
                for line in layout.lines() {
                    for item in line.items() {
                        if let PositionedItem::GlyphRun(run) = item {
                            out.extend(run.glyphs().map(|g| (g.id, g.x.to_bits(), g.advance.to_bits())));
                        }
                    }
                }
            }
        }
        out
    };
    let (native, web) = (shaped(&[NATIVE[0], NATIVE[1], NATIVE[2], PLEX]), shaped(&[WEB[0], WEB[1], WEB[2], PLEX]));
    assert!(native.len() > 300);
    assert_eq!(native, web);
}

/// Off macOS, `TextSystem::default()` uses the unhinted bundled Inter faces so `WindfoilChromium`
/// draws Inter's design outlines at small sizes (instead of running TrueType bytecode that
/// stretches 13 ppem lowercase glyphs from ~7.1 px to 8 px and `'H'` from ~9.5 px to 11 px).
#[cfg(all(not(target_os = "macos"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn bundled_inter_draws_unhinted_design_outlines_off_macos() {
    use rune_font::{FontRef, Tag};

    for i in 0..3 {
        let blob = crate::fonts::default_fonts::native_inter_blob(i);
        let font = FontRef::from_index(blob.as_ref(), 0).expect("bundled Inter face");
        assert!(!font.has_hinting(), "bundled Inter face {i} must not carry TrueType hints");
        for tag in [b"fpgm", b"prep", b"cvt "] {
            assert!(
                font.table_data(Tag::new(*tag)).is_none(),
                "bundled Inter face {i} must omit {}",
                String::from_utf8_lossy(tag),
            );
        }
    }

    let sample = "Open presentation, version history, close";
    let render = |mut ts: TextSystem| {
        ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
        ts.set_glyph_inks(rune_core::color::Color::BLACK, &[]);
        let mut out = Vec::new();
        for weight in [400.0, 500.0, 600.0] {
            let style = TextStyle::new(13.0, weight);
            let layout = ts.layout_rich(sample, &[], style, 1.0, None);
            let mut quads = Vec::new();
            ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
            out.extend(quads.into_iter().map(|q| q.rect.map(f32::to_bits)));
        }
        out
    };

    let default_rects = render(TextSystem::default());
    let web_rects = render(TextSystem::new(&[WEB[0], WEB[1], WEB[2], PLEX], ("Inter", "IBM Plex Mono")));
    assert!(!default_rects.is_empty());
    assert_eq!(default_rects, web_rects, "default bundled Inter must match unhinted web Inter at 13 px");
}
