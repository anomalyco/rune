use std::rc::Rc;

use rune::text::reset_span_proof_stats;
use rune::{Color, ColorSpan, SharedSpans};

use super::{
    MAX_LINE_HL_CAP, MAX_MID_COLOR_CAP, SpliceBuf, collect_range_spans, splice_session_lines,
};
use crate::syntax::{Highlight, Syntax, SyntaxSession, SyntaxTheme};

#[test]
fn splice_buf_reuses_scratch_and_drop_doc_color_preserves_it() {
    let theme = SyntaxTheme::neutral(true);
    let src = "let alpha = 1;\nlet beta = 2;\n";
    let mut session = SyntaxSession::new(Some("rust"), src);
    session.flush();
    let (mut spans, _) = collect_range_spans(&mut session, 0..2, 0, false, &theme);
    let mut buf = SpliceBuf::default();
    assert_eq!(buf.capacity_bytes(), 0);

    // First in-place splice warms `mid_color` and `line_hl` without populating `doc_color`.
    let pos = src.find("alpha").unwrap();
    session.apply_byte_edit(pos..pos + 5, "alphab").unwrap();
    session.flush();
    let out1 = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 1, src.len(), &theme);
    assert!(out1.mutated_in_place);
    assert!(!out1.keep_buf);
    spans = out1.spans;

    let mid_ptr = buf.mid_color.as_ptr().addr();
    let mid_cap = buf.mid_color.capacity();
    let hl_ptr = buf.line_hl.as_ptr().addr();
    let hl_cap = buf.line_hl.capacity();
    assert!(mid_cap > 0 && hl_cap > 0);
    assert!(buf.mid_color.is_empty() && buf.line_hl.is_empty());
    assert_eq!(buf.doc_color.capacity(), 0);
    assert_eq!(
        buf.capacity_bytes(),
        mid_cap * size_of::<ColorSpan>() + hl_cap * size_of::<Highlight>(),
    );

    // `!keep_buf` commits drop only `doc_color`; follow-up in-place splice reuses scratch.
    buf.drop_doc_color();
    session.apply_byte_edit(pos..pos + 6, "alphabc").unwrap();
    session.flush();
    let out2 =
        splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 1, src.len() + 1, &theme);
    assert!(out2.mutated_in_place);
    assert!(!out2.keep_buf);
    assert_eq!(buf.mid_color.as_ptr().addr(), mid_ptr);
    assert_eq!(buf.mid_color.capacity(), mid_cap);
    assert_eq!(buf.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(buf.line_hl.capacity(), hl_cap);
    spans = out2.spans;

    // Holding a clone forces the CoW `doc_color` path; `drop_doc_color` releases only `doc_color`.
    let held = spans.clone();
    session.apply_byte_edit(pos..pos + 7, "alphabcd").unwrap();
    session.flush();
    let out3 =
        splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 1, src.len() + 2, &theme);
    assert!(!out3.mutated_in_place);
    assert!(out3.keep_buf);
    assert!(!out3.spans.ptr_eq(&held));
    let doc_cap = buf.doc_color.capacity();
    assert!(doc_cap > 0);
    assert_eq!(buf.mid_color.as_ptr().addr(), mid_ptr);
    assert_eq!(buf.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(
        buf.capacity_bytes(),
        (doc_cap + mid_cap) * size_of::<ColorSpan>() + hl_cap * size_of::<Highlight>(),
    );

    buf.drop_doc_color();
    assert_eq!(buf.doc_color.capacity(), 0);
    assert_eq!(buf.mid_color.as_ptr().addr(), mid_ptr);
    assert_eq!(buf.mid_color.capacity(), mid_cap);
    assert_eq!(buf.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(buf.line_hl.capacity(), hl_cap);
    assert_eq!(
        buf.capacity_bytes(),
        mid_cap * size_of::<ColorSpan>() + hl_cap * size_of::<Highlight>(),
    );

    buf.clear_and_shrink();
    assert_eq!(buf.doc_color.capacity(), 0);
    assert_eq!(buf.mid_color.capacity(), 0);
    assert_eq!(buf.line_hl.capacity(), 0);
    assert_eq!(buf.capacity_bytes(), 0);
}

#[test]
fn splice_buf_caps_scratch_with_hysteresis_and_accounts_bytes() {
    let theme = SyntaxTheme::neutral(true);
    let src = "let x = 1;\n";
    let mut session = SyntaxSession::new(Some("rust"), src);
    session.flush();
    let (mut spans, _) = collect_range_spans(&mut session, 0..1, 0, false, &theme);

    // Oversized scratch shrinks to 512 / 256 after a splice (even on the unchanged early return).
    let mut buf = SpliceBuf::default();
    buf.doc_color.reserve_exact(17);
    buf.mid_color.reserve_exact(MAX_MID_COLOR_CAP + 300);
    buf.line_hl.reserve_exact(MAX_LINE_HL_CAP + 200);
    assert_eq!(
        buf.capacity_bytes(),
        (buf.doc_color.capacity() + buf.mid_color.capacity()) * size_of::<ColorSpan>()
            + buf.line_hl.capacity() * size_of::<Highlight>(),
    );
    let out = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 0, src.len(), &theme);
    spans = out.spans;
    assert_eq!(buf.mid_color.capacity(), MAX_MID_COLOR_CAP);
    assert_eq!(buf.line_hl.capacity(), MAX_LINE_HL_CAP);
    assert!(buf.mid_color.is_empty() && buf.line_hl.is_empty());
    assert_eq!(
        buf.capacity_bytes(),
        (buf.doc_color.capacity() + MAX_MID_COLOR_CAP) * size_of::<ColorSpan>()
            + MAX_LINE_HL_CAP * size_of::<Highlight>(),
    );

    // Scratch already at or below the cap stays allocated without shrinking.
    let mut small = SpliceBuf::default();
    small.mid_color.reserve_exact(64);
    small.line_hl.reserve_exact(32);
    let mid_ptr = small.mid_color.as_ptr().addr();
    let hl_ptr = small.line_hl.as_ptr().addr();
    let _ = splice_session_lines(&mut session, &mut spans, &mut small, 0..1, 0, 0, src.len(), &theme);
    assert_eq!(small.mid_color.as_ptr().addr(), mid_ptr);
    assert_eq!(small.mid_color.capacity(), 64);
    assert_eq!(small.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(small.line_hl.capacity(), 32);

    small.clear_and_shrink();
    assert_eq!(small.capacity_bytes(), 0);
}

#[test]
fn splice_buf_reuses_and_caps_line_hl_for_weighted_theme() {
    let theme = SyntaxTheme::neutral(true).with_weight(Syntax::Keyword, 700.0);
    let src = "let alpha = 1;\n";
    let mut session = SyntaxSession::new(Some("rust"), src);
    session.flush();
    let (mut spans, _) = collect_range_spans(&mut session, 0..1, 0, false, &theme);

    let mut buf = SpliceBuf::default();
    buf.line_hl.reserve_exact(MAX_LINE_HL_CAP + 64);
    let out1 = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 0, src.len(), &theme);
    spans = out1.spans;
    assert_eq!(buf.line_hl.capacity(), MAX_LINE_HL_CAP);
    assert!(buf.line_hl.is_empty());
    let hl_ptr = buf.line_hl.as_ptr().addr();

    let pos = src.find("alpha").unwrap();
    session.apply_byte_edit(pos..pos + 5, "alphab").unwrap();
    session.flush();
    let out2 = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 1, src.len(), &theme);
    assert!(out2.mutated_in_place);
    assert!(!out2.keep_buf);
    buf.drop_doc_color();
    assert_eq!(buf.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(buf.line_hl.capacity(), MAX_LINE_HL_CAP);
    assert_eq!(buf.mid_color.capacity(), 0);

    buf.clear_and_shrink();
    assert_eq!(buf.capacity_bytes(), 0);
}

