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
