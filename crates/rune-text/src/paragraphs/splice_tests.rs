use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn plain_para_input<'a>(content: &'a str, style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn para_input<'a>(
    content: &'a str,
    spans: &'a [Span],
    style: TextStyle,
    dir: TextDir,
    wrap_anywhere: bool,
) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir,
        wrap_anywhere,
        ..TextInput::plain(content, spans, style)
    }
}

fn build_lines_doc(count: usize, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push('\n');
        }
        let start = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((start, doc.len()));
    }
    (doc, ranges)
}

fn finish_fill(ts: &mut TextSystem, pl: Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if !pl.waiting() {
        return pl;
    }
    ts.fill_paragraphs(&pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("waiting paragraphs fill")
        .0
}

fn build_partially_filled_direct_editor(
    ts: &mut TextSystem,
    doc: &str,
    ranges: &[(usize, usize)],
    style: TextStyle,
    model: u64,
    fill_lines: std::ops::RangeInclusive<usize>,
) -> (Rc<ParagraphLayout>, u64) {
    let h0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, h0, None);
    let TextLayout::Paragraphs(pl0) =
        ts.layout_text(&plain_para_input(doc, style), true, 1.0, Some(240.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl0.waiting(), "initial large direct editor layout must leave interior lines waiting");
    assert!(
        pl0.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev == Some(1) && k.model_id == Some(model)),
        "direct editor layout should omit Keyed::content and carry edit hint metadata"
    );
    assert!(pl0.lazy.is_some());

    let line_h = pl0.waiting_ascii().expect("waiting ascii").height;
    let rows = ((*fill_lines.start() as f32 + 0.5) * line_h, (*fill_lines.end() as f32 + 0.5) * line_h);
    let (pl_partial, moved) = ts
        .fill_paragraphs(&pl0, std::time::Duration::MAX, rows, 0.0)
        .expect("partial fill should shape middle window");
    assert!(!moved, "filling plain ASCII waiting lines must not shift heights");
    assert!(pl_partial.waiting(), "partial fill must leave other interior lines waiting");
    assert!(pl_partial.lazy.is_some());
    for line_idx in fill_lines {
        let (s, e) = ranges[line_idx];
        assert!(
            pl_partial.paragraphs.iter().any(|p| p.start_byte() == s && p.end_byte() == e && p.is_shaped()),
            "line {line_idx} should be shaped after partial fill"
        );
    }
    (pl_partial, h0)
}

fn note_enter_backspace_gap(doc: &str, model: u64, h0: u64, edit_at: usize) {
    let mut with_enter = String::with_capacity(doc.len() + 1);
    with_enter.push_str(&doc[..edit_at]);
    with_enter.push('\n');
    with_enter.push_str(&doc[edit_at..]);
    let h_enter = keying::fx_hash_bytes(with_enter.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model,
        3,
        h0,
        Some((2, 3, h_enter, h0, edit_at as u32, 1, 0)),
    );
}

fn assert_layouts_identical(inc: &ParagraphLayout, cold: &ParagraphLayout) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len());
    assert_eq!(inc.height.to_bits(), cold.height.to_bits());
    assert_eq!(inc.width.to_bits(), cold.width.to_bits());
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits());
    for (i, (a, b)) in inc.paragraphs.iter().zip(&cold.paragraphs).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "para {i} byte range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "para {i} height");
        assert_eq!(a.line_offset, b.line_offset, "para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "para {i} flow");
    }
}

