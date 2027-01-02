#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_font::{
    BitmapFormat, Direction, F2Dot14, FontRef, GlyphId, GlyphScratch, HintInstance, HintMode,
    OutlineSink, ShapeBuffer, ShapePlan, Tag, face_count, outline_glyph_hinted,
    select_bitmap_glyph,
};

struct NullSink;

impl OutlineSink for NullSink {
    fn move_to(&mut self, _x: f32, _y: f32) {}
    fn line_to(&mut self, _x: f32, _y: f32) {}
    fn quad_to(&mut self, _cx: f32, _cy: f32, _x: f32, _y: f32) {}
    fn curve_to(&mut self, _c1x: f32, _c1y: f32, _c2x: f32, _c2y: f32, _x: f32, _y: f32) {}
    fn close(&mut self) {}
}

fn exercise_face(font: &FontRef<'_>, scratch: &mut GlyphScratch, shape_buf: &mut ShapeBuffer) {
    let coords: &[F2Dot14] = &[F2Dot14::ZERO, F2Dot14(8192)];

    let _ = font.head();
    let _ = font.hhea();
    let _ = font.vhea();
    let _ = font.maxp();
    let _ = font.os2();
    let _ = font.post();
    let _ = font.hmtx();
    let _ = font.vmtx();
    let _ = font.gasp();
    let _ = font.cff();
    let _ = font.cff2();
    let _ = font.gdef();
    let _ = font.gsub();
    let _ = font.gpos();
    let _ = font.cpal();
    let _ = font.colr();
    let _ = font.sbix();
    let _ = font.color_bitmaps();
    let _ = font.embedded_bitmaps();
    let _ = font.svg();
    let _ = font.fvar();
    let _ = font.avar();
    let _ = font.hvar();
    let _ = font.vvar();
    let _ = font.mvar();
    let _ = font.stat();
    let _ = font.gvar();
    let _ = font.kern();
    let _ = font.gpos_kern();
    let _ = font.scaled_metrics(Some(16.0), &[]);
    let _ = font.build_ascii_cache();
    let _ = font.build_latin_kern();

    if let Ok(name) = font.name() {
        let _ = name.family_name();
        let _ = name.subfamily_name();
        let _ = name.full_name();
        let _ = name.postscript_name();
    }

    let mut sink = NullSink;
    let hint = HintInstance::new(font, 16.0, &[], HintMode::Vertical).ok();

    if let Ok(cmap) = font.cmap() {
        for ch in [' ', 'A', 'f', 'i', '0', 'é', '中', '😀'] {
            if let Some(gid) = cmap.map(ch) {
                let _ = font.outline_glyph(gid, &[], scratch, &mut sink);
                let _ = font.outline_glyph(gid, coords, scratch, &mut sink);
                if let Some(inst) = &hint {
                    let _ = outline_glyph_hinted(font, inst, gid, scratch, &mut sink);
                }
            }
        }
        let _ = cmap.map_variant('☺', '\u{FE0F}');
    }

    for raw in 0..8u16 {
        let gid = GlyphId(raw);
        let _ = font.outline_glyph(gid, &[], scratch, &mut sink);
        if let Some(inst) = &hint {
            let _ = outline_glyph_hinted(font, inst, gid, scratch, &mut sink);
        }
        for fmt in [BitmapFormat::Sbix, BitmapFormat::Cbdt, BitmapFormat::Ebdt] {
            let _ = select_bitmap_glyph(font, fmt, Some(16.0), gid);
        }
    }

    if let Ok(plan) = ShapePlan::new(font, Tag::new(*b"latn"), None, Direction::Ltr, &[], &[]) {
        let _ = font.shape("AVfi 0123", &plan, &[], shape_buf);
    }
}

fuzz_target!(|data: &[u8]| {
    let count = face_count(data).unwrap_or(0).clamp(1, 4);
    let mut scratch = GlyphScratch::new();
    let mut shape_buf = ShapeBuffer::new();
    for index in 0..count {
        if let Ok(font) = FontRef::from_index(data, index) {
            exercise_face(&font, &mut scratch, &mut shape_buf);
        }
    }
});
