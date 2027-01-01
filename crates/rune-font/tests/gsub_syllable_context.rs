mod common;

use common::{
    approx, base_tables, build_layout, build_lookup, build_sfnt, classdef1, cov1, gsub_single2,
    pi16, pu16,
};
use rune_font::{Direction, FontRef, SFNT_TRUETYPE, ShapeBuffer, ShapePlan, Tag, lookup_flag, tags};

fn gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn build_script_layout(script: Tag, features: &[(Tag, &[u16])], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut layout = build_layout(features, lookups, None);
    layout[12..16].copy_from_slice(&script.to_bytes());
    layout
}

fn build_gdef_classes(classes: &[u16]) -> Vec<u8> {
    let cd = classdef1(1, classes);
    let mut out = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] {
        pu16(&mut out, v);
    }
    out.extend_from_slice(&cd);
    out
}

fn gpos_single_xadv(gid: u16, dx: i16) -> Vec<u8> {
    let cov = cov1(&[gid]);
    let mut sub = Vec::new();
    pu16(&mut sub, 1);
    pu16(&mut sub, 8);
    pu16(&mut sub, 4);
    pi16(&mut sub, dx);
    sub.extend_from_slice(&cov);
    sub
}

fn chain_rule(back: &[u16], input_tail: &[u16], look: &[u16], seq_idx: u16, lookup_idx: u16) -> Vec<u8> {
    let mut r = Vec::new();
    pu16(&mut r, back.len() as u16);
    for &v in back {
        pu16(&mut r, v);
    }
    pu16(&mut r, (1 + input_tail.len()) as u16);
    for &v in input_tail {
        pu16(&mut r, v);
    }
    pu16(&mut r, look.len() as u16);
    for &v in look {
        pu16(&mut r, v);
    }
    pu16(&mut r, 1);
    pu16(&mut r, seq_idx);
    pu16(&mut r, lookup_idx);
    r
}

fn chain_ctx_fmt1(back: &[u16], input: &[u16], look: &[u16], seq_idx: u16, lookup_idx: u16) -> Vec<u8> {
    let rule = chain_rule(back, &input[1..], look, seq_idx, lookup_idx);
    let mut set = Vec::new();
    pu16(&mut set, 1);
    pu16(&mut set, 4);
    set.extend_from_slice(&rule);
    let cov = cov1(&[input[0]]);
    let mut sub = Vec::new();
    pu16(&mut sub, 1);
    pu16(&mut sub, (8 + set.len()) as u16);
    pu16(&mut sub, 1);
    pu16(&mut sub, 8);
    sub.extend_from_slice(&set);
    sub.extend_from_slice(&cov);
    sub
}

fn chain_ctx_fmt2(
    first_gid: u16,
    classes: &[u16],
    back_cls: &[u16],
    in_cls: &[u16],
    look_cls: &[u16],
    seq_idx: u16,
    lookup_idx: u16,
) -> Vec<u8> {
    let cd = classdef1(1, classes);
    let cov = cov1(&[first_gid]);
    let rule = chain_rule(back_cls, &in_cls[1..], look_cls, seq_idx, lookup_idx);
    let mut set = Vec::new();
    pu16(&mut set, 1);
    pu16(&mut set, 4);
    set.extend_from_slice(&rule);

    let set_count = (in_cls[0] as usize) + 1;
    let hdr = 12 + set_count * 2;
    let set_off = hdr;
    let cd_off = set_off + set.len();
    let cov_off = cd_off + cd.len();

    let mut sub = Vec::new();
    pu16(&mut sub, 2);
    pu16(&mut sub, cov_off as u16);
    pu16(&mut sub, cd_off as u16);
    pu16(&mut sub, cd_off as u16);
    pu16(&mut sub, cd_off as u16);
    pu16(&mut sub, set_count as u16);
    for c in 0..set_count {
        pu16(&mut sub, if c == in_cls[0] as usize { set_off as u16 } else { 0 });
    }
    sub.extend_from_slice(&set);
    sub.extend_from_slice(&cd);
    sub.extend_from_slice(&cov);
    sub
}

