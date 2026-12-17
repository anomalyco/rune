use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::be::{F2Dot14, GlyphId, Tag, tags};
use crate::error::FontError;
use crate::sfnt::{FontRef, SFNT_TRUETYPE};

fn pu16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn pi16s(o: &mut Vec<u8>, vs: &[i16]) {
    for &v in vs {
        o.extend_from_slice(&v.to_be_bytes());
    }
}
fn pu24(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8]);
}
fn pu32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn build_sfnt(mut tables: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    tables.sort_unstable_by_key(|(t, _)| t.to_u32());
    let mut out = Vec::new();
    pu32(&mut out, SFNT_TRUETYPE);
    pu16(&mut out, tables.len() as u16);
    out.extend_from_slice(&[0u8; 6]);
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(&tag.to_bytes());
        pu32(&mut out, 0);
        pu32(&mut out, off as u32);
        pu32(&mut out, data.len() as u32);
        off += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize((out.len() + 3) & !3, 0);
    }
    out
}

fn rect_glyph(x0: i16, y0: i16, x1: i16, y1: i16) -> Vec<u8> {
    let mut g = Vec::new();
    pi16s(&mut g, &[1, x0, y0, x1, y1, 3, 0]);
    g.extend_from_slice(&[0x01; 4]);
    pi16s(&mut g, &[x0, x1 - x0, 0, x0 - x1, y0, 0, y1 - y0, y0 - y1]);
    g
}

fn base_font_tables(upem: u16, glyphs: &[Option<&[u8]>]) -> Vec<(Tag, Vec<u8>)> {
    let n = glyphs.len() as u16;
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&upem.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[34..36].copy_from_slice(&n.to_be_bytes());
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0000_5000);
    pu16(&mut maxp, n);
    let mut hmtx = Vec::new();
    for entry in glyphs {
        let lsb = entry
            .filter(|b| b.len() >= 4)
            .map_or(0, |b| i16::from_be_bytes([b[2], b[3]]));
        pi16s(&mut hmtx, &[500, lsb]);
    }
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    for entry in glyphs {
        pu32(&mut loca, glyf.len() as u32);
        if let Some(bytes) = entry {
            glyf.extend_from_slice(bytes);
            glyf.resize((glyf.len() + 1) & !1, 0);
        }
    }
    pu32(&mut loca, glyf.len() as u32);
    vec![
        (tags::HEAD, head),
        (tags::HHEA, hhea),
        (tags::MAXP, maxp),
        (tags::HMTX, hmtx),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
    ]
}

fn build_ivs(deltas: &[i16]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu32(&mut out, 12);
    pu16(&mut out, 1);
    pu32(&mut out, 22);
    pi16s(
        &mut out,
        &[1, 1, 0, 16_384, 16_384, deltas.len() as i16, 1, 1, 0],
    );
    pi16s(&mut out, deltas);
    out
}

