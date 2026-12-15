use super::*;
use crate::layout::cache::{Entry, LAYOUTS_GAUGE};

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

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

fn by_line_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_line: true,
        ..editor_input(content, spans, style)
    }
}

fn build_doc(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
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

fn settle(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if pl.waiting() {
        let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    }
    assert!(!pl.waiting(), "layout must be fully settled");
    assert!(pl.lazy.is_none(), "settled layout must release Lazy");
    pl
}

fn cold_settled_spec(spec: &TextInput<'_>, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let TextLayout::Paragraphs(pl) = ts.layout_text(spec, true, scale, max_w, Alignment::Start, None) else {
        panic!("expected cold ParagraphLayout");
    };
    settle(&mut ts, pl)
}

fn cold_settled(content: &str, style: TextStyle, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    cold_settled_spec(&editor_input(content, &[], style), scale, max_w)
}

fn relayout_owned(
    ts: &mut TextSystem,
    spec: &TextInput<'_>,
    scale: f32,
    max_w: Option<f32>,
    prev: Rc<ParagraphLayout>,
    label: &str,
) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = ts.layout_text_owned(
        spec,
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(prev)),
    ) else {
        panic!("{label}: expected ParagraphLayout");
    };
    pl
}

fn relayout_borrowed(
    ts: &mut TextSystem,
    spec: &TextInput<'_>,
    scale: f32,
    max_w: Option<f32>,
    prev: &Rc<ParagraphLayout>,
    label: &str,
) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = ts.layout_text(
        spec,
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(prev.clone())),
    ) else {
        panic!("{label}: expected ParagraphLayout");
    };
    pl
}

fn assert_o1_cost_exact(pl: &ParagraphLayout, label: &str) {
    assert!(!pl.waiting(), "{label}: expected settled layout");
    let _ = types::take_cache_cost_scans();
    let fast = pl.cache_cost_fast();
    assert_eq!(types::take_cache_cost_scans(), 0, "{label}: cache_cost_fast must stay O(1)");
    let exact = pl.cache_cost_parts_uncounted().0;
    assert_eq!(fast, exact, "{label}: cache_cost_fast must match exact uncounted scan");
    assert_eq!(
        pl.keyed.as_ref().expect("keyed").cost_units.get() as usize,
        exact,
        "{label}: Keyed::cost_units must equal exact cost"
    );
}

