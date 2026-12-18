use alloc::vec;
use alloc::vec::Vec;
use core::mem::size_of;

use super::buffer::{LazyContext, MAX_CONTEXT_CODEPOINTS};
use super::context::OuterContext;
use super::layout::lookup_flag;
use super::parity_tests::{
    base_tables, build_layout_langs, build_sfnt, cov1, gsub_single2, pi16, pu16, shape_buf,
};
use super::shape::{Direction, ShapeBuffer, ShapePlan};
use crate::be::{GlyphId, tags};
use crate::sfnt::FontRef;

fn pre_cps(text: &str) -> Vec<u32> {
    text.chars().rev().map(u32::from).collect()
}

fn post_cps(text: &str) -> Vec<u32> {
    text.chars().map(u32::from).collect()
}

fn build_lookup_flagged(ltype: u16, flag: u16, subs: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, ltype);
    pu16(&mut o, flag);
    pu16(&mut o, subs.len() as u16);
    let mut off = 6 + subs.len() * 2;
    for s in subs {
        pu16(&mut o, off as u16);
        off += s.len();
    }
    for s in subs {
        o.extend_from_slice(s);
    }
    o
}

fn chain_ctx_fmt3(
    back: &[&[u16]],
    input: &[&[u16]],
    look: &[&[u16]],
    recs: &[(u16, u16)],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut covs = Vec::new();
    let mut off = (10 + 2 * (back.len() + input.len() + look.len()) + 4 * recs.len()) as u16;
    pu16(&mut out, 3);
    for group in [back, input, look] {
        pu16(&mut out, group.len() as u16);
        for gids in group {
            pu16(&mut out, off);
            let cov = cov1(gids);
            off += cov.len() as u16;
            covs.extend_from_slice(&cov);
        }
    }
    pu16(&mut out, recs.len() as u16);
    for &(seq_idx, lookup_idx) in recs {
        pu16(&mut out, seq_idx);
        pu16(&mut out, lookup_idx);
    }
    out.extend_from_slice(&covs);
    out
}

fn chain_ctx_fmt1_single(first: u16, back: &[u16], look: &[u16], recs: &[(u16, u16)]) -> Vec<u8> {
    let cov = cov1(&[first]);
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, 8);
    pu16(&mut out, 1);
    pu16(&mut out, (8 + cov.len()) as u16);
    out.extend_from_slice(&cov);
    pu16(&mut out, 1);
    pu16(&mut out, 4);
    pu16(&mut out, back.len() as u16);
    for &g in back {
        pu16(&mut out, g);
    }
    pu16(&mut out, 1);
    pu16(&mut out, look.len() as u16);
    for &g in look {
        pu16(&mut out, g);
    }
    pu16(&mut out, recs.len() as u16);
    for &(seq_idx, lookup_idx) in recs {
        pu16(&mut out, seq_idx);
        pu16(&mut out, lookup_idx);
    }
    out
}

fn reverse_chain_fmt1(input: &[u16], back: &[&[u16]], look: &[&[u16]], subst: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut covs = Vec::new();
    let mut off = (10 + 2 * (back.len() + look.len() + subst.len())) as u16;
    pu16(&mut out, 1);
    pu16(&mut out, off);
    let in_cov = cov1(input);
    off += in_cov.len() as u16;
    covs.extend_from_slice(&in_cov);
    for group in [back, look] {
        pu16(&mut out, group.len() as u16);
        for gids in group {
            pu16(&mut out, off);
            let cov = cov1(gids);
            off += cov.len() as u16;
            covs.extend_from_slice(&cov);
        }
    }
    pu16(&mut out, subst.len() as u16);
    for &g in subst {
        pu16(&mut out, g);
    }
    out.extend_from_slice(&covs);
    out
}

fn single_pos_x_adv(gid: u16, dx: i16) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, 8);
    pu16(&mut out, 0x0004);
    pi16(&mut out, dx);
    out.extend_from_slice(&cov1(&[gid]));
    out
}

