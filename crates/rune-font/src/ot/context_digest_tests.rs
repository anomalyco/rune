use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::buffer::UnicodeBuffer;
use super::context::OuterContext;
use super::digest::{DigestKind, FirstGlyphDigest, NO_DIGEST, hash_gsub};
use super::features::Feature;
use super::gsub::Gsub;
use super::layout::{GlyphInfo, LookupEntry};
use super::parity_tests::{
    base_tables, build_layout_langs, build_lookup, build_sfnt, cov1, gsub_single2, pu16, pu32,
};
use super::shape::{Direction, ShapeBuffer, ShapePlan};
use super::shaper::{ShapeOptions, ShaperData, TableView};
use crate::be::{GlyphId, Tag, tags};
use crate::sfnt::FontRef;

const GSUB_SINGLE: u16 = 1;
const GSUB_LIGATURE: u16 = 4;
const GSUB_CONTEXT: u16 = 5;
const GSUB_CHAIN_CONTEXT: u16 = 6;
const GSUB_EXTENSION: u16 = 7;

const INTER_REGULAR: &[u8] = include_bytes!("../../../rune-text-fonts/assets/Inter-Regular.ttf");

fn cov2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, ranges.len() as u16);
    for &(start, end, start_idx) in ranges {
        pu16(&mut o, start);
        pu16(&mut o, end);
        pu16(&mut o, start_idx);
    }
    o
}