#[test]
fn settled_splice_large_doc_typing_paste_delete_undo_redo_zero_scans() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(520.0);
    // > 1,024 paragraphs exercises the real large-document path beyond debug_assert_eq! bounds.
    let (doc0, ranges) = build_doc(1_280, "\n", |i| format!("paragraph {i:04} settled cache cost payload"));

    let mut ts = local_text_system();
    let TextLayout::Paragraphs(pl0_raw) = ts.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected initial ParagraphLayout");
    };
    let mut pl = settle(&mut ts, pl0_raw);
    assert_eq!(pl.paragraphs.len(), 1_280);
    assert_o1_cost_exact(&pl, "initial-settled");

    // 1. Single-character typing in the middle of the settled document.
    let edit_at = ranges[640].0 + 14;
    let doc1 = splice_str(&doc0, edit_at, edit_at, "X");
    let _ = types::take_cache_cost_scans();
    pl = relayout_owned(&mut ts, &editor_input(&doc1, &[], style), scale, max_w, pl, "type-char");
    assert_eq!(types::take_cache_cost_scans(), 0, "type-char must not rescan settled paragraphs");
    assert_o1_cost_exact(&pl, "type-char");

    // 2. 16-newline (~2 KiB) multi-paragraph paste staying within the eager splice cap.
    let paste: String = (0..16)
        .map(|k| format!("pasted line {k:02} with ~128 bytes of settled splice cache cost verification content payload alpha beta gamma delta epsilon zeta eta\n"))
        .collect();
    assert!(paste.len() >= 1_900 && paste.bytes().filter(|&b| b == b'\n').count() == 16);
    let doc2 = splice_str(&doc1, edit_at + 1, edit_at + 1, &paste);
    let _ = types::take_cache_cost_scans();
    pl = relayout_owned(&mut ts, &editor_input(&doc2, &[], style), scale, max_w, pl, "paste-16-lines");
    assert_eq!(types::take_cache_cost_scans(), 0, "16-newline paste must not rescan settled paragraphs");
    assert_eq!(pl.paragraphs.len(), 1_280 + 16);
    assert_o1_cost_exact(&pl, "paste-16-lines");
    let cold2 = cold_settled(&doc2, style, scale, max_w);
    assert_eq!(pl.cache_cost_fast(), cold2.cache_cost(), "paste-16-lines cold parity");

    // 3. Multi-line deletion spanning part of the pasted region and original text.
    let del_end = edit_at + 1 + paste.len() / 2;
    let doc3 = splice_str(&doc2, edit_at, del_end, "");
    let _ = types::take_cache_cost_scans();
    pl = relayout_owned(&mut ts, &editor_input(&doc3, &[], style), scale, max_w, pl, "delete-span");
    assert_eq!(types::take_cache_cost_scans(), 0, "deletion must not rescan settled paragraphs");
    assert_o1_cost_exact(&pl, "delete-span");

    // 4. Undo -> doc2 -> doc1 -> doc0, then Redo -> doc1 -> doc2 -> doc3.
    for (step, target) in [
        ("undo-to-doc2", &doc2),
        ("undo-to-doc1", &doc1),
        ("undo-to-doc0", &doc0),
        ("redo-to-doc1", &doc1),
        ("redo-to-doc2", &doc2),
        ("redo-to-doc3", &doc3),
    ] {
        let _ = types::take_cache_cost_scans();
        pl = relayout_owned(&mut ts, &editor_input(target, &[], style), scale, max_w, pl, step);
        assert_eq!(types::take_cache_cost_scans(), 0, "{step} must not rescan settled paragraphs");
        assert_o1_cost_exact(&pl, step);
    }
    let cold3 = cold_settled(&doc3, style, scale, max_w);
    assert_eq!(pl.cache_cost_fast(), cold3.cache_cost(), "final redo cold parity");

    // 5. Borrowed relayout path also stays O(1) when editing unique paragraphs.
    let mut bts = local_text_system();
    let TextLayout::Paragraphs(b0_raw) = bts.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected borrowed ParagraphLayout");
    };
    let b0 = settle(&mut bts, b0_raw);
    let _ = types::take_cache_cost_scans();
    let b1 = relayout_borrowed(&mut bts, &editor_input(&doc1, &[], style), scale, max_w, &b0, "borrowed-type-1");
    assert_eq!(types::take_cache_cost_scans(), 0, "borrowed edit 1 must not rescan");
    assert_o1_cost_exact(&b1, "borrowed-type-1");
    let doc1b = splice_str(&doc1, edit_at + 1, edit_at + 1, "Y");
    let _ = types::take_cache_cost_scans();
    let b2 = relayout_borrowed(&mut bts, &editor_input(&doc1b, &[], style), scale, max_w, &b1, "borrowed-type-2");
    assert_eq!(types::take_cache_cost_scans(), 0, "borrowed edit 2 on freshly shaped row must not rescan");
    assert_o1_cost_exact(&b2, "borrowed-type-2");
}