fn gdef_class_def1(start_gid: u16, classes: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0, 1, start_gid, classes.len() as u16] {
        pu16(&mut out, v);
    }
    for &cls in classes {
        pu16(&mut out, cls);
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
struct ShapeRun {
    slots: Vec<(u16, u32, i32, i32)>,
    mapped: usize,
    char_decodes: usize,
    pre_decoded: bool,
    post_decoded: bool,
}

fn run_shape(
    font: &FontRef<'_>,
    plan: &ShapePlan,
    text: &str,
    pre: &[u32],
    post: &[u32],
    is_rtl: bool,
    eager: bool,
) -> ShapeRun {
    let cmap = font.cmap().unwrap();
    let ctx = LazyContext::new(pre, post, &cmap, is_rtl);
    if eager {
        ctx.decode_eager();
    }
    let chars: Vec<(char, u32)> = text.char_indices().map(|(i, c)| (c, i as u32)).collect();
    let mut buf = ShapeBuffer::new();
    plan.shape_with_context(font, &chars, &ctx, &mut buf)
        .unwrap();
    let slots = buf
        .raw_slots()
        .iter()
        .map(|g| (g.gid.0, g.cluster, g.x_advance as i32, g.x_offset as i32))
        .collect();
    ShapeRun {
        slots,
        mapped: ctx.mapped_codepoints(),
        char_decodes: ctx.char_decodes(),
        pre_decoded: ctx.is_pre_decoded(),
        post_decoded: ctx.is_post_decoded(),
    }
}

fn assert_matches_eager(
    font: &FontRef<'_>,
    plan: &ShapePlan,
    text: &str,
    pre: &[u32],
    post: &[u32],
    is_rtl: bool,
) -> ShapeRun {
    let lazy = run_shape(font, plan, text, pre, post, is_rtl, false);
    let eager = run_shape(font, plan, text, pre, post, is_rtl, true);
    assert_eq!(lazy.slots, eager.slots, "lazy/eager mismatch for {text:?}");
    lazy
}

#[test]
fn lazy_context_handle_size_edges_and_side_independence() {
    assert_eq!(size_of::<OuterContext<'_>>(), size_of::<usize>());
    assert!(OuterContext::EMPTY.pre().is_empty());
    assert!(OuterContext::EMPTY.post().is_empty());
    assert!(OuterContext::EMPTY.chars().pre().is_empty());
    assert!(OuterContext::EMPTY.chars().post().is_empty());

    let sfnt = build_sfnt(base_tables(
        16,
        &[
            ('a', 1),
            ('b', 2),
            ('c', 3),
            ('d', 4),
            ('e', 5),
            ('f', 6),
            ('g', 7),
            ('1', 8),
            ('2', 9),
            ('3', 10),
            ('4', 11),
            ('5', 12),
        ],
        &[500; 16],
    ));
    let font = FontRef::from_data(&sfnt).unwrap();
    let cmap = font.cmap().unwrap();

    // Empty slices never populate either OnceCell.
    let empty = LazyContext::new(&[], &[], &cmap, false);
    assert!(empty.pre_gids().is_empty());
    assert!(empty.post_gids().is_empty());
    assert!(!empty.is_pre_decoded());
    assert!(!empty.is_post_decoded());
    assert_eq!(empty.mapped_codepoints(), 0);

    // Over-length context retains the nearest MAX_CONTEXT_CODEPOINTS in logical order.
    let pre = pre_cps("abcdefg");
    let post = post_cps("1234567");
    let ctx = LazyContext::new(&pre, &post, &cmap, false);
    let chars = ctx.chars();
    assert_eq!(chars.pre(), &['c', 'd', 'e', 'f', 'g']);
    assert_eq!(chars.post(), &['1', '2', '3', '4', '5']);
    assert_eq!(ctx.char_decodes(), 1);
    assert_eq!(ctx.mapped_codepoints(), 0);

    assert_eq!(
        ctx.pre_gids(),
        &[GlyphId(3), GlyphId(4), GlyphId(5), GlyphId(6), GlyphId(7)]
    );
    assert!(ctx.is_pre_decoded());
    assert!(!ctx.is_post_decoded());
    assert_eq!(ctx.mapped_codepoints(), MAX_CONTEXT_CODEPOINTS);
    let _ = ctx.pre_gids();
    assert_eq!(ctx.mapped_codepoints(), MAX_CONTEXT_CODEPOINTS);

    assert_eq!(
        ctx.post_gids(),
        &[
            GlyphId(8),
            GlyphId(9),
            GlyphId(10),
            GlyphId(11),
            GlyphId(12)
        ]
    );
    assert!(ctx.is_post_decoded());
    assert_eq!(ctx.mapped_codepoints(), 2 * MAX_CONTEXT_CODEPOINTS);

    // Missing glyphs map to NOTDEF and invalid Unicode scalars decode to U+FFFD.
    let bad_pre = [0xD800, u32::from('?')];
    let bad_post = [0x11_0000];
    let bad = LazyContext::new(&bad_pre, &bad_post, &cmap, true);
    let bad_chars = bad.chars();
    assert_eq!(bad_chars.pre(), &['?', '\u{FFFD}']);
    assert_eq!(bad_chars.post(), &['\u{FFFD}']);
    assert_eq!(bad.pre_gids(), &[GlyphId::NOTDEF, GlyphId::NOTDEF]);
    assert_eq!(bad.post_gids(), &[GlyphId::NOTDEF]);
}

#[test]
fn skips_neighbor_mapping_unless_cursor_leaves_run() {
    // Non-contextual font (SingleSubst only).
    let simple_gsub = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::CALT, &[0])],
        &[build_lookup_flagged(1, 0, &[&gsub_single2(&[4], &[10])])],
    );
    let mut simple_tables = base_tables(12, &[('x', 1), ('y', 2), ('z', 3), ('a', 4)], &[500; 12]);
    simple_tables.push((tags::GSUB, simple_gsub));
    let simple_sfnt = build_sfnt(simple_tables);
    let simple_font = FontRef::from_data(&simple_sfnt).unwrap();
    let simple_plan =
        ShapePlan::new(&simple_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    let simple = assert_matches_eager(
        &simple_font,
        &simple_plan,
        "a",
        &pre_cps("xyz"),
        &post_cps("xyz"),
        false,
    );
    assert_eq!(simple.slots, vec![(10, 0, 500, 0)]);
    assert_eq!(simple.mapped, 0);
    assert_eq!(simple.char_decodes, 0);

    // Chaining GSUB (back=[1], in=[2], look=[3] => 5) and GPOS (back=[1], in=[5], look=[3] => +25).
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::CALT, &[1])],
        &[
            build_lookup_flagged(1, 0, &[&gsub_single2(&[2], &[5])]),
            build_lookup_flagged(
                6,
                0,
                &[&chain_ctx_fmt3(&[&[1]], &[&[2]], &[&[3]], &[(0, 0)])],
            ),
        ],
    );
    let gpos = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::KERN, &[1])],
        &[
            build_lookup_flagged(1, 0, &[&single_pos_x_adv(5, 25)]),
            build_lookup_flagged(
                8,
                0,
                &[&chain_ctx_fmt3(&[&[1]], &[&[5]], &[&[3]], &[(0, 0)])],
            ),
        ],
    );
    let mut tables = base_tables(
        8,
        &[('x', 1), ('y', 2), ('z', 3), ('a', 4), ('w', 6)],
        &[500; 8],
    );
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();

    // Satisfied completely inside the run -> zero neighbor mappings.
    let in_run = assert_matches_eager(&font, &plan, "xyz", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(
        in_run.slots,
        vec![(1, 0, 500, 0), (5, 1, 525, 0), (3, 2, 500, 0)]
    );
    assert_eq!(in_run.mapped, 0);

    // Mismatched inside the run -> zero neighbor mappings.
    let mismatch =
        assert_matches_eager(&font, &plan, "ayz", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(
        mismatch.slots,
        vec![(4, 0, 500, 0), (2, 1, 500, 0), (3, 2, 500, 0)]
    );
    assert_eq!(mismatch.mapped, 0);

    // Only backtrack leaves the run -> decodes pre only.
    let left_only =
        assert_matches_eager(&font, &plan, "yz", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(left_only.slots, vec![(5, 0, 525, 0), (3, 1, 500, 0)]);
    assert!(left_only.pre_decoded);
    assert!(!left_only.post_decoded);
    assert_eq!(left_only.mapped, 2);

    // Only lookahead leaves the run -> decodes post only.
    let right_only =
        assert_matches_eager(&font, &plan, "xy", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(right_only.slots, vec![(1, 0, 500, 0), (5, 1, 525, 0)]);
    assert!(!right_only.pre_decoded);
    assert!(right_only.post_decoded);
    assert_eq!(right_only.mapped, 2);

    // Both sides leave the run -> GSUB and GPOS share one decode of each side (4 total, not 8).
    let both = assert_matches_eager(&font, &plan, "y", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(both.slots, vec![(5, 0, 525, 0)]);
    assert!(both.pre_decoded);
    assert!(both.post_decoded);
    assert_eq!(both.mapped, 4);

    // Empty pre fails backtrack before lookahead inspects post.
    let empty_pre = assert_matches_eager(&font, &plan, "y", &[], &post_cps("zw"), false);
    assert_eq!(empty_pre.slots, vec![(2, 0, 500, 0)]);
    assert_eq!(empty_pre.mapped, 0);
}

#[test]
fn nested_chain_fmt1_and_reverse_chain_share_cache() {
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::CALT, &[2, 3])],
        &[
            build_lookup_flagged(1, 0, &[&gsub_single2(&[2], &[5])]),
            build_lookup_flagged(6, 0, &[&chain_ctx_fmt1_single(2, &[1], &[3], &[(0, 0)])]),
            build_lookup_flagged(
                6,
                0,
                &[&chain_ctx_fmt3(&[&[1]], &[&[2]], &[&[3]], &[(0, 1)])],
            ),
            build_lookup_flagged(8, 0, &[&reverse_chain_fmt1(&[7], &[&[1]], &[&[3]], &[8])]),
        ],
    );
    let mut tables = base_tables(
        10,
        &[('x', 1), ('y', 2), ('z', 3), ('a', 4), ('w', 6), ('r', 7)],
        &[500; 10],
    );
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();

    let nested = assert_matches_eager(&font, &plan, "y", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(nested.slots, vec![(5, 0, 500, 0)]);
    assert_eq!(nested.mapped, 4);

    let nested_in =
        assert_matches_eager(&font, &plan, "xyz", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(
        nested_in.slots,
        vec![(1, 0, 500, 0), (5, 1, 500, 0), (3, 2, 500, 0)]
    );
    assert_eq!(nested_in.mapped, 0);

    let rev = assert_matches_eager(&font, &plan, "r", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(rev.slots, vec![(8, 0, 500, 0)]);
    assert_eq!(rev.mapped, 4);

    let rev_in = assert_matches_eager(&font, &plan, "xrz", &pre_cps("ax"), &post_cps("zw"), false);
    assert_eq!(
        rev_in.slots,
        vec![(1, 0, 500, 0), (8, 1, 500, 0), (3, 2, 500, 0)]
    );
    assert_eq!(rev_in.mapped, 0);

    let rev_miss = assert_matches_eager(&font, &plan, "r", &pre_cps("ax"), &post_cps("ww"), false);
    assert_eq!(rev_miss.slots, vec![(7, 0, 500, 0)]);
    assert_eq!(rev_miss.mapped, 4);
}

#[test]
fn mark_filtering_and_rtl_mirroring_across_boundaries() {
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::CALT, &[1])],
        &[
            build_lookup_flagged(1, 0, &[&gsub_single2(&[2], &[5])]),
            build_lookup_flagged(
                6,
                lookup_flag::IGNORE_MARKS,
                &[&chain_ctx_fmt3(&[&[1]], &[&[2]], &[&[3]], &[(0, 0)])],
            ),
        ],
    );
    let mut tables = base_tables(
        10,
        &[('x', 1), ('y', 2), ('z', 3), ('\u{0301}', 9)],
        &[500; 10],
    );
    tables.push((tags::GDEF, gdef_class_def1(9, &[3])));
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();

    // Skipping marks inside the run reaches pre/post and skips outer marks too.
    let crossed = assert_matches_eager(
        &font,
        &plan,
        "\u{0301}y\u{0301}",
        &pre_cps("x\u{0301}"),
        &post_cps("\u{0301}z"),
        false,
    );
    assert_eq!(
        crossed.slots.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![9, 5, 9]
    );
    assert_eq!(crossed.mapped, 4);

    // Skipping marks inside the run without leaving the run avoids mapping neighbors.
    let inside = assert_matches_eager(
        &font,
        &plan,
        "x\u{0301}y\u{0301}z",
        &pre_cps("x"),
        &post_cps("z"),
        false,
    );
    assert_eq!(
        inside.slots.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![1, 9, 5, 9, 3]
    );
    assert_eq!(inside.mapped, 0);

    // RTL mirroring: '(' mirrors to ')' (gid 2), '[' has no mapped ']' so falls back to gid 4.
    let rtl_gsub = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::CALT, &[1])],
        &[
            build_lookup_flagged(1, 0, &[&gsub_single2(&[3], &[6])]),
            build_lookup_flagged(
                6,
                0,
                &[&chain_ctx_fmt3(&[&[2]], &[&[3]], &[&[4]], &[(0, 0)])],
            ),
        ],
    );
    let mut rtl_tables = base_tables(
        8,
        &[('(', 1), (')', 2), ('\u{0628}', 3), ('[', 4)],
        &[500; 8],
    );
    rtl_tables.push((tags::GSUB, rtl_gsub));
    let rtl_sfnt = build_sfnt(rtl_tables);
    let rtl_font = FontRef::from_data(&rtl_sfnt).unwrap();

    let rtl_plan = ShapePlan::new(&rtl_font, tags::ARAB, None, Direction::Rtl, &[], &[]).unwrap();
    let rtl = assert_matches_eager(
        &rtl_font,
        &rtl_plan,
        "\u{0628}",
        &pre_cps("("),
        &post_cps("["),
        true,
    );
    assert_eq!(rtl.slots, vec![(6, 0, 500, 0)]);
    assert_eq!(rtl.char_decodes, 1);
    assert_eq!(rtl.mapped, 2);

    let via_pub = shape_buf(
        &rtl_sfnt,
        tags::ARAB,
        Direction::RightToLeft,
        None,
        &[],
        None,
        |b| {
            b.add('\u{0628}', 0);
            b.set_pre_context("(");
            b.set_post_context("[");
        },
    );
    assert_eq!(via_pub.glyph_infos()[0].glyph_id, 6);

    let ltr_plan = ShapePlan::new(&rtl_font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    let ltr = assert_matches_eager(
        &rtl_font,
        &ltr_plan,
        "\u{0628}",
        &pre_cps("("),
        &post_cps("["),
        false,
    );
    assert_eq!(ltr.slots, vec![(3, 0, 500, 0)]);
    assert!(ltr.pre_decoded);
    assert!(!ltr.post_decoded);
    assert_eq!(ltr.mapped, 1);
}

