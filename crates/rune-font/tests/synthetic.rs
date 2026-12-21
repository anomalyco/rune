use rune_font::{
    AsciiCache, Cmap, F2Dot14, FontError, FontRef, GlyphId, GlyphScratch, GposKern, Kern,
    LatinKern, MAX_COMPOSITE_DEPTH, Name, Os2, OutlineSink, SFNT_OPENTYPE, SFNT_TRUE,
    SFNT_TRUETYPE, Tag, VariationGlyph, face_count, name_id, tags,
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

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

// --- Minimal big-endian SFNT / table builder helpers ---

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_u24(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8]);
}
fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn build_sfnt(version: u32, mut tables: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    tables.sort_unstable_by_key(|(t, _)| t.to_u32());
    let n = tables.len() as u16;
    let mut out = Vec::new();
    push_u32(&mut out, version);
    push_u16(&mut out, n);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(&tag.to_bytes());
        push_u32(&mut out, 0);
        push_u32(&mut out, offset as u32);
        push_u32(&mut out, data.len() as u32);
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    out
}

fn build_head(upem: u16, long_loca: bool) -> Vec<u8> {
    let mut b = vec![0u8; 54];
    b[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    b[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    b[18..20].copy_from_slice(&upem.to_be_bytes());
    b[36..38].copy_from_slice(&0i16.to_be_bytes());
    b[38..40].copy_from_slice(&(-200i16).to_be_bytes());
    b[40..42].copy_from_slice(&1000i16.to_be_bytes());
    b[42..44].copy_from_slice(&800i16.to_be_bytes());
    b[50..52].copy_from_slice(&(if long_loca { 1i16 } else { 0i16 }).to_be_bytes());
    b
}

fn build_hhea(num_h_metrics: u16) -> Vec<u8> {
    let mut b = vec![0u8; 36];
    b[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    b[4..6].copy_from_slice(&800i16.to_be_bytes());
    b[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    b[18..20].copy_from_slice(&1i16.to_be_bytes());
    b[34..36].copy_from_slice(&num_h_metrics.to_be_bytes());
    b
}

fn build_maxp(num_glyphs: u16) -> Vec<u8> {
    let mut b = vec![0u8; 32];
    b[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    b[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
    b
}

fn build_hmtx(metrics: &[(u16, i16)]) -> Vec<u8> {
    let mut b = Vec::new();
    for &(adv, lsb) in metrics {
        push_u16(&mut b, adv);
        push_i16(&mut b, lsb);
    }
    b
}

fn build_simple_glyph(contours: &[Vec<(i16, i16, bool)>]) -> Vec<u8> {
    let mut b = Vec::new();
    let mut all = Vec::new();
    let mut ends = Vec::new();
    for c in contours {
        all.extend_from_slice(c);
        ends.push((all.len() - 1) as u16);
    }
    let xmin = all.iter().map(|p| p.0).min().unwrap_or(0);
    let ymin = all.iter().map(|p| p.1).min().unwrap_or(0);
    let xmax = all.iter().map(|p| p.0).max().unwrap_or(0);
    let ymax = all.iter().map(|p| p.1).max().unwrap_or(0);
    push_i16(&mut b, contours.len() as i16);
    push_i16(&mut b, xmin);
    push_i16(&mut b, ymin);
    push_i16(&mut b, xmax);
    push_i16(&mut b, ymax);
    for e in ends {
        push_u16(&mut b, e);
    }
    push_u16(&mut b, 0); // instructionLength
    for p in &all {
        b.push(if p.2 { 0x01 } else { 0x00 });
    }
    let mut px = 0i16;
    for p in &all {
        push_i16(&mut b, p.0 - px);
        px = p.0;
    }
    let mut py = 0i16;
    for p in &all {
        push_i16(&mut b, p.1 - py);
        py = p.1;
    }
    b
}

fn build_loca_glyf_long(glyphs: &[Vec<u8>]) -> (Vec<u8>, Vec<u8>) {
    let mut loca = Vec::new();
    let mut glyf = Vec::new();
    for g in glyphs {
        push_u32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
    }
    push_u32(&mut loca, glyf.len() as u32);
    (loca, glyf)
}

fn build_cmap_fmt4_single(ch: u16, gid: u16) -> Vec<u8> {
    let mut sub = Vec::new();
    push_u16(&mut sub, 4);
    push_u16(&mut sub, 32);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 4); // segCountX2 = 2 * 2
    push_u16(&mut sub, 2);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 2);
    push_u16(&mut sub, ch);
    push_u16(&mut sub, 0xFFFF);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, ch);
    push_u16(&mut sub, 0xFFFF);
    push_i16(&mut sub, gid.wrapping_sub(ch) as i16);
    push_i16(&mut sub, 1);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 0);
    let mut cmap = Vec::new();
    push_u16(&mut cmap, 0);
    push_u16(&mut cmap, 1);
    push_u16(&mut cmap, 3);
    push_u16(&mut cmap, 1);
    push_u32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);
    cmap
}

// --- Synthetic variable font (fvar + avar + gvar + IUP + phantom points, no HVAR) ---

#[test]
fn synthetic_variable_font_avar_iup_and_phantoms() {
    // Glyph 0: empty. Glyph 1: 4-point contour (0,0), (100,0), (200,0), (200,100) +
    // second 2-point contour (50,50), (150,50) to test single-touched uniform shift.
    let g1 = build_simple_glyph(&[
        vec![(0, 0, true), (100, 0, true), (200, 0, true), (200, 100, true)],
        vec![(50, 50, true), (150, 50, true)],
    ]);
    let (loca, glyf) = build_loca_glyf_long(&[vec![], g1]);

    // fvar: 1 axis wght 100..900 default 400.
    let mut fvar = Vec::new();
    push_u16(&mut fvar, 1);
    push_u16(&mut fvar, 0);
    push_u16(&mut fvar, 16);
    push_u16(&mut fvar, 2);
    push_u16(&mut fvar, 1);
    push_u16(&mut fvar, 20);
    push_u16(&mut fvar, 0);
    push_u16(&mut fvar, 8);
    fvar.extend_from_slice(b"wght");
    push_i32(&mut fvar, 100 << 16);
    push_i32(&mut fvar, 400 << 16);
    push_i32(&mut fvar, 900 << 16);
    push_u16(&mut fvar, 0);
    push_u16(&mut fvar, 256);

    // avar: maps -1->-1, 0->0, 0.6->0.5, 1->1 (so wght=700 -> linear 0.6 -> avar 0.5).
    let mut avar = Vec::new();
    push_u16(&mut avar, 1);
    push_u16(&mut avar, 0);
    push_u16(&mut avar, 0);
    push_u16(&mut avar, 1);
    push_u16(&mut avar, 4);
    for (f, t) in [(-1.0, -1.0), (0.0, 0.0), (0.6, 0.5), (1.0, 1.0)] {
        push_i16(&mut avar, F2Dot14::from_f32(f).to_raw());
        push_i16(&mut avar, F2Dot14::from_f32(t).to_raw());
    }

    // gvar: 1 shared tuple at peak 1.0; glyph 1 has 1 tuple touching points 0, 2, 4, 6 (pp0), 7 (pp1).
    // Deltas at peak 1.0:
    //   pt 0 (0,0):     dx=0,  dy=0
    //   pt 2 (200,0):   dx=40, dy=0  -> pt 1 (100,0) IUP dx=20, pt 3 (200,100) IUP dx=40 (clamped at hi)
    //   pt 4 (50,50):   dx=10, dy=20 -> pt 5 (150,50) single-touched shift dx=10, dy=20
    //   pt 6 (pp0):     dx=-10, dy=0 -> shifts glyph points by +10, lsb by +10
    //   pt 7 (pp1):     dx=50, dy=0  -> advance delta = pp1 - pp0 = 60
    let mut tuple_payload = Vec::new();
    // Private packed points: count=5, 1 byte-run of 5 (ctrl = 4): deltas [0, 2, 2, 2, 1] -> [0,2,4,6,7].
    tuple_payload.extend_from_slice(&[5, 4, 0, 2, 2, 2, 1]);
    // Packed X deltas (5 bytes, ctrl = 4): [0, 40, 10, -10, 50].
    tuple_payload.extend_from_slice(&[4, 0, 40, 10, (-10i8) as u8, 50]);
    // Packed Y deltas (5 bytes, ctrl = 4): [0, 0, 20, 0, 0].
    tuple_payload.extend_from_slice(&[4, 0, 0, 20, 0, 0]);

    let mut gdata1 = Vec::new();
    push_u16(&mut gdata1, 1); // tupleVariationCount = 1 (no shared points)
    push_u16(&mut gdata1, 8); // dataOffset (4 header + 4 tuple header)
    push_u16(&mut gdata1, tuple_payload.len() as u16);
    push_u16(&mut gdata1, 0x2000); // PRIVATE_POINT_NUMBERS | shared tuple 0
    gdata1.extend_from_slice(&tuple_payload);

    let mut gvar = Vec::new();
    push_u16(&mut gvar, 1);
    push_u16(&mut gvar, 0);
    push_u16(&mut gvar, 1); // axisCount
    push_u16(&mut gvar, 1); // sharedTupleCount
    let shared_off = 20 + 3 * 4;
    push_u32(&mut gvar, shared_off);
    push_u16(&mut gvar, 2); // glyphCount
    push_u16(&mut gvar, 1); // 32-bit offsets
    push_u32(&mut gvar, shared_off + 2); // dataArrayOffset
    push_u32(&mut gvar, 0); // gid 0 start
    push_u32(&mut gvar, 0); // gid 1 start
    push_u32(&mut gvar, gdata1.len() as u32); // gid 1 end
    push_i16(&mut gvar, F2Dot14::ONE.to_raw());
    gvar.extend_from_slice(&gdata1);

    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, true)),
            (tags::HHEA, build_hhea(2)),
            (tags::MAXP, build_maxp(2)),
            (tags::HMTX, build_hmtx(&[(500, 0), (300, 20)])),
            (tags::LOCA, loca),
            (tags::GLYF, glyf),
            (tags::FVAR, fvar),
            (tags::AVAR, avar),
            (tags::GVAR, gvar),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut coords = Vec::new();
    font.normalize_coords(&[(tags::WGHT, 700.0)], &mut coords).unwrap();
    assert!(approx(coords[0].to_f32(), 0.5));

    let mut scratch = GlyphScratch::new();
    let mut sink = RecordingSink::default();
    let m = font.outline_glyph(GlyphId(1), &coords, &mut scratch, &mut sink).unwrap();
    // At scalar 0.5: static pp0 = xMin(0) - lsb(20) = -20, pp0_dx = -5 -> points shift +25 in X;
    // pp1_dx = 25, advance = 300 + 30 = 330.
    assert!(approx(m.advance_width, 330.0));
    assert!(approx(m.lsb, 25.0));
    // F2Dot14 quantizes 0.6 as 9830/16384, yielding 8193/16384 (~0.50006) after avar interpolation.
    let expected = [
        Cmd::Move(25.0, 0.0),    // pt 0: 0 + 0 + 25
        Cmd::Line(135.0, 0.0),   // pt 1: 100 + 10(IUP) + 25
        Cmd::Line(245.0, 0.0),   // pt 2: 200 + 20 + 25
        Cmd::Line(245.0, 100.0), // pt 3: 200 + 20(IUP clamp) + 25
        Cmd::Close,
        Cmd::Move(80.0, 60.0),  // pt 4: 50 + 5 + 25, 50 + 10
        Cmd::Line(180.0, 60.0), // pt 5: 150 + 5(uniform) + 25, 50 + 10
        Cmd::Close,
    ];
    assert_eq!(sink.cmds.len(), expected.len());
    for (got, want) in sink.cmds.iter().zip(&expected) {
        match (got, want) {
            (Cmd::Move(gx, gy), Cmd::Move(wx, wy)) | (Cmd::Line(gx, gy), Cmd::Line(wx, wy)) => {
                assert!(approx(*gx, *wx) && approx(*gy, *wy), "got {got:?}, want {want:?}");
            }
            (Cmd::Close, Cmd::Close) => {}
            _ => panic!("got {got:?}, want {want:?}"),
        }
    }
}

