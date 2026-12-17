use super::*;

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

fn build_doc_sep(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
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

fn cold_settled(content: &str, spans: &[Span], style: TextStyle, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let TextLayout::Paragraphs(pl) = ts.layout_text(&editor_input(content, spans, style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected cold ParagraphLayout");
    };
    settle(&mut ts, pl)
}

fn relayout(
    ts: &mut TextSystem,
    spec: &TextInput<'_>,
    scale: f32,
    max_w: Option<f32>,
    prev: Rc<ParagraphLayout>,
    use_owned: bool,
    label: &str,
) -> Rc<ParagraphLayout> {
    let tl = if use_owned {
        ts.layout_text_owned(spec, true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(prev)))
    } else {
        ts.layout_text(spec, true, scale, max_w, Alignment::Start, Some(&TextLayout::Paragraphs(prev)))
    };
    let TextLayout::Paragraphs(pl) = tl else {
        panic!("{label}: expected ParagraphLayout");
    };
    pl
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

#[test]
fn settled_direct_layout_ime_preedit_lifecycle_preserves_shaped_paragraphs_without_content_copy() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(440.0);
    let (doc0, ranges) = build_doc_sep(80, "\n", |i| format!("paragraph {i:03} settled ime lifecycle payload"));
    let edit_line = 24usize;
    let edit_at = ranges[edit_line].0 + 10;

    let doc_pre1 = splice_str(&doc0, edit_at, edit_at, "n");
    let doc_pre2 = splice_str(&doc0, edit_at, edit_at, "に");
    let doc_commit = splice_str(&doc0, edit_at, edit_at, "日");
    let hi_len = "日".len();
    let doc_next = splice_str(&doc_commit, edit_at + hi_len, edit_at + hi_len, "y");
    let doc_cancel_pre = splice_str(&doc_next, edit_at + hi_len + 1, edit_at + hi_len + 1, "n");

    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let h_pre1 = keying::fx_hash_bytes(doc_pre1.as_bytes());
    let h_pre2 = keying::fx_hash_bytes(doc_pre2.as_bytes());
    let h_commit = keying::fx_hash_bytes(doc_commit.as_bytes());
    let h_next = keying::fx_hash_bytes(doc_next.as_bytes());
    let h_cancel_pre = keying::fx_hash_bytes(doc_cancel_pre.as_bytes());

    for (mode_idx, use_owned) in [false, true].into_iter().enumerate() {
        let label = if use_owned { "owned" } else { "borrowed" };
        let model = 7_264_001_u64 + mode_idx as u64;
        let mut ts = local_text_system();

        // 0. Build direct-hinted layout and settle all 80 paragraphs (`lazy.is_none()`).
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let TextLayout::Paragraphs(pl0_raw) = ts.layout_text(
            &editor_input(&doc0, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected initial ParagraphLayout");
        };
        assert!(pl0_raw.waiting(), "{label}: 80-line doc starts waiting before fill");
        let pl0 = settle(&mut ts, pl0_raw);
        assert!(pl0.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_none()));

        let keep_prefix_rc = pl0.paragraphs[5].layout.clone();
        let keep_suffix_rc = pl0.paragraphs[60].layout.clone();

        // 1. Start IME preedit "n" (rev = 1, certified preedit hint).
        let sk_pre1 = 0x7264_0001_0000_0001u64 + mode_idx as u64;
        ParagraphLayout::note_preedit_hint(
            doc_pre1.as_ptr().addr(),
            doc_pre1.len(),
            model,
            1,
            h0,
            (h_pre1, edit_at as u32, 0, 1),
            None,
        );
        ParagraphLayout::certify_edit_hint_shape(doc_pre1.as_ptr().addr(), doc_pre1.len(), h_pre1, sk_pre1);
        let mut spec_pre1 = editor_input(&doc_pre1, &[], style);
        spec_pre1.shape_key = Some(sk_pre1);
        let shaped_before = ts.shaped;
        let pl_pre1 = relayout(&mut ts, &spec_pre1, scale, max_w, pl0, use_owned, label);
        assert!(!pl_pre1.waiting(), "{label}: preedit start must not requeue settled paragraphs");
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: preedit start must shape only 1 paragraph");
        assert!(pl_pre1.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()));
        assert!(Rc::ptr_eq(&pl_pre1.paragraphs[5].layout, &keep_prefix_rc));
        assert!(Rc::ptr_eq(&pl_pre1.paragraphs[60].layout, &keep_suffix_rc));
        assert_cold_parity(&pl_pre1, &cold_settled(&doc_pre1, &[], style, scale, max_w), label);

        // 2. Update IME preedit "n" -> "に" (3 UTF-8 bytes).
        let sk_pre2 = 0x7264_0002_0000_0001u64 + mode_idx as u64;
        ParagraphLayout::note_preedit_hint(
            doc_pre2.as_ptr().addr(),
            doc_pre2.len(),
            model,
            1,
            h0,
            (h_pre2, edit_at as u32, 0, "に".len() as u32),
            None,
        );
        ParagraphLayout::certify_edit_hint_shape(doc_pre2.as_ptr().addr(), doc_pre2.len(), h_pre2, sk_pre2);
        let mut spec_pre2 = editor_input(&doc_pre2, &[], style);
        spec_pre2.shape_key = Some(sk_pre2);
        let shaped_before = ts.shaped;
        let pl_pre2 = relayout(&mut ts, &spec_pre2, scale, max_w, pl_pre1, use_owned, label);
        assert!(!pl_pre2.waiting(), "{label}: preedit update must stay settled");
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: preedit update must shape only 1 paragraph");
        assert!(pl_pre2.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()));
        assert!(Rc::ptr_eq(&pl_pre2.paragraphs[5].layout, &keep_prefix_rc));
        assert!(Rc::ptr_eq(&pl_pre2.paragraphs[60].layout, &keep_suffix_rc));
        assert_cold_parity(&pl_pre2, &cold_settled(&doc_pre2, &[], style, scale, max_w), label);

        // 2b. Width rebreak during active preedit keeps settled state and zero content copy.
        let narrow_w = Some(180.0);
        let pl_narrow = relayout(&mut ts, &spec_pre2, scale, narrow_w, pl_pre2.clone(), false, label);
        assert!(!pl_narrow.waiting(), "{label}: width rebreak during preedit must stay settled");
        assert!(pl_narrow.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()));
        assert_cold_parity(&pl_narrow, &cold_settled(&doc_pre2, &[], style, scale, narrow_w), label);

        // 3. Commit "に" -> "日" (direct hint rev = 2, last_edit 1 -> 2).
        ParagraphLayout::note_edit_hint(
            doc_commit.as_ptr().addr(),
            doc_commit.len(),
            model,
            2,
            h_commit,
            Some((1, 2, h0, h_commit, edit_at as u32, 0, hi_len as u32)),
        );
        let shaped_before = ts.shaped;
        let pl_commit = relayout(&mut ts, &editor_input(&doc_commit, &[], style), scale, max_w, pl_pre2, use_owned, label);
        assert!(!pl_commit.waiting(), "{label}: preedit commit must stay settled");
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: preedit commit must shape only 1 paragraph");
        assert!(pl_commit.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_none()));
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[5].layout, &keep_prefix_rc));
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[60].layout, &keep_suffix_rc));
        assert_cold_parity(&pl_commit, &cold_settled(&doc_commit, &[], style, scale, max_w), label);

        // 4. Post-commit ordinary key 'y' (rev = 3, last_edit 2 -> 3).
        ParagraphLayout::note_edit_hint(
            doc_next.as_ptr().addr(),
            doc_next.len(),
            model,
            3,
            h_next,
            Some((2, 3, h_commit, h_next, (edit_at + hi_len) as u32, 0, 1)),
        );
        let shaped_before = ts.shaped;
        let pl_next = relayout(&mut ts, &editor_input(&doc_next, &[], style), scale, max_w, pl_commit, use_owned, label);
        assert!(!pl_next.waiting(), "{label}: post-commit key must stay settled");
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: post-commit key must shape only 1 paragraph");
        assert!(pl_next.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_none()));
        assert!(Rc::ptr_eq(&pl_next.paragraphs[5].layout, &keep_prefix_rc));
        assert!(Rc::ptr_eq(&pl_next.paragraphs[60].layout, &keep_suffix_rc));
        assert_cold_parity(&pl_next, &cold_settled(&doc_next, &[], style, scale, max_w), label);

        // 5. Cancel preedit back to `doc_next` after clearing paragraph cache so `reuse_bounds` runs.
        ParagraphLayout::note_preedit_hint(
            doc_cancel_pre.as_ptr().addr(),
            doc_cancel_pre.len(),
            model,
            3,
            h_next,
            (h_cancel_pre, (edit_at + hi_len + 1) as u32, 0, 1),
            None,
        );
        let shaped_before = ts.shaped;
        let pl_cpre = relayout(&mut ts, &editor_input(&doc_cancel_pre, &[], style), scale, max_w, pl_next, use_owned, label);
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: cancel-branch preedit start");
        assert!(Rc::ptr_eq(&pl_cpre.paragraphs[5].layout, &keep_prefix_rc));
        assert!(Rc::ptr_eq(&pl_cpre.paragraphs[60].layout, &keep_suffix_rc));

        ts.paragraphs.clear();
        ParagraphLayout::note_edit_hint(doc_next.as_ptr().addr(), doc_next.len(), model, 3, h_next, None);
        let shaped_before = ts.shaped;
        let pl_canceled = relayout(&mut ts, &editor_input(&doc_next, &[], style), scale, max_w, pl_cpre, use_owned, label);
        assert!(!pl_canceled.waiting(), "{label}: preedit cancel must stay settled");
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: preedit cancel must shape only 1 paragraph");
        assert!(pl_canceled.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_none()));
        assert!(Rc::ptr_eq(&pl_canceled.paragraphs[5].layout, &keep_prefix_rc));
        assert!(Rc::ptr_eq(&pl_canceled.paragraphs[60].layout, &keep_suffix_rc));
        assert_cold_parity(&pl_canceled, &cold_settled(&doc_next, &[], style, scale, max_w), label);
    }
}

