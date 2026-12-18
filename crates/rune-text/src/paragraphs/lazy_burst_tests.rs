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

fn drain_isolated(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    if !pl.waiting() {
        return pl.clone();
    }
    let mut verify_ts = local_text_system();
    // Align `verify_ts` with `pl`'s epoch after additive fallbacks without mutating `pl`.
    let epoch = pl.shaped_epoch.get();
    verify_ts.shaped_epoch = epoch;
    verify_ts.fallback_chain = (epoch, epoch);
    let mut cloned = pl.clone();
    let _ = verify_ts.fill_paragraphs_in_place(&mut cloned, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!cloned.waiting(), "isolated drain must finish all waiting paragraphs");
    cloned
}

fn cold_drained_input(spec: &TextInput<'_>, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut cold_ts = local_text_system();
    let TextLayout::Paragraphs(raw) = cold_ts.layout_text(spec, true, scale, max_w, Alignment::Start, None) else {
        panic!("expected cold ParagraphLayout");
    };
    if !raw.waiting() {
        return raw;
    }
    let mut out = raw;
    let _ = cold_ts.fill_paragraphs_in_place(&mut out, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!out.waiting(), "cold drain must finish all waiting paragraphs");
    out
}

fn cold_drained(content: &str, spans: &[Span], style: TextStyle, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    cold_drained_input(&editor_input(content, spans, style), scale, max_w)
}

fn relayout_with_mode(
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

fn assert_line27_retained(
    pl: &ParagraphLayout,
    start: usize,
    end: usize,
    line27_rc: &Rc<BrokenParagraph>,
    label: &str,
) {
    let p = pl
        .resolved_paragraphs()
        .find(|p| p.start_byte() == start && p.end_byte() == end && p.is_shaped())
        .unwrap_or_else(|| panic!("{label}: line 27 must remain shaped at {start}..{end}"));
    assert!(
        Rc::ptr_eq(&p.layout, line27_rc),
        "{label}: filled line 27 must keep identical Rc<BrokenParagraph> before any refill"
    );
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

fn assert_full_parity(inc: &ParagraphLayout, cold: &ParagraphLayout, sample_bytes: &[usize], label: &str) {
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
        assert_eq!(glyph_bits(&a.layout), glyph_bits(&b.layout), "{label}: para {i} glyphs");
    }
    let (fi, fc) = (TextFlow::Paragraphs(inc), TextFlow::Paragraphs(cold));
    for &at in sample_bytes {
        let ci = fi.caret(at, crate::Affinity::Downstream, 2.0);
        let cc = fc.caret(at, crate::Affinity::Downstream, 2.0);
        assert_eq!(
            (ci.x0.to_bits(), ci.y0.to_bits(), ci.x1.to_bits(), ci.y1.to_bits()),
            (cc.x0.to_bits(), cc.y0.to_bits(), cc.x1.to_bits(), cc.y1.to_bits()),
            "{label}: caret at {at}"
        );
        let mid_x = (ci.x0 + ci.x1) * 0.5;
        let mid_y = (ci.y0 + ci.y1) * 0.5;
        let hi = fi.hit(mid_x, mid_y);
        let hc = fc.hit(mid_x, mid_y);
        assert_eq!((hi.index, hi.side, hi.before), (hc.index, hc.side, hc.before), "{label}: hit at {at}");
    }
}

#[test]
fn two_edits_before_one_layout_retain_filled_interior_lines_and_snapshot_immutability() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(360.0);
    let (doc0, ranges) = build_doc_sep(120, "\n", |i| format!("burst line {i:03} content"));

    // Two edits at byte 0 before a single layout pass (`rev 1 -> 2 -> 3`, registering rev 3
    // with `last_edit: 2 -> 3` so `ed.prev_rev != prev_rev` forces the revision-jump diff path).
    let mut doc_step2 = doc0.clone();
    doc_step2.insert(0, 'A');
    let mut doc_step3 = doc_step2.clone();
    doc_step3.insert(1, 'B');
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let h2 = keying::fx_hash_bytes(doc_step2.as_bytes());
    let h3 = keying::fx_hash_bytes(doc_step3.as_bytes());
    let (l27_s, l27_e) = ranges[27];

    for (use_owned, label) in [(false, "borrowed-layout_text"), (true, "owned-layout_text_owned")] {
        let model = if use_owned { 8202u64 } else { 8201u64 };
        let mut ts = local_text_system();
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let TextLayout::Paragraphs(mut pl0) = ts.layout_text_owned(
            &editor_input(&doc0, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected ParagraphLayout");
        };
        assert!(pl0.waiting(), "{label}: initial 120-line layout must be waiting");
        let lh = pl0.waiting_ascii().expect("waiting ascii").height;
        let _ = ts
            .fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, (25.5 * lh, 30.5 * lh), 0.0)
            .expect("partial fill 25..=30");
        assert!(pl0.waiting(), "{label}: lines outside 25..=30 stay waiting");

        let line27_rc = pl0
            .resolved_paragraphs()
            .find(|p| p.start_byte() == l27_s && p.end_byte() == l27_e && p.is_shaped())
            .expect("filled line 27")
            .layout
            .clone();
        let snapshot_rev1 = pl0.clone();
        let snap_id = snapshot_rev1.id();
        let snap_line0_key = snapshot_rev1.paragraphs[0].key;
        let snap_line0_range = { let p0 = snapshot_rev1.paragraph(0).unwrap(); (p0.start, p0.end) };

        // Register rev 3 with `last_edit: 2 -> 3` (skipping layout at rev 2).
        ParagraphLayout::note_edit_hint(
            doc_step3.as_ptr().addr(),
            doc_step3.len(),
            model,
            3,
            h3,
            Some((2, 3, h2, h3, 1, 0, 1)),
        );
        let shaped_before = ts.shaped;
        let tl3 = if use_owned {
            ts.layout_text_owned(
                &editor_input(&doc_step3, &[], style),
                true,
                scale,
                max_w,
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl0)),
            )
        } else {
            ts.layout_text(
                &editor_input(&doc_step3, &[], style),
                true,
                scale,
                max_w,
                Alignment::Start,
                Some(&TextLayout::Paragraphs(pl0)),
            )
        };
        let TextLayout::Paragraphs(pl3) = tl3 else {
            panic!("{label}: expected ParagraphLayout after burst");
        };
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: only line 0 may reshape across 2-edit burst");
        assert!(pl3.waiting(), "{label}: offscreen waiting runs must stay deferred");

        let reused_27 = pl3
            .resolved_paragraphs()
            .find(|p| p.start_byte() == l27_s + 2 && p.end_byte() == l27_e + 2 && p.is_shaped())
            .expect("line 27 must remain shaped at shifted bytes +2");
        assert!(
            Rc::ptr_eq(&reused_27.layout, &line27_rc),
            "{label}: filled line 27 must keep identical Rc<BrokenParagraph> across revision jump"
        );

        // Held rev 1 snapshot stays completely immutable.
        assert_eq!(snapshot_rev1.id(), snap_id);
        assert_eq!(snapshot_rev1.paragraphs[0].key, snap_line0_key);
        assert_eq!({ let p0 = snapshot_rev1.paragraph(0).unwrap(); (p0.start, p0.end) }, snap_line0_range);

        // Drain on isolated `TextSystem` and verify metrics + glyphs + caret + hit parity.
        let filled_inc = drain_isolated(&pl3);
        let filled_cold = cold_drained(&doc_step3, &[], style, scale, max_w);
        let samples = [0, 2, ranges[1].0 + 2, l27_s + 2, l27_s + 8, doc_step3.len()];
        assert_full_parity(&filled_inc, &filled_cold, &samples, label);
    }
}