// --- Synthetic TTC, cmap 0/4(array)/6/12/14, name, OS/2, kern, GPOS Fmt1, composites ---

#[test]
fn synthetic_ttc_signatures_and_os2_versions() {
    let head0 = build_head(1000, true);
    let head1 = build_head(2048, true);
    let maxp = build_maxp(1);
    for version in [SFNT_TRUETYPE, SFNT_OPENTYPE, SFNT_TRUE] {
        let f = build_sfnt(version, vec![(tags::HEAD, head0.clone())]);
        let parsed = FontRef::from_data(&f).unwrap();
        assert_eq!(parsed.sfnt_version(), version);
        assert_eq!(FontRef::from_index(&f, 1).unwrap_err(), FontError::InvalidFaceIndex);
    }

    // Build TTC v1 and v2 with 2 faces sharing `maxp`.
    for is_v2 in [false, true] {
        let mut ttc = Vec::new();
        ttc.extend_from_slice(b"ttcf");
        push_u32(&mut ttc, if is_v2 { 0x0002_0000 } else { 0x0001_0000 });
        push_u32(&mut ttc, 2);
        let hdr_len = if is_v2 { 12 + 8 + 12 } else { 12 + 8 };
        let f0_off = hdr_len as u32;
        let f1_off = f0_off + 12 + 32;
        let data_off = f1_off + 12 + 32;
        push_u32(&mut ttc, f0_off);
        push_u32(&mut ttc, f1_off);
        if is_v2 {
            ttc.extend_from_slice(&[0u8; 12]);
        }
        let h0_off = data_off;
        let h1_off = h0_off + 56;
        let maxp_off = h1_off + 56;
        for hoff in [h0_off, h1_off] {
            push_u32(&mut ttc, SFNT_TRUETYPE);
            push_u16(&mut ttc, 2);
            push_u16(&mut ttc, 0);
            push_u16(&mut ttc, 0);
            push_u16(&mut ttc, 0);
            ttc.extend_from_slice(b"head");
            push_u32(&mut ttc, 0);
            push_u32(&mut ttc, hoff);
            push_u32(&mut ttc, head0.len() as u32);
            ttc.extend_from_slice(b"maxp");
            push_u32(&mut ttc, 0);
            push_u32(&mut ttc, maxp_off);
            push_u32(&mut ttc, maxp.len() as u32);
        }
        ttc.extend_from_slice(&head0);
        ttc.extend_from_slice(&[0, 0]);
        ttc.extend_from_slice(&head1);
        ttc.extend_from_slice(&[0, 0]);
        ttc.extend_from_slice(&maxp);

        assert_eq!(face_count(&ttc).unwrap(), 2);
        assert_eq!(FontRef::from_index(&ttc, 0).unwrap().head().unwrap().units_per_em, 1000);
        assert_eq!(FontRef::from_index(&ttc, 1).unwrap().head().unwrap().units_per_em, 2048);
        assert_eq!(FontRef::from_index(&ttc, 2).unwrap_err(), FontError::InvalidFaceIndex);
    }

    // OS/2 v0 (78 B) and v5 (100 B).
    let os2_v0 = vec![0u8; 78];
    let p0 = Os2::parse(&os2_v0).unwrap();
    assert_eq!(p0.version, 0);
    assert_eq!(p0.sx_height, None);
    assert_eq!(p0.lower_optical_point_size, None);

    let mut os2_v5 = vec![0u8; 100];
    os2_v5[0..2].copy_from_slice(&5u16.to_be_bytes());
    os2_v5[86..88].copy_from_slice(&500i16.to_be_bytes());
    os2_v5[88..90].copy_from_slice(&700i16.to_be_bytes());
    os2_v5[96..98].copy_from_slice(&120u16.to_be_bytes());
    os2_v5[98..100].copy_from_slice(&240u16.to_be_bytes());
    let p5 = Os2::parse(&os2_v5).unwrap();
    assert_eq!(p5.sx_height, Some(500));
    assert_eq!(p5.s_cap_height, Some(700));
    assert_eq!(p5.lower_optical_point_size, Some(120));
    assert_eq!(p5.upper_optical_point_size, Some(240));
}