#[test]
fn settled_reconversion_multiline_selection_crlf_bidi_and_layout_spans_parity() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(420.0);

    // Part A: CRLF + multi-line selection replacement + reconversion jump + layout-affecting spans.
    let (doc0, ranges) = build_doc_sep(60, "\r\n", |i| format!("crlf line {i:03} alpha beta gamma"));
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let spans0 = vec![
        Span::new(ranges[3].0, ranges[3].0 + 4).bold(),
        Span::new(ranges[45].0, ranges[45].0 + 4).bold(),
    ];
    let model_a = 7_264_101_u64;
    let mut ts = local_text_system();
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model_a, 1, h0, None);
    let TextLayout::Paragraphs(pl0_raw) = ts.layout_text(&editor_input(&doc0, &spans0, style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    let pl0 = settle(&mut ts, pl0_raw);
    let line3_rc = pl0.paragraphs[3].layout.clone();
    let line45_rc = pl0.paragraphs[45].layout.clone();

    // Multi-line selection spanning lines 20..=21 replaced by single-line preedit "かな".
    let sel_a = ranges[20].0 + 5;
    let sel_b = ranges[21].0 + 4;
    let pre_a = "かな";
    let doc_sel = splice_str(&doc0, sel_a, sel_b, pre_a);
    let delta_sel = pre_a.len() as isize - (sel_b - sel_a) as isize;
    let spans_sel = vec![
        Span::new(ranges[3].0, ranges[3].0 + 4).bold(),
        Span::new((ranges[45].0 as isize + delta_sel) as usize, (ranges[45].0 as isize + delta_sel) as usize + 4).bold(),
    ];
    let h_sel = keying::fx_hash_bytes(doc_sel.as_bytes());
    ParagraphLayout::note_preedit_hint(
        doc_sel.as_ptr().addr(),
        doc_sel.len(),
        model_a,
        1,
        h0,
        (h_sel, sel_a as u32, (sel_b - sel_a) as u32, pre_a.len() as u32),
        None,
    );
    let pl_sel = relayout(&mut ts, &editor_input(&doc_sel, &spans_sel, style), scale, max_w, pl0, true, "crlf-sel");
    assert!(!pl_sel.waiting());
    assert_eq!(pl_sel.paragraphs.len(), 59, "merging 2 CRLF lines into 1 reduces paragraph count by 1");
    assert!(Rc::ptr_eq(&pl_sel.paragraphs[3].layout, &line3_rc), "spanned prefix line 3 kept");
    assert!(Rc::ptr_eq(&pl_sel.paragraphs[44].layout, &line45_rc), "spanned suffix line 45 kept at shifted index");
    assert_cold_parity(&pl_sel, &cold_settled(&doc_sel, &spans_sel, style, scale, max_w), "crlf-sel");

    // Reconversion at a different range on line 25 (same rev = 1, bridges pre_p1/pre_p2 cleanly).
    let rec_a = ranges[25].0 + 5;
    let rec_b = ranges[25].0 + 9;
    let pre_rec = "変換";
    let doc_rec = splice_str(&doc0, rec_a, rec_b, pre_rec);
    let delta_rec = pre_rec.len() as isize - (rec_b - rec_a) as isize;
    let spans_rec = vec![
        Span::new(ranges[3].0, ranges[3].0 + 4).bold(),
        Span::new((ranges[45].0 as isize + delta_rec) as usize, (ranges[45].0 as isize + delta_rec) as usize + 4).bold(),
    ];
    let h_rec = keying::fx_hash_bytes(doc_rec.as_bytes());
    ParagraphLayout::note_preedit_hint(
        doc_rec.as_ptr().addr(),
        doc_rec.len(),
        model_a,
        1,
        h0,
        (h_rec, rec_a as u32, (rec_b - rec_a) as u32, pre_rec.len() as u32),
        None,
    );
    let pl_rec = relayout(&mut ts, &editor_input(&doc_rec, &spans_rec, style), scale, max_w, pl_sel, true, "reconv");
    assert!(!pl_rec.waiting());
    assert!(Rc::ptr_eq(&pl_rec.paragraphs[3].layout, &line3_rc));
    assert!(Rc::ptr_eq(&pl_rec.paragraphs[45].layout, &line45_rc));
    assert_cold_parity(&pl_rec, &cold_settled(&doc_rec, &spans_rec, style, scale, max_w), "reconv");

    // Part B: Bidi neutral tail flipping LTR -> RTL during preedit and restoring on cancel.
    let (bidi_doc, bidi_ranges) = build_doc_sep(50, "\n", |i| {
        if i == 10 {
            "12345".to_owned()
        } else if (11..=14).contains(&i) {
            format!("000-{i:02}")
        } else {
            format!("strong ltr line {i:02}")
        }
    });
    let h_bidi = keying::fx_hash_bytes(bidi_doc.as_bytes());
    let model_b = 7_264_102_u64;
    let mut ts_b = local_text_system();
    ParagraphLayout::note_edit_hint(bidi_doc.as_ptr().addr(), bidi_doc.len(), model_b, 1, h_bidi, None);
    let TextLayout::Paragraphs(pb0_raw) = ts_b.layout_text(&editor_input(&bidi_doc, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected bidi ParagraphLayout");
    };
    let pb0 = settle(&mut ts_b, pb0_raw);
    let bidi_head_rc = pb0.paragraphs[2].layout.clone();
    let bidi_tail_rc = pb0.paragraphs[30].layout.clone();
    assert_eq!(pb0.paragraphs[12].flow(), Flow::Ltr);

    let rtl_pre = "مرحبا ";
    let bidi_pre = splice_str(&bidi_doc, bidi_ranges[10].0, bidi_ranges[10].0, rtl_pre);
    let h_bidi_pre = keying::fx_hash_bytes(bidi_pre.as_bytes());
    ParagraphLayout::note_preedit_hint(
        bidi_pre.as_ptr().addr(),
        bidi_pre.len(),
        model_b,
        1,
        h_bidi,
        (h_bidi_pre, bidi_ranges[10].0 as u32, 0, rtl_pre.len() as u32),
        None,
    );
    let pb_rtl = relayout(&mut ts_b, &editor_input(&bidi_pre, &[], style), scale, max_w, pb0, true, "bidi-rtl");
    assert!(!pb_rtl.waiting());
    assert_eq!(pb_rtl.paragraphs[10].flow(), Flow::Rtl);
    assert_eq!(pb_rtl.paragraphs[12].flow(), Flow::Rtl, "neutral paragraph inherits RTL");
    assert_eq!(pb_rtl.paragraphs[15].flow(), Flow::Ltr, "strong LTR line restores LTR");
    assert!(Rc::ptr_eq(&pb_rtl.paragraphs[2].layout, &bidi_head_rc));
    assert!(Rc::ptr_eq(&pb_rtl.paragraphs[30].layout, &bidi_tail_rc));
    assert_cold_parity(&pb_rtl, &cold_settled(&bidi_pre, &[], style, scale, max_w), "bidi-rtl");
}

#[test]
fn settled_unhinted_display_and_multi_edit_revision_jump_preserve_shaped_paragraphs() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(440.0);
    let (doc0, ranges) = build_doc_sep(70, "\n", |i| format!("settled fallback line {i:03} text"));
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());

    // Part A: Unhinted display transition (e.g. display transforms or unhinted IME) from a settled
    // hinted layout (`keyed.content.is_none()`, `lazy.is_none()`) uses `settled_paragraph_bounds`.
    let model_a = 7_264_201_u64;
    let mut ts_a = local_text_system();
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model_a, 1, h0, None);
    let TextLayout::Paragraphs(pa0_raw) = ts_a.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    let pa0 = settle(&mut ts_a, pa0_raw);
    let keep_head = pa0.paragraphs[4].layout.clone();
    let keep_tail = pa0.paragraphs[55].layout.clone();

    keying::clear_edit_hints();
    let doc_unhinted = splice_str(&doc0, ranges[30].0 + 4, ranges[30].0 + 4, "に");
    let shaped_before = ts_a.shaped;
    let pa1 = relayout(&mut ts_a, &editor_input(&doc_unhinted, &[], style), scale, max_w, pa0, true, "unhinted-settled");
    assert!(!pa1.waiting(), "unhinted settled transition must stay settled");
    assert_eq!(ts_a.shaped - shaped_before, 1, "unhinted settled transition shapes only the edited line");
    assert!(Rc::ptr_eq(&pa1.paragraphs[4].layout, &keep_head));
    assert!(Rc::ptr_eq(&pa1.paragraphs[55].layout, &keep_tail));
    assert_cold_parity(&pa1, &cold_settled(&doc_unhinted, &[], style, scale, max_w), "unhinted-settled");

    // Part B: Multi-edit revision jump (rev 1 -> rev 3 with last_edit 2 -> 3) preserves shaped lines.
    let model_b = 7_264_202_u64;
    let mut ts_b = local_text_system();
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model_b, 1, h0, None);
    let TextLayout::Paragraphs(pb0_raw) = ts_b.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    let pb0 = settle(&mut ts_b, pb0_raw);
    let b_head = pb0.paragraphs[4].layout.clone();
    let b_tail = pb0.paragraphs[55].layout.clone();

    let doc_mid = splice_str(&doc0, ranges[30].0 + 2, ranges[30].0 + 2, "A");
    let doc_jump = splice_str(&doc_mid, ranges[30].0 + 3, ranges[30].0 + 3, "B");
    let h_mid = keying::fx_hash_bytes(doc_mid.as_bytes());
    let h_jump = keying::fx_hash_bytes(doc_jump.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc_jump.as_ptr().addr(),
        doc_jump.len(),
        model_b,
        3,
        h_jump,
        Some((2, 3, h_mid, h_jump, (ranges[30].0 + 3) as u32, 0, 1)),
    );
    let shaped_before = ts_b.shaped;
    let pb1 = relayout(&mut ts_b, &editor_input(&doc_jump, &[], style), scale, max_w, pb0, true, "rev-jump-settled");
    assert!(!pb1.waiting(), "multi-edit rev jump on settled layout must stay settled");
    assert_eq!(ts_b.shaped - shaped_before, 1, "multi-edit rev jump shapes only 1 paragraph");
    assert!(Rc::ptr_eq(&pb1.paragraphs[4].layout, &b_head));
    assert!(Rc::ptr_eq(&pb1.paragraphs[55].layout, &b_tail));
    assert_cold_parity(&pb1, &cold_settled(&doc_jump, &[], style, scale, max_w), "rev-jump-settled");

    // Part C: Wholesale paste replacing every line returns `None` from `settled_paragraph_bounds`
    // so large pasted documents still defer cleanly.
    let (pasted, _) = build_doc_sep(120, "\n", |i| format!("brand new pasted content {i:04}"));
    let h_pasted = keying::fx_hash_bytes(pasted.as_bytes());
    ParagraphLayout::note_edit_hint(pasted.as_ptr().addr(), pasted.len(), model_b, 4, h_pasted, None);
    let pb_paste = relayout(&mut ts_b, &editor_input(&pasted, &[], style), scale, max_w, pb1, true, "wholesale-paste");
    assert!(pb_paste.waiting(), "wholesale paste replacing all lines must still defer");
    let pb_paste_settled = settle(&mut ts_b, pb_paste);
    assert_cold_parity(&pb_paste_settled, &cold_settled(&pasted, &[], style, scale, max_w), "wholesale-paste");

    // Part D: `\n` vs `\r\n` separator parity on settled fallback.
    let model_d = 7_264_203_u64;
    let mut ts_d = local_text_system();
    let (lf_doc, lf_ranges) = build_doc_sep(20, "\n", |i| format!("sep line {i:02}"));
    let h_lf = keying::fx_hash_bytes(lf_doc.as_bytes());
    ParagraphLayout::note_edit_hint(lf_doc.as_ptr().addr(), lf_doc.len(), model_d, 1, h_lf, None);
    let TextLayout::Paragraphs(pd0_raw) = ts_d.layout_text(&editor_input(&lf_doc, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    let pd0 = settle(&mut ts_d, pd0_raw);
    keying::clear_edit_hints();
    let crlf_one = splice_str(&lf_doc, lf_ranges[5].1, lf_ranges[5].1, "\r");
    let pd1 = relayout(&mut ts_d, &editor_input(&crlf_one, &[], style), scale, max_w, pd0, true, "sep-parity");
    assert_cold_parity(&pd1, &cold_settled(&crlf_one, &[], style, scale, max_w), "sep-parity");
}

#[test]
fn forged_or_stale_preedit_hints_fail_closed_with_cold_parity() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(420.0);
    let (doc0, ranges) = build_doc_sep(40, "\n", |i| format!("guard line {i:02} 日本語 payload"));
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let model = 7_264_301_u64;

    let build_base = |ts: &mut TextSystem| -> Rc<ParagraphLayout> {
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let TextLayout::Paragraphs(raw) = ts.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
            panic!("expected ParagraphLayout");
        };
        settle(ts, raw)
    };

    // 1. Out-of-band tampered bytes with wrong `display_hash` (uncertified) -> fails closed.
    let mut ts = local_text_system();
    let pl0 = build_base(&mut ts);
    let mut tampered = splice_str(&doc0, ranges[10].0 + 4, ranges[10].0 + 4, "に");
    let wrong_disp_hash = keying::fx_hash_bytes(tampered.as_bytes());
    tampered.replace_range(0..1, "Z");
    ParagraphLayout::note_preedit_hint(
        tampered.as_ptr().addr(),
        tampered.len(),
        model,
        1,
        h0,
        (wrong_disp_hash, (ranges[10].0 + 4) as u32, 0, "に".len() as u32),
        None,
    );
    let pl_bad_hash = relayout(&mut ts, &editor_input(&tampered, &[], style), scale, max_w, pl0, true, "bad-disp-hash");
    let pl_bad_hash = settle(&mut ts, pl_bad_hash);
    assert_cold_parity(&pl_bad_hash, &cold_settled(&tampered, &[], style, scale, max_w), "bad-disp-hash");

    // 2. Wrong `base_hash` at same rev (e.g. out-of-band mutation to `edit.text`) -> fails closed.
    let mut ts2 = local_text_system();
    let pl0_b = build_base(&mut ts2);
    let doc_pre = splice_str(&tampered, ranges[10].0 + 4, ranges[10].0 + 4, "x");
    let h_pre = keying::fx_hash_bytes(doc_pre.as_bytes());
    ParagraphLayout::note_preedit_hint(
        doc_pre.as_ptr().addr(),
        doc_pre.len(),
        model,
        1,
        h0 ^ 0xdead_beef,
        (h_pre, (ranges[10].0 + 4) as u32, 0, 1),
        None,
    );
    let pl_bad_base = relayout(&mut ts2, &editor_input(&doc_pre, &[], style), scale, max_w, pl0_b, true, "bad-base-hash");
    let pl_bad_base = settle(&mut ts2, pl_bad_base);
    assert_cold_parity(&pl_bad_base, &cold_settled(&doc_pre, &[], style, scale, max_w), "bad-base-hash");

    // 3. Mid-UTF-8 char-boundary and out-of-bounds preedit splice coordinates -> fail closed.
    let jp_pos = doc0[ranges[10].0..ranges[10].1].find('日').expect("utf8 char") + ranges[10].0;
    let bad_mid_char = jp_pos + 1; // inside 3-byte '日'
    assert!(!doc0.is_char_boundary(bad_mid_char));
    for (tag, at, removed, inserted) in [
        ("mid-utf8", bad_mid_char as u32, 0u32, 1u32),
        ("oob-end", doc0.len() as u32, 0u32, 16u32),
        ("u32-overflow", u32::MAX, 0u32, 4u32),
    ] {
        let mut ts_i = local_text_system();
        let base = build_base(&mut ts_i);
        let edited = splice_str(&doc0, 0, 1, "Q");
        let h_ed = keying::fx_hash_bytes(edited.as_bytes());
        ParagraphLayout::note_preedit_hint(
            edited.as_ptr().addr(),
            edited.len(),
            model,
            1,
            h0,
            (h_ed, at, removed, inserted),
            None,
        );
        let pl_i = relayout(&mut ts_i, &editor_input(&edited, &[], style), scale, max_w, base, true, tag);
        let pl_i = settle(&mut ts_i, pl_i);
        assert_cold_parity(&pl_i, &cold_settled(&edited, &[], style, scale, max_w), tag);
    }

    // 4. `evict_model_edit_hints` removes only the targeted model's slots.
    let other_model = model + 77;
    let buf_a = "model a preedit".to_owned();
    let buf_b = "model b preedit".to_owned();
    let ha = keying::fx_hash_bytes(buf_a.as_bytes());
    let hb = keying::fx_hash_bytes(buf_b.as_bytes());
    ParagraphLayout::note_preedit_hint(buf_a.as_ptr().addr(), buf_a.len(), model, 1, ha, (ha, 0, 0, 1), None);
    ParagraphLayout::note_preedit_hint(buf_b.as_ptr().addr(), buf_b.len(), other_model, 1, hb, (hb, 0, 0, 1), None);
    assert_eq!(ParagraphLayout::hint_content_hash(&buf_a), Some(ha));
    assert_eq!(ParagraphLayout::hint_content_hash(&buf_b), Some(hb));
    ParagraphLayout::evict_model_edit_hints(model);
    assert_eq!(ParagraphLayout::hint_content_hash(&buf_a), None);
    assert_eq!(ParagraphLayout::hint_content_hash(&buf_b), Some(hb));
}

