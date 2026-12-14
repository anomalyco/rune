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
    let mut cloned = pl.clone();
    let _ = verify_ts.fill_paragraphs_in_place(&mut cloned, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!cloned.waiting(), "isolated drain must finish all waiting paragraphs");
    cloned
}

fn cold_drained(content: &str, spans: &[Span], style: TextStyle, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut cold_ts = local_text_system();
    let TextLayout::Paragraphs(raw) = cold_ts.layout_text(&editor_input(content, spans, style), true, scale, max_w, Alignment::Start, None) else {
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

fn glyph_bits(l: &Layout<Ink>) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(run) = item {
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
    for (i, (a, b)) in inc.paragraphs.iter().zip(&cold.paragraphs).enumerate() {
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
        let ci = fi.caret(at, parley::layout::Affinity::Downstream, 2.0);
        let cc = fc.caret(at, parley::layout::Affinity::Downstream, 2.0);
        assert_eq!(
            (ci.x0.to_bits(), ci.y0.to_bits(), ci.x1.to_bits(), ci.y1.to_bits()),
            (cc.x0.to_bits(), cc.y0.to_bits(), cc.x1.to_bits(), cc.y1.to_bits()),
            "{label}: caret at {at}"
        );
        let mid_x = ((ci.x0 + ci.x1) * 0.5) as f32;
        let mid_y = ((ci.y0 + ci.y1) * 0.5) as f32;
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
            .paragraphs
            .iter()
            .find(|p| p.start_byte() == l27_s && p.end_byte() == l27_e && p.is_shaped())
            .expect("filled line 27")
            .layout
            .clone();
        let snapshot_rev1 = pl0.clone();
        let snap_id = snapshot_rev1.id();
        let snap_line0_key = snapshot_rev1.paragraphs[0].key;
        let snap_line0_range = (snapshot_rev1.paragraphs[0].start, snapshot_rev1.paragraphs[0].end);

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
            .paragraphs
            .iter()
            .find(|p| p.start_byte() == l27_s + 2 && p.end_byte() == l27_e + 2 && p.is_shaped())
            .expect("line 27 must remain shaped at shifted bytes +2");
        assert!(
            Rc::ptr_eq(&reused_27.layout, &line27_rc),
            "{label}: filled line 27 must keep identical Rc<Layout<Ink>> across revision jump"
        );

        // Held rev 1 snapshot stays completely immutable.
        assert_eq!(snapshot_rev1.id(), snap_id);
        assert_eq!(snapshot_rev1.paragraphs[0].key, snap_line0_key);
        assert_eq!((snapshot_rev1.paragraphs[0].start, snapshot_rev1.paragraphs[0].end), snap_line0_range);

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
        .paragraphs
        .iter()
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
        .paragraphs
        .iter()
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
        .paragraphs
        .iter()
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