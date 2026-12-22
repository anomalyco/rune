use std::rc::Rc;

use rune::text::reset_span_proof_stats;
use rune::{Color, ColorSpan, SharedSpans, Span, TextEdit};

use super::super::session_cache::{
    editor_syntax_cache_stats, editor_syntax_splice_buf_bytes, resolve_editor_spans, rest_editor_syntax_cache,
    trim_editor_syntax_cache,
};
use super::{
    MAX_LINE_HL_CAP, MAX_MID_COLOR_CAP, SpliceBuf, collect_range_spans, line_byte_offset_in_str, splice_session_lines,
};
use crate::syntax::{Highlight, SYNTAX_GAUGE, Syntax, SyntaxSession, SyntaxTheme};

#[test]
fn splice_buf_reuses_scratch_across_in_place_and_cow() {
    let theme = SyntaxTheme::neutral(true);
    let src = "let alpha = 1;\nlet beta = 2;\n";
    let mut session = SyntaxSession::new(Some("rust"), src);
    session.flush();
    let (mut spans, _) = collect_range_spans(&mut session, &mut SpliceBuf::default(), 0..2, 0, false, &theme);
    let mut buf = SpliceBuf::default();
    assert_eq!(buf.capacity_bytes(), 0);

    // First in-place splice warms `mid_color` and `line_hl` scratch.
    let pos = src.find("alpha").unwrap();
    session.apply_byte_edit(pos..pos + 5, "alphab").unwrap();
    session.flush();
    let out1 = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 1, src.len(), &theme);
    assert!(out1.mutated_in_place);
    spans = out1.spans;

    let mid_ptr = buf.mid_color.as_ptr().addr();
    let mid_cap = buf.mid_color.capacity();
    let hl_ptr = buf.line_hl.as_ptr().addr();
    let hl_cap = buf.line_hl.capacity();
    assert!(mid_cap > 0 && hl_cap > 0);
    assert!(buf.mid_color.is_empty() && buf.line_hl.is_empty());
    assert_eq!(
        buf.capacity_bytes(),
        mid_cap * size_of::<ColorSpan>() + hl_cap * size_of::<Highlight>(),
    );

    // Follow-up in-place splice reuses scratch without reallocating.
    session.apply_byte_edit(pos..pos + 6, "alphabc").unwrap();
    session.flush();
    let out2 =
        splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 1, src.len() + 1, &theme);
    assert!(out2.mutated_in_place);
    assert_eq!(buf.mid_color.as_ptr().addr(), mid_ptr);
    assert_eq!(buf.mid_color.capacity(), mid_cap);
    assert_eq!(buf.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(buf.line_hl.capacity(), hl_cap);
    spans = out2.spans;

    // Holding a clone forces the single-pass CoW path without retaining a duplicate doc buffer.
    let held = spans.clone();
    session.apply_byte_edit(pos..pos + 7, "alphabcd").unwrap();
    session.flush();
    let out3 =
        splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 1, src.len() + 2, &theme);
    assert!(!out3.mutated_in_place);
    assert!(!out3.spans.ptr_eq(&held));
    assert_eq!(buf.mid_color.as_ptr().addr(), mid_ptr);
    assert_eq!(buf.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(
        buf.capacity_bytes(),
        mid_cap * size_of::<ColorSpan>() + hl_cap * size_of::<Highlight>(),
    );

    buf.clear_and_shrink();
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
    let (mut spans, _) = collect_range_spans(&mut session, &mut SpliceBuf::default(), 0..1, 0, false, &theme);

    // Oversized scratch shrinks to 512 / 256 after a splice (even on the unchanged early return).
    let mut buf = SpliceBuf::default();
    buf.mid_color.reserve_exact(MAX_MID_COLOR_CAP + 300);
    buf.line_hl.reserve_exact(MAX_LINE_HL_CAP + 200);
    assert_eq!(
        buf.capacity_bytes(),
        buf.mid_color.capacity() * size_of::<ColorSpan>() + buf.line_hl.capacity() * size_of::<Highlight>(),
    );
    let out = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, 0, src.len(), &theme);
    spans = out.spans;
    assert_eq!(buf.mid_color.capacity(), MAX_MID_COLOR_CAP);
    assert_eq!(buf.line_hl.capacity(), MAX_LINE_HL_CAP);
    assert!(buf.mid_color.is_empty() && buf.line_hl.is_empty());
    assert_eq!(
        buf.capacity_bytes(),
        MAX_MID_COLOR_CAP * size_of::<ColorSpan>() + MAX_LINE_HL_CAP * size_of::<Highlight>(),
    );

    // `collect_range_spans` also reuses and caps `line_hl`, and handles empty / past-EOF ranges.
    buf.line_hl.reserve_exact(MAX_LINE_HL_CAP + 32);
    let (collected, _) = collect_range_spans(&mut session, &mut buf, 0..1, 0, false, &theme);
    assert!(!collected.is_empty());
    assert_eq!(buf.line_hl.capacity(), MAX_LINE_HL_CAP);
    assert!(buf.line_hl.is_empty());
    assert_eq!(collect_range_spans(&mut session, &mut buf, 0..0, 7, false, &theme), (SharedSpans::EMPTY, 7));
    assert_eq!(collect_range_spans(&mut session, &mut buf, 99..105, 7, false, &theme), (SharedSpans::EMPTY, 7));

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
    let (mut spans, _) = collect_range_spans(&mut session, &mut SpliceBuf::default(), 0..1, 0, false, &theme);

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
    assert_eq!(buf.line_hl.as_ptr().addr(), hl_ptr);
    assert_eq!(buf.line_hl.capacity(), MAX_LINE_HL_CAP);
    assert_eq!(buf.mid_color.capacity(), 0);

    buf.clear_and_shrink();
    assert_eq!(buf.capacity_bytes(), 0);
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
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
    let (mut spans, _) = collect_range_spans(&mut session, &mut SpliceBuf::default(), 0..2, 0, false, &theme);
    let rc_ptr = Rc::as_ptr(spans.as_color_shared_vec().expect("ColorSharedVec")) as usize;
    let orig_len = spans.len();
    let mut buf = SpliceBuf::default();

    let grown_line = "let a = foo(1, 2)";
    session.apply_byte_edit(0..9, grown_line).unwrap();
    session.flush();
    let delta = grown_line.len() as isize - 9;
    let out_grow = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, delta, src.len(), &theme);
    assert!(out_grow.mutated_in_place);
    assert!(out_grow.spans.len() > orig_len);
    assert_eq!(Rc::as_ptr(out_grow.spans.as_color_shared_vec().unwrap()) as usize, rc_ptr);
    let grown_src = "let a = foo(1, 2);\nlet b = 2;\n";
    let mut fresh_grow = SyntaxSession::new(Some("rust"), grown_src);
    fresh_grow.flush();
    let (want_grow, _) = collect_range_spans(&mut fresh_grow, &mut SpliceBuf::default(), 0..2, 0, false, &theme);
    assert_eq!(out_grow.spans.as_color_spans().unwrap(), want_grow.as_color_spans().unwrap());

    spans = out_grow.spans;
    session.apply_byte_edit(0..grown_line.len(), "let a = 1").unwrap();
    session.flush();
    let out_shrink = splice_session_lines(&mut session, &mut spans, &mut buf, 0..1, 0, -delta, grown_src.len(), &theme);
    assert!(out_shrink.mutated_in_place);
    assert_eq!(out_shrink.spans.len(), orig_len);
    assert_eq!(Rc::as_ptr(out_shrink.spans.as_color_shared_vec().unwrap()) as usize, rc_ptr);
    let mut fresh_orig = SyntaxSession::new(Some("rust"), src);
    fresh_orig.flush();
    let (want_orig, _) = collect_range_spans(&mut fresh_orig, &mut SpliceBuf::default(), 0..2, 0, false, &theme);
    assert_eq!(out_shrink.spans.as_color_spans().unwrap(), want_orig.as_color_spans().unwrap());
}