#[test]
fn revision_jump_preserves_utf8_crlf_bidi_direction_flips_and_spans() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(460.0);

    // Part A: CRLF + shared UTF-8 lead bytes ("café" -> "cafè") + split/join + layout span on a
    // retained line + RTL flip on line 0 with strong LTR line 1 (converges and keeps line 32 Rc!).
    let (mut doc, ranges) = build_doc_sep(140, "\r\n", |i| match i {
        0 => "café visible line zero".into(),
        1 => "Strong LTR line one stops RTL cascade".into(),
        32 => "interior filled target line 032".into(),
        _ => format!("ascii waiting line {i:03} payload"),
    });
    let mut spans = vec![Span::new(ranges[1].0, ranges[1].0 + 6).bold()];
    let mut ts = local_text_system();
    let model_a = 8301u64;
    let h0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model_a, 1, h0, None);
    let TextLayout::Paragraphs(mut pl) = ts.layout_text_owned(
        &editor_input(&doc, &spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected ParagraphLayout");
    };
    let lh = pl.waiting_ascii().expect("waiting ascii").height;
    let _ = ts
        .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (30.5 * lh, 34.5 * lh), 0.0)
        .expect("fill around line 32");
    let (l32_s, l32_e) = ranges[32];
    let line32_rc = pl
        .resolved_paragraphs()
        .find(|p| p.start_byte() == l32_s && p.end_byte() == l32_e && p.is_shaped())
        .expect("filled line 32")
        .layout
        .clone();

    // Burst 1 (rev 1 -> 3): replace "café" (C3 A9) with "cafè" (C3 A8) + insert & remove CRLF split
    // inside line 0, leaving line 0 same length with shared UTF-8 lead byte `0xC3`.
    let e_pos = doc.find('é').unwrap();
    let mut mid_doc = doc.clone();
    mid_doc.replace_range(e_pos..e_pos + 'é'.len_utf8(), "è\r\n");
    let h_mid = keying::fx_hash_bytes(mid_doc.as_bytes());
    doc.replace_range(e_pos..e_pos + 'é'.len_utf8(), "è");
    let h_a3 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model_a,
        3,
        h_a3,
        Some((2, 3, h_mid, h_a3, (e_pos + 'è'.len_utf8()) as u32, 2, 0)),
    );
    let shaped_before = ts.shaped;
    let TextLayout::Paragraphs(pl_utf8) = ts.layout_text_owned(
        &editor_input(&doc, &spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(ts.shaped - shaped_before, 1, "shared UTF-8 lead byte backoff must reshape only line 0");
    assert!(pl_utf8.waiting());
    let l32_after_utf8 = pl_utf8
        .resolved_paragraphs()
        .find(|p| p.start_byte() == l32_s && p.end_byte() == l32_e && p.is_shaped())
        .expect("line 32 after utf8 burst");
    assert!(Rc::ptr_eq(&l32_after_utf8.layout, &line32_rc), "line 32 Rc must survive UTF-8 revision jump");
    assert_full_parity(&drain_isolated(&pl_utf8), &cold_drained(&doc, &spans, style, scale, max_w), &[0, e_pos, ranges[1].0, l32_s], "utf8-crlf-burst");

    // Burst 2 (rev 3 -> 5): flip line 0 to RTL ("مرحبا ") while line 1 is strong LTR.
    // Bounded shaped-tail convergence absorbs line 1 (reusing its layout) and keeps line 32's Rc!
    let prefix_rtl = "مرحبا ";
    let mut doc_step4 = doc.clone();
    doc_step4.insert_str(0, "مرحبا");
    let h_a4 = keying::fx_hash_bytes(doc_step4.as_bytes());
    doc.insert_str(0, prefix_rtl);
    for s in &mut spans {
        s.start += prefix_rtl.len() as u32;
        s.end += prefix_rtl.len() as u32;
    }
    let h_a5 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        model_a,
        5,
        h_a5,
        Some((4, 5, h_a4, h_a5, "مرحبا".len() as u32, 0, 1)),
    );
    let shaped_before_flip = ts.shaped;
    let TextLayout::Paragraphs(pl_flip) = ts.layout_text_owned(
        &editor_input(&doc, &spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_utf8)),
    ) else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(ts.shaped - shaped_before_flip, 1, "converged RTL flip on line 0 must reshape only line 0");
    assert_eq!(pl_flip.paragraphs[0].flow(), Flow::Rtl);
    assert_eq!(pl_flip.paragraphs[1].flow(), Flow::Ltr);
    assert!(pl_flip.waiting(), "converged direction flip must keep offscreen runs deferred");
    let shift = prefix_rtl.len();
    let l32_after_flip = pl_flip
        .resolved_paragraphs()
        .find(|p| p.start_byte() == l32_s + shift && p.end_byte() == l32_e + shift && p.is_shaped())
        .expect("line 32 after converged RTL flip");
    assert!(Rc::ptr_eq(&l32_after_flip.layout, &line32_rc), "line 32 Rc must survive converged RTL flip");
    assert_full_parity(
        &drain_isolated(&pl_flip),
        &cold_drained(&doc, &spans, style, scale, max_w),
        &[0, shift, ranges[1].0 + shift, l32_s + shift],
        "converged-rtl-flip",
    );

    // Part B: 160-line all-neutral ASCII tail after an LTR -> RTL flip across a revision jump
    // cannot converge across `LAZY_MIN` -> falls back cleanly and `tail_runs` defers into RTL
    // waiting runs (`shaped < 40`, all `Flow::Rtl`, bit-exact parity).
    let (mut neutral_doc, _) = build_doc_sep(161, "\n", |i| {
        if i == 0 {
            "hello".into()
        } else {
            format!("12345 {i:04} 67890")
        }
    });
    let mut ts_n = local_text_system();
    let model_b = 8302u64;
    let hn0 = keying::fx_hash_bytes(neutral_doc.as_bytes());
    ParagraphLayout::note_edit_hint(neutral_doc.as_ptr().addr(), neutral_doc.len(), model_b, 1, hn0, None);
    let TextLayout::Paragraphs(pl_n0) = ts_n.layout_text_owned(
        &editor_input(&neutral_doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected neutral ParagraphLayout");
    };
    assert!(pl_n0.waiting());

    // Two edits on line 0 ("hello" -> "" -> "مرحبا") before layout (rev 1 -> 3).
    let mut n_mid = neutral_doc.clone();
    n_mid.replace_range(0..5, "");
    let hn2 = keying::fx_hash_bytes(n_mid.as_bytes());
    neutral_doc.replace_range(0..5, "مرحبا");
    let hn3 = keying::fx_hash_bytes(neutral_doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        neutral_doc.as_ptr().addr(),
        neutral_doc.len(),
        model_b,
        3,
        hn3,
        Some((2, 3, hn2, hn3, 0, 0, "مرحبا".len() as u32)),
    );
    let shaped_before_n = ts_n.shaped;
    let TextLayout::Paragraphs(pl_n3) = ts_n.layout_text_owned(
        &editor_input(&neutral_doc, &[], style),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_n0)),
    ) else {
        panic!("expected neutral RTL ParagraphLayout");
    };
    let shaped_delta_n = ts_n.shaped - shaped_before_n;
    assert!(
        shaped_delta_n < 40,
        "160-line neutral tail after LTR->RTL flip must defer into RTL waiting runs, shaped {shaped_delta_n}"
    );
    assert!(pl_n3.waiting(), "neutral RTL tail must retain waiting runs");
    assert!(
        pl_n3.paragraphs.iter().all(|p| p.flow() == Flow::Rtl),
        "every shaped line and waiting run in neutral tail must inherit Flow::Rtl"
    );
    assert_full_parity(
        &drain_isolated(&pl_n3),
        &cold_drained(&neutral_doc, &[], style, scale, max_w),
        &[0, "مرحبا".len(), neutral_doc.len() / 2, neutral_doc.len()],
        "neutral-tail-rtl-defer",
    );
}