#[test]
fn rejected_hint_is_not_persisted_into_keyed_across_two_transitions() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(420.0);
    let (doc0, ranges) = build_doc_sep(40, "\n", |i| format!("two-step line {i:02} 日本語 body"));
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let model = 7_264_401_u64;

    let mut ts = local_text_system();
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
    let TextLayout::Paragraphs(pl0_raw) = ts.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected initial ParagraphLayout");
    };
    let pl0 = settle(&mut ts, pl0_raw);

    // Transition 1: line 0 actually changes (`doc1`), but an invalid/mismatched `EditHint`
    // claims `(model, rev = 1, text_hash = h0)` (wrong hash for `doc1`). `validate_hint` rejects
    // it and `Keyed::new` MUST NOT persist `(model, rev = 1, h0)` on `pl1`.
    let doc1 = splice_str(&doc0, 0, 1, "Z");
    assert_ne!(keying::fx_hash_bytes(doc1.as_bytes()), h0);
    ParagraphLayout::note_edit_hint(doc1.as_ptr().addr(), doc1.len(), model, 1, h0, None);
    let pl1 = relayout(&mut ts, &editor_input(&doc1, &[], style), scale, max_w, pl0, true, "t1-rejected-hint");
    let pl1 = settle(&mut ts, pl1);
    assert_cold_parity(&pl1, &cold_settled(&doc1, &[], style, scale, max_w), "t1-rejected-hint");
    assert!(
        pl1.keyed.as_ref().is_some_and(|k| k.model_id.is_none() && k.content.is_some()),
        "rejected hint must not be persisted into Keyed metadata"
    );

    // Transition 2: a valid preedit hint now arrives anchored to `(model, rev = 1, h0)` over
    // `doc0` + preedit on line 10 (`doc2`, whose line 0 is still `'t'`, NOT `'Z'`). Because `pl1`
    // did NOT persist the rejected `(model, rev = 1, h0)` identity, Transition 2 cannot falsely
    // match `hint_diff` against `pl1` and leave stale `'Z'` on line 0; it must match cold `doc2`.
    let doc2 = splice_str(&doc0, ranges[10].0 + 4, ranges[10].0 + 4, "に");
    let h2 = keying::fx_hash_bytes(doc2.as_bytes());
    ParagraphLayout::note_preedit_hint(
        doc2.as_ptr().addr(),
        doc2.len(),
        model,
        1,
        h0,
        (h2, (ranges[10].0 + 4) as u32, 0, "に".len() as u32),
        None,
    );
    let pl2 = relayout(&mut ts, &editor_input(&doc2, &[], style), scale, max_w, pl1, true, "t2-after-rejected");
    let pl2 = settle(&mut ts, pl2);
    assert_cold_parity(&pl2, &cold_settled(&doc2, &[], style, scale, max_w), "t2-after-rejected");
    assert!(
        pl2.keyed.as_ref().is_some_and(|k| k.model_id == Some(model) && k.preedit.is_some() && k.content.is_none()),
        "subsequent valid preedit hint should resume hinted Keyed metadata cleanly"
    );
}
fn isolated_local_text_system() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, INTER_SEMI, PLEX])
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    )
}