fn ctx_fmt3(input: &[&[u8]], recs: &[(u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 3);
    pu16(&mut o, input.len() as u16);
    pu16(&mut o, recs.len() as u16);
    let mut off = 6 + input.len() * 2 + recs.len() * 4;
    for c in input {
        pu16(&mut o, off as u16);
        off += c.len();
    }
    for &(seq_idx, lookup_idx) in recs {
        pu16(&mut o, seq_idx);
        pu16(&mut o, lookup_idx);
    }
    for c in input {
        o.extend_from_slice(c);
    }
    o
}

fn chain_fmt3(back: &[&[u8]], input: &[&[u8]], look: &[&[u8]], recs: &[(u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 3);
    let mut off = 10 + (back.len() + input.len() + look.len()) * 2 + recs.len() * 4;
    for group in [back, input, look] {
        pu16(&mut o, group.len() as u16);
        for c in group {
            pu16(&mut o, off as u16);
            off += c.len();
        }
    }
    pu16(&mut o, recs.len() as u16);
    for &(seq_idx, lookup_idx) in recs {
        pu16(&mut o, seq_idx);
        pu16(&mut o, lookup_idx);
    }
    for group in [back, input, look] {
        for c in group {
            o.extend_from_slice(c);
        }
    }
    o
}

fn ext_sub(inner_type: u16, inner: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, inner_type);
    pu32(&mut o, 8);
    o.extend_from_slice(inner);
    o
}

fn parse_single_lookup_gsub(lookup: Vec<u8>) -> Vec<u8> {
    build_layout_langs(tags::DFLT, &[0], &[], &[(tags::CALT, &[0])], &[lookup])
}

#[test]
fn lookup_entry_size_stays_24_bytes() {
    assert_eq!(core::mem::size_of::<LookupEntry>(), 24);
    assert_eq!(NO_DIGEST, u16::MAX);
}

#[test]
fn digest_exact_containment_and_fallback_bounds() {
    let c_fmt1 = cov1(&[0, 7, 511, 512, 1024, u16::MAX]);
    let c_fmt2 = cov2(&[
        (10, 10, 0),
        (60, 66, 1),
        (508, 515, 8),
        (65_500, u16::MAX, 16),
    ]);
    let c_empty1 = cov1(&[]);
    let c_empty2 = cov2(&[]);

    let s0 = chain_fmt3(&[], &[&c_fmt1], &[], &[]);
    let s1 = chain_fmt3(&[], &[&c_fmt2], &[], &[]);
    let s2 = chain_fmt3(&[], &[&c_empty1], &[], &[]);
    let s3 = chain_fmt3(&[], &[&c_empty2], &[], &[]);

    let mut expected_buckets = [false; 512];
    for g in [0u16, 7, 511, 512, 1024, u16::MAX] {
        expected_buckets[(g as usize) & 511] = true;
    }
    for (a, b) in [(10u16, 10), (60, 66), (508, 515), (65_500, u16::MAX)] {
        for g in a..=b {
            expected_buckets[(g as usize) & 511] = true;
        }
    }

    // Direct GSUB_CHAIN_CONTEXT (type 6) and extension-wrapped (type 7 -> 6).
    let raw_direct = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s0, &s1, &s2, &s3]));
    let e0 = ext_sub(GSUB_CHAIN_CONTEXT, &s0);
    let e1 = ext_sub(GSUB_CHAIN_CONTEXT, &s1);
    let e2 = ext_sub(GSUB_CHAIN_CONTEXT, &s2);
    let e3 = ext_sub(GSUB_CHAIN_CONTEXT, &s3);
    let raw_ext = parse_single_lookup_gsub(build_lookup(GSUB_EXTENSION, &[&e0, &e1, &e2, &e3]));

    for raw in [&raw_direct, &raw_ext] {
        let gsub = Gsub::parse(raw).unwrap();
        let digest = gsub.build_context_digest(0).expect("digest expected");
        for gid in 0..=u16::MAX {
            assert_eq!(
                digest.may_contain(GlyphId(gid)),
                expected_buckets[(gid as usize) & 511],
                "gid {gid}"
            );
        }
    }

    // Direct GSUB_CONTEXT (type 5) with span 511 excludes only bucket 99.
    let c_511 = cov2(&[(100, 610, 0)]);
    let cs = ctx_fmt3(&[&c_511], &[]);
    let raw_ctx = parse_single_lookup_gsub(build_lookup(GSUB_CONTEXT, &[&cs, &cs, &cs, &cs]));
    let d_ctx = Gsub::parse(&raw_ctx).unwrap().build_context_digest(0).unwrap();
    for gid in 0..=u16::MAX {
        assert_eq!(d_ctx.may_contain(GlyphId(gid)), (gid & 511) != 99, "gid {gid}");
    }

    // Span 512 saturates all buckets -> None.
    let c_512 = cov2(&[(100, 611, 0)]);
    let s_512 = chain_fmt3(&[], &[&c_512], &[], &[]);
    let raw_512 = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s_512, &s2, &s2, &s2]));
    assert_eq!(Gsub::parse(&raw_512).unwrap().build_context_digest(0), None);

    // Multi-range saturation -> None.
    let c_sat = cov2(&[(0, 255, 0), (256, 511, 256)]);
    let s_sat = chain_fmt3(&[], &[&c_sat], &[], &[]);
    let raw_sat = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s_sat, &s2, &s2, &s2]));
    assert_eq!(Gsub::parse(&raw_sat).unwrap().build_context_digest(0), None);

    // Reversed range start > end -> None.
    let c_rev = cov2(&[(20, 19, 0)]);
    let s_rev = chain_fmt3(&[], &[&c_rev], &[], &[]);
    let raw_rev = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s_rev, &s2, &s2, &s2]));
    assert_eq!(Gsub::parse(&raw_rev).unwrap().build_context_digest(0), None);

    // Below minimum subtable count (3 < 4) -> None.
    let raw_few = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s0, &s1, &s2]));
    assert_eq!(Gsub::parse(&raw_few).unwrap().build_context_digest(0), None);

    // Above maximum subtable count (257 > 256) -> None.
    let many_subs = [s2.as_slice(); 257];
    let raw_many = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &many_subs));
    assert_eq!(Gsub::parse(&raw_many).unwrap().build_context_digest(0), None);

    // Total coverage entries > 512 (129 * 4 = 516) -> None.
    let gids_129: Vec<u16> = (0..129).collect();
    let c_129 = cov1(&gids_129);
    let s_129 = chain_fmt3(&[], &[&c_129], &[], &[]);
    let raw_ent = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s_129, &s_129, &s_129, &s_129]));
    assert_eq!(Gsub::parse(&raw_ent).unwrap().build_context_digest(0), None);

    // Mixed extension inner kind (6 and 5) -> None.
    let e_ctx = ext_sub(GSUB_CONTEXT, &cs);
    let raw_mix = parse_single_lookup_gsub(build_lookup(GSUB_EXTENSION, &[&e0, &e1, &e2, &e_ctx]));
    assert_eq!(Gsub::parse(&raw_mix).unwrap().build_context_digest(0), None);

    // Non-format-3 subtable mixed in -> None.
    let mut s_fmt1 = Vec::new();
    for v in [1u16, 6, 0] {
        pu16(&mut s_fmt1, v);
    }
    let raw_fmt = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s0, &s1, &s2, &s_fmt1]));
    assert_eq!(Gsub::parse(&raw_fmt).unwrap().build_context_digest(0), None);

    // Null first-input coverage offset -> None.
    let mut s_null = Vec::new();
    for v in [3u16, 0, 1, 0, 0, 0] {
        pu16(&mut s_null, v);
    }
    let raw_null = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s_null, &s2, &s2, &s2]));
    assert_eq!(Gsub::parse(&raw_null).unwrap().build_context_digest(0), None);

    // Zero in_count -> None.
    let mut s_zero_in = Vec::new();
    for v in [3u16, 0, 0, 0, 0] {
        pu16(&mut s_zero_in, v);
    }
    let raw_zin = parse_single_lookup_gsub(build_lookup(GSUB_CHAIN_CONTEXT, &[&s_zero_in, &s2, &s2, &s2]));
    assert_eq!(Gsub::parse(&raw_zin).unwrap().build_context_digest(0), None);

    // Direct call with wrong expected kind -> None.
    let gsub_ok = Gsub::parse(&raw_direct).unwrap();
    let hdr = gsub_ok.layout.lookup(0).unwrap();
    assert_eq!(FirstGlyphDigest::try_build(&hdr, GSUB_EXTENSION, GSUB_CONTEXT, DigestKind::Context), None);
}

