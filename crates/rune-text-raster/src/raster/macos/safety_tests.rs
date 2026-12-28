use rune_font::FontRef;

use super::smoothing::{
    ApplePipeline, Cmd, HintMetrics, Job, Smoothing, SmoothingScratch, autohint, design_outline,
    flatten::{MAX_FLATTENED_SEGMENTS, flatten_into},
    prepare_outline_into, truetype_metrics,
};
use crate::outline::OutlineStore;

const GID_X: u16 = 59;
const GID_O: u16 = 82;
const NUM_GLYPHS: u16 = 83;

/// Builds a minimal valid TrueType simple-glyph record: one triangle contour from `(0, 0)`
/// to `(200, top)` to `(400, 0)`.
fn simple_triangle_glyph(top: i16) -> Vec<u8> {
    let mut g = Vec::new();
    g.extend_from_slice(&1i16.to_be_bytes()); // numberOfContours = 1
    g.extend_from_slice(&0i16.to_be_bytes()); // xMin
    g.extend_from_slice(&0i16.to_be_bytes()); // yMin
    g.extend_from_slice(&400i16.to_be_bytes()); // xMax
    g.extend_from_slice(&top.to_be_bytes()); // yMax
    g.extend_from_slice(&2u16.to_be_bytes()); // endPtsOfContours[0] = 2 (3 points)
    g.extend_from_slice(&0u16.to_be_bytes()); // instructionLength = 0
    // Flags: 3 on-curve points with 2-byte signed dx/dy deltas (bit 0 = ON_CURVE only).
    g.extend_from_slice(&[0x01, 0x01, 0x01]);
    // x deltas: 0, +200, +200 -> x = 0, 200, 400
    g.extend_from_slice(&0i16.to_be_bytes());
    g.extend_from_slice(&200i16.to_be_bytes());
    g.extend_from_slice(&200i16.to_be_bytes());
    // y deltas: 0, +top, -top -> y = 0, top, 0
    g.extend_from_slice(&0i16.to_be_bytes());
    g.extend_from_slice(&top.to_be_bytes());
    g.extend_from_slice(&(-top).to_be_bytes());
    // 4-byte align for loca offsets.
    while g.len() % 4 != 0 {
        g.push(0);
    }
    g
}

/// Builds a minimal valid TrueType SFNT (`head`, `maxp`, `loca`, `glyf`, `post` format 1)
/// where `'o'` and `'X'` can each be populated (`Some(top)`) or valid 0-contour empty glyphs (`None`).
fn build_test_ttf(upem: u16, o_top: Option<i16>, x_top: Option<i16>) -> Vec<u8> {
    // `post` format 1 uses standard Macintosh glyph names ('X' = 59, 'o' = 82).
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&[0, 1, 0, 0]);
    let mut glyphs = Vec::new();
    if let Some(top) = o_top {
        glyphs.push((GID_O, top));
    }
    if let Some(top) = x_top {
        glyphs.push((GID_X, top));
    }
    build_test_ttf_with_post(upem, &glyphs, post)
}

