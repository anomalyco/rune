//! Regression and differential parity tests for certified same-revision hash-changed diffing in
//! [`super::reuse_bounds_validated`] (`#9237`).

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::time::Duration;

use super::super::*;
use super::{ReuseBounds, fx_hash_bytes, lookup_edit_hint, reuse_bounds};

type LastEdit = (u64, u64, u64, u64, u32, u32, u32);

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

fn build_doc_sep(
    count: usize,
    sep: &str,
    make_line: impl Fn(usize) -> String,
) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::with_capacity(count * 56);
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn splice_str(base: &str, a: usize, b: usize, insert: &str) -> String {
    let mut out = String::with_capacity((base.len() - (b - a)) + insert.len());
    out.push_str(&base[..a]);
    out.push_str(insert);
    out.push_str(&base[b..]);
    out
}

fn unwrap_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("{label}: expected ParagraphLayout"),
    }
}

fn settle(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if pl.waiting() {
        let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    }
    assert!(!pl.waiting(), "layout must be fully settled");
    assert!(pl.lazy.is_none(), "settled layout must release Lazy");
    pl
}

fn cold_settled(
    content: &str,
    spans: &[Span],
    style: TextStyle,
    scale: f32,
    max_w: Option<f32>,
) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let pl = unwrap_pl(
        ts.layout_text(&editor_input(content, spans, style), true, scale, max_w, Alignment::Start, None),
        "cold",
    );
    settle(&mut ts, pl)
}

fn glyph_bits(l: &BrokenParagraph) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let crate::PositionedItem::GlyphRun(run) = item {
                out.extend(run.positioned_glyphs().flat_map(|g| [g.id, g.x.to_bits(), g.y.to_bits()]));
            }
        }
    }
    out
}

fn assert_cold_parity(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in inc.resolved_paragraphs().zip(cold.resolved_paragraphs()).enumerate() {
        assert!(a.is_shaped(), "{label}: para {i} must be shaped");
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
        assert_eq!(glyph_bits(&a.layout), glyph_bits(&b.layout), "{label}: para {i} glyphs");
    }
}

fn note_certified(doc: &str, model: u64, rev: u64, last_edit: Option<LastEdit>, sk: u64) -> u64 {
    let h = fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, h, last_edit);
    ParagraphLayout::certify_edit_hint_shape(doc.as_ptr().addr(), doc.len(), h, sk);
    h
}

#[allow(clippy::too_many_arguments)]
fn note_certified_preedit(
    doc: &str,
    model: u64,
    rev: u64,
    base_hash: u64,
    at: usize,
    removed: usize,
    inserted: usize,
    sk: u64,
) -> u64 {
    let disp_hash = fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_preedit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model,
        rev,
        base_hash,
        (disp_hash, at as u32, removed as u32, inserted as u32),
        None,
    );
    ParagraphLayout::certify_edit_hint_shape(doc.as_ptr().addr(), doc.len(), disp_hash, sk);
    disp_hash
}

fn probe_bounds(
    prev: &ParagraphLayout,
    doc: &str,
    shape_key: Option<u64>,
    spans: &[Span],
) -> Option<ReuseBounds> {
    let k = prev.keyed.as_ref().expect("keyed");
    let mut last_diff = None;
    reuse_bounds(
        prev,
        doc,
        lookup_edit_hint(doc),
        prev.lazy.as_deref().map(|l| &l.content),
        false,
        shape_key,
        spans,
        true,
        k.style_key,
        None,
        k.start_flow,
        &mut last_diff,
    )
}

fn assert_direct_keyed(pl: &ParagraphLayout, model: u64, rev: u64, hash: u64, label: &str) {
    let k = pl.keyed.as_ref().expect("keyed");
    assert_eq!(k.model_id, Some(model), "{label}: model_id");
    assert_eq!(k.rev.get(), Some(rev), "{label}: rev");
    assert_eq!(k.text_hash, hash, "{label}: text_hash");
    assert!(k.preedit.is_none(), "{label}: preedit must be None");
    assert!(k.content.is_none(), "{label}: hinted layout must omit content copy");
}