#[test]
fn ime_preedit_lifecycle_retains_filled_paragraphs_and_snapshot_before_refill() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(360.0);
    let (doc0, ranges) = build_doc_sep(120, "\n", |i| format!("ime line {i:03} content"));
    let (l27_s, l27_e) = ranges[27];

    let mut doc_pre1 = doc0.clone();
    doc_pre1.insert(3, 'n');
    let mut doc_pre2 = doc0.clone();
    doc_pre2.insert(3, 'に');
    let mut doc_commit = doc0.clone();
    doc_commit.insert(3, '日');
    let hi_len = "日".len();
    let ni_len = "に".len();
    let mut doc_next = doc_commit.clone();
    doc_next.insert(3 + hi_len, 'y');
    let mut doc_cancel_y = doc0.clone();
    doc_cancel_y.insert(3, 'y');

    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    let h_commit = keying::fx_hash_bytes(doc_commit.as_bytes());
    let h_next = keying::fx_hash_bytes(doc_next.as_bytes());
    let h_cancel_y = keying::fx_hash_bytes(doc_cancel_y.as_bytes());

    for (use_owned, label) in [(false, "borrowed-layout_text"), (true, "owned-layout_text_owned")] {
        let model = if use_owned { 8402u64 } else { 8401u64 };
        let mut ts = local_text_system();
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let TextLayout::Paragraphs(mut pl0) = ts.layout_text_owned(
            &editor_input(&doc0, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}: expected initial ParagraphLayout");
        };
        assert!(pl0.waiting(), "{label}: initial 120-line layout must be waiting");
        let lh = pl0.waiting_ascii().expect("waiting ascii").height;
        let _ = ts
            .fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, (25.5 * lh, 30.5 * lh), 0.0)
            .expect("partial fill 25..=30");
        assert!(pl0.waiting(), "{label}: offscreen lines outside 25..=30 must stay waiting");

        let line27_rc = pl0
            .resolved_paragraphs()
            .find(|p| p.start_byte() == l27_s && p.end_byte() == l27_e && p.is_shaped())
            .expect("filled line 27")
            .layout
            .clone();
        let snapshot_rev1 = pl0.clone();
        let snap_id = snapshot_rev1.id();
        let snap_line0_key = snapshot_rev1.paragraphs[0].key;
        let snap_line0_range = { let p0 = snapshot_rev1.paragraph(0).unwrap(); (p0.start, p0.end) };

        // 1. Start preedit "n" at byte 3 (display text has no EditHint).
        keying::clear_edit_hints();
        let shaped_before = ts.shaped;
        let pl_pre1 = relayout_with_mode(&mut ts, &editor_input(&doc_pre1, &[], style), scale, max_w, pl0, use_owned, label);
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: preedit start must reshape only line 0");
        assert!(pl_pre1.waiting(), "{label}: preedit start must keep offscreen waiting runs");
        assert_line27_retained(&pl_pre1, l27_s + 1, l27_e + 1, &line27_rc, &format!("{label}/preedit-start"));
        assert_full_parity(
            &drain_isolated(&pl_pre1),
            &cold_drained(&doc_pre1, &[], style, scale, max_w),
            &[0, 3, 4, ranges[1].0 + 1, l27_s + 1, doc_pre1.len()],
            &format!("{label}/preedit-start"),
        );

        // 2. Update preedit "n" -> "に" (still unhinted).
        keying::clear_edit_hints();
        let shaped_before = ts.shaped;
        let pl_pre2 = relayout_with_mode(&mut ts, &editor_input(&doc_pre2, &[], style), scale, max_w, pl_pre1, use_owned, label);
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: preedit update must reshape only line 0");
        assert!(pl_pre2.waiting(), "{label}: preedit update must keep offscreen waiting runs");
        assert_line27_retained(&pl_pre2, l27_s + ni_len, l27_e + ni_len, &line27_rc, &format!("{label}/preedit-update"));
        assert_full_parity(
            &drain_isolated(&pl_pre2),
            &cold_drained(&doc_pre2, &[], style, scale, max_w),
            &[0, 3, 3 + ni_len, ranges[1].0 + ni_len, l27_s + ni_len, doc_pre2.len()],
            &format!("{label}/preedit-update"),
        );

        // 3. Accept "に" -> "日" (direct hint rev = 2, last_edit: 1 -> 2).
        ParagraphLayout::note_edit_hint(
            doc_commit.as_ptr().addr(),
            doc_commit.len(),
            model,
            2,
            h_commit,
            Some((1, 2, h0, h_commit, 3, 0, hi_len as u32)),
        );
        let shaped_before = ts.shaped;
        let pl_commit = relayout_with_mode(&mut ts, &editor_input(&doc_commit, &[], style), scale, max_w, pl_pre2, use_owned, label);
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: preedit commit must reshape only line 0");
        assert!(pl_commit.waiting(), "{label}: preedit commit must keep offscreen waiting runs");
        assert_line27_retained(&pl_commit, l27_s + hi_len, l27_e + hi_len, &line27_rc, &format!("{label}/preedit-commit"));
        assert_full_parity(
            &drain_isolated(&pl_commit),
            &cold_drained(&doc_commit, &[], style, scale, max_w),
            &[0, 3, 3 + hi_len, ranges[1].0 + hi_len, l27_s + hi_len, doc_commit.len()],
            &format!("{label}/preedit-commit"),
        );

        // 4. Next ordinary key 'y' (rev = 3, last_edit: 2 -> 3) resumes O(1) hint_diff fast path.
        ParagraphLayout::note_edit_hint(
            doc_next.as_ptr().addr(),
            doc_next.len(),
            model,
            3,
            h_next,
            Some((2, 3, h_commit, h_next, (3 + hi_len) as u32, 0, 1)),
        );
        let shaped_before = ts.shaped;
        let pl_next = relayout_with_mode(&mut ts, &editor_input(&doc_next, &[], style), scale, max_w, pl_commit, use_owned, label);
        assert_eq!(ts.shaped - shaped_before, 1, "{label}: post-commit key must reshape only line 0");
        assert!(pl_next.waiting(), "{label}: post-commit key must keep offscreen waiting runs");
        assert_line27_retained(&pl_next, l27_s + hi_len + 1, l27_e + hi_len + 1, &line27_rc, &format!("{label}/post-commit-key"));
        assert_eq!(snapshot_rev1.id(), snap_id);
        assert_eq!(snapshot_rev1.paragraphs[0].key, snap_line0_key);
        assert_eq!({ let p0 = snapshot_rev1.paragraph(0).unwrap(); (p0.start, p0.end) }, snap_line0_range);
        assert_full_parity(
            &drain_isolated(&pl_next),
            &cold_drained(&doc_next, &[], style, scale, max_w),
            &[0, 3, 3 + hi_len + 1, ranges[1].0 + hi_len + 1, l27_s + hi_len + 1, doc_next.len()],
            &format!("{label}/post-commit-key"),
        );

        // 5. Cancel branch: start preedit "n" -> cancel back to doc0 (rev = 1) -> type 'y' (rev = 2).
        let model_c = model + 100;
        let mut ts_c = local_text_system();
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model_c, 1, h0, None);
        let TextLayout::Paragraphs(mut pl_c0) = ts_c.layout_text_owned(
            &editor_input(&doc0, &[], style),
            true,
            scale,
            max_w,
            Alignment::Start,
            None,
        ) else {
            panic!("{label}/cancel: expected initial ParagraphLayout");
        };
        let lh_c = pl_c0.waiting_ascii().expect("waiting ascii").height;
        let _ = ts_c
            .fill_paragraphs_in_place(&mut pl_c0, std::time::Duration::MAX, (25.5 * lh_c, 30.5 * lh_c), 0.0)
            .expect("partial fill cancel branch");
        let line27_c_rc = pl_c0
            .resolved_paragraphs()
            .find(|p| p.start_byte() == l27_s && p.end_byte() == l27_e && p.is_shaped())
            .expect("filled line 27 cancel branch")
            .layout
            .clone();
        let snap_c = pl_c0.clone();
        let snap_c_id = snap_c.id();
        let snap_c_key = snap_c.paragraphs[0].key;

        keying::clear_edit_hints();
        let shaped_before = ts_c.shaped;
        let pl_c_pre = relayout_with_mode(&mut ts_c, &editor_input(&doc_pre1, &[], style), scale, max_w, pl_c0, use_owned, label);
        assert_eq!(ts_c.shaped - shaped_before, 1, "{label}/cancel: preedit start must reshape only line 0");
        assert_line27_retained(&pl_c_pre, l27_s + 1, l27_e + 1, &line27_c_rc, &format!("{label}/cancel-start"));

        // Clear caches so canceling back to doc0 exercises `reuse_bounds` instead of a cache hit.
        ts_c.paragraphs.clear();
        ts_c.layouts.clear();
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model_c, 1, h0, None);
        let shaped_before = ts_c.shaped;
        let pl_c_back = relayout_with_mode(&mut ts_c, &editor_input(&doc0, &[], style), scale, max_w, pl_c_pre, use_owned, label);
        assert_eq!(ts_c.shaped - shaped_before, 1, "{label}/cancel: cancel to doc0 must reshape only line 0");
        assert!(pl_c_back.waiting(), "{label}/cancel: cancel to doc0 must keep offscreen waiting runs");
        assert_line27_retained(&pl_c_back, l27_s, l27_e, &line27_c_rc, &format!("{label}/cancel-back"));
        assert_full_parity(
            &drain_isolated(&pl_c_back),
            &cold_drained(&doc0, &[], style, scale, max_w),
            &[0, 3, ranges[1].0, l27_s, doc0.len()],
            &format!("{label}/cancel-back"),
        );

        ParagraphLayout::note_edit_hint(
            doc_cancel_y.as_ptr().addr(),
            doc_cancel_y.len(),
            model_c,
            2,
            h_cancel_y,
            Some((1, 2, h0, h_cancel_y, 3, 0, 1)),
        );
        let shaped_before = ts_c.shaped;
        let pl_c_y = relayout_with_mode(&mut ts_c, &editor_input(&doc_cancel_y, &[], style), scale, max_w, pl_c_back, use_owned, label);
        assert_eq!(ts_c.shaped - shaped_before, 1, "{label}/cancel: post-cancel key must reshape only line 0");
        assert!(pl_c_y.waiting(), "{label}/cancel: post-cancel key must keep offscreen waiting runs");
        assert_line27_retained(&pl_c_y, l27_s + 1, l27_e + 1, &line27_c_rc, &format!("{label}/cancel-key"));
        assert_eq!(snap_c.id(), snap_c_id);
        assert_eq!(snap_c.paragraphs[0].key, snap_c_key);
        assert_full_parity(
            &drain_isolated(&pl_c_y),
            &cold_drained(&doc_cancel_y, &[], style, scale, max_w),
            &[0, 3, 4, ranges[1].0 + 1, l27_s + 1, doc_cancel_y.len()],
            &format!("{label}/cancel-key"),
        );
    }
    keying::clear_edit_hints();
}

