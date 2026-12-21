//! 0-ULP parity, outer-context window, hidden-ignorable, and synthetic-SFNT fail-closed tests for
//! slots `10..=13` (`U+202F`, `U+200B`, `U+2066`, `U+2069`) and `needs_non_ascii` sub-run checks.

#![forbid(unsafe_code)]

use std::sync::Arc;

use rune_font::{
    Direction, FontRef, SFNT_TRUETYPE, ShapeOptions, ShapePlan, ShaperData, Tag, UnicodeBuffer,
    tags,
};

use crate::engine::unicode::Whitespace;
use crate::engine::{
    Analysis, AnalysisMode, Analyzer, BaseDirection, BreakParams, EngineScratch, FamilyStack,
    LineBreakConfig, SpanInput,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily};
use crate::layout::shape::prepare::TextScanFlags;

use super::super::punct_tests::{assert_shaped_0ulp, layout_sig};
use super::super::{AsciiShapeTable, FaceAuditCache, has_byte};
use super::{
    DEFAULT_IGNORABLE_PUNCT_MASK, PUNCT_CHARS, UI_PUNCT_COUNT, decode_punct_at, decode_ui_punct_at,
    scan_plain_ascii_or_punct, scan_plain_ascii_or_ui_punct,
};

pub(super) const INTER_REG: &[u8] = include_bytes!("../../../../../rune-text-fonts/assets/Inter-Regular.ttf");
pub(super) const INTER_SEMI: &[u8] =
    include_bytes!("../../../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
pub(super) const IBM_MONO: &[u8] =
    include_bytes!("../../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
const INTER_VAR: &[u8] =
    include_bytes!("../../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

const WARM_ASCII: &str =
    "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron";
pub(super) const GID_NNBSP: u16 = 96;
const GID_ZWSP: u16 = 97;
pub(super) const GID_LIG: u16 = 98;

pub(super) fn pu16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pi16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pu32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

pub(super) const fn ascii_gid(byte: u8) -> u16 {
    (byte - b' ') as u16 + 1
}

pub(super) fn cov1(gids: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, gids.len() as u16);
    for &g in gids {
        pu16(&mut out, g);
    }
    out
}

pub(super) fn build_lookup(ltype: u16, subs: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [ltype, 0_u16, subs.len() as u16] {
        pu16(&mut out, v);
    }
    let mut off = 6 + subs.len() * 2;
    for s in subs {
        pu16(&mut out, off as u16);
        off += s.len();
    }
    for s in subs {
        out.extend_from_slice(s);
    }
    out
}

pub(super) fn build_ot_latn(feat: Tag, feat_lookups: &[u16], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut sl = Vec::new();
    pu16(&mut sl, 1);
    sl.extend_from_slice(b"latn");
    for v in [8_u16, 4, 0, 0, 0xFFFF, 1, 0] {
        pu16(&mut sl, v);
    }
    let mut fl = Vec::new();
    pu16(&mut fl, 1);
    fl.extend_from_slice(&feat.to_bytes());
    for v in [8_u16, 0, feat_lookups.len() as u16] {
        pu16(&mut fl, v);
    }
    for &li in feat_lookups {
        pu16(&mut fl, li);
    }
    let mut ll = Vec::new();
    pu16(&mut ll, lookups.len() as u16);
    let mut off = 2 + lookups.len() * 2;
    for l in lookups {
        pu16(&mut ll, off as u16);
        off += l.len();
    }
    for l in lookups {
        ll.extend_from_slice(l);
    }
    let mut out = Vec::new();
    for v in [
        1_u16,
        0,
        10,
        (10 + sl.len()) as u16,
        (10 + sl.len() + fl.len()) as u16,
    ] {
        pu16(&mut out, v);
    }
    out.extend_from_slice(&sl);
    out.extend_from_slice(&fl);
    out.extend_from_slice(&ll);
    out
}

pub(super) fn build_sfnt(mut tables: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    tables.sort_unstable_by_key(|(t, _)| t.to_u32());
    let mut out = Vec::new();
    pu32(&mut out, SFNT_TRUETYPE);
    pu16(&mut out, tables.len() as u16);
    for _ in 0..3 {
        pu16(&mut out, 0);
    }
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(&tag.to_bytes());
        pu32(&mut out, 0);
        pu32(&mut out, off as u32);
        pu32(&mut out, data.len() as u32);
        off += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

pub(super) fn synth_base_tables(include_space: bool, space_adv: u16) -> Vec<(Tag, Vec<u8>)> {
    let num_glyphs: u16 = 99;
    let mut head = vec![0_u8; 54];
    head[18..20].copy_from_slice(&1000_u16.to_be_bytes());
    let mut hhea = vec![0_u8; 36];
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0000_5000);
    pu16(&mut maxp, num_glyphs);
    let mut hmtx = Vec::new();
    for g in 0..num_glyphs {
        let adv = if g == GID_ZWSP {
            0
        } else if g == ascii_gid(b' ') {
            space_adv
        } else {
            500
        };
        pu16(&mut hmtx, adv);
        pi16(&mut hmtx, 0);
    }
    let ascii_group = if include_space { (0x20_u32, 0x7E_u32, 1_u32) } else { (0x21, 0x7E, 2) };
    let groups = [
        ascii_group,
        (0x200B, 0x200B, u32::from(GID_ZWSP)),
        (0x202F, 0x202F, u32::from(GID_NNBSP)),
    ];
    let mut sub12 = Vec::new();
    pu16(&mut sub12, 12);
    pu16(&mut sub12, 0);
    pu32(&mut sub12, (16 + groups.len() * 12) as u32);
    pu32(&mut sub12, 0);
    pu32(&mut sub12, groups.len() as u32);
    for (s, e, g) in groups {
        pu32(&mut sub12, s);
        pu32(&mut sub12, e);
        pu32(&mut sub12, g);
    }
    let mut cmap = Vec::new();
    for v in [0_u16, 1, 3, 10] {
        pu16(&mut cmap, v);
    }
    pu32(&mut cmap, 12);
    cmap.extend_from_slice(&sub12);
    vec![
        (tags::HEAD, head),
        (tags::HHEA, hhea),
        (tags::MAXP, maxp),
        (tags::HMTX, hmtx),
        (tags::CMAP, cmap),
    ]
}

fn build_pair_fmt1(first: u16, second: u16, vf1: u16, vf2: u16, v1: &[i16], v2: &[i16]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [1_u16, 12, vf1, vf2, 1, 18] {
        pu16(&mut out, v);
    }
    out.extend_from_slice(&cov1(&[first]));
    pu16(&mut out, 1);
    pu16(&mut out, second);
    for &x in v1.iter().chain(v2) {
        pi16(&mut out, x);
    }
    out
}

pub(super) fn build_table(bytes: &[u8]) -> Box<AsciiShapeTable> {
    let font = FontRef::from_index(bytes, 0).expect("valid font");
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .expect("plan");
    AsciiShapeTable::build(bytes, 0, &shaper, &plan, None, &[], UnicodeBuffer::new())
        .0
        .expect("eligible AsciiShapeTable")
}

fn make_col(fonts: &[&'static [u8]], primary: &str) -> (FontCollection, FamilyId) {
    let mut col = FontCollection::new();
    for &bytes in fonts {
        col.register_fonts(FontBlob::from_static(bytes), None);
    }
    let fam = col.family_id(primary).expect("primary family");
    col.set_generic_families(GenericFamily::SansSerif, [fam]);
    (col, fam)
}

fn shape_spans(
    eng: &mut EngineScratch,
    col: &FontCollection,
    base: &SpanInput<'_>,
    overrides: &[SpanInput<'_>],
    text: &str,
    dir: BaseDirection,
) -> Arc<crate::engine::ShapedParagraph> {
    eng.shape_paragraph(
        text,
        base,
        overrides,
        &[],
        &[],
        dir,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        col,
    )
}

#[test]
fn ui_punct_scanners_and_analyzer_reject_slots_10_to_13() {
    for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
        let mut buf = [0_u8; 4];
        let s = ch.encode_utf8(&mut buf);
        assert_eq!(decode_punct_at(s.as_bytes(), 0), Some((slot, s.len())));
        assert_eq!(scan_plain_ascii_or_punct(s.as_bytes()), Some(1_u128 << (0x10 + slot as u8)));
        let is_ui = slot < UI_PUNCT_COUNT;
        assert_eq!(decode_ui_punct_at(s.as_bytes(), 0), is_ui.then_some((slot, s.len())));
        assert_eq!(scan_plain_ascii_or_ui_punct(s.as_bytes()).is_some(), is_ui);
    }
    let mut analyzer = Analyzer::new();
    let mut out = Analysis::default();
    let text = "\u{202f}\u{200b}\u{2066}\u{2069}";
    let flags = TextScanFlags::scan(text);
    assert!(!flags.is_ascii && !flags.is_ascii_or_ui_punct && flags.ui_punct_mask == 0);
    analyzer.analyze(text, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[], &mut out);
    assert!(!out.is_plain_ascii && !out.is_plain_ascii_or_ui_punct);
    assert_eq!(out.info.len(), 4);
    assert_eq!(out.info[0].whitespace, Whitespace::OtherSpaceSeparator);
    assert!(out.info[0].contributes_to_shaping() && !out.info[0].is_l1_resettable());
    assert_eq!(out.info[1].whitespace, Whitespace::None);
    assert!(!out.info[1].contributes_to_shaping() && out.info[1].is_l1_x9_transparent());
    assert!(!out.info[2].contributes_to_shaping() && out.info[2].is_l1_resettable());
    assert!(!out.info[3].contributes_to_shaping() && out.info[3].is_l1_resettable());
}

#[test]
fn inline_code_chips_and_letter_spacing_match_0ulp() {
    let chip_x = "Run \u{202f}\u{202f}\u{2066}code\u{2069}\u{202f}\u{202f} and \u{200b}\u{202f}\u{202f}\u{2066}x\u{2069}\u{202f}\u{202f}\u{200b} in text.";
    let chip_y = "Run \u{202f}\u{202f}\u{2066}code\u{2069}\u{202f}\u{202f} and \u{200b}\u{202f}\u{202f}\u{2066}y\u{2069}\u{202f}\u{202f}\u{200b} in text.";
    for &(label, bytes, family, single_x_hits) in &[
        ("Inter-Regular", INTER_REG, "Inter", true),
        ("InterVariable", INTER_VAR, "Inter", false),
        ("IBMPlexMono", IBM_MONO, "IBM Plex Mono", true),
    ] {
        let (col, fam) = make_col(&[bytes], family);
        let base = SpanInput::plain(FamilyStack::from_slice(&[fam]), 14.0);
        let mut fast = EngineScratch::new();
        let mut reference = EngineScratch::new();
        reference.shaper.ascii_fast_path = false;
        drop(shape_spans(&mut fast, &col, &base, &[], WARM_ASCII, BaseDirection::Ltr));
        drop(shape_spans(&mut fast, &col, &base, &[], "a\u{202f}b", BaseDirection::Ltr));

        for (sample, expect_hit) in [(chip_y, true), (chip_x, single_x_hits)] {
            let hits0 = fast.shaper.ascii_hits;
            let harf0 = fast.shaper.harf_bytes_submitted();
            let got = shape_spans(&mut fast, &col, &base, &[], sample, BaseDirection::Ltr);
            let exp = shape_spans(&mut reference, &col, &base, &[], sample, BaseDirection::Ltr);
            assert_shaped_0ulp(&exp, &got, &format!("{label} {sample:?}"));
            if expect_hit {
                assert!(fast.shaper.ascii_hits > hits0, "{label}: expected hit");
                assert_eq!(fast.shaper.harf_bytes_submitted(), harf0, "{label}: 0 harf bytes");
            }
            assert_eq!(got.isolate_events.iter().map(|&(_, d)| i32::from(d)).sum::<i32>(), 0);
            assert_eq!(got.isolate_events.len(), 4);
            assert!(got.l1_resettable_clusters().iter().any(|&e| (e & (1_u32 << 31)) != 0));
        }

        // Custom `letter_spacing` on `CodePad` expands `U+202F` while leaving `U+2066`/`U+2069` at 0.
        // `build_shaper_features` disables `liga/clig/dlig/hlig` when `letter_spacing != 0`,
        // creating a distinct `PlanKey`, so warm that plan up to exercise `emit_punct` directly.
        let mut ls_base = base.clone();
        ls_base.letter_spacing = 1.25;
        drop(shape_spans(&mut fast, &col, &ls_base, &[], WARM_ASCII, BaseDirection::Ltr));
        drop(shape_spans(&mut fast, &col, &ls_base, &[], "a\u{202f}b", BaseDirection::Ltr));
        let pad_text = "Run \u{202f}\u{202f}\u{2066}code\u{2069}\u{202f}\u{202f} in text.";
        let mut open = ls_base.clone();
        open.range = 4..13;
        let mut close = ls_base;
        close.range = 17..26;
        let plain = shape_spans(&mut reference, &col, &base, &[], pad_text, BaseDirection::Ltr);
        let hits0 = fast.shaper.ascii_hits;
        let harf0 = fast.shaper.harf_bytes_submitted();
        let got = shape_spans(&mut fast, &col, &base, &[open.clone(), close.clone()], pad_text, BaseDirection::Ltr);
        let exp = shape_spans(&mut reference, &col, &base, &[open, close], pad_text, BaseDirection::Ltr);
        assert_shaped_0ulp(&exp, &got, &format!("{label} codepad ls"));
        assert!(fast.shaper.ascii_hits > hits0, "{label}: codepad ls must hit");
        assert_eq!(fast.shaper.harf_bytes_submitted(), harf0, "{label}: codepad ls 0 harf bytes");
        assert!((got.clusters[4].advance - (plain.clusters[4].advance + 1.25)).abs() < 1e-4);
        assert_eq!(got.clusters[6].advance.to_bits(), 0.0_f32.to_bits());
        assert_eq!(got.clusters[11].advance.to_bits(), 0.0_f32.to_bits());
        assert_eq!(got.isolate_events, vec![(6, 1), (11, -1)]);

        // Line-breaking width parity for trailing `CLOSE` + outer `U+2069`.
        let wrap_text = "alpha \u{2066}\u{202f}\u{202f}\u{2066}code\u{2069}\u{202f}\u{202f}\u{2069} beta";
        let wg = shape_spans(&mut fast, &col, &base, &[], wrap_text, BaseDirection::Ltr);
        let we = shape_spans(&mut reference, &col, &base, &[], wrap_text, BaseDirection::Ltr);
        assert_shaped_0ulp(&we, &wg, &format!("{label} wrap"));
        for w in [None, Some(40.0), Some(60.0), Some(80.0), Some(120.0)] {
            let p = BreakParams { max_width: w, ..BreakParams::default() };
            assert_eq!(
                layout_sig(&reference.break_paragraph(Arc::clone(&we), &p)),
                layout_sig(&fast.break_paragraph(Arc::clone(&wg), &p)),
                "{label} wrap width={w:?}"
            );
        }
    }
}

#[test]
fn outer_context_admits_bold_italic_subruns_and_rejects_combining_marks_and_calt() {
    let (mut col, inter) = make_col(&[INTER_REG, INTER_SEMI, IBM_MONO], "Inter");
    let mono = col.family_id("IBM Plex Mono").expect("mono");
    col.set_generic_families(GenericFamily::Monospace, [mono]);
    let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let mut bold = base.clone();
    bold.weight = FontWeight::new(670.0);
    let mut italic = base.clone();
    italic.font_style = FontStyle::Italic;
    let mono_span = SpanInput::plain(FamilyStack::from_slice(&[mono]), 13.0);

    let mut fast = EngineScratch::new();
    let mut reference = EngineScratch::new();
    reference.shaper.ascii_fast_path = false;
    for sp in [&base, &bold, &italic, &mono_span] {
        drop(shape_spans(&mut fast, &col, sp, &[], WARM_ASCII, BaseDirection::Ltr));
    }
    drop(shape_spans(&mut fast, &col, &base, &[], "a\u{202f}b", BaseDirection::Ltr));

    // Pure-ASCII bold sub-run `"key invariants"` stays on fast path without building punct on SemiBold.
    let distant = "alpha \u{202f}     key invariants";
    let mut bold_tail = bold.clone();
    bold_tail.range = distant.find("key").unwrap()..distant.len();
    fast.shaper.clear_last_ascii_table();
    let harf0 = fast.shaper.harf_bytes_submitted();
    let got = shape_spans(&mut fast, &col, &base, &[bold_tail.clone()], distant, BaseDirection::Ltr);
    let exp = shape_spans(&mut reference, &col, &base, &[bold_tail], distant, BaseDirection::Ltr);
    assert_shaped_0ulp(&exp, &got, "distant key invariants");
    assert_eq!(fast.shaper.harf_bytes_submitted(), harf0);
    let (semi_tbl, _) = fast.shaper.take_last_ascii_table().expect("SemiBold table");
    assert!(!semi_tbl.is_punct_initialized(), "SemiBold must stay without punct table");

    // Full markdown-style paragraph with bold, italic, CodePad, mono chip, and outer isolates.
    let para = "Paragraph \u{2066}1.0\u{2069} describes the key invariants for \u{2066}\u{202f}\u{202f}\u{2066}subsystem_1\u{2069}\u{202f}\u{202f}\u{2069} including incremental layout, and bounded caches.";
    let r = |needle: &str| {
        let s = para.find(needle).unwrap();
        s..s + needle.len()
    };
    let mut pad_open = base.clone();
    pad_open.font_size = 9.63;
    pad_open.range = r("\u{202f}\u{202f}\u{2066}");
    let mut pad_close = pad_open.clone();
    pad_close.range = r("\u{2069}\u{202f}\u{202f}");
    let mut b_span = bold.clone();
    b_span.range = r("key invariants");
    let mut c_span = mono_span.clone();
    c_span.range = r("subsystem_1");
    let mut i_span = italic.clone();
    i_span.range = r("incremental layout");
    let mut ov = [b_span, pad_open, c_span, pad_close, i_span];
    ov.sort_by_key(|s| s.range.start);
    let hits0 = fast.shaper.ascii_hits;
    let harf0 = fast.shaper.harf_bytes_submitted();
    let got = shape_spans(&mut fast, &col, &base, &ov, para, BaseDirection::Ltr);
    let exp = shape_spans(&mut reference, &col, &base, &ov, para, BaseDirection::Ltr);
    assert_shaped_0ulp(&exp, &got, "markdown paragraph");
    assert!(fast.shaper.ascii_hits >= hits0 + 8);
    assert_eq!(fast.shaper.harf_bytes_submitted(), harf0);

    // Adjacent bold `"is"` within 5 scalars of `U+2066` triggers lazy `ensure_punct` and hits.
    let near = "a is \u{2066}\u{202f}tag";
    let mut b_near = bold.clone();
    b_near.range = 2..4;
    let harf0 = fast.shaper.harf_bytes_submitted();
    let got = shape_spans(&mut fast, &col, &base, &[b_near.clone()], near, BaseDirection::Ltr);
    let exp = shape_spans(&mut reference, &col, &base, &[b_near], near, BaseDirection::Ltr);
    assert_shaped_0ulp(&exp, &got, "near bold is");
    assert_eq!(fast.shaper.harf_bytes_submitted(), harf0);

    // Combining mark immediately after `'i'` fails closed; 5 spaces away is admitted.
    let inter_tbl = build_table(INTER_REG);
    let comb = "a i\u{0301} b";
    assert!(!inter_tbl.can_shape_in_context(comb.as_bytes(), 2..3, 1_u128 << b'i', false));
    assert!(!inter_tbl.can_shape_or_punct_in_context(comb.as_bytes(), 2..3, 1_u128 << b'i', false, false, false));
    let far_comb = "\u{0301}     i";
    let i_pos = far_comb.len() - 1;
    assert!(inter_tbl.can_shape_in_context(far_comb.as_bytes(), i_pos..far_comb.len(), 1_u128 << b'i', false));
    let frame = "\u{202f}\u{202f}\u{2066}FrameBudget";
    let fm = scan_plain_ascii_or_punct(&frame.as_bytes()[..9]).unwrap();
    assert!(inter_tbl.can_shape_or_punct_in_context(frame.as_bytes(), 0..9, fm, false, false, false));

    // Kerning across hidden-ignorables and `calt` fail-closed.
    for (sample, expect_hit) in [
        ("A\u{2066}V", true),
        ("T\u{2066}o", true),
        ("s\u{2069},", true),
        ("a\u{200b}v", true),
        ("A\u{200b}V", false),
        ("A\u{202f}:\u{202f}B", false),
        ("A\u{200b}:B", false),
    ] {
        let hits0 = fast.shaper.ascii_hits;
        let harf0 = fast.shaper.harf_bytes_submitted();
        let got = shape_spans(&mut fast, &col, &base, &[], sample, BaseDirection::Ltr);
        let exp = shape_spans(&mut reference, &col, &base, &[], sample, BaseDirection::Ltr);
        assert_shaped_0ulp(&exp, &got, sample);
        let all_fast =
            fast.shaper.ascii_hits > hits0 && fast.shaper.harf_bytes_submitted() == harf0;
        assert_eq!(all_fast, expect_hit, "hit mismatch for {sample:?}");
    }
    let ivar_tbl = build_table(INTER_VAR);
    let mul = "1\u{202f}x\u{202f}2";
    let mm = scan_plain_ascii_or_punct(mul.as_bytes()).unwrap();
    assert!(!ivar_tbl.can_shape_or_punct_in_context(mul.as_bytes(), 0..mul.len(), mm, false, false, true));

    // RTL isolate parity; pure-RTL run never hits the LTR fast path.
    for rtl in [
        "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627} \u{2066}code\u{2069}",
        "\u{05d0}\u{05d1} \u{2066}ab\u{2069}",
        "\u{2066}   \u{2069}",
    ] {
        let got = shape_spans(&mut fast, &col, &base, &[], rtl, BaseDirection::Rtl);
        let exp = shape_spans(&mut reference, &col, &base, &[], rtl, BaseDirection::Rtl);
        assert_shaped_0ulp(&exp, &got, rtl);
    }
    let hits0 = fast.shaper.ascii_hits;
    let pure_rtl = "\u{202f}   \u{202f}";
    let got = shape_spans(&mut fast, &col, &base, &[], pure_rtl, BaseDirection::Rtl);
    let exp = shape_spans(&mut reference, &col, &base, &[], pure_rtl, BaseDirection::Rtl);
    assert_shaped_0ulp(&exp, &got, "pure rtl isolate");
    assert_eq!(fast.shaper.ascii_hits, hits0);
}

#[test]
fn synthetic_sfnt_hidden_ignorable_guards_and_empty_gpos_cache() {
    // (a) Space-less font rejects hidden slots `11..=13` while keeping `U+202F` (`10`).
    let no_space = build_sfnt(synth_base_tables(false, 500));
    let t = build_table(&no_space);
    assert_eq!(t.punct_eligible_mask() & DEFAULT_IGNORABLE_PUNCT_MASK, 0);
    assert_ne!(t.punct_eligible_mask() & (1 << 10), 0);

    // (b) `GSUB` `SingleSubst` mapping `ZWSP -> space` (with `space_adv = 0`) drops slot `11`.
    let mut sub = vec![0_u8, 2, 0, 8, 0, 1];
    pu16(&mut sub, ascii_gid(b' '));
    sub.extend_from_slice(&cov1(&[GID_ZWSP]));
    let mut ts = synth_base_tables(true, 0);
    ts.push((tags::GSUB, build_ot_latn(tags::CCMP, &[0], &[build_lookup(1, &[&sub])])));
    let t = build_table(&build_sfnt(ts));
    assert_eq!(t.punct_eligible_mask() & (1 << 11), 0);
    assert_eq!(t.punct_eligible_mask() & ((1 << 10) | (1 << 12) | (1 << 13)), (1 << 10) | (1 << 12) | (1 << 13));

    // (c) `GPOS` `PairPos` covering `NOTDEF` drops `12..=13`; covering `ZWSP` drops `11`.
    for (cov_gid, dropped, kept) in [
        (0_u16, (1 << 12) | (1 << 13), (1 << 10) | (1 << 11)),
        (GID_ZWSP, 1 << 11, (1 << 10) | (1 << 12) | (1 << 13)),
    ] {
        let p = build_pair_fmt1(cov_gid, ascii_gid(b'A'), 0x0004, 0, &[-20], &[]);
        let mut ts = synth_base_tables(true, 500);
        ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0], &[build_lookup(2, &[&p])])));
        let t = build_table(&build_sfnt(ts));
        assert_eq!(t.punct_eligible_mask() & dropped, 0, "cov_gid={cov_gid}");
        assert_eq!(t.punct_eligible_mask() & kept, kept, "cov_gid={cov_gid}");
    }

    // (d) `PairPos` kerning across `U+200B` works; `value2 != 0` and ligature fallback pairs reject.
    let av = "A\u{200b}V";
    let av_m = scan_plain_ascii_or_punct(av.as_bytes()).unwrap();
    let pk = build_pair_fmt1(ascii_gid(b'A'), ascii_gid(b'V'), 0x0004, 0, &[-80], &[]);
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0], &[build_lookup(2, &[&pk])])));
    let t = build_table(&build_sfnt(ts));
    assert_eq!(t.pair_delta_or_punct(b'A', b'V'), -80);
    assert!(t.can_shape_or_punct_in_context(av.as_bytes(), 0..av.len(), av_m, false, false, true));

    let pv2 = build_pair_fmt1(ascii_gid(b'A'), ascii_gid(b'V'), 0x0004, 0x0004, &[-40], &[-40]);
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0], &[build_lookup(2, &[&pv2])])));
    let t = build_table(&build_sfnt(ts));
    assert!(!t.can_shape_or_punct_in_context(av.as_bytes(), 0..av.len(), av_m, false, false, true));

    let mut lig = vec![0_u8, 1, 0, 8, 0, 1, 0, 14];
    lig.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    for v in [1_u16, 4, GID_LIG, 2, ascii_gid(b'V')] {
        pu16(&mut lig, v);
    }
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(Tag::new(*b"liga"), &[0], &[build_lookup(4, &[&lig])])));
    let t = build_table(&build_sfnt(ts));
    assert!(has_byte(t.eligible_mask, b'A') && has_byte(t.eligible_mask, b'V'));
    assert!(!t.can_shape_or_punct_in_context(av.as_bytes(), 0..av.len(), av_m, false, false, true));
    let ab = "A\u{200b}B";
    let ab_m = scan_plain_ascii_or_punct(ab.as_bytes()).unwrap();
    assert!(t.can_shape_or_punct_in_context(ab.as_bytes(), 0..ab.len(), ab_m, false, false, true));

    // (e) Contextual `GPOS` excludes hidden slots from `outer_ctx_eligible_mask`.
    let mut ctx3 = Vec::new();
    for v in [3_u16, 2, 1, 14, 20, 0, 1] {
        pu16(&mut ctx3, v);
    }
    ctx3.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    ctx3.extend_from_slice(&cov1(&[ascii_gid(b'V')]));
    let mut sp = vec![0_u8, 1, 0, 8, 0, 4, 0, 0];
    sp.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0], &[build_lookup(7, &[&ctx3]), build_lookup(1, &[&sp])])));
    let t = build_table(&build_sfnt(ts));
    let pt = t.punct_table().expect("punct");
    assert!(pt.has_contextual_gpos);
    assert_eq!(pt.outer_ctx_eligible_mask & DEFAULT_IGNORABLE_PUNCT_MASK, 0);
    assert_ne!(pt.outer_ctx_eligible_mask & (1 << 10), 0);

    // (f) Cached `ensure_punct` matches uncached when GPOS drops all visible punct while hidden survives.
    let drop_nnbsp = build_pair_fmt1(GID_NNBSP, ascii_gid(b'A'), 0x0004, 0x0004, &[-10], &[-10]);
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0], &[build_lookup(2, &[&drop_nnbsp])])));
    let bytes = build_sfnt(ts);
    let font = FontRef::from_index(&bytes, 0).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[]).unwrap();
    let (u_res, b1) = AsciiShapeTable::build_deferred(&bytes, 0, &shaper, &plan, None, &[], false, None, UnicodeBuffer::new());
    let (c1_res, b2) = AsciiShapeTable::build_deferred(&bytes, 0, &shaper, &plan, None, &[], false, None, b1);
    let (c2_res, mut buf) = AsciiShapeTable::build_deferred(&bytes, 0, &shaper, &plan, None, &[], false, None, b2);
    let ((u, us), (c1, s1), (c2, s2)) = (u_res.unwrap(), c1_res.unwrap(), c2_res.unwrap());
    let mut cache = FaceAuditCache::new();
    u.ensure_punct(&font, 0, &shaper, &plan, None, &[], &us.unwrap(), None, &mut buf);
    c1.ensure_punct(&font, 0, &shaper, &plan, None, &[], &s1.unwrap(), Some((7, &mut cache)), &mut buf);
    c2.ensure_punct(&font, 0, &shaper, &plan, None, &[], &s2.unwrap(), Some((7, &mut cache)), &mut buf);
    assert_eq!(u.punct_eligible_mask(), DEFAULT_IGNORABLE_PUNCT_MASK);
    assert_eq!(c1.punct_table(), u.punct_table());
    assert_eq!(c2.punct_table(), u.punct_table());
    assert_eq!(cache.punct_gpos_hits(), 1);

    // (g) Dropping the only visible punct (`U+00B7`) mid-GPOS while hidden `11..=13` survive must
    // not let `text_is_ascii_or_ui_punct = true` skip outer-context checks for a later GPOS
    // `ChainContextual` lookup (`pos [U+00B7] A' <+200>`) recorded only in `non_ascii_context_unsafe_mask`.
    let mut ts = synth_base_tables(true, 500);
    let mut sub12 = Vec::new();
    for v in [12_u16, 0] { pu16(&mut sub12, v); }
    for v in [52_u32, 0, 3, 0x20, 0x7E, 1, 0x00B7, 0x00B7, u32::from(GID_NNBSP), 0x200B, 0x200B, u32::from(GID_ZWSP)] {
        pu32(&mut sub12, v);
    }
    let mut cmap = Vec::new();
    for v in [0_u16, 1, 3, 10] { pu16(&mut cmap, v); }
    pu32(&mut cmap, 12);
    cmap.extend_from_slice(&sub12);
    ts.retain(|(tag, _)| *tag != tags::CMAP);
    ts.push((tags::CMAP, cmap));
    let lk0 = build_lookup(2, &[&build_pair_fmt1(GID_NNBSP, ascii_gid(b'B'), 0x0004, 0x0004, &[-10], &[-10])]);
    let mut chain = Vec::new();
    for v in [3_u16, 1, 18, 1, 24, 0, 1, 0, 2] { pu16(&mut chain, v); }
    chain.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let lk1 = build_lookup(8, &[&chain]);
    let mut sp200 = vec![0_u8, 1, 0, 8, 0, 4];
    pi16(&mut sp200, 200);
    sp200.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let lk2 = build_lookup(1, &[&sp200]);
    ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0, 1], &[lk0, lk1, lk2])));
    let bytes = build_sfnt(ts);
    let font = FontRef::from_index(&bytes, 0).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[]).unwrap();
    let (t, mut buf) = AsciiShapeTable::build(&bytes, 0, &shaper, &plan, None, &[], UnicodeBuffer::new());
    let t = t.expect("eligible table with surviving hidden slots");
    assert_eq!(t.punct_eligible_mask(), DEFAULT_IGNORABLE_PUNCT_MASK);
    assert!(has_byte(t.non_ascii_context_unsafe_mask, b'A'));
    assert!(!has_byte(t.edge_context_unsafe_mask, b'A'));
    assert!(!has_byte(t.punct_table().expect("punct").edge_unsafe_mask, b'A'));
    buf.clear();
    buf.add('A', 0);
    buf.set_pre_context("\u{00B7}");
    buf.set_direction(Direction::LeftToRight);
    buf.set_script(tags::LATN);
    let gbuf = shaper.shape(buf, ShapeOptions::new().plan(Some(&plan)));
    assert_eq!(gbuf.glyph_positions()[0].x_advance, 700, "rune-font must apply pos [U+00B7] A' <+200>");
    let mdot_a = "\u{00B7}A";
    assert!(!t.can_shape_or_punct_in_context(mdot_a.as_bytes(), 2..3, 1_u128 << b'A', false, true, false));
    assert!(!t.can_shape_or_punct_in_context("\u{00B7}\u{200b}A".as_bytes(), 2..6, scan_plain_ascii_or_punct("\u{200b}A".as_bytes()).unwrap(), false, true, false));
    assert!(t.can_shape_or_punct_in_context("     A".as_bytes(), 5..6, 1_u128 << b'A', false, true, false));
}

