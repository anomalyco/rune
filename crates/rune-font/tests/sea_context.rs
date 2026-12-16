mod common;

use common::{
    approx, base_tables, build_layout, build_lookup, build_sfnt, classdef1, cov1, gsub_multiple,
    gsub_single2, pi16, pu16, pu32,
};
use rune_font::{
    ComplexShaper, Direction, FeatureSetting, FontRef, MAX_LOOKUP_OPS, MAX_NESTING_DEPTH,
    SFNT_TRUETYPE, ShapeBuffer, ShapePlan, Tag, glyph_mask, guess_script_direction, lookup_flag,
    tags, thai_combining_class, tibetan_combining_class,
};

fn gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn clusters(buf: &ShapeBuffer) -> Vec<u32> {
    buf.glyphs().iter().map(|g| g.cluster).collect()
}

fn cmap_zip(chars: &str, ids: &[u16]) -> Vec<(char, u16)> {
    chars.chars().zip(ids.iter().copied()).collect()
}

fn single_lu(from: u16, to: u16) -> Vec<u8> {
    build_lookup(1, 0, None, &[&gsub_single2(&[from], &[to])])
}

fn pu16s(o: &mut Vec<u8>, vals: &[u16]) {
    for &v in vals {
        pu16(o, v);
    }
}

fn build_gdef(glyph_classes: &[u16], mac_classes: Option<&[u16]>, mfs: Option<&[u16]>) -> Vec<u8> {
    let gcd = classdef1(1, glyph_classes);
    let mac = mac_classes.map(|c| classdef1(1, c));
    let mfs_tbl = mfs.map(|gs| {
        let mut o = Vec::new();
        pu16s(&mut o, &[1, 1]);
        pu32(&mut o, 8);
        o.extend_from_slice(&cov1(gs));
        o
    });
    let mut off = if mfs_tbl.is_some() { 14 } else { 12 };
    let gcd_off = off as u16;
    off += gcd.len();
    let mac_off = if let Some(m) = &mac {
        let p = off as u16;
        off += m.len();
        p
    } else {
        0
    };
    let mut out = Vec::new();
    pu16s(
        &mut out,
        &[1, u16::from(mfs_tbl.is_some()) * 2, gcd_off, 0, 0, mac_off],
    );
    if mfs_tbl.is_some() {
        pu16(&mut out, off as u16);
    }
    out.extend_from_slice(&gcd);
    if let Some(m) = mac {
        out.extend_from_slice(&m);
    }
    if let Some(mf) = mfs_tbl {
        out.extend_from_slice(&mf);
    }
    out
}

fn build_layout_script(script: Tag, features: &[(Tag, &[u16])], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut data = build_layout(features, lookups, None);
    // ScriptList starts at byte 10: [count: u16][tag: 4 bytes].
    data[12..16].copy_from_slice(&script.to_bytes());
    data
}

fn lig_lu(flag: u16, first: u16, rest: &[u16], lig: u16) -> Vec<u8> {
    build_lookup(4, flag, None, &[&gsub_lig(first, rest, lig)])
}

fn gsub_lig(first: u16, rest: &[u16], lig_gid: u16) -> Vec<u8> {
    let cov = cov1(&[first]);
    let mut out = Vec::new();
    pu16s(&mut out, &[1, 8, 1, (8 + cov.len()) as u16]);
    out.extend_from_slice(&cov);
    pu16s(&mut out, &[1, 4, lig_gid, (rest.len() + 1) as u16]);
    pu16s(&mut out, rest);
    out
}

fn ctx_fmt3(inputs: &[u16], records: &[(u16, u16)]) -> Vec<u8> {
    let covs: Vec<Vec<u8>> = inputs.iter().map(|&g| cov1(&[g])).collect();
    let mut off = 6 + inputs.len() * 2 + records.len() * 4;
    let mut out = Vec::new();
    pu16s(&mut out, &[3, inputs.len() as u16, records.len() as u16]);
    for c in &covs {
        pu16(&mut out, off as u16);
        off += c.len();
    }
    for &(seq, li) in records {
        pu16s(&mut out, &[seq, li]);
    }
    for c in covs {
        out.extend_from_slice(&c);
    }
    out
}

fn chain_lu(
    flag: u16,
    mfs: Option<u16>,
    b: &[u16],
    i: &[u16],
    l: &[u16],
    r: &[(u16, u16)],
) -> Vec<u8> {
    build_lookup(6, flag, mfs, &[&chain_ctx_fmt3(b, i, l, r)])
}