#[test]
fn digest_preserves_exact_budget_and_substitutions() {
    let single = build_lookup(1, &[&gsub_single2(&[10, 11], &[20, 21])]);
    let c10 = cov1(&[10]);
    let c11 = cov1(&[11]);
    let c12 = cov1(&[12]);
    let c30 = cov1(&[30]);
    let c99 = cov1(&[99]);
    let c513 = cov1(&[513]); // collides with gid 1 mod 512

    // Subtable 4 has truncated lookahead after valid in_offs to verify early-exit budget parity.
    let mut s_trunc = Vec::new();
    for v in [3u16, 0, 1, 10, 10] {
        pu16(&mut s_trunc, v);
    }
    s_trunc.extend_from_slice(&c30);

    let s0 = chain_fmt3(&[&c99], &[&c11], &[], &[(0, 0)]);
    let s1 = chain_fmt3(&[], &[&c10], &[&c12], &[(0, 0)]);
    let s2 = chain_fmt3(&[], &[&c513], &[], &[(0, 0)]);
    let s3 = chain_fmt3(&[], &[&c30], &[], &[]);
    let chain = build_lookup(GSUB_CHAIN_CONTEXT, &[&s0, &s1, &s2, &s3, &s_trunc]);

    let raw = build_layout_langs(tags::DFLT, &[0], &[], &[(tags::CALT, &[1])], &[single, chain]);
    let gsub = Gsub::parse(&raw).unwrap();
    let digest = gsub.build_context_digest(1).expect("digest expected");
    assert!(digest.may_contain(GlyphId(1)));
    assert!(!digest.may_contain(GlyphId(2)));
    assert!(!digest.may_contain(GlyphId(3)));
    assert!(!digest.may_contain(GlyphId(12)));

    let make_glyphs = |ids: &[u16]| -> Vec<GlyphInfo> {
        ids.iter()
            .enumerate()
            .map(|(i, &g)| GlyphInfo {
                gid: GlyphId(g),
                cluster: i as u32,
                ..GlyphInfo::default()
            })
            .collect()
    };
    let input = [1u16, 2, 10, 12, 11, 3];

    let max_budget = 2 * 5 * input.len() + 20;
    for initial in 0..=max_budget {
        let mut g_with = make_glyphs(&input);
        let mut g_none = make_glyphs(&input);
        let (mut lig_with, mut lig_none) = (1u16, 1u16);
        let (mut edits_with, mut edits_none) = (Vec::new(), Vec::new());
        let (mut b_with, mut b_none) = (initial, initial);

        gsub.apply_lookup(
            1, 1, false, 0, 0, Some(&digest), None, OuterContext::EMPTY,
            &mut g_with, &mut lig_with, &mut edits_with, 64, &mut b_with,
        )
        .unwrap();
        gsub.apply_lookup(
            1, 1, false, 0, 0, None, None, OuterContext::EMPTY,
            &mut g_none, &mut lig_none, &mut edits_none, 64, &mut b_none,
        )
        .unwrap();

        assert_eq!(b_with, b_none, "remaining budget mismatch at initial={initial}");
        assert_eq!(lig_with, lig_none);
        let ids_with: Vec<(u16, bool)> = g_with.iter().map(|g| (g.gid.0, g.substituted)).collect();
        let ids_none: Vec<(u16, bool)> = g_none.iter().map(|g| (g.gid.0, g.substituted)).collect();
        assert_eq!(ids_with, ids_none, "glyphs mismatch at initial={initial}");
        if initial == max_budget {
            assert_eq!(
                ids_with,
                vec![(1, false), (2, false), (20, true), (12, false), (11, false), (3, false)]
            );
        }
    }
}