fn build_colr(
    version: u16,
    v0_bases: &[(u16, u16, u16)],
    v0_layers: &[(u16, u16)],
    v1_bases: &[(u16, usize)],
    v1_layers: &[usize],
    clips: &[(u16, u16, Vec<u8>)],
    ivs: Option<&[u8]>,
    paints: &[u8],
) -> Vec<u8> {
    let mut out = vec![0u8; if version == 0 { 14 } else { 34 }];
    let v0_bo = if v0_bases.is_empty() {
        0
    } else {
        out.len() as u32
    };
    for &(g, f, c) in v0_bases {
        pi16s(&mut out, &[g as i16, f as i16, c as i16]);
    }
    let v0_lo = if v0_layers.is_empty() {
        0
    } else {
        out.len() as u32
    };
    for &(g, p) in v0_layers {
        pi16s(&mut out, &[g as i16, p as i16]);
    }
    let bgl_off = if v1_bases.is_empty() {
        0
    } else {
        out.len() as u32
    };
    if !v1_bases.is_empty() {
        pu32(&mut out, v1_bases.len() as u32);
        out.resize(out.len() + v1_bases.len() * 6, 0);
    }
    let ll_off = if v1_layers.is_empty() {
        0
    } else {
        out.len() as u32
    };
    if !v1_layers.is_empty() {
        pu32(&mut out, v1_layers.len() as u32);
        out.resize(out.len() + v1_layers.len() * 4, 0);
    }
    let cl_off = if clips.is_empty() {
        0
    } else {
        out.len() as u32
    };
    if !clips.is_empty() {
        out.push(1);
        pu32(&mut out, clips.len() as u32);
        let mut box_off = 5 + clips.len() * 7;
        for (s, e, data) in clips {
            pi16s(&mut out, &[*s as i16, *e as i16]);
            pu24(&mut out, box_off as u32);
            box_off += data.len();
        }
        for (_, _, data) in clips {
            out.extend_from_slice(data);
        }
    }
    let ivs_off = ivs.map_or(0, |b| {
        let off = out.len() as u32;
        out.extend_from_slice(b);
        off
    });
    let paint_base = out.len();
    out.extend_from_slice(paints);
    for (i, &(gid, rel)) in v1_bases.iter().enumerate() {
        let pos = bgl_off as usize + 4 + i * 6;
        out[pos..pos + 2].copy_from_slice(&gid.to_be_bytes());
        out[pos + 2..pos + 6]
            .copy_from_slice(&((paint_base + rel - bgl_off as usize) as u32).to_be_bytes());
    }
    for (i, &rel) in v1_layers.iter().enumerate() {
        let pos = ll_off as usize + 4 + i * 4;
        out[pos..pos + 4]
            .copy_from_slice(&((paint_base + rel - ll_off as usize) as u32).to_be_bytes());
    }
    out[0..2].copy_from_slice(&version.to_be_bytes());
    out[2..4].copy_from_slice(&(v0_bases.len() as u16).to_be_bytes());
    out[4..8].copy_from_slice(&v0_bo.to_be_bytes());
    out[8..12].copy_from_slice(&v0_lo.to_be_bytes());
    out[12..14].copy_from_slice(&(v0_layers.len() as u16).to_be_bytes());
    if version >= 1 {
        for (idx, val) in [bgl_off, ll_off, cl_off, 0, ivs_off]
            .into_iter()
            .enumerate()
        {
            out[14 + idx * 4..18 + idx * 4].copy_from_slice(&val.to_be_bytes());
        }
    }
    out
}

fn colr1(bases: &[(u16, usize)], layers: &[usize], paints: &[u8]) -> Vec<u8> {
    build_colr(1, &[], &[], bases, layers, &[], None, paints)
}

fn push_solid(p: &mut Vec<u8>, pal: u16, alpha_raw: i16) -> usize {
    let off = p.len();
    p.push(2);
    pi16s(p, &[pal as i16, alpha_raw]);
    off
}

fn push_stop(p: &mut Vec<u8>, off_raw: i16, pal: u16, alpha_raw: i16, vb: Option<u32>) {
    pi16s(p, &[off_raw, pal as i16, alpha_raw]);
    if let Some(base) = vb {
        pu32(p, base);
    }
}

#[derive(Clone, Debug, PartialEq)]
enum OwnedBrush {
    Solid(u16, f32),
    Linear(Point2D, Point2D, Vec<ColorStop>, Extend),
    Radial(Point2D, f32, Point2D, f32, Vec<ColorStop>, Extend),
    Sweep(Point2D, f32, f32, Vec<ColorStop>, Extend),
}