struct CowHarness {
    theme: SyntaxTheme,
    cur: String,
    session: SyntaxSession,
    buf: SpliceBuf,
    spans: SharedSpans,
}

impl CowHarness {
    fn new(src: &str) -> Self {
        let theme = SyntaxTheme::neutral(true);
        let mut session = SyntaxSession::new(Some("rust"), src);
        session.flush();
        let mut buf = SpliceBuf::default();
        let lc = session.line_count();
        let (spans, _) = collect_range_spans(&mut session, &mut buf, 0..lc, 0, false, &theme);
        Self { theme, cur: src.to_string(), session, buf, spans }
    }

    fn apply(&mut self, label: &str, range: std::ops::Range<usize>, rep: &str, dirty: std::ops::Range<usize>, start_b: usize) {
        let held = self.spans.clone();
        let before = held.as_color_spans().unwrap().to_vec();
        let old_len = self.cur.len();
        let delta = rep.len() as isize - (range.end - range.start) as isize;
        self.cur.replace_range(range.clone(), rep);
        self.session.apply_byte_edit(range, rep).unwrap();
        self.session.flush();
        let out = splice_session_lines(
            &mut self.session,
            &mut self.spans,
            &mut self.buf,
            dirty,
            start_b,
            delta,
            old_len,
            &self.theme,
        );
        assert!(!out.mutated_in_place, "{label}: shared spans must take CoW path");
        assert!(!out.spans.ptr_eq(&held), "{label}: CoW must not alias held snapshot");
        assert_eq!(held.as_color_spans().unwrap(), before.as_slice(), "{label}: held snapshot must stay intact");
        let mut fresh = SyntaxSession::new(Some("rust"), &self.cur);
        fresh.flush();
        let lc = fresh.line_count();
        let (want, _) = collect_range_spans(&mut fresh, &mut SpliceBuf::default(), 0..lc, 0, false, &self.theme);
        assert_eq!(out.spans.as_color_spans().unwrap_or(&[]), want.as_color_spans().unwrap_or(&[]), "{label}: parity");
        self.spans = out.spans;
    }
}