#[test]
fn shape_plan_deduplicates_digests_by_lookup_index() {
    let c1 = cov1(&[1]);
    let s = chain_fmt3(&[], &[&c1], &[], &[]);
    let l0 = build_lookup(GSUB_CHAIN_CONTEXT, &[&s, &s, &s, &s]);
    let ss01 = Tag::new(*b"ss01");
    let ss02 = Tag::new(*b"ss02");
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0, 1],
        &[],
        &[(ss01, &[0]), (ss02, &[0])],
        &[l0],
    );
    let mut tables = base_tables(4, &[('a', 1), ('b', 2)], &[0, 500, 500, 500]);
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let feats = [Feature::with_range(ss01, 1, 0, 1), Feature::with_range(ss02, 2, 1, 2)];
    let plan = ShapePlan::for_shaper(&shaper, Direction::Ltr, Some(tags::DFLT), None, &feats)
        .unwrap();
    assert_eq!(plan.gsub_lookup_count(), 2);
    assert_eq!(plan.gsub_digests.len(), 1);
}

#[test]
fn inter_regular_parity_and_buffer_bytes() {
    let font = FontRef::from_data(INTER_REGULAR).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let long_prose = format_row("The quick brown fox jumps over the lazy dog. ", "");
    let long_accent = format_row("words here. ", "caf\u{00E9} end.");
    let long_decomp = format_row("words here. ", "cafe\u{0301} end.");
    let samples = [
        long_prose.as_str(),
        long_accent.as_str(),
        long_decomp.as_str(),
        "=> -- <- -> != === <= >= :: 1x2",
        "==--=>((<<))[[{()}]]-><-",
        "",
        "a",
        "\u{00E9}",
        "->",
        "a --> b a ==> b a <=> b fi fl ffi",
    ];

    for dir in [Direction::Ltr, Direction::Rtl] {
        let plan_fast = ShapePlan::for_shaper(&shaper, dir, Some(tags::LATN), None, &[]).unwrap();
        assert!(plan_fast.gsub_digests.len() >= 1);
        if dir == Direction::Ltr {
            assert!(
                plan_fast.gsub_digests.len() > 2,
                "Inter LTR Latin plan should include direct Single/Ligature digests",
            );
        }
        assert!(
            plan_fast
                .gsub_digests
                .for_view(TableView::new(&font, Some(&data)))
                .len()
                >= 1
        );
        assert!(plan_fast.gsub_digests.for_view(TableView::new(&font, None)).is_empty());
        let mut plan_plain = plan_fast.clone();
        clear_gsub_digests(&mut plan_plain);
        assert_eq!(plan_plain.gsub_digests.len(), 0);

        let mut ub_fast = UnicodeBuffer::new();
        let mut ub_plain = UnicodeBuffer::new();
        let mut buf_fast = ShapeBuffer::new();
        let mut buf_plain = ShapeBuffer::new();
        for text in samples {
            for (i, ch) in text.char_indices() {
                ub_fast.add(ch, i as u32);
                ub_plain.add(ch, i as u32);
            }
            let gb_fast = shaper.shape(ub_fast, ShapeOptions::new().plan(Some(&plan_fast)));
            let gb_plain = shaper.shape(ub_plain, ShapeOptions::new().plan(Some(&plan_plain)));
            assert_eq!(gb_fast.glyph_infos(), gb_plain.glyph_infos(), "dir={dir:?} text={text:?}");
            assert_eq!(
                gb_fast.glyph_positions(),
                gb_plain.glyph_positions(),
                "dir={dir:?} text={text:?}"
            );
            assert_eq!(
                gb_fast.allocated_bytes(),
                gb_plain.allocated_bytes(),
                "dir={dir:?} text={text:?}"
            );
            ub_fast = gb_fast.clear();
            ub_plain = gb_plain.clear();

            plan_fast.shape(&font, text, &[], &mut buf_fast).unwrap();
            plan_plain.shape(&font, text, &[], &mut buf_plain).unwrap();
            assert_eq!(buf_fast.glyphs(), buf_plain.glyphs(), "dir={dir:?} text={text:?}");
            assert_eq!(buf_fast.masks(), buf_plain.masks(), "dir={dir:?} text={text:?}");
            assert_eq!(
                buf_fast.allocated_bytes(),
                buf_plain.allocated_bytes(),
                "dir={dir:?} text={text:?}"
            );
        }
    }
}

