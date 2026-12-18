use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl { TextLayout::Paragraphs(pl) => pl, _ => panic!("{label}: expected ParagraphLayout") }
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

fn build_doc_with_sep(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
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

fn finish_fill(ts: &mut TextSystem, mut pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if !pl.waiting() {
        return pl;
    }
    let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!pl.waiting(), "finish_fill must drain all waiting paragraphs");
    pl
}

fn assert_layouts_bit_exact(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in inc.resolved_paragraphs().zip(cold.resolved_paragraphs()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
    }
    if let (Some(ik), Some(ck)) = (inc.keyed.as_ref(), cold.keyed.as_ref()) {
        assert_eq!(ik.width_top2, ck.width_top2, "{label}: width_top2");
        assert_eq!(ik.full_width_top2, ck.full_width_top2, "{label}: full_width_top2");
        assert_eq!(ik.exact_int_y, ck.exact_int_y, "{label}: exact_int_y");
    }
}

fn note_splice_edit(doc: &str, model: u64, prev_rev: u64, prev_hash: u64, at: usize, removed: usize, inserted: usize) -> u64 {
    let new_hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model,
        prev_rev + 1,
        new_hash,
        Some((prev_rev, prev_rev + 1, prev_hash, new_hash, at as u32, removed as u32, inserted as u32)),
    );
    new_hash
}