#[allow(clippy::too_many_arguments)]
fn build_direct_base(
    ts: &mut TextSystem,
    doc: &str,
    spans: &[Span],
    style: TextStyle,
    scale: f32,
    max_w: Option<f32>,
    model: u64,
    rev: u64,
    sk: u64,
    drain: bool,
) -> (Rc<ParagraphLayout>, u64) {
    let h = note_certified(doc, model, rev, None, sk);
    let mut spec = editor_input(doc, spans, style);
    spec.shape_key = Some(sk);
    let raw = unwrap_pl(
        ts.layout_text_owned(&spec, true, scale, max_w, Alignment::Start, None),
        "base",
    );
    let pl = if drain { settle(ts, raw) } else { raw };
    assert_direct_keyed(&pl, model, rev, h, "base");
    (pl, h)
}

#[test]
fn same_rev_pending_direct_edits_reuse_and_match_cold() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(520.0);
    let rev = 1u64;

    for (sep_idx, sep) in ["\n", "\r\n"].into_iter().enumerate() {
        let model = 0x9237_0100_0000_0000u64 + sep_idx as u64;
        let (doc0, ranges) = build_doc_sep(200, sep, |i| {
            format!("paragraph {i:03} same rev certified diff payload")
        });
        let (s100, _) = ranges[100];
        let (s185, e185) = ranges[185];
        let s186 = ranges[186].0;

        let mut ts = local_text_system();
        let sk0 = 0x9237_1000_0000_0000u64 + ((sep_idx as u64) << 16);
        let (pl0, h0) = build_direct_base(&mut ts, &doc0, &[], style, scale, max_w, model, rev, sk0, false);
        assert!(pl0.waiting() && pl0.lazy.is_some(), "sep={sep:?}: base must stay pending");
        assert!(pl0.paragraphs[1].is_shaped() && pl0.paragraphs[pl0.paragraphs.len() - 2].is_shaped());
        let keep_head = pl0.paragraphs[1].layout.clone();
        let keep_tail = pl0.paragraphs[pl0.paragraphs.len() - 2].layout.clone();

        let stale: LastEdit = (0, rev, fx_hash_bytes(b"stale-prev"), h0, 0, 1, 1);
        let mut cases: Vec<(&str, String, Option<LastEdit>, bool, Option<usize>)> = vec![
            ("same-len-ascii", splice_str(&doc0, s185 + 15, s185 + 16, "Z"), None, false, Some(1)),
            ("insert-ascii", splice_str(&doc0, s185 + 15, s185 + 15, "INSERTED "), None, false, Some(1)),
            ("delete-ascii", splice_str(&doc0, s185 + 15, s185 + 20, ""), None, false, Some(1)),
            ("insert-newline", splice_str(&doc0, s185 + 15, s185 + 15, sep), None, false, Some(2)),
            ("join-newline", splice_str(&doc0, e185, s186, " "), None, false, Some(1)),
            ("utf8-multibyte", splice_str(&doc0, s185 + 15, s185 + 22, "café € 日本語"), None, false, Some(1)),
            ("stale-last-edit", splice_str(&doc0, s185 + 15, s185 + 16, "Q"), Some(stale), true, Some(1)),
            ("inside-waiting-run", splice_str(&doc0, s100 + 15, s100 + 16, "W"), None, false, None),
        ];
        if sep == "\r\n" {
            cases.push(("crlf-to-lf", splice_str(&doc0, e185, s186, "\n"), None, false, Some(2)));
        }

        for (idx, (name, doc1, last_edit, check_line0_kept, max_shapes)) in cases.into_iter().enumerate() {
            let label = format!("pending sep={sep_idx} {name}");
            let sk1 = sk0 + idx as u64 + 1;
            let h1 = note_certified(&doc1, model, rev, last_edit, sk1);
            assert_ne!(h1, h0, "{label}: hash must differ");

            let bounds = probe_bounds(&pl0, &doc1, Some(sk1), &[]).expect(&label);
            let delta = doc1.len() as isize - doc0.len() as isize;
            assert!(bounds.certified, "{label}: pending path must use exact LazyContent diff");
            let bt = (bounds.head_len, bounds.tail_start, bounds.byte_delta, bounds.certified);
            assert!(bounds.head_len > 0 && bounds.tail_start < pl0.paragraphs.len(), "{label}: bounds={bt:?}");
            assert!(bounds.head_len <= bounds.tail_start, "{label}: bounds={bt:?}");
            assert_eq!(bounds.byte_delta, delta, "{label}: byte_delta");
            if check_line0_kept {
                assert!(bounds.head_len >= 2, "{label}: stale last_edit at line 0 must be ignored");
            }

            ts.paragraphs.clear();
            ts.last_paragraphs = None;
            let mut spec1 = editor_input(&doc1, &[], style);
            spec1.shape_key = Some(sk1);
            let before = ts.shaped;
            let pl1 = unwrap_pl(
                ts.layout_text_owned(&spec1, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0.clone()))),
                &label,
            );
            if let Some(limit) = max_shapes {
                assert!(ts.shaped - before <= limit, "{label}: shaped {} > {limit}", ts.shaped - before);
            }
            assert!(pl1.waiting(), "{label}: unaffected waiting lines must stay deferred");
            assert!(Rc::ptr_eq(&pl1.paragraphs[1].layout, &keep_head), "{label}: head paragraph reused");
            assert!(Rc::ptr_eq(&pl1.paragraphs[pl1.paragraphs.len() - 2].layout, &keep_tail), "{label}: tail paragraph reused");
            assert_direct_keyed(&pl1, model, rev, h1, &label);

            let drained = settle(&mut local_text_system(), pl1);
            ParagraphLayout::evict_model_edit_hints(model);
            assert_cold_parity(&drained, &cold_settled(&doc1, &[], style, scale, max_w), &label);
        }
        ParagraphLayout::evict_model_edit_hints(model);
    }
}