fn register_synthetic_cjk_fallback(ts: &mut TextSystem) {
    let blob = crate::FontBlob::from_vec(
        crate::fonts_tests::system_fonts::tests::make_test_font("Test CJK Settled IME", &['に', '日', '漢', '字'], false),
    );
    assert!(ts.register_cjk_entries(vec![(std::path::PathBuf::from("test-cjk-settled-ime-7264.ttf"), blob)]));
    ts.invalidate_for_system_fallback();
}

fn count_notdef(layout: &BrokenParagraph) -> usize {
    let mut n = 0;
    for line in layout.lines() {
        for item in line.items() {
            if let crate::PositionedItem::GlyphRun(gr) = item {
                n += gr.glyphs().filter(|g| g.id == 0).count();
            }
        }
    }
    n
}

fn cold_settled_with_cjk(content: &str, spans: &[Span], style: TextStyle, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut ts = isolated_local_text_system();
    register_synthetic_cjk_fallback(&mut ts);
    let TextLayout::Paragraphs(pl) = ts.layout_text(&editor_input(content, spans, style), true, scale, max_w, Alignment::Start, None) else {
        panic!("expected cold ParagraphLayout");
    };
    settle(&mut ts, pl)
}

#[test]
fn settled_direct_layout_ime_preedit_preserves_clean_paragraphs_across_fallback_epoch_bump() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(440.0);
    let edit_line = 24usize;

    // Part A: Pure-ASCII settled direct layout with active CJK IME preedit across a `shaped_epoch`
    // bump: committing keeps untouched prefix/suffix `Rc::ptr_eq`, zero content copy, and 1 shape.
    let (doc0, ranges) = build_doc_sep(80, "\n", |i| format!("paragraph {i:03} settled ime epoch payload"));
    let edit_at = ranges[edit_line].0 + 10;
    let doc_pre = splice_str(&doc0, edit_at, edit_at, "に");
    let doc_commit = splice_str(&doc0, edit_at, edit_at, "日");
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let h_pre = keying::fx_hash_bytes(doc_pre.as_bytes());
    let h_commit = keying::fx_hash_bytes(doc_commit.as_bytes());
    let cold_commit = cold_settled_with_cjk(&doc_commit, &[], style, scale, max_w);

    for (mode_idx, use_owned) in [false, true].into_iter().enumerate() {
        let label = if use_owned { "ascii-owned" } else { "ascii-borrowed" };
        let model = 7_264_501_u64 + mode_idx as u64;
        let mut ts = isolated_local_text_system();

        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let TextLayout::Paragraphs(pl0_raw) = ts.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None) else {
            panic!("{label}: expected initial ParagraphLayout");
        };
        let pl0 = settle(&mut ts, pl0_raw);
        let prefix_rc = pl0.paragraphs[5].layout.clone();
        let suffix_rc = pl0.paragraphs[60].layout.clone();

        let sk_pre = 0x7264_0501_0000_0001u64 + mode_idx as u64;
        ParagraphLayout::note_preedit_hint(doc_pre.as_ptr().addr(), doc_pre.len(), model, 1, h0, (h_pre, edit_at as u32, 0, "に".len() as u32), None);
        ParagraphLayout::certify_edit_hint_shape(doc_pre.as_ptr().addr(), doc_pre.len(), h_pre, sk_pre);
        let mut spec_pre = editor_input(&doc_pre, &[], style);
        spec_pre.shape_key = Some(sk_pre);
        let pl_pre = relayout(&mut ts, &spec_pre, scale, max_w, pl0, use_owned, label);
        assert!(!pl_pre.waiting() && count_notdef(&pl_pre.paragraphs[edit_line].layout) > 0);
        assert!(pl_pre.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()));
        let pre_rc = pl_pre.paragraphs[edit_line].layout.clone();

        let ep0 = ts.text_epoch();
        register_synthetic_cjk_fallback(&mut ts);
        assert_eq!(ts.text_epoch(), ep0 + 1);

        ParagraphLayout::note_edit_hint(
            doc_commit.as_ptr().addr(),
            doc_commit.len(),
            model,
            2,
            h_commit,
            Some((1, 2, h0, h_commit, edit_at as u32, 0, "日".len() as u32)),
        );
        let shaped_before = ts.shaped;
        let pl_commit = relayout(&mut ts, &editor_input(&doc_commit, &[], style), scale, max_w, pl_pre, use_owned, label);
        assert!(!pl_commit.waiting() && pl_commit.lazy.is_none(), "{label}: commit must remain settled");
        assert_eq!(pl_commit.shaped_epoch.get(), ts.text_epoch(), "{label}: epoch must advance");
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: only committed line should shape");
        assert!(pl_commit.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_none()));
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[5].layout, &prefix_rc));
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[60].layout, &suffix_rc));
        assert!(!Rc::ptr_eq(&pl_commit.paragraphs[edit_line].layout, &pre_rc));
        assert_eq!(count_notdef(&pl_commit.paragraphs[edit_line].layout), 0);
        assert_cold_parity(&pl_commit, &cold_commit, label);
    }

    // Part B: Mixed settled direct layout containing a boot-ASCII bold span (line 3) and `.notdef`
    // CJK paragraphs in both prefix (line 10) and suffix (line 65). Updating preedit across a
    // `shaped_epoch` bump reshapes only lines 10, 24, and 65 while preserving lines 3, 5, and 60
    // with zero content copy and no demotion to `Lazy`.
    let (mdoc0, mranges) = build_doc_sep(80, "\n", |i| match i {
        3 => "paragraph 003 bold ascii payload".to_owned(),
        10 => "paragraph 010 with 漢字 fallback".to_owned(),
        65 => "paragraph 065 with 漢字 fallback".to_owned(),
        _ => format!("paragraph {i:03} settled ime payload"),
    });
    let mspans = vec![Span::new(mranges[3].0, mranges[3].0 + 9).bold()];
    let medit_at = mranges[edit_line].0 + 10;
    let mdoc_pre1 = splice_str(&mdoc0, medit_at, medit_at, "に");
    let mdoc_pre2 = splice_str(&mdoc0, medit_at, medit_at, "にに");
    let mdoc_commit = splice_str(&mdoc0, medit_at, medit_at, "日");
    let mh0 = keying::fx_hash_bytes(mdoc0.as_bytes());
    let mh_pre1 = keying::fx_hash_bytes(mdoc_pre1.as_bytes());
    let mh_pre2 = keying::fx_hash_bytes(mdoc_pre2.as_bytes());
    let mh_commit = keying::fx_hash_bytes(mdoc_commit.as_bytes());
    let mcold_pre2 = cold_settled_with_cjk(&mdoc_pre2, &mspans, style, scale, max_w);
    let mcold_commit = cold_settled_with_cjk(&mdoc_commit, &mspans, style, scale, max_w);

    for (mode_idx, use_owned) in [false, true].into_iter().enumerate() {
        let label = if use_owned { "mixed-owned" } else { "mixed-borrowed" };
        let model = 7_264_601_u64 + mode_idx as u64;
        let mut ts = isolated_local_text_system();

        ParagraphLayout::note_edit_hint(mdoc0.as_ptr().addr(), mdoc0.len(), model, 1, mh0, None);
        let TextLayout::Paragraphs(pl0_raw) = ts.layout_text(&editor_input(&mdoc0, &mspans, style), true, scale, max_w, Alignment::Start, None) else {
            panic!("{label}: expected initial ParagraphLayout");
        };
        let pl0 = settle(&mut ts, pl0_raw);
        assert!(count_notdef(&pl0.paragraphs[10].layout) > 0 && count_notdef(&pl0.paragraphs[65].layout) > 0);
        let bold_rc = pl0.paragraphs[3].layout.clone();
        let prefix_rc = pl0.paragraphs[5].layout.clone();
        let notdef_pre_rc = pl0.paragraphs[10].layout.clone();
        let suffix_rc = pl0.paragraphs[60].layout.clone();
        let notdef_suf_rc = pl0.paragraphs[65].layout.clone();

        let sk1 = 0x7264_0601_0000_0001u64 + mode_idx as u64;
        ParagraphLayout::note_preedit_hint(mdoc_pre1.as_ptr().addr(), mdoc_pre1.len(), model, 1, mh0, (mh_pre1, medit_at as u32, 0, "に".len() as u32), None);
        ParagraphLayout::certify_edit_hint_shape(mdoc_pre1.as_ptr().addr(), mdoc_pre1.len(), mh_pre1, sk1);
        let mut spec1 = editor_input(&mdoc_pre1, &mspans, style);
        spec1.shape_key = Some(sk1);
        let pl_pre1 = relayout(&mut ts, &spec1, scale, max_w, pl0, use_owned, label);
        let pre1_rc = pl_pre1.paragraphs[edit_line].layout.clone();
        let snap = (!use_owned).then(|| pl_pre1.clone());

        let ep0 = ts.text_epoch();
        register_synthetic_cjk_fallback(&mut ts);

        let sk2 = 0x7264_0602_0000_0001u64 + mode_idx as u64;
        ParagraphLayout::note_preedit_hint(mdoc_pre2.as_ptr().addr(), mdoc_pre2.len(), model, 1, mh0, (mh_pre2, medit_at as u32, 0, "にに".len() as u32), None);
        ParagraphLayout::certify_edit_hint_shape(mdoc_pre2.as_ptr().addr(), mdoc_pre2.len(), mh_pre2, sk2);
        let mut spec2 = editor_input(&mdoc_pre2, &mspans, style);
        spec2.shape_key = Some(sk2);
        let shaped_before = ts.shaped;
        let pl_pre2 = relayout(&mut ts, &spec2, scale, max_w, pl_pre1, use_owned, label);
        assert!(!pl_pre2.waiting() && pl_pre2.lazy.is_none(), "{label}: preedit update must stay settled");
        assert_eq!(pl_pre2.shaped_epoch.get(), ts.text_epoch(), "{label}: epoch must advance");
        assert_eq!(ts.shaped - shaped_before, 3, "{label}: only prefix/suffix .notdef + edited line should shape");
        assert!(pl_pre2.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()));
        assert!(Rc::ptr_eq(&pl_pre2.paragraphs[3].layout, &bold_rc), "{label}: boot-ASCII bold span preserved");
        assert!(Rc::ptr_eq(&pl_pre2.paragraphs[5].layout, &prefix_rc));
        assert!(Rc::ptr_eq(&pl_pre2.paragraphs[60].layout, &suffix_rc));
        assert!(!Rc::ptr_eq(&pl_pre2.paragraphs[10].layout, &notdef_pre_rc) && count_notdef(&pl_pre2.paragraphs[10].layout) == 0);
        assert!(!Rc::ptr_eq(&pl_pre2.paragraphs[edit_line].layout, &pre1_rc) && count_notdef(&pl_pre2.paragraphs[edit_line].layout) == 0);
        assert!(!Rc::ptr_eq(&pl_pre2.paragraphs[65].layout, &notdef_suf_rc) && count_notdef(&pl_pre2.paragraphs[65].layout) == 0);
        if let Some(s) = snap {
            assert_eq!(s.shaped_epoch.get(), ep0, "{label}: borrowed snapshot must stay immutable");
            assert!(count_notdef(&s.paragraphs[10].layout) > 0, "{label}: borrowed snapshot glyphs untouched");
        }
        assert_cold_parity(&pl_pre2, &mcold_pre2, label);

        // Subsequent commit preserves the newly refreshed lines and shapes only line 24.
        let fixed_pre_rc = pl_pre2.paragraphs[10].layout.clone();
        let fixed_suf_rc = pl_pre2.paragraphs[65].layout.clone();
        ParagraphLayout::note_edit_hint(
            mdoc_commit.as_ptr().addr(),
            mdoc_commit.len(),
            model,
            2,
            mh_commit,
            Some((1, 2, mh0, mh_commit, medit_at as u32, 0, "日".len() as u32)),
        );
        let shaped_before = ts.shaped;
        let pl_commit = relayout(&mut ts, &editor_input(&mdoc_commit, &mspans, style), scale, max_w, pl_pre2, use_owned, label);
        assert!(!pl_commit.waiting() && pl_commit.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_none()));
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: follow-up commit shapes only edited line");
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[5].layout, &prefix_rc));
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[10].layout, &fixed_pre_rc));
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[60].layout, &suffix_rc));
        assert!(Rc::ptr_eq(&pl_commit.paragraphs[65].layout, &fixed_suf_rc));
        assert_cold_parity(&pl_commit, &mcold_commit, label);
    }
}
struct MidSpliceMaskGuard;