#[test]
fn color_shared_vec_in_place_append_cow_and_proof_rejection() {
    let c1 = Color::WHITE;
    let c2 = Color::BLACK;
    let base = vec![ColorSpan::new(0, 3, c1), ColorSpan::new(4, 7, c2)];
    let as_slice_shared = SharedSpans::from_color_shared(Rc::from(base.as_slice()));
    let mut spans = SharedSpans::from_color_vec(base);
    assert!(spans.is_color_shared());
    assert!(spans.as_color_shared().is_none());
    assert!(spans.proof().is_paint_only_and_disjoint());
    assert_eq!(spans, as_slice_shared);
    assert_eq!(as_slice_shared, spans);
    assert_eq!(spans.color_at(1), Some(c1));
    assert_eq!(spans.color_at(3), None);
    assert_eq!(spans.color_at(5), Some(c2));

    let ptr = Rc::as_ptr(spans.as_color_shared_vec().expect("ColorSharedVec")) as usize;
    reset_span_proof_stats();
    assert!(spans.append_color_slice(&[ColorSpan::new(8, 12, c1)]));
    assert_eq!(reset_span_proof_stats().classified, 1, "append must verify only delta");
    assert_eq!(Rc::as_ptr(spans.as_color_shared_vec().unwrap()) as usize, ptr);
    assert_eq!(spans.len(), 3);

    // Reject empty, inverted, overlapping, unsorted, and boundary-overlapping deltas without mutating.
    let before = spans.as_color_spans().unwrap().to_vec();
    for bad in [
        &[ColorSpan::new(15, 15, c1)][..],
        &[ColorSpan::new(16, 15, c1)][..],
        &[ColorSpan::new(13, 16, c1), ColorSpan::new(15, 18, c2)][..],
        &[ColorSpan::new(20, 22, c1), ColorSpan::new(14, 16, c2)][..],
        &[ColorSpan::new(11, 14, c1)][..],
    ] {
        assert!(!spans.append_color_slice(bad), "invalid delta must be rejected: {bad:?}");
        assert_eq!(spans.as_color_spans().unwrap(), before.as_slice());
        assert_eq!(Rc::as_ptr(spans.as_color_shared_vec().unwrap()) as usize, ptr);
    }

    assert!(spans.try_splice_color_in_place(0..10, &[], 0).is_err());
    #[allow(clippy::reversed_empty_ranges)]
    assert!(spans.try_splice_color_in_place(2..1, &[], 0).is_err());
    assert!(spans.try_splice_color_in_place(1..2, &[ColorSpan::new(2, 6, c1)], 0).is_err());
    assert!(spans.try_splice_color_in_place(0..1, &[ColorSpan::new(0, 5, c1)], 0).is_err());
    assert!(spans.try_splice_color_in_place(1..2, &[], -6).is_err());
    assert!(spans.try_splice_color_in_place(0..0, &[], -1).is_err());
    assert_eq!(spans.as_color_spans().unwrap(), before.as_slice());

    // Shared owner forces CoW on append and returns Ok(false) on in-place splice.
    let held = spans.clone();
    assert_eq!(spans.try_splice_color_in_place(0..1, &[], 0), Ok(false));
    assert!(spans.append_color_slice(&[ColorSpan::new(13, 15, c2)]));
    assert!(!spans.ptr_eq(&held));
    assert_eq!(held.as_color_spans().unwrap(), before.as_slice());
    assert_eq!(spans.len(), 4);

    assert_eq!(spans.try_splice_color_in_place(0..4, &[], 0), Ok(true));
    assert!(spans.is_empty());

    // Legacy ColorShared mutated via braced-pattern access must fail closed on promotion.
    let mut tampered = SharedSpans::from_color_shared(Rc::from([
        ColorSpan::new(0, 3, c1),
        ColorSpan::new(4, 7, c2),
        ColorSpan::new(8, 11, c1),
    ]));
    if let SharedSpans::ColorShared { 0: rc, .. } = &mut tampered {
        *rc = Rc::from([ColorSpan::new(0, 6, c1), ColorSpan::new(2, 8, c2), ColorSpan::new(10, 12, c1)]);
    }
    assert!(!tampered.append_color_slice(&[ColorSpan::new(14, 16, c1)]));
    assert!(!tampered.truncate_color(2));
    assert!(tampered.as_color_shared_vec().is_none());
    assert_eq!(tampered.len(), 3);
    assert!(tampered.truncate_color(0) && tampered.is_empty());
}