#[test]
fn splice_single_char_edit_matches_cold_build_and_skips_tail_shift() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(600.0);

    let mut ts = TextSystem::default();
    let model = 42u64;
    let doc0 = String::from("para zero\npara one\npara two\npara three\npara four\npara five");
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
    let tl0 = ts.layout_text(&plain_para_input(&doc0, style), true, scale, max_w, Alignment::Start, None);
    let TextLayout::Paragraphs(pl0) = tl0 else { panic!("expected ParagraphLayout") };
    assert!(pl0.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev == Some(1) && k.model_id == Some(model)));

    // Single-char edit inside paragraph 2 (`"para two"` -> `"para tXwo"`): height and lines unchanged.
    let mut doc1 = doc0.clone();
    let edit_at = doc0.find("two").unwrap() + 1;
    doc1.insert(edit_at, 'X');
    let h1 = keying::fx_hash_bytes(doc1.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc1.as_ptr().addr(),
        doc1.len(),
        model,
        2,
        h1,
        Some((1, 2, h0, h1, edit_at as u32, 0, 1)),
    );
    let shaped_before = ts.shaped;
    let tl1 = ts.layout_text(
        &plain_para_input(&doc1, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl0.clone())),
    );
    let TextLayout::Paragraphs(pl1) = tl1 else { panic!("expected ParagraphLayout") };
    assert_eq!(ts.shaped - shaped_before, 1, "only the edited paragraph should be reshaped");
    assert!(pl1.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev == Some(2)));
    for i in [0usize, 1, 3, 4, 5] {
        assert!(Rc::ptr_eq(&pl0.paragraphs[i].layout, &pl1.paragraphs[i].layout), "para {i} layout reused");
        assert_eq!(pl0.paragraphs[i].y.to_bits(), pl1.paragraphs[i].y.to_bits(), "para {i} y unchanged");
        assert_eq!(pl0.paragraphs[i].line_offset, pl1.paragraphs[i].line_offset, "para {i} line_offset unchanged");
    }

    let mut cold_ts = TextSystem::default();
    let TextLayout::Paragraphs(cold1) =
        cold_ts.layout_text(&plain_para_input(&doc1, style), true, scale, max_w, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert_layouts_identical(&pl1, &cold1);

    // Insert a newline inside paragraph 2: height and visual lines grow, tail y & line_offset shift cleanly.
    let mut doc2 = doc1.clone();
    doc2.insert(edit_at + 1, '\n');
    let h2 = keying::fx_hash_bytes(doc2.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc2.as_ptr().addr(),
        doc2.len(),
        model,
        3,
        h2,
        Some((2, 3, h1, h2, (edit_at + 1) as u32, 0, 1)),
    );
    let tl2 = ts.layout_text(
        &plain_para_input(&doc2, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl1.clone())),
    );
    let TextLayout::Paragraphs(pl2) = tl2 else { panic!("expected ParagraphLayout") };
    let mut cold_ts2 = TextSystem::default();
    let TextLayout::Paragraphs(cold2) =
        cold_ts2.layout_text(&plain_para_input(&doc2, style), true, scale, max_w, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert_layouts_identical(&pl2, &cold2);

    // Delete the newline back: height shrinks and matches cold build bit-for-bit.
    let mut doc3 = doc2.clone();
    doc3.remove(edit_at + 1);
    let h3 = keying::fx_hash_bytes(doc3.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc3.as_ptr().addr(),
        doc3.len(),
        model,
        4,
        h3,
        Some((3, 4, h2, h3, (edit_at + 1) as u32, 1, 0)),
    );
    let tl3 = ts.layout_text(
        &plain_para_input(&doc3, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl2.clone())),
    );
    let TextLayout::Paragraphs(pl3) = tl3 else { panic!("expected ParagraphLayout") };
    assert_layouts_identical(&pl3, &cold1);
}

