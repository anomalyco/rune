use core::f32::consts::FRAC_1_SQRT_2;

use rune_font::{
    Avar, Cff, Cmap, Direction, F2Dot14, FontError, FontRef, GlyphId, GlyphScratch, GposKern, Name,
    OutlineSink, Rect, SFNT_TRUETYPE, ShapeBuffer, ShapePlan, Tag, name_id, tags,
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
struct Sink {
    cmds: Vec<Cmd>,
}

impl OutlineSink for Sink {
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
    (a - b).abs() < 0.05
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn push_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn build_sfnt(mut tables: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    tables.sort_unstable_by_key(|(t, _)| t.to_u32());
    let mut out = Vec::new();
    push_u32(&mut out, SFNT_TRUETYPE);
    push_u16(&mut out, tables.len() as u16);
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

fn build_head(upem: u16) -> Vec<u8> {
    let mut b = vec![0u8; 54];
    b[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    b[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    b[18..20].copy_from_slice(&upem.to_be_bytes());
    b[50..52].copy_from_slice(&1i16.to_be_bytes()); // long loca
    b
}

fn build_hhea(num_h_metrics: u16) -> Vec<u8> {
    let mut b = vec![0u8; 36];
    b[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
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

fn build_simple(pts: &[(i16, i16)]) -> Vec<u8> {
    let mut b = Vec::new();
    let xmin = pts.iter().map(|p| p.0).min().unwrap_or(0);
    let ymin = pts.iter().map(|p| p.1).min().unwrap_or(0);
    let xmax = pts.iter().map(|p| p.0).max().unwrap_or(0);
    let ymax = pts.iter().map(|p| p.1).max().unwrap_or(0);
    push_i16(&mut b, 1);
    push_i16(&mut b, xmin);
    push_i16(&mut b, ymin);
    push_i16(&mut b, xmax);
    push_i16(&mut b, ymax);
    push_u16(&mut b, (pts.len() - 1) as u16);
    push_u16(&mut b, 0);
    b.resize(b.len() + pts.len(), 0x01);
    let mut px = 0i16;
    for &(x, _) in pts {
        push_i16(&mut b, x - px);
        px = x;
    }
    let mut py = 0i16;
    for &(_, y) in pts {
        push_i16(&mut b, y - py);
        py = y;
    }
    b
}

fn build_loca_glyf(glyphs: &[Vec<u8>]) -> (Vec<u8>, Vec<u8>) {
    let mut loca = Vec::new();
    let mut glyf = Vec::new();
    for g in glyphs {
        push_u32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
    }
    push_u32(&mut loca, glyf.len() as u32);
    (loca, glyf)
}

fn build_cmap_fmt4(ch: u16, gid: u16) -> Vec<u8> {
    let mut sub = Vec::new();
    push_u16(&mut sub, 4);
    push_u16(&mut sub, 32);
    push_u16(&mut sub, 0);
    push_u16(&mut sub, 4);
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

fn build_fvar_single_wght() -> Vec<u8> {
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
    fvar
}

/// Builds a 1-axis `gvar` (peak = 1.0) with one private-point tuple per glyph entry.
fn build_gvar_single_peak(glyph_entries: &[&[(u8, i8, i8)]]) -> Vec<u8> {
    let mut payloads = Vec::new();
    for &pts in glyph_entries {
        if pts.is_empty() {
            payloads.push(Vec::new());
            continue;
        }
        let n = pts.len() as u8;
        let mut t = Vec::new();
        t.push(n);
        t.push(n - 1);
        let mut prev = 0u8;
        for &(idx, _, _) in pts {
            t.push(idx - prev);
            prev = idx;
        }
        t.push(n - 1);
        for &(_, dx, _) in pts {
            t.push(dx as u8);
        }
        t.push(n - 1);
        for &(_, _, dy) in pts {
            t.push(dy as u8);
        }
        let mut gd = Vec::new();
        push_u16(&mut gd, 1);
        push_u16(&mut gd, 8);
        push_u16(&mut gd, t.len() as u16);
        push_u16(&mut gd, 0x2000); // PRIVATE_POINT_NUMBERS | shared tuple 0
        gd.extend_from_slice(&t);
        payloads.push(gd);
    }
    let glyph_count = glyph_entries.len() as u16;
    let shared_off = 20 + (glyph_count as u32 + 1) * 4;
    let mut gvar = Vec::new();
    push_u16(&mut gvar, 1);
    push_u16(&mut gvar, 0);
    push_u16(&mut gvar, 1);
    push_u16(&mut gvar, 1);
    push_u32(&mut gvar, shared_off);
    push_u16(&mut gvar, glyph_count);
    push_u16(&mut gvar, 1); // 32-bit offsets
    push_u32(&mut gvar, shared_off + 2);
    let mut cur = 0u32;
    for p in &payloads {
        push_u32(&mut gvar, cur);
        cur += p.len() as u32;
    }
    push_u32(&mut gvar, cur);
    push_i16(&mut gvar, F2Dot14::ONE.to_raw());
    for p in &payloads {
        gvar.extend_from_slice(p);
    }
    gvar
}

// P1 #1: `measure_ascii` and `measure_ascii_units` accumulate in `i64` without `i32` overflow.
#[test]
fn p1_measure_ascii_no_i32_overflow() {
    let mut kern = Vec::new();
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 1);
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 20);
    push_u16(&mut kern, 0x0001);
    push_u16(&mut kern, 1);
    push_u16(&mut kern, 6);
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 0);
    push_u16(&mut kern, 1);
    push_u16(&mut kern, 1);
    push_i16(&mut kern, 10_000);

    let sfnt = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(2)),
        (tags::MAXP, build_maxp(2)),
        (tags::HMTX, build_hmtx(&[(0, 0), (30_000, 0)])),
        (tags::CMAP, build_cmap_fmt4(b'A' as u16, 1)),
        (tags::KERN, kern),
    ]);
    let font = FontRef::from_data(&sfnt).unwrap();
    let cache = font.build_ascii_cache().unwrap();
    assert!(cache.has_kerning());

    // 100_000 * 30_000 + 99_999 * 10_000 = 3_999_990_000 (> i32::MAX = 2_147_483_647).
    let buf = vec![b'A'; 100_000];
    let expected = 100_000i64 * 30_000 + 99_999i64 * 10_000;
    assert_eq!(cache.measure_ascii_units(&buf), Some(expected));
    let scaled = cache.measure_ascii(&buf, 0.01).unwrap();
    assert!((scaled - (expected as f64 * 0.01) as f32).abs() < 10.0);

    // Unkerned path: 100_000 * 30_000 = 3_000_000_000 (> i32::MAX).
    let sfnt_plain = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(2)),
        (tags::MAXP, build_maxp(2)),
        (tags::HMTX, build_hmtx(&[(0, 0), (30_000, 0)])),
        (tags::CMAP, build_cmap_fmt4(b'A' as u16, 1)),
    ]);
    let plain = FontRef::from_data(&sfnt_plain).unwrap().build_ascii_cache().unwrap();
    assert_eq!(plain.measure_ascii_units(&buf), Some(3_000_000_000));
    assert_eq!(plain.measure_ascii_units("é".as_bytes()), None);
}

