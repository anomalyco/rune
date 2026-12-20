mod common;

#[cfg(all(feature = "tt-hinting", feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
use common::{base_tables, load_repo};
use common::{Cmd, Sink, approx, build_sfnt, pi16, pi32, pu16, pu32};
#[cfg(all(feature = "tt-hinting", feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
use rune_font::SFNT_OPENTYPE;
use rune_font::{
    Avar, F2Dot14, FontError, FontRef, Fvar, GlyphId, GlyphScratch, HintInstance, HintMode, Rect,
    SFNT_TRUETYPE, Tag, outline_glyph_hinted, tags,
};

fn build_head(upem: u16, flags: u16) -> Vec<u8> {
    let mut head = vec![0u8; 54];
    head[16..18].copy_from_slice(&flags.to_be_bytes());
    head[18..20].copy_from_slice(&upem.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes()); // long loca
    head
}

fn build_hhea(num_glyphs: u16) -> Vec<u8> {
    let mut hhea = vec![0u8; 36];
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    hhea
}

fn build_maxp_v1(num_glyphs: u16) -> Vec<u8> {
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0001_0000);
    for v in [num_glyphs, 64, 4, 0, 0, 2, 0, 0, 0, 0, 32, 0, 0, 0] {
        pu16(&mut maxp, v);
    }
    maxp
}

fn build_hmtx(metrics: &[(u16, i16)]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(adv, lsb) in metrics {
        pu16(&mut out, adv);
        pi16(&mut out, lsb);
    }
    out
}

fn build_simple(pts: &[(i16, i16)]) -> Vec<u8> {
    let mut g = Vec::new();
    let xmin = pts.iter().map(|p| p.0).min().unwrap_or(0);
    let ymin = pts.iter().map(|p| p.1).min().unwrap_or(0);
    let xmax = pts.iter().map(|p| p.0).max().unwrap_or(0);
    let ymax = pts.iter().map(|p| p.1).max().unwrap_or(0);
    for v in [1i16, xmin, ymin, xmax, ymax] {
        pi16(&mut g, v);
    }
    pu16(&mut g, (pts.len() - 1) as u16);
    pu16(&mut g, 0); // instructionLength
    g.resize(g.len() + pts.len(), 0x01); // all on-curve, 16-bit deltas
    let mut px = 0i16;
    for &(x, _) in pts {
        pi16(&mut g, x - px);
        px = x;
    }
    let mut py = 0i16;
    for &(_, y) in pts {
        pi16(&mut g, y - py);
        py = y;
    }
    g
}

fn build_composite(
    bounds: [i16; 4],
    child_gid: u16,
    dx: i8,
    dy: i8,
    use_my_metrics: bool,
) -> Vec<u8> {
    let mut g = Vec::new();
    pi16(&mut g, -1);
    for v in bounds {
        pi16(&mut g, v);
    }
    let flags = 0x0002 | if use_my_metrics { 0x0200 } else { 0 };
    pu16(&mut g, flags);
    pu16(&mut g, child_gid);
    g.push(dx as u8);
    g.push(dy as u8);
    g
}

fn build_loca_glyf(glyphs: &[Vec<u8>]) -> (Vec<u8>, Vec<u8>) {
    let mut loca = Vec::new();
    let mut glyf = Vec::new();
    for g in glyphs {
        pu32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
    }
    pu32(&mut loca, glyf.len() as u32);
    (loca, glyf)
}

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
        pu16(&mut gd, 1);
        pu16(&mut gd, 8);
        pu16(&mut gd, t.len() as u16);
        pu16(&mut gd, 0x2000); // PRIVATE_POINT_NUMBERS | shared tuple 0
        gd.extend_from_slice(&t);
        payloads.push(gd);
    }
    let glyph_count = glyph_entries.len() as u16;
    let shared_off = 20 + (glyph_count as u32 + 1) * 4;
    let mut gvar = Vec::new();
    for v in [1u16, 0, 1, 1] {
        pu16(&mut gvar, v);
    }
    pu32(&mut gvar, shared_off);
    pu16(&mut gvar, glyph_count);
    pu16(&mut gvar, 1); // 32-bit offsets
    pu32(&mut gvar, shared_off + 2);
    let mut cur = 0u32;
    for p in &payloads {
        pu32(&mut gvar, cur);
        cur += p.len() as u32;
    }
    pu32(&mut gvar, cur);
    pi16(&mut gvar, F2Dot14::ONE.to_raw());
    for p in &payloads {
        gvar.extend_from_slice(p);
    }
    gvar
}