#[test]
fn anchored_punct_context_and_long_backtrack_fail_closed_0ulp() {
    let build_ssub = |from: u16, to: u16| {
        let mut s = vec![0_u8, 2, 0, 8, 0, 1];
        pu16(&mut s, to);
        s.extend_from_slice(&cov1(&[from]));
        s
    };

    // (a) Inter-Regular: pure-punct CodePad runs and long pure-ASCII runs adjacent to ASCII
    // ligatures/contextual rules and `U+202F`/`U+200B`/`U+2066`/`U+2069` match 0-ULP.
    let (col, fam) = make_col(&[INTER_REG], "Inter");
    let base = SpanInput::plain(FamilyStack::from_slice(&[fam]), 14.0);
    let mut fast = EngineScratch::new();
    let mut reference = EngineScratch::new();
    reference.shaper.ascii_fast_path = false;
    drop(shape_spans(&mut fast, &col, &base, &[], WARM_ASCII, BaseDirection::Ltr));
    drop(shape_spans(&mut fast, &col, &base, &[], "a\u{202f}b", BaseDirection::Ltr));
    let pad = "\u{202f}\u{202f}\u{2066}";
    let close = "\u{2069}\u{202f}\u{202f}";
    let long_tail = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let prose = format!("fi {pad}fl{close} A -> B {pad}1:2{close} {long_tail}");
    let p1 = prose.find(pad).expect("pad");
    let pad_ov = SpanInput { range: p1..p1 + pad.len(), font_size: 9.6, ..base.clone() };
    let p2 = prose.find(close).expect("close");
    let close_ov = SpanInput { range: p2..p2 + close.len(), font_size: 9.6, ..base.clone() };
    let ovs = [pad_ov, close_ov];
    let got = shape_spans(&mut fast, &col, &base, &ovs, &prose, BaseDirection::Ltr);
    let exp = shape_spans(&mut reference, &col, &base, &ovs, &prose, BaseDirection::Ltr);
    assert_shaped_0ulp(&exp, &got, "Inter anchored codepad + long tail");

    // (b) `bc = 7 > MAX_CTX_BACK` and `lc = 7 > MAX_CTX_LOOK` with `U+202F` in context and `A` as
    // `in0` fail closed whenever `A` is in the run.
    let mut chain_b7 = Vec::new();
    for v in [3_u16, 7, 30, 36, 36, 36, 36, 36, 36, 1, 42, 0, 1, 0, 1] { pu16(&mut chain_b7, v); }
    chain_b7.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain_b7.extend_from_slice(&cov1(&[ascii_gid(b'x')]));
    chain_b7.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let ssub_a = build_ssub(ascii_gid(b'A'), GID_LIG);
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&chain_b7]), build_lookup(1, &[&ssub_a])])));
    let tb7 = build_table(&build_sfnt(ts));
    assert_eq!(tb7.punct_eligible_mask() & (1 << 10), 0);
    assert!(!tb7.can_shape_or_punct_in_context("xxxxxx\u{202f}A".as_bytes(), 9..10, 1_u128 << b'A', false, false, false));

    let mut chain_l7 = Vec::new();
    for v in [3_u16, 0, 1, 30, 7, 36, 42, 42, 42, 42, 42, 42, 1, 0, 1] { pu16(&mut chain_l7, v); }
    chain_l7.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    chain_l7.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain_l7.extend_from_slice(&cov1(&[ascii_gid(b'x')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&chain_l7]), build_lookup(1, &[&ssub_a])])));
    let tl7 = build_table(&build_sfnt(ts));
    assert_eq!(tl7.punct_eligible_mask() & (1 << 10), 0);
    assert!(!tl7.can_shape_or_punct_in_context("A\u{202f}xxxxxx".as_bytes(), 0..1, 1_u128 << b'A', false, false, false));

    // (c) Space-flanked `U+202F` `PunctContextRuleSet` rule (`sub ' ' U+202F ' ' A' by LIG`):
    // rejects when anchor `A` is in `local`, admits when `A` appears only in `pre`.
    let mut chain_b3 = Vec::new();
    for v in [3_u16, 3, 22, 28, 22, 1, 34, 0, 1, 0, 1] { pu16(&mut chain_b3, v); }
    chain_b3.extend_from_slice(&cov1(&[ascii_gid(b' ')]));
    chain_b3.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain_b3.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&chain_b3]), build_lookup(1, &[&ssub_a])])));
    let tb3 = build_table(&build_sfnt(ts));
    assert_ne!(tb3.punct_eligible_mask() & (1 << 10), 0);
    assert!(!tb3.can_shape_or_punct_in_context(" \u{202f} A".as_bytes(), 5..6, 1_u128 << b'A', false, false, false));
    let s_pre_only = format!(" \u{202f} A{long_tail}");
    assert!(tb3.can_shape_or_punct_in_context(s_pre_only.as_bytes(), 6..s_pre_only.len(), 1_u128 << b'b', false, false, false));
    let nnbsp_mask = scan_plain_ascii_or_punct("\u{202f}".as_bytes()).unwrap();
    assert!(tb3.can_shape_or_punct_in_context(" \u{202f} A\u{202f}".as_bytes(), 6..9, nnbsp_mask, false, false, false));

    // (d) Projected punct pair (`sub U+202F A' by LIG`): pure-ASCII fast path skips interior while
    // still rejecting a punct-pair trigger inside `pre` or `post` and admitting clean context.
    let mut chain_p = Vec::new();
    for v in [3_u16, 1, 18, 1, 24, 0, 1, 0, 1] { pu16(&mut chain_p, v); }
    chain_p.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain_p.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&chain_p]), build_lookup(1, &[&ssub_a])])));
    let tp = build_table(&build_sfnt(ts));
    let loc_mask = (1_u128 << b'b') | (1_u128 << b'A');
    let pre_trig = format!("\u{202f}A{long_tail}A");
    assert!(!tp.can_shape_or_punct_in_context(pre_trig.as_bytes(), 4..pre_trig.len(), loc_mask, false, false, false));
    let post_trig = format!("A{long_tail}\u{202f}A");
    assert!(!tp.can_shape_or_punct_in_context(post_trig.as_bytes(), 0..1 + long_tail.len(), loc_mask, false, false, false));
    let pre_safe = format!("x\u{202f}y{long_tail}A");
    assert!(tp.can_shape_or_punct_in_context(pre_safe.as_bytes(), 5..pre_safe.len(), loc_mask, false, false, false));

    // (e) Synthetic contextual `GPOS` (`pos A V' B <+200>`) with hidden ignorable `U+200B`.
    let mut gchain = Vec::new();
    for v in [3_u16, 1, 20, 1, 26, 1, 32, 1, 0, 1] { pu16(&mut gchain, v); }
    gchain.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    gchain.extend_from_slice(&cov1(&[ascii_gid(b'V')]));
    gchain.extend_from_slice(&cov1(&[ascii_gid(b'B')]));
    let mut sp_v = vec![0_u8, 1, 0, 8, 0, 4];
    pi16(&mut sp_v, 200);
    sp_v.extend_from_slice(&cov1(&[ascii_gid(b'V')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0], &[build_lookup(8, &[&gchain]), build_lookup(1, &[&sp_v])])));
    let tg = build_table(&build_sfnt(ts));
    assert!(tg.punct_table().expect("punct").has_contextual_gpos);
    let hid_only = "A\u{200b}\u{200b}VB";
    assert!(tg.can_shape_or_punct_in_context(hid_only.as_bytes(), 1..7, scan_plain_ascii_or_punct("\u{200b}\u{200b}".as_bytes()).unwrap(), false, false, false));
    let hid_hit = "A\u{200b}V\u{200b}B";
    assert!(!tg.can_shape_or_punct_in_context(hid_hit.as_bytes(), 1..8, scan_plain_ascii_or_punct("\u{200b}V\u{200b}".as_bytes()).unwrap(), false, false, false));
    let hid_wide_hit = format!("A\u{200b}{long_tail}A\u{200b}V\u{200b}B");
    let wide_hit_m = scan_plain_ascii_or_punct(hid_wide_hit[1..hid_wide_hit.len() - 1].as_bytes()).unwrap();
    assert!(!tg.can_shape_or_punct_in_context(hid_wide_hit.as_bytes(), 1..hid_wide_hit.len() - 1, wide_hit_m, false, false, false));
    let hid_wide_miss = format!("A\u{200b}{long_tail}\u{200b}V\u{200b}B");
    let wide_miss_m = scan_plain_ascii_or_punct(hid_wide_miss[1..hid_wide_miss.len() - 1].as_bytes()).unwrap();
    assert!(tg.can_shape_or_punct_in_context(hid_wide_miss.as_bytes(), 1..hid_wide_miss.len() - 1, wide_miss_m, false, false, false));
    let hid_pre = "AVB\u{200b}z\u{200b}B";
    assert!(tg.can_shape_or_punct_in_context(hid_pre.as_bytes(), 3..10, scan_plain_ascii_or_punct("\u{200b}z\u{200b}".as_bytes()).unwrap(), false, false, false));
}