#[allow(clippy::too_many_arguments)]
fn step_edit(
    ts: &mut TextSystem,
    pl: &mut Option<Rc<ParagraphLayout>>,
    doc: &mut String,
    spans: &mut [Span],
    model: u64,
    rev: &mut u64,
    hash: &mut u64,
    style: TextStyle,
    scale: f32,
    max_w: Option<f32>,
    label: &str,
    at: usize,
    remove_len: usize,
    insert: &str,
    expect_lazy_splice: bool,
) {
    doc.replace_range(at..at + remove_len, insert);
    let delta = insert.len() as isize - remove_len as isize;
    for s in spans.iter_mut() {
        if (s.start as usize) >= at + remove_len {
            s.start = (s.start as isize + delta) as u32;
            s.end = (s.end as isize + delta) as u32;
        }
    }
    *hash = note_splice_edit(doc, model, *rev, *hash, at, remove_len, insert.len());
    *rev += 1;

    let shaped_before = ts.shaped;
    let prev = pl.take().map(TextLayout::Paragraphs);
    let TextLayout::Paragraphs(next) = ts.layout_text_owned(
        &editor_input(doc, spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        prev,
    ) else {
        panic!("{label}: expected ParagraphLayout");
    };
    let shaped_delta = ts.shaped - shaped_before;
    if expect_lazy_splice {
        assert!(
            shaped_delta <= 2,
            "{label}: lazy splice must shape only dirty paragraphs, shaped {shaped_delta}"
        );
        assert!(next.waiting(), "{label}: offscreen waiting lines must stay deferred");
    }

    // Drain and verify parity against isolated `TextSystem` instances so verification never
    // contaminates the primary editor's `ts` cache.
    let mut verify_inc_ts = local_text_system();
    let filled_inc = finish_fill(&mut verify_inc_ts, next.clone());
    let mut verify_cold_ts = local_text_system();
    let TextLayout::Paragraphs(cold_raw) = verify_cold_ts.layout_text(
        &editor_input(doc, spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("{label}: expected cold ParagraphLayout");
    };
    let filled_cold = finish_fill(&mut verify_cold_ts, cold_raw);
    assert_layouts_bit_exact(&filled_inc, &filled_cold, label);

    *pl = Some(next);
}

// ---------------------------------------------------------------------------------------------
// Group 1: 600-line mixed-script lazy splice parity (typing, Backspace, Enter, join, replace, >64 KiB paste)
// ---------------------------------------------------------------------------------------------

#[test]
fn lazy_splice_600_lines_mixed_script_crlf_spans_matches_cold_build() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(460.0 * scale);
    let model = 7192u64;

    let (mut doc, ranges) = build_doc_with_sep(600, "\r\n", |i| match i {
        0 => "English visible head line with café UTF-8".into(),
        1 => "مرحبا بالعالم — Arabic line".into(),
        2 => "שלום עולם — Hebrew line".into(),
        3 => "Editable visible ASCII paragraph 003".into(),
        598 => "Trailing visible line 598".into(),
        599 => "Final visible line 599".into(),
        _ => format!("plain ascii waiting line {i:04} payload"),
    });
    let span_line0 = ranges[0];
    let mut spans = vec![Span::new(span_line0.0, span_line0.0 + 7).bold()];

    let mut ts = local_text_system();
    let mut rev = 1u64;
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);

    let TextLayout::Paragraphs(pl0) = ts.layout_text_owned(
        &editor_input(&doc, &spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl0.waiting(), "600-line doc must leave interior lines waiting");
    assert!(pl0.paragraphs.iter().any(|p| !p.is_shaped()));
    let mut pl = Some(pl0);

    // 1. Typing inside visible shaped line 3.
    let p3 = doc.find("Editable visible").unwrap() + 8;
    step_edit(&mut ts, &mut pl, &mut doc, &mut spans, model, &mut rev, &mut hash, style, scale, max_w, "typing-visible", p3, 0, "X", true);

    // 2. Backspace inside visible shaped line 3.
    step_edit(&mut ts, &mut pl, &mut doc, &mut spans, model, &mut rev, &mut hash, style, scale, max_w, "backspace-visible", p3, 1, "", true);

    // 3. Enter splitting visible shaped line 3 into two lines.
    step_edit(&mut ts, &mut pl, &mut doc, &mut spans, model, &mut rev, &mut hash, style, scale, max_w, "enter-split", p3, 0, "\r\n", true);

    // 4. Backspace joining the two lines back together.
    step_edit(&mut ts, &mut pl, &mut doc, &mut spans, model, &mut rev, &mut hash, style, scale, max_w, "backspace-join", p3, 2, "", true);

    // 5a. Same-flow mixed-direction replacement crossing Arabic/Hebrew lines (lines 1..2):
    //     keeps RTL base flow so lazy splice preserves offscreen waiting runs.
    let ar_pos = doc.find("مرحبا").unwrap();
    let he_end = doc.find("שלום").unwrap() + "שלום".len();
    step_edit(&mut ts, &mut pl, &mut doc, &mut spans, model, &mut rev, &mut hash, style, scale, max_w, "selection-replace-bidi-same-flow", ar_pos, he_end - ar_pos, "أهلاً-é-א", true);
    assert_eq!(pl.as_ref().unwrap().paragraphs[1].flow(), Flow::Rtl);

    // 5b. Flow-flipping RTL -> LTR replacement legitimately rejects lazy splice and re-keys
    //     the tail cleanly; verify exact fresh-layout parity and updated LTR flow.
    let rtl_pos = doc.find("أهلاً-é-א").unwrap();
    let rtl_len = "أهلاً-é-א".len();
    step_edit(&mut ts, &mut pl, &mut doc, &mut spans, model, &mut rev, &mut hash, style, scale, max_w, "selection-replace-bidi-flow-flip", rtl_pos, rtl_len, "replaced-é-א", false);
    assert_eq!(pl.as_ref().unwrap().paragraphs[1].flow(), Flow::Ltr);

    // 6. >64 KiB paste (> LAZY_MIN lines) declines fast splice cleanly and matches cold build.
    let big_paste: String = (0..1800)
        .map(|i| format!("pasted bulk line {i:04} with ascii content 0123456789\r\n"))
        .collect();
    assert!(big_paste.len() > 64 * 1024);
    let tail_edit = doc.find("Editable").unwrap();
    step_edit(&mut ts, &mut pl, &mut doc, &mut spans, model, &mut rev, &mut hash, style, scale, max_w, "paste-over-64kib", tail_edit, 0, &big_paste, false);
    let pl_final = pl.as_ref().expect("final layout");
    assert!(pl_final.waiting(), "large paste should still defer offscreen lines");
    assert_eq!(
        pl_final.lazy.as_ref().expect("lazy").content.piece_count(),
        1,
        ">64 KiB paste must compact LazyContent to a single contiguous Rc<str>"
    );
}

// ---------------------------------------------------------------------------------------------
// Group 2: Partial-fill placement, outward cursors across split_run (k < mid, k == mid, k > mid),
// Top2Width, cache_cost, fractional scales (1.25x, 1.3333334x), and min-content probe Some(0.0)
// ---------------------------------------------------------------------------------------------

#[test]
fn partial_fill_outward_cursors_and_top2_parity_across_scales_and_min_content() {
    let style = TextStyle::new(13.0, 400.0).mono();
    let (doc, _ranges) = build_doc_with_sep(700, "\n", |i| {
        if i % 97 == 0 {
            format!("line {i:04} widest_token_0123456789_abcdef")
        } else {
            format!("line {i:04} mid")
        }
    });

    for (scale, max_w, label) in [
        (1.0f32, Some(420.0f32), "scale-1.0-int"),
        (1.25f32, Some(420.0 * 1.25), "scale-1.25-frac"),
        (1.3333334f32, Some(420.0 * 1.3333334), "scale-1.3333334-frac"),
        (1.0f32, Some(0.0f32), "min-content-0.0"),
    ] {
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(mut pl) = ts.layout_text_owned(
            &editor_input(&doc, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected ParagraphLayout");
        };
        assert!(pl.waiting(), "{label}: 700-line doc must start waiting");
        let lh = pl.waiting_ascii().expect("waiting ascii").height;

        // Exercise k == mid (middle of run), k > mid (below), and k < mid (above) in sequence!
        let windows = [
            (320.0 * lh, 340.0 * lh),
            (560.0 * lh, 585.0 * lh),
            (80.0 * lh, 110.0 * lh),
            (200.0 * lh, 230.0 * lh),
        ];
        for (step, rows) in windows.into_iter().enumerate() {
            let moved = ts
                .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, rows, 0.0)
                .expect("waiting fill");
            if max_w != Some(0.0) {
                assert!(!moved, "{label} step {step}: waiting height must be exact");
            }
            let (wt, fwt) = types::Top2Width::scan_paragraphs(&pl.paragraphs);
            let keyed = pl.keyed.as_ref().expect("keyed");
            assert_eq!(keyed.width_top2, wt, "{label} step {step}: width_top2");
            assert_eq!(keyed.full_width_top2, fwt, "{label} step {step}: full_width_top2");
            assert_eq!(pl.width.to_bits(), wt.max.to_bits(), "{label} step {step}: width");
            assert_eq!(pl.full_width.to_bits(), fwt.max.to_bits(), "{label} step {step}: full_width");
            assert_eq!(pl.cache_cost_fast(), pl.cache_cost(), "{label} step {step}: cache_cost");
            if let Some(lazy) = pl.lazy.as_deref() {
                let cached = ts.paragraphs.get(&lazy.cache_key).expect("cached entry");
                let want_cost = Entry::new((), 0, pl.cache_cost(), 0).cost;
                assert_eq!(cached.cost, want_cost, "{label} step {step}: cache entry cost");
            }
        }

        // Drain the rest and verify bit-exact parity against a fresh cold build.
        let filled = finish_fill(&mut ts, pl);
        assert!(!filled.waiting(), "{label}: fully filled");
        let mut cold_ts = local_text_system();
        let TextLayout::Paragraphs(cold_raw) = cold_ts.layout_text(
            &editor_input(&doc, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected cold ParagraphLayout");
        };
        let cold_filled = finish_fill(&mut cold_ts, cold_raw);
        assert_layouts_bit_exact(&filled, &cold_filled, label);
    }
}

// ---------------------------------------------------------------------------------------------
// Group 3: LazyContent multi-site reuse, CRLF at tail_start, >50% bulk delete compaction,
// >32 piece compaction (40 edits spaced >= 5,000 bytes apart), and uncertified deep-suffix
// stale-hint rejection
// ---------------------------------------------------------------------------------------------

#[test]
fn lazy_content_piece_bounds_coalescing_crlf_compaction_and_stale_rejection() {
    let base: String = (0..800).map(|i| format!("row {i:04} payload text\r\n")).collect();
    let mut doc = base.clone();
    let mut lc = lazy::LazyContent::whole(Rc::from(base.as_str()));
    assert_eq!(lc.piece_count(), 1);
    assert!(lc.eq_str(&doc));

    // 1. Sequential typing at one site coalesces into <= 3 pieces without full-doc copy.
    let site0 = doc.find("row 0010").unwrap() + 8;
    for ch in ['a', 'b', 'c', 'd', 'e', 'f'] {
        let old_len = doc.len();
        doc.insert(site0, ch);
        let s = ch.to_string();
        lc = lc.splice_checked(old_len, site0, site0, &s, &doc, true).expect("valid splice");
        assert!(lc.eq_str(&doc));
        assert!(lc.piece_count() <= 3, "sequential typing must coalesce: got {}", lc.piece_count());
    }

    // 2. Multi-site edits (5 distinct sites) stay piece-backed (<= 32) and slice accurately across boundaries.
    for row in [50, 150, 300, 450, 650] {
        let needle = format!("row {row:04}");
        let pos = doc.find(&needle).unwrap() + needle.len();
        let old_len = doc.len();
        doc.insert_str(pos, " [edited]");
        lc = lc.splice_checked(old_len, pos, pos, " [edited]", &doc, false).expect("valid splice");
        assert!(lc.eq_str(&doc));
        assert!(lc.piece_count() <= 32);
        let lo = pos.saturating_sub(12);
        let hi = (pos + 20).min(doc.len());
        assert_eq!(lc.slice(lo..hi).as_ref(), &doc[lo..hi]);
        assert_eq!(lc.count_newlines_in(0..doc.len()), doc.bytes().filter(|&b| b == b'\n').count());
    }

    // 3. CRLF separator right at `tail_start` boundary.
    let crlf_pos = doc.find("\r\n").unwrap();
    let old_len = doc.len();
    doc.replace_range(crlf_pos..crlf_pos + 2, "!\r\n");
    lc = lc.splice_checked(old_len, crlf_pos, crlf_pos + 2, "!\r\n", &doc, false).expect("crlf splice");
    assert!(lc.eq_str(&doc));
    assert_eq!(lc.slice(0..crlf_pos + 3).as_ref(), &doc[..crlf_pos + 3]);

    // 4. Stale/colliding hint rejection: tampered prefix byte returns None (never silently trusts).
    let mut tampered = doc.clone();
    tampered.replace_range(0..1, "Z");
    let mid_pos = doc.len() / 2;
    assert!(
        lc.splice_checked(doc.len(), mid_pos, mid_pos, "", &tampered, true).is_none(),
        "boundary mismatch must return None"
    );

    // 5. >50% bulk delete on multi-piece content releases dead backing capacity (coalescing
    //    already drops the original `base` slice here) and keeps backing bytes equal to live len.
    let before_del = doc.clone();
    let del_start = doc.floor_char_boundary(doc.len() / 5);
    let del_end = doc.ceil_char_boundary((doc.len() * 4) / 5);
    let old_len = doc.len();
    doc.drain(del_start..del_end);
    let trimmed = lc.splice_checked(old_len, del_start, del_end, "", &doc, false).expect("bulk delete");
    assert!(trimmed.eq_str(&doc));
    assert!(trimmed.piece_count() <= 32, "multi-piece bulk delete stays within MAX_PIECES");
    assert_eq!(trimmed.backing_bytes(), doc.len(), "trimmed backing bytes must equal live len");
    assert!(lc.eq_str(&before_del), "original multi-piece LazyContent snapshot must stay immutable");

    // 5b. Single-backing >50% delete (6,000 + 20,000 + 6,000 -> delete middle 20,000) keeps both
    //     ends above COALESCE_MAX so the <50% live-ratio guard compacts to 1 piece while leaving
    //     the original snapshot untouched.
    let single_orig = format!("{}{}{}", "a".repeat(6_000), "b".repeat(20_000), "c".repeat(6_000));
    let mut single_shrunk = single_orig.clone();
    single_shrunk.drain(6_000..26_000);
    let single_lc = lazy::LazyContent::whole(Rc::from(single_orig.as_str()));
    let compacted = single_lc
        .splice_checked(single_orig.len(), 6_000, 26_000, "", &single_shrunk, false)
        .expect("single-backing bulk delete");
    assert!(compacted.eq_str(&single_shrunk));
    assert_eq!(compacted.piece_count(), 1, ">50% single-backing delete must compact to 1 piece");
    assert_eq!(compacted.backing_bytes(), 12_000, "compacted backing bytes must equal live len");
    assert!(single_lc.eq_str(&single_orig), "original snapshot must remain immutable");

    // 6. 40 edits spaced >= 5,000 bytes apart (> COALESCE_MAX = 4096) genuinely cross MAX_PIECES = 32
    //    and compact cleanly back to 1 piece while preserving exact byte equality.
    let pad = "b".repeat(5200);
    let big: String = (0..40).map(|i| format!("blk-{i:02}-{pad}\n")).collect();
    let mut many_doc = big.clone();
    let mut many_lc = lazy::LazyContent::whole(Rc::from(big.as_str()));
    let mut compactions = 0usize;
    let mut peak_pieces = 1usize;
    for k in 0..40usize {
        let needle = format!("blk-{k:02}-");
        let at = many_doc.find(&needle).unwrap() + needle.len();
        let old_len = many_doc.len();
        many_doc.insert(at, 'X');
        let prev_pieces = many_lc.piece_count();
        many_lc = many_lc
            .splice_checked(old_len, at, at, "X", &many_doc, true)
            .expect("spaced edit must verify");
        assert!(many_lc.eq_str(&many_doc));
        let now_pieces = many_lc.piece_count();
        peak_pieces = peak_pieces.max(now_pieces);
        assert!(now_pieces <= 32, "piece count must never exceed 32: got {now_pieces}");
        if prev_pieces >= 31 && now_pieces == 1 {
            compactions += 1;
        }
    }
    assert!(peak_pieces >= 31, "spaced edits must accumulate near MAX_PIECES before compacting: peak={peak_pieces}");
    assert!(compactions >= 2, "40 edits spaced >= 5,000 bytes apart must trigger >= 2 compactions: got {compactions}");
}

#[test]
fn uncertified_stale_hint_with_deep_suffix_mutation_is_rejected_and_matches_cold_build() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(460.0);
    let model = 71920u64;

    let (doc0, ranges) = build_doc_with_sep(400, "\n", |i| format!("line {i:04} deep suffix verification payload"));
    let mut ts = local_text_system();
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
    let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None), "pl0");
    assert!(pl0.waiting(), "400-line doc must start waiting");

    // Apply a reported 1-byte insert on visible line 2 AND an unreported 1-byte same-length flip
    // > 2,000 bytes deep inside the retained waiting suffix (outside every 64-byte boundary window!).
    let mut doc1 = doc0.clone();
    let edit_at = ranges[2].0 + 5;
    doc1.insert(edit_at, 'X');
    let deep_idx = ranges[60].0 + 1 + 10;
    assert!(deep_idx > edit_at + 2_000 && deep_idx + 128 < doc1.len(), "deep mutation must sit >2,000 bytes from splice and far from EOF");
    let orig_byte = doc1.as_bytes()[deep_idx];
    let flipped = if orig_byte == b'Q' { "W" } else { "Q" };
    doc1.replace_range(deep_idx..deep_idx + 1, flipped);

    // Direct `LazyContent::splice_checked(..., certified = false)` must reject the unreported byte.
    let pl0_lazy = pl0.lazy.as_ref().expect("lazy");
    let t_old = ranges[3].0;
    let t_new = t_old + 1;
    assert!(
        pl0_lazy
            .content
            .splice_checked(doc0.len(), ranges[2].0, t_old, &doc1[ranges[2].0..t_new], &doc1, false)
            .is_none(),
        "uncertified splice_checked must reject unreported 1-byte mutation 2,000+ bytes deep"
    );

    // Uncertified `EditHint` carrying `fx_hash_bytes(doc1)` (no `certify_edit_hint_shape`!)
    // must be rejected before committing stale waiting runs, producing a layout bit-exact to cold.
    let _h1 = note_splice_edit(&doc1, model, 1, h0, edit_at, 0, 1);
    let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "pl1");
    if let Some(lz) = pl1.lazy.as_deref() {
        assert!(lz.content.eq_str(&doc1), "resulting LazyContent must match doc1 byte-for-byte");
    }

    assert_pending_parity(&pl1, &doc1, style, scale, max_w, "uncertified-deep-suffix-rejection");

    // 2. Uncertified hint with an unreported 1-byte same-length mutation inside an ALREADY-SHAPED
    //    retained paragraph (trailing eager line 398) AND a certified hint with a corrupted
    //    prefix boundary (line 0) exercising `SpliceOutcome::RejectBounds`: neither may reuse
    //    stale shaped paragraph metadata from `pl0`!
    let mut ts2 = local_text_system();
    let h0_b = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model + 1, 1, h0_b, None);
    let pl_base = expect_pl(ts2.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None), "pl_base");
    let tail_shaped = pl_base.paragraphs.iter().rev().nth(1).expect("trailing eager line 398");
    assert!(tail_shaped.is_shaped(), "line 398 must be eagerly shaped");
    let old_line398_key = tail_shaped.key;
    let old_line0_key = pl_base.paragraphs[0].key;

    let mut doc_shaped_tamper = doc0.clone();
    doc_shaped_tamper.insert(edit_at, 'X');
    let line398_idx = ranges[398].0 + 1 + 10;
    let b398 = doc_shaped_tamper.as_bytes()[line398_idx];
    doc_shaped_tamper.replace_range(line398_idx..line398_idx + 1, if b398 == b'Z' { "M" } else { "Z" });
    let _ = note_splice_edit(&doc_shaped_tamper, model + 1, 1, h0_b, edit_at, 0, 1);
    let pl_shaped_fixed = expect_pl(ts2.layout_text_owned(&editor_input(&doc_shaped_tamper, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_base.clone()))), "pl_shaped_fixed");
    let filled_shaped_inc = finish_fill(&mut local_text_system(), pl_shaped_fixed);
    let mut v_cold = local_text_system();
    let cold_shaped_raw = expect_pl(v_cold.layout_text(&editor_input(&doc_shaped_tamper, &[], style), true, scale, max_w, Alignment::Start, None), "cold_shaped");
    assert_layouts_bit_exact(&filled_shaped_inc, &finish_fill(&mut v_cold, cold_shaped_raw), "uncertified-shaped-retained-rejection");
    assert_ne!(
        filled_shaped_inc.paragraphs[398].key, old_line398_key,
        "stale shaped retained paragraph must not be reused"
    );

    // 3. Certified hint whose byte 0 was tampered triggers `SpliceOutcome::RejectBounds` inside
    //    `try_splice_paragraphs`, forcing `bounds = None` so `lay_out_paragraphs` rebuilds line 0.
    let mut doc_cert_tamper = doc0.clone();
    doc_cert_tamper.insert(edit_at, 'X');
    doc_cert_tamper.replace_range(0..1, "Z");
    let cert_hash = note_splice_edit(&doc_cert_tamper, model + 1, 1, h0_b, edit_at, 0, 1);
    let forged_sk = 0xfeed_cafe_0000_7192u64;
    ParagraphLayout::certify_edit_hint_shape(doc_cert_tamper.as_ptr().addr(), doc_cert_tamper.len(), cert_hash, forged_sk);
    let mut cert_input = editor_input(&doc_cert_tamper, &[], style);
    cert_input.shape_key = Some(forged_sk);
    let pl_cert_fixed = expect_pl(ts2.layout_text_owned(&cert_input, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_base.clone()))), "pl_cert_fixed");
    let filled_cert_inc = finish_fill(&mut local_text_system(), pl_cert_fixed);
    let mut v_cert_cold = local_text_system();
    let cold_cert_raw = expect_pl(v_cert_cold.layout_text(&editor_input(&doc_cert_tamper, &[], style), true, scale, max_w, Alignment::Start, None), "cold_cert");
    assert_layouts_bit_exact(&filled_cert_inc, &finish_fill(&mut v_cert_cold, cold_cert_raw), "certified-reject-bounds");
    assert_ne!(
        filled_cert_inc.paragraphs[0].key, old_line0_key,
        "RejectBounds must invalidate ReuseBounds so line 0 is rebuilt fresh"
    );

    // 4. Changed-width (`rebreak == true`) certified stale-hint mismatch bypasses `try_splice_paragraphs`;
    //    `reuse_bounds` itself must reject via O(1) `boundary_windows_match` so line 0 rebuilds fresh.
    let rebreak_w = Some(300.0);
    let pl_cert_rebreak = expect_pl(ts2.layout_text_owned(&cert_input, true, scale, rebreak_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_base))), "pl_cert_rebreak");
    if let Some(lz) = pl_cert_rebreak.lazy.as_deref() {
        assert!(lz.content.eq_str(&doc_cert_tamper), "rebreak LazyContent must match doc_cert_tamper");
    }
    let filled_reb_inc = finish_fill(&mut local_text_system(), pl_cert_rebreak);
    let mut v_reb_cold = local_text_system();
    let cold_reb_raw = expect_pl(v_reb_cold.layout_text(&editor_input(&doc_cert_tamper, &[], style), true, scale, rebreak_w, Alignment::Start, None), "cold_reb");
    assert_layouts_bit_exact(&filled_reb_inc, &finish_fill(&mut v_reb_cold, cold_reb_raw), "certified-rebreak-boundary-rejection");
    assert_ne!(
        filled_reb_inc.paragraphs[0].key, old_line0_key,
        "changed-width certified boundary mismatch must invalidate reuse_bounds and rebuild line 0"
    );
}