/// Builds a minimal valid TrueType SFNT with triangle glyphs at `(gid, top)` (all other glyphs
/// are valid 0-contour empty glyphs) and the caller-supplied `post` table.
fn build_test_ttf_with_post(upem: u16, glyphs: &[(u16, i16)], post: Vec<u8>) -> Vec<u8> {
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    head[18..20].copy_from_slice(&upem.to_be_bytes()); // unitsPerEm
    head[40..42].copy_from_slice(&400i16.to_be_bytes()); // xMax
    head[42..44].copy_from_slice(&800i16.to_be_bytes()); // yMax
    head[50..52].copy_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = 1 (u32)

    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&NUM_GLYPHS.to_be_bytes());

    let mut glyf = Vec::new();
    let mut loca = Vec::with_capacity((NUM_GLYPHS as usize + 1) * 4);
    for gid in 0..NUM_GLYPHS {
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        if let Some(&(_, top)) = glyphs.iter().find(|&&(id, _)| id == gid) {
            glyf.extend_from_slice(&simple_triangle_glyph(top));
        }
    }
    loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes()); // numberOfHMetrics = 1

    let mut hmtx = vec![0u8; 4 + (NUM_GLYPHS as usize - 1) * 2];
    hmtx[0..2].copy_from_slice(&500u16.to_be_bytes()); // advanceWidth = 500

    let mut tables: [(&[u8; 4], Vec<u8>); 7] = [
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
        (b"post", post),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    let header_len = 12 + tables.len() * 16;
    let mut sfnt = Vec::new();
    sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // sfntVersion (TrueType)
    sfnt.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    sfnt.extend_from_slice(&64u16.to_be_bytes()); // searchRange
    sfnt.extend_from_slice(&2u16.to_be_bytes()); // entrySelector
    sfnt.extend_from_slice(&48u16.to_be_bytes()); // rangeShift

    let mut offset = header_len;
    let mut padded = Vec::with_capacity(tables.len());
    for (tag, data) in tables {
        let len = data.len();
        sfnt.extend_from_slice(tag);
        sfnt.extend_from_slice(&0u32.to_be_bytes()); // checksum
        sfnt.extend_from_slice(&(offset as u32).to_be_bytes());
        sfnt.extend_from_slice(&(len as u32).to_be_bytes());
        let padded_len = (len + 3) & !3;
        offset += padded_len;
        padded.push((data, padded_len));
    }
    for (data, padded_len) in padded {
        sfnt.extend_from_slice(&data);
        sfnt.resize(sfnt.len() + (padded_len - data.len()), 0);
    }
    sfnt
}

fn post_format_2(rename_to_notdef: &[u16]) -> Vec<u8> {
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&[0, 2, 0, 0]);
    post.extend_from_slice(&NUM_GLYPHS.to_be_bytes());
    for gid in 0..NUM_GLYPHS {
        let name_idx = if rename_to_notdef.contains(&gid) { 0 } else { gid };
        post.extend_from_slice(&name_idx.to_be_bytes());
    }
    post
}

#[test]
fn truetype_metrics_falls_back_to_glyph_zero_for_missing_post_names() {
    // Icon fonts such as Material Symbols name 'o' in `post` format 2 without naming 'X'.
    // CoreGraphics resolves the missing name to glyph 0 (`.notdef`) and still hints at 7–18 px.
    let no_x_bytes = build_test_ttf_with_post(
        1000,
        &[(0, 960), (GID_X, 700), (GID_O, 500)],
        post_format_2(&[GID_X]),
    );
    let no_x_font = FontRef::from_index(&no_x_bytes, 0).expect("TTF without 'X' name");
    let no_x = truetype_metrics(&no_x_font, &[]).expect("metrics from 'o' and glyph 0");
    assert_eq!((no_x.x_height, no_x.cap_height), (500.0, 960.0));
    assert!(autohint(no_x, 16.0, 0.25).is_some());
    assert!(autohint(no_x, 19.0, 0.25).is_none());

    // Missing 'X' with an empty glyph 0 must return None instead of poisoning cap_height.
    let empty_notdef_bytes =
        build_test_ttf_with_post(1000, &[(GID_O, 500)], post_format_2(&[GID_X]));
    let empty_notdef_font =
        FontRef::from_index(&empty_notdef_bytes, 0).expect("TTF with empty glyph 0");
    assert_eq!(truetype_metrics(&empty_notdef_font, &[]), None);

    // Missing 'o' when glyph 0 matches 'X' produces equal heights, leaving the face unhinted.
    let no_o_bytes = build_test_ttf_with_post(
        1000,
        &[(0, 700), (GID_X, 700), (GID_O, 500)],
        post_format_2(&[GID_O]),
    );
    let no_o_font = FontRef::from_index(&no_o_bytes, 0).expect("TTF without 'o' name");
    let no_o = truetype_metrics(&no_o_font, &[]).expect("metrics from glyph 0 and 'X'");
    assert_eq!((no_o.x_height, no_o.cap_height), (700.0, 700.0));
    assert!(autohint(no_o, 12.0, 0.25).is_none());

    // `post` format 3 omits all glyph names, so both resolve to glyph 0 and nothing is hinted.
    let mut post_v3 = vec![0u8; 32];
    post_v3[0..4].copy_from_slice(&[0, 3, 0, 0]);
    let v3_bytes =
        build_test_ttf_with_post(1000, &[(0, 960), (GID_X, 700), (GID_O, 500)], post_v3);
    let v3_font = FontRef::from_index(&v3_bytes, 0).expect("TTF with post format 3");
    let v3 = truetype_metrics(&v3_font, &[]).expect("metrics from glyph 0");
    assert_eq!((v3.x_height, v3.cap_height), (960.0, 960.0));
    for ppem in 7..=18 {
        assert!(autohint(v3, ppem as f64, 0.25).is_none());
    }
}