#[test]
fn synthetic_cmap_formats_and_name_encodings() {
    // Format 0 subtable.
    let mut f0 = vec![0u8; 262];
    f0[2..4].copy_from_slice(&262u16.to_be_bytes());
    f0[6 + b'A' as usize] = 42;
    assert_eq!(Cmap::map_subtable(&f0, b'A' as u32), Some(GlyphId(42)));
    assert_eq!(Cmap::map_subtable(&f0, 0x100), None);

    // Format 4 with non-zero idRangeOffset.
    let mut f4 = Vec::new();
    push_u16(&mut f4, 4);
    push_u16(&mut f4, 36);
    push_u16(&mut f4, 0);
    push_u16(&mut f4, 4); // 2 segments
    push_u16(&mut f4, 2);
    push_u16(&mut f4, 0);
    push_u16(&mut f4, 2);
    push_u16(&mut f4, b'B' as u16);
    push_u16(&mut f4, 0xFFFF);
    push_u16(&mut f4, 0);
    push_u16(&mut f4, b'A' as u16);
    push_u16(&mut f4, 0xFFFF);
    push_i16(&mut f4, 1); // idDelta
    push_i16(&mut f4, 1);
    push_u16(&mut f4, 4); // idRangeOffset points 4 bytes ahead (past second entry)
    push_u16(&mut f4, 0);
    push_u16(&mut f4, 10); // 'A' -> 10 + 1 = 11
    push_u16(&mut f4, 0);  // 'B' -> 0 (notdef)
    assert_eq!(Cmap::map_subtable(&f4, b'A' as u32), Some(GlyphId(11)));
    assert_eq!(Cmap::map_subtable(&f4, b'B' as u32), Some(GlyphId(0)));

    // Format 14 UVS inside cmap.
    let mut f14 = Vec::new();
    push_u16(&mut f14, 14);
    push_u32(&mut f14, 10 + 11 + 8 + 9);
    push_u32(&mut f14, 1);
    push_u24(&mut f14, 0xFE0E);
    push_u32(&mut f14, 21); // defaultUVSOffset
    push_u32(&mut f14, 29); // nonDefaultUVSOffset
    // default UVS: range 0x0041..=0x0042
    push_u32(&mut f14, 1);
    push_u24(&mut f14, 0x0041);
    f14.push(1);
    // non-default UVS: 0x0043 -> gid 99
    push_u32(&mut f14, 1);
    push_u24(&mut f14, 0x0043);
    push_u16(&mut f14, 99);

    let mut cmap_bytes = Vec::new();
    push_u16(&mut cmap_bytes, 0);
    push_u16(&mut cmap_bytes, 2);
    push_u16(&mut cmap_bytes, 0);
    push_u16(&mut cmap_bytes, 5);
    push_u32(&mut cmap_bytes, 20);
    push_u16(&mut cmap_bytes, 1);
    push_u16(&mut cmap_bytes, 0);
    push_u32(&mut cmap_bytes, 20 + f14.len() as u32);
    cmap_bytes.extend_from_slice(&f14);
    cmap_bytes.extend_from_slice(&f0);
    let cmap = Cmap::parse(&cmap_bytes).unwrap();
    assert_eq!(cmap.map('A'), Some(GlyphId(42)));
    assert_eq!(cmap.map_variant('A', '\u{FE0E}'), Some(VariationGlyph::UseDefault));
    assert_eq!(cmap.map_variant('B', '\u{FE0E}'), Some(VariationGlyph::UseDefault));
    assert_eq!(cmap.map_variant('C', '\u{FE0E}'), Some(VariationGlyph::Found(GlyphId(99))));
    assert_eq!(cmap.map_variant('D', '\u{FE0E}'), None);

    // Name v1 with MacRoman (café©€) + UTF-16BE + unpaired surrogate.
    let mac_str = [b'c', b'a', b'f', 0x8E, 0xA9, 0xDB];
    let win_str = [0x00, b'H', 0x00, b'i', 0xD8, 0x00]; // trailing unpaired surrogate
    let mut name = Vec::new();
    push_u16(&mut name, 1); // version 1
    push_u16(&mut name, 2);
    let str_off = (6 + 2 * 12 + 2) as u16;
    push_u16(&mut name, str_off);
    // MacRoman family
    push_u16(&mut name, 1);
    push_u16(&mut name, 0);
    push_u16(&mut name, 0);
    push_u16(&mut name, name_id::FAMILY);
    push_u16(&mut name, mac_str.len() as u16);
    push_u16(&mut name, 0);
    // Windows UTF-16BE family (higher priority)
    push_u16(&mut name, 3);
    push_u16(&mut name, 1);
    push_u16(&mut name, 0x0409);
    push_u16(&mut name, name_id::FAMILY);
    push_u16(&mut name, win_str.len() as u16);
    push_u16(&mut name, mac_str.len() as u16);
    push_u16(&mut name, 0); // langTagCount
    name.extend_from_slice(&mac_str);
    name.extend_from_slice(&win_str);
    let parsed = Name::parse(&name).unwrap();
    assert_eq!(parsed.version(), 1);
    assert_eq!(parsed.get_by_platform(name_id::FAMILY, 1).as_deref(), Some("café©€"));
    assert_eq!(parsed.family_name().as_deref(), Some("Hi\u{FFFD}"));
}

