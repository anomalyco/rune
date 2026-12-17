mod common;

use common::{
    base_tables, build_layout, build_lookup, build_sfnt, cov1, gsub_single2, load_deflated,
    load_repo, pi16, pu16,
};
use rune_font::{
    Direction, FeatureSetting, FontRef, GlyphId, GlyphInfo, GlyphPosition, SFNT_TRUETYPE,
    ShapeBuffer, ShapeOptions, ShapePlan, ShapedGlyph, ShaperData, UnicodeBuffer, tags,
};

fn gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn clusters(buf: &ShapeBuffer) -> Vec<u32> {
    buf.glyphs().iter().map(|g| g.cluster).collect()
}

#[test]
fn canonical_nfd_decomposition_for_missing_precomposed_ibm_plex_mono() {
    let data = load_repo("crates/rune-text/assets/IBMPlexMono-Regular.ttf");
    let font = FontRef::from_data(&data).expect("parse IBM Plex Mono");
    let cmap = font.cmap().unwrap();
    assert!(
        cmap.map('\u{01E6}').is_none_or(|g| g == GlyphId::NOTDEF),
        "IBM Plex Mono should lack precomposed U+01E6"
    );
    let gid_g = cmap.map('G').unwrap();
    let gid_caron = cmap.map('\u{030C}').unwrap();
    let gid_eacute = cmap.map('\u{00E9}').unwrap();
    assert_ne!(gid_g, GlyphId::NOTDEF);
    assert_ne!(gid_caron, GlyphId::NOTDEF);
    assert_ne!(gid_eacute, GlyphId::NOTDEF);

    let mut buf = ShapeBuffer::new();
    let plan_no_ccmp = ShapePlan::new(
        &font,
        tags::LATN,
        None,
        Direction::Ltr,
        &[FeatureSetting::off(tags::CCMP)],
        &[],
    )
    .unwrap();
    plan_no_ccmp
        .shape(&font, "\u{01E6}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![gid_g.0, gid_caron.0]);
    assert_eq!(clusters(&buf), vec![0, 0]);

    // With default features via `Shaper` (`MonotoneGraphemes`), U+01E6 matches G + U+030C.
    let sdata = ShaperData::new(&font);
    let shaper = sdata.shaper(&font).build();
    let mut u_pre = UnicodeBuffer::new();
    u_pre.set_script(tags::LATN);
    u_pre.push_str("\u{01E6}");
    let g_pre = shaper.shape(u_pre, ShapeOptions::new());
    let mut u_nfd = UnicodeBuffer::new();
    u_nfd.set_script(tags::LATN);
    u_nfd.push_str("G\u{030C}");
    let g_nfd = shaper.shape(u_nfd, ShapeOptions::new());
    assert_eq!(g_pre.len(), 2);
    assert_eq!(g_pre.glyph_infos(), g_nfd.glyph_infos());
    assert_eq!(g_pre.glyph_positions(), g_nfd.glyph_positions());
    assert_eq!(g_pre.glyph_infos()[0].glyph_id, u32::from(gid_g.0));
    assert_ne!(g_pre.glyph_infos()[1].glyph_id, 0);
    assert_eq!(g_pre.glyph_infos()[0].cluster, 0);
    assert_eq!(g_pre.glyph_infos()[1].cluster, 0);

    // Surrounding clusters keep exact UTF-8 byte offsets and mapped precomposed é stays intact.
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    plan.shape(&font, "a\u{01E6}b", &[], &mut buf).unwrap();
    assert_eq!(clusters(&buf), vec![0, 1, 1, 3]);
    assert!(buf.glyphs().iter().all(|g| g.gid != GlyphId::NOTDEF));

    plan.shape(&font, "\u{00E9}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![gid_eacute.0]);
    assert_eq!(clusters(&buf), vec![0]);
}

#[test]
fn canonical_decomposition_shortest_recursive_ccc_singleton_and_partial() {
    let mut buf = ShapeBuffer::new();

    // Precomposed é (U+00E9) stays intact even when e + U+0301 are also mapped.
    let pre_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(8, &[('e', 1), ('\u{00E9}', 2), ('\u{0301}', 3)], &[]),
    );
    let pre_font = FontRef::from_data(&pre_bytes).unwrap();
    let pre_plan = ShapePlan::new(&pre_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    pre_plan
        .shape(&pre_font, "\u{00E9}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![2]);

    // U+1E08 (Ḉ) -> U+00C7 (Ç) + U+0301 stops at the shortest mapped pair when Ç is mapped.
    let short_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(
            12,
            &[('C', 1), ('\u{00C7}', 2), ('\u{0327}', 3), ('\u{0301}', 4)],
            &[],
        ),
    );
    let short_font = FontRef::from_data(&short_bytes).unwrap();
    let short_plan =
        ShapePlan::new(&short_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    short_plan
        .shape(&short_font, "\u{1E08}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![2, 4]);
    assert_eq!(clusters(&buf), vec![0, 0]);

    // When Ç is absent, U+1E08 recurses to C + U+0327 (ccc=202) + U+0301 (ccc=230), and a
    // following U+0323 (ccc=220) stably reorders between U+0327 and U+0301.
    let deep_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(
            12,
            &[('C', 1), ('\u{0327}', 3), ('\u{0301}', 4), ('\u{0323}', 5)],
            &[],
        ),
    );
    let deep_font = FontRef::from_data(&deep_bytes).unwrap();
    let deep_plan = ShapePlan::new(&deep_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    deep_plan
        .shape(&deep_font, "\u{1E08}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 3, 4]);
    assert_eq!(clusters(&buf), vec![0, 0, 0]);

    deep_plan
        .shape(&deep_font, "\u{1E08}\u{0323}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 3, 5, 4]);
    assert_eq!(clusters(&buf), vec![0, 0, 0, 0]);

    // Missing any required piece keeps .notdef instead of emitting a partial decomposition.
    let partial_bytes = build_sfnt(SFNT_TRUETYPE, base_tables(8, &[('G', 1)], &[]));
    let partial_font = FontRef::from_data(&partial_bytes).unwrap();
    let partial_plan =
        ShapePlan::new(&partial_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    partial_plan
        .shape(&partial_font, "\u{01E6}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![0]);

    // Canonical singleton U+212B (Å) -> U+00C5 (Å), or A + U+030A when Å is also absent.
    let s1_bytes = build_sfnt(SFNT_TRUETYPE, base_tables(8, &[('\u{00C5}', 6)], &[]));
    let s1_font = FontRef::from_data(&s1_bytes).unwrap();
    let s1_plan = ShapePlan::new(&s1_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    s1_plan.shape(&s1_font, "\u{212B}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![6]);

    let s2_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(8, &[('A', 1), ('\u{030A}', 7)], &[]),
    );
    let s2_font = FontRef::from_data(&s2_bytes).unwrap();
    let s2_plan = ShapePlan::new(&s2_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    s2_plan.shape(&s2_font, "\u{212B}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![1, 7]);
}

#[test]
fn default_ignorables_hidden_with_space_glyph_and_zeroed() {
    let mut buf = ShapeBuffer::new();

    // IBM Plex Mono maps U+200C/U+200D to distinct glyphs with visible outlines; both must be
    // replaced with the empty space glyph at zero advance and zero offset.
    let plex_data = load_repo("crates/rune-text/assets/IBMPlexMono-Regular.ttf");
    let plex = FontRef::from_data(&plex_data).expect("parse IBM Plex Mono");
    let pcmap = plex.cmap().unwrap();
    let p_space = pcmap.map(' ').unwrap();
    assert_ne!(pcmap.map('\u{200C}').unwrap(), p_space);
    assert_ne!(pcmap.map('\u{200D}').unwrap(), p_space);
    let p_plan = ShapePlan::new(&plex, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    for ch in ['\u{200C}', '\u{200D}', '\u{200B}', '\u{00AD}'] {
        let input = format!("a{ch}b");
        p_plan.shape(&plex, &input, &[], &mut buf).unwrap();
        assert_eq!(buf.len(), 3, "unexpected length for U+{:04X}", ch as u32);
        let mid = buf.glyphs()[1];
        assert_eq!(
            mid.gid, p_space,
            "expected space gid for U+{:04X}",
            ch as u32
        );
        assert_eq!(
            (mid.x_advance, mid.y_advance, mid.x_offset, mid.y_offset),
            (0.0, 0.0, 0.0, 0.0)
        );
        assert_eq!(mid.cluster, 1);
    }
    p_plan.shape(&plex, "a b", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[1].gid, p_space);
    assert!(buf.glyphs()[1].x_advance > 0.0);

    // Inter leaves U+2060 unmapped while mapping U+0020; matching HarfRust
    // `hide_default_ignorables`, U+2060 is replaced with Inter's space glyph at zero advance.
    let inter_data = load_deflated("rune-text/assets/Inter-Regular.ttf.deflate");
    let inter = FontRef::from_data(&inter_data).expect("parse Inter");
    let icmap = inter.cmap().unwrap();
    let i_space = icmap.map(' ').unwrap();
    assert!(icmap.map('\u{2060}').is_none_or(|g| g == GlyphId::NOTDEF));
    let i_plan = ShapePlan::new(&inter, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    i_plan.shape(&inter, "a\u{2060}b", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 3);
    assert_eq!(buf.glyphs()[1].gid, i_space);
    assert_eq!(
        (
            buf.glyphs()[1].x_advance,
            buf.glyphs()[1].y_advance,
            buf.glyphs()[1].x_offset,
            buf.glyphs()[1].y_offset,
        ),
        (0.0, 0.0, 0.0, 0.0)
    );
    assert_eq!(clusters(&buf), vec![0, 1, 4]);

    // When U+0020 is absent (or maps to .notdef), unmapped U+2060 is dropped rather than .notdef.
    for cmap in [
        &[('a', 1), ('b', 2)][..],
        &[(' ', 0), ('a', 1), ('b', 2)][..],
    ] {
        let bytes = build_sfnt(SFNT_TRUETYPE, base_tables(8, cmap, &[]));
        let font = FontRef::from_data(&bytes).unwrap();
        let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
        plan.shape(&font, "a\u{2060}b", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![1, 2]);
    }

    // A GSUB-substituted default-ignorable is preserved (not hidden), while an unsubstituted one
    // stays zeroed even if GPOS adjusts the replacement space glyph.
    let gsub = build_layout(
        &[(tags::CCMP, &[0])],
        &[build_lookup(1, 0, None, &[&gsub_single2(&[8], &[20])])],
        None,
    );
    let mut gp_s1 = Vec::new();
    for v in [1u16, 10, 0x0005] {
        pu16(&mut gp_s1, v);
    }
    pi16(&mut gp_s1, 40);
    pi16(&mut gp_s1, 100);
    gp_s1.extend_from_slice(&cov1(&[5]));
    let gpos = build_layout(
        &[(tags::DIST, &[0])],
        &[build_lookup(1, 0, None, &[&gp_s1])],
        None,
    );
    let mut tables = base_tables(
        24,
        &[
            (' ', 5),
            ('a', 1),
            ('b', 2),
            ('\u{200C}', 8),
            ('\u{200D}', 9),
        ],
        &[],
    );
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let syn_bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let syn_font = FontRef::from_data(&syn_bytes).unwrap();
    let syn_plan = ShapePlan::new(&syn_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();

    syn_plan
        .shape(&syn_font, "a\u{200C}b", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 20, 2]);
    assert_eq!(buf.glyphs()[1].x_advance, 500.0);

    syn_plan
        .shape(&syn_font, "a\u{200D}b", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 5, 2]);
    assert_eq!(
        (
            buf.glyphs()[1].x_advance,
            buf.glyphs()[1].y_advance,
            buf.glyphs()[1].x_offset,
            buf.glyphs()[1].y_offset,
        ),
        (0.0, 0.0, 0.0, 0.0)
    );

    syn_plan.shape(&syn_font, "a b", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![1, 5, 2]);
    assert_eq!(buf.glyphs()[1].x_offset, 40.0);
    assert_eq!(buf.glyphs()[1].x_advance, 600.0);
}

#[test]
fn buffer_allocated_bytes_tracks_retained_scratch_and_clear() {
    let data = load_deflated("rune-text/assets/Inter-Regular.ttf.deflate");
    let font = FontRef::from_data(&data).expect("parse Inter");
    let sample = "The quick brown fox jumps over the lazy dog 0123456789";

    let mut sb = ShapeBuffer::new();
    assert_eq!(sb.allocated_bytes(), 0);
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    plan.shape(&font, sample, &[], &mut sb).unwrap();
    let sb_bytes = sb.allocated_bytes();
    assert!(sb_bytes > sb.capacity() * core::mem::size_of::<ShapedGlyph>());
    sb.clear();
    assert_eq!(sb.allocated_bytes(), sb_bytes);

    let sdata = ShaperData::new(&font);
    let shaper = sdata.shaper(&font).build();
    let mut ub = UnicodeBuffer::new();
    assert_eq!(ub.allocated_bytes(), 0);
    ub.set_script(tags::LATN);
    ub.push_str(sample);
    let pre_shape = ub.allocated_bytes();
    assert!(pre_shape >= ub.capacity() * core::mem::size_of::<(char, u32)>());

    let gb = shaper.shape(ub, ShapeOptions::new());
    let gb_bytes = gb.allocated_bytes();
    let io_bytes = gb.info_capacity() * core::mem::size_of::<GlyphInfo>()
        + gb.position_capacity() * core::mem::size_of::<GlyphPosition>();
    assert!(gb_bytes > pre_shape);
    assert!(gb_bytes > io_bytes);

    let mut ub = gb.clear();
    assert_eq!(ub.allocated_bytes(), gb_bytes);

    ub.push_str(&sample.repeat(8));
    let gb_large = shaper.shape(ub, ShapeOptions::new());
    assert!(gb_large.allocated_bytes() > gb_bytes);
}
