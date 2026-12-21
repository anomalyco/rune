use super::*;
use crate::cold::Cold;
use crate::text::{CertifiedSpans, ColorSpan, LineLayout, SpanProof, TextHighlight};

const MIXED: &str = "hello world\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}";
const MIXED3: &str = "hello\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}\nworld";
const MIXED4: &str = "hello\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}\nworld\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}";

fn linear_clip(spans: &[Span], a: u32, b: u32) -> Vec<Span> {
    spans.iter().filter_map(|s| {
        let (start, end) = (s.start.max(a), s.end.min(b));
        (start < end).then(|| Span { start: start - a, end: end - a, ..s.clone() })
    }).collect()
}

#[test]
fn dir_by_paragraph_keeps_text_extra_unallocated_for_rare_only_text() {
    let split = text(MIXED)
        .link(Link::new(0..5, "https://example.com"))
        .uncopied(6..11)
        .no_wrap_range(0..5)
        .dir_by_paragraph();
    assert_eq!(split.children.len(), 2);
    let p0 = split.children[0].text.as_deref().unwrap();
    let p1 = split.children[1].text.as_deref().unwrap();
    assert!(!p0.cold.rare.is_empty() && p0.cold.rare.extra.is_empty());
    assert!(p1.cold.rare.is_empty() && p1.cold.rare.extra.is_empty());
    assert_eq!(p0.cold.links.len(), 1);
    assert_eq!((p0.cold.links[0].start, p0.cold.links[0].end), (0, 5));
    assert_eq!(p0.cold.uncopied, [(6, 11)]);
    assert_eq!(p0.cold.no_wrap_ranges, [(0, 5)]);
    assert!(p1.cold.links.is_empty() && p1.cold.uncopied.is_empty() && p1.cold.no_wrap_ranges.is_empty());
}

#[test]
fn dir_by_paragraph_shares_unchanged_tiers_and_clips_populated_extra() {
    let cold_only = text(MIXED).selection_color(Color::BLACK).dir_by_paragraph();
    assert_eq!(cold_only.children.len(), 2);
    let c0 = cold_only.children[0].text.as_deref().unwrap();
    let c1 = cold_only.children[1].text.as_deref().unwrap();
    assert!(c0.cold.rare.is_empty() && c1.cold.rare.is_empty());
    assert!(Cold::ptr_eq(&c0.cold, &c1.cold));

    let shared_extra = text(MIXED)
        .link(Link::new(0..5, "https://example.com"))
        .on_link_hover(|_: &mut (), _, _, _| {})
        .dir_by_paragraph();
    assert_eq!(shared_extra.children.len(), 2);
    let s0 = shared_extra.children[0].text.as_deref().unwrap();
    let s1 = shared_extra.children[1].text.as_deref().unwrap();
    assert!(!s0.cold.rare.extra.is_empty());
    assert!(Cold::ptr_eq(&s0.cold.rare.extra, &s1.cold.rare.extra));
    assert_eq!(s0.cold.links.len(), 1);
    assert!(s1.cold.links.is_empty());

    let populated = text(MIXED)
        .text_help(0..5, "tip")
        .strike(0, 5, None)
        .line_layouts(vec![
            LineLayout { first_line_x: 8.0, wrap_x: 0.0, nowrap: false },
            LineLayout::default(),
        ])
        .copy_breaks(2, 2)
        .copy_prefix("> ")
        .text_indent(10.0)
        .dir_by_paragraph();
    assert_eq!(populated.children.len(), 2);
    let p0 = populated.children[0].text.as_deref().unwrap();
    let p1 = populated.children[1].text.as_deref().unwrap();
    assert_eq!(p0.cold.helps.len(), 1);
    assert_eq!((p0.cold.helps[0].start, p0.cold.helps[0].end), (0, 5));
    assert_eq!(p0.cold.strikes, [(0, 5, None)]);
    assert_eq!(p0.cold.line_layouts.len(), 1);
    assert_eq!(p0.cold.copy_breaks, [2, 1]);
    assert_eq!(p0.cold.copy_prefix.as_deref(), Some("> "));
    assert_eq!(p0.cold.text_indent.to_bits(), 10.0_f32.to_bits());
    assert!(p1.cold.helps.is_empty() && p1.cold.strikes.is_empty() && p1.cold.line_layouts.is_empty());
    assert_eq!(p1.cold.copy_breaks, [1, 2]);
    assert!(p1.cold.copy_prefix.is_none());
    assert_eq!(p1.cold.text_indent.to_bits(), 0.0_f32.to_bits());
}