#[test]
fn synthetic_kern_v0_and_gpos_fmt1_and_composites() {
    // Legacy kern v0: (1, 2) -> -50, plus override subtable -> -30.
    let mut kern = Vec::new();
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 2);
    // subtable 0: horizontal format 0
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 6 + 8 + 6);
    push_u16(&mut kern, 0x0001);
    push_u16(&mut kern, 1);
    push_u16(&mut kern, 6);
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 1);
    push_u16(&mut kern, 2);
    push_i16(&mut kern, -50);
    // subtable 1: horizontal format 0 + override bit
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 6 + 8 + 6);
    push_u16(&mut kern, 0x0009);
    push_u16(&mut kern, 1);
    push_u16(&mut kern, 6);
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 1);
    push_u16(&mut kern, 2);
    push_i16(&mut kern, -30);
    let k = Kern::parse(&kern).unwrap();
    assert_eq!(k.pair_value(GlyphId(1), GlyphId(2)), -30);
    assert_eq!(k.pair_value(GlyphId(2), GlyphId(1)), 0);

    // GPOS PairPos Format 1 with vf1 = 0x05 (X_PLACEMENT + X_ADVANCE) & duplicate lookup index.
    let mut gpos = Vec::new();
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 10); // ScriptList
    push_u16(&mut gpos, 32); // FeatureList
    push_u16(&mut gpos, 48); // LookupList
    // ScriptList (22 B at 10)
    push_u16(&mut gpos, 1);
    gpos.extend_from_slice(b"DFLT");
    push_u16(&mut gpos, 8);
    push_u16(&mut gpos, 4); // defaultLangSysOffset
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 0xFFFF);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 0); // feature 0
    push_u16(&mut gpos, 0); // pad to 22
    // FeatureList (16 B at 32)
    push_u16(&mut gpos, 1);
    gpos.extend_from_slice(b"kern");
    push_u16(&mut gpos, 8);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 2);
    push_u16(&mut gpos, 0); // duplicate lookup 0
    push_u16(&mut gpos, 0);
    // LookupList (at 48)
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 4); // lookup 0 at +4
    push_u16(&mut gpos, 2); // PairPos
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 8); // subtable at +8
    // PairPos Format 1
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 12); // coverage
    push_u16(&mut gpos, 0x0005); // X_PLACEMENT | X_ADVANCE
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 1); // pairSetCount
    push_u16(&mut gpos, 18); // pairSet 0
    // Coverage fmt 1 (6 B at +12): gid 1
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 1);
    // PairSet 0 (at +18): second=2, xPlacement=99, xAdvance=-75
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 2);
    push_i16(&mut gpos, 99);
    push_i16(&mut gpos, -75);
    let gk = GposKern::parse(&gpos).unwrap();
    assert_eq!(gk.pair_value(GlyphId(1), GlyphId(2)), -75);

    // All-off-curve contour + composite glyph with USE_MY_METRICS + matched points + 2x2 scale.
    let g_off = build_simple_glyph(&[vec![(0, 0, false), (100, 0, false), (100, 100, false), (0, 100, false)]]);
    let g_base = build_simple_glyph(&[vec![(10, 20, true), (30, 40, true)]]);
    let g_mark = build_simple_glyph(&[vec![(0, 0, true), (10, 5, true)]]);
    let mut g_comp = Vec::new();
    push_i16(&mut g_comp, -1);
    for _ in 0..4 {
        push_i16(&mut g_comp, 0);
    }
    // Component 0: g_base (gid 2), XY=(5, 0), USE_MY_METRICS | MORE_COMPONENTS | WE_HAVE_A_SCALE (1.0)
    push_u16(&mut g_comp, 0x0002 | 0x0020 | 0x0200 | 0x0008);
    push_u16(&mut g_comp, 2);
    g_comp.push(5);
    g_comp.push(0);
    push_i16(&mut g_comp, F2Dot14::ONE.to_raw());
    // Component 1: g_mark (gid 3), matched points parent=1 -> child=0, 2x2 scale (1.0, 0, 0, -1.0)
    push_u16(&mut g_comp, 0x0080);
    push_u16(&mut g_comp, 3);
    g_comp.push(1);
    g_comp.push(0);
    push_i16(&mut g_comp, F2Dot14::ONE.to_raw());
    push_i16(&mut g_comp, 0);
    push_i16(&mut g_comp, 0);
    push_i16(&mut g_comp, F2Dot14::MINUS_ONE.to_raw());

    let (loca, glyf) = build_loca_glyf_long(&[vec![], g_off, g_base, g_mark, g_comp]);
    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, true)),
            (tags::HHEA, build_hhea(5)),
            (tags::MAXP, build_maxp(5)),
            (tags::HMTX, build_hmtx(&[(0, 0), (100, 0), (432, 17), (50, 0), (999, 0)])),
            (tags::CMAP, build_cmap_fmt4_single(b'A' as u16, 4)),
            (tags::LOCA, loca),
            (tags::GLYF, glyf),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = RecordingSink::default();

    font.outline_glyph(GlyphId(1), &[], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.cmds[0], Cmd::Move(0.0, 50.0));
    assert_eq!(sink.cmds.iter().filter(|c| matches!(c, Cmd::Quad(..))).count(), 4);

    sink.clear();
    let m = font.outline_glyph(GlyphId(4), &[], &mut scratch, &mut sink).unwrap();
    assert_eq!(m.advance_width, 432.0); // USE_MY_METRICS from g_base
    assert_eq!(m.lsb, 17.0);
    // g_base shifted by (5,0) -> (15,20), (35,40). g_mark child 0 anchored to parent 1 (35,40).
    // Root shifts once by -g_base.pp0 = -(xMin(10) - lsb(17)) = +7 (USE_MY_METRICS).
    assert_eq!(sink.cmds[3], Cmd::Move(42.0, 40.0));
    assert_eq!(sink.cmds[4], Cmd::Line(52.0, 35.0));

    let cache = AsciiCache::from_font(&font).unwrap();
    assert_eq!(cache.gid[b'A' as usize], 4);
    assert!(LatinKern::from_font(&font).unwrap().is_empty());
}

