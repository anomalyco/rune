use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("{label}: expected ParagraphLayout"),
    }
}

fn editor_input<'a>(content: &'a str, style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn build_doc(
    count: usize,
    sep: &str,
    make_line: impl Fn(usize) -> String,
) -> (String, Vec<(usize, usize)>) {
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
    let _filled = ts.fill_paragraphs_in_place(
        &mut pl,
        std::time::Duration::MAX,
        (0.0, f32::INFINITY),
        f32::INFINITY,
    );
    assert!(
        !pl.waiting(),
        "finish_fill must drain all waiting paragraphs"
    );
    pl
}

fn bb_bits(bb: Option<BoundingBox>) -> Option<[u32; 4]> {
    bb.map(|b| {
        [
            b.x0.to_bits(),
            b.y0.to_bits(),
            b.x1.to_bits(),
            b.y1.to_bits(),
        ]
    })
}

fn fold_oracle(flow: TextFlow<'_>, a: usize, b: usize, pill_boxes: bool) -> Option<BoundingBox> {
    let mut iter = flow
        .range_boxes(a, b, pill_boxes)
        .into_iter()
        .map(|(bb, _)| bb);
    let mut acc = iter.next()?;
    for bb in iter {
        acc.x0 = acc.x0.min(bb.x0);
        acc.y0 = acc.y0.min(bb.y0);
        acc.x1 = acc.x1.max(bb.x1);
        acc.y1 = acc.y1.max(bb.y1);
    }
    Some(acc)
}

fn assert_bounds_parity(
    flow: TextFlow<'_>,
    a: usize,
    b: usize,
    pill_boxes: bool,
    cache: &mut Option<Box<RangeBoundsCache>>,
    label: &str,
) -> Option<BoundingBox> {
    let expected = fold_oracle(flow, a, b, pill_boxes);
    let uncached = flow.range_bounds(a, b, pill_boxes);
    let _ = flow::take_range_bounds_para_visits();
    let cached = flow.range_bounds_with_cache(a, b, pill_boxes, Some(cache));
    assert_eq!(
        bb_bits(uncached),
        bb_bits(expected),
        "{label}: uncached {a}..{b} mismatch"
    );
    assert_eq!(
        bb_bits(cached),
        bb_bits(expected),
        "{label}: cached {a}..{b} mismatch"
    );
    cached
}