// P1 #2: Composite outline applies selected `pp0_dx` once at the root, never per child.
#[test]
fn p1_composite_phantom_shift_once_at_root() {
    let g_a = build_simple(&[(10, 0), (20, 0)]);
    let g_b = build_simple(&[(0, 0), (10, 0)]);
    let make_comp = |use_my_metrics: bool| {
        let mut g = Vec::new();
        push_i16(&mut g, -1);
        push_i16(&mut g, 10); // x_min
        push_i16(&mut g, 0);
        push_i16(&mut g, 60);
        push_i16(&mut g, 0);
        let f0 = 0x0002 | 0x0020 | if use_my_metrics { 0x0200 } else { 0 };
        push_u16(&mut g, f0);
        push_u16(&mut g, 1); // g_a at (0, 0)
        g.extend_from_slice(&[0, 0]);
        push_u16(&mut g, 0x0002);
        push_u16(&mut g, 2); // g_b at (50, 0)
        g.extend_from_slice(&[50, 0]);
        g
    };
    let (loca, glyf) = build_loca_glyf(&[vec![], g_a, g_b, make_comp(false), make_comp(true)]);
    // g_a (2 pts): pp0=2 dx=-10, pp1=3 dx=20 (adv delta +30)
    // g_b (2 pts): pp0=2 dx=-20
    // c_own (2 comps): pp0=2 dx=-4, pp1=3 dx=16 (adv delta +20)
    // c_umm (2 comps): pp0=2 dx=-4, pp1=3 dx=16 (overridden by g_a)
    let gvar = build_gvar_single_peak(&[
        &[],
        &[(2, -10, 0), (3, 20, 0)],
        &[(2, -20, 0)],
        &[(2, -4, 0), (3, 16, 0)],
        &[(2, -4, 0), (3, 16, 0)],
    ]);
    let sfnt = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(5)),
        (tags::MAXP, build_maxp(5)),
        (tags::HMTX, build_hmtx(&[(0, 0), (400, 10), (100, 0), (500, 10), (999, 0)])),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
        (tags::GVAR, gvar),
    ]);
    let font = FontRef::from_data(&sfnt).unwrap();
    let coords = [F2Dot14::ONE];
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    // Without USE_MY_METRICS: both children shift once by composite's pp0_dx = -4 (+4).
    let m_own = font.outline_glyph(GlyphId(3), &coords, &mut scratch, &mut sink).unwrap();
    assert!(approx(m_own.advance_width, 520.0));
    assert!(approx(m_own.lsb, 14.0));
    assert_eq!(
        sink.cmds,
        vec![
            Cmd::Move(14.0, 0.0),
            Cmd::Line(24.0, 0.0),
            Cmd::Close,
            Cmd::Move(54.0, 0.0),
            Cmd::Line(64.0, 0.0),
            Cmd::Close,
        ]
    );

    // With USE_MY_METRICS on g_a: both children shift once by g_a's pp0_dx = -10 (+10).
    sink.cmds.clear();
    let m_umm = font.outline_glyph(GlyphId(4), &coords, &mut scratch, &mut sink).unwrap();
    assert!(approx(m_umm.advance_width, 430.0));
    assert!(approx(m_umm.lsb, 20.0));
    assert_eq!(
        sink.cmds,
        vec![
            Cmd::Move(20.0, 0.0),
            Cmd::Line(30.0, 0.0),
            Cmd::Close,
            Cmd::Move(60.0, 0.0),
            Cmd::Line(70.0, 0.0),
            Cmd::Close,
        ]
    );
}