fn build_fvar(axes: &[(Tag, i16, i16, i16)]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [1u16, 0, 16, 2, axes.len() as u16, 20, 0, 8] {
        pu16(&mut out, v);
    }
    for &(tag, min_v, def_v, max_v) in axes {
        out.extend_from_slice(&tag.to_bytes());
        pi32(&mut out, i32::from(min_v) << 16);
        pi32(&mut out, i32::from(def_v) << 16);
        pi32(&mut out, i32::from(max_v) << 16);
        pu16(&mut out, 0);
        pu16(&mut out, 256);
    }
    out
}

fn build_ivs_2axis(region_axis0: [i16; 3], region_axis1: [i16; 3], groups: &[&[i16]]) -> Vec<u8> {
    let mut rl = Vec::new();
    pu16(&mut rl, 2); // axisCount
    pu16(&mut rl, 1); // regionCount
    for v in region_axis0.into_iter().chain(region_axis1) {
        pi16(&mut rl, v);
    }
    let mut subs = Vec::new();
    for &items in groups {
        let mut s = Vec::new();
        for v in [items.len() as u16, 1, 1, 0] {
            pu16(&mut s, v);
        }
        for &d in items {
            pi16(&mut s, d);
        }
        subs.push(s);
    }
    let header_len = 8 + subs.len() * 4;
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu32(&mut out, header_len as u32);
    pu16(&mut out, subs.len() as u16);
    let mut off = header_len + rl.len();
    for s in &subs {
        pu32(&mut out, off as u32);
        off += s.len();
    }
    out.extend_from_slice(&rl);
    for s in &subs {
        out.extend_from_slice(s);
    }
    out
}

fn build_avar2(
    major: u16,
    minor: u16,
    reserved: u16,
    maps: &[&[(i16, i16)]],
    index_map: Option<&[u8]>,
    var_store: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [major, minor, reserved, maps.len() as u16] {
        pu16(&mut out, v);
    }
    for &pairs in maps {
        pu16(&mut out, pairs.len() as u16);
        for &(from, to) in pairs {
            pi16(&mut out, from);
            pi16(&mut out, to);
        }
    }
    let off_pos = out.len();
    pu32(&mut out, 0);
    pu32(&mut out, 0);
    if let Some(m) = index_map {
        let off = out.len() as u32;
        out[off_pos..off_pos + 4].copy_from_slice(&off.to_be_bytes());
        out.extend_from_slice(m);
    }
    if let Some(s) = var_store {
        let off = out.len() as u32;
        out[off_pos + 4..off_pos + 8].copy_from_slice(&off.to_be_bytes());
        out.extend_from_slice(s);
    }
    out
}

fn assert_rect_approx(got: Option<Rect>, want: Rect) {
    let r = got.expect("expected non-empty bbox");
    assert!(
        approx(r.x_min, want.x_min)
            && approx(r.y_min, want.y_min)
            && approx(r.x_max, want.x_max)
            && approx(r.y_max, want.y_max),
        "got {r:?}, want {want:?}"
    );
}