#[test]
fn range_bounds_matches_oracle_across_alignments_wrapping_scale_bidi_crlf_and_blanks() {
    let mut ts = local_text_system();
    let cases = [
        (
            "plain",
            TextStyle::new(14.0, 400.0).lh(20.0),
            1.0,
            Some(300.0),
            Alignment::Start,
            "\n",
        ),
        (
            "frac-1.25x",
            TextStyle::new(15.0, 400.0).lh(21.0),
            1.25,
            Some(220.0),
            Alignment::Start,
            "\n",
        ),
        (
            "wrapped",
            TextStyle::new(14.0, 400.0).lh(20.0),
            1.0,
            Some(90.0),
            Alignment::Start,
            "\n",
        ),
        (
            "center",
            TextStyle::new(14.0, 400.0).lh(20.0),
            1.5,
            Some(260.0),
            Alignment::Center,
            "\n",
        ),
        (
            "right",
            TextStyle::new(14.0, 400.0).lh(20.0),
            1.0,
            Some(260.0),
            Alignment::Right,
            "\n",
        ),
        (
            "justify",
            TextStyle::new(14.0, 400.0).lh(20.0),
            1.0,
            Some(140.0),
            Alignment::Justify,
            "\n",
        ),
        (
            "nowrap-rtl",
            TextStyle::new(14.0, 400.0).lh(20.0),
            1.0,
            None,
            Alignment::Start,
            "\n",
        ),
        (
            "crlf",
            TextStyle::new(14.0, 400.0).lh(20.0),
            1.0,
            Some(260.0),
            Alignment::Start,
            "\r\n",
        ),
    ];
    let lines = [
        "alpha beta gamma delta",
        "",
        "short",
        "مرحبا hello بالعالم",
        "a much longer wrapped line of text to test multi-line paragraphs cleanly",
        "",
        "שלום world",
        "end",
    ];
    for (name, style, scale, max_w, align, sep) in cases {
        let mut doc = lines.join(sep);
        doc.push_str(sep);
        let pl = expect_pl(
            ts.layout_text_owned(&editor_input(&doc, style), true, scale, max_w, align, None),
            name,
        );
        let pl = finish_fill(&mut ts, pl);
        let flow = TextFlow::Paragraphs(&pl);
        let mut cache = None;
        let boundaries: Vec<usize> = doc
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(doc.len()))
            .collect();
        // Empty, collapsed, and reversed ranges return None.
        assert_eq!(
            assert_bounds_parity(flow, 0, 0, true, &mut cache, name),
            None
        );
        assert_eq!(
            assert_bounds_parity(flow, 5, 5, true, &mut cache, name),
            None
        );
        assert_eq!(
            assert_bounds_parity(flow, 10, 4, true, &mut cache, name),
            None
        );
        assert!(cache.is_none());
        // Sample endpoint pairs covering single-line, multi-line, blank, and BiDi boundaries.
        let step = (boundaries.len() / 16).max(1);
        for &a in boundaries.iter().step_by(step) {
            for &b in boundaries.iter().step_by(step) {
                let _bounds = assert_bounds_parity(flow, a, b, true, &mut cache, name);
            }
        }
        // Toggle pill_boxes.
        let _unpilled = assert_bounds_parity(flow, 0, doc.len(), false, &mut cache, name);
        let _pilled = assert_bounds_parity(flow, 0, doc.len(), true, &mut cache, name);
    }

    // Single-layout flow also stays 0-ULP exact and does not leave a paragraph cache.
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let single = ts.layout_text_owned(
        &TextInput::plain("single line hello world", &[], style),
        false,
        1.0,
        None,
        Alignment::Start,
        None,
    );
    let mut cache = None;
    assert!(assert_bounds_parity(single.view(), 2, 11, true, &mut cache, "single").is_some());
    assert_eq!(
        assert_bounds_parity(single.view(), 5, 5, true, &mut cache, "single-empty"),
        None
    );
    assert_eq!(
        assert_bounds_parity(single.view(), 11, 2, true, &mut cache, "single-reversed"),
        None
    );
    assert!(cache.is_none());
}