// P1 #3: `SCALED_COMPONENT_OFFSET` uses basis magnitude (no 45-degree doubling) before `gvar` delta.
#[test]
fn p1_scaled_component_offset_45deg_and_delta_order() {
    let g_dot = build_simple(&[(0, 0), (0, 0)]);
    let rot = F2Dot14::from_f32(FRAC_1_SQRT_2).to_raw();
    let neg_rot = F2Dot14::from_f32(-FRAC_1_SQRT_2).to_raw();
    let scale_1_5 = F2Dot14::from_f32(1.5).to_raw();

    let comp_2x2 = |flags_extra: u16, xx: i16, yx: i16, xy: i16, yy: i16| {
        let mut g = Vec::new();
        push_i16(&mut g, -1);
        for _ in 0..4 {
            push_i16(&mut g, 0);
        }
        // ARGS_ARE_XY_VALUES | WE_HAVE_A_TWO_BY_TWO | flags_extra
        push_u16(&mut g, 0x0002 | 0x0080 | flags_extra);
        push_u16(&mut g, 1);
        g.extend_from_slice(&[100u8, 0u8]);
        push_i16(&mut g, xx);
        push_i16(&mut g, yx);
        push_i16(&mut g, xy);
        push_i16(&mut g, yy);
        g
    };

    let c_rot45 = comp_2x2(0x0800, rot, rot, neg_rot, rot); // SCALED_COMPONENT_OFFSET
    let c_scale15 = comp_2x2(0x0800, scale_1_5, 0, 0, scale_1_5); // SCALED_COMPONENT_OFFSET
    let c_both = comp_2x2(0x0800 | 0x1000, scale_1_5, 0, 0, scale_1_5); // both flags -> unscaled
    let (loca, glyf) = build_loca_glyf(&[vec![], g_dot, c_rot45, c_scale15, c_both]);
    // Component 0 receives gvar delta (+20, 0) on each composite.
    let gvar = build_gvar_single_peak(&[&[], &[], &[(0, 20, 0)], &[(0, 20, 0)], &[(0, 20, 0)]]);
    let sfnt = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(5)),
        (tags::MAXP, build_maxp(5)),
        (tags::HMTX, build_hmtx(&[(100, 0); 5])),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
        (tags::GVAR, gvar),
    ]);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    let first_x = |gid: u16, coords: &[F2Dot14], scratch: &mut GlyphScratch, sink: &mut Sink| {
        sink.cmds.clear();
        font.outline_glyph(GlyphId(gid), coords, scratch, sink).unwrap();
        match sink.cmds[0] {
            Cmd::Move(x, _) => x,
            ref other => panic!("unexpected {other:?}"),
        }
    };

    // 45-degree unit rotation: hypot(cos, -sin) == 1.0 -> 100 (default), 100 + 20 = 120 (varied).
    assert!(approx(first_x(2, &[], &mut scratch, &mut sink), 100.0));
    assert!(approx(first_x(2, &[F2Dot14::ONE], &mut scratch, &mut sink), 120.0));
    // 1.5x scale: 100 * 1.5 = 150, then +20 gvar delta = 170 (NOT (100+20)*1.5 = 180).
    assert!(approx(first_x(3, &[F2Dot14::ONE], &mut scratch, &mut sink), 170.0));
    // Both SCALED and UNSCALED set: stays unscaled -> 100 + 20 = 120.
    assert!(approx(first_x(4, &[F2Dot14::ONE], &mut scratch, &mut sink), 120.0));
}