#[test]
fn truetype_metrics_rejects_empty_o_or_x_and_zero_upem() {
    let valid_bytes = build_test_ttf(1000, Some(500), Some(700));
    let valid_font = FontRef::from_index(&valid_bytes, 0).expect("valid test TTF");
    assert_eq!(
        truetype_metrics(&valid_font, &[]),
        Some(HintMetrics {
            upem: 1000.0,
            x_height: 500.0,
            cap_height: 700.0,
            max_y: 800.0,
            stem_height: 0.0,
        })
    );

    // Empty 'o' (0 contours) must return None rather than poisoning x_height with -inf.
    let empty_o_bytes = build_test_ttf(1000, None, Some(700));
    let empty_o_font = FontRef::from_index(&empty_o_bytes, 0).expect("empty 'o' TTF");
    assert_eq!(truetype_metrics(&empty_o_font, &[]), None);

    // Rasterizing another glyph ('X') from that font at 12 px must succeed without NaN blowup.
    let mut smoothing = Smoothing::default();
    for pipeline in [ApplePipeline::UNSMOOTHED, ApplePipeline::SMOOTHED] {
        smoothing.set_pipeline(pipeline);
        let job = Job {
            font: &empty_o_font,
            key: (1, 0, 0),
            coords: &[],
            glyph: GID_X,
            ppem: 12.0,
            phase_x: 0.0,
            shift_y: 0.0,
            radius: 0.25,
            skew: 0,
        };
        let (mask, at) = smoothing.mask(&job).expect("non-empty 'X' mask");
        assert!(at.width > 0 && at.height > 0 && mask.iter().any(|&a| a > 0));
    }

    // Empty 'X' (0 contours) must also return None.
    let empty_x_bytes = build_test_ttf(1000, Some(500), None);
    let empty_x_font = FontRef::from_index(&empty_x_bytes, 0).expect("empty 'X' TTF");
    assert_eq!(truetype_metrics(&empty_x_font, &[]), None);

    // Zero units_per_em must be rejected in both truetype_metrics and design_outline.
    let zero_upem_bytes = build_test_ttf(0, Some(500), Some(700));
    let zero_upem_font = FontRef::from_index(&zero_upem_bytes, 0).expect("zero-upem TTF");
    assert_eq!(truetype_metrics(&zero_upem_font, &[]), None);
    assert!(design_outline(&zero_upem_font, &[], GID_X, 12.0).is_none());
}

#[test]
fn autohint_rejects_non_finite_and_invalid_metrics() {
    let base = HintMetrics {
        upem: 1000.0,
        x_height: 500.0,
        cap_height: 700.0,
        max_y: 800.0,
        stem_height: 0.0,
    };
    let ok = autohint(base, 12.0, 0.25).expect("valid metrics produce a transform");
    assert!(ok.values.iter().all(|v| v.is_finite()));

    let bad_cases = [
        HintMetrics { x_height: f64::NEG_INFINITY, ..base },
        HintMetrics { cap_height: f64::NEG_INFINITY, ..base },
        HintMetrics { x_height: f64::NAN, ..base },
        HintMetrics { cap_height: f64::INFINITY, ..base },
        HintMetrics { max_y: f64::NAN, ..base },
        HintMetrics { stem_height: f64::INFINITY, ..base },
        HintMetrics { upem: 0.0, ..base },
        HintMetrics { upem: -1000.0, ..base },
        HintMetrics { upem: f64::NAN, ..base },
        HintMetrics { upem: f64::INFINITY, ..base },
        HintMetrics { x_height: 1e42, cap_height: 2e42, max_y: 3e42, ..base },
    ];
    for m in bad_cases {
        for ppem in 7..=18 {
            assert!(
                autohint(m, ppem as f64, 0.25).is_none(),
                "expected None for {m:?} at ppem={ppem}"
            );
        }
    }
    assert!(autohint(base, 12.0, f64::NAN).is_none());
    assert!(autohint(base, 12.0, f64::INFINITY).is_none());
}

