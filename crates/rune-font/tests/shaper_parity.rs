mod common;

use common::{
    base_tables, build_layout, build_lookup, build_sfnt, cov1, gsub_single2, load_deflated,
    load_repo, pi16, pu16,
};
use rune_font::{
    BufferClusterLevel, Direction, Feature, FeatureSetting, FontRef, GlyphId, GlyphInfo,
    GlyphPosition, SFNT_TRUETYPE, ShapeBuffer, ShapeOptions, ShapePlan, ShapedGlyph, ShaperData,
    UnicodeBuffer, glyph_mask, is_default_ignorable, tags,
};

fn gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn clusters(buf: &ShapeBuffer) -> Vec<u32> {
    buf.glyphs().iter().map(|g| g.cluster).collect()
}

#[test]
fn canonical_nfd_decomposition_for_missing_precomposed_ibm_plex_mono() {
    let data = load_repo("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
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
    let plex_data = load_repo("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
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
    let inter_data = load_deflated("rune-text-fonts/assets/Inter-Regular.ttf.deflate");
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
    // Cover both space (5) and ZWJ (9) so GPOS adjusts ZWJ before zero-width + space-swap.
    gp_s1.extend_from_slice(&cov1(&[5, 9]));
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

    // Space-less font: retained mapped default-ignorable still has y_offset zeroed after GPOS.
    let mut gp_y = Vec::new();
    for v in [1u16, 8, 0x0002] {
        pu16(&mut gp_y, v);
    }
    pi16(&mut gp_y, 25);
    gp_y.extend_from_slice(&cov1(&[9]));
    let mut ns_tables = base_tables(12, &[('a', 1), ('\u{200D}', 9)], &[]);
    ns_tables.push((
        tags::GPOS,
        build_layout(
            &[(tags::DIST, &[0])],
            &[build_lookup(1, 0, None, &[&gp_y])],
            None,
        ),
    ));
    let ns_bytes = build_sfnt(SFNT_TRUETYPE, ns_tables);
    let ns_font = FontRef::from_data(&ns_bytes).unwrap();
    let ns_plan = ShapePlan::new(&ns_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    ns_plan.shape(&ns_font, "a\u{200D}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![1, 9]);
    let z = buf.glyphs()[1];
    assert_eq!(
        (z.x_advance, z.y_advance, z.x_offset, z.y_offset),
        (0.0, 0.0, 0.0, 0.0)
    );
}

#[test]
fn buffer_allocated_bytes_tracks_retained_scratch_and_clear() {
    let data = load_deflated("rune-text-fonts/assets/Inter-Regular.ttf.deflate");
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

#[test]
fn post_gpos_default_ignorable_hiding_preserves_inter_cgj_kern_and_mark() {
    let data = load_deflated("rune-text-fonts/assets/Inter-Regular.ttf.deflate");
    let font = FontRef::from_data(&data).expect("parse Inter");
    let cmap = font.cmap().unwrap();
    let gid_space = cmap.map(' ').unwrap();
    let gid_a = cmap.map('A').unwrap();
    assert_ne!(cmap.map('\u{034F}').unwrap(), gid_space);

    let mut buf = ShapeBuffer::new();
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    plan.shape(&font, "AV", &[], &mut buf).unwrap();
    let av_adv = buf.glyphs()[0].x_advance;
    assert_eq!(av_adv, 1413.0 - 140.0);

    // U+034F (CGJ) stays GDEF Mark during GPOS so `AV` keeps its -140 kerning, then swaps to
    // Inter's space glyph at zero advance and offset after positioning.
    plan.shape(&font, "A\u{034F}V", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 3);
    assert_eq!(buf.glyphs()[0].gid, gid_a);
    assert_eq!(buf.glyphs()[0].x_advance, av_adv);
    let cgj = buf.glyphs()[1];
    assert_eq!(cgj.gid, gid_space);
    assert_eq!(
        (cgj.x_advance, cgj.y_advance, cgj.x_offset, cgj.y_offset),
        (0.0, 0.0, 0.0, 0.0)
    );

    // Likewise, `b\u{034F}\u{0301}` (no precomposed Unicode code point) keeps acute's MarkToBase
    // offset onto `b` when `ccmp` is off.
    let no_ccmp = ShapePlan::new(
        &font,
        tags::LATN,
        None,
        Direction::Ltr,
        &[FeatureSetting::off(tags::CCMP)],
        &[],
    )
    .unwrap();
    no_ccmp.shape(&font, "b\u{0301}", &[], &mut buf).unwrap();
    let acute_plain = buf.glyphs()[1];
    assert!(acute_plain.x_offset != 0.0 || acute_plain.y_offset != 0.0);

    no_ccmp
        .shape(&font, "b\u{034F}\u{0301}", &[], &mut buf)
        .unwrap();
    assert_eq!(buf.len(), 3);
    assert_eq!(buf.glyphs()[1].gid, gid_space);
    assert_eq!(buf.glyphs()[1].x_advance, 0.0);
    assert_eq!(
        (buf.glyphs()[2].x_offset, buf.glyphs()[2].y_offset),
        (acute_plain.x_offset, acute_plain.y_offset)
    );

    // Unmatched variation selector U+FE0F (unclassified GID 0 during GPOS) must also be skipped
    // during kerning and mark attachment, then swapped to the space glyph.
    plan.shape(&font, "A\u{FE0F}V", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 3);
    assert_eq!(buf.glyphs()[0].x_advance, av_adv);
    assert_eq!(buf.glyphs()[1].gid, gid_space);
    assert_eq!(
        (
            buf.glyphs()[1].x_advance,
            buf.glyphs()[1].y_advance,
            buf.glyphs()[1].x_offset,
            buf.glyphs()[1].y_offset,
        ),
        (0.0, 0.0, 0.0, 0.0)
    );

    no_ccmp
        .shape(&font, "b\u{FE0F}\u{0301}", &[], &mut buf)
        .unwrap();
    assert_eq!(buf.len(), 3);
    assert_eq!(buf.glyphs()[1].gid, gid_space);
    assert_eq!(
        (buf.glyphs()[2].x_offset, buf.glyphs()[2].y_offset),
        (acute_plain.x_offset, acute_plain.y_offset)
    );
}

#[test]
fn indic_split_matras_and_harfrust_exceptions_are_respected() {
    let mut buf = ShapeBuffer::new();

    // Unmapped Sinhala U+0DDA must be split by the Indic shaper (not generic normalization) so its
    // trailing U+0DCA carries `MatraPost` instead of `Halant` and leaves `ma` at cluster 6.
    let sinh_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(
            16,
            &[
                ('\u{0D9A}', 1),
                ('\u{0DB8}', 2),
                ('\u{0DD9}', 3),
                ('\u{0DCA}', 4),
            ],
            &[],
        ),
    );
    let sinh = FontRef::from_data(&sinh_bytes).unwrap();
    let plan = ShapePlan::new(&sinh, tags::SINH, None, Direction::Ltr, &[], &[]).unwrap();
    plan.shape(&sinh, "\u{0D9A}\u{0DDA}\u{0DB8}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![3, 1, 4, 2]);
    assert_eq!(clusters(&buf), vec![0, 0, 0, 6]);
    assert_eq!(buf.mask(2).unwrap() & glyph_mask::HALN, 0);

    // HarfRust `indic.rs::decompose` excludes U+0931, U+09DC, U+09DD, and U+0B94 even when their
    // canonical pieces are mapped.
    let exc_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(
            16,
            &[
                ('\u{0930}', 1),
                ('\u{093C}', 2),
                ('\u{09A1}', 3),
                ('\u{09A2}', 4),
                ('\u{09BC}', 5),
                ('\u{0B92}', 6),
                ('\u{0BD7}', 7),
            ],
            &[],
        ),
    );
    let exc = FontRef::from_data(&exc_bytes).unwrap();
    for (script, ch) in [
        (tags::DEV2, "\u{0931}"),
        (tags::BNG2, "\u{09DC}"),
        (tags::BNG2, "\u{09DD}"),
        (tags::TML2, "\u{0B94}"),
    ] {
        let p = ShapePlan::new(&exc, script, None, Direction::Ltr, &[], &[]).unwrap();
        p.shape(&exc, ch, &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![0], "expected no decomposition for {ch:?}");
    }
}

#[test]
fn cluster_level_characters_preserved_and_arabic_marks_reordered() {
    let deep_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(
            12,
            &[('C', 1), ('\u{0327}', 3), ('\u{0301}', 4), ('\u{0323}', 5)],
            &[],
        ),
    );
    let deep = FontRef::from_data(&deep_bytes).unwrap();
    let sdata = ShaperData::new(&deep);
    let shaper = sdata.shaper(&deep).build();

    let mut ub_chars = UnicodeBuffer::new();
    ub_chars.set_script(tags::LATN);
    ub_chars.set_cluster_level(BufferClusterLevel::Characters);
    ub_chars.push_str("\u{1E08}\u{0323}");
    let gb_chars = shaper.shape(ub_chars, ShapeOptions::new());
    let ids: Vec<u32> = gb_chars.glyph_infos().iter().map(|i| i.glyph_id).collect();
    let cls: Vec<u32> = gb_chars.glyph_infos().iter().map(|i| i.cluster).collect();
    assert_eq!(ids, vec![1, 3, 5, 4]);
    assert_eq!(cls, vec![0, 0, 3, 0]);

    let mut ub_mono = gb_chars.clear();
    ub_mono.set_script(tags::LATN);
    ub_mono.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
    ub_mono.push_str("\u{1E08}\u{0323}");
    let gb_mono = shaper.shape(ub_mono, ShapeOptions::new());
    let mono_cls: Vec<u32> = gb_mono.glyph_infos().iter().map(|i| i.cluster).collect();
    assert_eq!(mono_cls, vec![0, 0, 0, 0]);

    // Unmapped U+0623 decomposes to U+0627 + U+0654 (hamza above, UTR #53 MCM). Shadda (U+0651,
    // mcc 27) moves before fatha (U+064E, mcc 31), and hamza above rotates ahead of both.
    let arab_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(
            12,
            &[
                ('\u{0627}', 1),
                ('\u{0654}', 2),
                ('\u{064E}', 3),
                ('\u{0651}', 4),
                ('\u{0655}', 5),
            ],
            &[],
        ),
    );
    let arab = FontRef::from_data(&arab_bytes).unwrap();
    let mut buf = ShapeBuffer::new();
    let p_ltr = ShapePlan::new(&arab, tags::ARAB, None, Direction::Ltr, &[], &[]).unwrap();
    p_ltr
        .shape(&arab, "\u{0623}\u{064E}\u{0651}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 2, 4, 3]);

    // CCC220 MCM (U+0655 from U+0625) precedes CCC230 MCM (U+0654), both ahead of shadda + fatha.
    p_ltr
        .shape(&arab, "\u{0625}\u{064E}\u{0651}\u{0654}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 5, 2, 4, 3]);

    let p_rtl = ShapePlan::new(&arab, tags::ARAB, None, Direction::Rtl, &[], &[]).unwrap();
    p_rtl
        .shape(&arab, "\u{0623}\u{064E}\u{0651}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![3, 4, 2, 1]);

    // Non-monotone `Characters` preserves caller cluster IDs across Arabic mark promotion too.
    let a_data = ShaperData::new(&arab);
    let a_shaper = a_data.shaper(&arab).build();
    let mut ub_a = UnicodeBuffer::new();
    ub_a.set_script(tags::ARAB);
    ub_a.set_direction(Direction::Ltr);
    ub_a.set_cluster_level(BufferClusterLevel::Characters);
    ub_a.push_str("\u{0623}\u{064E}\u{0651}");
    let gb_a = a_shaper.shape(ub_a, ShapeOptions::new());
    let a_cls: Vec<u32> = gb_a.glyph_infos().iter().map(|i| i.cluster).collect();
    assert_eq!(a_cls, vec![0, 0, 4, 2]);

    // Pre-decomposed Arabic mark sequences (no decomposition triggered) still reorder.
    p_ltr
        .shape(&arab, "\u{0627}\u{0654}\u{064E}\u{0651}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 2, 4, 3]);
    p_ltr
        .shape(&arab, "\u{0627}\u{064E}\u{0651}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![1, 4, 3]);
}

#[test]
fn hangul_fillers_not_hidden_and_unmatched_variation_selectors_retained() {
    for ch in [
        '\u{115F}',
        '\u{1160}',
        '\u{3164}',
        '\u{FFA0}',
        '\u{1BCA0}',
        '\u{1BCA3}',
    ] {
        assert!(
            !is_default_ignorable(ch),
            "U+{:04X} must not be default-ignorable",
            ch as u32
        );
    }

    let mut buf = ShapeBuffer::new();
    let filler_bytes = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(16, &[(' ', 5), ('a', 1), ('\u{3164}', 12)], &[]),
    );
    let filler = FontRef::from_data(&filler_bytes).unwrap();
    let f_plan = ShapePlan::new(&filler, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    f_plan.shape(&filler, "a\u{3164}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![1, 12]);
    assert_eq!(buf.glyphs()[1].x_advance, 500.0);

    // Unsupported U+FE0F stays in the buffer for GSUB, then hides to the space glyph if untouched.
    let inter_data = load_deflated("rune-text-fonts/assets/Inter-Regular.ttf.deflate");
    let inter = FontRef::from_data(&inter_data).unwrap();
    let icmap = inter.cmap().unwrap();
    let i_space = icmap.map(' ').unwrap();
    let i_plan = ShapePlan::new(&inter, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    i_plan.shape(&inter, "a\u{FE0F}", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 2);
    assert_eq!(buf.glyphs()[1].gid, i_space);
    assert_eq!(buf.glyphs()[1].x_advance, 0.0);

    let gsub = build_layout(
        &[(tags::CCMP, &[0])],
        &[build_lookup(1, 0, None, &[&gsub_single2(&[6], &[30])])],
        None,
    );
    let mut tables = base_tables(32, &[(' ', 5), ('a', 1), ('\u{FE0F}', 6)], &[]);
    tables.push((tags::GSUB, gsub));
    let vs_bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let vs_font = FontRef::from_data(&vs_bytes).unwrap();
    let vs_plan = ShapePlan::new(&vs_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    vs_plan.shape(&vs_font, "a\u{FE0F}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![1, 30]);
}

#[test]
fn composed_diacritics_and_rlo_latin_match_harfrust_order() {
    let data = load_repo("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
    let font = FontRef::from_data(&data).expect("parse IBM Plex Mono");
    let cmap = font.cmap().unwrap();
    let gid_a_dia = cmap.map('\u{00E4}').unwrap();
    let gid_macron = cmap.map('\u{0304}').unwrap();
    let gid_a = cmap.map('a').unwrap();
    let gid_b = cmap.map('b').unwrap();
    let gid_c = cmap.map('c').unwrap();

    // `a + U+0308` composes to `ä` before `ccmp` can ligate `U+0308 + U+0304`, leaving `[ä, 0304]`.
    let mut buf = ShapeBuffer::new();
    let p_ltr = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    for sample in ["a\u{0308}\u{0304}", "\u{00E4}\u{0304}"] {
        p_ltr.shape(&font, sample, &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![gid_a_dia.0, gid_macron.0], "{sample:?}");
    }

    // Native-LTR `latn` forced RTL (e.g. RLO) flips grapheme groups to LTR while preserving target
    // `RightToLeft` direction: marks stay after their base (`[ä, 0304]`), clusters stay monotone.
    let sdata = ShaperData::new(&font);
    let shaper = sdata.shaper(&font).build();
    let mut ub = UnicodeBuffer::new();
    for sample in ["a\u{0308}\u{0304}", "\u{00E4}\u{0304}"] {
        ub.set_script(tags::LATN);
        ub.set_direction(Direction::RightToLeft);
        ub.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
        ub.push_str(sample);
        let gb = shaper.shape(ub, ShapeOptions::new());
        assert_eq!(gb.direction(), Direction::RightToLeft);
        assert_eq!(
            gb.glyph_infos()
                .iter()
                .map(|i| (i.glyph_id, i.cluster))
                .collect::<Vec<_>>(),
            vec![(u32::from(gid_a_dia.0), 0), (u32::from(gid_macron.0), 0)],
            "{sample:?}"
        );
        ub = gb.clear();
    }
    ub.set_script(tags::LATN);
    ub.set_direction(Direction::RightToLeft);
    ub.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
    ub.push_str("abc");
    let gb = shaper.shape(ub, ShapeOptions::new());
    assert_eq!(
        gb.glyph_infos()
            .iter()
            .map(|i| (i.glyph_id, i.cluster))
            .collect::<Vec<_>>(),
        vec![
            (u32::from(gid_c.0), 2),
            (u32::from(gid_b.0), 1),
            (u32::from(gid_a.0), 0),
        ]
    );

    // Unsorted marks reorder before composition: `A + U+0302 + U+0323` -> `U+1EAC` (gid 409).
    p_ltr
        .shape(&font, "A\u{0302}\u{0323}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![409]);

    // `MonotoneGraphemes` shares emoji-modifier boundaries with `reverse_graphemes` (`[8, 0, 0]`).
    let mut ub = gb.clear();
    ub.set_script(tags::LATN);
    ub.set_direction(Direction::RightToLeft);
    ub.set_cluster_level(BufferClusterLevel::MonotoneGraphemes);
    ub.push_str("\u{1F44D}\u{1F3FD}A");
    let gb = shaper.shape(ub, ShapeOptions::new());
    let emoji_cls: Vec<u32> = gb.glyph_infos().iter().map(|i| i.cluster).collect();
    assert_eq!(emoji_cls, vec![8, 0, 0]);

    // Ranged `rtla` default follows target RTL direction even when `latn` flips to native LTR.
    let mut rt = base_tables(32, &[('a', 1), ('b', 2)], &[500; 32]);
    let rtla_lu = [build_lookup(
        1,
        0,
        None,
        &[&gsub_single2(&[1, 2], &[10, 20])],
    )];
    rt.push((
        tags::GSUB,
        build_layout(&[(tags::RTLA, &[0])], &rtla_lu, None),
    ));
    let r_bytes = build_sfnt(SFNT_TRUETYPE, rt);
    let r_font = FontRef::from_data(&r_bytes).unwrap();
    let r_feats = [Feature::with_range(tags::RTLA, 0, 0, 1)];
    let mut ub = UnicodeBuffer::new();
    ub.set_script(tags::LATN);
    ub.set_direction(Direction::RightToLeft);
    ub.push_str("ab");
    let gb = ShaperData::new(&r_font)
        .shaper(&r_font)
        .build()
        .shape(ub, ShapeOptions::new().features(&r_feats));
    let r_out: Vec<(u32, u32)> = gb
        .glyph_infos()
        .iter()
        .map(|i| (i.glyph_id, i.cluster))
        .collect();
    assert_eq!(r_out, vec![(20, 1), (1, 0)]);
}