fn chain_ctx_fmt3(back: &[u16], inputs: &[u16], look: &[u16], records: &[(u16, u16)]) -> Vec<u8> {
    let groups: [Vec<Vec<u8>>; 3] =
        [back, inputs, look].map(|s| s.iter().map(|&g| cov1(&[g])).collect());
    let mut off = 10 + (back.len() + inputs.len() + look.len()) * 2 + records.len() * 4;
    let mut out = Vec::new();
    pu16(&mut out, 3);
    for g in &groups {
        pu16(&mut out, g.len() as u16);
        for c in g {
            pu16(&mut out, off as u16);
            off += c.len();
        }
    }
    pu16(&mut out, records.len() as u16);
    for &(seq, li) in records {
        pu16s(&mut out, &[seq, li]);
    }
    for g in groups {
        for c in g {
            out.extend_from_slice(&c);
        }
    }
    out
}

fn chain_rule(back: &[u16], in_tail: &[u16], look: &[u16], records: &[(u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, back.len() as u16);
    pu16s(&mut o, back);
    pu16(&mut o, (in_tail.len() + 1) as u16);
    pu16s(&mut o, in_tail);
    pu16(&mut o, look.len() as u16);
    pu16s(&mut o, look);
    pu16(&mut o, records.len() as u16);
    for &(seq, li) in records {
        pu16s(&mut o, &[seq, li]);
    }
    o
}

fn chain_rule_set(rules: &[Vec<u8>]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, rules.len() as u16);
    let mut off = 2 + rules.len() * 2;
    for r in rules {
        pu16(&mut o, off as u16);
        off += r.len();
    }
    for r in rules {
        o.extend_from_slice(r);
    }
    o
}

fn chain_ctx_fmt1(first: u16, rules: &[Vec<u8>]) -> Vec<u8> {
    let cov = cov1(&[first]);
    let mut o = Vec::new();
    pu16s(&mut o, &[1, 8, 1, (8 + cov.len()) as u16]);
    o.extend_from_slice(&cov);
    o.extend_from_slice(&chain_rule_set(rules));
    o
}

fn chain_ctx_fmt2(cov_gids: &[u16], cds: [Option<&[u8]>; 3], sets: &[Option<Vec<u8>>]) -> Vec<u8> {
    let cov = cov1(cov_gids);
    let mut off = 12 + sets.len() * 2;
    let cov_off = off as u16;
    off += cov.len();
    let cd_offs = cds.map(|cd| {
        cd.map_or(0, |b| {
            let p = off as u16;
            off += b.len();
            p
        })
    });
    let mut o = Vec::new();
    pu16s(
        &mut o,
        &[
            2,
            cov_off,
            cd_offs[0],
            cd_offs[1],
            cd_offs[2],
            sets.len() as u16,
        ],
    );
    for s in sets {
        if let Some(b) = s {
            pu16(&mut o, off as u16);
            off += b.len();
        } else {
            pu16(&mut o, 0);
        }
    }
    o.extend_from_slice(&cov);
    for b in cds.into_iter().flatten() {
        o.extend_from_slice(b);
    }
    for b in sets.iter().flatten() {
        o.extend_from_slice(b);
    }
    o
}

fn rev_chain_fmt1(cov_gids: &[u16], back: &[u16], look: &[u16], substs: &[u16]) -> Vec<u8> {
    let cov = cov1(cov_gids);
    let groups: [Vec<Vec<u8>>; 2] = [back, look].map(|s| s.iter().map(|&g| cov1(&[g])).collect());
    let mut off = 10 + (back.len() + look.len() + substs.len()) * 2;
    let mut o = Vec::new();
    pu16s(&mut o, &[1, off as u16]);
    off += cov.len();
    for g in &groups {
        pu16(&mut o, g.len() as u16);
        for c in g {
            pu16(&mut o, off as u16);
            off += c.len();
        }
    }
    pu16(&mut o, substs.len() as u16);
    pu16s(&mut o, substs);
    o.extend_from_slice(&cov);
    for g in groups {
        for c in g {
            o.extend_from_slice(&c);
        }
    }
    o
}

fn gpos_single_xadv(gid: u16, dx: i16) -> Vec<u8> {
    let mut o = Vec::new();
    pu16s(&mut o, &[1, 8, 0x0004]);
    pi16(&mut o, dx);
    o.extend_from_slice(&cov1(&[gid]));
    o
}

fn font_with(num_glyphs: u16, cmap: &[(char, u16)], extra: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    let mut tables = base_tables(num_glyphs, cmap, &[]);
    tables.extend(extra);
    build_sfnt(SFNT_TRUETYPE, tables)
}

fn plan_ltr(font: &FontRef<'_>, script: Tag, feats: &[FeatureSetting]) -> ShapePlan {
    ShapePlan::new(font, script, None, Direction::Ltr, feats, &[]).unwrap()
}

fn check(font: &FontRef<'_>, plan: &ShapePlan, text: &str, buf: &mut ShapeBuffer, want: &[u16]) {
    plan.shape(font, text, &[], buf).unwrap();
    assert_eq!(gids(buf), want);
}