// P1 #4 + P2 #1: `AsciiCache::from_font_at` without `HVAR`, plus header-only zero-contour `gvar` phantoms.
#[test]
fn p1_ascii_cache_gvar_without_hvar_and_zero_contour_header() {
    let g_simple = build_simple(&[(0, 0), (100, 0)]);
    let mut g_zero_hdr = Vec::new();
    for _ in 0..5 {
        push_i16(&mut g_zero_hdr, 0); // 10-byte header with num_contours == 0
    }
    let (loca, glyf) = build_loca_glyf(&[vec![], g_simple, g_zero_hdr]);
    // gid 1 (2 pts): pp0=2 dx=-10, pp1=3 dx=50 -> at 0.5, advance delta = +30 (300 -> 330).
    // gid 2 (0 pts): pp0=0 dx=-8, pp1=1 dx=12 -> at 1.0, advance delta = +20 (200 -> 220), lsb = 5 + 8 = 13.
    let gvar = build_gvar_single_peak(&[&[], &[(2, -10, 0), (3, 50, 0)], &[(0, -8, 0), (1, 12, 0)]]);
    let sfnt = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(3)),
        (tags::MAXP, build_maxp(3)),
        (tags::HMTX, build_hmtx(&[(0, 0), (300, 20), (200, 5)])),
        (tags::CMAP, build_cmap_fmt4(b'A' as u16, 1)),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
        (tags::FVAR, build_fvar_single_wght()),
        (tags::GVAR, gvar),
    ]);
    let font = FontRef::from_data(&sfnt).unwrap();
    assert_eq!(font.build_ascii_cache().unwrap().advance[b'A' as usize], 300);
    let half = [F2Dot14::from_f32(0.5)];
    assert_eq!(font.build_ascii_cache_at(&half).unwrap().advance[b'A' as usize], 330);

    // ShapeBuffer also applies gvar phantom-point advances when HVAR is absent.
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    let mut sbuf = ShapeBuffer::new();
    plan.shape(&font, "A", &[], &mut sbuf).unwrap();
    assert!(approx(sbuf.glyphs()[0].x_advance, 300.0));
    plan.shape(&font, "A", &half, &mut sbuf).unwrap();
    assert!(approx(sbuf.glyphs()[0].x_advance, 330.0));

    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();
    let m0 = font
        .outline_glyph(GlyphId(2), &[F2Dot14::ONE], &mut scratch, &mut sink)
        .unwrap();
    assert!(sink.cmds.is_empty());
    assert!(approx(m0.advance_width, 220.0));
    assert!(approx(m0.lsb, 13.0));
}