#[test]
fn decode_punct_at_slice_pattern_matches_table_and_rejects_invalid_prefixes() {
    for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
        let mut buf = [0_u8; 4];
        let enc = ch.encode_utf8(&mut buf).as_bytes();
        assert_eq!(decode_punct_at(enc, 0), Some((slot, enc.len())));
        for prefix_len in 1..=3 {
            let mut padded = vec![b'x'; prefix_len];
            padded.extend_from_slice(enc);
            padded.extend_from_slice(b"yz");
            assert_eq!(decode_punct_at(&padded, prefix_len), Some((slot, enc.len())));
        }
        for cut in 0..enc.len() {
            assert_eq!(decode_punct_at(&enc[..cut], 0), None);
        }
        assert_eq!(decode_ui_punct_at(enc, 0).is_some(), slot < UI_PUNCT_COUNT);
    }
    for b1 in [0x80_u8, 0x81] {
        for b2 in 0_u8..=255 {
            let seq = [0xE2, b1, b2];
            let expected = PUNCT_CHARS.iter().enumerate().find_map(|(s, &ch)| {
                let mut buf = [0_u8; 4];
                (ch.encode_utf8(&mut buf).as_bytes() == seq).then_some((s, 3))
            });
            assert_eq!(decode_punct_at(&seq, 0), expected, "seq={seq:02x?}");
        }
    }
    for bad in [
        &[][..],
        &[0xE2],
        &[0xE2, 0x80],
        &[0xE2, 0x81],
        &[0xC2],
        &[0xC3],
        &[0xC2, 0xA0],
        &[0xC3, 0xA9],
        &[0xE2, 0x82, 0xAC],
        &[b'a'],
        &[0xFF, 0xFF, 0xFF],
    ] {
        assert_eq!(decode_punct_at(bad, 0), None, "bad={bad:02x?}");
    }
    assert_eq!(decode_punct_at(b"\xE2\x80\xAF", 3), None);
    assert_eq!(decode_punct_at(b"\xE2\x80\xAF", 9), None);
}

