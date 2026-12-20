use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{Attributes, FallbackKey, GenericFamily, Script};

const INTER_REG: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const GEIST_VAR: &[u8] = include_bytes!("../../../../www/public/fonts/geist.ttf");

/// Builds a minimal SFNT covering sorted inclusive Unicode scalar ranges in cmap format 12.
fn build_ranges_sfnt(family: &str, ranges: &[(u32, u32)]) -> Vec<u8> {
    let mut os2 = vec![0u8; 78];
    os2[4..6].copy_from_slice(&400u16.to_be_bytes());
    os2[6..8].copy_from_slice(&5u16.to_be_bytes());
    os2[62..64].copy_from_slice(&0x0040u16.to_be_bytes());

    let mut string_buf = Vec::new();
    let mut rec_buf = Vec::new();
    for (name_id, text) in [(1u16, family), (2, "Regular"), (4, family)] {
        let offset = string_buf.len() as u16;
        for u in text.encode_utf16() { string_buf.extend_from_slice(&u.to_be_bytes()); }
        let len = (string_buf.len() as u16) - offset;
        for v in [3u16, 1, 0x0409, name_id, len, offset] { rec_buf.extend_from_slice(&v.to_be_bytes()); }
    }
    let mut name = Vec::new();
    for v in [0u16, 3, 6 + rec_buf.len() as u16] { name.extend_from_slice(&v.to_be_bytes()); }
    name.extend_from_slice(&rec_buf);
    name.extend_from_slice(&string_buf);

    let subtable_len = 16u32 + (ranges.len() as u32) * 12;
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] { cmap.extend_from_slice(&v.to_be_bytes()); }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] { cmap.extend_from_slice(&v.to_be_bytes()); }
    for v in [subtable_len, 0, ranges.len() as u32] { cmap.extend_from_slice(&v.to_be_bytes()); }
    let mut next_gid = 1u32;
    for &(start, end) in ranges {
        for v in [start, end, next_gid] { cmap.extend_from_slice(&v.to_be_bytes()); }
        next_gid += end - start + 1;
    }

    let mut tables = vec![(*b"OS/2", os2), (*b"cmap", cmap), (*b"name", name)];
    tables.sort_by_key(|(tag, _)| *tag);
    let mut sfnt = vec![0u8, 1, 0, 0];
    for v in [tables.len() as u16, 0, 0, 0] { sfnt.extend_from_slice(&v.to_be_bytes()); }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        for v in [0u32, offset as u32, data.len() as u32] { sfnt.extend_from_slice(&v.to_be_bytes()); }
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        sfnt.extend_from_slice(&data);
        while sfnt.len() % 4 != 0 { sfnt.push(0); }
    }
    sfnt
}