// P2 #2, #3, #4, #5, #6, #7 regressions.
#[test]
fn p2_validation_and_fallback_regressions() {
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    // P2 #2a: `loca` empty range past `glyf.len()` is rejected.
    let mut bad_loca = Vec::new();
    push_u32(&mut bad_loca, 0);
    push_u32(&mut bad_loca, 16);
    push_u32(&mut bad_loca, 16);
    let sfnt_loca = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(2)),
        (tags::MAXP, build_maxp(2)),
        (tags::HMTX, build_hmtx(&[(100, 0); 2])),
        (tags::LOCA, bad_loca),
        (tags::GLYF, vec![0u8; 4]),
    ]);
    let fl = FontRef::from_data(&sfnt_loca).unwrap();
    assert_eq!(
        fl.outline_glyph(GlyphId(1), &[], &mut scratch, &mut sink).unwrap_err(),
        FontError::InvalidTable(tags::LOCA)
    );

    // P2 #2b: `gvar` empty range past `glyph_data_array.len()` is rejected.
    let mut bad_gvar = Vec::new();
    push_u16(&mut bad_gvar, 1);
    push_u16(&mut bad_gvar, 0);
    push_u16(&mut bad_gvar, 1);
    push_u16(&mut bad_gvar, 0);
    push_u32(&mut bad_gvar, 28);
    push_u16(&mut bad_gvar, 1);
    push_u16(&mut bad_gvar, 1); // 32-bit offsets
    push_u32(&mut bad_gvar, 28); // data array at EOF (len 0)
    push_u32(&mut bad_gvar, 8);  // start == end == 8 > 0
    push_u32(&mut bad_gvar, 8);
    let sfnt_gvar = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(1)),
        (tags::MAXP, build_maxp(1)),
        (tags::HMTX, build_hmtx(&[(100, 0)])),
        (tags::LOCA, vec![0u8; 8]),
        (tags::GLYF, vec![]),
        (tags::GVAR, bad_gvar),
    ]);
    let fg = FontRef::from_data(&sfnt_gvar).unwrap();
    assert_eq!(
        fg.outline_glyph(GlyphId(0), &[F2Dot14::ONE], &mut scratch, &mut sink).unwrap_err(),
        FontError::InvalidTable(tags::GVAR)
    );

    // P2 #3: `avar` accepts duplicate/non-monotonic `fromCoordinate` without panicking or NaN;
    // truncated tables still return `InvalidTable(AVAR)`.
    let make_avar = |pairs: &[(i16, i16)]| {
        let mut a = Vec::new();
        for v in [1u16, 0, 0, 1, pairs.len() as u16] {
            push_u16(&mut a, v);
        }
        for &(f, t) in pairs {
            push_i16(&mut a, f);
            push_i16(&mut a, t);
        }
        a
    };
    for pairs in [
        [(-16384, -16384), (8192, 8192), (8192, 16384)],
        [(-16384, -16384), (8192, 8192), (0, 0)],
        [(-16384, -16384), (0, 0), (16384, 16384)],
    ] {
        let bytes = make_avar(&pairs);
        let avar = Avar::parse(&bytes).expect("duplicate/non-monotonic avar should parse");
        assert!([-1.0_f32, -0.5, 0.0, 0.5, 0.75, 1.0, f32::NAN].into_iter().all(|v| avar.map_axis(0, v).is_finite()));
    }
    let mut trunc_avar = make_avar(&[(-16384, -16384), (0, 0), (16384, 16384)]);
    trunc_avar.pop();
    assert_eq!(Avar::parse(&trunc_avar).unwrap_err(), FontError::InvalidTable(tags::AVAR));

    // P2 #4: `gvar` packed point numbers reject u16 overflow and out-of-range point indices.
    let make_gvar_raw_pts = |raw_pts: &[u8]| {
        let mut gd = Vec::new();
        let payload_len = raw_pts.len() + 2; // + 2 zero-delta bytes for X & Y
        push_u16(&mut gd, 1);
        push_u16(&mut gd, 8);
        push_u16(&mut gd, payload_len as u16);
        push_u16(&mut gd, 0x2000);
        gd.extend_from_slice(raw_pts);
        gd.extend_from_slice(&[0x80, 0x80]); // zero runs
        let shared_off = 28u32;
        let mut gv = Vec::new();
        push_u16(&mut gv, 1);
        push_u16(&mut gv, 0);
        push_u16(&mut gv, 1);
        push_u16(&mut gv, 1);
        push_u32(&mut gv, shared_off);
        push_u16(&mut gv, 1);
        push_u16(&mut gv, 1);
        push_u32(&mut gv, shared_off + 2);
        push_u32(&mut gv, 0);
        push_u32(&mut gv, gd.len() as u32);
        push_i16(&mut gv, F2Dot14::ONE.to_raw());
        gv.extend_from_slice(&gd);
        build_sfnt(vec![
            (tags::HEAD, build_head(1000)),
            (tags::HHEA, build_hhea(1)),
            (tags::MAXP, build_maxp(1)),
            (tags::HMTX, build_hmtx(&[(100, 0)])),
            (tags::LOCA, vec![0u8; 8]),
            (tags::GLYF, vec![]),
            (tags::GVAR, gv),
        ])
    };
    // Empty glyph has 4 phantom points (0..4): index 4 is out of range.
    let f_oob = make_gvar_raw_pts(&[1, 0, 4]);
    assert_eq!(
        FontRef::from_data(&f_oob)
            .unwrap()
            .outline_glyph(GlyphId(0), &[F2Dot14::ONE], &mut scratch, &mut sink)
            .unwrap_err(),
        FontError::InvalidTable(tags::GVAR)
    );
    // Word deltas wrapping u16::MAX (0xFFFF + 1 -> overflow).
    let f_ovf = make_gvar_raw_pts(&[2, 0x81, 0xFF, 0xFF, 0x00, 0x01]);
    assert_eq!(
        FontRef::from_data(&f_ovf)
            .unwrap()
            .outline_glyph(GlyphId(0), &[F2Dot14::ONE], &mut scratch, &mut sink)
            .unwrap_err(),
        FontError::InvalidTable(tags::GVAR)
    );

    // P2 #5: `GPOS` with `kern` only under `arab` (no `latn`/`DFLT`) is NOT applied.
    let mut gpos = Vec::new();
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 10);
    push_u16(&mut gpos, 32);
    push_u16(&mut gpos, 46);
    push_u16(&mut gpos, 1);
    gpos.extend_from_slice(b"arab");
    push_u16(&mut gpos, 8);
    push_u16(&mut gpos, 4);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 0xFFFF);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 1);
    gpos.extend_from_slice(b"kern");
    push_u16(&mut gpos, 8);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 4);
    push_u16(&mut gpos, 2);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 8);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 12);
    push_u16(&mut gpos, 0x0004);
    push_u16(&mut gpos, 0);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 18);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 1);
    push_u16(&mut gpos, 2);
    push_i16(&mut gpos, -99);
    let gk = GposKern::parse(&gpos).unwrap();
    assert!(!gk.has_lookups());
    assert_eq!(gk.pair_value(GlyphId(1), GlyphId(2)), 0);

    // P2 #6: `cmap` Format 0 checks declared `length >= 262` and `length <= subtable.len()`.
    let mut f0 = vec![0u8; 262];
    f0[6 + b'A' as usize] = 7;
    f0[2..4].copy_from_slice(&100u16.to_be_bytes());
    assert_eq!(Cmap::map_subtable(&f0, b'A' as u32), None);
    f0[2..4].copy_from_slice(&300u16.to_be_bytes());
    assert_eq!(Cmap::map_subtable(&f0, b'A' as u32), None);
    f0[2..4].copy_from_slice(&262u16.to_be_bytes());
    assert_eq!(Cmap::map_subtable(&f0, b'A' as u32), Some(GlyphId(7)));

    // P2 #7: `name` falls back when a higher-ranked UTF-16BE record has odd (undecodable) length.
    let bad_win = [0x00u8, b'X', 0x00];
    let good_mac = b"Fallback";
    let mut name = Vec::new();
    push_u16(&mut name, 0);
    push_u16(&mut name, 2);
    push_u16(&mut name, 6 + 24);
    push_u16(&mut name, 3);
    push_u16(&mut name, 1);
    push_u16(&mut name, 0x0409);
    push_u16(&mut name, name_id::FAMILY);
    push_u16(&mut name, bad_win.len() as u16);
    push_u16(&mut name, 0);
    push_u16(&mut name, 1);
    push_u16(&mut name, 0);
    push_u16(&mut name, 0);
    push_u16(&mut name, name_id::FAMILY);
    push_u16(&mut name, good_mac.len() as u16);
    push_u16(&mut name, bad_win.len() as u16);
    name.extend_from_slice(&bad_win);
    name.extend_from_slice(good_mac);
    assert_eq!(Name::parse(&name).unwrap().family_name().as_deref(), Some("Fallback"));
}