#[test]
fn chain_context_backtrack_reverse_order_and_skip_marks() {
    let cmap = cmap_zip("abcdemn", &[1, 2, 3, 4, 5, 10, 11]);
    let mut cls = vec![1u16; 32];
    (cls[9], cls[10]) = (3, 3);
    let lookups = vec![
        single_lu(3, 30),
        // backtrack[0] = 2 immediately precedes input[0] = 3; backtrack[1] = 1 precedes 2.
        chain_lu(
            lookup_flag::IGNORE_MARKS,
            None,
            &[2, 1],
            &[3],
            &[4, 5],
            &[(0, 0)],
        ),
    ];
    let bytes = font_with(
        40,
        &cmap,
        vec![
            (tags::GDEF, build_gdef(&cls, None, None)),
            (
                tags::GSUB,
                build_layout(&[(tags::CALT, &[1])], &lookups, None),
            ),
        ],
    );
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = plan_ltr(&font, tags::DFLT, &[]);
    let mut buf = ShapeBuffer::new();

    check(
        &font,
        &plan,
        "ambncmdne",
        &mut buf,
        &[1, 10, 2, 11, 30, 10, 4, 11, 5],
    );
    check(&font, &plan, "bacde", &mut buf, &[2, 1, 3, 4, 5]);
    check(&font, &plan, "abced", &mut buf, &[1, 2, 3, 5, 4]);
    check(&font, &plan, "acde", &mut buf, &[1, 3, 4, 5]);
    check(&font, &plan, "c", &mut buf, &[3]);
}

#[test]
fn chain_context_fmt1_fmt2_null_classdef_and_empty_slices() {
    let cmap = cmap_zip("abcdefgm", &[1, 2, 3, 4, 5, 6, 7, 10]);
    let mut cls = vec![1u16; 60];
    cls[9] = 3;

    let f1 = chain_ctx_fmt1(2, &[chain_rule(&[1], &[3], &[4], &[(1, 0)])]);
    // Format 2 with NULL backtrack & lookahead ClassDefs: class 1 backtrack must not match;
    // class 0 backtrack matches any glyph because NULL ClassDef defaults every glyph to class 0.
    let in_cd = classdef1(5, &[1, 2]);
    let set1 = chain_rule_set(&[
        chain_rule(&[1], &[2], &[], &[(0, 2)]),
        chain_rule(&[0], &[2], &[], &[(0, 1)]),
    ]);
    let f2 = chain_ctx_fmt2(&[5], [None, Some(&in_cd), None], &[None, Some(set1)]);
    let f3_empty = chain_ctx_fmt3(&[], &[7], &[], &[(0, 3)]);

    let lookups = vec![
        single_lu(3, 33),
        single_lu(5, 55),
        single_lu(5, 59),
        single_lu(7, 57),
        build_lookup(6, lookup_flag::IGNORE_MARKS, None, &[&f1]),
        build_lookup(6, lookup_flag::IGNORE_MARKS, None, &[&f2]),
        build_lookup(6, 0, None, &[&f3_empty]),
    ];
    let bytes = font_with(
        64,
        &cmap,
        vec![
            (tags::GDEF, build_gdef(&cls, None, None)),
            (
                tags::GSUB,
                build_layout(&[(tags::CALT, &[4, 5, 6])], &lookups, None),
            ),
        ],
    );
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = plan_ltr(&font, tags::DFLT, &[]);
    let mut buf = ShapeBuffer::new();

    check(
        &font,
        &plan,
        "abmcmmd",
        &mut buf,
        &[1, 2, 10, 33, 10, 10, 4],
    );
    check(&font, &plan, "aef", &mut buf, &[1, 55, 6]);
    check(&font, &plan, "efg", &mut buf, &[5, 6, 57]);
}