#[test]
fn zero_alloc_face_walk_nfd_direct_ranking_and_mixed_script_shaping_zero_ulp_parity() {
    use crate::engine::{
        AnalysisMode, BaseDirection, EngineScratch, FamilyStack, LineBreakConfig, SpanInput,
    };

    // 1. Verify `select_face_for_cluster` NEVER breaks early on NFD fallback (`direct == false`,
    // `covers_all() == true`, `is_complete() == false`) when a later family has a direct cmap
    // glyph for U+00E9 ('é').
    let mut nfd_col = FontCollection::new();
    // Single face covering BOTH ASCII ('e') and U+0301 (combining acute), but NOT U+00E9.
    nfd_col.register_fonts(
        FontBlob::from_vec(build_ranges_sfnt("DecompOnly", &[(0x0020, 0x007E), (0x0300, 0x0308)])),
        None,
    );
    // DirectOnly covers U+00E9 directly.
    nfd_col.register_fonts(FontBlob::from_vec(build_ranges_sfnt("DirectOnly", &[(0x00E9, 0x00E9)])), None);
    let decomp_id = nfd_col.family_id("DecompOnly").unwrap();
    let direct_id = nfd_col.family_id("DirectOnly").unwrap();

    // Cluster for precomposed 'é' (U+00E9): single-face NFD match on `DirectOnly` must beat
    // partial/NFD fallback from `DecompOnly`.
    let mut analyzer = crate::engine::Analyzer::new();
    let mut analysis = crate::engine::Analysis::default();
    let e_acute = "\u{00E9}";
    analyzer.analyze(e_acute, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[], &mut analysis);
    let mut cluster = crate::engine::shaper::cluster_map::GraphemeCluster::default();
    cluster.populate(e_acute, analysis.char_info(), 0..1, 0..e_acute.len());
    let mut fam_buf = Vec::new();
    let selected = crate::engine::shaper::cluster_map::select_face_for_cluster(
        &nfd_col,
        &[decomp_id, direct_id],
        Attributes::default(),
        Script::from_bytes(*b"Latn"),
        None,
        &cluster,
        &mut fam_buf,
    )
    .expect("face selected for U+00E9");
    assert_eq!(selected.family, Some(direct_id), "direct cmap glyph must beat earlier NFD-only fallback");

    // 2. Mixed-script + ligature + combining + Indic + Hangul + RTL shaping: Private vs Shared
    // collections must produce 0-ULP bit-identical Stage-1 output.
    let mut priv_col = FontCollection::new();
    priv_col.register_fonts(FontBlob::from_static(INTER_REG), None);
    priv_col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    priv_col.register_fonts(FontBlob::from_static(GEIST_VAR), None);
    let inter_id = priv_col.family_id("Inter").unwrap();
    let geist_id = priv_col.family_id("Geist").unwrap();
    priv_col.set_generic_families(GenericFamily::SansSerif, [inter_id, geist_id]);
    priv_col.set_fallbacks(FallbackKey::new(Script::from_bytes(*b"Deva"), None), [geist_id]);
    priv_col.set_fallbacks(FallbackKey::new(Script::from_bytes(*b"Hang"), None), [geist_id]);

    let mut shared_col = priv_col.clone();
    shared_col.make_shared();

    let mixed_samples = [
        "fi fl ffi office waffle -> <= >= !=",
        "caf\u{00E9} e\u{0301} a\u{0308} n\u{0303} A\u{030A}",
        "Hello \u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947} \u{0915}\u{094D}\u{0937} \u{D55C}\u{AE00} \u{1100}\u{1161}\u{11A8} \u{0645}\u{0631}\u{062D}\u{0628}\u{0627} \u{4E16}\u{754C}",
    ];
    let mut s_priv = EngineScratch::new();
    let mut s_shared = EngineScratch::new();
    let span = SpanInput::plain(FamilyStack::from_slice(&[inter_id]), 15.0);
    for sample in mixed_samples {
        let a = s_priv.shape_paragraph(
            sample, &span, &[], &[], &[], BaseDirection::Auto,
            AnalysisMode::default(), LineBreakConfig::default(), true, &priv_col,
        );
        let b = s_shared.shape_paragraph(
            sample, &span, &[], &[], &[], BaseDirection::Auto,
            AnalysisMode::default(), LineBreakConfig::default(), true, &shared_col,
        );
        assert_eq!(a.runs.len(), b.runs.len(), "run count parity for {sample:?}");
        assert_eq!(a.clusters.len(), b.clusters.len(), "cluster count parity for {sample:?}");
        assert_eq!(a.glyphs.len(), b.glyphs.len(), "glyph count parity for {sample:?}");
        for (ra, rb) in a.runs.iter().zip(b.runs.iter()) {
            assert_eq!(ra.advance.to_bits(), rb.advance.to_bits(), "run advance 0-ULP parity");
            assert_eq!(ra.flags, rb.flags);
        }
        for (ca, cb) in a.clusters.iter().zip(b.clusters.iter()) {
            assert_eq!(ca.advance.to_bits(), cb.advance.to_bits(), "cluster advance 0-ULP parity");
            assert_eq!(ca.glyph_data, cb.glyph_data);
            assert_eq!(ca.flags, cb.flags);
        }
        for (ga, gb) in a.glyphs.iter().zip(b.glyphs.iter()) {
            assert_eq!(ga.id, gb.id);
            assert_eq!(ga.x.to_bits(), gb.x.to_bits());
            assert_eq!(ga.y.to_bits(), gb.y.to_bits());
            assert_eq!(ga.advance.to_bits(), gb.advance.to_bits());
        }
    }
}