#[test]
fn mismatched_font_skips_cached_gsub_digests() {
    let make_font = |target_gid: u16, interior: bool| -> Vec<u8> {
        let single = build_lookup(1, &[&gsub_single2(&[1, 2], &[4, 5])]);
        let c_empty = cov1(&[]);
        let c_pad = cov1(&[100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111]);
        let c_target = cov1(&[target_gid]);
        let s_empty = chain_fmt3(&[], &[&c_empty], &[], &[]);
        let s_pad = chain_fmt3(&[], &[&c_pad], &[], &[]);
        let s_hit = chain_fmt3(&[], &[&c_target], &[], &[(0, 0)]);
        let chain = if interior {
            build_lookup(
                GSUB_CHAIN_CONTEXT,
                &[&s_pad, &s_hit, &s_pad, &s_pad, &s_pad, &s_pad, &s_pad, &s_pad],
            )
        } else {
            build_lookup(GSUB_CHAIN_CONTEXT, &[&s_empty, &s_empty, &s_empty, &s_hit])
        };
        let gsub = build_layout_langs(
            tags::DFLT,
            &[0],
            &[],
            &[(tags::CALT, &[1])],
            &[single, chain],
        );
        let mut tables = base_tables(6, &[('a', 1), ('b', 2)], &[0, 500, 500, 500, 500, 500]);
        tables.push((tags::GSUB, gsub));
        build_sfnt(tables)
    };

    for interior in [false, true] {
        // Equal GSUB offset, length, and zeroed checksum; for `interior = true`, head, middle,
        // and tail 8-byte windows are also identical and only an interior coverage byte differs.
        let bytes_a = make_font(1, interior);
        let bytes_b = make_font(2, interior);
        let font_a = FontRef::from_data(&bytes_a).unwrap();
        let font_b = FontRef::from_data(&bytes_b).unwrap();
        let rec_a = font_a.table_record(tags::GSUB).unwrap();
        let rec_b = font_b.table_record(tags::GSUB).unwrap();
        assert_eq!((rec_a.checksum, rec_a.offset, rec_a.length), (0, rec_b.offset, rec_b.length));
        if interior {
            let ga = font_a.table_data(tags::GSUB).unwrap();
            let gb = font_b.table_data(tags::GSUB).unwrap();
            let mid = ga.len() / 2;
            assert_eq!(&ga[..8], &gb[..8]);
            assert_eq!(&ga[mid..mid + 8], &gb[mid..mid + 8]);
            assert_eq!(&ga[ga.len() - 8..], &gb[gb.len() - 8..]);
            assert_ne!(ga, gb);
        }

        let plan_a = ShapePlan::new(&font_a, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
        let plan_b = ShapePlan::new(&font_b, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
        assert_eq!(plan_a.gsub_digests.len(), 1);
        let digest_a = font_a.gsub().unwrap().unwrap().build_context_digest(1).unwrap();
        assert!(!digest_a.may_contain(GlyphId(2)));

        let data_a = ShaperData::new(&font_a);
        let data_b = ShaperData::new(&font_b);
        // Uncached views skip digests in O(1) without re-hashing GSUB; cached ShaperData views
        // activate digests only when the full-table fingerprint matches.
        assert!(plan_a.gsub_digests.for_view(TableView::new(&font_a, None)).is_empty());
        assert!(plan_a.gsub_digests.for_view(TableView::new(&font_b, None)).is_empty());
        assert_eq!(plan_a.gsub_digests.for_view(TableView::new(&font_a, Some(&data_a))).len(), 1);
        assert!(plan_a.gsub_digests.for_view(TableView::new(&font_b, Some(&data_b))).is_empty());

        let (mut buf_mismatch, mut buf_expected) = (ShapeBuffer::new(), ShapeBuffer::new());
        plan_a.shape(&font_b, "ab", &[], &mut buf_mismatch).unwrap();
        plan_b.shape(&font_b, "ab", &[], &mut buf_expected).unwrap();
        assert_eq!(buf_mismatch.glyphs(), buf_expected.glyphs());
        assert_eq!(buf_mismatch.glyphs()[0].gid, GlyphId(1));
        assert_eq!(buf_mismatch.glyphs()[1].gid, GlyphId(5));

        let mut ub_a = UnicodeBuffer::new();
        ub_a.add('a', 0);
        ub_a.add('b', 1);
        let gb_a = data_a
            .shaper(&font_a)
            .build()
            .shape(ub_a, ShapeOptions::new().plan(Some(&plan_a)));
        assert_eq!(gb_a.glyph_infos()[0].glyph_id, 4);
        assert_eq!(gb_a.glyph_infos()[1].glyph_id, 2);

        let mut ub_b = gb_a.clear();
        ub_b.add('a', 0);
        ub_b.add('b', 1);
        let gb_b = data_b
            .shaper(&font_b)
            .build()
            .shape(ub_b, ShapeOptions::new().plan(Some(&plan_a)));
        assert_eq!(gb_b.glyph_infos()[0].glyph_id, 1);
        assert_eq!(gb_b.glyph_infos()[1].glyph_id, 5);
    }
}

#[test]
fn hash_gsub_detects_single_byte_flips_and_trailing_zeros() {
    let mut base = [0x5Au8; 67];
    let sig_base = hash_gsub(&base).unwrap();
    assert_ne!(sig_base, hash_gsub(&base[..66]).unwrap());
    let mut with_zero = [0u8; 68];
    with_zero[..67].copy_from_slice(&base);
    assert_ne!(sig_base, hash_gsub(&with_zero).unwrap());
    for pos in [0, 7, 8, 15, 16, 33, 63, 64, 66] {
        base[pos] ^= 1;
        assert_ne!(sig_base, hash_gsub(&base).unwrap(), "pos={pos}");
        base[pos] ^= 1;
    }
}

fn clear_gsub_digests(plan: &mut ShapePlan) {
    plan.gsub_digests.clear();
    for entry in &mut plan.gsub_lookups {
        entry.digest = NO_DIGEST;
    }
}

fn format_row(unit: &str, suffix: &str) -> String {
    let mut s = String::from("A_000064 ");
    for _ in 0..9 {
        s.push_str(unit);
    }
    s.push_str(suffix);
    s
}

fn gsub_single1(cov: &[u8], delta: i16) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, 6);
    pu16(&mut o, delta as u16);
    o.extend_from_slice(cov);
    o
}