// ---------------------------------------------------------------------------------------------
// Group 4: Single-owner `as_ptr()` in-place reuse, held Rc snapshot immutability,
// competing widths, font `shaped_epoch` bump, and LayoutTracker 0-byte balance on `clear()`
// ---------------------------------------------------------------------------------------------

#[test]
fn single_owner_inplace_reuse_snapshot_immutability_competing_widths_epoch_and_tracker_balance() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(360.0);
    let model = 9001u64;

    let (mut doc, ranges) = build_doc_with_sep(300, "\n", |i| format!("line {i:04} single owner test"));
    let mut ts = local_text_system();
    let mut rev = 1u64;
    let mut hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);

    let mut pl = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "pl");
    assert!(pl.waiting());

    // 1. Single-owner `fill_paragraphs_in_place` mutates the same `Rc<ParagraphLayout>` allocation
    //    in place, stamps a fresh `ParagraphLayoutId`, and preserves `PROMOTED_BIT`.
    let cache_key = pl.lazy.as_ref().expect("lazy").cache_key;
    ts.paragraphs.get_mut(&cache_key).expect("cached").touch(ts.generation.wrapping_add(1));
    assert!(ts.paragraphs.get(&cache_key).unwrap().is_promoted());
    let rc_ptr_before = Rc::as_ptr(&pl);
    let id_before = pl.id();
    let lh = pl.waiting_ascii().expect("ascii").height;
    let moved = ts
        .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (120.0 * lh, 130.0 * lh), 0.0)
        .expect("in-place fill");
    assert!(!moved);
    assert_eq!(Rc::as_ptr(&pl), rc_ptr_before, "sole-owner fill_paragraphs_in_place must mutate Rc in place");
    assert!(pl.id() > id_before, "in-place fill must still bump ParagraphLayoutId");
    assert!(
        ts.paragraphs.get(&cache_key).expect("re-cached").is_promoted(),
        "in-place fill must preserve PROMOTED_BIT"
    );

    // 2. Held `Rc` snapshot stays 100% immutable when `fill_paragraphs_in_place` runs.
    let snapshot = pl.clone();
    let snap_shaped_before = snapshot.paragraphs.iter().filter(|p| p.is_shaped()).count();
    let snap_id = snapshot.id();
    let moved2 = ts
        .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (200.0 * lh, 210.0 * lh), 0.0)
        .expect("snapshot fill");
    assert!(!moved2);
    assert_ne!(Rc::as_ptr(&pl), Rc::as_ptr(&snapshot), "held snapshot must force copy-on-write");
    assert_eq!(snapshot.id(), snap_id);
    assert_eq!(
        snapshot.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        snap_shaped_before,
        "held snapshot must remain completely immutable"
    );
    drop(snapshot);

    // 3. Single-owner `layout_text_owned` transfers `Vec<Paragraph>` in place (same `as_ptr()`!).
    let vec_ptr_before = pl.paragraphs.as_ptr();
    let edit_at = ranges[1].0 + 5;
    doc.replace_range(edit_at..edit_at + 1, "Z");
    hash = note_splice_edit(&doc, model, rev, hash, edit_at, 1, 1);
    rev += 1;
    let pl_edited = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl))), "pl_edited");
    assert_eq!(
        pl_edited.paragraphs.as_ptr(),
        vec_ptr_before,
        "single-owner same-line edit must splice Vec<Paragraph> in place with zero Vec reallocation"
    );
    assert!(pl_edited.waiting());

    // 4. Held `Rc` snapshot stays immutable during `layout_text_owned` AND competing widths coexist cleanly.
    let snap2 = pl_edited.clone();
    let snap2_para1_key = snap2.paragraphs[1].key;
    let narrow_pl = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, Some(180.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_edited.clone()))), "narrow_pl");
    assert_ne!(Rc::as_ptr(&narrow_pl), Rc::as_ptr(&snap2));
    doc.replace_range(edit_at..edit_at + 1, "Q");
    let _hash2 = note_splice_edit(&doc, model, rev, hash, edit_at, 1, 1);
    let mut pl_after_snap = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_edited))), "pl_after_snap");
    assert_eq!(snap2.paragraphs[1].key, snap2_para1_key, "held snapshot must stay immutable across layout_text_owned");
    drop(snap2);
    drop(narrow_pl);

    // 5. Font `shaped_epoch` bump (`drop_shaped`) causes `fill_paragraphs_in_place` to return `None`
    //    without mutating or clearing the caller's `Rc<ParagraphLayout>`.
    let id_before_drop = pl_after_snap.id();
    let ptr_before_drop = Rc::as_ptr(&pl_after_snap);
    ts.drop_shaped();
    assert!(
        ts.fill_paragraphs_in_place(&mut pl_after_snap, std::time::Duration::MAX, (0.0, 200.0), 0.0).is_none(),
        "stale shaped_epoch must cause fill_paragraphs_in_place to return None"
    );
    assert_eq!(pl_after_snap.id(), id_before_drop);
    assert_eq!(Rc::as_ptr(&pl_after_snap), ptr_before_drop);
    drop(pl_after_snap);

    // 6. `LayoutTracker` 0-byte balance after `clear()` across both in-place splice and in-place fill.
    let mut ts_clean = local_text_system();
    let (mut doc_c, ranges_c) = build_doc_with_sep(220, "\n", |i| format!("tracker line {i:03} ok"));
    let h_c0 = keying::fx_hash_bytes(doc_c.as_bytes());
    ParagraphLayout::note_edit_hint(doc_c.as_ptr().addr(), doc_c.len(), 9901, 1, h_c0, None);
    let mut pl_c = expect_pl(ts_clean.layout_text_owned(&editor_input(&doc_c, &[], style), true, scale, max_w, Alignment::Start, None), "pl_c");
    let lh_c = pl_c.waiting_ascii().expect("ascii").height;
    let _ = ts_clean.fill_paragraphs_in_place(&mut pl_c, std::time::Duration::MAX, (60.0 * lh_c, 80.0 * lh_c), 0.0);
    let at_c = ranges_c[0].0 + 4;
    doc_c.replace_range(at_c..at_c + 1, "X");
    let _ = note_splice_edit(&doc_c, 9901, 1, h_c0, at_c, 1, 1);
    let pl_c2 = expect_pl(ts_clean.layout_text_owned(&editor_input(&doc_c, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_c))), "pl_c2");
    drop(pl_c2);
    ts_clean.last_paragraphs = None;
    ts_clean.paragraphs.clear();
    ts_clean.layouts.clear();
    assert_eq!(ts_clean.paragraphs.tracked_active_bytes(), 0, "active tracked bytes must return to 0 after clear()");
    assert_eq!(ts_clean.paragraphs.detached_bytes(), 0, "detached tracked bytes must return to 0 after clear()");
}