#[test]
fn cow_splice_matches_fresh_collect_across_edges() {
    let mut h = CowHarness::new("let a = 1;\nlet b = 2;\nlet c = 3;");

    // Positive delta on interior line (prefix + middle + shifted suffix).
    let l1 = line_byte_offset_in_str(&h.cur, 1);
    h.apply("grow-mid", l1 + 8..l1 + 9, "foo(1, 2)", 1..2, l1);
    // Negative delta shrinking the same line.
    h.apply("shrink-mid", l1 + 8..l1 + 17, "9", 1..2, l1);
    // Zero delta turning a keyword statement into a comment line.
    h.apply("same-len", l1..l1 + 3, "// ", 1..2, l1);
    // Insert at document start.
    h.apply("insert-start", 0..0, "let head = 0;\n", 0..1, 0);
    // Insert at document end.
    let last_line = h.session.line_count() - 1;
    let last_start = line_byte_offset_in_str(&h.cur, last_line);
    let end = h.cur.len();
    h.apply("insert-end", end..end, "\nlet tail = 4;", last_line..last_line + 2, last_start);
    // Delete entire document -> SharedSpans::EMPTY.
    let all = h.cur.len();
    let lc = h.session.line_count();
    h.apply("delete-all", 0..all, "", 0..lc, 0);
    assert!(h.spans.is_empty());
}