impl Drop for MidSpliceMaskGuard {
    fn drop(&mut self) {
        splice::set_mid_splice_fallback_mask(0);
    }
}

#[test]
fn settled_direct_layout_mid_splice_epoch_mono_span_and_cow_snapshot() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(440.0);
    let edit_line = 24usize;
    let (doc0, ranges) = build_doc_sep(80, "\n", |i| format!("paragraph {i:03} settled ime epoch payload"));
    let edit_at = ranges[edit_line].0 + 10;
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let init_settled = |ts: &mut TextSystem, model: u64, spans: &[Span]| -> Rc<ParagraphLayout> {
        keying::clear_edit_hints();
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let TextLayout::Paragraphs(raw) = ts.layout_text(&editor_input(&doc0, spans, style), true, scale, max_w, Alignment::Start, None) else {
            panic!("expected ParagraphLayout");
        };
        settle(ts, raw)
    };

    // 1. Mid-splice additive fallback bumps inside `try_splice_paragraphs`.
    for (idx, (tag, insert, mask, bumps, expect_advance)) in [
        ("advance", "に", 0b01u32, 1u64, true),
        ("stale-unclean-mid", "に\n日", 0b10, 1, false),
        ("multi-bump-unclean", "に\n日", 0b11, 2, false),
        ("multi-bump-ascii-tail", "に\nok", 0b11, 2, false),
        ("clean-head-bump-tail", "ok\nに", 0b10, 1, true),
    ]
    .into_iter()
    .enumerate()
    {
        let model = 7_264_701_u64 + idx as u64;
        let sk = 0x7264_0701_0000_0001u64 + idx as u64;
        let mut ts = isolated_local_text_system();
        let pl0 = init_settled(&mut ts, model, &[]);
        let (prefix_rc, suffix_rc) = (pl0.paragraphs[5].layout.clone(), pl0.paragraphs[60].layout.clone());
        let doc_pre = splice_str(&doc0, edit_at, edit_at, insert);
        let h_pre = keying::fx_hash_bytes(doc_pre.as_bytes());
        ParagraphLayout::note_preedit_hint(doc_pre.as_ptr().addr(), doc_pre.len(), model, 1, h0, (h_pre, edit_at as u32, 0, insert.len() as u32), None);
        ParagraphLayout::certify_edit_hint_shape(doc_pre.as_ptr().addr(), doc_pre.len(), h_pre, sk);
        let mut spec_pre = editor_input(&doc_pre, &[], style);
        spec_pre.shape_key = Some(sk);
        let ep0 = ts.text_epoch();
        let _guard = MidSpliceMaskGuard;
        splice::set_mid_splice_fallback_mask(mask);
        let pl = relayout(&mut ts, &spec_pre, scale, max_w, pl0, true, tag);
        let extra = usize::from(insert.contains('\n'));
        assert_eq!(ts.text_epoch(), ep0 + bumps, "{tag}: expected {bumps} mid-splice bump(s)");
        assert_eq!(pl.shaped_epoch.get(), if expect_advance { ep0 + bumps } else { ep0 }, "{tag}: stamped_epoch");
        assert!(!pl.waiting() && pl.lazy.is_none(), "{tag}: must stay settled");
        assert!(pl.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()), "{tag}: no content copy");
        assert!(pl.paragraphs[edit_line..=edit_line + extra].iter().any(|p| !p.is_base_clean()), "{tag}: unclean mid");
        assert!(Rc::ptr_eq(&pl.paragraphs[5].layout, &prefix_rc) && Rc::ptr_eq(&pl.paragraphs[60 + extra].layout, &suffix_rc));
    }

    // 2. Immune-only settled refresh (dirty_indices & poison_indices both empty) uses COW on `shaped_epoch`.
    let bold_spans = vec![Span::new(ranges[3].0, ranges[3].0 + 9).bold()];
    let doc_n = splice_str(&doc0, edit_at, edit_at, "n");
    let h_n = keying::fx_hash_bytes(doc_n.as_bytes());
    for (mode_idx, use_owned) in [false, true].into_iter().enumerate() {
        let label = if use_owned { "immune-cow-owned" } else { "immune-cow-borrowed" };
        let model = 7_264_801_u64 + mode_idx as u64;
        let sk = 0x7264_0801_0000_0001u64 + mode_idx as u64;
        let mut ts = isolated_local_text_system();
        let pl0 = init_settled(&mut ts, model, &bold_spans);
        assert_eq!(pl0.keyed.as_ref().map(|k| k.unclean_shaped), Some(1));
        let (snap, bold_rc, ep0) = (pl0.clone(), pl0.paragraphs[3].layout.clone(), pl0.shaped_epoch.get());
        ts.invalidate_for_system_fallback();
        ParagraphLayout::note_preedit_hint(doc_n.as_ptr().addr(), doc_n.len(), model, 1, h0, (h_n, edit_at as u32, 0, 1), None);
        ParagraphLayout::certify_edit_hint_shape(doc_n.as_ptr().addr(), doc_n.len(), h_n, sk);
        let mut spec_n = editor_input(&doc_n, &bold_spans, style);
        spec_n.shape_key = Some(sk);
        let shaped_before = ts.shaped;
        let pl1 = relayout(&mut ts, &spec_n, scale, max_w, pl0, use_owned, label);
        assert_eq!(snap.shaped_epoch.get(), ep0, "{label}: shared snapshot epoch must stay immutable");
        assert_eq!(pl1.shaped_epoch.get(), ep0 + 1, "{label}: spliced layout epoch advances");
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: only edited line shapes");
        assert!(Rc::ptr_eq(&pl1.paragraphs[3].layout, &bold_rc), "{label}: boot-ASCII bold span preserved");
        assert!(!pl1.waiting() && pl1.lazy.is_none() && pl1.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()));
    }

    // 3. Inline `.mono()` span is not treated as boot-ASCII immune even when rendered in the primary family.
    let mixed_spans = vec![Span::new(ranges[3].0, ranges[3].0 + 9).bold(), Span::new(ranges[4].0, ranges[4].0 + 9).mono()];
    let mut ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER, INTER_SEMI]).families("Inter", "Inter").system_fonts(false));
    let pl0 = init_settled(&mut ts, 7_264_901, &mixed_spans);
    assert_eq!(pl0.keyed.as_ref().map(|k| k.unclean_shaped), Some(2));
    let (snap, ep0) = (pl0.clone(), pl0.shaped_epoch.get());
    let (bold_rc, mono_rc, prefix_rc, suffix_rc) = (
        pl0.paragraphs[3].layout.clone(),
        pl0.paragraphs[4].layout.clone(),
        pl0.paragraphs[5].layout.clone(),
        pl0.paragraphs[60].layout.clone(),
    );
    ts.invalidate_for_system_fallback();
    ParagraphLayout::note_preedit_hint(doc_n.as_ptr().addr(), doc_n.len(), 7_264_901, 1, h0, (h_n, edit_at as u32, 0, 1), None);
    ParagraphLayout::certify_edit_hint_shape(doc_n.as_ptr().addr(), doc_n.len(), h_n, 0x7264_0901_0000_0001);
    let mut spec_n = editor_input(&doc_n, &mixed_spans, style);
    spec_n.shape_key = Some(0x7264_0901_0000_0001);
    let shaped_before = ts.shaped;
    let pl1 = relayout(&mut ts, &spec_n, scale, max_w, pl0, true, "mono-span");
    assert_eq!(ts.shaped - shaped_before, 2, "inline .mono() span paragraph must reshape alongside edited line");
    assert!(Rc::ptr_eq(&pl1.paragraphs[3].layout, &bold_rc) && !Rc::ptr_eq(&pl1.paragraphs[4].layout, &mono_rc));
    assert!(Rc::ptr_eq(&pl1.paragraphs[5].layout, &prefix_rc) && Rc::ptr_eq(&pl1.paragraphs[60].layout, &suffix_rc));
    assert_eq!(snap.shaped_epoch.get(), ep0, "shared snapshot epoch untouched");
    assert!(!pl1.waiting() && pl1.lazy.is_none() && pl1.keyed.as_ref().is_some_and(|k| k.content.is_none() && k.preedit.is_some()));
}