#[test]
fn chain_context_nested_records_track_positions_through_mutations() {
    let cmap = cmap_zip("abcdm", &[1, 2, 3, 4, 10]);
    let mut cls = vec![1u16; 40];
    (cls[9], cls[10]) = (3, 3); // 10 = mark, 11 = mark target of class-changing subst
    let im = lookup_flag::IGNORE_MARKS;
    let ignore_sub = chain_ctx_fmt3(&[], &[4], &[], &[]);
    let apply_sub = chain_ctx_fmt3(&[], &[4], &[], &[(0, 6)]);
    let lookups = vec![
        single_lu(2, 11),
        single_lu(3, 30),
        build_lookup(2, 0, None, &[&gsub_multiple(1, &[20, 21])]),
        single_lu(2, 22),
        build_lookup(2, 0, None, &[&gsub_multiple(1, &[])]),
        lig_lu(im, 1, &[2], 12),
        single_lu(4, 39),
        chain_lu(im, None, &[], &[1, 2, 3], &[], &[(1, 0), (2, 1)]),
        chain_lu(im, None, &[], &[1, 2], &[], &[(0, 2), (2, 3)]),
        chain_lu(im, None, &[], &[1, 2], &[], &[(0, 4), (0, 3)]),
        chain_lu(im, None, &[], &[1, 2, 3], &[], &[(0, 5), (1, 1)]),
        build_lookup(6, 0, None, &[&ignore_sub, &apply_sub]),
        chain_lu(0, None, &[], &[1], &[], &[(0, 4)]), // 12: nested deletion of 1
        chain_lu(im, None, &[], &[1, 2], &[], &[(0, 12), (0, 3)]), // 13: ss06
        lig_lu(0, 1, &[10], 13),                      // 14: consumes outer-skipped mark 10
        chain_lu(im, None, &[], &[1, 2], &[], &[(0, 14), (1, 3)]), // 15: ss07
    ];
    let tags_ss = [
        b"ss01", b"ss02", b"ss03", b"ss04", b"ss05", b"ss06", b"ss07",
    ]
    .map(|b| Tag::new(*b));
    let feats: Vec<(Tag, &[u16])> = tags_ss
        .iter()
        .zip([&[7u16][..], &[8], &[9], &[10], &[11], &[13], &[15]])
        .map(|(&t, l)| (t, l))
        .collect();
    let gsub = build_layout(&feats, &lookups, None);
    let bytes = font_with(
        44,
        &cmap,
        vec![
            (tags::GDEF, build_gdef(&cls, None, None)),
            (tags::GSUB, gsub),
        ],
    );
    let font = FontRef::from_data(&bytes).unwrap();
    let mut buf = ShapeBuffer::new();

    for (tag, text, want) in [
        (tags_ss[0], "ambc", &[1, 10, 11, 30][..]),
        (tags_ss[1], "amb", &[20, 21, 10, 22][..]),
        (tags_ss[2], "amb", &[10, 22][..]),
        (tags_ss[3], "ambc", &[12, 10, 30][..]),
        (tags_ss[4], "d", &[4][..]),
        (tags_ss[5], "amb", &[10, 22][..]),
        (tags_ss[6], "amb", &[13, 22][..]),
    ] {
        let p = plan_ltr(&font, tags::DFLT, &[FeatureSetting::on(tag)]);
        check(&font, &p, text, &mut buf, want);
    }
}

#[test]
fn chain_context_gdef_mark_filters_and_ignore_flags() {
    let cmap = cmap_zip("ablxmn", &[1, 2, 3, 4, 10, 11]);
    let mut cls = vec![1u16; 40];
    (cls[2], cls[9], cls[10]) = (2, 3, 3);
    let mut mac = vec![0u16; 12];
    (mac[9], mac[10]) = (1, 2);
    let lookups = vec![
        single_lu(10, 30),
        chain_lu(1 << 8, None, &[1], &[10], &[2], &[(0, 0)]),
        chain_lu(
            lookup_flag::USE_MARK_FILTERING_SET,
            Some(0),
            &[1],
            &[10],
            &[2],
            &[(0, 0)],
        ),
        chain_lu(
            lookup_flag::IGNORE_BASE_GLYPHS | lookup_flag::IGNORE_LIGATURES,
            None,
            &[10],
            &[10],
            &[],
            &[(0, 0)],
        ),
    ];
    let (s1, s2, s3) = (Tag::new(*b"ss01"), Tag::new(*b"ss02"), Tag::new(*b"ss03"));
    let bytes = font_with(
        40,
        &cmap,
        vec![
            (tags::GDEF, build_gdef(&cls, Some(&mac), Some(&[10]))),
            (
                tags::GSUB,
                build_layout(&[(s1, &[1]), (s2, &[2]), (s3, &[3])], &lookups, None),
            ),
        ],
    );
    let font = FontRef::from_data(&bytes).unwrap();
    let mut buf = ShapeBuffer::new();

    for feat in [s1, s2] {
        let p = plan_ltr(&font, tags::DFLT, &[FeatureSetting::on(feat)]);
        check(&font, &p, "anmnb", &mut buf, &[1, 11, 30, 11, 2]);
    }
    let p3 = plan_ltr(&font, tags::DFLT, &[FeatureSetting::on(s3)]);
    check(&font, &p3, "mablx", &mut buf, &[10, 1, 2, 3, 4]);
    check(&font, &p3, "mablm", &mut buf, &[10, 1, 2, 3, 30]);
}

