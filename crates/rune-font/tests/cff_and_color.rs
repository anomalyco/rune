mod common;

use common::{
    Cmd, Sink, approx, base_tables, build_ivs, build_layout, build_lookup, build_sfnt, cff_index,
    cs_int, emit_dict_i32, gsub_single2, pi16, pi32, pu16, pu24, pu32,
};
use rune_font::{
    Cff, Cff2, Colr, CompositeMode, Cpal, Extend, F2Dot14, FOREGROUND_PALETTE_INDEX, FontError,
    FontRef, Gdef, GlyphId, GlyphScratch, Gpos, Gsub, MAX_SUBR_DEPTH, Paint, Rgba8, SFNT_OPENTYPE,
    Vhea, Vmtx, outline_glyph, outline_glyph_scaled, tags,
};

fn build_cff1_simple(charstrings: &[&[u8]], global_subrs: &[&[u8]], local_subrs: &[&[u8]]) -> Vec<u8> {
    let cs_idx = cff_index(charstrings, false);
    let ls_idx = cff_index(local_subrs, false);
    let gs_idx = cff_index(global_subrs, false);
    let name_idx = cff_index(&[b"Test"], false);
    let str_idx = cff_index(&[], false);

    let mut priv_dict = Vec::new();
    emit_dict_i32(&mut priv_dict, 6);
    priv_dict.push(19);

    let top_len = 17;
    let top_idx_len = cff_index(&[&vec![0u8; top_len]], false).len();
    let cs_off = 4 + name_idx.len() + top_idx_len + str_idx.len() + gs_idx.len();
    let priv_off = cs_off + cs_idx.len();

    let mut top = Vec::new();
    emit_dict_i32(&mut top, cs_off as i32);
    top.push(17);
    emit_dict_i32(&mut top, priv_dict.len() as i32);
    emit_dict_i32(&mut top, priv_off as i32);
    top.push(18);
    assert_eq!(top.len(), top_len);

    let mut out = vec![1, 0, 4, 4];
    for s in [
        name_idx.as_slice(),
        &cff_index(&[&top], false),
        &str_idx,
        &gs_idx,
        &cs_idx,
        &priv_dict,
        &ls_idx,
    ] {
        out.extend_from_slice(s);
    }
    out
}

fn build_cff1_cid(charstrings: &[&[u8]], subrs0: &[&[u8]], subrs1: &[&[u8]], fd_select: &[u8]) -> Vec<u8> {
    let cs_idx = cff_index(charstrings, false);
    let ls0 = cff_index(subrs0, false);
    let ls1 = cff_index(subrs1, false);
    let mut p0 = Vec::new();
    emit_dict_i32(&mut p0, 6);
    p0.push(19);
    let p1 = p0.clone();

    let name_idx = cff_index(&[b"Cid"], false);
    let str_idx = cff_index(&[], false);
    let gs_idx = cff_index(&[], false);
    let top_idx_len = cff_index(&[&[0u8; 25]], false).len();
    let fda_len = cff_index(&[&[0u8; 11], &[0u8; 11]], false).len();
    let cs_off = 4 + name_idx.len() + top_idx_len + str_idx.len() + gs_idx.len();
    let fds_off = cs_off + cs_idx.len();
    let fda_off = fds_off + fd_select.len();
    let p0_off = fda_off + fda_len;
    let p1_off = p0_off + p0.len() + ls0.len();

    let mut top = vec![139, 139, 139, 12, 30];
    emit_dict_i32(&mut top, cs_off as i32);
    top.push(17);
    emit_dict_i32(&mut top, fda_off as i32);
    top.extend_from_slice(&[12, 36]);
    emit_dict_i32(&mut top, fds_off as i32);
    top.extend_from_slice(&[12, 37]);

    let make_fd = |off: usize| {
        let mut fd = Vec::new();
        emit_dict_i32(&mut fd, 6);
        emit_dict_i32(&mut fd, off as i32);
        fd.push(18);
        fd
    };
    let (fd0, fd1) = (make_fd(p0_off), make_fd(p1_off));
    let mut out = vec![1, 0, 4, 4];
    for s in [
        name_idx.as_slice(),
        &cff_index(&[&top], false),
        &str_idx,
        &gs_idx,
        &cs_idx,
        fd_select,
        &cff_index(&[&fd0, &fd1], false),
        &p0,
        &ls0,
        &p1,
        &ls1,
    ] {
        out.extend_from_slice(s);
    }
    out
}