fn chain_ctx_fmt3(back: &[u16], input: &[u16], look: &[u16], seq_idx: u16, lookup_idx: u16) -> Vec<u8> {
    let total_covs = back.len() + input.len() + look.len();
    let hdr = 10 + total_covs * 2 + 4;
    let mut covs = Vec::new();
    let mut offs = Vec::new();
    for &g in back.iter().chain(input.iter()).chain(look.iter()) {
        offs.push((hdr + covs.len()) as u16);
        covs.extend_from_slice(&cov1(&[g]));
    }
    let mut it = offs.into_iter();
    let mut sub = Vec::new();
    pu16(&mut sub, 3);
    pu16(&mut sub, back.len() as u16);
    for _ in 0..back.len() {
        pu16(&mut sub, it.next().unwrap());
    }
    pu16(&mut sub, input.len() as u16);
    for _ in 0..input.len() {
        pu16(&mut sub, it.next().unwrap());
    }
    pu16(&mut sub, look.len() as u16);
    for _ in 0..look.len() {
        pu16(&mut sub, it.next().unwrap());
    }
    pu16(&mut sub, 1);
    pu16(&mut sub, seq_idx);
    pu16(&mut sub, lookup_idx);
    sub.extend_from_slice(&covs);
    sub
}

fn reverse_chain_fmt1(back: &[u16], target: u16, look: &[u16], replacement: u16) -> Vec<u8> {
    let hdr = 10 + (back.len() + look.len()) * 2 + 2;
    let mut covs = Vec::new();
    let target_off = hdr as u16;
    covs.extend_from_slice(&cov1(&[target]));
    let mut back_offs = Vec::new();
    for &g in back {
        back_offs.push((hdr + covs.len()) as u16);
        covs.extend_from_slice(&cov1(&[g]));
    }
    let mut look_offs = Vec::new();
    for &g in look {
        look_offs.push((hdr + covs.len()) as u16);
        covs.extend_from_slice(&cov1(&[g]));
    }
    let mut sub = Vec::new();
    pu16(&mut sub, 1);
    pu16(&mut sub, target_off);
    pu16(&mut sub, back.len() as u16);
    for o in back_offs {
        pu16(&mut sub, o);
    }
    pu16(&mut sub, look.len() as u16);
    for o in look_offs {
        pu16(&mut sub, o);
    }
    pu16(&mut sub, 1);
    pu16(&mut sub, replacement);
    sub.extend_from_slice(&covs);
    sub
}