// ---------------------------------------------------------------------------------------------
// Group 5: Single-line pending-record splicing (FLAG_RUN and !FLAG_RUN, owned & snapshot,
// wrapping growth, Enter split, RTL fallback, Some(0.0) exclusion, last-waiting transition,
// and in-place Vec<Paragraph> capacity preservation across fill_paragraphs_in_place)
// ---------------------------------------------------------------------------------------------

fn assert_pending_parity(next: &Rc<ParagraphLayout>, doc: &str, style: TextStyle, scale: f32, max_w: Option<f32>, label: &str) {
    assert_eq!(next.cache_cost_fast(), next.cache_cost(), "{label}: cache_cost_fast == cache_cost");
    let filled_inc = finish_fill(&mut local_text_system(), next.clone());
    let mut v_cold = local_text_system();
    let TextLayout::Paragraphs(cold_raw) = v_cold.layout_text(&editor_input(doc, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("{label}: expected cold ParagraphLayout");
    };
    let filled_cold = finish_fill(&mut v_cold, cold_raw);
    assert_layouts_bit_exact(&filled_inc, &filled_cold, label);
}

#[allow(clippy::too_many_arguments)]
fn edit_single_pending(
    ts: &mut TextSystem, pl: &mut Option<Rc<ParagraphLayout>>, doc: &mut String,
    model: u64, rev: &mut u64, hash: &mut u64, style: TextStyle, scale: f32, max_w: Option<f32>,
    needle: &str, expect_run: bool, owned: bool, at_off: usize, rem: usize, ins: &str, max_shaped: u32, label: &str,
) -> usize {
    let start = doc.find(needle).unwrap_or_else(|| panic!("{label}: missing needle"));
    let (pi, ptr_before, cap_before) = {
        let cur = pl.as_ref().expect("pl");
        let pi = cur.resolved_paragraphs().position(|p| p.start_byte() == start).expect("pending para");
        assert!(!cur.paragraphs[pi].is_shaped() && cur.paragraphs[pi].lines == 1, "{label}: target must be 1-line waiting");
        assert_eq!(cur.paragraphs[pi].is_run(), expect_run, "{label}: FLAG_RUN mismatch");
        (pi, cur.paragraphs.as_ptr(), cur.paragraphs.capacity())
    };
    let at = start + at_off;
    doc.replace_range(at..at + rem, ins);
    *hash = note_splice_edit(doc, model, *rev, *hash, at, rem, ins.len());
    *rev += 1;
    let shaped_before = ts.shaped;
    let same_count = !ins.contains('\n') && rem <= needle.len();
    let next = if owned {
        let prev = pl.take().expect("pl");
        let TextLayout::Paragraphs(n) = ts.layout_text_owned(&editor_input(doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(prev))) else { panic!("{label}: expected pl"); };
        if same_count {
            assert_eq!((n.paragraphs.as_ptr(), n.paragraphs.capacity()), (ptr_before, cap_before), "{label}: owned edit must keep Vec ptr/cap");
        }
        n
    } else {
        let snap = pl.as_ref().expect("pl").clone();
        let prev_tl = TextLayout::Paragraphs(snap.clone());
        let TextLayout::Paragraphs(n) = ts.layout_text(&editor_input(doc, &[], style), true, scale, max_w, Alignment::Start, Some(&prev_tl)) else { panic!("{label}: expected pl"); };
        assert!(!snap.paragraphs[pi].is_shaped() && !Rc::ptr_eq(&n, &snap), "{label}: snapshot must stay immutable & waiting");
        n
    };
    assert!(ts.shaped - shaped_before <= max_shaped, "{label}: shaped {} > {max_shaped}", ts.shaped - shaped_before);
    assert!(next.paragraphs[pi].is_shaped() && next.waiting(), "{label}: target shaped & others deferred");
    assert_pending_parity(&next, doc, style, scale, max_w, label);
    *pl = Some(next);
    pi
}

#[test]
fn single_pending_line_splice_both_kinds_owned_and_snapshot_across_scales() {
    let style = TextStyle::new(14.0, 400.0);
    let wrap_ins = " wrapped text repeating to force multiple visual lines across the box";
    for (scale, tag) in [(1.0f32, "s1"), (1.25f32, "s125"), (1.3333334f32, "s133")] {
        let (max_w, model) = (Some(320.0 * scale), 74730 + scale.to_bits() as u64);
        let (mut doc, _) = build_doc_with_sep(260, "\n", |i| match i {
            19 | 21 | 23 | 25 | 27 | 29 | 31 => String::new(),
            20 => "run-char target line".into(), 22 => "run-utf8 target line".into(), 24 => "run-del target line".into(),
            26 => "run-wrap target line".into(), 28 => "run-enter target line".into(), 30 => "run-snap target line".into(),
            115 => "split-char target line".into(), 117 => "split-utf8 target line".into(), 119 => "split-del target line".into(),
            121 => "split-wrap target line".into(), 123 => "split-enter target line".into(), 125 => "split-snap target line".into(),
            _ => format!("bulk waiting line {i:03} payload"),
        });
        let mut ts = local_text_system();
        let (mut rev, mut hash) = (1u64, keying::fx_hash_bytes(doc.as_bytes()));
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);
        let TextLayout::Paragraphs(mut pl0) = ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None) else { panic!("{tag}: expected pl"); };
        let lh = pl0.waiting_ascii().expect("ascii").height;
        assert!(!ts.fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, (140.0 * lh, 140.0 * lh), 0.0).expect("split_run"));
        let mut pl = Some(pl0);
        for (expect_run, pfx) in [(true, "run"), (false, "split")] {
            edit_single_pending(&mut ts, &mut pl, &mut doc, model, &mut rev, &mut hash, style, scale, max_w, &format!("{pfx}-char target line"), expect_run, true, 8, 0, "X", 1, &format!("{tag}-{pfx}-char"));
            edit_single_pending(&mut ts, &mut pl, &mut doc, model, &mut rev, &mut hash, style, scale, max_w, &format!("{pfx}-utf8 target line"), expect_run, true, 8, 0, " café—naïve", 1, &format!("{tag}-{pfx}-utf8"));
            edit_single_pending(&mut ts, &mut pl, &mut doc, model, &mut rev, &mut hash, style, scale, max_w, &format!("{pfx}-del target line"), expect_run, true, 8, 7, "", 1, &format!("{tag}-{pfx}-del"));
            let h_before = pl.as_ref().unwrap().height;
            let pi_w = edit_single_pending(&mut ts, &mut pl, &mut doc, model, &mut rev, &mut hash, style, scale, max_w, &format!("{pfx}-wrap target line"), expect_run, true, 8, 0, wrap_ins, 1, &format!("{tag}-{pfx}-wrap"));
            assert!(pl.as_ref().unwrap().paragraphs[pi_w].layout.len() > 1 && pl.as_ref().unwrap().height > h_before, "{tag}-{pfx}-wrap: must grow");
            let len_before = pl.as_ref().unwrap().paragraphs.len();
            edit_single_pending(&mut ts, &mut pl, &mut doc, model, &mut rev, &mut hash, style, scale, max_w, &format!("{pfx}-enter target line"), expect_run, true, 9, 0, "\n", 2, &format!("{tag}-{pfx}-enter"));
            assert_eq!(pl.as_ref().unwrap().paragraphs.len(), len_before + 1, "{tag}-{pfx}-enter: must split into 2 paras");
            edit_single_pending(&mut ts, &mut pl, &mut doc, model, &mut rev, &mut hash, style, scale, max_w, &format!("{pfx}-snap target line"), expect_run, false, 8, 0, "S", 1, &format!("{tag}-{pfx}-snap"));
        }
    }
}