#[test]
fn same_rev_settled_direct_edits_reuse_and_match_cold() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(520.0);
    let rev = 1u64;

    for (sep_idx, sep) in ["\n", "\r\n"].into_iter().enumerate() {
        let model = 0x9237_0200_0000_0000u64 + sep_idx as u64;
        let (doc0, ranges) = build_doc_sep(60, sep, |i| {
            if i == 20 {
                format!("paragraph {i:03} café settled direct edit payload")
            } else {
                format!("paragraph {i:03} same rev settled diff payload")
            }
        });
        let (s20, e20) = ranges[20];
        let s21 = ranges[21].0;
        let cafe_at = doc0[s20..e20].find("café").expect("café") + s20;
        let cafe_end = cafe_at + "café".len();

        let mut ts = local_text_system();
        let sk0 = 0x9237_2000_0000_0000u64 + ((sep_idx as u64) << 16);
        let (pl0, h0) = build_direct_base(&mut ts, &doc0, &[], style, scale, max_w, model, rev, sk0, true);
        assert_eq!(pl0.paragraphs.len(), 60);
        let keep_head = pl0.paragraphs[3].layout.clone();
        let keep_tail = pl0.paragraphs[56].layout.clone();

        let stale: LastEdit = (0, rev, fx_hash_bytes(b"stale-prev"), h0, 0, 1, 1);
        let mut cases: Vec<(&str, String, Option<LastEdit>, Option<(usize, usize)>, usize)> = vec![
            ("same-len-ascii", splice_str(&doc0, s20 + 25, s20 + 26, "Z"), None, Some((20, 21)), 1),
            ("insert-ascii", splice_str(&doc0, s20 + 25, s20 + 25, "INSERTED "), None, Some((20, 21)), 1),
            ("delete-ascii", splice_str(&doc0, s20 + 25, s20 + 30, ""), None, Some((20, 21)), 1),
            ("utf8-same-len", splice_str(&doc0, cafe_at, cafe_end, "cafê"), None, Some((20, 21)), 1),
            ("utf8-grow", splice_str(&doc0, cafe_at, cafe_end, "日本語 €"), None, Some((20, 21)), 1),
            ("stale-last-edit", splice_str(&doc0, s20 + 25, s20 + 26, "Q"), Some(stale), Some((20, 21)), 1),
            ("insert-newline", splice_str(&doc0, s20 + 25, s20 + 25, sep), None, Some((20, 21)), 2),
            ("join-newline", splice_str(&doc0, e20, s21, " "), None, Some((20, 22)), 1),
        ];
        if sep == "\r\n" {
            cases.push(("crlf-to-lf", splice_str(&doc0, e20, s21, "\n"), None, Some((20, 22)), 2));
        }

        for (idx, (name, doc1, last_edit, expect_ht, max_shapes)) in cases.into_iter().enumerate() {
            let label = format!("settled sep={sep_idx} {name}");
            let sk1 = sk0 + idx as u64 + 1;
            let h1 = note_certified(&doc1, model, rev, last_edit, sk1);
            assert_ne!(h1, h0, "{label}: hash must differ");

            let bounds = probe_bounds(&pl0, &doc1, Some(sk1), &[]).expect(&label);
            let delta = doc1.len() as isize - doc0.len() as isize;
            assert!(!bounds.certified, "{label}: settled path must use settled_paragraph_bounds");
            assert_eq!(bounds.byte_delta, delta, "{label}: byte_delta");
            if let Some((eh, et)) = expect_ht {
                assert_eq!((bounds.head_len, bounds.tail_start), (eh, et), "{label}: bounds");
            }

            ts.paragraphs.clear();
            ts.last_paragraphs = None;
            let mut spec1 = editor_input(&doc1, &[], style);
            spec1.shape_key = Some(sk1);
            let before = ts.shaped;
            let pl1 = unwrap_pl(
                ts.layout_text_owned(&spec1, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0.clone()))),
                &label,
            );
            assert!(!pl1.waiting() && pl1.lazy.is_none(), "{label}: must stay settled");
            assert!(ts.shaped - before <= max_shapes, "{label}: shaped {} > {max_shapes}", ts.shaped - before);
            assert!(Rc::ptr_eq(&pl1.paragraphs[3].layout, &keep_head), "{label}: head reused");
            assert!(Rc::ptr_eq(&pl1.paragraphs[pl1.paragraphs.len() - 4].layout, &keep_tail), "{label}: tail reused");
            assert_direct_keyed(&pl1, model, rev, h1, &label);

            ParagraphLayout::evict_model_edit_hints(model);
            assert_cold_parity(&pl1, &cold_settled(&doc1, &[], style, scale, max_w), &label);
        }
        ParagraphLayout::evict_model_edit_hints(model);
    }
}