fn build_cff2(charstrings: &[&[u8]], ivs: &[u8]) -> Vec<u8> {
    let gs_idx = cff_index(&[], true);
    let cs_idx = cff_index(charstrings, true);
    let mut priv_d = vec![139, 22, 139, 140, 140, 23, 20];
    let subrs_rel = priv_d.len() + 6;
    emit_dict_i32(&mut priv_d, subrs_rel as i32);
    priv_d.push(19);
    let ls_idx = cff_index(&[], true);

    let top_len = 19;
    let fda_len = cff_index(&[&[0u8; 11]], true).len();
    let cs_off = 5 + top_len + gs_idx.len();
    let fda_off = cs_off + cs_idx.len();
    let priv_off = fda_off + fda_len;
    let vs_off = priv_off + priv_d.len() + ls_idx.len();

    let mut top = Vec::new();
    emit_dict_i32(&mut top, cs_off as i32);
    top.push(17);
    emit_dict_i32(&mut top, fda_off as i32);
    top.extend_from_slice(&[12, 36]);
    emit_dict_i32(&mut top, vs_off as i32);
    top.push(24);
    assert_eq!(top.len(), top_len);

    let mut fd0 = Vec::new();
    emit_dict_i32(&mut fd0, priv_d.len() as i32);
    emit_dict_i32(&mut fd0, priv_off as i32);
    fd0.push(18);

    let mut out = vec![2, 0, 5];
    pu16(&mut out, top_len as u16);
    for s in [top.as_slice(), &gs_idx, &cs_idx, &cff_index(&[&fd0], true), &priv_d, &ls_idx] {
        out.extend_from_slice(s);
    }
    pu16(&mut out, ivs.len() as u16);
    out.extend_from_slice(ivs);
    out
}