#[test]
fn glyf_simple_applies_static_pp0_origin_with_and_without_gvar() {
    // Matches Times New Roman Italic `≡` geometry: xMin = 38, lsb = 198, UPEM = 2048.
    let g1 = build_simple(&[(38, 0), (1038, 0), (1038, 200)]);
    let (loca, glyf) = build_loca_glyf(&[Vec::new(), g1]);
    let gvar = build_gvar_single_peak(&[
        &[],
        &[(0, 6, 0), (1, 6, 0), (2, 6, 0), (3, -10, 0), (4, 30, 0)],
    ]);
    for head_flags in [0u16, 0x0002u16] {
        let sfnt = build_sfnt(
            SFNT_TRUETYPE,
            vec![
                (tags::HEAD, build_head(2048, head_flags)),
                (tags::HHEA, build_hhea(2)),
                (tags::MAXP, build_maxp_v1(2)),
                (tags::HMTX, build_hmtx(&[(0, 0), (1100, 198)])),
                (tags::LOCA, loca.clone()),
                (tags::GLYF, glyf.clone()),
                (tags::GVAR, gvar.clone()),
                (tags::FPGM, vec![0x00]), // SVTCA[y]
            ],
        );
        let font = FontRef::from_data(&sfnt).unwrap();
        let mut scratch = GlyphScratch::new();
        let mut sink = Sink::default();

        // Unvaried: pp0 = 38 - 198 = -160 -> outline shifts +160 so x_min == lsb (198).
        let m = font
            .outline_glyph(GlyphId(1), &[], &mut scratch, &mut sink)
            .unwrap();
        assert_eq!(m.advance_width, 1100.0);
        assert_eq!(m.lsb, 198.0);
        assert_eq!(sink.cmds[0], Cmd::Move(198.0, 0.0));
        assert_eq!(
            m.bbox,
            Some(Rect {
                x_min: 198.0,
                y_min: 0.0,
                x_max: 1198.0,
                y_max: 200.0,
            })
        );

        // Scaled at 32 ppem (32 / 2048 = 1/64): 198 / 64 = 3.09375 px (not 38 / 64 = 0.59375 px).
        sink.cmds.clear();
        let ms = font
            .outline_glyph_scaled(GlyphId(1), &[], 32.0 / 2048.0, &mut scratch, &mut sink)
            .unwrap();
        assert_rect_approx(
            ms.bbox,
            Rect {
                x_min: 3.09375,
                y_min: 0.0,
                x_max: 18.71875,
                y_max: 3.125,
            },
        );

        // Hinted paths must agree with unhinted and never double-subtract xMin - lsb.
        for mode in [HintMode::None, HintMode::Vertical, HintMode::AutoLight] {
            let inst = HintInstance::new(&font, 32.0, &[], mode).unwrap();
            sink.cmds.clear();
            let mh =
                outline_glyph_hinted(&font, &inst, GlyphId(1), &mut scratch, &mut sink).unwrap();
            assert!(
                (mh.bbox.unwrap().x_min - 3.09375).abs() < 1e-4,
                "flags={head_flags:#x} mode={mode:?} got {:?}",
                mh.bbox
            );
        }

        // Varied: pts +6, pp0_dx = -10 -> pp0_x = -170 -> x_min = 44 - (-170) = 214 == lsb.
        sink.cmds.clear();
        let mv = font
            .outline_glyph(GlyphId(1), &[F2Dot14::ONE], &mut scratch, &mut sink)
            .unwrap();
        assert!(approx(mv.advance_width, 1140.0));
        assert!(approx(mv.lsb, 214.0));
        assert_rect_approx(
            mv.bbox,
            Rect {
                x_min: 214.0,
                y_min: 0.0,
                x_max: 1214.0,
                y_max: 200.0,
            },
        );
    }
}