#[test]
fn same_rev_rich_spans_pending_and_settled() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(520.0);
    let rev = 0u64;

    // Pending layout with untouched and newly added layout-affecting bold spans.
    let model_p = 0x9237_0300_0000_0001u64;
    let (doc_p0, rp) = build_doc_sep(200, "\n", |i| format!("paragraph {i:03} span pending diff payload"));
    let spans_p0 = [Span::new(rp[10].0, rp[10].1).bold()];
    let spans_p1 = [Span::new(rp[10].0, rp[10].1).bold(), Span::new(rp[12].0, rp[12].1).bold()];
    let doc_p1 = splice_str(&doc_p0, rp[100].0 + 15, rp[100].0 + 16, "Z");
    let mut ts_p = local_text_system();
    let (pl_p0, _) = build_direct_base(&mut ts_p, &doc_p0, &spans_p0, style, scale, max_w, model_p, rev, 0x9237_3001, false);
    assert!(pl_p0.waiting() && pl_p0.lazy.is_some());
    let keep_p_head = pl_p0.paragraphs[1].layout.clone();

    for (tag, spans, sk) in [("pending-same-span", &spans_p0[..], 0x9237_3002), ("pending-added-span", &spans_p1[..], 0x9237_3003)] {
        let h1 = note_certified(&doc_p1, model_p, rev, None, sk);
        let b = probe_bounds(&pl_p0, &doc_p1, Some(sk), spans).expect(tag);
        assert!(b.certified && b.head_len > 0 && b.tail_start < pl_p0.paragraphs.len(), "{tag}: {:?}", (b.head_len, b.tail_start, b.byte_delta, b.certified));
        ts_p.paragraphs.clear();
        ts_p.last_paragraphs = None;
        let mut spec = editor_input(&doc_p1, spans, style);
        spec.shape_key = Some(sk);
        let pl1 = unwrap_pl(
            ts_p.layout_text_owned(&spec, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_p0.clone()))),
            tag,
        );
        assert!(Rc::ptr_eq(&pl1.paragraphs[1].layout, &keep_p_head), "{tag}: head reused");
        assert_direct_keyed(&pl1, model_p, rev, h1, tag);
        let drained = settle(&mut local_text_system(), pl1);
        ParagraphLayout::evict_model_edit_hints(model_p);
        assert_cold_parity(&drained, &cold_settled(&doc_p1, spans, style, scale, max_w), tag);
    }

    // Settled layout with untouched and newly added layout-affecting bold spans.
    let model_s = 0x9237_0300_0000_0002u64;
    let (doc_s0, rs) = build_doc_sep(60, "\n", |i| format!("paragraph {i:03} span settled diff payload"));
    let spans_s0 = [Span::new(rs[5].0, rs[5].1).bold()];
    let spans_s1 = [Span::new(rs[5].0, rs[5].1).bold(), Span::new(rs[8].0, rs[8].1).bold()];
    let doc_s1 = splice_str(&doc_s0, rs[20].0 + 15, rs[20].0 + 16, "Z");
    let mut ts_s = local_text_system();
    let (pl_s0, _) = build_direct_base(&mut ts_s, &doc_s0, &spans_s0, style, scale, max_w, model_s, rev, 0x9237_3101, true);
    let keep_s_span = pl_s0.paragraphs[5].layout.clone();
    let old_s8_key = pl_s0.paragraphs[8].key;

    let h_s1 = note_certified(&doc_s1, model_s, rev, None, 0x9237_3102);
    let bs_same = probe_bounds(&pl_s0, &doc_s1, Some(0x9237_3102), &spans_s0).expect("settled-same-span");
    assert_eq!((bs_same.head_len, bs_same.tail_start, bs_same.certified), (20, 21, false));
    ts_s.paragraphs.clear();
    ts_s.last_paragraphs = None;
    let mut spec_s1 = editor_input(&doc_s1, &spans_s0, style);
    spec_s1.shape_key = Some(0x9237_3102);
    let before = ts_s.shaped;
    let pl_s1 = unwrap_pl(
        ts_s.layout_text_owned(&spec_s1, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_s0.clone()))),
        "settled-same-span",
    );
    assert_eq!(ts_s.shaped - before, 1);
    assert!(Rc::ptr_eq(&pl_s1.paragraphs[5].layout, &keep_s_span));
    assert_direct_keyed(&pl_s1, model_s, rev, h_s1, "settled-same-span");
    ParagraphLayout::evict_model_edit_hints(model_s);
    assert_cold_parity(&pl_s1, &cold_settled(&doc_s1, &spans_s0, style, scale, max_w), "settled-same-span");

    let _ = note_certified(&doc_s1, model_s, rev, None, 0x9237_3103);
    let bs_add = probe_bounds(&pl_s0, &doc_s1, Some(0x9237_3103), &spans_s1).expect("settled-added-span");
    assert!(!bs_add.certified && bs_add.head_len <= 8, "bs_add={:?}", (bs_add.head_len, bs_add.tail_start, bs_add.certified));
    ts_s.paragraphs.clear();
    ts_s.last_paragraphs = None;
    let mut spec_s2 = editor_input(&doc_s1, &spans_s1, style);
    spec_s2.shape_key = Some(0x9237_3103);
    let pl_s2 = unwrap_pl(
        ts_s.layout_text_owned(&spec_s2, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_s0))),
        "settled-added-span",
    );
    assert_ne!(pl_s2.paragraphs[8].key, old_s8_key, "added bold span must rekey line 8");
    ParagraphLayout::evict_model_edit_hints(model_s);
    assert_cold_parity(&pl_s2, &cold_settled(&doc_s1, &spans_s1, style, scale, max_w), "settled-added-span");
}