#[test]
fn cff1_all_ops_subrs_and_depth_cap() {
    let g0 = vec![149, 14]; // width=10, endchar
    let mut g1 = Vec::new();
    for v in [20, 0, 50] { cs_int(&mut g1, v); }
    g1.push(1); // hstem (1 stem + width)
    for v in [10, 20] { cs_int(&mut g1, v); }
    g1.extend_from_slice(&[19, 0xC0]); // hintmask (implicit vstem -> 2 stems -> 1 mask byte)
    g1.extend_from_slice(&[20, 0xC0]); // cntrmask
    for v in [10, 20] { cs_int(&mut g1, v); }
    g1.push(21); // rmoveto (10, 20)
    for v in [100, 50] { cs_int(&mut g1, v); }
    g1.push(6); // hlineto
    cs_int(&mut g1, -20);
    g1.push(7); // vlineto
    for v in [10, 0, 20, 10, 0, 30] { cs_int(&mut g1, v); }
    g1.push(8); // rrcurveto
    g1.push(14);

    let mut g2 = Vec::new();
    g2.push(255);
    pi32(&mut g2, 0x000A_8000); // 10.5
    g2.push(22); // hmoveto
    for v in [10, 20, 30, 40] { cs_int(&mut g2, v); }
    g2.push(27); // hhcurveto
    for v in [10, 20, 30, 40, 5] { cs_int(&mut g2, v); }
    g2.push(31); // hvcurveto (5 args)
    for v in [10, 20, 30, 40] { cs_int(&mut g2, v); }
    g2.push(30); // vhcurveto
    for v in [10, 20, 30, 40] { cs_int(&mut g2, v); }
    g2.push(26); // vvcurveto
    for v in [1, 2, 3, 4, 5, 6, 7, 8] { cs_int(&mut g2, v); }
    g2.push(24); // rcurveline
    for v in [1, 2, 3, 4, 5, 6, 7, 8] { cs_int(&mut g2, v); }
    g2.push(25); // rlinecurve
    g2.push(14);

    let mut g3 = Vec::new();
    cs_int(&mut g3, 0);
    g3.push(4); // vmoveto
    for v in [10, 10, 5, 10, 10, 10, 10] { cs_int(&mut g3, v); }
    g3.extend_from_slice(&[12, 34]); // hflex
    for v in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 50] { cs_int(&mut g3, v); }
    g3.extend_from_slice(&[12, 35]); // flex
    for v in [10, 2, 10, 3, 10, 10, 10, -5, 10] { cs_int(&mut g3, v); }
    g3.extend_from_slice(&[12, 36]); // hflex1
    for v in [10, 1, 10, 1, 10, 1, 10, 1, 10, 1, 10] { cs_int(&mut g3, v); }
    g3.extend_from_slice(&[12, 37]); // flex1
    g3.push(14);

    let mut locals: Vec<Vec<u8>> = Vec::new();
    for i in 0..=MAX_SUBR_DEPTH {
        let mut s = Vec::new();
        if i < MAX_SUBR_DEPTH {
            cs_int(&mut s, (i as i32 + 1) - 107);
            s.push(10);
        } else {
            cs_int(&mut s, -107);
            s.push(29);
        }
        s.push(11);
        locals.push(s);
    }
    let mut gs0 = Vec::new();
    cs_int(&mut gs0, 99);
    gs0.extend_from_slice(&[6, 11]);

    let call_local = |idx: i32| {
        let mut g = Vec::new();
        cs_int(&mut g, 0);
        g.push(22);
        cs_int(&mut g, idx - 107);
        g.extend_from_slice(&[10, 14]);
        g
    };
    let g4 = call_local(0); // depth 12 (> 10)
    let g5 = call_local(1); // depth 11 (> 10)
    let g6 = call_local(2); // depth 10 (exact max)

    let local_refs: Vec<&[u8]> = locals.iter().map(Vec::as_slice).collect();
    let cff = build_cff1_simple(&[&g0, &g1, &g2, &g3, &g4, &g5, &g6], &[&gs0], &local_refs);
    let mut tables = base_tables(7, &[], &[500, 600, 700, 500, 500, 500, 500]);
    tables.push((tags::CFF, cff));
    let sfnt = build_sfnt(SFNT_OPENTYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    assert!(font.has_cff());
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    assert!(outline_glyph(&font, GlyphId(0), &[], &mut scratch, &mut sink).unwrap().bbox.is_none());
    let m1 = outline_glyph(&font, GlyphId(1), &[], &mut scratch, &mut sink).unwrap();
    assert!(approx(m1.advance_width, 600.0));
    assert_eq!(sink.cmds[0], Cmd::Move(10.0, 20.0));
    assert_eq!(sink.cmds[1], Cmd::Line(110.0, 20.0));
    assert_eq!(sink.cmds[2], Cmd::Line(110.0, 70.0));
    assert_eq!(sink.cmds[3], Cmd::Line(110.0, 50.0));
    assert_eq!(sink.cmds[4], Cmd::Curve(120.0, 50.0, 140.0, 60.0, 140.0, 90.0));
    assert_eq!(sink.cmds[5], Cmd::Close);

    sink.cmds.clear();
    let m2 = outline_glyph_scaled(&font, GlyphId(2), &[], 2.0, &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.cmds[0], Cmd::Move(21.0, 0.0));
    assert!(approx(m2.advance_width, 1400.0));

    sink.cmds.clear();
    outline_glyph(&font, GlyphId(3), &[], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.cmds.iter().filter(|c| matches!(c, Cmd::Curve(..))).count(), 8);

    for bad in [GlyphId(4), GlyphId(5)] {
        sink.cmds.clear();
        assert_eq!(
            outline_glyph(&font, bad, &[], &mut scratch, &mut sink).unwrap_err(),
            FontError::SubroutineDepthExceeded
        );
    }
    sink.cmds.clear();
    outline_glyph(&font, GlyphId(6), &[], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.cmds[1], Cmd::Line(99.0, 0.0));
}