impl From<Brush<'_>> for OwnedBrush {
    fn from(b: Brush<'_>) -> Self {
        match b {
            Brush::Solid {
                palette_index,
                alpha,
            } => Self::Solid(palette_index, alpha),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => Self::Linear(p0, p1, color_stops.to_vec(), extend),
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => Self::Radial(c0, r0, c1, r1, color_stops.to_vec(), extend),
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => Self::Sweep(c0, start_angle, end_angle, color_stops.to_vec(), extend),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Event {
    PushTransform(Affine2D),
    PopTransform,
    PushClipGlyph(GlyphId),
    PushClipBox(ClipBox),
    PopClip,
    Fill(OwnedBrush),
    FillGlyph(GlyphId, Option<Affine2D>, OwnedBrush),
    PushLayer(CompositeMode),
    PopLayer,
}

#[derive(Default)]
struct Recorder {
    events: Vec<Event>,
    t: (usize, usize),
    c: (usize, usize),
    l: (usize, usize),
}

impl Recorder {
    fn assert_balanced(&self) {
        assert_eq!(self.t.0, self.t.1, "unbalanced transforms");
        assert_eq!(self.c.0, self.c.1, "unbalanced clips");
        assert_eq!(self.l.0, self.l.1, "unbalanced layers");
    }
}

impl ColorPainter for Recorder {
    fn push_transform(&mut self, t: Affine2D) {
        self.t.0 += 1;
        self.events.push(Event::PushTransform(t));
    }
    fn pop_transform(&mut self) {
        self.t.1 += 1;
        self.events.push(Event::PopTransform);
    }
    fn push_clip_glyph(&mut self, gid: GlyphId) {
        self.c.0 += 1;
        self.events.push(Event::PushClipGlyph(gid));
    }
    fn push_clip_box(&mut self, cb: ClipBox) {
        self.c.0 += 1;
        self.events.push(Event::PushClipBox(cb));
    }
    fn pop_clip(&mut self) {
        self.c.1 += 1;
        self.events.push(Event::PopClip);
    }
    fn fill(&mut self, brush: Brush<'_>) {
        self.events.push(Event::Fill(brush.into()));
    }
    fn fill_glyph(&mut self, gid: GlyphId, t: Option<Affine2D>, brush: Brush<'_>) {
        self.events.push(Event::FillGlyph(gid, t, brush.into()));
    }
    fn push_layer(&mut self, mode: CompositeMode) {
        self.l.0 += 1;
        self.events.push(Event::PushLayer(mode));
    }
    fn pop_layer(&mut self) {
        self.l.1 += 1;
        self.events.push(Event::PopLayer);
    }
}

#[test]
fn cpal_palette_slice_matches_bgra_records_and_bounds() {
    let mut raw = Vec::new();
    pi16s(&mut raw, &[0, 2, 2, 3]);
    pu32(&mut raw, 16);
    pi16s(&mut raw, &[0, 1]);
    raw.extend_from_slice(&[1, 2, 3, 255, 10, 20, 30, 128, 40, 50, 60, 64]);
    let cpal = Cpal::parse(&raw).unwrap();
    assert_eq!(cpal.palette_slice(0), Some(&raw[16..24]));
    assert_eq!(cpal.palette_slice(1), Some(&raw[20..28]));
    assert_eq!(cpal.palette_slice(2), None);
    assert_eq!(
        cpal.palette(1).unwrap().collect::<Vec<_>>(),
        vec![
            Rgba8 {
                r: 30,
                g: 20,
                b: 10,
                a: 128
            },
            Rgba8 {
                r: 60,
                g: 50,
                b: 40,
                a: 64
            },
        ]
    );
}

#[test]
fn colr_v0_paint_bounds_and_missing_table() {
    let (g1, g2) = (rect_glyph(10, -20, 110, 80), rect_glyph(50, 0, 210, 200));
    let base = base_font_tables(1000, &[None, Some(&g1), Some(&g2), None]);
    let no_colr = build_sfnt(base.clone());
    let f_none = FontRef::from_data(&no_colr).unwrap();
    let mut rec = Recorder::default();
    assert_eq!(
        Colr::paint_glyph(&f_none, GlyphId(3), &[], &mut rec),
        Ok(false)
    );
    assert_eq!(
        Colr::glyph_bounds(&f_none, GlyphId(3), Some(100.0), &[]),
        None
    );

    let mut tables = base;
    tables.push((
        tags::COLR,
        build_colr(
            0,
            &[(3, 0, 2)],
            &[(1, 0), (2, FOREGROUND_PALETTE_INDEX)],
            &[],
            &[],
            &[],
            None,
            &[],
        ),
    ));
    let bytes = build_sfnt(tables);
    let font = FontRef::from_data(&bytes).unwrap();
    assert_eq!(
        Colr::paint_glyph(&font, GlyphId(0), &[], &mut rec),
        Ok(false)
    );
    assert_eq!(
        Colr::paint_glyph(&font, GlyphId(3), &[], &mut rec),
        Ok(true)
    );
    assert_eq!(
        rec.events,
        vec![
            Event::FillGlyph(GlyphId(1), None, OwnedBrush::Solid(0, 1.0)),
            Event::FillGlyph(
                GlyphId(2),
                None,
                OwnedBrush::Solid(FOREGROUND_PALETTE_INDEX, 1.0)
            ),
        ]
    );
    let u = Colr::glyph_bounds(&font, GlyphId(3), None, &[]).unwrap();
    assert_eq!(
        (u.x_min, u.y_min, u.x_max, u.y_max),
        (10.0, -20.0, 210.0, 200.0)
    );
    let s = Colr::glyph_bounds(&font, GlyphId(3), Some(100.0), &[]).unwrap();
    assert!(
        approx(s.x_min, 1.0)
            && approx(s.y_min, -2.0)
            && approx(s.x_max, 21.0)
            && approx(s.y_max, 20.0)
    );
    assert_eq!(Colr::glyph_bounds(&font, GlyphId(3), Some(0.0), &[]), None);
    assert_eq!(
        Colr::glyph_bounds(&font, GlyphId(3), Some(f32::NAN), &[]),
        None
    );
}

#[test]
fn colr_v1_prefers_v1_clip_box_and_var_deltas() {
    let ivs = build_ivs(&[100, -50, 200, 150, 4096]);
    let mut p = Vec::new();
    p.push(10);
    pu24(&mut p, 6);
    pu16(&mut p, 2);
    p.push(3);
    pi16s(&mut p, &[5, 8_192]);
    pu32(&mut p, 4);
    let mut clip2 = vec![2u8];
    pi16s(&mut clip2, &[0, 0, 500, 500]);
    pu32(&mut clip2, 0);

    let mut tables = base_font_tables(1000, &[None, None, None]);
    tables.push((
        tags::COLR,
        build_colr(
            1,
            &[(1, 0, 1)],
            &[(2, 9)],
            &[(1, 0)],
            &[],
            &[(1, 1, clip2)],
            Some(&ivs),
            &p,
        ),
    ));
    let bytes = build_sfnt(tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let mut rec = Recorder::default();
    assert_eq!(
        Colr::paint_glyph(&font, GlyphId(1), &[F2Dot14::ONE], &mut rec),
        Ok(true)
    );
    rec.assert_balanced();
    assert_eq!(
        rec.events,
        vec![
            Event::PushClipBox(ClipBox {
                x_min: 100.0,
                y_min: -50.0,
                x_max: 700.0,
                y_max: 650.0
            }),
            Event::FillGlyph(GlyphId(2), None, OwnedBrush::Solid(5, 0.75)),
            Event::PopClip,
        ]
    );
    let b = Colr::glyph_bounds(&font, GlyphId(1), Some(50.0), &[F2Dot14::ONE]).unwrap();
    assert!(
        approx(b.x_min, 5.0)
            && approx(b.y_min, -2.5)
            && approx(b.x_max, 35.0)
            && approx(b.y_max, 32.5)
    );
}

#[test]
fn colr_v1_transforms_rotate_skew_scale_and_folding() {
    let mut p = Vec::new();
    // g1: PaintGlyph(1) -> Translate(10, 20) -> RotateAroundCenter(90 deg, 2, 3) -> Solid
    p.push(10);
    pu24(&mut p, 6);
    pu16(&mut p, 1);
    p.push(14);
    pu24(&mut p, 8);
    pi16s(&mut p, &[10, 20]);
    p.push(26);
    pu24(&mut p, 10);
    pi16s(&mut p, &[8_192, 2, 3]);
    push_solid(&mut p, 0, 16_384);

    // g2: SkewAroundCenter(45 deg, 0, 0, 10) -> ScaleUniformAroundCenter(0.5, 4, 8) -> Transform(I) -> Solid
    let root2 = p.len();
    p.push(30);
    pu24(&mut p, 12);
    pi16s(&mut p, &[4_096, 0, 0, 10]);
    p.push(22);
    pu24(&mut p, 10);
    pi16s(&mut p, &[8_192, 4, 8]);
    let t_off = p.len();
    p.push(12);
    pu24(&mut p, 7);
    pu24(&mut p, 12);
    push_solid(&mut p, 1, 16_384);
    assert_eq!(p.len(), t_off + 12);
    for v in [65_536u32, 0, 0, 65_536, 0, 0] {
        pu32(&mut p, v);
    }

    let buf = colr1(&[(1, 0), (2, root2)], &[], &p);
    let c = Colr::parse(&buf).unwrap();
    let mut rec = Recorder::default();
    assert_eq!(c.paint(GlyphId(1), &[], &mut rec), Ok(true));
    let Event::FillGlyph(GlyphId(1), Some(t), OwnedBrush::Solid(0, alpha)) = &rec.events[0] else {
        panic!("expected folded fill_glyph");
    };
    assert!(approx(*alpha, 1.0));
    let (cx, cy) = t.apply(2.0, 3.0);
    let (px, py) = t.apply(3.0, 3.0);
    assert!(approx(cx, 12.0) && approx(cy, 23.0) && approx(px, 12.0) && approx(py, 24.0));

    let mut rec2 = Recorder::default();
    assert_eq!(c.paint(GlyphId(2), &[], &mut rec2), Ok(true));
    rec2.assert_balanced();
    assert_eq!(rec2.t.0, 3);
    let Event::PushTransform(skew) = rec2.events[0] else {
        panic!("expected skew");
    };
    assert!(approx(skew.xy, -1.0) && approx(skew.dx, 10.0) && approx(skew.dy, 0.0));
    let Event::PushTransform(scale) = rec2.events[1] else {
        panic!("expected scale");
    };
    assert!(approx(scale.xx, 0.5) && approx(scale.dx, 2.0) && approx(scale.dy, 4.0));
    assert_eq!(super::brush::tan_pi(0.5), 0.0);
    assert_eq!(super::brush::tan_pi(-0.5), 0.0);
    let near_pole = f32::from_bits(0.5_f32.to_bits() - 1);
    assert!((super::brush::tan_pi(near_pole) - 10_680_707.0).abs() < 16.0);
}

#[test]
fn colr_v1_gradients_var_color_line_and_sweep_angles() {
    let ivs = build_ivs(&[4_096, -8_192]);
    let mut p = Vec::new();
    // 1. VarLinearGradient skewed P1=(100,50), P2=(0,100), VarColorLine unsorted stops
    let lin = p.len();
    p.push(5);
    pu24(&mut p, 20);
    pi16s(&mut p, &[0, 0, 100, 50, 0, 100]);
    pu32(&mut p, 0xFFFF_FFFF);
    p.push(1);
    pu16(&mut p, 2);
    push_stop(&mut p, 12_288, 2, 16_384, Some(0xFFFF_FFFF));
    push_stop(&mut p, 0, 1, 16_384, Some(0)); // offset += 0.25, alpha -= 0.5

    // 2. Degenerate collinear LinearGradient -> Solid
    let deg = p.len();
    p.push(4);
    pu24(&mut p, 16);
    pi16s(&mut p, &[0, 0, 50, 0, 100, 0]);
    p.push(0);
    pu16(&mut p, 1);
    push_stop(&mut p, 0, 7, 16_384, None);

    // 3. RadialGradient with stops [0.5, 1.5]
    let rad = p.len();
    p.push(6);
    pu24(&mut p, 16);
    pi16s(&mut p, &[0, 0, 10, 100, 0, 30]);
    p.push(0);
    pu16(&mut p, 2);
    push_stop(&mut p, 8_192, 0, 16_384, None);
    push_stop(&mut p, 24_576, 1, 16_384, None);

    // 4. SweepGradient: -1.0..=-0.5 (0..=90 deg CCW) -> 270..=360 deg CW reversed stops
    let sweep = p.len();
    p.push(8);
    pu24(&mut p, 12);
    pi16s(&mut p, &[50, 60, -16_384, -8_192]);
    p.push(0);
    pu16(&mut p, 2);
    push_stop(&mut p, 0, 10, 16_384, None);
    push_stop(&mut p, 16_384, 20, 16_384, None);

    // 5. SweepGradient equal angles with Repeat -> non-rendering
    let sweep_nr = p.len();
    p.push(8);
    pu24(&mut p, 12);
    pi16s(&mut p, &[0, 0, 0, 0]);
    p.push(1);
    pu16(&mut p, 2);
    push_stop(&mut p, 0, 0, 16_384, None);
    push_stop(&mut p, 16_384, 1, 16_384, None);

    // 6. Zero-range Pad LinearGradient (two distinct stops at 0.5) -> non-coincident hard transition
    let pad_zr = p.len();
    p.push(4);
    pu24(&mut p, 16);
    pi16s(&mut p, &[0, 0, 100, 0, 0, 100]);
    p.push(0);
    pu16(&mut p, 2);
    push_stop(&mut p, 8_192, 3, 16_384, None);
    push_stop(&mut p, 8_192, 4, 16_384, None);

    let bases = [
        (1, lin),
        (2, deg),
        (3, rad),
        (4, sweep),
        (5, sweep_nr),
        (6, pad_zr),
    ];
    let buf = build_colr(1, &[], &[], &bases, &[], &[], Some(&ivs), &p);
    let c = Colr::parse(&buf).unwrap();

    let mut r = Recorder::default();
    c.paint(GlyphId(1), &[F2Dot14::ONE], &mut r).unwrap();
    let Event::Fill(OwnedBrush::Linear(p0, p1, stops, Extend::Repeat)) = &r.events[0] else {
        panic!("expected linear");
    };
    assert!(approx(p0.x, 25.0) && approx(p1.x, 75.0) && stops[0].palette_index == 1);
    assert!(
        approx(stops[0].stop_offset, 0.0)
            && approx(stops[0].alpha, 0.5)
            && approx(stops[1].stop_offset, 1.0)
    );

    let mut r = Recorder::default();
    c.paint(GlyphId(2), &[], &mut r).unwrap();
    assert_eq!(r.events, vec![Event::Fill(OwnedBrush::Solid(7, 1.0))]);

    let mut r = Recorder::default();
    c.paint(GlyphId(3), &[], &mut r).unwrap();
    let Event::Fill(OwnedBrush::Radial(c0, r0, c1, r1, stops, Extend::Pad)) = &r.events[0] else {
        panic!("expected radial");
    };
    assert!(approx(c0.x, 50.0) && approx(*r0, 20.0) && approx(c1.x, 150.0) && approx(*r1, 40.0));
    assert!(approx(stops[0].stop_offset, 0.0) && approx(stops[1].stop_offset, 1.0));

    let mut r = Recorder::default();
    c.paint(GlyphId(4), &[], &mut r).unwrap();
    let Event::Fill(OwnedBrush::Sweep(sc, sa, ea, stops, Extend::Pad)) = &r.events[0] else {
        panic!("expected sweep");
    };
    assert!(approx(sc.x, 50.0) && approx(sc.y, 60.0) && approx(*sa, 270.0) && approx(*ea, 360.0));
    assert_eq!((stops[0].palette_index, stops[1].palette_index), (20, 10));

    let mut r = Recorder::default();
    c.paint(GlyphId(5), &[], &mut r).unwrap();
    assert!(r.events.is_empty());

    let mut r = Recorder::default();
    c.paint(GlyphId(6), &[], &mut r).unwrap();
    let Event::Fill(OwnedBrush::Linear(p0, p1, stops, Extend::Pad)) = &r.events[0] else {
        panic!("expected pad linear");
    };
    assert!(approx(p0.x, 50.0) && approx(p0.y, 0.0) && approx(p1.x, 150.0) && approx(p1.y, 0.0));
    assert_eq!(
        stops.iter().map(|s| s.palette_index).collect::<Vec<_>>(),
        vec![3, 4, 4]
    );
    assert!(
        approx(stops[0].stop_offset, 0.0)
            && approx(stops[1].stop_offset, 0.0)
            && approx(stops[2].stop_offset, 1.0)
    );
}

#[test]
fn colr_v1_composite_all_28_modes() {
    for mode_u8 in 0u8..=27 {
        let p = [
            32, 0, 0, 8, mode_u8, 0, 0, 13, 2, 0, 1, 64, 0, 2, 0, 2, 64, 0,
        ];
        let (res, rec) = run_c1(&[], &p);
        assert_eq!(res, Ok(true));
        rec.assert_balanced();
        assert_eq!(rec.events[0], Event::PushLayer(CompositeMode::SrcOver));
        assert_eq!(rec.events[1], Event::Fill(OwnedBrush::Solid(2, 1.0)));
        let Event::PushLayer(mode) = rec.events[2] else {
            panic!("expected PushLayer");
        };
        assert_eq!(mode as u8, mode_u8);
        assert_eq!(rec.events[3], Event::Fill(OwnedBrush::Solid(1, 1.0)));
    }
}

fn run_c1(layers: &[usize], paints: &[u8]) -> (Result<bool, FontError>, Recorder) {
    let mut rec = Recorder::default();
    let raw = colr1(&[(1, 0)], layers, paints);
    let res = Colr::parse(&raw).unwrap().paint(GlyphId(1), &[], &mut rec);
    (res, rec)
}

#[test]
fn colr_v1_cycles_diamond_depth_cap_and_error_unwinding() {
    // 1. Direct self-loop on PaintTranslate (offset 0).
    let (res, rec) = run_c1(&[], &[14, 0, 0, 0, 0, 1, 0, 1]);
    assert_eq!(res, Err(FontError::CompositeDepthExceeded));
    rec.assert_balanced();

    // 2. Mutual ColrGlyph cycle 1 -> 2 -> 1 with ClipBox on glyph 1.
    let mut cb = vec![1u8];
    pi16s(&mut cb, &[0, 0, 10, 10]);
    let raw = build_colr(
        1,
        &[],
        &[],
        &[(1, 0), (2, 3)],
        &[],
        &[(1, 1, cb)],
        None,
        &[11, 0, 2, 11, 0, 1],
    );
    let mut rec = Recorder::default();
    assert_eq!(
        Colr::parse(&raw).unwrap().paint(GlyphId(1), &[], &mut rec),
        Err(FontError::CompositeDepthExceeded)
    );
    rec.assert_balanced();
    assert_eq!(rec.c.0, 2);

    // 3. Shared acyclic diamond succeeds; 16-level binary diamond bomb hits MAX_COLR_NODES.
    let mut dag = vec![1, 2, 0, 0, 0, 0];
    let shared = push_solid(&mut dag, 3, 16_384);
    let (res, rec) = run_c1(&[shared, shared], &dag);
    assert_eq!((res, rec.events.len()), (Ok(true), 2));

    let (mut bomb, mut bomb_layers) = (Vec::new(), Vec::new());
    for level in 0u32..16 {
        let next_off = bomb.len() + 6;
        bomb.extend_from_slice(&[1, 2]);
        pu32(&mut bomb, level * 2);
        bomb_layers.extend_from_slice(&[next_off, next_off]);
    }
    push_solid(&mut bomb, 0, 16_384);
    assert_eq!(
        run_c1(&bomb_layers, &bomb).0,
        Err(FontError::CompositeDepthExceeded)
    );

    // 4. Exact MAX_COLR_DEPTH (64 nodes) passes; MAX_COLR_DEPTH + 1 fails with balanced stack.
    for (n, expect) in [
        (MAX_COLR_DEPTH - 1, Ok(true)),
        (MAX_COLR_DEPTH, Err(FontError::CompositeDepthExceeded)),
    ] {
        let mut chain = Vec::new();
        for _ in 0..n {
            chain.extend_from_slice(&[14, 0, 0, 8, 0, 1, 0, 0]);
        }
        push_solid(&mut chain, 0, 16_384);
        let (res, rec) = run_c1(&[], &chain);
        rec.assert_balanced();
        assert_eq!(res, expect);
    }

    // 5. ColrLayers self-cycle, Composite bg/src unwind, and PaintGlyph clip fallback.
    assert_eq!(
        run_c1(&[0], &[1, 1, 0, 0, 0, 0]).0,
        Err(FontError::CompositeDepthExceeded)
    );

    let (res, rec) = run_c1(&[], &[32, 0, 0, 8, 3, 0, 0, 13, 2, 0, 0, 64, 0, 11, 0, 99]);
    assert_eq!((res, rec.l), (Err(FontError::InvalidGlyphId), (1, 1)));

    let (res, rec) = run_c1(&[], &[32, 0, 0, 8, 13, 0, 0, 11, 11, 0, 99, 2, 0, 0, 64, 0]);
    assert_eq!((res, rec.l), (Err(FontError::InvalidGlyphId), (2, 2)));

    let (res, rec) = run_c1(
        &[12],
        &[10, 0, 0, 6, 0, 4, 1, 1, 0, 0, 0, 0, 2, 0, 2, 64, 0],
    );
    assert_eq!(res, Ok(true));
    rec.assert_balanced();
    assert_eq!(
        rec.events,
        vec![
            Event::PushClipGlyph(GlyphId(4)),
            Event::Fill(OwnedBrush::Solid(2, 1.0)),
            Event::PopClip
        ]
    );
}