#[test]
fn chain_context_recursion_depth_and_ops_budget_bounded() {
    assert_eq!(MAX_NESTING_DEPTH, 64);
    assert!(MAX_LOOKUP_OPS > 0);
    let cmap = [('a', 1)];
    let cyc = chain_ctx_fmt3(&[], &[1], &[], &[(0, 0), (0, 0)]);
    let bytes = font_with(
        4,
        &cmap,
        vec![
            (
                tags::GSUB,
                build_layout(
                    &[(tags::CALT, &[0])],
                    &[build_lookup(6, 0, None, &[&cyc])],
                    None,
                ),
            ),
            (
                tags::GPOS,
                build_layout(
                    &[(tags::KERN, &[0])],
                    &[build_lookup(8, 0, None, &[&cyc])],
                    None,
                ),
            ),
        ],
    );
    let font = FontRef::from_data(&bytes).unwrap();
    let mut buf = ShapeBuffer::new();
    check(
        &font,
        &plan_ltr(&font, tags::DFLT, &[]),
        "a",
        &mut buf,
        &[1],
    );

    // 65 wrappers exceed MAX_NESTING_DEPTH = 64 so the leaf substitution stays skipped; 10 succeeds.
    let mut deep: Vec<Vec<u8>> = (0..65)
        .map(|i| build_lookup(5, 0, None, &[&ctx_fmt3(&[1], &[(0, (i + 1) as u16)])]))
        .collect();
    deep.push(single_lu(1, 9));
    let ss01 = Tag::new(*b"ss01");
    let deep_bytes = font_with(
        12,
        &cmap,
        vec![(
            tags::GSUB,
            build_layout(&[(tags::CALT, &[0]), (ss01, &[55])], &deep, None),
        )],
    );
    let df = FontRef::from_data(&deep_bytes).unwrap();
    check(&df, &plan_ltr(&df, tags::DFLT, &[]), "a", &mut buf, &[1]);
    let p_ok = plan_ltr(&df, tags::DFLT, &[FeatureSetting::on(ss01)]);
    check(&df, &p_ok, "a", &mut buf, &[9]);
}

#[test]
fn reverse_chain_single_rtl_skip_and_no_nesting() {
    let cmap = [('a', 1), ('b', 2), ('m', 10)];
    let mut cls = vec![1u16; 12];
    cls[9] = 3;
    let rc = rev_chain_fmt1(&[1], &[], &[2], &[2]);
    let lookups = vec![
        build_lookup(8, lookup_flag::IGNORE_MARKS, None, &[&rc]),
        build_lookup(5, 0, None, &[&ctx_fmt3(&[1], &[(0, 0)])]),
    ];
    let ss01 = Tag::new(*b"ss01");
    let bytes = font_with(
        16,
        &cmap,
        vec![
            (tags::GDEF, build_gdef(&cls, None, None)),
            (
                tags::GSUB,
                build_layout(&[(tags::CALT, &[0]), (ss01, &[1])], &lookups, None),
            ),
        ],
    );
    let font = FontRef::from_data(&bytes).unwrap();
    let mut buf = ShapeBuffer::new();

    let p_direct = plan_ltr(&font, tags::DFLT, &[]);
    check(&font, &p_direct, "amamb", &mut buf, &[2, 10, 2, 10, 2]);
    let p_nested = plan_ltr(
        &font,
        tags::DFLT,
        &[FeatureSetting::off(tags::CALT), FeatureSetting::on(ss01)],
    );
    check(&font, &p_nested, "amamb", &mut buf, &[1, 10, 1, 10, 2]);
}

#[test]
fn gpos_chain_context_skips_marks_and_crosses_syllables() {
    let cmap = cmap_zip("abm\u{0915}", &[1, 2, 10, 3]);
    let mut cls = vec![1u16; 12];
    cls[9] = 3;
    let gpos_lookups = vec![
        build_lookup(1, 0, None, &[&gpos_single_xadv(2, 50)]),
        build_lookup(1, 0, None, &[&gpos_single_xadv(3, -40)]),
        build_lookup(
            8,
            lookup_flag::IGNORE_MARKS,
            None,
            &[&chain_ctx_fmt3(&[], &[1, 2], &[], &[(1, 0)])],
        ),
        build_lookup(7, 0, None, &[&ctx_fmt3(&[3, 3], &[(0, 1)])]),
    ];
    let bytes = font_with(
        16,
        &cmap,
        vec![
            (tags::GDEF, build_gdef(&cls, None, None)),
            (
                tags::GPOS,
                build_layout(&[(tags::KERN, &[2, 3])], &gpos_lookups, None),
            ),
        ],
    );
    let font = FontRef::from_data(&bytes).unwrap();
    let mut buf = ShapeBuffer::new();

    plan_ltr(&font, tags::DFLT, &[])
        .shape(&font, "amb", &[], &mut buf)
        .unwrap();
    assert!(approx(buf.glyphs()[1].x_advance, 500.0));
    assert!(approx(buf.glyphs()[2].x_advance, 550.0));

    plan_ltr(&font, tags::DEV2, &[])
        .shape(&font, "\u{0915}\u{0915}", &[], &mut buf)
        .unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 460.0));
}