// --- Adversarial & negative tests ---

#[test]
fn adversarial_cyclic_and_diamond_composites_and_corruption() {
    fn comp_glyph(refs: &[u16]) -> Vec<u8> {
        let mut g = Vec::new();
        push_i16(&mut g, -1);
        for _ in 0..4 {
            push_i16(&mut g, 0);
        }
        for (i, &target) in refs.iter().enumerate() {
            let flags = 0x0002 | if i + 1 < refs.len() { 0x0020 } else { 0 };
            push_u16(&mut g, flags);
            push_u16(&mut g, target);
            g.extend_from_slice(&[0, 0]);
        }
        g
    }

    // 1. Self-cycle (gid 1 -> gid 1) and chain exceeding MAX_COMPOSITE_DEPTH.
    let mut glyphs = vec![vec![], comp_glyph(&[1])];
    let chain_start = glyphs.len();
    for i in 0..=MAX_COMPOSITE_DEPTH {
        glyphs.push(comp_glyph(&[(chain_start + i + 1) as u16]));
    }
    glyphs.push(vec![]); // leaf
    // 2. Exponential diamond DAG (depth 20, 2^20 expansions).
    let dag_start = glyphs.len();
    for i in 0..20 {
        let next = (dag_start + i + 1) as u16;
        glyphs.push(comp_glyph(&[next, next]));
    }
    glyphs.push(vec![]);

    let n = glyphs.len() as u16;
    let (loca, glyf) = build_loca_glyf_long(&glyphs);
    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, true)),
            (tags::HHEA, build_hhea(n)),
            (tags::MAXP, build_maxp(n)),
            (tags::HMTX, build_hmtx(&vec![(100, 0); n as usize])),
            (tags::LOCA, loca),
            (tags::GLYF, glyf),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = RecordingSink::default();
    assert_eq!(
        font.outline_glyph(GlyphId(1), &[], &mut scratch, &mut sink).unwrap_err(),
        FontError::CompositeDepthExceeded
    );
    assert_eq!(
        font.outline_glyph(GlyphId(chain_start as u16), &[], &mut scratch, &mut sink).unwrap_err(),
        FontError::CompositeDepthExceeded
    );
    assert_eq!(
        font.outline_glyph(GlyphId(dag_start as u16), &[], &mut scratch, &mut sink).unwrap_err(),
        FontError::CompositeDepthExceeded
    );
    assert!(sink.cmds.is_empty());

    // 3. Truncated headers, bad signatures, overflowing table offsets.
    for len in 0..12 {
        assert!(FontRef::from_data(&sfnt[..len]).is_err());
    }
    assert_eq!(FontRef::from_data(b"NOPE01234567").unwrap_err(), FontError::InvalidSignature);
    assert!(FontRef::from_data(b"ttcf\x00\x03\x00\x00\x00\x00\x00\x01").is_err());
    assert!(FontRef::from_data(b"ttcf\x00\x01\x00\x00\x00\x00\x00\x00").is_err());
    assert!(FontRef::from_data(b"ttcf\x00\x01\x00\x00\xFF\xFF\xFF\xFF").is_err());

    let mut bad_off = vec![0u8; 28];
    bad_off[0..4].copy_from_slice(&SFNT_TRUETYPE.to_be_bytes());
    bad_off[4..6].copy_from_slice(&1u16.to_be_bytes());
    bad_off[12..16].copy_from_slice(b"head");
    bad_off[20..24].copy_from_slice(&u32::MAX.to_be_bytes());
    bad_off[24..28].copy_from_slice(&64u32.to_be_bytes());
    let bf = FontRef::from_data(&bad_off).unwrap();
    assert!(bf.table_data(tags::HEAD).is_none());
    assert_eq!(bf.expect_table(tags::HEAD).unwrap_err(), FontError::InvalidTable(tags::HEAD));
    assert_eq!(bf.expect_table(tags::CMAP).unwrap_err(), FontError::MissingTable(tags::CMAP));

    // 4. Corrupt head/OS/2/name/cmap/kern.
    assert!(rune_font::Head::parse(&[0u8; 54]).is_err()); // upem == 0
    assert!(Os2::parse(&[0, 5, 0, 0]).is_err());
    assert!(Name::parse(&[0, 0, 0, 1, 0, 6]).is_err()); // records past storageOffset
    assert!(Name::parse(&[0, 1, 0, 0, 0, 6]).is_err()); // v1 missing langTagCount
    assert!(Name::parse(&[0, 2, 0, 0, 0, 6]).is_err()); // v2 unsupported
    assert!(Cmap::parse(&[0, 0, 0, 5, 0, 0]).is_err());
    assert!(Kern::parse(&[0, 0]).is_err());
    assert!(Kern::parse(&[0, 9, 0, 0]).is_err());

    // 5. Prefix-truncation fuzz across a real SFNT prefix (never panics).
    let sample = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, true)),
            (tags::HHEA, build_hhea(1)),
            (tags::MAXP, build_maxp(1)),
            (tags::HMTX, build_hmtx(&[(500, 0)])),
            (tags::CMAP, build_cmap_fmt4_single(b'A' as u16, 0)),
            (tags::LOCA, vec![0; 8]),
            (tags::GLYF, vec![]),
        ],
    );
    let mut ok_calls = 0usize;
    for len in 0..=sample.len() {
        if let Ok(f) = FontRef::from_data(&sample[..len]) {
            ok_calls += usize::from(f.head().is_ok());
            ok_calls += usize::from(f.hhea().is_ok());
            ok_calls += usize::from(f.maxp().is_ok());
            ok_calls += usize::from(f.hmtx().is_ok());
            ok_calls += usize::from(f.cmap().map(|c| c.map('A')).is_ok());
            ok_calls += usize::from(f.name().map(|n| n.family_name()).is_ok());
            ok_calls += usize::from(f.outline_glyph(GlyphId(0), &[], &mut scratch, &mut sink).is_ok());
            ok_calls += usize::from(f.build_ascii_cache().is_ok());
        }
    }
    assert!(ok_calls > 0);
}