#[test]
fn cff1_cid_fdselect_formats_0_and_3() {
    let mut call = Vec::new();
    cs_int(&mut call, 0);
    call.push(22);
    cs_int(&mut call, -107);
    call.extend_from_slice(&[10, 14]);
    let mut s0 = Vec::new();
    cs_int(&mut s0, 11);
    s0.extend_from_slice(&[6, 11]);
    let mut s1 = Vec::new();
    cs_int(&mut s1, 77);
    s1.extend_from_slice(&[6, 11]);

    let cff0 = build_cff1_cid(&[&call, &call, &call], &[&s0], &[&s1], &[0, 0, 1, 1]);
    let p0 = Cff::parse(&cff0).unwrap();
    assert!(p0.is_cid());
    let mut sink = Sink::default();
    p0.outline_glyph(GlyphId(0), &mut sink).unwrap();
    assert_eq!(sink.cmds[1], Cmd::Line(11.0, 0.0));
    sink.cmds.clear();
    p0.outline_glyph(GlyphId(2), &mut sink).unwrap();
    assert_eq!(sink.cmds[1], Cmd::Line(77.0, 0.0));

    let fds3 = [3, 0, 2, 0, 0, 0, 0, 2, 1, 0, 3];
    let cff3 = build_cff1_cid(&[&call, &call, &call], &[&s0], &[&s1], &fds3);
    let p3 = Cff::parse(&cff3).unwrap();
    sink.cmds.clear();
    p3.outline_glyph(GlyphId(1), &mut sink).unwrap();
    assert_eq!(sink.cmds[1], Cmd::Line(11.0, 0.0));
    sink.cmds.clear();
    p3.outline_glyph(GlyphId(2), &mut sink).unwrap();
    assert_eq!(sink.cmds[1], Cmd::Line(77.0, 0.0));
}