#[test]
fn thai_and_lao_sara_am_reordering_and_pua_gate() {
    assert_eq!(
        ComplexShaper::from_script(tags::THAI),
        ComplexShaper::ThaiLao { is_lao: false }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::LAO),
        ComplexShaper::ThaiLao { is_lao: true }
    );
    assert_eq!(
        guess_script_direction("\u{0E01}"),
        (tags::THAI, Direction::Ltr)
    );
    assert_eq!(
        guess_script_direction("\u{0E81}"),
        (tags::LAO, Direction::Ltr)
    );
    assert_eq!(
        (
            thai_combining_class('\u{0E38}'),
            thai_combining_class('\u{0E3A}')
        ),
        (3, 9)
    );

    let cmap = cmap_zip(
        "\u{0E01}\u{0E14}\u{0E32}\u{0E33}\u{0E38}\u{0E3A}\u{0E48}\u{0E4B}\u{0E4D}\u{F70A}\u{0E81}\u{0EB2}\u{0EB3}\u{0EC8}\u{0ECD}",
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 21, 22, 23, 24, 25],
    );
    let bytes_plain = font_with(32, &cmap, vec![]);
    let fp = FontRef::from_data(&bytes_plain).unwrap();
    let pt = plan_ltr(&fp, tags::THAI, &[]);
    let pl = plan_ltr(&fp, tags::LAO, &[]);
    let mut buf = ShapeBuffer::new();

    check(&fp, &pt, "\u{0E01}\u{0E48}", &mut buf, &[1, 10]);
    check(
        &fp,
        &pt,
        "\u{0E01}\u{0E48}\u{0E33}",
        &mut buf,
        &[1, 9, 7, 3],
    );
    assert_eq!(clusters(&buf), vec![0, 0, 0, 0]);
    // Explicit pre-existing NIKHAHIT is not moved past MAI CHATTAWA.
    check(&fp, &pt, "\u{0E14}\u{0E4B}\u{0E4D}", &mut buf, &[2, 8, 9]);
    assert_eq!(clusters(&buf), vec![0, 3, 6]);
    check(&fp, &pt, "\u{0E01}\u{0E3A}\u{0E38}", &mut buf, &[1, 5, 6]);
    check(
        &fp,
        &pl,
        "\u{0E81}\u{0EC8}\u{0EB3}",
        &mut buf,
        &[21, 25, 24, 22],
    );
    assert_eq!(clusters(&buf), vec![0, 0, 0, 0]);

    // Standard OT `ccmp` suppresses PUA fallback; disabling `ccmp` re-enables it.
    let ccmp = build_layout(&[(tags::CCMP, &[0])], &[single_lu(30, 31)], None);
    let bytes_ot = font_with(32, &cmap, vec![(tags::GSUB, ccmp)]);
    let fo = FontRef::from_data(&bytes_ot).unwrap();
    check(
        &fo,
        &plan_ltr(&fo, tags::THAI, &[]),
        "\u{0E01}\u{0E48}",
        &mut buf,
        &[1, 7],
    );
    let p_off = plan_ltr(&fo, tags::THAI, &[FeatureSetting::off(tags::CCMP)]);
    check(&fo, &p_off, "\u{0E01}\u{0E48}", &mut buf, &[1, 10]);

    // Missing NIKHAHIT leaves SARA AM intact (no .notdef).
    let bytes_min = font_with(10, &[('\u{0E01}', 1), ('\u{0E33}', 4)], vec![]);
    let fm = FontRef::from_data(&bytes_min).unwrap();
    check(
        &fm,
        &plan_ltr(&fm, tags::THAI, &[]),
        "\u{0E01}\u{0E33}",
        &mut buf,
        &[1, 4],
    );
}

