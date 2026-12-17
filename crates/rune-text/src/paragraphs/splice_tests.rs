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
        pl0.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev.get() == Some(1) && k.model_id == Some(model)),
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
            pl_partial.resolved_paragraphs().any(|p| p.start_byte() == s && p.end_byte() == e && p.is_shaped()),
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
    for (i, (a, b)) in inc.resolved_paragraphs().zip(cold.resolved_paragraphs()).enumerate() {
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
    assert!(pl0.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev.get() == Some(1) && k.model_id == Some(model)));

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
    assert!(pl1.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.rev.get() == Some(2)));
    for i in [0usize, 1, 3, 4, 5] {
        assert!(Rc::ptr_eq(&pl0.paragraphs[i].layout, &pl1.paragraphs[i].layout), "para {i} layout reused");
        assert_eq!(pl0.paragraph(i).unwrap().y.to_bits(), pl1.paragraph(i).unwrap().y.to_bits(), "para {i} y unchanged");
        assert_eq!(pl0.paragraph(i).unwrap().line_offset, pl1.paragraph(i).unwrap().line_offset, "para {i} line_offset unchanged");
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
            pl_wide.resolved_paragraphs().any(|p| p.start_byte() == s && p.end_byte() == e && p.is_shaped()),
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
    assert!(pl_narrow.waiting(), "eligible proportional waiting lines that wrap at 40px stay deferred");
    assert_eq!(
        ts.shaped - shaped_before_narrow,
        0,
        "narrowing must rebreak already-shaped paragraphs and defer eligible wrapped waiting lines with 0 fresh shaping"
    );
    assert!(pl_narrow.height > pl_partial.height, "narrowing to 40px must wrap lines");

    let mut cold_ts_narrow = local_text_system();
    let TextLayout::Paragraphs(cold_narrow) =
        cold_ts_narrow.layout_text(&plain_para_input(&doc, style), true, scale, Some(40.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(pl_narrow.height.to_bits(), cold_narrow.height.to_bits());
    let filled_narrow = finish_fill(&mut ts, pl_narrow);
    let filled_cold_narrow = finish_fill(&mut cold_ts_narrow, cold_narrow);
    assert_layouts_identical(&filled_narrow, &filled_cold_narrow);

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
        .resolved_paragraphs()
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
        .resolved_paragraphs()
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
            pl_spanned.resolved_paragraphs().any(|p| p.start_byte() == s && p.end_byte() == e && p.is_shaped()),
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

fn layout_owned_para(
    ts: &mut TextSystem,
    doc: &str,
    style: TextStyle,
    scale: f32,
    max_w: Option<f32>,
    prev: Option<Rc<ParagraphLayout>>,
) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = ts.layout_text_owned(
        &plain_para_input(doc, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        prev.map(TextLayout::Paragraphs),
    ) else {
        panic!("expected ParagraphLayout");
    };
    pl
}

#[test]
fn settled_small_doc_preserves_cache_on_backspace_while_waiting_and_large_docs_splice_in_place() {
    let style = TextStyle::new(15.0, 400.0).lh(22.0);
    let (scale, max_w, model) = (2.0, Some(764.0 * 2.0), 404u64);

    // 1. Settled 48-paragraph document (95 records, `< INPLACE_SPLICE_MIN_PARAS`):
    //    `insert("a")` followed by `Backspace` hits `self.paragraphs` on the return edit
    //    (`D0 -> D1 -> D0`) with zero re-shapes and preserved `LayoutId`.
    let mut doc0 = String::new();
    let mut para_starts = Vec::with_capacity(48);
    for p in 0..48 {
        if p > 0 {
            doc0.push_str("\n\n");
        }
        para_starts.push(doc0.len());
        doc0.push_str(&format!(
            "Paragraph {}: Amber lantern orchard quiet harbor, copper meadow signal drift.",
            p + 1
        ));
    }
    let mut ts = local_text_system();
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
    let pl0_raw = layout_owned_para(&mut ts, &doc0, style, scale, max_w, None);
    let pl0 = finish_fill(&mut ts, pl0_raw);
    assert!(!pl0.waiting(), "48-paragraph prose doc should be settled");
    assert_eq!(pl0.paragraphs.len(), 95);
    assert!(pl0.paragraphs.len() < layout::INPLACE_SPLICE_MIN_PARAS);

    let (edited_rec, edit_at) = (24 * 2, para_starts[24] + 15);
    let (pl0_rc_ptr, pl0_id) = (Rc::as_ptr(&pl0), pl0.id());
    let pl0_edited_ptr = Rc::as_ptr(&pl0.paragraphs[edited_rec].layout);
    let pl0_edited_lid = ts.layout_id(&pl0.paragraphs[edited_rec].layout).expect("initial LayoutId");
    let pl0_first_ptr = Rc::as_ptr(&pl0.paragraphs[0].layout);

    // Forward edit: insert("a") (`D0 -> D1`) with sole-owner `pl0`.
    let mut doc1 = doc0.clone();
    doc1.insert(edit_at, 'a');
    let h1 = keying::fx_hash_bytes(doc1.as_bytes());
    ParagraphLayout::note_edit_hint(doc1.as_ptr().addr(), doc1.len(), model, 2, h1, Some((1, 2, h0, h1, edit_at as u32, 0, 1)));
    let pl1 = layout_owned_para(&mut ts, &doc1, style, scale, max_w, Some(pl0));
    assert_ne!(pl1.id(), pl0_id);
    assert_eq!(Rc::as_ptr(&pl1.paragraphs[0].layout), pl0_first_ptr, "unchanged paragraphs shared");
    assert_ne!(Rc::as_ptr(&pl1.paragraphs[edited_rec].layout), pl0_edited_ptr);
    let (pl1_rc_ptr, pl1_id) = (Rc::as_ptr(&pl1), pl1.id());

    // Return edit: Backspace (`D1 -> D0`) hits `self.paragraphs` with zero re-shapes.
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 3, h0, Some((2, 3, h1, h0, edit_at as u32, 1, 0)));
    let pl0_back = layout_owned_para(&mut ts, &doc0, style, scale, max_w, Some(pl1));
    assert_eq!(Rc::as_ptr(&pl0_back), pl0_rc_ptr, "Backspace on settled <256-para doc must hit cache");
    assert_eq!(pl0_back.id(), pl0_id);
    assert_eq!(Rc::as_ptr(&pl0_back.paragraphs[edited_rec].layout), pl0_edited_ptr);
    assert_eq!(ts.layout_id(&pl0_back.paragraphs[edited_rec].layout), Some(pl0_edited_lid));
    assert_eq!(pl0_back.keyed.as_ref().expect("keyed").rev.get(), Some(3), "cache hit must refresh rev watermark");

    // Divergent edit `D0 -> D2` (typing `'b'` after Backspace) must still hit O(1) `reuse_bounds`
    // using the refreshed rev watermark instead of falling back to full-document re-keying.
    let mut doc2 = doc0.clone();
    doc2.insert(edit_at, 'b');
    let h2 = keying::fx_hash_bytes(doc2.as_bytes());
    ParagraphLayout::note_edit_hint(doc2.as_ptr().addr(), doc2.len(), model, 4, h2, Some((3, 4, h0, h2, edit_at as u32, 0, 1)));
    let k0 = pl0_back.keyed.as_ref().expect("keyed");
    let mut last_diff = None;
    let b2 = reuse_bounds(&pl0_back, &doc2, lookup_edit_hint(&doc2), None, false, None, &[], true, k0.style_key, None, k0.start_flow, &mut last_diff)
        .expect("D0 -> D2 after Backspace cache hit must still compute O(1) ReuseBounds");
    assert_eq!((b2.head_len, b2.tail_start, b2.byte_delta), (edited_rec, edited_rec + 1, 1));
    let pl2 = layout_owned_para(&mut ts, &doc2, style, scale, max_w, Some(pl0_back));
    assert_eq!(Rc::as_ptr(&pl2.paragraphs[0].layout), pl0_first_ptr, "D0 -> D2 shares unchanged paragraphs");
    assert_eq!(pl2.keyed.as_ref().expect("keyed").rev.get(), Some(4));
    let mut cold_ts = local_text_system();
    let cold_pl2_raw = layout_owned_para(&mut cold_ts, &doc2, style, scale, max_w, None);
    let cold_pl2 = finish_fill(&mut cold_ts, cold_pl2_raw);
    assert_layouts_identical(&pl2, &cold_pl2);

    // Repeating `insert("a")` (`D2 -> D1`) still hits the cached `D1` layout, while a tampered
    // `text_hash` hint must never advance the cached revision watermark.
    ParagraphLayout::note_edit_hint(doc1.as_ptr().addr(), doc1.len(), model, 99, h1 ^ 1, None);
    let pl1_tamper = layout_owned_para(&mut ts, &doc1, style, scale, max_w, Some(pl2));
    assert_eq!((Rc::as_ptr(&pl1_tamper), pl1_tamper.id()), (pl1_rc_ptr, pl1_id));
    assert_eq!(pl1_tamper.keyed.as_ref().expect("keyed").rev.get(), Some(2), "mismatched hash must not advance rev");
    drop(pl1_tamper);

    // 2. Waiting (`lazy`) document below `INPLACE_SPLICE_MIN_PARAS` still splices in place.
    let s14 = TextStyle::new(14.0, 400.0);
    let (mut wait_doc, wait_ranges) = build_lines_doc(180, |i| format!("waiting line {i:03} ok"));
    let hw0 = keying::fx_hash_bytes(wait_doc.as_bytes());
    ParagraphLayout::note_edit_hint(wait_doc.as_ptr().addr(), wait_doc.len(), model + 1, 1, hw0, None);
    let pl_w0 = layout_owned_para(&mut ts, &wait_doc, s14, 1.0, Some(360.0), None);
    assert!(pl_w0.waiting() && pl_w0.paragraphs.len() < layout::INPLACE_SPLICE_MIN_PARAS);
    let (wait_vec_ptr, w_at) = (pl_w0.paragraphs.as_ptr(), wait_ranges[0].0 + 4);
    wait_doc.replace_range(w_at..w_at + 1, "Z");
    let hw1 = keying::fx_hash_bytes(wait_doc.as_bytes());
    ParagraphLayout::note_edit_hint(wait_doc.as_ptr().addr(), wait_doc.len(), model + 1, 2, hw1, Some((1, 2, hw0, hw1, w_at as u32, 1, 1)));
    let pl_w1 = layout_owned_para(&mut ts, &wait_doc, s14, 1.0, Some(360.0), Some(pl_w0));
    assert!(pl_w1.waiting());
    assert_eq!(pl_w1.paragraphs.as_ptr(), wait_vec_ptr, "waiting doc must splice Vec<Paragraph> in place");
    drop(pl_w1);

    // 3. Settled document with `>= INPLACE_SPLICE_MIN_PARAS` records also splices in place.
    let (mut big_doc, big_ranges) = build_lines_doc(260, |i| format!("settled line {i:03} ok"));
    let hb0 = keying::fx_hash_bytes(big_doc.as_bytes());
    ParagraphLayout::note_edit_hint(big_doc.as_ptr().addr(), big_doc.len(), model + 2, 1, hb0, None);
    let pl_b0_raw = layout_owned_para(&mut ts, &big_doc, s14, 1.0, Some(360.0), None);
    let pl_b0 = finish_fill(&mut ts, pl_b0_raw);
    assert!(!pl_b0.waiting() && pl_b0.paragraphs.len() >= layout::INPLACE_SPLICE_MIN_PARAS);
    let (big_vec_ptr, b_at) = (pl_b0.paragraphs.as_ptr(), big_ranges[1].0 + 4);
    big_doc.replace_range(b_at..b_at + 1, "Q");
    let hb1 = keying::fx_hash_bytes(big_doc.as_bytes());
    ParagraphLayout::note_edit_hint(big_doc.as_ptr().addr(), big_doc.len(), model + 2, 2, hb1, Some((1, 2, hb0, hb1, b_at as u32, 1, 1)));
    let pl_b1 = layout_owned_para(&mut ts, &big_doc, s14, 1.0, Some(360.0), Some(pl_b0));
    assert!(!pl_b1.waiting());
    assert_eq!(pl_b1.paragraphs.as_ptr(), big_vec_ptr, "settled >=256-para doc must splice in place");
}