fn build_var_sfnt(family: &str, localized: Option<&str>, max_wght: i16) -> Vec<u8> {
    let mut os2 = vec![0u8; 78];
    os2[4..6].copy_from_slice(&500u16.to_be_bytes());
    os2[6..8].copy_from_slice(&5u16.to_be_bytes());
    os2[62..64].copy_from_slice(&0x0040u16.to_be_bytes());

    let mut entries = vec![(0x0409u16, 1u16, family), (0x0409, 2, "Medium"), (0x0409, 4, family)];
    if let Some(loc) = localized {
        entries.push((0x0404, 1, loc));
    }
    entries.sort_by_key(|&(lang, id, _)| (lang, id));
    let (mut string_buf, mut rec_buf) = (Vec::new(), Vec::new());
    for (lang, name_id, text) in &entries {
        let offset = string_buf.len() as u16;
        for u in text.encode_utf16() { string_buf.extend_from_slice(&u.to_be_bytes()); }
        let len = (string_buf.len() as u16) - offset;
        for v in [3u16, 1, *lang, *name_id, len, offset] { rec_buf.extend_from_slice(&v.to_be_bytes()); }
    }
    let mut name = Vec::new();
    for v in [0u16, entries.len() as u16, 6 + rec_buf.len() as u16] { name.extend_from_slice(&v.to_be_bytes()); }
    name.extend_from_slice(&rec_buf);
    name.extend_from_slice(&string_buf);

    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] { cmap.extend_from_slice(&v.to_be_bytes()); }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] { cmap.extend_from_slice(&v.to_be_bytes()); }
    for v in [28u32, 0, 1, 0x4E00, 0x9FFF, 1] { cmap.extend_from_slice(&v.to_be_bytes()); }

    let mut fvar = Vec::new();
    for v in [1u16, 0, 16, 2, 1, 20, 0, 8] { fvar.extend_from_slice(&v.to_be_bytes()); }
    fvar.extend_from_slice(b"wght");
    for v in [100i32, 500, i32::from(max_wght)] { fvar.extend_from_slice(&(v << 16).to_be_bytes()); }
    for v in [0u16, 256] { fvar.extend_from_slice(&v.to_be_bytes()); }

    let mut tables = vec![(*b"OS/2", os2), (*b"cmap", cmap), (*b"fvar", fvar), (*b"name", name)];
    tables.sort_by_key(|(tag, _)| *tag);
    let mut sfnt = vec![0u8, 1, 0, 0];
    for v in [tables.len() as u16, 0, 0, 0] { sfnt.extend_from_slice(&v.to_be_bytes()); }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        for v in [0u32, offset as u32, data.len() as u32] { sfnt.extend_from_slice(&v.to_be_bytes()); }
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        sfnt.extend_from_slice(&data);
        while sfnt.len() % 4 != 0 { sfnt.push(0); }
    }
    sfnt
}

fn pack_ttc(fonts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"ttcf");
    for v in [1u16, 0] { out.extend_from_slice(&v.to_be_bytes()); }
    out.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
    out.resize(12 + fonts.len() * 4, 0);
    for (idx, font) in fonts.iter().enumerate() {
        while out.len() % 4 != 0 { out.push(0); }
        let face_off = out.len() as u32;
        out[12 + idx * 4..16 + idx * 4].copy_from_slice(&face_off.to_be_bytes());
        out.extend_from_slice(font);
        let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
        for t in 0..num_tables {
            let pos = face_off as usize + 12 + t * 16 + 8;
            let orig = u32::from_be_bytes([out[pos], out[pos + 1], out[pos + 2], out[pos + 3]]);
            out[pos..pos + 4].copy_from_slice(&(orig + face_off).to_be_bytes());
        }
    }
    out
}

#[test]
fn hidden_pingfang_variable_face_merges_into_public_family_for_bold_weights() {
    use crate::fonts::aliases::FamilyAliases;
    use crate::fonts::collection::FontInfoOverride;
    use crate::fonts::locale::{FontStyle, FontWeight, FontWidth};

    let f0 = build_var_sfnt("PingFang TC", Some("\u{860B}\u{65B9}-\u{7E41}"), 600);
    let f1 = build_var_sfnt(".PingFang TC", Some(".\u{860B}\u{65B9}-\u{7E41}"), 900);
    let f2 = build_var_sfnt(".PingFang UI TC", None, 900);
    let f3 = build_var_sfnt(".PingFang Watch TC", None, 900);
    let ttc = pack_ttc(&[&f0, &f1, &f2, &f3]);

    let mut col = FontCollection::new();
    let registered = col.register_fonts(FontBlob::from_vec(ttc.clone()), None);
    let mut aliases = FamilyAliases::default();
    aliases.record_faces(&col, &ttc, &registered);

    let tc = col.family_id("PingFang TC").expect("PingFang TC registered");
    assert_eq!(col.family_id(".PingFang TC"), None);
    let ui = col.family_id(".PingFang UI TC").expect(".PingFang UI TC kept distinct");
    let watch = col.family_id(".PingFang Watch TC").expect(".PingFang Watch TC kept distinct");
    assert_ne!(tc, ui);
    assert_ne!(tc, watch);
    assert_ne!(ui, watch);
    for alias in [".PingFang TC", "\u{860B}\u{65B9}-\u{7E41}", ".\u{860B}\u{65B9}-\u{7E41}"] {
        assert_eq!(aliases.resolve_id(&col, alias), Some(tc), "alias {alias:?}");
    }

    let at = |w| Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(w));
    for w in [400.0, 440.0, 600.0] {
        assert_eq!(col.first_matching_face(&[tc], at(w)).unwrap().face.index(), 0, "wght {w}");
    }
    for w in [670.0, 700.0, 800.0, 900.0] {
        assert_eq!(col.first_matching_face(&[tc], at(w)).unwrap().face.index(), 1, "wght {w}");
    }

    // Explicit `override_name` bypasses `.PingFang *` remapping.
    let ov = FontInfoOverride { family_name: Some(".PingFang TC".into()), ..Default::default() };
    col.register_fonts(FontBlob::from_vec(f1), Some(ov));
    assert_ne!(col.family_id(".PingFang TC").unwrap(), tc);
}
