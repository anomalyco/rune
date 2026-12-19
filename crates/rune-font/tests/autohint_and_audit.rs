mod common;

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
use common::{Cmd, Sink, base_tables, build_sfnt, pi16, pu16};
use common::{
    build_ext, build_layout, build_lookup, classdef1, cov1, cov2, gsub_multiple, gsub_single2,
    load_repo, pu32,
};
use rune_font::audit::{
    AuditSubtable, ChainedSequenceContext, ClassDef, Coverage, DeviceOrVariationIndex, Gdef, Gpos,
    Gsub, KernSubtableKind, LookupFlag, MarkBasePos, PairPos, PositionSubtables, SequenceContext,
    SinglePos, SubstitutionSubtables, Subtables, ValueFormat, ValueRecord, parse_device_table,
};
#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
use rune_font::hint::{AutoHintMetrics, autohint_points};
#[cfg(all(feature = "tt-hinting", feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
use rune_font::SFNT_OPENTYPE;
#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
use rune_font::{
    GlyphScratch, HintError, HintInstance, HintMode, HintProgram, SFNT_TRUETYPE,
    outline_glyph_hinted, outline_glyph_scaled,
};
use rune_font::{FontRef, GlyphClass, GlyphId, Kern, Tag, tags};

fn u16s(vals: &[u16]) -> Vec<u8> {
    vals.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn with_tail(head: &[u16], parts: &[&[u8]]) -> Vec<u8> {
    let mut o = u16s(head);
    for p in parts {
        o.extend_from_slice(p);
    }
    o
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn build_simple_glyf(contours: &[&[(i16, i16)]]) -> Vec<u8> {
    let (mut x0, mut y0, mut x1, mut y1) = (i16::MAX, i16::MAX, i16::MIN, i16::MIN);
    for &(x, y) in contours.iter().copied().flatten() {
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    let mut g = Vec::new();
    for v in [contours.len() as i16, x0, y0, x1, y1] {
        pi16(&mut g, v);
    }
    let mut total = 0u16;
    for c in contours {
        total += c.len() as u16;
        pu16(&mut g, total - 1);
    }
    pu16(&mut g, 0);
    g.resize(g.len() + usize::from(total), 0x01);
    let (mut px, mut py) = (0i16, 0i16);
    for &(x, _) in contours.iter().copied().flatten() {
        pi16(&mut g, x - px);
        px = x;
    }
    for &(_, y) in contours.iter().copied().flatten() {
        pi16(&mut g, y - py);
        py = y;
    }
    g.resize((g.len() + 3) & !3, 0);
    g
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn build_ttf(glyphs: &[Vec<u8>], cmap: &[(char, u16)], prog: Option<&[u8]>, os2: bool) -> Vec<u8> {
    let adv = vec![700u16; glyphs.len()];
    let mut tables = base_tables(glyphs.len() as u16, cmap, &adv);
    tables[0].1[50..52].copy_from_slice(&1u16.to_be_bytes());
    tables.retain(|(t, _)| *t != tags::MAXP);
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0001_0000);
    maxp.extend_from_slice(&u16s(&[
        glyphs.len() as u16,
        64,
        4,
        0,
        0,
        2,
        0,
        0,
        0,
        0,
        32,
        0,
        0,
        0,
    ]));
    tables.push((tags::MAXP, maxp));
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    for gl in glyphs {
        pu32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(gl);
    }
    pu32(&mut loca, glyf.len() as u32);
    tables.push((tags::LOCA, loca));
    tables.push((tags::GLYF, glyf));
    if os2 {
        let mut o = vec![0u8; 96];
        for (off, val) in [(0, 4i16), (68, 800), (70, -200), (86, 500), (88, 700)] {
            o[off..off + 2].copy_from_slice(&val.to_be_bytes());
        }
        tables.push((tags::OS2, o));
    }
    if let Some(d) = prog {
        tables.push((tags::FPGM, d.to_vec()));
        tables.push((tags::PREP, d.to_vec()));
    }
    build_sfnt(SFNT_TRUETYPE, tables)
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn collect_xy(cmds: &[Cmd]) -> (Vec<f32>, Vec<f32>) {
    let (mut xs, mut ys) = (Vec::new(), Vec::new());
    for c in cmds {
        match *c {
            Cmd::Move(x, y) | Cmd::Line(x, y) => {
                xs.push(x);
                ys.push(y);
            }
            Cmd::Quad(a, b, x, y) => {
                xs.extend_from_slice(&[a, x]);
                ys.extend_from_slice(&[b, y]);
            }
            Cmd::Curve(a, b, c, d, x, y) => {
                xs.extend_from_slice(&[a, c, x]);
                ys.extend_from_slice(&[b, d, y]);
            }
            Cmd::Close => {}
        }
    }
    (xs, ys)
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn h_glyph(lo: i16, hi: i16) -> Vec<u8> {
    build_simple_glyf(&[&[
        (100, 0),
        (100, 700),
        (200, 700),
        (200, hi),
        (500, hi),
        (500, 700),
        (600, 700),
        (600, 0),
        (500, 0),
        (500, lo),
        (200, lo),
        (200, 0),
    ]])
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn latin_glyphs() -> Vec<Vec<u8>> {
    let o = build_simple_glyf(&[
        &[(100, -18), (100, 718), (600, 718), (600, -18)],
        &[(190, 72), (510, 72), (510, 628), (190, 628)],
    ]);
    vec![
        Vec::new(),
        h_glyph(310, 400),
        o,
        h_glyph(350, 380),
        build_simple_glyf(&[&[(250, 350)]]),
    ]
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn unique_y(cmds: &[Cmd]) -> Vec<f32> {
    let (_, mut ys) = collect_xy(cmds);
    ys.sort_by(f32::total_cmp);
    ys.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
    ys
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn assert_same_x(a: &[Cmd], b: &[Cmd]) {
    let xa: Vec<u32> = collect_xy(a).0.into_iter().map(f32::to_bits).collect();
    let xb: Vec<u32> = collect_xy(b).0.into_iter().map(f32::to_bits).collect();
    assert_eq!(xa, xb);
}

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn autohint_snaps_baseline_cap_stems_and_preserves_x() {
    let data = build_ttf(
        &latin_glyphs(),
        &[('H', 1), ('O', 2), ('X', 3), ('Z', 4)],
        None,
        true,
    );
    let font = FontRef::from_data(&data).unwrap();
    let mut sc = GlyphScratch::new();
    for bad in [0.0, -4.0, f32::NAN, f32::INFINITY] {
        for mode in [HintMode::AutoLight, HintMode::AutoFallback] {
            let err = HintInstance::new(&font, bad, &[], mode).unwrap_err();
            assert_eq!(err, HintError::InvalidPpem);
        }
    }

    let inst = HintInstance::new(&font, 16.0, &[], HintMode::AutoLight).unwrap();
    assert_eq!(
        (inst.mode(), inst.effective_mode()),
        (HintMode::AutoLight, HintMode::AutoLight)
    );
    assert!(inst.uses_autohint() && inst.is_enabled());
    let am = inst.autohint_metrics().unwrap();
    assert!(am.suppresses_overshoot() && am.blue_zones().len() >= 3);

    let (mut sh, mut sr) = (Sink::default(), Sink::default());
    let mh = outline_glyph_hinted(&font, &inst, GlyphId(1), &mut sc, &mut sh).unwrap();
    let mr = outline_glyph_scaled(&font, GlyphId(1), &[], 0.016, &mut sc, &mut sr).unwrap();
    assert_eq!(mh.advance_width.to_bits(), mr.advance_width.to_bits());
    assert_same_x(&sh.cmds, &sr.cmds);
    let yh = unique_y(&sh.cmds);
    assert_eq!(yh.len(), 4);
    for (g, e) in yh.iter().zip([0.0_f32, 5.0, 6.0, 11.0]) {
        assert!((g - e).abs() < 1e-4, "got {yh:?}");
    }

    // Round 'O' overshoot (0.288 px < 0.75 px) snaps flat at 16 ppem; preserved at 60 ppem.
    let bo = outline_glyph_hinted(&font, &inst, GlyphId(2), &mut sc, &mut Sink::default())
        .unwrap()
        .bbox
        .unwrap();
    assert!(bo.y_min.abs() < 1e-4 && (bo.y_max - 11.0).abs() < 1e-4);
    let i60 = HintInstance::new(&font, 60.0, &[], HintMode::AutoLight).unwrap();
    assert!(!i60.autohint_metrics().unwrap().suppresses_overshoot());
    let bo60 = outline_glyph_hinted(&font, &i60, GlyphId(2), &mut sc, &mut Sink::default())
        .unwrap()
        .bbox
        .unwrap();
    assert!((bo60.y_min + 1.0).abs() < 1e-4 && (bo60.y_max - 43.0).abs() < 1e-4);

    // Thin 0.3 px crossbar at 10 ppem does not collapse to 0 px.
    let i10 = HintInstance::new(&font, 10.0, &[], HintMode::AutoLight).unwrap();
    let mut st = Sink::default();
    outline_glyph_hinted(&font, &i10, GlyphId(3), &mut sc, &mut st).unwrap();
    let yt = unique_y(&st.cmds);
    assert!(
        yt.len() >= 4 && yt[2] - yt[1] >= 1.0 - 1e-4,
        "collapsed: {yt:?}"
    );

    // Empty and single-point contours never panic.
    for gid in [GlyphId(0), GlyphId(4)] {
        let m = outline_glyph_hinted(&font, &inst, gid, &mut sc, &mut Sink::default()).unwrap();
        assert!(m.bbox.is_none());
    }
    let fb = AutoHintMetrics::from_units_per_em(1000, 16.0);
    autohint_points(&fb, &mut [], &[], &[]);
    let mut one = [(1.25_f32, 2.5_f32)];
    autohint_points(&fb, &mut one, &[true], &[(0, 1), (5, 2)]);
    assert_eq!(one, [(1.25, 2.5)]);
    let mut flat = [(0.0_f32, 3.3), (10.0, 3.3), (f32::NAN, 3.3)];
    autohint_points(&fb, &mut flat, &[], &[(0, 3)]);
    assert_eq!(flat[0].0.to_bits(), 0.0_f32.to_bits());
    // Stacked 0.25 px CW stems stay separated (>= 1 px each) after anchor merge (#4).
    let mut stk = [
        (0.0_f32, 0.0),
        (0.0, 0.25),
        (4.0, 0.25),
        (4.0, 0.0),
        (0.0, 0.25),
        (0.0, 0.5),
        (4.0, 0.5),
        (4.0, 0.25),
    ];
    autohint_points(
        &AutoHintMetrics::from_units_per_em(1000, 3.0),
        &mut stk,
        &[],
        &[(0, 4), (4, 8)],
    );
    assert!(
        (stk[1].1 - 1.0).abs() < 1e-4 && (stk[5].1 - 2.0).abs() < 1e-4,
        "{stk:?}"
    );
    // 0.80 px overshoot is not snapped flat when zone overshoot is ~0.60 px (#5).
    let o_big = build_simple_glyf(&[&[(100, -37), (100, 737), (600, 737), (600, -37)]]);
    let os_data = build_ttf(
        &[Vec::new(), h_glyph(310, 400), o_big],
        &[('H', 1), ('O', 2)],
        None,
        true,
    );
    let am2 = AutoHintMetrics::from_font(&FontRef::from_data(&os_data).unwrap(), 16.0, &[]);
    assert_eq!(am2.snap_blue(11.2 + 0.59, true), Some(11.0));
    assert_eq!(am2.snap_blue(11.2 + 0.80, true), None);
    let prog = HintProgram::parse(&font).unwrap();
    assert!(
        HintInstance::from_program(&prog, 16.0, &[], HintMode::AutoLight)
            .unwrap()
            .uses_autohint()
    );
}

#[cfg(all(feature = "tt-hinting", feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn autohint_fallback_dispatches_and_hints_bundled_inter() {
    let glyphs = latin_glyphs();
    let uh_data = build_ttf(&glyphs, &[('H', 1)], None, false);
    let uh = FontRef::from_data(&uh_data).unwrap();
    let mut sc = GlyphScratch::new();
    let ifb = HintInstance::new(&uh, 16.0, &[], HintMode::AutoFallback).unwrap();
    let ial = HintInstance::new(&uh, 16.0, &[], HintMode::AutoLight).unwrap();
    assert_eq!(
        (ifb.mode(), ifb.effective_mode()),
        (HintMode::AutoFallback, HintMode::AutoLight)
    );
    let (mut s1, mut s2) = (Sink::default(), Sink::default());
    outline_glyph_hinted(&uh, &ifb, GlyphId(1), &mut sc, &mut s1).unwrap();
    outline_glyph_hinted(&uh, &ial, GlyphId(1), &mut sc, &mut s2).unwrap();
    assert_eq!(s1.cmds, s2.cmds);

    // 0x00 = SVTCA[y] (zero-arg TrueType opcode).
    let ht_data = build_ttf(&glyphs, &[('H', 1)], Some(&[0x00]), false);
    let ht = FontRef::from_data(&ht_data).unwrap();
    let hfb = HintInstance::new(&ht, 16.0, &[], HintMode::AutoFallback).unwrap();
    assert!(!hfb.uses_autohint() && hfb.effective_mode() == HintMode::Vertical);

    let otto_data = build_sfnt(SFNT_OPENTYPE, base_tables(1, &[], &[500]));
    let otto = FontRef::from_data(&otto_data).unwrap();
    let ofb = HintInstance::new(&otto, 16.0, &[], HintMode::AutoFallback).unwrap();
    assert!(ofb.uses_autohint() && ofb.is_enabled() && ofb.effective_mode() == HintMode::AutoLight);

    let inter_data = load_repo("crates/rune-text-fonts/assets/Inter-Regular.ttf");
    let inter = FontRef::from_data(&inter_data).unwrap();
    let fb = HintInstance::new(&inter, 16.0, &[], HintMode::AutoFallback).unwrap();
    let vt = HintInstance::new(&inter, 16.0, &[], HintMode::Vertical).unwrap();
    let al = HintInstance::new(&inter, 16.0, &[], HintMode::AutoLight).unwrap();
    assert!(!fb.uses_autohint() && al.uses_autohint());
    let cmap = inter.cmap().unwrap();
    let scale = 16.0 / f32::from(inter.head().unwrap().units_per_em);
    for ch in "HOeg0".chars() {
        let gid = cmap.map(ch).unwrap();
        let (mut sf, mut sv, mut sa, mut sr): (Sink, Sink, Sink, Sink) = Default::default();
        outline_glyph_hinted(&inter, &fb, gid, &mut sc, &mut sf).unwrap();
        outline_glyph_hinted(&inter, &vt, gid, &mut sc, &mut sv).unwrap();
        assert_eq!(sf.cmds, sv.cmds);
        let ma = outline_glyph_hinted(&inter, &al, gid, &mut sc, &mut sa).unwrap();
        let mr = outline_glyph_scaled(&inter, gid, &[], scale, &mut sc, &mut sr).unwrap();
        assert_eq!(ma.advance_width.to_bits(), mr.advance_width.to_bits());
        assert_same_x(&sa.cmds, &sr.cmds);
        if ch == 'H' {
            let b = ma.bbox.unwrap();
            assert!((b.y_min - b.y_min.round()).abs() < 1e-4);
            assert!((b.y_max - b.y_max.round()).abs() < 1e-4);
        }
    }
}

#[test]
fn kern_subtables_format0_format2_flags_and_fail_closed() {
    let f0 = u16s(&[0, 26, 0x0001, 2, 12, 1, 0, 1, 2, (-40i16) as u16, 3, 4, 25]);
    // Format 2: header 6 B, body 8 B, left @14 (8 B), right @22 (8 B), array @30 (8 B).
    let f2 = u16s(&[
        0,
        38,
        0x0201,
        4,
        14,
        22,
        30,
        10,
        2,
        30,
        34,
        20,
        2,
        0,
        2,
        0,
        (-15i16) as u16,
        (-30i16) as u16,
        10,
    ]);
    let vcs = u16s(&[0, 14, 0x0004, 0, 0, 0, 0]);
    let ot = with_tail(&[0, 3], &[&f0, &f2, &vcs]);
    let kern = Kern::parse(&ot).unwrap();
    let subs: Vec<_> = kern.subtables().map(Result::unwrap).collect();
    assert!(!kern.is_aat() && kern.subtable_count() == 3 && subs.len() == 3);
    assert!(subs[0].is_horizontal() && !subs[0].is_cross_stream() && !subs[0].is_state_machine());
    let KernSubtableKind::Format0(t0) = subs[0].kind().unwrap() else {
        panic!()
    };
    assert_eq!((t0.len(), t0.pairs().len()), (2, 2));
    assert_eq!(t0.kerning(GlyphId(1), GlyphId(2)), Some(-40));
    assert_eq!(t0.kerning(GlyphId(3), GlyphId(4)), Some(25));
    assert_eq!(t0.kerning(GlyphId(2), GlyphId(1)), None);
    let KernSubtableKind::Format2(t2) = subs[1].kind().unwrap() else {
        panic!()
    };
    assert_eq!(
        (t2.row_width(), t2.left_class_table().first_glyph()),
        (4, GlyphId(10))
    );
    assert_eq!(t2.kerning(GlyphId(10), GlyphId(21)), Some(-15));
    assert_eq!(t2.kerning(GlyphId(11), GlyphId(20)), Some(-30));
    assert_eq!(t2.kerning(GlyphId(11), GlyphId(21)), Some(10));
    assert_eq!(t2.kerning(GlyphId(99), GlyphId(20)), None);
    assert!(subs[2].is_vertical() && subs[2].is_cross_stream() && !subs[2].is_variable());

    // Apple AAT v1: state machine (format 1) + vertical/cross-stream/variable format 3.
    let mut aat = Vec::new();
    for v in [0x0001_0000u32, 2, 12] {
        pu32(&mut aat, v);
    }
    aat.extend_from_slice(&u16s(&[0x0001, 0, 0, 0]));
    pu32(&mut aat, 10);
    aat.extend_from_slice(&u16s(&[0xE003, 7, 0]));
    let ak = Kern::parse(&aat).unwrap();
    let asubs: Vec<_> = ak.subtables().map(Result::unwrap).collect();
    assert!(ak.is_aat() && asubs[0].is_horizontal() && asubs[0].is_state_machine());
    assert!(matches!(
        asubs[0].kind().unwrap(),
        KernSubtableKind::Format1(_)
    ));
    assert!(asubs[1].is_vertical() && asubs[1].is_cross_stream() && asubs[1].is_variable());
    assert_eq!(asubs[1].tuple_index(), 7);
    assert!(matches!(
        asubs[1].kind().unwrap(),
        KernSubtableKind::Format3(_)
    ));

    let trunc = with_tail(&[0, 2], &[&vcs]);
    let mut it = Kern::parse(&trunc).unwrap().subtables();
    assert!(it.next().unwrap().is_ok() && it.next().unwrap().is_err() && it.next().is_none());
    let short = u16s(&[0, 1, 0, 4, 0x0001]);
    let mut it = Kern::parse(&short).unwrap().subtables();
    assert!(it.next().unwrap().is_err() && it.next().is_none());
    let mut zkern = vec![0u8; 4 + 65_536];
    zkern[3] = 1;
    assert!(
        Kern::parse(&zkern)
            .unwrap()
            .subtables()
            .next()
            .unwrap()
            .is_err()
    );
    for bad in [
        &[0, 1, 0, 14, 0x0001, 5, 0, 0, 0][..],
        &[0, 1, 0, 14, 0x0201, 2, 4, 14, 14],
        &[0, 1, 0, 24, 0x0201, 0, 14, 18, 22, 0, 0, 0, 0, 0],
        &[0, 1, 0, 24, 0x0201, 3, 14, 18, 22, 0, 0, 0, 0, 0],
        &[0, 1, 0, 22, 0x0201, 2, 14, 18, 22, 0, 0, 0, 0],
        &[0, 1, 0, 26, 0x0201, 2, 14, 18, 24, 0, 0, 1, 1, 2, 0],
        &[0, 1, 0, 28, 0x0201, 4, 14, 20, 24, 1, 1, 26, 0, 0, 0, 0],
        &[0, 1, 0, 28, 0x0201, 4, 14, 20, 24, 1, 1, 0, 0, 0, 0, 0],
    ] {
        let raw = u16s(bad);
        let sub = Kern::parse(&raw)
            .unwrap()
            .subtables()
            .next()
            .unwrap()
            .unwrap();
        assert!(sub.kind().is_err());
    }
    let mut many = u16s(&[0, 65]);
    for _ in 0..65 {
        many.extend_from_slice(&vcs);
    }
    let mut it = Kern::parse(&many).unwrap().subtables();
    assert!((0..64).all(|_| it.next().unwrap().is_ok()));
    assert!(it.next().unwrap().is_err() && it.next().is_none());
}

fn check_all<'a, T: AuditSubtable<'a>>(subs: Subtables<'a, T>) {
    for item in subs.iter() {
        assert!(item.is_ok());
    }
}

#[test]
fn audit_gdef_gsub_gpos_and_truncations() {
    let (gcd, mac) = (classdef1(1, &[1, 3]), classdef1(2, &[5]));
    let gd_bytes = with_tail(&[1, 0, 12, 0, 0, (12 + gcd.len()) as u16], &[&gcd, &mac]);
    let gd = Gdef::parse(&gd_bytes).unwrap();
    assert_eq!(gd.glyph_class(GlyphId(1)), GlyphClass::Base);
    assert!(gd.is_mark(GlyphId(2)) && gd.mark_class(GlyphId(2)) == 5);
    assert!(Gdef::parse(&gd_bytes[..10]).is_err());
    assert!(Gdef::parse(&u16s(&[1, 2, 0, 0, 0, 0])).is_err());
    assert!(Gdef::parse(&u16s(&[1, 2, 0, 0, 0, 0, 14])).is_err());
    assert!(Gdef::parse(&with_tail(&[1, 2, 0, 0, 0, 0, 14, 1, 1, 0, 8], &[&[0]])).is_err());
    assert!(ClassDef::parse(&u16s(&[9, 0])).is_err());
    assert!(ClassDef::parse(&u16s(&[2, 1, 5, 3, 1])).is_err());
    assert!(ClassDef::parse(&u16s(&[2, 2, 1, 5, 1, 5, 8, 2])).is_err());
    assert!(Coverage::parse(&u16s(&[1, 2, 1])).is_err());
    assert!(Coverage::parse(&u16s(&[2, 1, 10, 11, 65535])).is_err());
    assert!(Coverage::parse(&u16s(&[2, 2, 1, 5, 0, 5, 8, 5])).is_err());

    let c1 = cov1(&[1]);
    let s1 = with_tail(&[1, 6, 3], &[&cov1(&[10])]);
    let s2 = gsub_single2(&[10], &[20]);
    let mult = gsub_multiple(10, &[11, 12]);
    let lig = with_tail(&[1, 8, 1, 14], &[&c1, &u16s(&[1, 4, 3, 2, 2])]);
    let sc1 = with_tail(&[1, 8, 1, 14], &[&c1, &u16s(&[1, 4, 2, 1, 2, 0, 0])]);
    let sc2 = with_tail(
        &[2, 12, 22, 2, 0, 34],
        &[
            &cov2(&[(1, 3, 0)]),
            &classdef1(1, &[0, 1, 2]),
            &u16s(&[1, 4, 2, 1, 2, 0, 1]),
        ],
    );
    let sc3 = with_tail(&[3, 2, 1, 14, 20, 0, 0], &[&c1, &cov1(&[2])]);
    let cc1 = with_tail(
        &[1, 8, 1, 14],
        &[&c1, &u16s(&[1, 4, 1, 4, 2, 2, 1, 5, 1, 0, 0])],
    );
    let cc2 = with_tail(
        &[2, 16, 22, 22, 22, 2, 0, 30],
        &[
            &cov1(&[5]),
            &classdef1(5, &[1]),
            &u16s(&[1, 4, 0, 1, 1, 1, 1, 0, 0]),
        ],
    );
    let cc3 = with_tail(&[3, 1, 20, 1, 20, 1, 20, 1, 0, 0], &[&cov1(&[7])]);
    let rc = with_tail(&[1, 16, 1, 16, 1, 16, 1, 9], &[&cov1(&[8])]);
    let lookups = vec![
        build_lookup(1, LookupFlag::IGNORE_MARKS.bits(), None, &[&s1, &s2]),
        build_lookup(2, 0, None, &[&mult]),
        build_lookup(3, 0, None, &[&mult]),
        build_lookup(4, LookupFlag::IGNORE_BASE_GLYPHS.bits(), None, &[&lig]),
        build_lookup(5, 0, None, &[&sc1, &sc2, &sc3]),
        build_lookup(6, 0, None, &[&cc1, &cc2, &cc3]),
        build_lookup(8, 0, None, &[&rc]),
        build_lookup(7, 0, None, &[&build_ext(1, &s1)]),
        build_lookup(7, 0, None, &[]),
    ];
    let mut fv = u16s(&[1, 0]);
    for v in [1u32, 0, 16] {
        pu32(&mut fv, v);
    }
    fv.extend_from_slice(&u16s(&[1, 0, 1, 0]));
    pu32(&mut fv, 12);
    fv.extend_from_slice(&u16s(&[0, 1, 1]));
    let gsub_bytes = build_layout(&[(tags::LIGA, &[0])], &lookups, Some(&fv));
    let gsub = Gsub::parse(&gsub_bytes).unwrap();
    let sel = gsub.script_list().unwrap().select(&[tags::LATN]).unwrap();
    assert!(sel.is_fallback && sel.tag == tags::DFLT && gsub.has_feature_variations());
    let fv0 = gsub.feature_variations().unwrap().unwrap().get(0).unwrap();
    let af0 = fv0
        .feature_table_substitution()
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap();
    assert_eq!(
        af0.alternate_feature()
            .unwrap()
            .lookup_list_indices()
            .first(),
        Some(1)
    );
    let ll = gsub.lookup_list().unwrap();
    let at = |i| ll.get(i).unwrap().subtables().unwrap();
    let SubstitutionSubtables::Single(subs) = at(0) else {
        panic!()
    };
    let (g10, g13, g20) = (GlyphId(10), GlyphId(13), GlyphId(20));
    assert_eq!(subs.get(0).unwrap().apply(g10).unwrap(), Some(g13));
    assert_eq!(subs.get(1).unwrap().apply(g10).unwrap(), Some(g20));
    assert!(matches!(at(1), SubstitutionSubtables::Multiple(_)));
    let SubstitutionSubtables::Alternate(subs) = at(2) else {
        panic!()
    };
    assert_eq!(subs.get(0).unwrap().alternate_set(0).unwrap().len(), 2);
    let SubstitutionSubtables::Ligature(subs) = at(3) else {
        panic!()
    };
    let ls = subs.get(0).unwrap().ligature_sets().get(0).unwrap();
    let l0 = ls.ligatures().get(0).unwrap();
    assert_eq!(
        (l0.ligature_glyph(), l0.component_glyph_ids().first()),
        (GlyphId(3), Some(GlyphId(2)))
    );
    let SubstitutionSubtables::Contextual(subs) = at(4) else {
        panic!()
    };
    let SequenceContext::Format2(f2) = subs.get(1).unwrap() else {
        panic!()
    };
    assert!(f2.class_seq_rule_sets().get(0).unwrap().is_none());
    assert!(f2.class_seq_rule_sets().get(1).unwrap().is_some());
    assert!(matches!(subs.get(0).unwrap(), SequenceContext::Format1(_)));
    assert!(matches!(subs.get(2).unwrap(), SequenceContext::Format3(_)));
    let SubstitutionSubtables::ChainContextual(cs) = at(5) else {
        panic!()
    };
    assert!(matches!(
        cs.get(0).unwrap(),
        ChainedSequenceContext::Format1(_)
    ));
    assert!(matches!(
        cs.get(1).unwrap(),
        ChainedSequenceContext::Format2(_)
    ));
    assert!(matches!(
        cs.get(2).unwrap(),
        ChainedSequenceContext::Format3(_)
    ));
    assert!(matches!(at(6), SubstitutionSubtables::Reverse(_)));
    assert!(matches!(at(7), SubstitutionSubtables::Single(_)));
    assert!(matches!(at(8), SubstitutionSubtables::EmptyExtension));

    assert!(Gsub::parse(&gsub_bytes[..12]).is_err());
    assert!((0..10).all(|n| Gsub::parse(&gsub_bytes[..n]).is_err()));
    let mfs = build_lookup(1, LookupFlag::USE_MARK_FILTERING_SET.bits(), None, &[]);
    assert!(
        Gsub::parse(&build_layout(&[], &[mfs], None))
            .unwrap()
            .lookup_list()
            .unwrap()
            .get(0)
            .is_err()
    );
    let mix = build_lookup(7, 0, None, &[&build_ext(1, &s1), &build_ext(2, &mult)]);
    let bad_mix = build_layout(&[], &[mix], None);
    let ml = Gsub::parse(&bad_mix).unwrap().lookup_list().unwrap();
    assert!(ml.get(0).unwrap().subtables().is_err());
    let bad_sr = with_tail(&[1, 8, 1, 14], &[&c1, &u16s(&[1, 4, 0, 0])]);
    let SequenceContext::Format1(bf1) = SequenceContext::parse(&bad_sr, tags::GSUB).unwrap() else {
        panic!()
    };
    assert!(
        bf1.seq_rule_sets()
            .get(0)
            .unwrap()
            .unwrap()
            .seq_rules()
            .get(0)
            .is_err()
    );

    let sp1 = with_tail(
        &[1, 12, 0x0045, 12, (-20i16) as u16, 18],
        &[&c1, &u16s(&[1, 2, 0x8000])],
    );
    let sp2 = with_tail(
        &[2, 10, 0x0040, 1, 16],
        &[&cov1(&[2]), &u16s(&[10, 12, 2, 0x1230])],
    );
    let pp1 = with_tail(
        &[1, 12, 0x0044, 0, 1, 18],
        &[&c1, &u16s(&[1, 2, (-45i16) as u16, 8, 4, 0, 0x8000])],
    );
    let pp2 = with_tail(
        &[2, 24, 4, 0, 30, 30, 2, 2, 0, 0, 0, (-30i16) as u16],
        &[&c1, &classdef1(1, &[1])],
    );
    let curs = with_tail(&[1, 10, 1, 0, 0], &[&c1]);
    let mark = with_tail(&[1, 12, 12, 1, 18, 18], &[&c1, &u16s(&[0])]);
    let gl = vec![
        build_lookup(1, 0, None, &[&sp1, &sp2]),
        build_lookup(2, 0, None, &[&pp1, &pp2]),
        build_lookup(3, 0, None, &[&curs]),
        build_lookup(4, 0, None, &[&mark]),
        build_lookup(5, 0, None, &[&mark]),
        build_lookup(6, 0, None, &[&mark]),
        build_lookup(7, 0, None, &[&sc3]),
        build_lookup(8, 0, None, &[&cc3]),
        build_lookup(9, 0, None, &[&build_ext(2, &pp1)]),
        build_lookup(9, 0, None, &[]),
    ];
    let gpos_bytes = build_layout(&[(tags::KERN, &[1])], &gl, None);
    let gll = Gpos::parse(&gpos_bytes).unwrap().lookup_list().unwrap();
    let PositionSubtables::Single(subs) = gll.get(0).unwrap().subtables().unwrap() else {
        panic!()
    };
    let p0 = subs.get(0).unwrap();
    let vr = p0.get(GlyphId(1)).unwrap().unwrap();
    assert!(matches!(p0, SinglePos::Format1 { .. }));
    assert!(
        p0.value_format()
            .intersects(ValueFormat::ANY_DEVICE_OR_VARIDX)
            && vr.has_device_tables()
    );
    assert_eq!((vr.x_placement, vr.x_advance), (12, -20));
    let vi = Some(DeviceOrVariationIndex::VariationIndex { outer: 1, inner: 2 });
    assert_eq!(
        parse_device_table(p0.data(), vr.x_advance_device).unwrap(),
        vi
    );
    let p1 = subs.get(1).unwrap();
    let dev = parse_device_table(
        p1.data(),
        p1.get(GlyphId(2)).unwrap().unwrap().x_advance_device,
    )
    .unwrap();
    assert!(matches!(
        dev,
        Some(DeviceOrVariationIndex::Device {
            start_size: 10,
            end_size: 12,
            delta_format: 2,
            ..
        })
    ));
    let PositionSubtables::Pair(subs) = gll.get(1).unwrap().subtables().unwrap() else {
        panic!()
    };
    let PairPos::Format1(f1) = subs.get(0).unwrap() else {
        panic!()
    };
    let ps = f1.pair_set(0).unwrap();
    let rec = ps.get(0).unwrap();
    assert_eq!((rec.second_glyph, rec.value1.x_advance), (GlyphId(2), -45));
    assert_eq!(
        parse_device_table(ps.data(), rec.value1.x_advance_device).unwrap(),
        Some(DeviceOrVariationIndex::VariationIndex { outer: 4, inner: 0 })
    );
    let PairPos::Format2(f2) = subs.get(1).unwrap() else {
        panic!()
    };
    assert_eq!(f2.values(1, 1).unwrap()[0].x_advance, -30);
    assert!(f2.values(2, 0).is_err());
    for i in 2..=9 {
        match gll.get(i).unwrap().subtables().unwrap() {
            PositionSubtables::Cursive(s) => check_all(s),
            PositionSubtables::MarkToBase(s) => check_all(s),
            PositionSubtables::MarkToLig(s) => check_all(s),
            PositionSubtables::MarkToMark(s) => check_all(s),
            _ => {}
        }
    }
    assert_eq!(parse_device_table(&[], 0).unwrap(), None);
    assert!(parse_device_table(&u16s(&[0, 12, 10, 1]), 2).is_err());
    assert!(parse_device_table(&u16s(&[0, 10, 12, 4]), 2).is_err());
    assert!(parse_device_table(&u16s(&[0, 10, 12, 2]), 2).is_err());
    assert!(
        MarkBasePos::parse_subtable(
            &with_tail(&[1, 12, 12, 1, 18, 18], &[&c1, &u16s(&[2])]),
            tags::GPOS
        )
        .is_err()
    );
    assert!(ValueFormat::from_raw(0x0100).is_err() && ValueFormat(0x0100).byte_len().is_err());
    assert!(ValueRecord::parse(&[], 0, ValueFormat(0x0100)).is_err());
    assert!(SinglePos::parse_subtable(&with_tail(&[1, 6, 0x0100], &[&c1]), tags::GPOS).is_err());
}

#[test]
fn audit_walks_bundled_fonts_cleanly() {
    for rel in [
        "crates/rune-text-fonts/assets/Inter-Regular.ttf",
        "crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf",
        "themes/opencode/assets/fonts/InterVariable.ttf",
    ] {
        let data = load_repo(rel);
        let font = FontRef::from_data(&data).unwrap();
        assert!(Gdef::from_font(&font).unwrap().is_some(), "{rel}");
        let gsub = Gsub::from_font(&font).unwrap().unwrap();
        assert!(
            gsub.script_list()
                .unwrap()
                .select(&[Tag::new(*b"latn")])
                .is_some(),
            "{rel}"
        );
        for rec in gsub.feature_list().unwrap().iter() {
            assert!(rec.feature().is_ok());
        }
        for l in gsub.lookup_list().unwrap().iter() {
            match l.unwrap().subtables().unwrap() {
                SubstitutionSubtables::Single(s) => check_all(s),
                SubstitutionSubtables::Multiple(s) => check_all(s),
                SubstitutionSubtables::Alternate(s) => check_all(s),
                SubstitutionSubtables::Ligature(s) => check_all(s),
                SubstitutionSubtables::Contextual(s) => check_all(s),
                SubstitutionSubtables::ChainContextual(s) => check_all(s),
                SubstitutionSubtables::Reverse(s) => check_all(s),
                SubstitutionSubtables::EmptyExtension => {}
            }
        }
        let gpos = Gpos::from_font(&font).unwrap().unwrap();
        for l in gpos.lookup_list().unwrap().iter() {
            match l.unwrap().subtables().unwrap() {
                PositionSubtables::Single(s) => check_all(s),
                PositionSubtables::Pair(s) => check_all(s),
                PositionSubtables::Cursive(s) => check_all(s),
                PositionSubtables::MarkToBase(s) => check_all(s),
                PositionSubtables::MarkToLig(s) => check_all(s),
                PositionSubtables::MarkToMark(s) => check_all(s),
                PositionSubtables::Contextual(s) => check_all(s),
                PositionSubtables::ChainContextual(s) => check_all(s),
                PositionSubtables::EmptyExtension => {}
            }
        }
    }
}