#[test]
fn check_punct_run_zero_copy_matches_tokenized_oracle() {
    use super::punct_tok;

    let tok_mask = |s: &[u8]| s.iter().fold(0_u128, |m, &b| m | (1_u128 << b));
    let check = |label: &str, t: &AsciiShapeTable, pre: &[u8], run: &str, post: &[u8]| -> bool {
        let punct = t.punct_table().expect("punct table");
        let used = scan_plain_ascii_or_punct(run.as_bytes()).expect("valid ascii/punct run");
        let (fast, oracle) = super::ctx::check_punct_run_parity(
            t,
            punct,
            pre,
            run.as_bytes(),
            post,
            used,
            tok_mask(pre),
            tok_mask(post),
        );
        assert_eq!(fast, oracle, "{label}: pre={pre:?} run={run:?} post={post:?}");
        oracle
    };
    let build_ssub = |from: u16, to: u16| {
        let mut s = vec![0_u8, 2, 0, 8, 0, 1];
        pu16(&mut s, to);
        s.extend_from_slice(&cov1(&[from]));
        s
    };

    let pres: &[&[u8]] = &[
        &[],
        b"A",
        b"f",
        b"12345",
        b"ABCDEF",
        b"1234567",
        &[punct_tok(12)],
        &[b'A', punct_tok(0), b'f'],
    ];
    let posts: &[&[u8]] = &[
        &[],
        b"V",
        b"i",
        b"01234",
        b"0123456789",
        b"0123456789ab",
        &[punct_tok(13), b'i'],
    ];
    for &(label, bytes) in &[
        ("Inter-Regular", INTER_REG),
        ("Inter-SemiBold", INTER_SEMI),
        ("IBMPlexMono", IBM_MONO),
    ] {
        let t = build_table(bytes);
        for run in [
            "",
            "\u{200b}",
            "\u{2066}code\u{2069}",
            "\u{2069}mid\u{2066}",
            "f\u{2066}i",
            "A\u{200b}V",
            "A\u{202f}V",
            "f\u{200b}f\u{200b}i",
            "A\u{200b}\u{202f}\u{200b}V",
            "A\u{200b}\u{2066}\u{2069}V",
            "\u{2066}i",
            "f\u{2069}",
            "A-B \u{00b7} 1\u{00d7}2 \u{2014} a -> b",
            "A:B \u{202f} (A) \u{200b} --",
        ] {
            for &pre in pres {
                for &post in posts {
                    check(label, &t, pre, run, post);
                }
            }
        }
        for n in 1..=20 {
            let hid = "\u{200b}".repeat(n);
            check(label, &t, b"", &format!("A{hid}V"), b"");
            check(label, &t, b"", &format!("f{hid}i"), b"");
            check(label, &t, b"", &format!("a{hid}b"), b"");
            check(label, &t, b"", &format!("A{hid}\u{202f}{hid}V"), b"");
        }
        for len in [0, 1, 2, 5, 6, 7, 10, 15, 16, 17, 26, 32, 64, 128, 256] {
            let pad = "a".repeat(len);
            check(label, &t, b"ABCDEF", &format!("{pad}\u{2066}z\u{2069}{pad}"), b"0123456789");
            check(label, &t, b"f", &format!("\u{200b}{pad}\u{200b}"), b"i");
        }
    }

    // Synthetic SFNT: hidden-ignorable bridging via GSUB `liga` `A V -> LIG` (keeps `A`/`V`
    // eligible in `pair_first_mask`/`fallback_next_mask`, unlike `PairPos` `vf2 != 0` which
    // drops `A` from `eligible_mask`).
    let mut lig = vec![0_u8, 1, 0, 8, 0, 1, 0, 14];
    lig.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    for v in [1_u16, 4, GID_LIG, 2, ascii_gid(b'V')] { pu16(&mut lig, v); }
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(Tag::new(*b"liga"), &[0], &[build_lookup(4, &[&lig])])));
    let t_pair = build_table(&build_sfnt(ts));
    let p_pair = t_pair.punct_table().expect("punct");
    assert!(has_byte(t_pair.eligible_mask, b'A') && has_byte(t_pair.eligible_mask, b'V'));
    assert!(has_byte(t_pair.pair_first_mask, b'A') && has_byte(t_pair.pair_second_mask, b'V'));
    assert!(p_pair.pair_first_mask == 0 && p_pair.context_rules.is_none() && !p_pair.has_contextual_gpos);
    assert_ne!(p_pair.hidden_ignorable_mask() & (1 << 11), 0);
    for n in 1..=20 {
        let hid = "\u{200b}".repeat(n);
        assert!(!check("pair-hid", &t_pair, b"", &format!("A{hid}V"), b""));
        assert!(check("pair-vis", &t_pair, b"", &format!("A{hid}\u{202f}V"), b""));
    }
    assert!(check("pair-pre-seam", &t_pair, b"A", "\u{200b}V", b""));
    assert!(!check("pair-adj-pre", &t_pair, b"A", "V\u{200b}", b""));
    assert!(!check("pair-adj-post", &t_pair, b"", "\u{200b}A", b"V"));

    // Synthetic SFNT: `MAX_CTX_BACK = 6` with `ignore sub`, `MAX_CTX_REST + MAX_CTX_LOOK = 10`,
    // `has_punct_pair`, `punct_ctx`, and `has_contextual_gpos = true`.
    let ssub_a = build_ssub(ascii_gid(b'A'), GID_LIG);
    let mut ign_xa = Vec::new();
    for v in [3_u16, 1, 14, 1, 20, 0, 0] { pu16(&mut ign_xa, v); }
    ign_xa.extend_from_slice(&cov1(&[ascii_gid(b'x')]));
    ign_xa.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut chain_b6 = Vec::new();
    for v in [3_u16, 6, 28, 28, 28, 28, 28, 28, 1, 34, 0, 1, 0, 1] { pu16(&mut chain_b6, v); }
    chain_b6.extend_from_slice(&cov1(&[ascii_gid(b'x')]));
    chain_b6.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&ign_xa, &chain_b6]), build_lookup(1, &[&ssub_a])])));
    let t_b6 = build_table(&build_sfnt(ts));
    for (pre, run) in [
        (&b"xxxxxx"[..], "A\u{202f}"),
        (b"xxxxx", "xA\u{202f}"),
        (b"xxxxx", "A\u{202f}"),
        (&[b'x', punct_tok(10), b'x', b'x', b'x', b'x', b'x'][..], "A\u{202f}"),
        (b"xx", "xxxxA\u{202f}"),
    ] {
        check("b6-ign", &t_b6, pre, run, b"");
    }

    let mut chain_r4l6 = Vec::new();
    for v in [3_u16, 0, 5, 36, 42, 42, 42, 42, 6, 42, 42, 42, 42, 42, 42, 1, 0, 1] { pu16(&mut chain_r4l6, v); }
    chain_r4l6.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    chain_r4l6.extend_from_slice(&cov1(&[ascii_gid(b'x')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&chain_r4l6]), build_lookup(1, &[&ssub_a])])));
    let t_r4l6 = build_table(&build_sfnt(ts));
    for (run, post) in [
        ("\u{202f}Axxxxxxxxx", &b"x"[..]),
        ("\u{202f}Axxxxxxxx", b"x"),
        ("\u{202f}A", b"xxxxxxxxxx"),
        ("\u{202f}A", b"xxxxxxxxx"),
        ("\u{202f}Axxxx", &[b'x', b'x', punct_tok(10), b'x', b'x', b'x', b'x'][..]),
    ] {
        check("r4l6", &t_r4l6, b"", run, post);
    }

    let mut chain_p = Vec::new();
    for v in [3_u16, 1, 18, 1, 24, 0, 1, 0, 1] { pu16(&mut chain_p, v); }
    chain_p.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain_p.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&chain_p]), build_lookup(1, &[&ssub_a])])));
    let t_pp = build_table(&build_sfnt(ts));
    assert_ne!(t_pp.punct_table().expect("punct").pair_first_mask, 0);
    assert!(!check("punct-pair", &t_pp, b"", "\u{202f}A", b""));
    assert!(check("punct-pair-ok", &t_pp, b"", "A\u{202f}", b""));

    let mut chain_b3 = Vec::new();
    for v in [3_u16, 3, 22, 28, 22, 1, 34, 0, 1, 0, 1] { pu16(&mut chain_b3, v); }
    chain_b3.extend_from_slice(&cov1(&[ascii_gid(b' ')]));
    chain_b3.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain_b3.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GSUB, build_ot_latn(tags::CALT, &[0], &[build_lookup(6, &[&chain_b3]), build_lookup(1, &[&ssub_a])])));
    let t_pc = build_table(&build_sfnt(ts));
    assert!(t_pc.punct_table().expect("punct").context_rules.is_some());
    assert!(!check("punct-ctx", &t_pc, b"", " \u{202f} A", b""));
    assert!(check("punct-ctx-ok", &t_pc, b"", "x\u{202f} A", b""));

    let mut gchain = Vec::new();
    for v in [3_u16, 1, 20, 1, 26, 1, 32, 1, 0, 1] { pu16(&mut gchain, v); }
    gchain.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    gchain.extend_from_slice(&cov1(&[ascii_gid(b'V')]));
    gchain.extend_from_slice(&cov1(&[ascii_gid(b'B')]));
    let mut sp_v = vec![0_u8, 1, 0, 8, 0, 4];
    pi16(&mut sp_v, 200);
    sp_v.extend_from_slice(&cov1(&[ascii_gid(b'V')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((tags::GPOS, build_ot_latn(tags::KERN, &[0], &[build_lookup(8, &[&gchain]), build_lookup(1, &[&sp_v])])));
    let t_gpos = build_table(&build_sfnt(ts));
    assert!(t_gpos.punct_table().expect("punct").has_contextual_gpos);
    assert!(!check("ctx-gpos-hit", &t_gpos, b"A", "\u{200b}V\u{200b}", b"B"));
    assert!(check("ctx-gpos-miss", &t_gpos, b"A", "\u{200b}z\u{200b}", b"B"));
}