fn gsub_lig1(first_glyphs: &[u16], ligs: &[(u16, u16)]) -> Vec<u8> {
    let cov = cov1(first_glyphs);
    let mut o = Vec::new();
    pu16(&mut o, 1);
    let cov_off = 6 + ligs.len() * 2;
    pu16(&mut o, cov_off as u16);
    pu16(&mut o, ligs.len() as u16);
    for i in 0..ligs.len() {
        pu16(&mut o, (cov_off + cov.len() + i * 10) as u16);
    }
    o.extend_from_slice(&cov);
    for &(lig_gid, comp) in ligs {
        pu16(&mut o, 1);
        pu16(&mut o, 4);
        pu16(&mut o, lig_gid);
        pu16(&mut o, 2);
        pu16(&mut o, comp);
    }
    o
}

#[test]
fn direct_single_and_ligature_digest_acceptance_and_rejections() {
    let s1 = gsub_single1(&cov1(&[10, 513]), 5);
    let s2 = gsub_single2(&[20], &[25]);
    let l1 = gsub_lig1(&[10, 513], &[(30, 11), (31, 12)]);
    let l2 = gsub_lig1(&[40], &[(42, 41)]);

    for (lookup, label) in [
        (build_lookup(GSUB_SINGLE, &[&s1]), "single fmt1 x1"),
        (build_lookup(GSUB_SINGLE, &[&s1, &s2]), "single fmt1+fmt2"),
        (build_lookup(GSUB_EXTENSION, &[&ext_sub(GSUB_SINGLE, &s1)]), "ext single x1"),
        (
            build_lookup(GSUB_EXTENSION, &[&ext_sub(GSUB_SINGLE, &s1), &ext_sub(GSUB_SINGLE, &s2)]),
            "ext single fmt1+fmt2",
        ),
        (build_lookup(GSUB_LIGATURE, &[&l1]), "lig fmt1 x1"),
        (build_lookup(GSUB_LIGATURE, &[&l1, &l2]), "lig fmt1 x2"),
        (build_lookup(GSUB_EXTENSION, &[&ext_sub(GSUB_LIGATURE, &l1)]), "ext lig x1"),
        (
            build_lookup(
                GSUB_EXTENSION,
                &[&ext_sub(GSUB_LIGATURE, &l1), &ext_sub(GSUB_LIGATURE, &l2)],
            ),
            "ext lig x2",
        ),
    ] {
        let raw = parse_single_lookup_gsub(lookup);
        let d = Gsub::parse(&raw).unwrap().build_context_digest(0).expect(label);
        assert!(d.may_contain(GlyphId(10)), "{label}");
        assert!(d.may_contain(GlyphId(513)), "{label}");
        assert!(d.may_contain(GlyphId(1)), "{label} mod-512 collision");
        assert!(!d.may_contain(GlyphId(2)), "{label}");
    }

    let c1 = cov1(&[1]);
    let make_hdr = |fmt: u16, cov_off: u16, extra: &[u8]| {
        let mut o = Vec::new();
        pu16(&mut o, fmt);
        pu16(&mut o, cov_off);
        pu16(&mut o, 0);
        o.extend_from_slice(extra);
        o
    };
    let s_fmt3 = make_hdr(3, 6, &c1);
    let l_fmt2 = make_hdr(2, 6, &c1);
    let s_null = make_hdr(1, 0, &c1);
    let s_oob = make_hdr(1, 99, &[]);
    let l_null = make_hdr(1, 0, &c1);
    let l_oob = make_hdr(1, 99, &[]);
    let gids_513: Vec<u16> = (0..513).collect();
    let s_513 = gsub_single1(&cov1(&gids_513), 1);
    let s_sat = gsub_single1(&cov2(&[(0, 255, 0), (256, 511, 256)]), 1);
    let many_s = vec![s1.as_slice(); 257];
    let many_l = vec![l1.as_slice(); 257];

    for (lookup, label) in [
        (build_lookup(GSUB_SINGLE, &[]), "single 0 subtables"),
        (build_lookup(GSUB_LIGATURE, &[]), "lig 0 subtables"),
        (build_lookup(GSUB_SINGLE, &many_s), "single 257 subtables"),
        (build_lookup(GSUB_LIGATURE, &many_l), "lig 257 subtables"),
        (build_lookup(GSUB_SINGLE, &[&s_fmt3]), "single fmt3"),
        (build_lookup(GSUB_LIGATURE, &[&l_fmt2]), "lig fmt2"),
        (build_lookup(GSUB_SINGLE, &[&s_null]), "single null cov"),
        (build_lookup(GSUB_SINGLE, &[&s_oob]), "single oob cov"),
        (build_lookup(GSUB_LIGATURE, &[&l_null]), "lig null cov"),
        (build_lookup(GSUB_LIGATURE, &[&l_oob]), "lig oob cov"),
        (build_lookup(GSUB_SINGLE, &[&s_513]), "single >512 cov entries"),
        (build_lookup(GSUB_SINGLE, &[&s_sat]), "single saturated"),
        (
            build_lookup(
                GSUB_EXTENSION,
                &[&ext_sub(GSUB_SINGLE, &s1), &ext_sub(GSUB_LIGATURE, &l1)],
            ),
            "mixed ext single+lig",
        ),
    ] {
        let raw = parse_single_lookup_gsub(lookup);
        assert_eq!(Gsub::parse(&raw).unwrap().build_context_digest(0), None, "{label}");
    }
}

