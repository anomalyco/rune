use rune_font::{
    Cmap, F2Dot14, Fixed, FontRef, GlyphId, GlyphScratch, OutlineSink, SFNT_TRUETYPE,
    ShapedGlyph, face_count, tags,
};

#[derive(Debug, PartialEq)]
enum Cmd {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Curve(f32, f32, f32, f32, f32, f32),
    Close,
}

#[derive(Default)]
struct RecordingSink {
    cmds: Vec<Cmd>,
}

impl RecordingSink {
    fn clear(&mut self) {
        self.cmds.clear();
    }

    fn moves(&self) -> usize {
        self.cmds.iter().filter(|c| matches!(c, Cmd::Move(..))).count()
    }

    fn closes(&self) -> usize {
        self.cmds.iter().filter(|c| matches!(c, Cmd::Close)).count()
    }

    fn all_finite(&self) -> bool {
        self.cmds.iter().all(|c| match *c {
            Cmd::Move(x, y) | Cmd::Line(x, y) => x.is_finite() && y.is_finite(),
            Cmd::Quad(cx, cy, x, y) => {
                cx.is_finite() && cy.is_finite() && x.is_finite() && y.is_finite()
            }
            Cmd::Curve(a, b, c, d, x, y) => {
                a.is_finite()
                    && b.is_finite()
                    && c.is_finite()
                    && d.is_finite()
                    && x.is_finite()
                    && y.is_finite()
            }
            Cmd::Close => true,
        })
    }
}