/// Regression test: direct mutation of `pub TextEdit.text` from `"a\nb\nc"` (5 B) to
/// `"a\n€"` (5 B, multi-byte UTF-8) followed by appending `"!"` must never panic on invalid
/// UTF-8 slice boundaries and must match a cold build identically.
#[test]
fn splice_rejects_stale_hint_after_direct_multibyte_text_mutation() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = Some(400.0);
    let model = 99u64;

    let mut ts = TextSystem::default();
    let doc0 = String::from("a\nb\nc");
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 0, h0, None);
    let TextLayout::Paragraphs(pl0) =
        ts.layout_text(&plain_para_input(&doc0, style), true, scale, max_w, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };

    // Simulate direct external assignment `edit.text = "a\n€".into()` (same 5-byte length,
    // rev unchanged at 0) followed by `edit.insert("!")` at byte 5.
    let direct = String::from("a\n€");
    let h_direct = keying::fx_hash_bytes(direct.as_bytes());
    let doc1 = String::from("a\n€!");
    let h1 = keying::fx_hash_bytes(doc1.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc1.as_ptr().addr(),
        doc1.len(),
        model,
        1,
        h1,
        Some((0, 1, h_direct, h1, 5, 0, 1)),
    );
    let TextLayout::Paragraphs(pl1) = ts.layout_text(
        &plain_para_input(&doc1, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl0)),
    ) else {
        panic!("expected ParagraphLayout");
    };

    let mut cold_ts = TextSystem::default();
    let TextLayout::Paragraphs(cold1) =
        cold_ts.layout_text(&plain_para_input(&doc1, style), true, scale, max_w, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert_layouts_identical(&pl1, &cold1);
}