#[test]
fn range_bounds_cache_updates_incrementally_across_endpoint_moves_and_group_boundaries() {
    let mut ts = local_text_system();
    let style = TextStyle::new(15.0, 400.0).lh(22.0);
    let (doc, ranges) = build_doc(420, "\n", |i| {
        if i % 53 == 0 {
            format!("wide paragraph {i:03} with extra trailing words to widen the union")
        } else if i % 29 == 0 {
            String::new()
        } else {
            format!("line {i:03} sample text")
        }
    });
    let pl = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc, style),
            true,
            2.0,
            Some(600.0),
            Alignment::Start,
            None,
        ),
        "420-para",
    );
    let pl = finish_fill(&mut ts, pl);
    let flow = TextFlow::Paragraphs(&pl);
    let mut cache = None;

    let a0 = ranges[5].0 + 1;
    let b0 = ranges[390].0 + 3;
    let initial = assert_bounds_parity(flow, a0, b0, true, &mut cache, "initial");
    assert!(initial.is_some());
    assert!(cache.is_some());

    // Exact repeat visits 0 paragraphs and returns identical bits.
    let _ = flow::take_range_bounds_para_visits();
    let repeat = flow.range_bounds_with_cache(a0, b0, true, Some(&mut cache));
    assert_eq!(bb_bits(repeat), bb_bits(initial));
    assert_eq!(flow::take_range_bounds_para_visits(), 0);

    // 1-byte move on end visits exactly 1 paragraph (the tail).
    let expected = fold_oracle(flow, a0, b0 + 1, true);
    let _ = flow::take_range_bounds_para_visits();
    let got = flow.range_bounds_with_cache(a0, b0 + 1, true, Some(&mut cache));
    assert_eq!(flow::take_range_bounds_para_visits(), 1);
    assert_eq!(bb_bits(got), bb_bits(expected));

    // 1-byte move on start visits exactly 1 paragraph (the head).
    let expected = fold_oracle(flow, a0 + 1, b0 + 1, true);
    let _ = flow::take_range_bounds_para_visits();
    let got = flow.range_bounds_with_cache(a0 + 1, b0 + 1, true, Some(&mut cache));
    assert_eq!(flow::take_range_bounds_para_visits(), 1);
    assert_eq!(bb_bits(got), bb_bits(expected));

    // Extending end across 1 paragraph boundary visits 2 paragraphs (old tail + new tail).
    let b1 = ranges[391].0 + 2;
    let expected = fold_oracle(flow, a0 + 1, b1, true);
    let _ = flow::take_range_bounds_para_visits();
    let got = flow.range_bounds_with_cache(a0 + 1, b1, true, Some(&mut cache));
    assert_eq!(flow::take_range_bounds_para_visits(), 2);
    assert_eq!(bb_bits(got), bb_bits(expected));

    // Extending start backward across 1 paragraph boundary visits 2 paragraphs (new head + old head).
    let a1 = ranges[4].0 + 2;
    let expected = fold_oracle(flow, a1, b1, true);
    let _ = flow::take_range_bounds_para_visits();
    let got = flow.range_bounds_with_cache(a1, b1, true, Some(&mut cache));
    assert_eq!(flow::take_range_bounds_para_visits(), 2);
    assert_eq!(bb_bits(got), bb_bits(expected));

    // Shrinking end and start across 1 paragraph boundary reuses aligned 128-paragraph groups.
    let expected = fold_oracle(flow, a1, b0, true);
    let _ = flow::take_range_bounds_para_visits();
    let got = flow.range_bounds_with_cache(a1, b0, true, Some(&mut cache));
    assert!(flow::take_range_bounds_para_visits() < 200);
    assert_eq!(bb_bits(got), bb_bits(expected));

    let expected = fold_oracle(flow, ranges[6].0 + 1, b0, true);
    let _ = flow::take_range_bounds_para_visits();
    let got = flow.range_bounds_with_cache(ranges[6].0 + 1, b0, true, Some(&mut cache));
    assert!(flow::take_range_bounds_para_visits() < 200);
    assert_eq!(bb_bits(got), bb_bits(expected));

    // Crossing a 128-paragraph aligned boundary in both directions stays 0-ULP exact.
    for &(sa, sb) in &[
        (ranges[126].0, ranges[258].0),
        (ranges[129].0, ranges[255].0),
        (ranges[120].0, ranges[385].0),
        (ranges[200].0, ranges[382].0),
        (ranges[10].0, ranges[11].0 + 1),
    ] {
        let _bounds = assert_bounds_parity(flow, sa, sb, true, &mut cache, "group-cross");
    }
    assert!(cache.is_none(), "2-paragraph window drops paragraph cache");
}

#[test]
fn range_bounds_matches_oracle_on_shifted_waiting_layout_and_after_fill() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (mut doc, _) = build_doc(600, "\n", |i| format!("row {i:04} plain ascii text"));
    let hash0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), 77, 1, hash0, None);
    let pl0 = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc, style),
            true,
            1.25,
            Some(480.0),
            Alignment::Start,
            None,
        ),
        "waiting-init",
    );
    let prefix = "prepended\nlines\n";
    doc.insert_str(0, prefix);
    let hash1 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(
        doc.as_ptr().addr(),
        doc.len(),
        77,
        2,
        hash1,
        Some((1, 2, hash0, hash1, 0, 0, prefix.len() as u32)),
    );
    let pl = expect_pl(
        ts.layout_text_owned(
            &editor_input(&doc, style),
            true,
            1.25,
            Some(480.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl0)),
        ),
        "waiting-shifted",
    );
    let mut cache = None;
    for &(a, b) in &[(0, doc.len()), (3, 120), (3, 5_000), (3, 5_001), (4, 5_001)] {
        let _bounds =
            assert_bounds_parity(TextFlow::Paragraphs(&pl), a, b, true, &mut cache, "waiting");
    }
    let filled = finish_fill(&mut ts, pl);
    let mut filled_cache = None;
    for &(a, b) in &[(0, doc.len()), (3, 5_000), (3, 5_001), (4, 5_001)] {
        let _bounds = assert_bounds_parity(
            TextFlow::Paragraphs(&filled),
            a,
            b,
            true,
            &mut filled_cache,
            "filled",
        );
    }
}