#[test]
fn single_pending_line_capacity_rtl_fallback_min_content_and_last_waiting() {
    let style = TextStyle::new(14.0, 400.0);
    let (scale, max_w) = (1.0f32, Some(360.0));

    // 1. In-place Vec<Paragraph> capacity preservation (zero realloc on next fill_paragraphs_in_place),
    //    O(1) cost_stats parity, and RTL direction flip into an unshaped neutral neighbor.
    types::clear_paragraph_vec_pool();
    let (mut doc, _) = build_doc_with_sep(260, "\n", |i| match i {
        14 | 120 => format!("café Ω separator {i}"),
        155 => "cap-preserve target line".into(),
        160 => "rtl-flip target line".into(),
        161 => "12345 67890".into(),
        _ => format!("cap line {i:03} payload"),
    });
    let mut ts = local_text_system();
    let (model, mut rev, mut hash) = (74731u64, 1u64, keying::fx_hash_bytes(doc.as_bytes()));
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, hash, None);
    let TextLayout::Paragraphs(mut pl0) = ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None) else { panic!("expected pl"); };
    let lh = pl0.waiting_ascii().expect("ascii").height;
    let _ = ts.fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, (70.0 * lh, 70.0 * lh), 0.0);
    let _ = ts.fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, (180.0 * lh, 180.0 * lh), 0.0);
    assert!(pl0.paragraphs.capacity() >= pl0.paragraphs.len() + 12 && pl0.lazy.as_ref().unwrap().cost_stats.0 == pl0.id);
    let ptr0 = pl0.paragraphs.as_ptr();
    let mut pl = Some(pl0);
    edit_single_pending(&mut ts, &mut pl, &mut doc, model, &mut rev, &mut hash, style, scale, max_w, "cap-preserve target line", false, true, 12, 0, "!", 1, "cap-preserve");
    let mut pl_cur = pl.take().unwrap();
    assert_eq!((pl_cur.paragraphs.as_ptr(), pl_cur.lazy.as_ref().unwrap().cost_stats.0), (ptr0, pl_cur.id));
    let moved = ts.fill_paragraphs_in_place(&mut pl_cur, std::time::Duration::MAX, (8.0 * lh, 8.0 * lh), 0.0).expect("fill small run");
    assert!(!moved && pl_cur.paragraphs.as_ptr() == ptr0, "next fill_paragraphs_in_place must not reallocate");
    assert_pending_parity(&pl_cur, &doc, style, scale, max_w, "after-zero-realloc-fill");

    let rtl_at = doc.find("rtl-flip target line").unwrap();
    let rtl_pre = pl_cur.resolved_paragraphs().position(|p| p.start_byte() == rtl_at).unwrap();
    assert!(!pl_cur.paragraphs[rtl_pre].is_shaped() && !pl_cur.paragraphs[rtl_pre + 1].is_shaped());
    doc.replace_range(rtl_at..rtl_at, "مرحبا ");
    hash = note_splice_edit(&doc, model, rev, hash, rtl_at, 0, "مرحبا ".len());
    rev += 1;
    let TextLayout::Paragraphs(pl_rtl) = ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_cur))) else { panic!("expected rtl pl"); };
    assert_pending_parity(&pl_rtl, &doc, style, scale, max_w, "rtl-flip-fallback");
    let filled_rtl = finish_fill(&mut local_text_system(), pl_rtl);
    let rtl_pi = filled_rtl.resolved_paragraphs().position(|p| p.start_byte() == rtl_at).unwrap();
    assert_eq!((filled_rtl.paragraphs[rtl_pi].flow(), filled_rtl.paragraphs[rtl_pi + 1].flow()), (Flow::Rtl, Flow::Rtl));
    let _ = (rev, hash);

    // 2. Min-content probe Some(0.0) excludes 1-line waiting splice and keeps the line deferred.
    let (mut min_doc, _) = build_doc_with_sep(80, "\n", |i| match i { 19 | 21 => String::new(), 20 => "min-content target".into(), _ => format!("min line {i:02} body") });
    let mut ts_min = local_text_system();
    let h_min0 = keying::fx_hash_bytes(min_doc.as_bytes());
    ParagraphLayout::note_edit_hint(min_doc.as_ptr().addr(), min_doc.len(), 74732, 1, h_min0, None);
    let TextLayout::Paragraphs(pl_min0) = ts_min.layout_text_owned(&editor_input(&min_doc, &[], style), true, scale, Some(0.0), Alignment::Start, None) else { panic!("expected min pl"); };
    let min_at = min_doc.find("min-content target").unwrap();
    let min_pi = pl_min0.resolved_paragraphs().position(|p| p.start_byte() == min_at).unwrap();
    assert!(!pl_min0.paragraphs[min_pi].is_shaped() && pl_min0.paragraphs[min_pi].lines == 1);
    min_doc.insert(min_at + 4, 'Z');
    let _ = note_splice_edit(&min_doc, 74732, 1, h_min0, min_at + 4, 0, 1);
    let shaped_min_before = ts_min.shaped;
    let TextLayout::Paragraphs(pl_min1) = ts_min.layout_text_owned(&editor_input(&min_doc, &[], style), true, scale, Some(0.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_min0))) else { panic!("expected min pl1"); };
    let min_pi1 = pl_min1.resolved_paragraphs().position(|p| p.start_byte() == min_at).unwrap();
    assert_eq!(ts_min.shaped, shaped_min_before, "Some(0.0) must not eagerly shape waiting line");
    assert!(!pl_min1.paragraphs[min_pi1].is_shaped(), "Some(0.0) must keep edited line waiting");
    assert_pending_parity(&pl_min1, &min_doc, style, scale, Some(0.0), "min-content-0.0");

    // 3. Last-waiting-record transition clears `lazy` (`!next.waiting()`) for both <=512 and >512 docs.
    for (count, target_idx, expect_inplace) in [(60usize, 20usize, true), (580usize, 280usize, false)] {
        let (mut last_doc, _) = build_doc_with_sep(count, "\n", |i| if i == target_idx { "sole pending line".into() } else { format!("café Ω shaped {i:03}") });
        let mut ts_last = local_text_system();
        let (m, h_last0) = (74733 + count as u64, keying::fx_hash_bytes(last_doc.as_bytes()));
        ParagraphLayout::note_edit_hint(last_doc.as_ptr().addr(), last_doc.len(), m, 1, h_last0, None);
        let TextLayout::Paragraphs(pl_last0) = ts_last.layout_text_owned(&editor_input(&last_doc, &[], style), true, scale, max_w, Alignment::Start, None) else { panic!("expected last pl"); };
        assert!(pl_last0.waiting() && pl_last0.paragraphs.iter().filter(|p| !p.is_shaped()).count() == 1);
        let (ptr_last, at_last) = (pl_last0.paragraphs.as_ptr(), last_doc.find("sole pending line").unwrap() + 4);
        last_doc.insert(at_last, '!');
        let _ = note_splice_edit(&last_doc, m, 1, h_last0, at_last, 0, 1);
        let shaped_last_before = ts_last.shaped;
        let TextLayout::Paragraphs(pl_last1) = ts_last.layout_text_owned(&editor_input(&last_doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_last0))) else { panic!("expected last pl1"); };
        assert!(!pl_last1.waiting() && pl_last1.lazy.is_none() && ts_last.shaped - shaped_last_before == 1);
        if expect_inplace { assert_eq!(pl_last1.paragraphs.as_ptr(), ptr_last, "<=512 last waiting must splice in place"); }
        assert_pending_parity(&pl_last1, &last_doc, style, scale, max_w, &format!("last-waiting-{count}"));
    }
}