#[test]
fn unhinted_display_transitions_preserve_prepared_lines_across_scripts_combining_marks_newlines_and_spans() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;
    let max_w = Some(460.0);
    let (mut doc, ranges) = build_doc_sep(140, "\r\n", |i| match i {
        0 => "café initial display line 000".into(),
        1 => "Strong LTR line 001 absorbs RTL flip".into(),
        27 => "spanned prepared target line 027".into(),
        _ => format!("ascii waiting line {i:03} payload"),
    });
    let (l27_s, l27_e) = ranges[27];
    let mut spans = vec![Span::new(l27_s, l27_s + 7).bold()];

    let mut ts = local_text_system();
    let h0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), 8501, 1, h0, None);
    let TextLayout::Paragraphs(mut pl) = ts.layout_text_owned(
        &editor_input(&doc, &spans, style),
        true,
        scale,
        max_w,
        Alignment::Start,
        None,
    ) else {
        panic!("expected initial ParagraphLayout");
    };
    assert!(pl.waiting(), "initial 140-line CRLF layout must have waiting runs");
    let lh = pl.waiting_ascii().expect("waiting ascii").height;
    let _ = ts
        .fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (25.5 * lh, 30.5 * lh), 0.0)
        .expect("partial fill around line 27");
    assert!(pl.waiting(), "offscreen runs outside 25..=30 must stay waiting");
    let line27_rc = pl
        .resolved_paragraphs()
        .find(|p| p.start_byte() == l27_s && p.end_byte() == l27_e && p.is_shaped())
        .expect("filled bold line 27")
        .layout
        .clone();

    let mut shift = 0usize;
    let shift_spans = |spans: &mut [Span], delta: usize| {
        for s in spans {
            s.start += delta as u32;
            s.end += delta as u32;
        }
    };

    // 1. Japanese multi-byte preedit text on line 0 (unhinted).
    keying::clear_edit_hints();
    let jp = "日本語かな";
    let jp_at = doc.find("initial").unwrap();
    doc.insert_str(jp_at, jp);
    shift += jp.len();
    shift_spans(&mut spans, jp.len());
    let shaped_before = ts.shaped;
    pl = relayout_with_mode(&mut ts, &editor_input(&doc, &spans, style), scale, max_w, pl, true, "unhinted-japanese");
    assert_eq!(ts.shaped - shaped_before, 1, "Japanese unhinted edit must reshape only line 0");
    assert!(pl.waiting());
    assert_line27_retained(&pl, l27_s + shift, l27_e + shift, &line27_rc, "unhinted-japanese");
    assert_full_parity(
        &drain_isolated(&pl),
        &cold_drained(&doc, &spans, style, scale, max_w),
        &[0, jp_at, jp_at + jp.len(), ranges[1].0 + shift, l27_s + shift],
        "unhinted-japanese",
    );

    // 2. Hebrew RTL flip on line 0 converging against strong LTR line 1 while retaining line 27.
    let heb = "שלום ";
    doc.insert_str(0, heb);
    shift += heb.len();
    shift_spans(&mut spans, heb.len());
    let shaped_before = ts.shaped;
    pl = relayout_with_mode(&mut ts, &editor_input(&doc, &spans, style), scale, max_w, pl, true, "unhinted-hebrew-rtl");
    assert_eq!(ts.shaped - shaped_before, 1, "converged Hebrew RTL flip must reshape only line 0");
    assert_eq!(pl.paragraphs[0].flow(), Flow::Rtl);
    assert_eq!(pl.paragraphs[1].flow(), Flow::Ltr);
    assert!(pl.waiting());
    assert_line27_retained(&pl, l27_s + shift, l27_e + shift, &line27_rc, "unhinted-hebrew-rtl");
    let l27_after_heb = pl
        .resolved_paragraphs()
        .find(|p| p.start_byte() == l27_s + shift && p.end_byte() == l27_e + shift)
        .expect("line 27 after Hebrew flip");
    assert_eq!(l27_after_heb.flow(), Flow::Ltr, "line 27 must keep Flow::Ltr after converged RTL flip");
    assert_full_parity(
        &drain_isolated(&pl),
        &cold_drained(&doc, &spans, style, scale, max_w),
        &[0, heb.len(), ranges[1].0 + shift, l27_s + shift],
        "unhinted-hebrew-rtl",
    );

    // 3a. Shared UTF-8 lead byte ('é' C3 A9 -> 'ê' C3 AA) exercises char-boundary backoff.
    let e_pos = doc.find('é').unwrap();
    doc.replace_range(e_pos..e_pos + 'é'.len_utf8(), "ê");
    let shaped_before = ts.shaped;
    pl = relayout_with_mode(&mut ts, &editor_input(&doc, &spans, style), scale, max_w, pl, true, "unhinted-utf8-lead");
    assert_eq!(ts.shaped - shaped_before, 1, "shared UTF-8 lead byte edit must reshape only line 0");
    assert!(pl.waiting());
    assert_line27_retained(&pl, l27_s + shift, l27_e + shift, &line27_rc, "unhinted-utf8-lead");
    assert_full_parity(
        &drain_isolated(&pl),
        &cold_drained(&doc, &spans, style, scale, max_w),
        &[0, e_pos, ranges[1].0 + shift, l27_s + shift],
        "unhinted-utf8-lead",
    );

    // 3b. Decomposed combining mark "e\u{0301}" inserted on line 0.
    let comb = "e\u{0301}";
    let comb_at = e_pos + 'ê'.len_utf8();
    doc.insert_str(comb_at, comb);
    shift += comb.len();
    shift_spans(&mut spans, comb.len());
    let shaped_before = ts.shaped;
    pl = relayout_with_mode(&mut ts, &editor_input(&doc, &spans, style), scale, max_w, pl, true, "unhinted-combining");
    assert_eq!(ts.shaped - shaped_before, 1, "combining mark insert must reshape only line 0");
    assert!(pl.waiting());
    assert_line27_retained(&pl, l27_s + shift, l27_e + shift, &line27_rc, "unhinted-combining");
    assert_full_parity(
        &drain_isolated(&pl),
        &cold_drained(&doc, &spans, style, scale, max_w),
        &[0, comb_at, comb_at + comb.len(), ranges[1].0 + shift, l27_s + shift],
        "unhinted-combining",
    );

    // 4. Multi-line preedit "pre1\r\npre2" splits line 0 into 2 paragraphs while keeping line 27.
    let ml = "pre1\r\npre2";
    let ml_at = doc.find("display").unwrap();
    doc.insert_str(ml_at, ml);
    shift += ml.len();
    shift_spans(&mut spans, ml.len());
    let shaped_before = ts.shaped;
    pl = relayout_with_mode(&mut ts, &editor_input(&doc, &spans, style), scale, max_w, pl, true, "unhinted-multiline");
    assert_eq!(ts.shaped - shaped_before, 2, "multi-line CRLF preedit split must reshape only the 2 split lines");
    assert!(pl.waiting());
    assert_line27_retained(&pl, l27_s + shift, l27_e + shift, &line27_rc, "unhinted-multiline");
    assert_full_parity(
        &drain_isolated(&pl),
        &cold_drained(&doc, &spans, style, scale, max_w),
        &[0, ml_at, ml_at + 6, ranges[1].0 + shift, l27_s + shift],
        "unhinted-multiline",
    );

    // 5. Negative control: wrap_anywhere false -> true must reject reuse and match cold_drained bit-for-bit.
    let mut wrap_spec = editor_input(&doc, &spans, style);
    wrap_spec.wrap_anywhere = true;
    let shaped_before = ts.shaped;
    let pl_wrap = relayout_with_mode(&mut ts, &wrap_spec, scale, max_w, pl, true, "wrap-anywhere-negative");
    assert!(ts.shaped - shaped_before > 2, "wrap_anywhere change must reject reuse and rebuild eager lines");
    let wrap_l27 = pl_wrap
        .resolved_paragraphs()
        .find(|p| p.start_byte() == l27_s + shift && p.end_byte() == l27_e + shift && p.is_shaped())
        .expect("spanned line 27 must be eagerly shaped under wrap_anywhere");
    assert!(!Rc::ptr_eq(&wrap_l27.layout, &line27_rc), "wrap_anywhere change must not reuse prior Rc<BrokenParagraph>");
    assert_full_parity(
        &drain_isolated(&pl_wrap),
        &cold_drained_input(&wrap_spec, scale, max_w),
        &[0, ml_at, ranges[1].0 + shift, l27_s + shift, doc.len()],
        "wrap-anywhere-negative",
    );
}