#[test]
fn clip_range_preserves_certified_proof_and_matches_linear_scan() {
    let paint_raw = vec![
        Span::new(0, 3).color(Color::BLACK),
        Span::new(3, 6).color(Color::WHITE),
        Span::new(9, 12).color(Color::BLACK),
    ];
    let paint_cert = CertifiedSpans::from_spans(paint_raw.clone());
    assert!(paint_cert.is_paint_only_and_disjoint());
    let shared_paint = SharedSpans::from_certified_shared(paint_cert.clone());
    let variants = [
        SharedSpans::from_certified(paint_cert.clone()),
        shared_paint.clone(),
        SharedSpans::from_certified_rc(std::rc::Rc::new(paint_cert)),
    ];
    for spans in &variants {
        for a in 0..=14u32 {
            for b in 0..=14u32 {
                let got = spans.clip_range(a, b);
                let want = linear_clip(&paint_raw, a, b);
                assert_eq!(got.as_slice(), want.as_slice(), "range {a}..{b}");
                assert_eq!(got.is_empty(), want.is_empty(), "empty {a}..{b}");
                assert!(got.proof().is_paint_only_and_disjoint(), "proof {a}..{b}");
            }
        }
    }
    assert!(shared_paint.ptr_eq(&shared_paint.clip_range(0, 12)));

    let layout_raw = vec![Span::new(0, 4).underline(Color::TRANSPARENT), Span::new(6, 10).bold()];
    let layout = SharedSpans::from_certified(CertifiedSpans::from_spans(layout_raw.clone()));
    assert!(layout.proof().is_sorted_disjoint() && !layout.proof().is_paint_only());
    let first_half = layout.clip_range(0, 5);
    assert_eq!(first_half.as_slice(), linear_clip(&layout_raw, 0, 5).as_slice());
    assert!(first_half.proof().is_sorted_disjoint() && !first_half.proof().is_paint_only());
    assert!(matches!(first_half, SharedSpans::OwnedCertified(_, p) if !p.is_direct_compatible()));
    let second_half = layout.clip_range(5, 10);
    assert_eq!(second_half.as_slice(), linear_clip(&layout_raw, 5, 10).as_slice());
    assert!(second_half.proof().is_sorted_disjoint() && !second_half.proof().is_paint_only());
    assert!(matches!(second_half, SharedSpans::OwnedCertified(_, p) if p.is_direct_compatible()));
    assert_eq!(layout.clip_range(4, 6).proof(), SpanProof::EMPTY);

    let overlap_raw = vec![Span::new(0, 5).color(Color::BLACK), Span::new(3, 8).color(Color::WHITE)];
    let overlap_cert = SharedSpans::from_certified(CertifiedSpans::from_spans(overlap_raw.clone()));
    assert!(overlap_cert.proof().is_paint_only() && !overlap_cert.proof().is_sorted_disjoint());
    let overlap_clipped = overlap_cert.clip_range(2, 6);
    assert_eq!(overlap_clipped.as_slice(), linear_clip(&overlap_raw, 2, 6).as_slice());
    assert_eq!(overlap_clipped.proof(), SpanProof::UNCERTIFIED);

    let uncert = SharedSpans::from_vec(vec![
        Span::new(5, 5).color(Color::BLACK),
        Span::new(6, 9).color(Color::WHITE),
        Span::new(1, 4).color(Color::BLACK),
    ]);
    let want_uncert = [Span::new(4, 6).color(Color::WHITE), Span::new(0, 2).color(Color::BLACK)];
    assert_eq!(uncert.clip_range(2, 8).as_slice(), want_uncert.as_slice());
    assert_eq!(uncert.clip_range(2, 8).proof(), SpanProof::UNCERTIFIED);
    let colors = SharedSpans::from_color_shared(vec![ColorSpan::new(0, 4, Color::BLACK)].into());
    assert!(colors.clip_range(4, 2).is_empty());

    let doc_cert = CertifiedSpans::from_spans(vec![
        Span::new(0, 5).color(Color::BLACK),
        Span::new(6, 11).color(Color::WHITE),
        Span::new(12, 16).color(Color::BLACK),
    ]);
    let split = El::rich_certified(MIXED, doc_cert).dir_by_paragraph();
    let p0 = split.children[0].text.as_deref().unwrap();
    let p1 = split.children[1].text.as_deref().unwrap();
    assert!(p0.spans.proof().is_paint_only_and_disjoint() && p0.spans.len() == 2);
    assert!(p1.spans.proof().is_paint_only_and_disjoint());
    assert_eq!(p1.spans.as_slice(), [Span::new(0, 4).color(Color::BLACK)].as_slice());
}

#[test]
fn inside_one_paragraph_matches_linear_scan() {
    let cases: [&[(usize, usize)]; 4] = [&[], &[(0, 0)], &[(0, 4), (5, 5), (7, 10)], &[(2, 5), (6, 8)]];
    for paras in cases {
        for s in 0..=12u32 {
            for e in 0..=12u32 {
                let want = paras.iter().any(|&(a, b)| a <= s as usize && e as usize <= b);
                assert_eq!(inside_one_paragraph(paras, s, e), want, "paras={paras:?} {s}..{e}");
            }
        }
    }
    assert!(text(MIXED).conceal([11..12]).dir_by_paragraph().children.is_empty());
}

