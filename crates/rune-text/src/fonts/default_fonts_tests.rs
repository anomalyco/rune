use crate::*;
use parley::PositionedLayoutItem;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};

const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
const NATIVE: [&[u8]; 3] = [
    include_bytes!("../../../rune/assets/Inter-Regular.ttf"),
    include_bytes!("../../../rune/assets/Inter-Medium.ttf"),
    include_bytes!("../../../rune/assets/Inter-SemiBold.ttf"),
];
const WEB: [&[u8]; 3] = [
    include_bytes!("../../../rune/assets/web/Inter-Regular.ttf"),
    include_bytes!("../../../rune/assets/web/Inter-Medium.ttf"),
    include_bytes!("../../../rune/assets/web/Inter-SemiBold.ttf"),
];

#[derive(Debug, PartialEq)]
struct RecordPen(Vec<(u8, Vec<u32>)>);

impl OutlinePen for RecordPen {
    fn move_to(&mut self, x: f32, y: f32) { self.0.push((0, vec![x.to_bits(), y.to_bits()])); }
    fn line_to(&mut self, x: f32, y: f32) { self.0.push((1, vec![x.to_bits(), y.to_bits()])); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.push((2, vec![cx0.to_bits(), cy0.to_bits(), x.to_bits(), y.to_bits()]));
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        self.0.push((3, vec![c0x.to_bits(), c0y.to_bits(), c1x.to_bits(), c1y.to_bits(), x.to_bits(), y.to_bits()]));
    }
    fn close(&mut self) { self.0.push((4, Vec::new())); }
}

/// The web copies drop only what Rune's own rasterizer never reads (TrueType hinting and glyph
/// names): every glyph's outline and advance, the character map and the metrics match.
#[test]
fn web_fonts_keep_every_outline_advance_and_mapping() {
    let unscaled = Size::unscaled();
    let loc = LocationRef::default();
    for (native, web) in NATIVE.iter().zip(WEB) {
        let (a, b) = (FontRef::from_index(native, 0).unwrap(), FontRef::from_index(web, 0).unwrap());
        assert!(web.len() < native.len() * 3 / 4, "web copy should be smaller: {} vs {}", web.len(), native.len());
        for t in [b"fpgm", b"prep", b"cvt "] {
            assert!(b.table_data(Tag::new(t)).is_none(), "web copy still has hinting table {}", String::from_utf8_lossy(t));
        }
        assert_eq!(a.metrics(unscaled, loc), b.metrics(unscaled, loc));
        let count = a.metrics(unscaled, loc).glyph_count;
        assert_eq!(count, b.metrics(unscaled, loc).glyph_count);
        for c in (0..=0x10FFFFu32).filter_map(char::from_u32) {
            assert_eq!(a.charmap().map(c), b.charmap().map(c), "cmap differs at {c:?}");
        }
        let (ma, mb) = (a.glyph_metrics(unscaled, loc), b.glyph_metrics(unscaled, loc));
        let (oa, ob) = (a.outline_glyphs(), b.outline_glyphs());
        let draw = |coll: &skrifa::outline::OutlineGlyphCollection<'_>, g: GlyphId| {
            coll.get(g).map(|og| {
                let mut pen = RecordPen(Vec::new());
                og.draw(DrawSettings::unhinted(unscaled, loc), &mut pen).unwrap();
                pen
            })
        };
        for g in 0..count {
            let gid = GlyphId::new(g as u32);
            assert_eq!(ma.advance_width(gid), mb.advance_width(gid), "advance differs for glyph {g}");
            assert_eq!(draw(&oa, gid), draw(&ob, gid), "outline differs for glyph {g}");
        }
    }
}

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
                        if let PositionedLayoutItem::GlyphRun(run) = item {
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

#[test]
fn canonical_bundled_inter_registers_all_three_weights_without_scanning_name_aliases() {
    use parley::fontique::{Blob, Collection, CollectionOptions, FontWeight};
    use std::sync::Arc;

    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    let mut aliases = crate::fonts::aliases::FamilyAliases::default();
    let (registered, _) = crate::fonts::default_fonts::register_boot_fonts(&mut collection, &mut aliases, &[]);
    assert!(!registered.is_empty(), "bundled Inter must register at least one family id");
    assert_eq!(aliases.len(), 0, "canonical Inter registration must skip OpenType name-table alias scans");

    let inter_id = collection.family_id(crate::fonts::default_fonts::BUNDLED_INTER_FAMILY).expect("Inter family");
    let weights: Vec<f32> = collection
        .family(inter_id)
        .expect("Inter family data")
        .fonts()
        .iter()
        .map(|f| f.weight().value())
        .collect();
    for expected in crate::fonts::default_fonts::BUNDLED_INTER_WEIGHTS {
        assert!(weights.contains(&expected), "expected bundled Inter weight {expected} in {weights:?}");
    }

    // O(1) FaceWeights override works identically via register_canonical_blob_with.
    let mut custom = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    let overrides = [FaceWeights { family: "Inter", weight: 500.0, range: (450.0, 550.0) }];
    let blob = Blob::new(Arc::new(NATIVE[1]));
    let ids = crate::fonts::face_weights::register_canonical_blob_with(
        &mut custom,
        blob,
        "Inter",
        500.0,
        &overrides,
    );
    assert_eq!(ids.len(), 1);
    let custom_weights: Vec<FontWeight> = custom
        .family(ids[0])
        .expect("custom Inter")
        .fonts()
        .iter()
        .map(|f| f.weight())
        .collect();
    assert_eq!(custom_weights, vec![FontWeight::new(550.0)]);
}