#[test]
fn glyf_composite_applies_static_pp0_origin_with_and_without_use_my_metrics() {
    let g1 = build_simple(&[(30, 0), (130, 0), (130, 100)]);
    let g2 = build_composite([50, 0, 150, 100], 1, 20, 0, false);
    let g3 = build_composite([50, 0, 150, 100], 1, 20, 0, true);
    let (loca, glyf) = build_loca_glyf(&[Vec::new(), g1, g2, g3]);
    let gvar = build_gvar_single_peak(&[
        &[],
        &[(3, -5, 0), (4, 15, 0)],
        &[(1, -12, 0), (2, 8, 0)],
        &[(1, 99, 0), (2, 99, 0)],
    ]);
    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, 0)),
            (tags::HHEA, build_hhea(4)),
            (tags::MAXP, build_maxp_v1(4)),
            (
                tags::HMTX,
                build_hmtx(&[(0, 0), (400, 10), (500, 120), (999, 999)]),
            ),
            (tags::LOCA, loca),
            (tags::GLYF, glyf),
            (tags::GVAR, gvar),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    let mut sink = Sink::default();

    // Without USE_MY_METRICS: composite pp0 = 50 - 120 = -70 -> shift +70.
    let m2 = font
        .outline_glyph(GlyphId(2), &[], &mut scratch, &mut sink)
        .unwrap();
    assert_eq!((m2.advance_width, m2.lsb), (500.0, 120.0));
    assert_rect_approx(
        m2.bbox,
        Rect {
            x_min: 120.0,
            y_min: 0.0,
            x_max: 220.0,
            y_max: 100.0,
        },
    );

    // With USE_MY_METRICS: child g1 pp0 = 30 - 10 = +20 -> shift -20.
    sink.cmds.clear();
    let m3 = font
        .outline_glyph(GlyphId(3), &[], &mut scratch, &mut sink)
        .unwrap();
    assert_eq!((m3.advance_width, m3.lsb), (400.0, 10.0));
    assert_rect_approx(
        m3.bbox,
        Rect {
            x_min: 30.0,
            y_min: 0.0,
            x_max: 130.0,
            y_max: 100.0,
        },
    );

    // Varied with gvar phantom deltas on both composites.
    let one = [F2Dot14::ONE];
    sink.cmds.clear();
    let m2v = font
        .outline_glyph(GlyphId(2), &one, &mut scratch, &mut sink)
        .unwrap();
    assert!(approx(m2v.advance_width, 520.0) && approx(m2v.lsb, 132.0));
    assert_rect_approx(
        m2v.bbox,
        Rect {
            x_min: 132.0,
            y_min: 0.0,
            x_max: 232.0,
            y_max: 100.0,
        },
    );

    sink.cmds.clear();
    let m3v = font
        .outline_glyph(GlyphId(3), &one, &mut scratch, &mut sink)
        .unwrap();
    assert!(approx(m3v.advance_width, 420.0) && approx(m3v.lsb, 15.0));
    assert_rect_approx(
        m3v.bbox,
        Rect {
            x_min: 35.0,
            y_min: 0.0,
            x_max: 135.0,
            y_max: 100.0,
        },
    );
}