#[test]
fn rebreak_unfinished_direct_editor_after_revision_gap_retains_filled_paragraphs() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let model = 101u64;
    let total_lines = 120usize;
    let (doc, ranges) = build_lines_doc(total_lines, |i| format!("short line {i:03}"));

    let mut ts = local_text_system();
    let (pl_partial, h0) = build_partially_filled_direct_editor(&mut ts, &doc, &ranges, style, model, 25..=30);
    let shaped_count_before = pl_partial.paragraphs.iter().filter(|p| p.is_shaped()).count();
    let waiting_lines_before: usize = pl_partial
        .paragraphs
        .iter()
        .filter(|p| !p.is_shaped())
        .map(|p| p.lines as usize)
        .sum();
    assert_eq!(shaped_count_before + waiting_lines_before, total_lines);

    // Simulate Enter (rev 1 -> 2) then Backspace (rev 2 -> 3) before the resize layout pass.
    note_enter_backspace_gap(&doc, model, h0, ranges[0].1);

    // 1. Widening 240 -> 320 retains all previously filled paragraphs and waiting runs with 0 fresh shaping.
    let shaped_before_wide = ts.shaped;
    let TextLayout::Paragraphs(pl_wide) = ts.layout_text(
        &plain_para_input(&doc, style),
        true,
        scale,
        Some(320.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_partial.clone())),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(
        ts.shaped - shaped_before_wide,
        0,
        "widening after Enter+Backspace revision gap must retain filled paragraphs with 0 fresh shaping"
    );
    assert!(pl_wide.waiting(), "still-waiting lines must stay deferred when widening");
    assert_eq!(
        pl_wide.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        shaped_count_before,
        "all previously filled paragraphs must remain shaped after widening"
    );
    for line_idx in 25..=30 {
        let (s, e) = ranges[line_idx];
        assert!(
            pl_wide.paragraphs.iter().any(|p| p.start_byte() == s && p.end_byte() == e && p.is_shaped()),
            "filled middle line {line_idx} must remain shaped after widening"
        );
    }

    // 2. Narrowing 240 -> 40 rebreaks already-shaped paragraphs with 0 fresh shaping while
    //    revalidating waiting lines bit-exact against a cold build.
    let shaped_before_narrow = ts.shaped;
    let TextLayout::Paragraphs(pl_narrow) = ts.layout_text(
        &plain_para_input(&doc, style),
        true,
        scale,
        Some(40.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_partial.clone())),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert!(!pl_narrow.waiting(), "waiting lines that wrap at 40px must be revalidated and shaped");
    assert_eq!(
        (ts.shaped - shaped_before_narrow) as usize,
        waiting_lines_before,
        "narrowing must rebreak all already-shaped paragraphs with 0 fresh shaping and shape only revalidated waiting lines"
    );
    assert!(pl_narrow.height > pl_partial.height, "narrowing to 40px must wrap lines");

    let mut cold_ts_narrow = local_text_system();
    let TextLayout::Paragraphs(cold_narrow) =
        cold_ts_narrow.layout_text(&plain_para_input(&doc, style), true, scale, Some(40.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert_layouts_identical(&pl_narrow, &cold_narrow);

    let mut cold_ts_wide = local_text_system();
    let TextLayout::Paragraphs(cold_wide) =
        cold_ts_wide.layout_text(&plain_para_input(&doc, style), true, scale, Some(320.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    let filled_wide = finish_fill(&mut ts, pl_wide);
    let filled_cold_wide = finish_fill(&mut cold_ts_wide, cold_wide);
    assert_layouts_identical(&filled_wide, &filled_cold_wide);
}

#[test]
fn rebreak_unfinished_direct_editor_same_length_replacement_does_not_falsely_reuse() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let model = 102u64;
    let (doc0, ranges) = build_lines_doc(120, |i| format!("short line {i:03}"));

    let mut ts = local_text_system();
    let (pl_partial, h0) = build_partially_filled_direct_editor(&mut ts, &doc0, &ranges, style, model, 25..=30);
    let (mid_s, mid_e) = ranges[27];
    let old_mid_key = pl_partial
        .paragraphs
        .iter()
        .find(|p| p.start_byte() == mid_s && p.end_byte() == mid_e)
        .expect("filled middle paragraph")
        .key;

    let mut doc_mod = doc0.clone();
    doc_mod.replace_range(mid_s..mid_s + "short line".len(), "short linX");
    assert_eq!(doc_mod.len(), doc0.len());
    let h_mod = keying::fx_hash_bytes(doc_mod.as_bytes());

    // Case A: revision gap with updated hash (`h_mod != h0`).
    ParagraphLayout::note_edit_hint(
        doc_mod.as_ptr().addr(),
        doc_mod.len(),
        model,
        3,
        h_mod,
        Some((2, 3, h0, h_mod, (mid_s + 9) as u32, 1, 1)),
    );
    let TextLayout::Paragraphs(pl_mod) = ts.layout_text(
        &plain_para_input(&doc_mod, style),
        true,
        scale,
        Some(320.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_partial)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    let filled_mod = finish_fill(&mut ts, pl_mod);

    let mut cold_ts = local_text_system();
    let TextLayout::Paragraphs(cold_mod) =
        cold_ts.layout_text(&plain_para_input(&doc_mod, style), true, scale, Some(320.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    let filled_cold = finish_fill(&mut cold_ts, cold_mod);
    assert_layouts_identical(&filled_mod, &filled_cold);
    assert_ne!(
        filled_mod.paragraphs[27].key, old_mid_key,
        "replaced middle paragraph must not reuse stale layout key"
    );

    // Case B: stale hint carrying `h0` (simulated hash collision / out-of-band mutation) must still
    // be rejected by exact byte equality against `lazy.content`.
    let mut ts_stale = local_text_system();
    let (pl_partial_b, _) = build_partially_filled_direct_editor(&mut ts_stale, &doc0, &ranges, style, model + 10, 25..=30);
    ParagraphLayout::note_edit_hint(doc_mod.as_ptr().addr(), doc_mod.len(), model + 10, 4, h0, None);
    let TextLayout::Paragraphs(pl_stale) = ts_stale.layout_text(
        &plain_para_input(&doc_mod, style),
        true,
        scale,
        Some(320.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_partial_b)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    let filled_stale = finish_fill(&mut ts_stale, pl_stale);
    assert_layouts_identical(&filled_stale, &filled_cold);
    assert_ne!(filled_stale.paragraphs[27].key, old_mid_key);
}

#[test]
fn rebreak_unfinished_direct_editor_respects_layout_span_changes() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let model = 103u64;
    let (doc, ranges) = build_lines_doc(120, |i| format!("short line {i:03}"));

    let mut ts = local_text_system();
    let (pl_partial, h0) = build_partially_filled_direct_editor(&mut ts, &doc, &ranges, style, model, 25..=30);
    let (mid_s, mid_e) = ranges[27];
    let old_mid_key = pl_partial
        .paragraphs
        .iter()
        .find(|p| p.start_byte() == mid_s && p.end_byte() == mid_e)
        .expect("filled middle paragraph")
        .key;

    note_enter_backspace_gap(&doc, model, h0, ranges[0].1);

    let spans = [Span::new(mid_s, mid_e).bold()];
    let shaped_before = ts.shaped;
    let TextLayout::Paragraphs(pl_spanned) = ts.layout_text(
        &para_input(&doc, &spans, style, TextDir::Plaintext(Some(Flow::Ltr)), false),
        true,
        scale,
        Some(320.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_partial)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(
        ts.shaped - shaped_before,
        1,
        "adding a layout-affecting bold span on one filled middle paragraph must reshape only that paragraph"
    );
    assert!(pl_spanned.waiting(), "unaffected waiting lines must remain deferred");
    for line_idx in 25..=30 {
        let (s, e) = ranges[line_idx];
        assert!(
            pl_spanned.paragraphs.iter().any(|p| p.start_byte() == s && p.end_byte() == e && p.is_shaped()),
            "filled middle line {line_idx} must remain shaped"
        );
    }

    let filled_spanned = finish_fill(&mut ts, pl_spanned);
    let mut cold_ts = local_text_system();
    let TextLayout::Paragraphs(cold_spanned) = cold_ts.layout_text(
        &para_input(&doc, &spans, style, TextDir::Plaintext(Some(Flow::Ltr)), false),
        true,
        scale,
        Some(320.0),
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    let filled_cold = finish_fill(&mut cold_ts, cold_spanned);
    assert_layouts_identical(&filled_spanned, &filled_cold);
    assert_ne!(
        filled_spanned.paragraphs[27].key, old_mid_key,
        "bold span must invalidate the affected middle paragraph key"
    );
}

#[test]
fn rebreak_unfinished_direct_editor_rejects_incompatible_direction_or_style() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let model = 104u64;
    let (doc, ranges) = build_lines_doc(120, |i| format!("wordtoken_{i:03}"));

    let mut ts = local_text_system();
    let (pl_partial, h0) = build_partially_filled_direct_editor(&mut ts, &doc, &ranges, style, model, 25..=30);
    note_enter_backspace_gap(&doc, model, h0, ranges[0].1);

    // 1. Direction change: Ltr -> Rtl must reject lazy rebreak reuse and match cold build bit-for-bit.
    let TextLayout::Paragraphs(pl_rtl) = ts.layout_text(
        &para_input(&doc, &[], style, TextDir::Fixed(Flow::Rtl), false),
        true,
        scale,
        Some(320.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_partial.clone())),
    ) else {
        panic!("expected ParagraphLayout");
    };
    let filled_rtl = finish_fill(&mut ts, pl_rtl);
    let mut cold_ts_rtl = local_text_system();
    let TextLayout::Paragraphs(cold_rtl) = cold_ts_rtl.layout_text(
        &para_input(&doc, &[], style, TextDir::Fixed(Flow::Rtl), false),
        true,
        scale,
        Some(320.0),
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    let filled_cold_rtl = finish_fill(&mut cold_ts_rtl, cold_rtl);
    assert_layouts_identical(&filled_rtl, &filled_cold_rtl);
    assert!(filled_rtl.paragraphs.iter().all(|p| p.flow() == Flow::Rtl));

    // 2. Style change: wrap_anywhere false -> true must reject lazy rebreak reuse and match cold build bit-for-bit.
    let TextLayout::Paragraphs(pl_wrap) = ts.layout_text(
        &para_input(&doc, &[], style, TextDir::Plaintext(Some(Flow::Ltr)), true),
        true,
        scale,
        Some(40.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_partial)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    let filled_wrap = finish_fill(&mut ts, pl_wrap);
    let mut cold_ts_wrap = local_text_system();
    let TextLayout::Paragraphs(cold_wrap) = cold_ts_wrap.layout_text(
        &para_input(&doc, &[], style, TextDir::Plaintext(Some(Flow::Ltr)), true),
        true,
        scale,
        Some(40.0),
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    let filled_cold_wrap = finish_fill(&mut cold_ts_wrap, cold_wrap);
    assert_layouts_identical(&filled_wrap, &filled_cold_wrap);
    assert!(
        filled_wrap.paragraphs.iter().any(|p| p.layout.len() > 1),
        "wrap_anywhere at 40px must break long unspaced tokens across multiple lines"
    );
}

#[test]
fn splice_o1_head_y_and_fractional_scale_match_cold_build_bit_for_bit() {
    let style = TextStyle::new(14.0, 400.0);
    let max_w = Some(260.0);

    for (idx, scale) in [1.0f32, 2.0, 1.25, 1.333_333_4, 1.5].into_iter().enumerate() {
        let model = 200u64 + idx as u64;
        let mut ts = local_text_system();
        let mut doc = (0..18)
            .map(|i| {
                if i % 4 == 0 {
                    format!("Wrapped paragraph {i:02} with enough words to break onto multiple visual lines at narrow width")
                } else {
                    format!("Short line {i:02}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut rev = 1u64;
        let mut prev_h = keying::fx_hash_bytes(doc.as_bytes());
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, prev_h, None);
        let TextLayout::Paragraphs(mut pl) =
            ts.layout_text(&plain_para_input(&doc, style), true, scale, max_w, Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };

        // Edit near middle, split with newline, and delete back — verify exact y / y_frac parity.
        let pos = doc.find("Short line 11").unwrap() + 5;
        for (at, remove, insert) in [
            (pos, 0usize, "X"),
            (pos + 1, 0, "\n"),
            (pos + 1, 1, ""),
            (doc.len(), 0, " tail"),
        ] {
            let mut next = doc.clone();
            next.replace_range(at..at + remove, insert);
            let next_h = keying::fx_hash_bytes(next.as_bytes());
            let next_rev = rev + 1;
            let cert_sk = 0x1000_0000_0000_0000u64 ^ next_h ^ (scale.to_bits() as u64);
            ParagraphLayout::note_edit_hint(
                next.as_ptr().addr(),
                next.len(),
                model,
                next_rev,
                next_h,
                Some((rev, next_rev, prev_h, next_h, at as u32, remove as u32, insert.len() as u32)),
            );
            ParagraphLayout::certify_edit_hint_shape(next.as_ptr().addr(), next.len(), next_h, cert_sk);
            let mut input = plain_para_input(&next, style);
            input.shape_key = Some(cert_sk);
            let TextLayout::Paragraphs(inc) = ts.layout_text(
                &input,
                true,
                scale,
                max_w,
                Alignment::Start,
                Some(&TextLayout::Paragraphs(pl.clone())),
            ) else {
                panic!("expected ParagraphLayout");
            };
            let mut cold_ts = local_text_system();
            let TextLayout::Paragraphs(cold) =
                cold_ts.layout_text(&plain_para_input(&next, style), true, scale, max_w, Alignment::Start, None)
            else {
                panic!("expected ParagraphLayout");
            };
            assert_layouts_identical(&inc, &cold);
            doc = next;
            rev = next_rev;
            prev_h = next_h;
            pl = inc;
        }
    }
}

#[test]
fn splice_top2_width_shrink_on_backspace_matches_cold_build() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0;
    let max_w = None; // Unwrapped so every character changes paragraph width directly.
    let model = 303u64;

    let mut ts = local_text_system();
    let mut doc = String::from(
        "short\nWWWWWWWWWWWWWWWWWWWW\nmedium\nMMMMMMMMMMMMMM\ntiny\nKKKKKKKK",
    );
    let mut rev = 1u64;
    let mut prev_h = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, rev, prev_h, None);
    let TextLayout::Paragraphs(mut pl) =
        ts.layout_text(&plain_para_input(&doc, style), true, scale, max_w, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    let k0 = pl.keyed.as_ref().expect("keyed");
    assert_eq!(k0.exact_int_y, pl.paragraphs.iter().all(|p| p.height.fract() == 0.0));
    assert_eq!(k0.width_top2.max_count, 1);
    assert!(k0.width_top2.max > k0.width_top2.second && k0.width_top2.second > 0.0);

    // Repeatedly Backspace the widest paragraph (`W`s) from above `M`s down below `M`s.
    let line_start = doc.find('W').unwrap();
    for step in 0..16 {
        let line_end = doc[line_start..].find('\n').map_or(doc.len(), |i| line_start + i);
        let del_at = line_end - 1;
        let mut next = doc.clone();
        next.remove(del_at);
        let next_h = keying::fx_hash_bytes(next.as_bytes());
        let next_rev = rev + 1;
        ParagraphLayout::note_edit_hint(
            next.as_ptr().addr(),
            next.len(),
            model,
            next_rev,
            next_h,
            Some((rev, next_rev, prev_h, next_h, del_at as u32, 1, 0)),
        );
        let TextLayout::Paragraphs(inc) = ts.layout_text(
            &plain_para_input(&next, style),
            true,
            scale,
            max_w,
            Alignment::Start,
            Some(&TextLayout::Paragraphs(pl.clone())),
        ) else {
            panic!("expected ParagraphLayout");
        };
        let mut cold_ts = local_text_system();
        let TextLayout::Paragraphs(cold) =
            cold_ts.layout_text(&plain_para_input(&next, style), true, scale, max_w, Alignment::Start, None)
        else {
            panic!("expected ParagraphLayout");
        };
        assert_layouts_identical(&inc, &cold);
        let inc_k = inc.keyed.as_ref().expect("keyed");
        let cold_k = cold.keyed.as_ref().expect("keyed");
        assert_eq!(inc_k.width_top2, cold_k.width_top2, "step {step}: width_top2 parity");
        assert_eq!(inc_k.full_width_top2, cold_k.full_width_top2, "step {step}: full_width_top2 parity");
        doc = next;
        rev = next_rev;
        prev_h = next_h;
        pl = inc;
    }

    // Tie-max case: make two paragraphs share the exact same max width, then shrink one.
    let mut tie = String::from("AAAAAAAAAA\nAAAAAAAAAA\nBBBB");
    let h_tie0 = keying::fx_hash_bytes(tie.as_bytes());
    ParagraphLayout::note_edit_hint(tie.as_ptr().addr(), tie.len(), model + 1, 1, h_tie0, None);
    let TextLayout::Paragraphs(pl_tie0) =
        ts.layout_text(&plain_para_input(&tie, style), true, scale, max_w, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(pl_tie0.keyed.as_ref().unwrap().width_top2.max_count, 2);
    tie.remove(9);
    let h_tie1 = keying::fx_hash_bytes(tie.as_bytes());
    ParagraphLayout::note_edit_hint(
        tie.as_ptr().addr(),
        tie.len(),
        model + 1,
        2,
        h_tie1,
        Some((1, 2, h_tie0, h_tie1, 9, 1, 0)),
    );
    let TextLayout::Paragraphs(pl_tie1) = ts.layout_text(
        &plain_para_input(&tie, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_tie0)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    let mut cold_tie_ts = local_text_system();
    let TextLayout::Paragraphs(cold_tie1) =
        cold_tie_ts.layout_text(&plain_para_input(&tie, style), true, scale, max_w, Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert_layouts_identical(&pl_tie1, &cold_tie1);
    assert_eq!(pl_tie1.keyed.as_ref().unwrap().width_top2, cold_tie1.keyed.as_ref().unwrap().width_top2);
}