#[test]
fn cff2_variable_blend_and_vsindex() {
    let mut g0 = Vec::new();
    for v in [100, 40, 1] { cs_int(&mut g0, v); }
    g0.extend_from_slice(&[16, 22]); // blend -> hmoveto
    cs_int(&mut g0, 1);
    g0.push(15); // vsindex 1
    for v in [50, 20, 60, 1] { cs_int(&mut g0, v); }
    g0.extend_from_slice(&[16, 6]); // blend -> hlineto

    let ivs = build_ivs(&[0], &[(0, 0)]);
    let mut tables = base_tables(1, &[], &[500]);
    tables.push((tags::CFF2, build_cff2(&[&g0], &ivs)));
    let sfnt = build_sfnt(SFNT_OPENTYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    outline_glyph(&font, GlyphId(0), &[], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.cmds, vec![Cmd::Move(100.0, 0.0), Cmd::Line(150.0, 0.0), Cmd::Close]);
    sink.cmds.clear();
    outline_glyph(&font, GlyphId(0), &[F2Dot14::from_f32(0.5)], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.cmds, vec![Cmd::Move(120.0, 0.0), Cmd::Line(180.0, 0.0), Cmd::Close]);
    sink.cmds.clear();
    outline_glyph(&font, GlyphId(0), &[F2Dot14::ONE], &mut scratch, &mut sink).unwrap();
    assert_eq!(sink.cmds, vec![Cmd::Move(140.0, 0.0), Cmd::Line(270.0, 0.0), Cmd::Close]);
}

#[test]
fn vhea_vmtx_cpal_colr_and_fuzz() {
    let mut vhea_b = vec![0u8; 36];
    vhea_b[0..4].copy_from_slice(&0x0001_1000u32.to_be_bytes());
    vhea_b[4..6].copy_from_slice(&500i16.to_be_bytes());
    vhea_b[34..36].copy_from_slice(&2u16.to_be_bytes());
    let mut vmtx_b = Vec::new();
    pu16(&mut vmtx_b, 900); pi16(&mut vmtx_b, 50);
    pu16(&mut vmtx_b, 1000); pi16(&mut vmtx_b, 80);
    pi16(&mut vmtx_b, 120);
    let vhea = Vhea::parse(&vhea_b).unwrap();
    let vmtx = Vmtx::parse(&vmtx_b, vhea.number_of_long_ver_metrics, 3).unwrap();
    assert_eq!(vmtx.v_metrics(GlyphId(0)), Some((900, 50)));
    assert_eq!(vmtx.v_metrics(GlyphId(2)), Some((1000, 120)));
    assert_eq!(vmtx.v_metrics(GlyphId(3)), None);

    let mut cpal_b = Vec::new();
    for v in [0u16, 2, 1, 2] { pu16(&mut cpal_b, v); }
    pu32(&mut cpal_b, 14);
    pu16(&mut cpal_b, 0);
    cpal_b.extend_from_slice(&[0x10, 0x20, 0x30, 0xFF, 0x00, 0xFF, 0x00, 0x80]);
    let cpal = Cpal::parse(&cpal_b).unwrap();
    assert_eq!(cpal.color(0, 0), Some(Rgba8 { r: 0x30, g: 0x20, b: 0x10, a: 0xFF }));
    assert_eq!(cpal.color(0, 2), None);

    let mut colr0_b = Vec::new();
    pu16(&mut colr0_b, 0); pu16(&mut colr0_b, 1);
    pu32(&mut colr0_b, 14); pu32(&mut colr0_b, 20);
    for v in [2u16, 1, 0, 2, 2, 0, 3, FOREGROUND_PALETTE_INDEX] { pu16(&mut colr0_b, v); }
    let colr0 = Colr::parse(&colr0_b).unwrap();
    let layers: Vec<_> = colr0.v0_layers(GlyphId(1)).unwrap().collect();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[1].palette_index, FOREGROUND_PALETTE_INDEX);

    let ivs = build_ivs(&[4096], &[]);
    let mut colr1_b = Vec::new();
    pu16(&mut colr1_b, 1); pu16(&mut colr1_b, 0); pu32(&mut colr1_b, 0); pu32(&mut colr1_b, 0); pu16(&mut colr1_b, 0);
    let bgl_off = 34u32;
    let clip_off = bgl_off + 10;
    let ivs_off = clip_off + 21;
    let paint_off = ivs_off + ivs.len() as u32;
    for v in [bgl_off, 0, clip_off, 0, ivs_off] { pu32(&mut colr1_b, v); }
    pu32(&mut colr1_b, 1); pu16(&mut colr1_b, 1); pu32(&mut colr1_b, paint_off - bgl_off);
    colr1_b.push(1); pu32(&mut colr1_b, 1);
    pu16(&mut colr1_b, 1); pu16(&mut colr1_b, 1); pu24(&mut colr1_b, 12);
    colr1_b.push(1);
    for v in [-10i16, -20, 100, 200] { pi16(&mut colr1_b, v); }
    colr1_b.extend_from_slice(&ivs);
    colr1_b.push(32); pu24(&mut colr1_b, 8); colr1_b.push(3); pu24(&mut colr1_b, 23);
    colr1_b.push(10); pu24(&mut colr1_b, 6); pu16(&mut colr1_b, 2);
    colr1_b.push(3); pu16(&mut colr1_b, 0); pi16(&mut colr1_b, 8192); pu32(&mut colr1_b, 0);
    colr1_b.push(4); pu24(&mut colr1_b, 16);
    for v in [0i16, 0, 100, 0, 0, 100] { pi16(&mut colr1_b, v); }
    colr1_b.push(1); pu16(&mut colr1_b, 1); pi16(&mut colr1_b, 0); pu16(&mut colr1_b, 1); pi16(&mut colr1_b, 16384);

    let colr1 = Colr::parse(&colr1_b).unwrap();
    assert_eq!(colr1.v1_clip_box(GlyphId(1), &[]).unwrap().x_min, -10.0);
    let Paint::Composite { source, mode, backdrop } = colr1.v1_paint(colr1.v1_paint_ref(GlyphId(1)).unwrap(), &[]).unwrap() else {
        panic!("expected Composite");
    };
    assert_eq!(mode, CompositeMode::SrcOver);
    let Paint::Glyph { paint: solid_ref, glyph } = colr1.v1_paint(source, &[]).unwrap() else {
        panic!("expected Glyph");
    };
    assert_eq!(glyph, GlyphId(2));
    let Paint::Solid { alpha, .. } = colr1.v1_paint(solid_ref, &[F2Dot14::ONE]).unwrap() else {
        panic!("expected Solid");
    };
    assert!(approx(alpha, 0.75));
    let Paint::LinearGradient { color_line, x1, .. } = colr1.v1_paint(backdrop, &[]).unwrap() else {
        panic!("expected LinearGradient");
    };
    assert_eq!(color_line.extend, Extend::Repeat);
    assert!(approx(x1, 100.0));

    // Truncated prefix & deterministic bit-flip fuzzing.
    let cff1 = build_cff1_simple(&[&[139, 22, 14]], &[], &[]);
    let cff2 = build_cff2(&[&[139, 22]], &ivs);
    let layout = build_layout(&[(tags::CCMP, &[0])], &[build_lookup(1, 0, None, &[&gsub_single2(&[1], &[2])])], None);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut sink = Sink::default();
    let mut ok_count = 0usize;
    for src in [&cff1, &cff2, &cpal_b, &colr0_b, &colr1_b, &vhea_b, &vmtx_b, &layout] {
        for len in 0..=src.len() {
            let s = &src[..len];
            ok_count += usize::from(Cff::parse(s).is_ok());
            ok_count += usize::from(Cff2::parse(s).is_ok());
            ok_count += usize::from(Cpal::parse(s).is_ok());
            ok_count += usize::from(Colr::parse(s).is_ok());
            ok_count += usize::from(Vhea::parse(s).is_ok());
            ok_count += usize::from(Vmtx::parse(s, 2, 3).is_ok());
            ok_count += usize::from(Gsub::parse(s).is_ok());
            ok_count += usize::from(Gpos::parse(s).is_ok());
            ok_count += usize::from(Gdef::parse(s).is_ok());
        }
        for _ in 0..128 {
            let mut m = src.clone();
            let idx = (next() as usize) % m.len();
            m[idx] ^= (next() & 0xFF) as u8;
            if let Ok(c) = Cff::parse(&m) {
                sink.cmds.clear();
                ok_count += usize::from(c.outline_glyph(GlyphId(0), &mut sink).is_ok());
            }
            if let Ok(c) = Cff2::parse(&m) {
                sink.cmds.clear();
                ok_count += usize::from(c.outline_glyph(GlyphId(0), &[F2Dot14::ONE], &mut sink).is_ok());
            }
            if let Ok(c) = Colr::parse(&m) {
                if let Some(p) = c.v1_paint_ref(GlyphId(1)) {
                    ok_count += usize::from(c.v1_paint(p, &[F2Dot14::ONE]).is_ok());
                }
            }
        }
    }
    assert!(ok_count >= 8);
}