#[test]
fn joining_shapers_read_chars_without_mapping_glyphs() {
    // Arabic joining without contextual lookups must not query cmap for neighbors.
    let arab_gsub = build_layout_langs(
        tags::DFLT,
        &[0, 1, 2, 3],
        &[],
        &[
            (tags::ISOL, &[0]),
            (tags::INIT, &[1]),
            (tags::MEDI, &[2]),
            (tags::FINA, &[3]),
        ],
        &[
            build_lookup_flagged(1, 0, &[&gsub_single2(&[10], &[11])]),
            build_lookup_flagged(1, 0, &[&gsub_single2(&[10], &[12])]),
            build_lookup_flagged(1, 0, &[&gsub_single2(&[10], &[13])]),
            build_lookup_flagged(1, 0, &[&gsub_single2(&[10], &[14])]),
        ],
    );
    let mut arab_tables = base_tables(16, &[('\u{0628}', 10), ('\u{064E}', 15)], &[500; 16]);
    arab_tables.push((tags::GSUB, arab_gsub));
    let arab_sfnt = build_sfnt(arab_tables);
    let arab_font = FontRef::from_data(&arab_sfnt).unwrap();
    let arab_plan = ShapePlan::new(&arab_font, tags::ARAB, None, Direction::Rtl, &[], &[]).unwrap();
    let medi = assert_matches_eager(
        &arab_font,
        &arab_plan,
        "\u{0628}",
        &pre_cps("\u{0628}\u{064E}"),
        &post_cps("\u{064E}\u{0628}"),
        true,
    );
    assert_eq!(medi.slots, vec![(13, 0, 500, 0)]);
    assert_eq!(medi.char_decodes, 1);
    assert_eq!(medi.mapped, 0);

    // USE script with Arabic joining (Mongolian) decodes chars only.
    let mong_gsub = build_layout_langs(
        tags::MONG,
        &[0],
        &[],
        &[(tags::FINA, &[0])],
        &[build_lookup_flagged(1, 0, &[&gsub_single2(&[4], &[12])])],
    );
    let mut mong_tables = base_tables(16, &[('\u{1820}', 1), ('\u{1821}', 4)], &[500; 16]);
    mong_tables.push((tags::GSUB, mong_gsub));
    let mong_sfnt = build_sfnt(mong_tables);
    let mong_font = FontRef::from_data(&mong_sfnt).unwrap();
    let mong_plan = ShapePlan::new(&mong_font, tags::MONG, None, Direction::Ltr, &[], &[]).unwrap();
    let mong_fina = assert_matches_eager(
        &mong_font,
        &mong_plan,
        "\u{1821}",
        &pre_cps("\u{1820}"),
        &[],
        false,
    );
    assert_eq!(mong_fina.slots, vec![(12, 0, 500, 0)]);
    assert_eq!(mong_fina.char_decodes, 1);
    assert_eq!(mong_fina.mapped, 0);

    let mong_empty = assert_matches_eager(&mong_font, &mong_plan, "\u{1821}", &[], &[], false);
    assert_eq!(mong_empty.slots, vec![(4, 0, 500, 0)]);
    assert_eq!(mong_empty.char_decodes, 0);
    assert_eq!(mong_empty.mapped, 0);

    // USE script without Arabic joining (Balinese) decodes neither chars nor glyphs.
    let bali_sfnt = build_sfnt(base_tables(4, &[('\u{1B13}', 1)], &[500; 4]));
    let bali_font = FontRef::from_data(&bali_sfnt).unwrap();
    let bali_plan = ShapePlan::new(&bali_font, tags::BALI, None, Direction::Ltr, &[], &[]).unwrap();
    let bali = assert_matches_eager(
        &bali_font,
        &bali_plan,
        "\u{1B13}",
        &pre_cps("\u{1B13}"),
        &post_cps("\u{1B13}"),
        false,
    );
    assert_eq!(bali.slots, vec![(1, 0, 500, 0)]);
    assert_eq!(bali.char_decodes, 0);
    assert_eq!(bali.mapped, 0);
}