#[test]
fn settled_splice_whole_doc_empty_old_mid_and_crlf_lf_zero_scans() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(480.0);

    // (a) Whole-doc replacements (`head_len == 0 && tail_count == 0`), including 1-para shrink
    // where `prev_cost < old_charge` (no -32 underflow). Use `by_line: true` so single-line
    // inputs stay on `TextLayout::Paragraphs` instead of taking the `TextLayout::Single` fast path.
    let mut ts = local_text_system();
    let d0 = "alpha beta gamma";
    let TextLayout::Paragraphs(mut pl) = ts.layout_text(&by_line_input(d0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    pl = settle(&mut ts, pl);
    for (label, next_doc) in [
        ("whole-doc-1-to-1-shrink", "x"),
        ("whole-doc-1-to-3", "one\ntwo\nthree"),
        ("whole-doc-3-to-1", "single replacement paragraph"),
    ] {
        let spec = by_line_input(next_doc, &[], style);
        let _ = types::take_cache_cost_scans();
        pl = relayout_owned(&mut ts, &spec, scale, max_w, pl, label);
        assert_eq!(types::take_cache_cost_scans(), 0, "{label} must stay O(1)");
        assert_o1_cost_exact(&pl, label);
        assert_eq!(pl.cache_cost_fast(), cold_settled_spec(&spec, scale, max_w).cache_cost(), "{label} cold parity");
    }

    // (b) Empty `old_mid` newline insertion (`head_len == tail_start`, `old_mid_shaped_count == 0`).
    for (name, sep) in [("lf", "\n"), ("crlf", "\r\n")] {
        let mut ts_m = local_text_system();
        let (base, ranges) = build_doc(6, sep, |i| format!("boundary row {i}"));
        let TextLayout::Paragraphs(p0_raw) = ts_m.layout_text(&editor_input(&base, &[], style), true, scale, max_w, Alignment::Start, None) else {
            panic!("{name}: expected ParagraphLayout");
        };
        let p0 = settle(&mut ts_m, p0_raw);
        let before_ptr = Rc::as_ptr(&p0.paragraphs[2].layout);
        let after_ptr = Rc::as_ptr(&p0.paragraphs[3].layout);
        let inserted = splice_str(&base, ranges[3].0, ranges[3].0, &format!("fresh middle row{sep}"));
        let _ = types::take_cache_cost_scans();
        let p1 = relayout_owned(&mut ts_m, &editor_input(&inserted, &[], style), scale, max_w, p0, name);
        assert_eq!(types::take_cache_cost_scans(), 0, "{name} empty old_mid insertion must stay O(1)");
        assert_eq!(p1.paragraphs.len(), 7);
        assert_eq!(Rc::as_ptr(&p1.paragraphs[2].layout), before_ptr, "{name}: head paragraph must be kept");
        assert_eq!(Rc::as_ptr(&p1.paragraphs[4].layout), after_ptr, "{name}: tail paragraph must be kept");
        assert_o1_cost_exact(&p1, name);
        assert_eq!(p1.cache_cost_fast(), cold_settled(&inserted, style, scale, max_w).cache_cost(), "{name} cold parity");
    }

    // (c) Large CRLF settled document (> 1,024 paragraphs): typing, split, and delete stay O(1).
    let mut ts_crlf = local_text_system();
    let (crlf0, crlf_ranges) = build_doc(1_100, "\r\n", |i| format!("crlf line {i:04} payload"));
    let TextLayout::Paragraphs(c0_raw) = ts_crlf.layout_text(&editor_input(&crlf0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected CRLF ParagraphLayout");
    };
    let mut cpl = settle(&mut ts_crlf, c0_raw);
    let pos = crlf_ranges[550].0 + 10;
    let crlf1 = splice_str(&crlf0, pos, pos, "A\r\nsecond crlf line ");
    let _ = types::take_cache_cost_scans();
    cpl = relayout_owned(&mut ts_crlf, &editor_input(&crlf1, &[], style), scale, max_w, cpl, "crlf-split");
    assert_eq!(types::take_cache_cost_scans(), 0, "crlf-split must stay O(1)");
    assert_o1_cost_exact(&cpl, "crlf-split");
    let crlf2 = splice_str(&crlf1, pos, pos + "A\r\nsecond crlf line ".len(), "");
    let _ = types::take_cache_cost_scans();
    cpl = relayout_owned(&mut ts_crlf, &editor_input(&crlf2, &[], style), scale, max_w, cpl, "crlf-delete");
    assert_eq!(types::take_cache_cost_scans(), 0, "crlf-delete must stay O(1)");
    assert_o1_cost_exact(&cpl, "crlf-delete");
    assert_eq!(cpl.cache_cost_fast(), cold_settled(&crlf2, style, scale, max_w).cache_cost(), "crlf final cold parity");
}

#[test]
fn settled_splice_ime_preedit_and_commit_large_doc_zero_scans() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(480.0);
    let (doc0, ranges) = build_doc(1_100, "\n", |i| format!("ime settled row {i:04} content"));
    let edit_at = ranges[512].0 + 12;
    let doc_pre1 = splice_str(&doc0, edit_at, edit_at, "n");
    let doc_pre2 = splice_str(&doc0, edit_at, edit_at, "に");
    let doc_commit = splice_str(&doc0, edit_at, edit_at, "日");

    let model = 7_605_001_u64;
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let h_pre1 = keying::fx_hash_bytes(doc_pre1.as_bytes());
    let h_pre2 = keying::fx_hash_bytes(doc_pre2.as_bytes());
    let h_commit = keying::fx_hash_bytes(doc_commit.as_bytes());

    let mut ts = local_text_system();
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
    let TextLayout::Paragraphs(pl0_raw) = ts.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected IME initial ParagraphLayout");
    };
    let pl0 = settle(&mut ts, pl0_raw);

    let sk_pre1 = 0x7605_0001u64;
    ParagraphLayout::note_preedit_hint(doc_pre1.as_ptr().addr(), doc_pre1.len(), model, 1, h0, (h_pre1, edit_at as u32, 0, 1), None);
    ParagraphLayout::certify_edit_hint_shape(doc_pre1.as_ptr().addr(), doc_pre1.len(), h_pre1, sk_pre1);
    let mut spec_pre1 = editor_input(&doc_pre1, &[], style);
    spec_pre1.shape_key = Some(sk_pre1);
    let _ = types::take_cache_cost_scans();
    let pl_pre1 = relayout_owned(&mut ts, &spec_pre1, scale, max_w, pl0, "ime-pre1");
    assert_eq!(types::take_cache_cost_scans(), 0, "IME preedit start must stay O(1)");
    assert_o1_cost_exact(&pl_pre1, "ime-pre1");

    let sk_pre2 = 0x7605_0002u64;
    ParagraphLayout::note_preedit_hint(doc_pre2.as_ptr().addr(), doc_pre2.len(), model, 1, h0, (h_pre2, edit_at as u32, 0, "に".len() as u32), None);
    ParagraphLayout::certify_edit_hint_shape(doc_pre2.as_ptr().addr(), doc_pre2.len(), h_pre2, sk_pre2);
    let mut spec_pre2 = editor_input(&doc_pre2, &[], style);
    spec_pre2.shape_key = Some(sk_pre2);
    let _ = types::take_cache_cost_scans();
    let pl_pre2 = relayout_owned(&mut ts, &spec_pre2, scale, max_w, pl_pre1, "ime-pre2");
    assert_eq!(types::take_cache_cost_scans(), 0, "IME preedit update must stay O(1)");
    assert_o1_cost_exact(&pl_pre2, "ime-pre2");

    let commit_len = "日".len() as u32;
    ParagraphLayout::note_edit_hint(
        doc_commit.as_ptr().addr(),
        doc_commit.len(),
        model,
        2,
        h_commit,
        Some((1, 2, h0, h_commit, edit_at as u32, 0, commit_len)),
    );
    let _ = types::take_cache_cost_scans();
    let pl_commit = relayout_owned(&mut ts, &editor_input(&doc_commit, &[], style), scale, max_w, pl_pre2, "ime-commit");
    assert_eq!(types::take_cache_cost_scans(), 0, "IME commit must stay O(1)");
    assert_o1_cost_exact(&pl_commit, "ime-commit");
    assert_eq!(pl_commit.cache_cost_fast(), cold_settled(&doc_commit, style, scale, max_w).cache_cost(), "IME commit cold parity");
}