#[test]
fn splice_session_lines_grows_and_shrinks_color_shared_vec_in_place() {
    let theme = SyntaxTheme::neutral(true);
    let src = "let a = 1;\nlet b = 2;\n";
    let mut session = SyntaxSession::new(Some("rust"), src);
    session.flush();
    let (mut spans, _) = collect_range_spans(&mut session, 0..2, 0, false, &theme);
    let rc_ptr = Rc::as_ptr(spans.as_color_shared_vec().expect("ColorSharedVec")) as usize;
    let orig_len = spans.len();
    let mut buf = SpliceBuf::default();

    let grown_line = "let a = foo(1, 2)";
    session.apply_byte_edit(0..9, grown_line).unwrap();
    session.flush();
    let delta = grown_line.len() as isize - 9;
    let out_grow = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, delta, src.len(), &theme);
    assert!(out_grow.mutated_in_place);
    assert!(!out_grow.keep_buf);
    assert!(out_grow.spans.len() > orig_len);
    assert_eq!(Rc::as_ptr(out_grow.spans.as_color_shared_vec().unwrap()) as usize, rc_ptr);
    let grown_src = "let a = foo(1, 2);\nlet b = 2;\n";
    let mut fresh_grow = SyntaxSession::new(Some("rust"), grown_src);
    fresh_grow.flush();
    let (want_grow, _) = collect_range_spans(&mut fresh_grow, 0..2, 0, false, &theme);
    assert_eq!(out_grow.spans.as_color_spans().unwrap(), want_grow.as_color_spans().unwrap());

    spans = out_grow.spans;
    session.apply_byte_edit(0..grown_line.len(), "let a = 1").unwrap();
    session.flush();
    let out_shrink = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, -delta, grown_src.len(), &theme);
    assert!(out_shrink.mutated_in_place);
    assert!(!out_shrink.keep_buf);
    assert_eq!(out_shrink.spans.len(), orig_len);
    assert_eq!(Rc::as_ptr(out_shrink.spans.as_color_shared_vec().unwrap()) as usize, rc_ptr);
    let mut fresh_orig = SyntaxSession::new(Some("rust"), src);
    fresh_orig.flush();
    let (want_orig, _) = collect_range_spans(&mut fresh_orig, 0..2, 0, false, &theme);
    assert_eq!(out_shrink.spans.as_color_spans().unwrap(), want_orig.as_color_spans().unwrap());
}