#[test]
fn same_rev_followup_tracked_edit_matches_updated_keyed_hash() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(520.0);

    for (mode_idx, (drain, count, line)) in [(false, 200usize, 185usize), (true, 60usize, 20usize)].into_iter().enumerate() {
        let model = 0x9237_0400_0000_0000u64 + mode_idx as u64;
        let sk_base = 0x9237_4000_0000_0000u64 + ((mode_idx as u64) << 16);
        let (doc0, ranges) = build_doc_sep(count, "\n", |i| format!("paragraph {i:03} followup tracked edit payload"));
        let at = ranges[line].0 + 15;
        let doc1 = splice_str(&doc0, at, at + 1, "Z");
        let doc1b = splice_str(&doc1, at + 2, at + 3, "X");
        let doc2 = splice_str(&doc1b, at + 1, at + 2, "Y");

        let mut ts = local_text_system();
        let (pl0, _) = build_direct_base(&mut ts, &doc0, &[], style, scale, max_w, model, 0, sk_base, drain);

        // Two consecutive same-rev (rev = 0) certified direct writes.
        let h1 = note_certified(&doc1, model, 0, None, sk_base + 1);
        let mut spec1 = editor_input(&doc1, &[], style);
        spec1.shape_key = Some(sk_base + 1);
        let pl1 = unwrap_pl(
            ts.layout_text_owned(&spec1, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))),
            "direct-1",
        );
        assert_direct_keyed(&pl1, model, 0, h1, "direct-1");

        let h1b = note_certified(&doc1b, model, 0, None, sk_base + 2);
        let mut spec1b = editor_input(&doc1b, &[], style);
        spec1b.shape_key = Some(sk_base + 2);
        let pl1b = unwrap_pl(
            ts.layout_text_owned(&spec1b, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))),
            "direct-2",
        );
        assert_direct_keyed(&pl1b, model, 0, h1b, "direct-2");

        // Follow-up tracked edit (0 -> 1, prev_hash = h1b -> new_hash = h2) must hit `hint_diff` directly.
        let h2 = fx_hash_bytes(doc2.as_bytes());
        let _ = note_certified(&doc2, model, 1, Some((0, 1, h1b, h2, (at + 1) as u32, 1, 1)), sk_base + 3);
        let b2 = probe_bounds(&pl1b, &doc2, Some(sk_base + 3), &[]).expect("followup-bounds");
        assert!(b2.certified, "drain={drain}: tracked follow-up must hit certified hint_diff via updated text_hash");

        let mut spec2 = editor_input(&doc2, &[], style);
        spec2.shape_key = Some(sk_base + 3);
        let before = ts.shaped;
        let pl2 = unwrap_pl(
            ts.layout_text_owned(&spec2, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1b))),
            "followup",
        );
        assert!(ts.shaped - before <= 2, "drain={drain}: shaped {}", ts.shaped - before);
        assert_direct_keyed(&pl2, model, 1, h2, "followup");

        let drained = settle(&mut local_text_system(), pl2);
        ParagraphLayout::evict_model_edit_hints(model);
        assert_cold_parity(&drained, &cold_settled(&doc2, &[], style, scale, max_w), "followup");
    }
}