#[test]
fn cow_splice_tracks_span_capacity_without_retaining_duplicate_buffer() {
    fn resolve_settled(edit: &TextEdit, theme: &SyntaxTheme) -> SharedSpans {
        for _ in 0..64 {
            let (spans, pending) = resolve_editor_spans(edit, "rust", theme, 0);
            if pending.is_none() {
                return spans;
            }
        }
        panic!("incremental highlighting did not settle");
    }

    std::thread::spawn(|| {
        rest_editor_syntax_cache();
        let theme = SyntaxTheme::neutral(true);
        let mut src = String::with_capacity(600 * 48);
        for i in 0..600 {
            src.push_str(&format!("fn item_{i}(x: usize) -> usize {{ x + {i} }}\n"));
        }

        let mut edit = TextEdit::new(&src);
        let held = resolve_settled(&edit, &theme);
        let held_rc = held.as_color_shared_vec().expect("ColorSharedVec");
        assert!(Rc::strong_count(held_rc) >= 2);

        let r = edit.line_range(0);
        edit.set_caret(r.start + 4);
        edit.insert("x");
        let spans_v1 = resolve_settled(&edit, &theme);
        assert!(!spans_v1.ptr_eq(&held));

        let (count, pool_bytes, meta_bytes, prev_count) = editor_syntax_cache_stats();
        let buf_bytes = editor_syntax_splice_buf_bytes();
        let cur_bytes = spans_v1.as_color_shared_vec().expect("ColorSharedVec").capacity() * size_of::<ColorSpan>();
        let prev_bytes = held_rc.capacity() * size_of::<ColorSpan>();
        let max_scratch = MAX_MID_COLOR_CAP * size_of::<ColorSpan>() + MAX_LINE_HL_CAP * size_of::<Highlight>();
        assert_eq!((count, prev_count), (1, 1));
        assert!(cur_bytes > max_scratch);
        assert!(buf_bytes <= max_scratch, "CoW splice must not retain a full-document buffer");
        assert!(buf_bytes < cur_bytes);
        assert!(meta_bytes >= cur_bytes + prev_bytes + buf_bytes);
        if procwatch::gauges_enabled() {
            assert!(SYNTAX_GAUGE.get() >= (pool_bytes + meta_bytes) as i64);
        }

        trim_editor_syntax_cache();
        let (count_t, _, meta_t, prev_t) = editor_syntax_cache_stats();
        assert_eq!((count_t, prev_t), (1, 0));
        assert_eq!(editor_syntax_splice_buf_bytes(), 0);
        assert_eq!(meta_bytes - meta_t, prev_bytes + buf_bytes);

        // Sparse documents preallocate 4 spans/line; `meta_gauge` must charge full `capacity()`
        // (not just `len()`) for both unweighted `ColorSharedVec` and weighted `SharedCertifiedVec`.
        let sparse_src = format!("let x = 1;\n{}", "\n".repeat(200));

        rest_editor_syntax_cache();
        let mut s_edit = TextEdit::new(&sparse_src);
        let sparse = resolve_settled(&s_edit, &theme);
        let s_rc = sparse.as_color_shared_vec().expect("ColorSharedVec");
        assert!(s_rc.capacity() > s_rc.len(), "sparse ColorSharedVec must retain spare capacity");
        let s_cap_bytes = s_rc.capacity() * size_of::<ColorSpan>();
        let (_, s_pool, s_meta, _) = editor_syntax_cache_stats();
        assert!(s_meta >= s_cap_bytes + editor_syntax_splice_buf_bytes());
        if procwatch::gauges_enabled() {
            assert!(SYNTAX_GAUGE.get() >= (s_pool + s_meta) as i64);
        }
        s_edit.set_selection(0, s_edit.text.len());
        s_edit.insert("");
        assert!(resolve_settled(&s_edit, &theme).is_empty());
        let (_, _, s_before, s_prev_before) = editor_syntax_cache_stats();
        assert_eq!(s_prev_before, 1);
        trim_editor_syntax_cache();
        let (s_count, _, s_after, s_prev_after) = editor_syntax_cache_stats();
        assert_eq!((s_count, s_prev_after), (1, 0));
        assert_eq!(s_before - s_after, s_cap_bytes);

        rest_editor_syntax_cache();
        let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Keyword, 700.0);
        let mut w_edit = TextEdit::new(&sparse_src);
        let w_sparse = resolve_settled(&w_edit, &weighted);
        let w_rc = w_sparse.as_certified_rc().expect("SharedCertifiedVec");
        assert!(w_rc.capacity() > w_rc.len(), "sparse SharedCertifiedVec must retain spare capacity");
        let w_cap_bytes = w_rc.capacity() * size_of::<Span>();
        let (_, w_pool, w_meta, _) = editor_syntax_cache_stats();
        assert!(w_meta >= w_cap_bytes + editor_syntax_splice_buf_bytes());
        if procwatch::gauges_enabled() {
            assert!(SYNTAX_GAUGE.get() >= (w_pool + w_meta) as i64);
        }
        w_edit.set_selection(0, w_edit.text.len());
        w_edit.insert("");
        assert!(resolve_settled(&w_edit, &weighted).is_empty());
        let (_, _, w_before, w_prev_before) = editor_syntax_cache_stats();
        assert_eq!(w_prev_before, 1);
        trim_editor_syntax_cache();
        let (w_count, _, w_after, w_prev_after) = editor_syntax_cache_stats();
        assert_eq!((w_count, w_prev_after), (1, 0));
        assert_eq!(w_before - w_after, w_cap_bytes);

        rest_editor_syntax_cache();
        assert_eq!(editor_syntax_cache_stats(), (0, 0, 0, 0));
        assert_eq!(editor_syntax_splice_buf_bytes(), 0);
    })
    .join()
    .unwrap();
}