// ---------------------------------------------------------------------------------------------
// Group 6: Eager edit newline cap (8..=27 newlines splice, >=28 defer, exclusions, BiDi fallback)
// ---------------------------------------------------------------------------------------------

#[test]
fn eager_edit_newline_cap_unit_and_exclusions() {
    let style = TextStyle::new(14.0, 400.0);
    let mono_style = TextStyle::new(14.0, 400.0).mono();
    let mut ts = local_text_system();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let plain = editor_input("hello", &[], style);
    let wrap_any = TextInput { wrap_anywhere: true, ..plain };
    let by_line = TextInput { by_line: true, ..editor_input("hello", &[], mono_style) };

    assert_eq!(splice::eager_edit_newline_cap(&plain, true, Some(320.0), Some(ascii.as_ref())), EAGER_START + EAGER_END);
    assert_eq!(splice::eager_edit_newline_cap(&plain, true, Some(320.0), None), EAGER_START + EAGER_END);
    assert_eq!(splice::eager_edit_newline_cap(&wrap_any, true, Some(320.0), Some(ascii.as_ref())), EAGER_START + EAGER_END);
    assert_eq!(splice::eager_edit_newline_cap(&plain, false, Some(320.0), Some(ascii.as_ref())), LAZY_MIN);
    assert_eq!(splice::eager_edit_newline_cap(&by_line, true, Some(320.0), Some(ascii.as_ref())), LAZY_MIN);
    assert_eq!(splice::eager_edit_newline_cap(&plain, true, None, Some(ascii.as_ref())), LAZY_MIN);
    assert_eq!(splice::eager_edit_newline_cap(&plain, true, Some(0.0), Some(ascii.as_ref())), LAZY_MIN);
    assert_eq!(splice::eager_edit_newline_cap(&wrap_any, true, Some(0.0), Some(ascii.as_ref())), LAZY_MIN);
    assert_eq!(splice::eager_edit_newline_cap(&plain, true, Some(-1.0), Some(ascii.as_ref())), LAZY_MIN);
    assert_eq!(splice::eager_edit_newline_cap(&plain, true, Some(f32::NAN), Some(ascii.as_ref())), LAZY_MIN);

    fn mk<'a>(d: &'a str, by_line: bool, st: TextStyle) -> TextInput<'a> { TextInput { by_line, ..editor_input(d, &[], st) } }
    let paste8: String = (0..8).map(|i| format!("paste {i:02} ascii\n")).collect();
    // 1. `by_line`, 2. indefinite width (`None`), 3. narrow min-content (`Some(0.0)`) keep `LAZY_MIN` (8).
    for (label, is_by_line, st, max_w, edit_line) in [
        ("by-line", true, mono_style, Some(460.0), 1usize),
        ("indefinite", false, style, None, 1usize),
        ("narrow-0.0", false, style, Some(0.0), 0usize),
    ] {
        let (mut doc, ranges) = build_doc_with_sep(60, "\n", |i| {
            if i == 0 && max_w == Some(0.0) { "café head line 00".into() } else { format!("line {i:03} payload") }
        });
        let mut ts_c = local_text_system();
        let (model, h0) = (73220 + edit_line as u64 + u64::from(is_by_line) * 10, keying::fx_hash_bytes(doc.as_bytes()));
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, h0, None);
        let pl0 = expect_pl(ts_c.layout_text_owned(&mk(&doc, is_by_line, st), true, 1.0, max_w, Alignment::Start, None), label);
        assert!(pl0.waiting() && pl0.paragraphs[edit_line].is_shaped(), "{label}: target line must be shaped");
        let at = ranges[edit_line].0 + 5;
        doc.insert_str(at, &paste8);
        let _ = note_splice_edit(&doc, model, 1, h0, at, 0, paste8.len());
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts_c.layout_text_owned(&mk(&doc, is_by_line, st), true, 1.0, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), label);
        assert!(layout::take_staged_found_stats().0 > 0, "{label}: 8-newline paste must fall back at LAZY_MIN");
        let filled_inc = finish_fill(&mut local_text_system(), pl1);
        let mut cold_ts = local_text_system();
        let cold_raw = expect_pl(cold_ts.layout_text(&mk(&doc, is_by_line, st), true, 1.0, max_w, Alignment::Start, None), label);
        assert_layouts_bit_exact(&filled_inc, &finish_fill(&mut cold_ts, cold_raw), label);
    }
}