#[test]
fn waiting_to_settled_splice_transition_seeds_cost_units_in_o1() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(520.0);
    let (doc0, ranges) = build_doc(60, "\n", |i| format!("waiting transition line {i:02} alpha"));

    let mut ts = local_text_system();
    let TextLayout::Paragraphs(mut pl) = ts.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected waiting ParagraphLayout");
    };
    assert!(pl.waiting(), "60-line doc must start waiting");
    let lh = pl.waiting_ascii().expect("ascii metrics").height;
    // Shape lines 4..=34, leaving only line 35 as a single-line waiting paragraph.
    let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (4.0 * lh, 34.25 * lh), 0.0);
    let waiting_indices: Vec<usize> = pl.paragraphs.iter().enumerate().filter(|(_, p)| !p.is_shaped()).map(|(i, _)| i).collect();
    assert_eq!(waiting_indices.len(), 1, "expected exactly one remaining waiting paragraph");
    let w_idx = waiting_indices[0];
    assert_eq!(pl.paragraphs[w_idx].lines, 1, "remaining waiting paragraph must be single-line");
    let w_end = pl.paragraphs[w_idx].end_byte();

    let doc1 = splice_str(&doc0, w_end, w_end, " settled");
    let _ = types::take_cache_cost_scans();
    let pl1 = relayout_owned(&mut ts, &editor_input(&doc1, &[], style), scale, max_w, pl, "waiting-to-settled");
    assert_eq!(types::take_cache_cost_scans(), 0, "waiting->settled splice must stay O(1)");
    assert_o1_cost_exact(&pl1, "waiting-to-settled");
    assert_eq!(pl1.cache_cost_fast(), cold_settled(&doc1, style, scale, max_w).cache_cost(), "waiting->settled cold parity");

    let doc2 = splice_str(&doc1, ranges[10].0 + 4, ranges[10].0 + 4, "Z");
    let _ = types::take_cache_cost_scans();
    let pl2 = relayout_owned(&mut ts, &editor_input(&doc2, &[], style), scale, max_w, pl1, "post-transition-settled");
    assert_eq!(types::take_cache_cost_scans(), 0, "follow-up settled splice must stay O(1)");
    assert_o1_cost_exact(&pl2, "post-transition-settled");
}