#[test]
fn avar_v2_normalization_clamping_and_validation() {
    let avar_tag = Tag::new(*b"AVAR");
    let avwk_tag = Tag::new(*b"AVWK");
    let fvar_bytes = build_fvar(&[(avar_tag, 0, 0, 100), (avwk_tag, -100, 0, 100)]);
    let fvar = Fvar::parse(&fvar_bytes).unwrap();
    let seg0: &[(i16, i16)] = &[(-16384, -16384), (0, 0), (8192, 4096), (16384, 16384)];
    let ivs = build_ivs_2axis([0, 16384, 16384], [0, 0, 0], &[&[0, 16384], &[-16384]]);
    // Format 0 DeltaSetIndexMap, 1 inner bit, 1-byte entries: 0x00=(0,0), 0x01=(0,1), 0x02=(1,0).
    let map_pos = [0u8, 0, 0, 2, 0x00, 0x01];
    let map_neg = [0u8, 0, 0, 2, 0x00, 0x02];
    let map_empty = [0u8, 0, 0, 0];

    let pos_bytes = build_avar2(2, 0, 0, &[seg0, &[]], Some(&map_pos), Some(&ivs));
    let pos = Avar::parse(&pos_bytes).unwrap();
    let mut out = [F2Dot14::ZERO; 2];
    // AVAR=50 -> linear 0.5 -> segment map 0.25 -> AVWK delta +0.25 (4096).
    assert_eq!(
        fvar.normalize_coords_into_slice(Some(&pos), &[(avar_tag, 50.0)], &mut out),
        2
    );
    assert_eq!(out, [F2Dot14::from_raw(4096), F2Dot14::from_raw(4096)]);

    // High clamp: AVWK 0.5 + 1.0 -> 1.0.
    fvar.normalize_coords_into_slice(Some(&pos), &[(avar_tag, 100.0), (avwk_tag, 50.0)], &mut out);
    assert_eq!(out, [F2Dot14::ONE, F2Dot14::ONE]);

    // Low clamp via axisIndexMap pointing to outer=1, inner=0 (-1.0): -0.5 + (-1.0) -> -1.0.
    let neg_bytes = build_avar2(2, 0, 0, &[seg0, &[]], Some(&map_neg), Some(&ivs));
    let neg = Avar::parse(&neg_bytes).unwrap();
    fvar.normalize_coords_into_slice(
        Some(&neg),
        &[(avar_tag, 100.0), (avwk_tag, -50.0)],
        &mut out,
    );
    assert_eq!(out, [F2Dot14::ONE, F2Dot14::MINUS_ONE]);

    // Null and empty axisIndexMap both use implicit identity mapping (0, axis_index).
    for map_opt in [None, Some(map_empty.as_slice())] {
        let bytes = build_avar2(2, 0, 0, &[seg0, &[]], map_opt, Some(&ivs));
        let av = Avar::parse(&bytes).unwrap();
        fvar.normalize_coords_into_slice(Some(&av), &[(avar_tag, 50.0)], &mut out);
        assert_eq!(out, [F2Dot14::from_raw(4096), F2Dot14::from_raw(4096)]);
    }

    // Short output slice does not panic.
    let mut short = [F2Dot14::ZERO; 1];
    assert_eq!(
        fvar.normalize_coords_into_slice(Some(&pos), &[(avar_tag, 50.0)], &mut short),
        1
    );
    assert_eq!(short, [F2Dot14::from_raw(4096)]);

    // End-to-end FontRef::normalize_coords with avar v2.
    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::FVAR, fvar_bytes.clone()),
            (tags::AVAR, pos_bytes.clone()),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut vec_out = Vec::new();
    font.normalize_coords(&[(avar_tag, 50.0)], &mut vec_out)
        .unwrap();
    assert_eq!(vec_out, [F2Dot14::from_raw(4096), F2Dot14::from_raw(4096)]);

    // Preserves 16.16 precision through the avar v2 add before final 2.14 rounding:
    // 0.75 / 16384 = 3 / 65536; delta = 1 * 0.5 = 0.5 (2 in 16.16) -> 5 -> (5 + 2) >> 2 = 1.
    let tgt = Tag::new(*b"TGT_");
    let driv = Tag::new(*b"DRIV");
    let pfvar_bytes = build_fvar(&[(tgt, 0, 0, 16384), (driv, 0, 0, 2)]);
    let pfvar = Fvar::parse(&pfvar_bytes).unwrap();
    let pivs = build_ivs_2axis([0, 0, 0], [0, 16384, 16384], &[&[1, 0]]);
    let pavar_bytes = build_avar2(2, 0, 0, &[&[], &[]], None, Some(&pivs));
    let pavar = Avar::parse(&pavar_bytes).unwrap();
    pfvar.normalize_coords_into_slice(Some(&pavar), &[(tgt, 0.75), (driv, 1.0)], &mut out);
    assert_eq!(out, [F2Dot14::from_raw(1), F2Dot14::from_raw(8192)]);

    // 16.16 fixed-point normalization & segment-map interpolation: AVAR=8 -> 5243 -> 2622 -> 656.
    fvar.normalize_coords_into_slice(Some(&pos), &[(avar_tag, 8.0)], &mut out);
    assert_eq!(out, [F2Dot14::from_raw(656), F2Dot14::from_raw(656)]);

    // Null varStoreOffset still uses 16.16 -> 2.14 rounding: -0.5 / 16384 = -2/65536 -> 0.
    let sym_fvar_bytes = build_fvar(&[(tgt, -16384, 0, 16384)]);
    let sym_fvar = Fvar::parse(&sym_fvar_bytes).unwrap();
    let null_store_bytes = build_avar2(2, 0, 0, &[&[]], None, None);
    let null_store = Avar::parse(&null_store_bytes).unwrap();
    sym_fvar.normalize_coords_into_slice(Some(&null_store), &[(tgt, -0.5)], &mut short);
    assert_eq!(short, [F2Dot14::ZERO]);

    // Multi-axis scalar multiplies before dividing: regions [0, 10000, 10000], coords [3100, 3700],
    // delta 32767 -> 3100 + 3758 = 6858 (not 6859).
    let mfvar_bytes = build_fvar(&[(tgt, 0, 0, 16384), (driv, 0, 0, 16384)]);
    let mfvar = Fvar::parse(&mfvar_bytes).unwrap();
    let mivs = build_ivs_2axis([0, 10000, 10000], [0, 10000, 10000], &[&[32767, 0]]);
    let mavar_bytes = build_avar2(2, 0, 0, &[&[], &[]], None, Some(&mivs));
    let mavar = Avar::parse(&mavar_bytes).unwrap();
    mfvar.normalize_coords_into_slice(Some(&mavar), &[(tgt, 3100.0), (driv, 3700.0)], &mut out);
    assert_eq!(out, [F2Dot14::from_raw(6858), F2Dot14::from_raw(3700)]);

    // Version, reserved, truncation, and offset-bounds checks.
    assert_eq!(
        Avar::parse(&build_avar2(0, 0, 0, &[], None, None)).unwrap_err(),
        FontError::UnsupportedFormat
    );
    assert_eq!(
        Avar::parse(&build_avar2(3, 0, 0, &[], None, None)).unwrap_err(),
        FontError::UnsupportedFormat
    );
    assert_eq!(
        Avar::parse(&build_avar2(2, 1, 0, &[], None, None)).unwrap_err(),
        FontError::UnsupportedFormat
    );
    assert_eq!(
        Avar::parse(&build_avar2(2, 0, 1, &[], None, None)).unwrap_err(),
        FontError::InvalidTable(tags::AVAR)
    );
    assert_eq!(
        Avar::parse(&build_avar2(1, 0, 1, &[], None, None)).unwrap_err(),
        FontError::InvalidTable(tags::AVAR)
    );
    let empty_v2 = build_avar2(2, 0, 0, &[], None, None);
    assert!(Avar::parse(&empty_v2).is_ok());
    assert_eq!(
        Avar::parse(&empty_v2[..12]).unwrap_err(),
        FontError::InvalidTable(tags::AVAR)
    );
    let mut bad_map = empty_v2.clone();
    bad_map[8..12].copy_from_slice(&999u32.to_be_bytes());
    assert_eq!(
        Avar::parse(&bad_map).unwrap_err(),
        FontError::InvalidTable(tags::AVAR)
    );
    let mut bad_store = empty_v2;
    bad_store[12..16].copy_from_slice(&999u32.to_be_bytes());
    assert_eq!(
        Avar::parse(&bad_store).unwrap_err(),
        FontError::InvalidTable(tags::AVAR)
    );
}