#[test]
fn khmer_coeng_ro_prebase_vowel_split_matra_and_cfar() {
    assert_eq!(ComplexShaper::from_script(tags::KHMR), ComplexShaper::Khmer);
    assert_eq!(
        guess_script_direction("\u{1780}"),
        (tags::KHMR, Direction::Ltr)
    );

    let cmap = cmap_zip(
        "\u{1780}\u{1782}\u{1784}\u{179A}\u{17BE}\u{17C1}\u{17D2}",
        &[1, 2, 3, 4, 5, 6, 7],
    );
    let bytes_plain = font_with(32, &cmap, vec![]);
    let fp = FontRef::from_data(&bytes_plain).unwrap();
    let pp = plan_ltr(&fp, tags::KHMR, &[]);
    let mut buf = ShapeBuffer::new();

    check(
        &fp,
        &pp,
        "\u{1780}\u{17D2}\u{179A}\u{17C1}",
        &mut buf,
        &[6, 7, 4, 1],
    );
    assert_ne!(buf.mask(1).unwrap() & glyph_mask::PREF, 0);
    assert_ne!(buf.mask(2).unwrap() & glyph_mask::PREF, 0);
    assert_eq!(
        buf.mask(3).unwrap() & (glyph_mask::PREF | glyph_mask::BLWF),
        0
    );

    // `cfar` distinguishes COENG+RO before COENG+KO from COENG+KO before COENG+RO.
    check(
        &fp,
        &pp,
        "\u{1784}\u{17D2}\u{179A}\u{17D2}\u{1782}",
        &mut buf,
        &[7, 4, 3, 7, 2],
    );
    assert_ne!(buf.mask(3).unwrap() & glyph_mask::CFAR, 0);
    assert_ne!(buf.mask(4).unwrap() & glyph_mask::CFAR, 0);
    assert_eq!(buf.mask(2).unwrap() & glyph_mask::CFAR, 0);

    check(
        &fp,
        &pp,
        "\u{1784}\u{17D2}\u{1782}\u{17D2}\u{179A}",
        &mut buf,
        &[7, 4, 3, 7, 2],
    );
    assert_eq!(buf.mask(3).unwrap() & glyph_mask::CFAR, 0);
    assert_eq!(buf.mask(4).unwrap() & glyph_mask::CFAR, 0);

    check(&fp, &pp, "\u{1780}\u{17BE}", &mut buf, &[6, 1, 5]);
    assert_eq!(clusters(&buf), vec![0, 0, 0]);
    check(
        &fp,
        &pp,
        "\u{1780}\u{17D2}\u{179A}\u{17BE}",
        &mut buf,
        &[6, 7, 4, 1, 5],
    );
    assert_eq!(clusters(&buf), vec![0, 0, 0, 0, 0]);

    let lookups = vec![
        lig_lu(0, 7, &[4], 20),
        lig_lu(0, 7, &[2], 21),
        lig_lu(0, 1, &[2], 22),
        lig_lu(0, 1, &[1], 23),
    ];
    let gsub = build_layout_script(
        tags::KHMR,
        &[
            (tags::PREF, &[0]),
            (tags::CFAR, &[1]),
            (tags::LIGA, &[2]),
            (tags::PRES, &[3]),
        ],
        &lookups,
    );
    let bytes_ot = font_with(32, &cmap, vec![(tags::GSUB, gsub)]);
    let fo = FontRef::from_data(&bytes_ot).unwrap();
    let po = plan_ltr(&fo, tags::KHMR, &[]);
    check(
        &fo,
        &po,
        "\u{1784}\u{17D2}\u{179A}\u{17D2}\u{1782}",
        &mut buf,
        &[20, 3, 21],
    );
    check(&fo, &po, "\u{1780}\u{1782}", &mut buf, &[1, 2]);
    check(&fo, &po, "\u{1780}\u{1780}", &mut buf, &[23]);
}

#[test]
fn myanmar_kinzi_evowel_medial_ra_masks_and_v1_fallback() {
    assert_eq!(
        ComplexShaper::from_script(tags::MYM2),
        ComplexShaper::Myanmar { is_v2: true }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::MYMR),
        ComplexShaper::Myanmar { is_v2: false }
    );
    assert_eq!(
        guess_script_direction("\u{1000}"),
        (tags::MYM2, Direction::Ltr)
    );

    let cmap = cmap_zip(
        "\u{1000}\u{1004}\u{102B}\u{102F}\u{1031}\u{1036}\u{1037}\u{1039}\u{103A}\u{103B}\u{103C}\u{103D}",
        &[1, 2, 12, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    );
    let bytes_plain = font_with(32, &cmap, vec![]);
    let fp = FontRef::from_data(&bytes_plain).unwrap();
    let p_v2 = plan_ltr(&fp, tags::MYM2, &[]);
    let mut buf = ShapeBuffer::new();

    check(
        &fp,
        &p_v2,
        "\u{1004}\u{103A}\u{1039}\u{1000}\u{103C}\u{1031}",
        &mut buf,
        &[4, 10, 1, 2, 8, 7],
    );
    check(&fp, &p_v2, "\u{1000}\u{102F}\u{1036}", &mut buf, &[1, 5, 3]);
    check(&fp, &p_v2, "\u{1000}\u{103A}\u{1037}", &mut buf, &[1, 6, 8]);
    check(
        &fp,
        &plan_ltr(&fp, tags::MYMR, &[]),
        "\u{1000}\u{1031}",
        &mut buf,
        &[1, 4],
    );

    let lookups = vec![
        lig_lu(0, 1, &[1], 24),    // 0: pres cross-syllable
        single_lu(9, 23),          // 1: pstf
        single_lu(11, 22),         // 2: blwf
        single_lu(10, 21),         // 3: pref
        lig_lu(0, 2, &[8, 7], 20), // 4: rphf
        single_lu(20, 25),         // 5: abvs
        lig_lu(0, 9, &[11], 26),   // 6: pref syllable-wide pair (U+103B U+103D)
        lig_lu(0, 12, &[8], 27),   // 7: pstf syllable-wide pair (U+102B U+103A)
    ];
    let gsub = build_layout_script(
        tags::MYM2,
        &[
            (tags::PRES, &[0]),
            (tags::PSTF, &[1, 7]),
            (tags::BLWF, &[2]),
            (tags::PREF, &[3, 6]),
            (tags::RPHF, &[4]),
            (tags::ABVS, &[5]),
        ],
        &lookups,
    );
    let bytes_ot = font_with(32, &cmap, vec![(tags::GSUB, gsub)]);
    let fo = FontRef::from_data(&bytes_ot).unwrap();
    let po = plan_ltr(&fo, tags::MYM2, &[]);
    check(
        &fo,
        &po,
        "\u{1004}\u{103A}\u{1039}\u{1000}\u{103B}\u{103C}\u{103D}\u{1031}",
        &mut buf,
        &[4, 21, 1, 25, 26],
    );
    check(&fo, &po, "\u{1000}\u{102B}\u{103A}", &mut buf, &[1, 27]);
    // Basic-stage `pref` pair does not cross syllable boundaries; `pres` does after clear.
    check(
        &fo,
        &po,
        "\u{1000}\u{103B}\u{1000}\u{103D}",
        &mut buf,
        &[1, 23, 1, 22],
    );
    check(&fo, &po, "\u{1000}\u{1000}", &mut buf, &[24]);
}