#[test]
fn try_settled_splice_cache_cost_edge_cases() {
    // Rejects unseeded (0), saturated (u32::MAX), empty new_mid (0), underflow/zero, and overflow.
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(0, 10, 10, 5, 1, 6, 1), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(u32::MAX, 10, 10, 5, 1, 6, 1), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(500, 10, 9, 5, 1, 0, 0), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(u32::MAX - 4, 10, 10, 0, 1, 10, 1), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(10, 1, 1, 100, 1, 1, 1), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(500, usize::MAX, 10, 5, 1, 6, 1), None);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(500, 10, usize::MAX, 5, 1, 6, 1), None);
    // Saturates >= u32::MAX on 32-bit (56 B Paragraph) and overflows u64::checked_mul on 64-bit.
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(600_000_000, 10, usize::MAX, 5, 1, 6, 1), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(500, 10, 10, usize::MAX, 1, 6, 1), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(500, 10, 10, 5, 1, usize::MAX, 1), None);
    assert_eq!(ParagraphLayout::try_settled_splice_cache_cost(500, 10, 10, 5, 1, 6, usize::MAX), None);

    // Whole-doc 1-paragraph shrink where `prev_cost < old_charge` (-32 cancellation in u64).
    let prev_1 = ParagraphLayout::cache_cost_from_stats(1, 3, 1);
    let want_1 = ParagraphLayout::cache_cost_from_stats(1, 1, 1);
    assert_eq!(
        ParagraphLayout::try_settled_splice_cache_cost(prev_1 as u32, 1, 1, 3, 1, 1, 1),
        Some(want_1),
    );

    // Empty `old_mid` insertion (`old_mid_bytes = 0, old_mid_count = 0`).
    let prev_10 = ParagraphLayout::cache_cost_from_stats(10, 100, 10);
    let want_11 = ParagraphLayout::cache_cost_from_stats(11, 112, 11);
    assert_eq!(
        ParagraphLayout::try_settled_splice_cache_cost(prev_10 as u32, 10, 11, 0, 0, 12, 1),
        Some(want_11),
    );

    // Metadata rounding parity across paragraph counts (covers 56 B on 32-bit and 64 B on 64-bit).
    let para_sz = size_of::<Paragraph>();
    assert!(para_sz == 56 || para_sz == 64, "unexpected Paragraph size {para_sz}");
    for old_n in 1usize..=20 {
        let total_old_bytes = old_n * 17;
        let prev_cost = ParagraphLayout::cache_cost_from_stats(old_n, total_old_bytes, old_n);
        assert_eq!(prev_cost, total_old_bytes + (old_n - 1) * 32 + (old_n * para_sz).div_ceil(64));
        for old_c in 0..=old_n.min(4) {
            let old_b = old_c * 17;
            for new_c in 1usize..=5 {
                let new_n = old_n - old_c + new_c;
                let new_b = new_c * 23;
                let want = ParagraphLayout::cache_cost_from_stats(new_n, total_old_bytes - old_b + new_b, new_n);
                assert_eq!(
                    ParagraphLayout::try_settled_splice_cache_cost(prev_cost as u32, old_n, new_n, old_b, old_c, new_b, new_c),
                    Some(want),
                    "metadata rounding mismatch for old_n={old_n} old_c={old_c} new_c={new_c}",
                );
            }
        }
    }
}