impl OutlineSink for RecordingSink {
    fn move_to(&mut self, x: f32, y: f32) {
        self.cmds.push(Cmd::Move(x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.cmds.push(Cmd::Line(x, y));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.cmds.push(Cmd::Quad(cx, cy, x, y));
    }
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.cmds.push(Cmd::Curve(c1x, c1y, c2x, c2y, x, y));
    }
    fn close(&mut self) {
        self.cmds.push(Cmd::Close);
    }
}

fn load_deflated(rel: &str) -> Vec<u8> {
    let path = format!("{}/../{rel}", env!("CARGO_MANIFEST_DIR"));
    let compressed = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    rune_deflate::decompress_raw(&compressed).unwrap_or_else(|e| panic!("inflate {path}: {e}"))
}

fn load_raw(rel: &str) -> Vec<u8> {
    let path = format!("{}/../../{rel}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

// --- Real-font tests (Inter, IBM Plex Mono, InterVariable, Geist) ---

#[test]
fn real_inter_deflated_faces() {
    let cases = [
        ("rune-text-fonts/assets/Inter-Regular.ttf.deflate", "Inter", "Regular", "Inter-Regular", None, None, 400u16),
        ("rune-text-fonts/assets/Inter-Medium.ttf.deflate", "Inter Medium", "Regular", "Inter-Medium", Some("Inter"), Some("Medium"), 500u16),
        ("rune-text-fonts/assets/Inter-SemiBold.ttf.deflate", "Inter SemiBold", "Regular", "Inter-SemiBold", Some("Inter"), Some("SemiBold"), 600u16),
    ];
    let mut scratch = GlyphScratch::new();
    let mut sink = RecordingSink::default();

    for (rel, fam, sub, ps, tfam, tsub, weight) in cases {
        let data = load_deflated(rel);
        assert_eq!(face_count(&data).unwrap(), 1);
        let font = FontRef::from_data(&data).unwrap();
        assert_eq!(font.sfnt_version(), SFNT_TRUETYPE);
        assert!(font.num_tables() >= 10);

        let head = font.head().unwrap();
        assert_eq!(head.units_per_em, 2048);
        assert!(head.is_long_loca());
        assert!(head.x_max > head.x_min && head.y_max > head.y_min);

        let hhea = font.hhea().unwrap();
        assert_eq!(hhea.ascender, 1984);
        assert_eq!(hhea.descender, -494);
        assert_eq!(hhea.line_gap, 0);
        assert!(hhea.number_of_h_metrics > 0);

        let maxp = font.maxp().unwrap();
        assert_eq!(maxp.num_glyphs, 2937);

        let os2 = font.os2().unwrap();
        assert_eq!(os2.version, 4);
        assert_eq!(os2.weight_class, weight);
        assert_eq!(os2.s_typo_ascender, 1984);
        assert_eq!(os2.s_typo_descender, -494);
        assert_eq!(os2.us_win_ascent, 1984);
        assert_eq!(os2.us_win_descent, 494);
        assert_eq!(os2.sx_height, Some(1118));
        assert_eq!(os2.s_cap_height, Some(1490));
        assert!(os2.use_typo_metrics());

        let post = font.post().unwrap();
        assert!(!post.is_fixed_pitch);
        assert_eq!(post.italic_angle, Fixed::ZERO);

        let name = font.name().unwrap();
        assert_eq!(name.family_name().as_deref(), Some(fam));
        assert_eq!(name.subfamily_name().as_deref(), Some(sub));
        assert_eq!(name.postscript_name().as_deref(), Some(ps));
        assert!(name.full_name().is_some());
        assert_eq!(name.typo_family_name().as_deref(), tfam);
        assert_eq!(name.typo_subfamily_name().as_deref(), tsub);

        // Outline every single glyph in the face without error or unbalanced contours.
        for raw_gid in 0..maxp.num_glyphs {
            sink.clear();
            let metrics = font
                .outline_glyph(GlyphId(raw_gid), &[], &mut scratch, &mut sink)
                .unwrap_or_else(|e| panic!("{rel} gid {raw_gid}: {e}"));
            assert_eq!(sink.moves(), sink.closes(), "{rel} gid {raw_gid}");
            assert!(sink.all_finite(), "{rel} gid {raw_gid}");
            assert!(metrics.advance_width.is_finite());
        }
    }
}

#[test]
fn real_inter_regular_cmap_outlines_and_kerning() {
    let data = load_deflated("rune-text-fonts/assets/Inter-Regular.ttf.deflate");
    let font = FontRef::from_data(&data).unwrap();
    let cmap = font.cmap().unwrap();
    let hmtx = font.hmtx().unwrap();
    let maxp = font.maxp().unwrap();

    // ASCII, accented Latin, and non-BMP format 12 mappings.
    let gid_a = cmap.map('A').unwrap();
    let gid_g = cmap.map('g').unwrap();
    let gid_e = cmap.map('e').unwrap();
    let gid_ea = cmap.map('é').unwrap();
    let gid_sp = cmap.map(' ').unwrap();
    assert_eq!(cmap.map('\u{1F12F}'), Some(GlyphId(1551)));
    assert_eq!(cmap.map('\u{1F130}'), Some(GlyphId(1964)));
    assert_eq!(hmtx.advance(GlyphId(maxp.num_glyphs)), None);
    for ch in "Ageéñü0123456789 ".chars() {
        let g = cmap.map(ch).unwrap();
        assert_ne!(g, GlyphId::NOTDEF, "missing glyph for {ch:?}");
        assert!(hmtx.advance(g).unwrap() > 0);
    }

    // Format 4 subtable matches primary Format 12 across printable ASCII + Latin-1.
    let fmt4 = cmap
        .records()
        .find_map(|r| {
            let sub = cmap.subtable_data(&r)?;
            (u16::from_be_bytes([sub[0], sub[1]]) == 4).then_some(sub)
        })
        .unwrap();
    for cp in 0x20u32..=0xFF {
        if let Some(ch) = char::from_u32(cp) {
            assert_eq!(Cmap::map_subtable(fmt4, cp), cmap.map(ch), "U+{cp:04X}");
        }
    }

    // Specific outlines: A, g, e, é (composite), 0..=9, space.
    let mut scratch = GlyphScratch::new();
    let mut sink = RecordingSink::default();
    let m_a = font.outline_glyph(gid_a, &[], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.moves(), 2);
    assert!(m_a.bbox.unwrap().y_max > 1400.0);

    sink.clear();
    let m_g = font.outline_glyph(gid_g, &[], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.moves(), 2);
    assert!(m_g.bbox.unwrap().y_min < -200.0);

    sink.clear();
    let m_e = font.outline_glyph(gid_e, &[], &mut scratch, &mut sink).unwrap();
    let e_contours = sink.moves();
    assert_eq!(e_contours, 2);

    sink.clear();
    let m_ea = font.outline_glyph(gid_ea, &[], &mut scratch, &mut sink).unwrap();
    assert!(sink.moves() > e_contours, "composite 'é' should include accent contour");
    assert!(m_ea.bbox.unwrap().y_max > m_e.bbox.unwrap().y_max);

    sink.clear();
    let m_sp = font.outline_glyph(gid_sp, &[], &mut scratch, &mut sink).unwrap();
    assert!(sink.cmds.is_empty());
    assert!(m_sp.bbox.is_none());
    assert!(m_sp.advance_width > 0.0);

    for d in '0'..='9' {
        sink.clear();
        let g = cmap.map(d).unwrap();
        let m = font.outline_glyph(g, &[], &mut scratch, &mut sink).unwrap();
        assert!(sink.moves() >= 1 && m.bbox.is_some());
    }

    // Scaled outline agrees with unscaled.
    let scale = 16.0 / 2048.0;
    sink.clear();
    let m_a_scaled = font
        .outline_glyph_scaled(gid_a, &[], scale, &mut scratch, &mut sink)
        .unwrap();
    assert!(approx(m_a_scaled.advance_width, m_a.advance_width * scale));
    assert!(approx(
        m_a_scaled.bbox.unwrap().y_max,
        m_a.bbox.unwrap().y_max * scale
    ));

    // Tier-0 ASCII cache and kerning (from GPOS ExtensionPos lookup 1).
    let cache = font.build_ascii_cache().unwrap();
    assert!(cache.has_kerning());
    assert_eq!(cache.kern(b'A', b'V'), -140);
    assert_eq!(cache.kern(b'T', b'o'), -160);
    assert_eq!(cache.kern(b'W', b'a'), -104);
    assert_eq!(cache.kern(b'f', b'f'), -80);
    assert_eq!(cache.kern(b'L', b'T'), -197);

    let mut shaped = Vec::with_capacity(32);
    assert!(cache.shape_ascii_fast(b"AVToWaff", scale, &mut shaped));
    assert_eq!(shaped.len(), 8);
    assert_eq!(shaped[0].gid, gid_a);
    assert_eq!(shaped[0].cluster, 0);
    let expected_a = (cache.advance[b'A' as usize] as i32 - 140) as f32 * scale;
    assert!(approx(shaped[0].x_advance, expected_a));
    let sum: f32 = shaped.iter().map(|g| g.x_advance).sum();
    assert!(approx(sum, cache.measure_ascii(b"AVToWaff", scale).unwrap()));

    let mut stack = [ShapedGlyph::default(); 8];
    assert_eq!(cache.shape_ascii_into(b"AVToWaff", scale, &mut stack), Some(8));
    assert_eq!(stack[..], shaped[..]);
    assert_eq!(cache.shape_ascii_into(b"AVToWaff", scale, &mut stack[..4]), None);

    // Non-ASCII leaves `shaped` untouched and returns false.
    let snapshot = shaped.clone();
    assert!(!cache.shape_ascii_fast("café".as_bytes(), scale, &mut shaped));
    assert_eq!(shaped, snapshot);
    assert_eq!(cache.measure_ascii("café".as_bytes(), scale), None);

    // Latin-1 sparse kerning matches ASCII and covers accented pairs.
    let latin = font.build_latin_kern().unwrap();
    assert!(!latin.is_empty());
    assert_eq!(latin.kern(b'A', b'V'), -140);
    assert_eq!(latin.kern(b'T', 0xF6), -104); // 'T' + 'ö' (PairPos Fmt 1 exception over Fmt 2)
}

#[test]
fn real_ibm_plex_mono_short_loca_fmt6_and_unkerned() {
    let data = load_raw("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
    let font = FontRef::from_data(&data).unwrap();
    assert!(!font.head().unwrap().is_long_loca());
    assert!(font.post().unwrap().is_fixed_pitch);

    let cmap = font.cmap().unwrap();
    let fmt6 = cmap
        .records()
        .find_map(|r| {
            let sub = cmap.subtable_data(&r)?;
            (u16::from_be_bytes([sub[0], sub[1]]) == 6).then_some(sub)
        })
        .unwrap();
    assert_eq!(Cmap::map_subtable(fmt6, b'M' as u32), cmap.map('M'));

    let cache = font.build_ascii_cache().unwrap();
    assert!(!cache.has_kerning());
    assert_eq!(cache.kern(b'A', b'V'), 0);
    let mut out = Vec::new();
    assert!(cache.shape_ascii_fast(b"fn main()", 1.0, &mut out));
    assert_eq!(out.len(), 9);
    assert!(out.iter().all(|g| g.x_advance == out[0].x_advance));

    let mut scratch = GlyphScratch::new();
    let mut sink = RecordingSink::default();
    for raw_gid in 0..font.maxp().unwrap().num_glyphs {
        sink.clear();
        font.outline_glyph(GlyphId(raw_gid), &[], &mut scratch, &mut sink).unwrap();
        assert_eq!(sink.moves(), sink.closes());
        assert!(sink.all_finite());
    }
}

#[test]
fn real_variable_fonts_inter_and_geist() {
    let ivar = load_raw("themes/opencode/assets/fonts/InterVariable.ttf");
    let font = FontRef::from_data(&ivar).unwrap();
    let fvar = font.fvar().unwrap().unwrap();
    assert_eq!(fvar.axis_count(), 2);
    assert!(font.avar().unwrap().is_some());
    assert!(font.hvar().unwrap().is_some());
    assert!(font.gvar().unwrap().is_some());
    assert!(fvar.instance_count() > 0);
    assert!(fvar.instance(0).unwrap().coordinate(0).is_some());

    let mut c400 = Vec::new();
    let mut c700 = Vec::new();
    let mut c900 = Vec::new();
    font.normalize_coords(&[(tags::WGHT, 400.0)], &mut c400).unwrap();
    font.normalize_coords(&[(tags::WGHT, 700.0), (tags::OPSZ, 24.0)], &mut c700).unwrap();
    font.normalize_coords(&[(tags::WGHT, 9999.0)], &mut c900).unwrap();
    assert_eq!(c400, [F2Dot14::ZERO, F2Dot14::ZERO]);
    assert!(c700[0].to_f32() > 0.0 && c700[1].to_f32() > 0.0);
    assert_eq!(c900[1], F2Dot14::ONE);

    let cmap = font.cmap().unwrap();
    let gid_h = cmap.map('H').unwrap();
    let gid_m = cmap.map('M').unwrap();
    let mut scratch = GlyphScratch::new();
    let mut s_def = RecordingSink::default();
    let mut s_bold = RecordingSink::default();
    let mut s_black = RecordingSink::default();
    let m_def = font.outline_glyph(gid_h, &c400, &mut scratch, &mut s_def).unwrap();
    let m_bold = font.outline_glyph(gid_h, &c700, &mut scratch, &mut s_bold).unwrap();
    let m_black_h = font.outline_glyph(gid_h, &c900, &mut scratch, &mut s_black).unwrap();
    let m_black_m = font.outline_glyph(gid_m, &c900, &mut scratch, &mut s_black).unwrap();
    assert_ne!(s_def.cmds, s_bold.cmds);
    // At default opsz=14, HVAR widens H (1522 -> 1536) and M (1850 -> 1958) at wght=900;
    // shifting opsz=24 (Display) tightens H below the opsz=14 default.
    assert!(approx(m_def.advance_width, 1522.0));
    assert!(approx(m_black_h.advance_width, 1536.0));
    assert!(approx(m_black_m.advance_width, 1958.0));
    assert!(m_bold.advance_width < m_def.advance_width);

    let cache_bold = font.build_ascii_cache_at(&c700).unwrap();
    assert!((cache_bold.advance[b'H' as usize] as f32 - m_bold.advance_width).abs() <= 1.0);

    for raw_gid in 0..font.maxp().unwrap().num_glyphs {
        s_bold.clear();
        font.outline_glyph(GlyphId(raw_gid), &c700, &mut scratch, &mut s_bold)
            .unwrap_or_else(|e| panic!("InterVariable gid {raw_gid}: {e}"));
        assert_eq!(s_bold.moves(), s_bold.closes());
        assert!(s_bold.all_finite());
    }

    // Geist uses 16-bit gvar offsets (flags = 0).
    let geist_data = load_raw("www/public/fonts/geist.ttf");
    let geist = FontRef::from_data(&geist_data).unwrap();
    let mut g_coords = Vec::new();
    geist.normalize_coords(&[(tags::WGHT, 700.0)], &mut g_coords).unwrap();
    for raw_gid in 0..geist.maxp().unwrap().num_glyphs {
        s_bold.clear();
        geist.outline_glyph(GlyphId(raw_gid), &g_coords, &mut scratch, &mut s_bold)
            .unwrap_or_else(|e| panic!("geist gid {raw_gid}: {e}"));
        assert_eq!(s_bold.moves(), s_bold.closes());
        assert!(s_bold.all_finite());
    }
}
