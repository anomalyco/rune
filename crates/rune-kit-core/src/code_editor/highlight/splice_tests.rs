use rune::ColorSpan;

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