#[test]
fn eager_paste_8_to_27_newlines_splices_and_28_newlines_defers() {
    let style = TextStyle::new(14.0, 400.0);
    let (scale, max_w) = (1.0f32, Some(460.0));

    // 1. Waiting 300-line doc: 8-, 20- (~2 KiB), and 27-newline pastes stay on O(dirty) splice.
    for newlines in [8usize, 20, 27] {
        let (mut doc, ranges) = build_doc_with_sep(300, "\n", |i| format!("line {i:04} base payload"));
        let mut ts = local_text_system();
        let (model, h0) = (73221 + newlines as u64, keying::fx_hash_bytes(doc.as_bytes()));
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, h0, None);
        let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "waiting-base");
        assert!(pl0.waiting());
        let (head_rc, tail_rc) = (pl0.paragraphs[0].layout.clone(), pl0.paragraphs.last().unwrap().layout.clone());
        let pad = "abcd ".repeat(16);
        let paste: String = (0..newlines).map(|i| format!("pasted {i:02} {pad}\n")).collect();
        if newlines == 20 { assert!(paste.len() >= 1800, "20-newline paste should be ~2 KiB"); }
        let at = ranges[2].0 + 5;
        doc.insert_str(at, &paste);
        let _ = note_splice_edit(&doc, model, 1, h0, at, 0, paste.len());
        let shaped_before = ts.shaped;
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "waiting-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "waiting {newlines}-newline paste must stay on O(dirty) splice");
        assert!(ts.shaped - shaped_before <= newlines as u32 + 1, "must shape only dirty lines");
        assert!(pl1.waiting() && Rc::ptr_eq(&pl1.paragraphs[0].layout, &head_rc) && Rc::ptr_eq(&pl1.paragraphs.last().unwrap().layout, &tail_rc));
        assert_pending_parity(&pl1, &doc, style, scale, max_w, &format!("waiting-paste-{newlines}"));
    }

    // 2. Settled doc boundary: 27 newlines splices eagerly; 28 newlines splices & defers line j=4.
    for (newlines, expect_waiting) in [(27usize, false), (28usize, true)] {
        let (mut doc, ranges) = build_doc_with_sep(40, "\n", |i| format!("café settled Ω line {i:02}"));
        let mut ts = local_text_system();
        let (model, h0) = (732250 + newlines as u64, keying::fx_hash_bytes(doc.as_bytes()));
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, h0, None);
        let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), "settled-base");
        assert!(!pl0.waiting() && pl0.lazy.is_none());
        let (head_rc, tail_rc) = (pl0.paragraphs[0].layout.clone(), pl0.paragraphs.last().unwrap().layout.clone());
        let paste: String = (0..newlines).map(|i| format!("pasted line {i:02} ascii payload\n")).collect();
        let at = ranges[10].0 + "café settled ".len();
        doc.insert_str(at, &paste);
        let _ = note_splice_edit(&doc, model, 1, h0, at, 0, paste.len());
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "settled-paste");
        let staged = layout::take_staged_found_stats().0;
        assert_eq!(staged, 0, "settled {newlines}-newline paste must stay on O(dirty) splice (staged={staged})");
        assert_eq!(pl1.waiting(), expect_waiting, "settled {newlines}-newline deferral mismatch");
        assert!(Rc::ptr_eq(&pl1.paragraphs[0].layout, &head_rc) && Rc::ptr_eq(&pl1.paragraphs.last().unwrap().layout, &tail_rc));
        assert_pending_parity(&pl1, &doc, style, scale, max_w, &format!("settled-paste-{newlines}"));
    }
}