#[test]
fn glyph_scratch_allocated_bytes_tracks_heap_capacity() {
    let g1 = build_simple(&[(0, 0), (100, 0), (100, 100)]);
    let (loca, glyf) = build_loca_glyf(&[Vec::new(), g1]);
    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, 0)),
            (tags::HHEA, build_hhea(2)),
            (tags::MAXP, build_maxp_v1(2)),
            (tags::HMTX, build_hmtx(&[(0, 0), (200, 0)])),
            (tags::LOCA, loca),
            (tags::GLYF, glyf),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut scratch = GlyphScratch::new();
    assert_eq!(scratch.allocated_bytes(), 0);

    let mut sink = Sink::default();
    font.outline_glyph(GlyphId(1), &[], &mut scratch, &mut sink)
        .unwrap();
    let after_unhinted = scratch.allocated_bytes();
    assert!(after_unhinted > 0);

    let auto = HintInstance::new(&font, 16.0, &[], HintMode::AutoLight).unwrap();
    outline_glyph_hinted(&font, &auto, GlyphId(1), &mut scratch, &mut sink).unwrap();
    assert!(scratch.allocated_bytes() >= after_unhinted);
}

#[cfg(all(feature = "tt-hinting", feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn hint_mode_auto_fallback_lcd_resolves_smooth_lcd_or_auto_light() {
    assert!(HintMode::AutoFallbackLcd.is_smooth());
    assert!(HintMode::AutoFallbackLcd.preserves_linear_metrics());

    let g1 = build_simple(&[(10, 0), (110, 0), (110, 100)]);
    let (loca, glyf) = build_loca_glyf(&[Vec::new(), g1]);
    let base = vec![
        (tags::HEAD, build_head(1000, 0)),
        (tags::HHEA, build_hhea(2)),
        (tags::MAXP, build_maxp_v1(2)),
        (tags::HMTX, build_hmtx(&[(0, 0), (200, 10)])),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
    ];

    // Unhinted TrueType -> AutoLight.
    let uh_bytes = build_sfnt(SFNT_TRUETYPE, base.clone());
    let uh = FontRef::from_data(&uh_bytes).unwrap();
    let uh_inst = HintInstance::new(&uh, 16.0, &[], HintMode::AutoFallbackLcd).unwrap();
    assert_eq!(
        (uh_inst.mode(), uh_inst.effective_mode()),
        (HintMode::AutoFallbackLcd, HintMode::AutoLight)
    );
    assert!(uh_inst.uses_autohint() && uh_inst.is_enabled());

    // Hinted TrueType -> SmoothLcd (while AutoFallback stays Vertical).
    let mut ht_tables = base;
    ht_tables.push((tags::FPGM, vec![0x00]));
    let ht_bytes = build_sfnt(SFNT_TRUETYPE, ht_tables);
    let ht = FontRef::from_data(&ht_bytes).unwrap();
    let ht_lcd = HintInstance::new(&ht, 16.0, &[], HintMode::AutoFallbackLcd).unwrap();
    let ht_vert = HintInstance::new(&ht, 16.0, &[], HintMode::AutoFallback).unwrap();
    assert_eq!(ht_lcd.effective_mode(), HintMode::SmoothLcd);
    assert!(!ht_lcd.uses_autohint() && ht_lcd.is_enabled());
    assert_eq!(ht_vert.effective_mode(), HintMode::Vertical);

    // CFF/OTTO (no `glyf`) -> AutoLight for AutoFallbackLcd, unhinted for explicit SmoothLcd.
    let otto_bytes = build_sfnt(SFNT_OPENTYPE, base_tables(1, &[], &[500]));
    let otto = FontRef::from_data(&otto_bytes).unwrap();
    let otto_fb = HintInstance::new(&otto, 16.0, &[], HintMode::AutoFallbackLcd).unwrap();
    let otto_lcd = HintInstance::new(&otto, 16.0, &[], HintMode::SmoothLcd).unwrap();
    assert_eq!(otto_fb.effective_mode(), HintMode::AutoLight);
    assert!(otto_fb.uses_autohint() && otto_fb.is_enabled());
    assert_eq!(otto_lcd.effective_mode(), HintMode::SmoothLcd);
    assert!(!otto_lcd.uses_autohint() && !otto_lcd.is_enabled());

    // Real hinted TrueType font matches explicit SmoothLcd outlines identically.
    let inter_data = load_repo("crates/rune-text-fonts/assets/Inter-Regular.ttf");
    let inter = FontRef::from_data(&inter_data).unwrap();
    let gid = inter.cmap().unwrap().map('H').unwrap();
    let fb = HintInstance::new(&inter, 16.0, &[], HintMode::AutoFallbackLcd).unwrap();
    let lcd = HintInstance::new(&inter, 16.0, &[], HintMode::SmoothLcd).unwrap();
    assert_eq!(fb.effective_mode(), HintMode::SmoothLcd);
    let mut scratch = GlyphScratch::new();
    let (mut s_fb, mut s_lcd) = (Sink::default(), Sink::default());
    outline_glyph_hinted(&inter, &fb, gid, &mut scratch, &mut s_fb).unwrap();
    outline_glyph_hinted(&inter, &lcd, gid, &mut scratch, &mut s_lcd).unwrap();
    assert_eq!(s_fb.cmds, s_lcd.cmds);
}