#[test]
fn same_rev_negative_controls_fail_closed() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(520.0);
    let rev = 1u64;

    for (mode_idx, (drain, count, line)) in [(false, 200usize, 100usize), (true, 60usize, 20usize)].into_iter().enumerate() {
        let model = 0x9237_0500_0000_0000u64 + mode_idx as u64;
        let model_other = model + 100;
        let model_pre = model + 200;
        let sk_base = 0x9237_5000_0000_0000u64 + ((mode_idx as u64) << 16);
        let (doc0, ranges) = build_doc_sep(count, "\n", |i| format!("paragraph {i:03} negative control payload"));
        let at = ranges[line].0 + 15;
        let doc1 = splice_str(&doc0, at, at + 1, "Z");
        let doc_longer = splice_str(&doc0, at, at, "EXTRA");
        let doc_pre = splice_str(&doc0, at, at, "x");
        let doc_pre2 = splice_str(&doc0, at, at, "y");
        let h1 = fx_hash_bytes(doc1.as_bytes());

        let mut ts = local_text_system();
        let (pl0, h0) = build_direct_base(&mut ts, &doc0, &[], style, scale, max_w, model, rev, sk_base, drain);
        assert_eq!(pl0.lazy.is_none(), drain);
        assert_ne!(h1, h0);

        // 1. Uncertified hint with valid live hash -> fail closed.
        ParagraphLayout::note_edit_hint(doc1.as_ptr().addr(), doc1.len(), model, rev, h1, None);
        assert!(probe_bounds(&pl0, &doc1, None, &[]).is_none(), "drain={drain}: uncertified must reject");
        let pl_uncert = unwrap_pl(
            ts.layout_text(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(&TextLayout::Paragraphs(pl0.clone()))),
            "uncert-fallback",
        );
        ParagraphLayout::evict_model_edit_hints(model);
        assert_cold_parity(&settle(&mut local_text_system(), pl_uncert), &cold_settled(&doc1, &[], style, scale, max_w), "uncert-fallback");

        // 2. Certified hint with mismatched incoming shape_key -> fail closed.
        let _ = note_certified(&doc1, model, rev, None, sk_base + 2);
        assert!(probe_bounds(&pl0, &doc1, Some(sk_base + 999), &[]).is_none(), "drain={drain}: shape_key mismatch must reject");

        // 3. Uncertified hint with wrong text_hash -> fail closed.
        ParagraphLayout::note_edit_hint(doc1.as_ptr().addr(), doc1.len(), model, rev, h0, None);
        assert!(probe_bounds(&pl0, &doc1, None, &[]).is_none(), "drain={drain}: wrong hash must reject");

        // 4. Certified hint with colliding same text_hash and different length -> fail closed.
        ParagraphLayout::note_edit_hint(doc_longer.as_ptr().addr(), doc_longer.len(), model, rev, h0, None);
        ParagraphLayout::certify_edit_hint_shape(doc_longer.as_ptr().addr(), doc_longer.len(), h0, sk_base + 4);
        assert!(probe_bounds(&pl0, &doc_longer, Some(sk_base + 4), &[]).is_none(), "drain={drain}: same-hash length mismatch must reject");

        // 5. Certified hint with swapped model_id -> fail closed.
        let _ = note_certified(&doc1, model_other, rev, None, sk_base + 5);
        assert!(probe_bounds(&pl0, &doc1, Some(sk_base + 5), &[]).is_none(), "drain={drain}: swapped model_id must reject");

        // 6. Active preedit on incoming hint -> fail closed.
        let _ = note_certified_preedit(&doc_pre, model, rev, h1, at, 0, 1, sk_base + 6);
        assert!(probe_bounds(&pl0, &doc_pre, Some(sk_base + 6), &[]).is_none(), "drain={drain}: incoming preedit must reject");

        // 7 & 8. Active preedit on previous layout (both direct incoming and preedit incoming) -> fail closed.
        let mut ts_pre = local_text_system();
        let _ = note_certified_preedit(&doc_pre, model_pre, rev, h0, at, 0, 1, sk_base + 7);
        let mut spec_pre = editor_input(&doc_pre, &[], style);
        spec_pre.shape_key = Some(sk_base + 7);
        let raw_pre = unwrap_pl(
            ts_pre.layout_text_owned(&spec_pre, true, scale, max_w, Alignment::Start, None),
            "prev-preedit",
        );
        let pl_pre = if drain { settle(&mut ts_pre, raw_pre) } else { raw_pre };
        assert_eq!(pl_pre.lazy.is_none(), drain);
        assert!(pl_pre.keyed.as_ref().is_some_and(|k| k.preedit.is_some()));

        let _ = note_certified(&doc1, model_pre, rev, None, sk_base + 8);
        assert!(probe_bounds(&pl_pre, &doc1, Some(sk_base + 8), &[]).is_none(), "drain={drain}: prev preedit -> direct must reject");

        let _ = note_certified_preedit(&doc_pre2, model_pre, rev, h1, at, 0, 1, sk_base + 9);
        assert!(probe_bounds(&pl_pre, &doc_pre2, Some(sk_base + 9), &[]).is_none(), "drain={drain}: prev preedit -> preedit must reject");

        ParagraphLayout::evict_model_edit_hints(model);
        ParagraphLayout::evict_model_edit_hints(model_other);
        ParagraphLayout::evict_model_edit_hints(model_pre);
    }
}