// P3: `glyf` composite DAG expansion caps accumulated points at 65,536 while allowing a 65,536-point simple leaf.
#[test]
fn p3_glyf_composite_dag_point_cap_blocks_multi_gb_oom_while_allowing_65536_simple() {
    // 65,536 on-curve (0, 0) points via 256 repeated runs of 256 points (526 bytes total).
    let mut leaf = Vec::with_capacity(526);
    push_i16(&mut leaf, 1);
    for _ in 0..4 {
        push_i16(&mut leaf, 0);
    }
    push_u16(&mut leaf, u16::MAX);
    push_u16(&mut leaf, 0);
    // ON_CURVE | REPEAT | X_IS_SAME_OR_POSITIVE | Y_IS_SAME_OR_POSITIVE
    for _ in 0..256 {
        leaf.push(0x39);
        leaf.push(255);
    }

    let mut glyphs = vec![Vec::new(), leaf];
    for child in 1u16..=11 {
        let mut comp = Vec::with_capacity(22);
        push_i16(&mut comp, -1);
        for _ in 0..4 {
            push_i16(&mut comp, 0);
        }
        // ARGS_ARE_XY_VALUES | MORE_COMPONENTS
        push_u16(&mut comp, 0x0002 | 0x0020);
        push_u16(&mut comp, child);
        comp.extend_from_slice(&[0, 0]);
        // ARGS_ARE_XY_VALUES
        push_u16(&mut comp, 0x0002);
        push_u16(&mut comp, child);
        comp.extend_from_slice(&[0, 0]);
        glyphs.push(comp);
    }

    let num_glyphs = glyphs.len() as u16;
    let (loca, glyf) = build_loca_glyf(&glyphs);
    assert!(glyf.len() < 800);
    let sfnt = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(num_glyphs)),
        (tags::MAXP, build_maxp(num_glyphs)),
        (tags::HMTX, build_hmtx(&[(500, 0); 13])),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
    ]);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    let m = font.outline_glyph(GlyphId(1), &[], &mut scratch, &mut sink).unwrap();
    assert!(approx(m.advance_width, 500.0));
    assert_eq!(sink.cmds.len(), 65_537);

    // 2^11 leaves would be 134,217,728 points; rejected before emitting any commands.
    sink.cmds.clear();
    assert_eq!(
        font.outline_glyph(GlyphId(12), &[], &mut scratch, &mut sink).unwrap_err(),
        FontError::Overflow
    );
    assert!(sink.cmds.is_empty());

    // Scratch recovers cleanly after an overflow error.
    let empty = font.outline_glyph(GlyphId(0), &[], &mut scratch, &mut sink).unwrap();
    assert!(approx(empty.advance_width, 500.0));
    assert!(sink.cmds.is_empty());
}