#[test]
fn cursor_and_split_match_linear_on_overlapping_unsorted_and_carets() {
    let paras: [(u32, u32); 3] = [(0, 5), (6, 16), (17, 22)];
    let lists: [&[(u32, u32)]; 4] = [
        &[(0, 2), (2, 5), (6, 10), (17, 22)],
        &[(0, 25), (3, 8), (6, 6), (18, 20)],
        &[(18, 22), (0, 5), (8, 12)],
        &[(9, 4), (0, 5)],
    ];
    for items in lists {
        let mut cur = RangeCursor::new(items, |&(s, e)| (s, e));
        for &(a, b) in &paras {
            let got: Vec<(u32, u32)> = cur
                .window(items, a, b, false, |&(s, e)| (s, e))
                .iter()
                .filter_map(|&(s, e)| clip_range_u32(s, e, a, b))
                .collect();
            let want: Vec<(u32, u32)> = items.iter().filter_map(|&(s, e)| clip_range_u32(s, e, a, b)).collect();
            assert_eq!(got, want, "items={items:?} {a}..{b}");
        }
    }

    let split = text(MIXED3)
        .link(Link::new(17..22, "tail"))
        .link(Link::new(0..22, "whole"))
        .link(Link::new(1..4, "head"))
        .strike(0, 22, None)
        .strike(6, 10, Some(Color::BLACK))
        .text_highlight(TextHighlight::caret(0, Color::BLACK))
        .text_highlight(TextHighlight::caret(5, Color::BLACK))
        .text_highlight(TextHighlight::new(6..16, Color::WHITE))
        .text_highlight(TextHighlight::caret(99, Color::BLACK))
        .dir_by_paragraph();
    assert_eq!(split.children.len(), 3);
    let p0 = split.children[0].text.as_deref().unwrap();
    let p1 = split.children[1].text.as_deref().unwrap();
    let p2 = split.children[2].text.as_deref().unwrap();
    let p0_links: Vec<_> = p0.cold.links.iter().map(|l| (l.id.as_str(), l.start, l.end)).collect();
    let p2_links: Vec<_> = p2.cold.links.iter().map(|l| (l.id.as_str(), l.start, l.end)).collect();
    assert_eq!(p0_links, [("whole", 0, 5), ("head", 1, 4)]);
    assert_eq!(p2_links, [("tail", 0, 5), ("whole", 0, 5)]);
    assert_eq!(p1.cold.strikes, [(0, 10, None), (0, 4, Some(Color::BLACK))]);
    let p0_hl: Vec<_> = p0.cold.highlights.iter().map(|h| (h.start, h.end, h.is_caret())).collect();
    let p1_hl: Vec<_> = p1.cold.highlights.iter().map(|h| (h.start, h.end, h.is_caret())).collect();
    let p2_hl: Vec<_> = p2.cold.highlights.iter().map(|h| (h.start, h.end, h.is_caret())).collect();
    assert_eq!(p0_hl, [(0, 0, true), (5, 5, true)]);
    assert_eq!(p1_hl, [(0, 10, false)]);
    assert_eq!(p2_hl, [(5, 5, true)]);
}

#[test]
fn dir_by_paragraph_shares_empty_cold_tiers_across_untouched_paragraphs() {
    let rare_only = text(MIXED4).selection_color(Color::BLACK).link(Link::new(0..5, "first")).dir_by_paragraph();
    let r1 = rare_only.children[1].text.as_deref().unwrap();
    let r2 = rare_only.children[2].text.as_deref().unwrap();
    let r3 = rare_only.children[3].text.as_deref().unwrap();
    assert!(r1.cold.rare.is_empty() && r2.cold.rare.is_empty() && r3.cold.rare.is_empty());
    assert!(Cold::ptr_eq(&r1.cold, &r2.cold) && Cold::ptr_eq(&r1.cold, &r3.cold));
    assert_eq!(r2.cold.selection, Color::BLACK);

    let with_cb = text(MIXED4).link(Link::new(0..5, "first")).on_link(|_: &mut (), _, _| {}).dir_by_paragraph();
    let b1 = with_cb.children[1].text.as_deref().unwrap();
    let b2 = with_cb.children[2].text.as_deref().unwrap();
    assert!(b1.cold.on_link.is_some() && b1.cold.links.is_empty());
    assert!(Cold::ptr_eq(&b1.cold, &b2.cold) && Cold::ptr_eq(&b1.cold.rare, &b2.cold.rare));

    let with_extra = text(MIXED4).strike(0, 5, None).on_link_hover(|_: &mut (), _, _, _| {}).dir_by_paragraph();
    let e0 = with_extra.children[0].text.as_deref().unwrap();
    let e1 = with_extra.children[1].text.as_deref().unwrap();
    let e2 = with_extra.children[2].text.as_deref().unwrap();
    assert_eq!(e0.cold.strikes, [(0, 5, None)]);
    assert!(e1.cold.strikes.is_empty() && e1.cold.on_link_hover.is_some());
    assert!(Cold::ptr_eq(&e1.cold, &e2.cold) && Cold::ptr_eq(&e1.cold.rare, &e2.cold.rare));
    assert!(Cold::ptr_eq(&e1.cold.rare.extra, &e2.cold.rare.extra));
}