#[test]
fn pasted_wrapping_arrow_code_lines_defer_and_match_shaped_geometry() {
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0_f32;
    let arrow = "x -> y words words more plain words here and";
    let code = "fn example(x: u32) -> u32 { let y = x * 2 + 1; y } // pasted code line";
    let (arrow_doc, arrow_ranges) = build_doc_sep(300, "\n", |_| arrow.to_owned());
    let (code_doc, code_ranges) = build_doc_sep(300, "\n", |_| code.to_owned());

    // 1. Pasting 300 wrapping contextual-rule lines at certified widths (away from wrap-point
    //    straddling) defers interior rows with exact line counts, exact heights, and no fill drift.
    for (label, doc, ranges, mw) in [
        ("arrow-360", &arrow_doc, &arrow_ranges, 360.0_f32),
        ("code-760", &code_doc, &code_ranges, 760.0_f32),
    ] {
        let mut ts = local_text_system();
        let prev = ts.layout_text(&editor_input("x\ny", &[], style), true, scale, Some(mw), Alignment::Start, None);
        let TextLayout::Paragraphs(pl) = ts.layout_text(&editor_input(doc, &[], style), true, scale, Some(mw), Alignment::Start, Some(&prev)) else {
            panic!("{label}: expected ParagraphLayout");
        };
        let shaped = pl.paragraphs.iter().filter(|p| p.is_shaped()).count();
        assert!(pl.waiting(), "{label}: must remain waiting after paste");
        assert!(shaped <= EAGER_START + EAGER_END + 2, "{label}: expected <= 30 shaped, got {shaped}");
        let mid = ranges[150].0;
        assert!(!pl.piece_at(mid).shaped, "{label}: interior row must be deferred");
        let drained = drain_isolated(&pl);
        assert_eq!(drained.paragraphs.len(), 300);
        assert!(!drained.waiting());
        assert_eq!(pl.total_visual_lines(), drained.total_visual_lines(), "{label}: exact visual lines");
        assert_eq!(pl.height.to_bits(), drained.height.to_bits(), "{label}: exact height");
        let mut fill_pl = Rc::clone(&pl);
        let mut fill_ts = local_text_system();
        assert_ne!(
            fill_ts.fill_paragraphs_in_place(&mut fill_pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY),
            Some(true),
            "{label}: certified wrap height must not move on fill"
        );
    }

    // 2. Ambiguous widths where contextual bounds straddle a wrap point (331 px: 3 vs 2 lines;
    //    400 px: `plain` shifts from line 2 to line 1) must stay eager with exact vertical metrics.
    for (label, doc, ranges, mw) in [
        ("arrow-331", &arrow_doc, &arrow_ranges, 331.0_f32),
        ("arrow-400", &arrow_doc, &arrow_ranges, 400.0_f32),
    ] {
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl) = ts.layout_text(&editor_input(doc, &[], style), true, scale, Some(mw), Alignment::Start, None) else {
            panic!("{label}: expected ParagraphLayout");
        };
        assert!(pl.piece_at(ranges[150].0).shaped, "{label}: ambiguous wrap width must shape eagerly");
        let cold = cold_drained(doc, &[], style, scale, Some(mw));
        assert_eq!(pl.total_visual_lines(), cold.total_visual_lines(), "{label}: visual lines");
        assert_eq!(pl.height.to_bits(), cold.height.to_bits(), "{label}: height");
    }

    // 3. Deferred-vs-shaped geometry parity (visual_line, caret, hit-test, range_boxes,
    //    inline_range_boxes) across Start, Center, and Right alignments, plus local prepare_*.
    let (ms, me) = arrow_ranges[150];
    for align in [Alignment::Start, Alignment::Center, Alignment::Right] {
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl) = ts.layout_text(&editor_input(&arrow_doc, &[], style), true, scale, Some(360.0), align, None) else {
            panic!("{align:?}: expected ParagraphLayout");
        };
        assert!(pl.waiting() && !pl.piece_at(ms).shaped, "{align:?}: row 150 must be deferred");
        let drained = drain_isolated(&pl);
        assert_eq!(pl.total_visual_lines(), drained.total_visual_lines(), "{align:?}: lines");
        assert_eq!(pl.height.to_bits(), drained.height.to_bits(), "{align:?}: height");
        let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
        for at in ms..=me {
            for side in [crate::Affinity::Upstream, crate::Affinity::Downstream] {
                assert_eq!(wf.visual_line(at, side), df.visual_line(at, side), "{align:?} at={at} {side:?}");
                let (wc, dc) = (wf.caret(at, side, 2.0), df.caret(at, side, 2.0));
                assert!((wc.x0 - dc.x0).abs() <= 1e-4, "{align:?} at={at} {side:?}: caret {} vs {}", wc.x0, dc.x0);
                assert_eq!(wc.y0.to_bits(), dc.y0.to_bits(), "{align:?} at={at} {side:?}: caret y0");
            }
        }
        let (y0, y1) = wf.line_bounds(ms, crate::Affinity::Downstream);
        let ym = 0.5 * (y0 + y1);
        for step in 0..=180 {
            let x = step as f32 * 2.0;
            let (wh, dh) = (wf.hit(x, ym), df.hit(x, ym));
            assert_eq!((wh.index, wh.side), (dh.index, dh.side), "{align:?} hit mismatch at x={x}");
        }
        for (a, b) in [(ms, me), (ms + 1, ms + 12), (ms + 2, me - 3), (ms, me + 1)] {
            let (wb, db) = (wf.range_boxes(a, b, false), df.range_boxes(a, b, false));
            assert_eq!(wb.len(), db.len(), "{align:?} range {a}..{b} len");
            for (w, d) in wb.iter().zip(&db) {
                assert!((w.0.x0 - d.0.x0).abs() <= 1e-4 && (w.0.x1 - d.0.x1).abs() <= 1e-4, "{align:?} range {a}..{b}: {:?} vs {:?}", w.0, d.0);
                assert_eq!((w.0.y0.to_bits(), w.0.y1.to_bits()), (d.0.y0.to_bits(), d.0.y1.to_bits()));
            }
        }
        let (wi, di) = (wf.inline_range_boxes(ms + 1, me - 2), df.inline_range_boxes(ms + 1, me - 2));
        assert_eq!(wi.len(), di.len(), "{align:?} inline len");
        for (w, d) in wi.iter().zip(&di) {
            assert!((w.x0 - d.x0).abs() <= 1e-4 && (w.x1 - d.x1).abs() <= 1e-4, "{align:?} inline: {w:?} vs {d:?}");
        }
    }

    let at = ms + 4;
    let mut ts_b = local_text_system();
    let TextLayout::Paragraphs(mut pl_b) = ts_b.layout_text(&editor_input(&arrow_doc, &[], style), true, scale, Some(360.0), Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    ts_b.prepare_byte(&mut pl_b, at);
    assert!(pl_b.piece_at(at).shaped && pl_b.waiting() && !pl_b.piece_at(arrow_ranges[50].0).shaped && !pl_b.piece_at(arrow_ranges[250].0).shaped);

    let mut ts_h = local_text_system();
    let TextLayout::Paragraphs(mut pl_h) = ts_h.layout_text(&editor_input(&arrow_doc, &[], style), true, scale, Some(360.0), Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    ts_h.prepare_highlights(&mut pl_h, &[crate::TextHighlight::new(at..at + 2, rune_core::color::Color::WHITE)]);
    assert!(pl_h.piece_at(at).shaped && pl_h.waiting() && !pl_h.piece_at(arrow_ranges[50].0).shaped && !pl_h.piece_at(arrow_ranges[250].0).shaped);
}