#[test]
fn prepare_outline_and_flatten_guard_non_finite_and_segment_budget() {
    // Reproducer from #12303: poisoned metrics must not turn outline y into NaN or blow up flatten.
    let poisoned = HintMetrics {
        upem: 1000.0,
        x_height: f64::NEG_INFINITY,
        cap_height: 700.0,
        max_y: 800.0,
        stem_height: 0.0,
    };
    for pipeline in [ApplePipeline::UNSMOOTHED, ApplePipeline::SMOOTHED] {
        let mut scratch = SmoothingScratch::default();
        scratch.path_a = vec![
            Cmd::Move([0.0, 0.0]),
            Cmd::Quad([5.0, 10.0], [10.0, 0.0]),
            Cmd::Close,
        ];
        prepare_outline_into(&mut scratch, pipeline, 12.0, 0.25, [0.0, 0.0], Some(poisoned));
        assert!(
            !scratch.path_a.is_empty() && scratch.path_a.len() < 128,
            "{pipeline:?}: unexpected flattened len {}",
            scratch.path_a.len()
        );
    }

    // Direct non-finite (and f32-overflowing) coordinates must abort immediately with 0 cmds.
    let bad_paths = [
        vec![Cmd::Move([0.0, 0.0]), Cmd::Quad([5.0, f64::NAN], [10.0, 0.0]), Cmd::Close],
        vec![Cmd::Move([0.0, 0.0]), Cmd::Cubic([0.0, f64::INFINITY], [5.0, 5.0], [10.0, 0.0]), Cmd::Close],
        vec![Cmd::Move([f64::NEG_INFINITY, 0.0]), Cmd::Line([10.0, 0.0]), Cmd::Close],
        vec![Cmd::Move([0.0, 0.0]), Cmd::Quad([0.0, 1e40], [10.0, 0.0]), Cmd::Close],
    ];
    let mut out = Vec::new();
    for path in &bad_paths {
        flatten_into(path, &mut out);
        assert!(out.is_empty(), "expected empty output for non-finite path, got {}", out.len());
        assert!(out.capacity() <= 64, "non-finite path over-allocated capacity {}", out.capacity());
    }

    // Extreme finite curves that would otherwise recurse to 2^23 (~8.4M) lines must abort at the
    // hard segment cap rather than allocating hundreds of MiB.
    for extreme in [
        vec![Cmd::Move([0.0, 0.0]), Cmd::Quad([0.0, 1e15], [10.0, 0.0]), Cmd::Close],
        vec![Cmd::Move([0.0, 0.0]), Cmd::Cubic([0.0, 1e15], [10.0, 1e15], [10.0, 0.0]), Cmd::Close],
    ] {
        let mut cap_out = Vec::new();
        flatten_into(&extreme, &mut cap_out);
        assert!(cap_out.is_empty(), "expected over-budget curve to clear output");
        assert!(
            cap_out.capacity() <= MAX_FLATTENED_SEGMENTS * 2,
            "capacity {} exceeded bounded budget",
            cap_out.capacity()
        );
    }
}

#[test]
fn outline_store_hint_rejects_non_finite_values() {
    let mut store = OutlineStore::empty();
    assert_eq!(store.hint([f64::NAN; 11]), 0);
    assert_eq!(store.hint([f64::INFINITY; 11]), 0);
    assert_eq!(store.hint([1e40; 11]), 0);

    let valid = [0.0, 1.0, 5.0, 5.0, 6.0, 6.0, 8.0, 8.0, 1.0, 1.0, 1.0];
    assert_ne!(store.hint(valid), 0);
}