// P3: non-finite / overflowing scales and CFF BCD `FontMatrix` infinities are rejected.
#[test]
fn p3_non_finite_scale_and_cff_bcd_infinity_rejected() {
    let cmd_is_finite = |cmd: &Cmd| match *cmd {
        Cmd::Move(x, y) | Cmd::Line(x, y) => x.is_finite() && y.is_finite(),
        Cmd::Quad(cx, cy, x, y) => {
            cx.is_finite() && cy.is_finite() && x.is_finite() && y.is_finite()
        }
        Cmd::Curve(a, b, c, d, x, y) => [a, b, c, d, x, y].into_iter().all(f32::is_finite),
        Cmd::Close => true,
    };

    let g_offset = build_simple(&[(10, 20), (110, 20), (110, 220)]);
    let g_origin = build_simple(&[(0, 0), (100, 0), (100, 100)]);
    let (loca, glyf) = build_loca_glyf(&[Vec::new(), g_offset, g_origin]);
    let sfnt = build_sfnt(vec![
        (tags::HEAD, build_head(1000)),
        (tags::HHEA, build_hhea(3)),
        (tags::MAXP, build_maxp(3)),
        (tags::HMTX, build_hmtx(&[(500, 0), (600, 10), (0, 0)])),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
    ]);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    for scale in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
        sink.cmds.clear();
        assert_eq!(
            font.outline_glyph_scaled(GlyphId(1), &[], scale, &mut scratch, &mut sink).unwrap_err(),
            FontError::Overflow
        );
        assert!(sink.cmds.is_empty());
    }

    // Zero advance/lsb starting at (0, 0): `ScaledSink` catches `100 * f32::MAX` overflow without emitting Inf/NaN.
    sink.cmds.clear();
    assert_eq!(
        font.outline_glyph_scaled(GlyphId(2), &[], f32::MAX, &mut scratch, &mut sink).unwrap_err(),
        FontError::Overflow
    );
    assert!(sink.cmds.iter().all(cmd_is_finite));

    // Empty glyph with non-zero advance rejects overflowing metric scaling.
    sink.cmds.clear();
    assert_eq!(
        font.outline_glyph_scaled(GlyphId(0), &[], f32::MAX, &mut scratch, &mut sink).unwrap_err(),
        FontError::Overflow
    );
    assert!(sink.cmds.is_empty());

    // Negative scale succeeds with ordered bounding box.
    sink.cmds.clear();
    let m = font.outline_glyph_scaled(GlyphId(1), &[], -0.5, &mut scratch, &mut sink).unwrap();
    assert_eq!(m.advance_width, -300.0);
    assert_eq!(m.lsb, -5.0);
    assert_eq!(
        m.bbox,
        Some(Rect {
            x_min: -55.0,
            y_min: -110.0,
            x_max: -5.0,
            y_max: -10.0,
        })
    );

    // Minimal valid CFF v1 table carrying a `FontMatrix` whose first entry is a BCD real.
    let make_cff = |bcd: &[u8]| {
        let top_len = 14 + bcd.len();
        let cs_off = 15 + top_len;
        let mut top = Vec::with_capacity(top_len);
        top.push(30);
        top.extend_from_slice(bcd);
        top.extend_from_slice(&[139; 5]);
        top.extend_from_slice(&[12, 7]);
        top.push(29);
        push_i32(&mut top, cs_off as i32);
        top.push(17);
        assert_eq!(top.len(), top_len);

        let mut cff = vec![1, 0, 4, 1, 0, 0, 0, 1, 1, 1, (top_len + 1) as u8];
        cff.extend_from_slice(&top);
        cff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        cff
    };

    // Valid `1e-3` confirms the fixture parses cleanly (no false positive from a bad header).
    let cff = make_cff(&[0x1C, 0x3F]);
    let valid = Cff::parse(&cff).unwrap();
    let fm = valid.font_matrix().unwrap();
    assert!((fm[0] - 0.001).abs() < 1e-6);
    assert_eq!(&fm[1..], &[0.0; 5]);

    // `1e999` overflows `f64` in `read_bcd_real`; `1e50` and `-1e50` overflow `f32` in `FontMatrix`.
    for bcd in [&[0x1B, 0x99, 0x9F][..], &[0x1B, 0x50, 0xFF][..], &[0xE1, 0xB5, 0x0F][..]] {
        let cff = make_cff(bcd);
        assert_eq!(Cff::parse(&cff).unwrap_err(), FontError::InvalidTable(tags::CFF));
    }
}