#[test]
fn range_bounds_cache_invalidates_across_text_width_and_font_changes() {
    let mut ts = local_text_system();
    let style_sm = TextStyle::new(14.0, 400.0).lh(20.0);
    let style_lg = TextStyle::new(24.0, 400.0).lh(34.0);
    let doc_a = "a\nb\nc\nd\ne\nf\ng\nh\n";
    let doc_b = "word word\na\nb\nc\n";
    assert_eq!(doc_a.len(), doc_b.len());
    let (a, b) = (0usize, doc_a.len() - 1);

    let raw_a = expect_pl(
        ts.layout_text_owned(
            &editor_input(doc_a, style_sm),
            true,
            1.0,
            Some(600.0),
            Alignment::Start,
            None,
        ),
        "doc-a",
    );
    let pl_a = finish_fill(&mut ts, raw_a);
    let raw_b = expect_pl(
        ts.layout_text_owned(
            &editor_input(doc_b, style_sm),
            true,
            1.0,
            Some(600.0),
            Alignment::Start,
            None,
        ),
        "doc-b",
    );
    let pl_b = finish_fill(&mut ts, raw_b);
    let raw_narrow = expect_pl(
        ts.layout_text_owned(
            &editor_input(doc_b, style_sm),
            true,
            1.0,
            Some(32.0),
            Alignment::Start,
            None,
        ),
        "doc-narrow",
    );
    let pl_narrow = finish_fill(&mut ts, raw_narrow);
    let raw_lg = expect_pl(
        ts.layout_text_owned(
            &editor_input(doc_b, style_lg),
            true,
            1.0,
            Some(600.0),
            Alignment::Start,
            None,
        ),
        "doc-lg",
    );
    let pl_lg = finish_fill(&mut ts, raw_lg);

    let mut cache = None;
    let got_a = assert_bounds_parity(TextFlow::Paragraphs(&pl_a), a, b, true, &mut cache, "inv-a");
    assert!(cache.is_some());

    // Text change with identical endpoints must rebuild, not return cached doc_a bounds.
    let expected_b = fold_oracle(TextFlow::Paragraphs(&pl_b), a, b, true);
    let _reset = flow::take_range_bounds_para_visits();
    let got_b = TextFlow::Paragraphs(&pl_b).range_bounds_with_cache(a, b, true, Some(&mut cache));
    assert!(flow::take_range_bounds_para_visits() > 0);
    assert_eq!(bb_bits(got_b), bb_bits(expected_b));
    assert_ne!(bb_bits(got_b), bb_bits(got_a));

    // Width change with identical endpoints must rebuild and reflect wrapped height.
    let expected_narrow = fold_oracle(TextFlow::Paragraphs(&pl_narrow), a, b, true);
    let _reset = flow::take_range_bounds_para_visits();
    let got_narrow =
        TextFlow::Paragraphs(&pl_narrow).range_bounds_with_cache(a, b, true, Some(&mut cache));
    assert!(flow::take_range_bounds_para_visits() > 0);
    assert_eq!(bb_bits(got_narrow), bb_bits(expected_narrow));
    assert_ne!(bb_bits(got_narrow), bb_bits(got_b));

    // Font-size change with identical endpoints must rebuild and reflect larger metrics.
    let expected_lg = fold_oracle(TextFlow::Paragraphs(&pl_lg), a, b, true);
    let _reset = flow::take_range_bounds_para_visits();
    let got_lg = TextFlow::Paragraphs(&pl_lg).range_bounds_with_cache(a, b, true, Some(&mut cache));
    assert!(flow::take_range_bounds_para_visits() > 0);
    assert_eq!(bb_bits(got_lg), bb_bits(expected_lg));
    assert_ne!(bb_bits(got_lg), bb_bits(got_b));
}