#[test]
fn pingfang_avar_segment_maps_and_malformed_avar_fallback() {
    let build_avar1 = |maps: &[&[(i16, i16)]]| {
        let mut out = Vec::new();
        for v in [1u16, 0, 0, maps.len() as u16] {
            pu16(&mut out, v);
        }
        for &pairs in maps {
            pu16(&mut out, pairs.len() as u16);
            for &(from, to) in pairs {
                pi16(&mut out, from);
                pi16(&mut out, to);
            }
        }
        out
    };
    let make_font = |def_wght: i16, max_wght: i16, avar: Vec<u8>| {
        let fvar = build_fvar(&[
            (Tag::new(*b"WDTH"), 1, 500, 1000),
            (tags::WGHT, 100, def_wght, max_wght),
            (Tag::new(*b"HGHT"), 1, 500, 1000),
        ]);
        build_sfnt(SFNT_TRUETYPE, vec![(tags::FVAR, fvar), (tags::AVAR, avar)])
    };
    let id: &[(i16, i16)] = &[(-16384, -16384), (0, 0), (16384, 16384)];
    // Exact macOS 15+ `PingFangUI.ttc` axis 1 (`wght`) segment maps (faces 0, 5, 20, 24).
    let text: &[(i16, i16)] = &[
        (-16384, -16384), (-16384, -16252), (-12288, -13697), (-8192, -8388), (-4096, -4358),
        (0, -1114), (0, 0), (40, 0), (4096, 655), (8192, 4096), (12288, 8290), (16384, 11403),
        (16384, 16384),
    ];
    let display: &[(i16, i16)] = &[
        (-16384, -16384), (-16384, -16056), (-12288, -13434), (-8192, -7897), (-4096, -3735),
        (0, -393), (-40, 0), (0, 0), (4096, 1310), (8192, 4751), (12288, 8945), (16384, 12058),
        (16384, 16384),
    ];
    let visible: &[(i16, i16)] = &[
        (-16384, -16384), (-12288, -13107), (-8192, -9830), (-4096, -4915), (0, 0),
        (16384, 3276), (16384, 16384),
    ];
    let hidden: &[(i16, i16)] = &[
        (-16384, -16384), (-12288, -13107), (-8192, -9830), (-4096, -4915), (0, 0),
        (4096, 3276), (8192, 6553), (12288, 9830), (16384, 13107), (16384, 16384),
    ];
    let weights = [400.0_f32, 440.0, 500.0, 501.0, 600.0, 670.0, 700.0, 800.0, 900.0];
    let mut out = Vec::new();
    let mut sample = |bytes: &[u8]| -> Vec<i16> {
        let font = FontRef::from_data(bytes).unwrap();
        let avar = font.avar().unwrap().expect("PingFang avar parsed");
        assert!(
            [-1.0_f32, -0.0025, 0.0, 0.0025, 1.0, f32::NAN]
                .into_iter()
                .all(|v| avar.map_axis(1, v).is_finite())
        );
        weights
            .iter()
            .map(|&w| {
                font.normalize_coords(&[(tags::WGHT, w)], &mut out).unwrap();
                assert_eq!((out[0], out[2]), (F2Dot14::ZERO, F2Dot14::ZERO));
                out[1].to_raw()
            })
            .collect()
    };

    for (label, def_wght, seg) in [("text", 501, text), ("display", 499, display)] {
        let got = sample(&make_font(def_wght, 900, build_avar1(&[id, seg, id])));
        assert!(got.iter().all(|&r| r != 0), "{label}: expected non-zero coords, got {got:?}");
        assert!(got.windows(2).all(|p| p[1] > p[0]), "{label}: expected strict increase, got {got:?}");
    }
    let mut slice = [F2Dot14::ZERO; 3];
    let disp_bytes = make_font(499, 900, build_avar1(&[id, display, id]));
    let disp = FontRef::from_data(&disp_bytes).unwrap();
    assert_eq!(disp.normalize_coords_into_slice(&[(tags::WGHT, 499.0)], &mut slice).unwrap(), 3);
    assert_eq!(slice[1].to_raw(), -393);

    let vis = sample(&make_font(500, 600, build_avar1(&[id, visible, id])));
    let hid_avar = build_avar1(&[id, hidden, id]);
    let hid = sample(&make_font(500, 900, hid_avar.clone()));
    assert_eq!(vis, [-4915, -2949, 0, 33, 3276, 3276, 3276, 3276, 3276]);
    assert_eq!(hid, [-4915, -2949, 0, 33, 3276, 5570, 6553, 9830, 13107]);

    // Truncated `avar` still errors from `FontRef::avar()`, while normalization degrades to linear
    // `fvar` (`(700 - 500) / (900 - 500) = 0.5 -> 8192`) instead of failing.
    let mut trunc = hid_avar;
    trunc.pop();
    let trunc_bytes = make_font(500, 900, trunc);
    let trunc_font = FontRef::from_data(&trunc_bytes).unwrap();
    assert_eq!(trunc_font.avar().unwrap_err(), FontError::InvalidTable(tags::AVAR));
    trunc_font.normalize_coords(&[(tags::WGHT, 700.0)], &mut out).unwrap();
    assert_eq!(out[1].to_raw(), 8192);
    assert_eq!(trunc_font.normalize_coords_into_slice(&[(tags::WGHT, 700.0)], &mut slice).unwrap(), 3);
    assert_eq!(slice[1].to_raw(), 8192);
}