#[test]
fn tibetan_decomposition_mark_ordering_and_features() {
    assert_eq!(
        ComplexShaper::from_script(tags::TIBT),
        ComplexShaper::Tibetan
    );
    assert_eq!(
        guess_script_direction("\u{0F40}"),
        (tags::TIBT, Direction::Ltr)
    );
    assert_eq!(
        ['\u{0F39}', '\u{0F71}', '\u{0F74}', '\u{0F72}', '\u{0FC6}'].map(tibetan_combining_class),
        [127, 129, 131, 132, 254]
    );
    let cmap = cmap_zip(
        "\u{0F39}\u{0F40}\u{0F71}\u{0F72}\u{0F73}\u{0F74}\u{0F75}\u{0F77}\u{0F79}\u{0F80}\u{0F81}\u{0F82}\u{0FB1}\u{0FB2}\u{0FB3}\u{0FC6}",
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
    );
    let bytes_plain = font_with(32, &cmap, vec![]);
    let fp = FontRef::from_data(&bytes_plain).unwrap();
    let pp = plan_ltr(&fp, tags::TIBT, &[]);
    let mut buf = ShapeBuffer::new();

    for (input, want) in [
        ("\u{0F40}\u{0F73}", &[2, 3, 4][..]),
        ("\u{0F40}\u{0F75}", &[2, 3, 6][..]),
        ("\u{0F40}\u{0F77}", &[2, 14, 3, 10][..]),
        ("\u{0F40}\u{0F79}", &[2, 15, 3, 10][..]),
        ("\u{0F40}\u{0F81}", &[2, 3, 10][..]),
        (
            "\u{0F40}\u{0FB1}\u{0F72}\u{0F74}\u{0F71}\u{0F39}",
            &[2, 13, 1, 3, 6, 4][..],
        ),
        ("\u{0F40}\u{0FC6}\u{0F82}", &[2, 12, 16][..]),
    ] {
        check(&fp, &pp, input, &mut buf, want);
    }

    let bytes_fb = font_with(
        20,
        &[
            ('\u{0F40}', 2),
            ('\u{0F77}', 8),
            ('\u{0F81}', 11),
            ('\u{0FB2}', 14),
        ],
        vec![],
    );
    let ff = FontRef::from_data(&bytes_fb).unwrap();
    check(
        &ff,
        &plan_ltr(&ff, tags::TIBT, &[]),
        "\u{0F40}\u{0F77}",
        &mut buf,
        &[2, 14, 11],
    );

    let gsub = build_layout_script(
        tags::TIBT,
        &[
            (tags::CALT, &[0]),
            (tags::ABVS, &[1]),
            (tags::BLWS, &[2]),
            (tags::CCMP, &[3]),
        ],
        &[
            single_lu(21, 22),
            single_lu(20, 21),
            single_lu(13, 23),
            single_lu(4, 20),
        ],
    );
    let gpos = build_layout_script(
        tags::TIBT,
        &[(tags::ABVM, &[0]), (tags::BLWM, &[1])],
        &[
            build_lookup(1, 0, None, &[&gpos_single_xadv(22, 15)]),
            build_lookup(1, 0, None, &[&gpos_single_xadv(23, -10)]),
        ],
    );
    let bytes_ot = font_with(32, &cmap, vec![(tags::GSUB, gsub), (tags::GPOS, gpos)]);
    let fo = FontRef::from_data(&bytes_ot).unwrap();
    let po = plan_ltr(&fo, tags::TIBT, &[]);
    check(&fo, &po, "\u{0F40}\u{0FB1}\u{0F72}", &mut buf, &[2, 23, 22]);
    assert!(approx(buf.glyphs()[1].x_advance, 490.0));
    assert!(approx(buf.glyphs()[2].x_advance, 515.0));
}