#[test]
fn settled_splice_fallback_soundness_blanks_shared_cow_fractional_and_slru_gauge() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(480.0);

    // (a) Blank lines in `old_mid` and newly inserted blank lines fall back safely and stay exact.
    let mut ts_blank = local_text_system();
    let bdoc0 = "first\n\nthird\n\nfifth";
    let TextLayout::Paragraphs(bpl0) = ts_blank.layout_text(&editor_input(bdoc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected blank ParagraphLayout");
    };
    let mut bpl = settle(&mut ts_blank, bpl0);
    for (label, next_doc) in [
        ("fill-blank", "first\nfilled\nthird\n\nfifth"),
        ("clear-to-blank", "first\n\nthird\n\nfifth"),
        ("insert-double-blank", "first\n\n\n\nthird\n\nfifth"),
    ] {
        bpl = relayout_owned(&mut ts_blank, &editor_input(next_doc, &[], style), scale, max_w, bpl, label);
        assert_o1_cost_exact(&bpl, label);
        assert_eq!(bpl.cache_cost_fast(), cold_settled(next_doc, style, scale, max_w).cache_cost(), "{label} cold parity");
    }

    // (b) Repeated shared non-blank lines (`Rc::strong_count(&old_p.layout) > 1`) fall back safely.
    let mut ts_rep = local_text_system();
    let (rdoc0, rranges) = build_doc(60, "\n", |_| "repeated shared line payload".to_string());
    let TextLayout::Paragraphs(rpl0_raw) = ts_rep.layout_text(&editor_input(&rdoc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected repeated ParagraphLayout");
    };
    let rpl0 = settle(&mut ts_rep, rpl0_raw);
    assert!(Rc::strong_count(&rpl0.paragraphs[10].layout) > 1, "lazy fill must share repeated identical rows");
    let rdoc1 = splice_str(&rdoc0, rranges[10].0, rranges[10].1, "unique edited row");
    let rpl1 = relayout_owned(&mut ts_rep, &editor_input(&rdoc1, &[], style), scale, max_w, rpl0, "edit-shared-row");
    assert_o1_cost_exact(&rpl1, "edit-shared-row");

    // (c) Held COW `Rc<ParagraphLayout>` snapshot stays immutable and forces safe fallback on shared rows.
    let mut ts_cow = local_text_system();
    let (cdoc0, cranges) = build_doc(80, "\n", |i| format!("cow snapshot row {i:02} payload"));
    let TextLayout::Paragraphs(cpl0_raw) = ts_cow.layout_text(&editor_input(&cdoc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected COW ParagraphLayout");
    };
    let cpl0 = settle(&mut ts_cow, cpl0_raw);
    let snap = cpl0.clone();
    let snap_cost = snap.cache_cost_parts_uncounted().0;
    let snap_p40 = (snap.paragraphs[40].start, snap.paragraphs[40].end, snap.paragraphs[40].y.to_bits());
    let cdoc1 = splice_str(&cdoc0, cranges[20].0 + 4, cranges[20].0 + 4, "A");
    let cpl1 = relayout_owned(&mut ts_cow, &editor_input(&cdoc1, &[], style), scale, max_w, cpl0, "cow-edit-1");
    assert_o1_cost_exact(&cpl1, "cow-edit-1");
    assert!(Rc::strong_count(&cpl1.paragraphs[40].layout) > 1, "snapshot must share untouched paragraph Rc");
    let cdoc2 = splice_str(&cdoc1, cranges[40].0 + 5, cranges[40].0 + 5, "B");
    let cpl2 = relayout_owned(&mut ts_cow, &editor_input(&cdoc2, &[], style), scale, max_w, cpl1, "cow-edit-2");
    assert_o1_cost_exact(&cpl2, "cow-edit-2");
    assert_eq!(cpl2.cache_cost_fast(), cold_settled(&cdoc2, style, scale, max_w).cache_cost(), "cow-edit-2 cold parity");
    assert_eq!(snap.cache_cost_parts_uncounted().0, snap_cost, "held snapshot cost must stay immutable");
    assert_eq!(
        (snap.paragraphs[40].start, snap.paragraphs[40].end, snap.paragraphs[40].y.to_bits()),
        snap_p40,
        "held snapshot paragraph geometry must stay immutable",
    );
    drop(snap);

    // (d) Fractional-scale wrapped tail rebreak (`any_tail_rebroken`) keeps exact cache cost.
    let frac_style = TextStyle::new(13.0, 400.0);
    let frac_scale = 1.25;
    let frac_w = Some(160.0);
    let mut ts_frac = local_text_system();
    let (fdoc0, franges) = build_doc(24, "\n", |i| {
        if i == 0 {
            "short".to_string()
        } else {
            format!("paragraph {i:02} wraps across multiple visual lines at narrow width for fractional y phase")
        }
    });
    let TextLayout::Paragraphs(fpl0_raw) = ts_frac.layout_text(&editor_input(&fdoc0, &[], frac_style), true, frac_scale, frac_w, Alignment::Start, None) else {
        panic!("expected fractional ParagraphLayout");
    };
    let fpl0 = settle(&mut ts_frac, fpl0_raw);
    let fdoc1 = splice_str(&fdoc0, franges[0].0, franges[0].1, "short paragraph expanded enough to wrap onto a second visual line");
    let fpl1 = relayout_owned(&mut ts_frac, &editor_input(&fdoc1, &[], frac_style), frac_scale, frac_w, fpl0, "frac-tail-rebreak");
    assert_o1_cost_exact(&fpl1, "frac-tail-rebreak");
    assert_eq!(fpl1.cache_cost_fast(), cold_settled(&fdoc1, frac_style, frac_scale, frac_w).cache_cost(), "frac-tail-rebreak cold parity");

    // (e) SLRU entry cost, `LAYOUTS_GAUGE`, and `rest()` parity across large settled O(1) splices.
    let mut ts_slru = local_text_system();
    let (sdoc0, sranges) = build_doc(1_100, "\n", |i| format!("slru settled row {i:04} gauge check"));
    let TextLayout::Paragraphs(spl0_raw) = ts_slru.layout_text(&editor_input(&sdoc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected SLRU ParagraphLayout");
    };
    let mut spl = settle(&mut ts_slru, spl0_raw);
    let mut sdoc = sdoc0;
    for step in 0..3usize {
        sdoc = splice_str(&sdoc, sranges[400].0 + step, sranges[400].0 + step, "q");
        let _ = types::take_cache_cost_scans();
        spl = relayout_owned(&mut ts_slru, &editor_input(&sdoc, &[], style), scale, max_w, spl, "slru-splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "slru-splice step {step} must stay O(1)");
        assert_o1_cost_exact(&spl, "slru-splice");
    }
    assert_eq!(ts_slru.paragraphs.len(), 1, "owned in-place splices keep a single live SLRU entry");
    assert_eq!(
        ts_slru.paragraphs.total_bytes(),
        u64::from(Entry::new((), 0, spl.cache_cost_fast(), 0).cost),
        "SLRU total_bytes must match O(1) Entry cost",
    );
    if procwatch::gauges_enabled() {
        assert!(ts_slru.paragraphs.tracked_active_bytes() > 0);
        assert!(
            LAYOUTS_GAUGE.get() >= (ts_slru.paragraphs.tracked_active_bytes() + ts_slru.paragraphs.detached_gauge_bytes()) as i64,
            "LAYOUTS_GAUGE must cover active and detached tracked paragraph layouts",
        );
    }
    let _ = ts_slru.rest();
    drop(spl);
    ts_slru.last_paragraphs = None;
    ts_slru.paragraphs.clear();
    ts_slru.layouts.clear();
    ts_slru.paragraphs.prune_detached();
    assert_eq!(ts_slru.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts_slru.paragraphs.detached_bytes(), 0);
    assert_eq!(ts_slru.paragraphs.detached_count(), 0);
    assert_eq!(ts_slru.paragraphs.detached_gauge_bytes(), 0);
}