#[test]
fn eager_paste_8_to_27_newlines_bidi_flip_into_waiting_tail_falls_back() {
    let style = TextStyle::new(14.0, 400.0);
    let (scale, max_w) = (1.0f32, Some(460.0));

    // 1. 12-newline paste ending with strong RTL immediately falls back both when line 1 is a shaped
    //    strong-LTR paragraph (where bounded convergence would otherwise succeed in 1 step!) and when
    //    the tail is all neutral waiting runs (which `lay_out_paragraphs` defers in `Flow::Rtl`).
    let paste = format!("{}مرحبا بالعالم ", (0..12).map(|i| format!("paste ltr line {i:02}\n")).collect::<String>());
    for (restore_ltr, model, label) in [(true, 732289u64, "bidi-flip-shaped-ltr-restore"), (false, 732290u64, "bidi-flip-neutral-waiting-tail")] {
        let (mut doc, _) = build_doc_with_sep(160, "\n", |i| match i {
            0 => "hello head".into(),
            1 if restore_ltr => "still ltr shaped".into(),
            _ => format!("12345 {i:04} 67890"),
        });
        let mut ts = local_text_system();
        let h0 = keying::fx_hash_bytes(doc.as_bytes());
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, h0, None);
        let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, None), label);
        assert!(pl0.waiting() && pl0.paragraphs[1].is_shaped() && pl0.paragraphs.iter().all(|p| p.flow() == Flow::Ltr));
        doc.replace_range(0.."hello".len(), &paste);
        let _ = note_splice_edit(&doc, model, 1, h0, 0, "hello".len(), paste.len());
        let shaped_before = ts.shaped;
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), label);
        assert!(layout::take_staged_found_stats().0 > 0, "{label}: immediate fallback guard must fire");
        assert!(pl1.waiting() && ts.shaped - shaped_before < 50, "{label}: tail must keep waiting runs");
        let tail_flow = if restore_ltr { Flow::Ltr } else { Flow::Rtl };
        assert_eq!(pl1.paragraphs[12].flow(), Flow::Rtl, "{label}: pasted RTL line must be Flow::Rtl");
        assert!(pl1.paragraphs[13..].iter().all(|p| p.flow() == tail_flow), "{label}: tail flow mismatch");
        assert_pending_parity(&pl1, &doc, style, scale, max_w, label);
    }

    // 2. Same 12-newline RTL paste at EOF (`tail_start == ps.len()`) has no tail and stays on splice.
    let (mut eof_doc, _) = build_doc_with_sep(160, "\n", |i| format!("line {i:04} ltr tail"));
    let mut ts_eof = local_text_system();
    let h_eof = keying::fx_hash_bytes(eof_doc.as_bytes());
    ParagraphLayout::note_edit_hint(eof_doc.as_ptr().addr(), eof_doc.len(), 732291, 1, h_eof, None);
    let pl_eof0 = expect_pl(ts_eof.layout_text_owned(&editor_input(&eof_doc, &[], style), true, scale, max_w, Alignment::Start, None), "eof-base");
    assert!(pl_eof0.waiting());
    let at_eof = eof_doc.len();
    let eof_paste = format!("\n{}مرحبا", (0..11).map(|i| format!("eof ltr line {i:02}\n")).collect::<String>());
    eof_doc.push_str(&eof_paste);
    let _ = note_splice_edit(&eof_doc, 732291, 1, h_eof, at_eof, 0, eof_paste.len());
    let _ = layout::take_staged_found_stats();
    let pl_eof1 = expect_pl(ts_eof.layout_text_owned(&editor_input(&eof_doc, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl_eof0))), "eof-rtl");
    assert_eq!(layout::take_staged_found_stats().0, 0, "EOF 12-newline RTL paste has no tail and must stay on splice");
    assert!(pl_eof1.waiting() && pl_eof1.paragraphs.last().unwrap().flow() == Flow::Rtl);
    assert_pending_parity(&pl_eof1, &eof_doc, style, scale, max_w, "eof-rtl-12-newline-paste");
}