#[test]
fn legacy_kern_format_0_cache_matches_pair_value_on_unsorted_and_duplicate_keys() {
    let mut sub = Vec::new();
    for v in [4u16, 32, 0, 4, 2, 0, 2, b'D' as u16, 0xFFFF, 0, b'A' as u16, 0xFFFF] {
        push_u16(&mut sub, v);
    }
    push_i16(&mut sub, 1u16.wrapping_sub(b'A' as u16) as i16);
    push_i16(&mut sub, 1);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 0);
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 1] {
        push_u16(&mut cmap, v);
    }
    push_u32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);

    let make_kern = |pairs: &[(u16, u16, i16)], is_aat: bool| {
        let mut k = Vec::new();
        let body_len = 8 + pairs.len() * 6;
        if is_aat {
            push_u32(&mut k, 0x0001_0000);
            push_u32(&mut k, 1);
            push_u32(&mut k, (8 + body_len) as u32);
            push_u16(&mut k, 0x0000);
            push_u16(&mut k, 0);
        } else {
            push_u16(&mut k, 0);
            push_u16(&mut k, 1);
            push_u16(&mut k, 0);
            push_u16(&mut k, (6 + body_len) as u16);
            push_u16(&mut k, 0x0001);
        }
        push_u16(&mut k, pairs.len() as u16);
        for _ in 0..3 {
            push_u16(&mut k, 0);
        }
        for &(l, r, v) in pairs {
            push_u16(&mut k, l);
            push_u16(&mut k, r);
            push_i16(&mut k, v);
        }
        k
    };

    let cases: &[&[(u16, u16, i16)]] = &[
        &[(2, 1, 0), (1, 2, -40)],
        &[(1, 2, -10), (1, 2, -25), (1, 2, -70), (2, 3, -5)],
        &[(1, 2, -10), (1, 2, -50)],
        &[(3, 1, 12), (1, 3, -9), (2, 2, 7), (1, 2, -33), (2, 1, 4)],
    ];
    for &pairs in cases {
        for is_aat in [false, true] {
            let kern_bytes = make_kern(pairs, is_aat);
            let parsed = Kern::parse(&kern_bytes).unwrap();
            let sfnt = build_sfnt(
                SFNT_TRUETYPE,
                vec![
                    (tags::HEAD, build_head(1000, true)),
                    (tags::HHEA, build_hhea(5)),
                    (tags::MAXP, build_maxp(5)),
                    (tags::HMTX, build_hmtx(&[(500, 0); 5])),
                    (tags::CMAP, cmap.clone()),
                    (tags::KERN, kern_bytes.clone()),
                ],
            );
            let font = FontRef::from_data(&sfnt).unwrap();
            let ascii = AsciiCache::from_font(&font).unwrap();
            let latin = LatinKern::from_font(&font).unwrap();
            for l in 0..4u8 {
                for r in 0..4u8 {
                    let want = parsed.pair_value(GlyphId(l as u16 + 1), GlyphId(r as u16 + 1));
                    assert_eq!(ascii.kern(b'A' + l, b'A' + r), want);
                    assert_eq!(latin.kern(b'A' + l, b'A' + r), want);
                }
            }
        }
    }
    let counter = make_kern(cases[0], false);
    assert_eq!(Kern::parse(&counter).unwrap().pair_value(GlyphId(1), GlyphId(2)), -40);
    let dup = make_kern(cases[1], false);
    assert_eq!(Kern::parse(&dup).unwrap().pair_value(GlyphId(1), GlyphId(2)), -70);
}