#[test]
fn per_syllable_chain_context_backtrack_and_lookahead_stay_inside_syllable() {
    // Bengali: ha=1, na=2, virama=3 (mark), aa=4 (post-matra).
    // `হন` (1, 2) is two syllables; `হ্ন` (1, 3, 2) is one syllable.
    // `হা` (1, 4) is one syllable; `হন` (1, 2) is two syllables.
    let cmap = [('\u{09B9}', 1), ('\u{09A8}', 2), ('\u{09CD}', 3), ('\u{09BE}', 4)];
    let gdef = build_gdef_classes(&[1, 1, 3, 1]);
    let classes = [1u16, 2, 3, 4]; // gid 1->1, 2->2, 3->3, 4->4

    // Each case tests a `pres` lookahead rule (ha before na -> 10) and backtrack rule
    // (na after ha -> 20), ignoring marks so `হ্ন` matches within one syllable while `হন`
    // must NOT match across the syllable boundary.
    let cases: [(&str, Vec<u8>, Vec<u8>); 4] = [
        (
            "fmt1",
            build_lookup(6, lookup_flag::IGNORE_MARKS, None, &[&chain_ctx_fmt1(&[], &[1], &[2], 0, 0)]),
            build_lookup(6, lookup_flag::IGNORE_MARKS, None, &[&chain_ctx_fmt1(&[1], &[2], &[], 0, 1)]),
        ),
        (
            "fmt2",
            build_lookup(
                6,
                lookup_flag::IGNORE_MARKS,
                None,
                &[&chain_ctx_fmt2(1, &classes, &[], &[1], &[2], 0, 0)],
            ),
            build_lookup(
                6,
                lookup_flag::IGNORE_MARKS,
                None,
                &[&chain_ctx_fmt2(2, &classes, &[1], &[2], &[], 0, 1)],
            ),
        ),
        (
            "fmt3",
            build_lookup(6, lookup_flag::IGNORE_MARKS, None, &[&chain_ctx_fmt3(&[], &[1], &[2], 0, 0)]),
            build_lookup(6, lookup_flag::IGNORE_MARKS, None, &[&chain_ctx_fmt3(&[1], &[2], &[], 0, 1)]),
        ),
        (
            "reverse_chain",
            build_lookup(8, lookup_flag::IGNORE_MARKS, None, &[&reverse_chain_fmt1(&[], 1, &[2], 10)]),
            build_lookup(8, lookup_flag::IGNORE_MARKS, None, &[&reverse_chain_fmt1(&[1], 2, &[], 20)]),
        ),
    ];

    for (name, look_lu, back_lu) in cases {
        let sub_ha = build_lookup(1, 0, None, &[&gsub_single2(&[1], &[10])]);
        let sub_na = build_lookup(1, 0, None, &[&gsub_single2(&[2], &[20])]);

        // Lookahead-only font.
        let mut t_look = base_tables(32, &cmap, &[]);
        t_look.push((tags::GDEF, gdef.clone()));
        t_look.push((
            tags::GSUB,
            build_script_layout(tags::BNG2, &[(tags::PRES, &[2])], &[sub_ha.clone(), sub_na.clone(), look_lu]),
        ));
        let b_look = build_sfnt(SFNT_TRUETYPE, t_look);
        let f_look = FontRef::from_data(&b_look).unwrap();
        let p_look = ShapePlan::new(&f_look, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
        let mut buf = ShapeBuffer::new();

        p_look.shape(&f_look, "\u{09B9}\u{09A8}", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![1, 2], "{name}: lookahead crossed syllable boundary");

        p_look.shape(&f_look, "\u{09B9}\u{09CD}\u{09A8}", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![10, 3, 2], "{name}: lookahead failed within syllable");

        // Backtrack-only font.
        let mut t_back = base_tables(32, &cmap, &[]);
        t_back.push((tags::GDEF, gdef.clone()));
        t_back.push((
            tags::GSUB,
            build_script_layout(tags::BNG2, &[(tags::PRES, &[2])], &[sub_ha, sub_na, back_lu]),
        ));
        let b_back = build_sfnt(SFNT_TRUETYPE, t_back);
        let f_back = FontRef::from_data(&b_back).unwrap();
        let p_back = ShapePlan::new(&f_back, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();

        p_back.shape(&f_back, "\u{09B9}\u{09A8}", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![1, 2], "{name}: backtrack crossed syllable boundary");

        p_back.shape(&f_back, "\u{09B9}\u{09CD}\u{09A8}", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![1, 3, 20], "{name}: backtrack failed within syllable");
    }
}

#[test]
fn calt_and_gpos_chain_context_still_cross_syllables() {
    let cmap = [('\u{09B9}', 1), ('\u{09A8}', 2)];
    let gsub_lookups = vec![
        build_lookup(1, 0, None, &[&gsub_single2(&[2], &[20])]),
        build_lookup(6, 0, None, &[&chain_ctx_fmt3(&[1], &[2], &[], 0, 0)]),
    ];
    let gpos_lookups = vec![
        build_lookup(1, 0, None, &[&gpos_single_xadv(1, -30)]),
        build_lookup(8, 0, None, &[&chain_ctx_fmt3(&[], &[1], &[20], 0, 0)]),
    ];
    let mut tables = base_tables(32, &cmap, &[500; 32]);
    tables.push((tags::GSUB, build_script_layout(tags::BNG2, &[(tags::CALT, &[1])], &gsub_lookups)));
    tables.push((tags::GPOS, build_script_layout(tags::BNG2, &[(tags::KERN, &[1])], &gpos_lookups)));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "\u{09B9}\u{09A8}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![1, 20]);
    assert!(approx(buf.glyphs()[0].x_advance, 470.0));
}