#[test]
fn direct_single_and_ligature_digest_exact_budget_parity() {
    let s1 = gsub_single1(&cov1(&[10, 513]), 5);
    let s2 = gsub_single2(&[20], &[25]);
    let l1 = gsub_lig1(&[10, 513], &[(30, 11), (31, 12)]);
    let l2 = gsub_lig1(&[40], &[(42, 41)]);

    // Include hits (10, 513), mod-512 collision (1), definite misses (2, 3), and a masked-out
    // slot (mask = 0) skipped by `skip_slot` with zero budget charge.
    let spec: &[(u16, u32)] = &[
        (2, 1),
        (2, 0),
        (1, 1),
        (10, 1),
        (11, 1),
        (3, 1),
        (513, 1),
        (12, 1),
        (20, 1),
    ];
    let make_glyphs = || -> Vec<GlyphInfo> {
        spec.iter()
            .enumerate()
            .map(|(i, &(g, mask))| GlyphInfo {
                gid: GlyphId(g),
                cluster: i as u32,
                mask,
                ..GlyphInfo::default()
            })
            .collect()
    };

    for (lookup, label) in [
        (build_lookup(GSUB_SINGLE, &[&s1]), "single x1"),
        (build_lookup(GSUB_SINGLE, &[&s1, &s2]), "single x2"),
        (build_lookup(GSUB_EXTENSION, &[&ext_sub(GSUB_SINGLE, &s1)]), "ext single x1"),
        (
            build_lookup(GSUB_EXTENSION, &[&ext_sub(GSUB_SINGLE, &s1), &ext_sub(GSUB_SINGLE, &s2)]),
            "ext single x2",
        ),
        (build_lookup(GSUB_LIGATURE, &[&l1]), "lig x1"),
        (build_lookup(GSUB_LIGATURE, &[&l1, &l2]), "lig x2"),
        (build_lookup(GSUB_EXTENSION, &[&ext_sub(GSUB_LIGATURE, &l1)]), "ext lig x1"),
        (
            build_lookup(
                GSUB_EXTENSION,
                &[&ext_sub(GSUB_LIGATURE, &l1), &ext_sub(GSUB_LIGATURE, &l2)],
            ),
            "ext lig x2",
        ),
    ] {
        let raw = parse_single_lookup_gsub(lookup);
        let gsub = Gsub::parse(&raw).unwrap();
        let digest = gsub.build_context_digest(0).expect(label);
        for initial in 0..=47 {
            let mut g_with = make_glyphs();
            let mut g_none = make_glyphs();
            let (mut lig_with, mut lig_none) = (1u16, 1u16);
            let (mut edits_with, mut edits_none) = (Vec::new(), Vec::new());
            let (mut b_with, mut b_none) = (initial, initial);

            gsub.apply_lookup(
                0, 1, false, 1, 0, Some(&digest), None, OuterContext::EMPTY,
                &mut g_with, &mut lig_with, &mut edits_with, 64, &mut b_with,
            )
            .unwrap();
            gsub.apply_lookup(
                0, 1, false, 1, 0, None, None, OuterContext::EMPTY,
                &mut g_none, &mut lig_none, &mut edits_none, 64, &mut b_none,
            )
            .unwrap();

            assert_eq!(b_with, b_none, "{label} initial={initial}");
            assert_eq!(lig_with, lig_none, "{label} initial={initial}");
            let ids_with: Vec<(u16, bool)> = g_with.iter().map(|g| (g.gid.0, g.substituted)).collect();
            let ids_none: Vec<(u16, bool)> = g_none.iter().map(|g| (g.gid.0, g.substituted)).collect();
            assert_eq!(ids_with, ids_none, "{label} initial={initial}");
        }
    }

    // Confirm a 1-subtable direct lookup charges 1 unit (not 2) per skipped slot.
    let raw = parse_single_lookup_gsub(build_lookup(GSUB_SINGLE, &[&s1]));
    let gsub = Gsub::parse(&raw).unwrap();
    let digest = gsub.build_context_digest(0).unwrap();
    let mut glyphs = vec![
        GlyphInfo { gid: GlyphId(2), cluster: 0, mask: 1, ..GlyphInfo::default() },
        GlyphInfo { gid: GlyphId(3), cluster: 1, mask: 1, ..GlyphInfo::default() },
    ];
    let (mut lig, mut edits, mut budget) = (1u16, Vec::new(), 10usize);
    gsub.apply_lookup(
        0, 1, false, 1, 0, Some(&digest), None, OuterContext::EMPTY,
        &mut glyphs, &mut lig, &mut edits, 64, &mut budget,
    )
    .unwrap();
    assert_eq!(budget, 8);
}
