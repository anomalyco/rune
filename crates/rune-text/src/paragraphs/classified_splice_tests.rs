use rune_core::color::Color;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
const WRAP_PAD: &str = "amber lantern orchard harbor copper meadow signal drift café Ω";

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("{label}: expected ParagraphLayout"),
    }
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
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

fn wrapped_paste(breaks: usize, sep: &str, pad: &str) -> String {
    let mut out = String::new();
    for i in 0..breaks {
        out.push_str(&format!("wrapped prose segment {i:02} {pad}{sep}"));
    }
    out.push_str(&format!("wrapped prose segment {breaks:02} {pad}"));
    out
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
    assert!(!pl.waiting() && pl.lazy.is_none(), "layout must be fully settled");
    pl
}

fn short_paste(breaks: usize, sep: &str) -> String {
    let mut out = String::new();
    for i in 0..breaks {
        out.push_str(&format!("short ascii row {i:02}{sep}"));
    }
    out.push_str(&format!("short ascii row {breaks:02}"));
    out
}

fn cold_settled(content: &str, spans: &[Span], style: TextStyle, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let pl = expect_pl(ts.layout_text(&editor_input(content, spans, style), true, scale, max_w, Alignment::Start, None), "cold");
    settle(&mut ts, pl)
}

fn cold_settled_input(spec: &TextInput<'_>, scale: f32, max_w: Option<f32>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let pl = expect_pl(ts.layout_text(spec, true, scale, max_w, Alignment::Start, None), "cold");
    settle(&mut ts, pl)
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

fn assert_pre_fill_invariants(pl: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    let (exact_cost, exact_sb, exact_sc, exact_extra) = pl.cache_cost_parts_uncounted();
    assert_eq!(exact_extra, 0, "{label}: expected zero extra bytes");
    assert_eq!(pl.cache_cost_fast(), exact_cost, "{label}: cache_cost_fast mismatch");
    if let Some(k) = pl.keyed.as_ref() {
        assert_eq!(k.cost_units.get() as usize, exact_cost, "{label}: cost_units mismatch");
        if let Some((sb, sc)) = k.cost_shaped.get() {
            assert_eq!((sb, sc), (exact_sb, exact_sc), "{label}: cost_shaped mismatch");
        }
    }
    let actual_waiting = pl.paragraphs.iter().filter(|p| !p.is_shaped()).count();
    assert_eq!(pl.waiting(), actual_waiting > 0, "{label}: waiting() flag mismatch");
    if let Some(lz) = pl.lazy.as_deref() {
        assert_eq!(lz.cost_stats, (pl.id, exact_sb, exact_sc), "{label}: lazy.cost_stats mismatch");
        assert_eq!(lz.waiting_stats, (pl.id, actual_waiting), "{label}: lazy.waiting_stats mismatch");
    }
    assert_eq!(pl.total_visual_lines(), cold.total_visual_lines(), "{label}: pre-fill total_visual_lines");
    let mut ci = 0usize;
    for (pi, p) in pl.resolved_paragraphs().enumerate() {
        if p.is_shaped() {
            let c = cold.paragraph(ci).unwrap();
            assert_eq!((p.start, p.end), (c.start, c.end), "{label}: shaped para {pi} range");
            assert_eq!(p.line_offset, c.line_offset, "{label}: shaped para {pi} line_offset");
            assert_eq!(p.flow(), c.flow(), "{label}: shaped para {pi} flow");
            assert_eq!(p.key, c.key, "{label}: shaped para {pi} key");
            ci += 1;
        } else {
            let span = p.lines as usize;
            let first = cold.paragraph(ci).unwrap();
            let last = cold.paragraph(ci + span - 1).unwrap();
            assert_eq!((p.start, p.end), (first.start, last.end), "{label}: waiting para {pi} range");
            assert_eq!(p.line_offset, first.line_offset, "{label}: waiting para {pi} line_offset");
            assert_eq!(p.flow(), last.flow(), "{label}: waiting para {pi} flow");
            ci += span;
        }
    }
    assert_eq!(ci, cold.paragraphs.len(), "{label}: paragraph coverage mismatch");
}

#[test]
fn classified_eager_splice_32_and_64_break_wrapped_paste_undo_redo_large_settled_doc() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (scale, max_w) = (1.0f32, Some(280.0));

    for breaks in [32usize, splice::CLASSIFIED_SPLICE_MAX_NEWLINES] {
        let (doc0, ranges) = build_doc(2_048, "\n", |i| format!("row {i:04} settled"));
        let paste = wrapped_paste(breaks, "\n", WRAP_PAD);
        assert_eq!(paste.bytes().filter(|&b| b == b'\n').count(), breaks);
        assert!(paste.len() <= splice::CLASSIFIED_SPLICE_MAX_BYTES);

        let mut ts = local_text_system();
        let (model, h0) = (76360 + breaks as u64, keying::fx_hash_bytes(doc0.as_bytes()));
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None), "base");
        let pl0 = settle(&mut ts, pl0_raw);
        let (head_ptr, tail_ptr) = (Rc::as_ptr(&pl0.paragraphs[0].layout), Rc::as_ptr(&pl0.paragraphs.last().unwrap().layout));
        let cold0 = cold_settled(&doc0, &[], style, scale, max_w);

        let at = ranges[1_024].0 + 4;
        let doc1 = splice_str(&doc0, at, at, &paste);
        let cold1 = cold_settled(&doc1, &[], style, scale, max_w);

        // Paste (32-break / 64-break wrapped prose): classified probe keeps O(dirty) splice.
        let h1 = note_splice_edit(&doc1, model, 1, h0, at, 0, paste.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "paste-{breaks}: must stay on splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "paste-{breaks}: cache_cost must stay O(1)");
        assert!(!pl1.waiting() && pl1.lazy.is_none());
        assert_eq!(pl1.paragraphs.len(), 2_048 + breaks);
        assert_eq!(Rc::as_ptr(&pl1.paragraphs[0].layout), head_ptr);
        assert_eq!(Rc::as_ptr(&pl1.paragraphs.last().unwrap().layout), tail_ptr);
        assert_layouts_bit_exact(&pl1, &cold1, &format!("paste-{breaks}"));
        let vec_ptr = pl1.paragraphs.as_ptr();

        // Undo: shrinks `Vec<Paragraph>` in place with identical backing pointer.
        let h2 = note_splice_edit(&doc0, model, 2, h1, at, paste.len(), 0);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl2 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))), "undo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "undo-{breaks}: must stay on splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "undo-{breaks}: cache_cost must stay O(1)");
        assert!(!pl2.waiting() && pl2.lazy.is_none());
        assert_eq!(pl2.paragraphs.as_ptr(), vec_ptr, "undo-{breaks}: must splice Vec<Paragraph> in place");
        assert_eq!(Rc::as_ptr(&pl2.paragraphs[0].layout), head_ptr);
        assert_eq!(Rc::as_ptr(&pl2.paragraphs.last().unwrap().layout), tail_ptr);
        assert_layouts_bit_exact(&pl2, &cold0, &format!("undo-{breaks}"));

        // Redo: 32/64-break classified splice reuses the exact same backing `Vec<Paragraph>` buffer.
        let _ = note_splice_edit(&doc1, model, 3, h2, at, 0, paste.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl3 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl2))), "redo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "redo-{breaks}: must stay on splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "redo-{breaks}: cache_cost must stay O(1)");
        assert!(!pl3.waiting() && pl3.lazy.is_none());
        assert_eq!(pl3.paragraphs.as_ptr(), vec_ptr, "redo-{breaks}: must reuse backing Vec<Paragraph> in place");
        assert_eq!(Rc::as_ptr(&pl3.paragraphs[0].layout), head_ptr);
        assert_eq!(Rc::as_ptr(&pl3.paragraphs.last().unwrap().layout), tail_ptr);
        assert_layouts_bit_exact(&pl3, &cold1, &format!("redo-{breaks}"));
    }
}

#[test]
fn classified_splice_fallback_controls_short_ascii_limits_and_bidi_crlf() {
    let style = TextStyle::new(14.0, 400.0);

    // 1. Short unwrapped ASCII pastes (28 and 32 breaks) splice in place and produce `waiting() == true`.
    for breaks in [28usize, 32] {
        let (doc0, ranges) = build_doc(80, "\n", |i| format!("café settled Ω line {i:02}"));
        let mut ts = local_text_system();
        let (model, h0) = (76370 + breaks as u64, keying::fx_hash_bytes(doc0.as_bytes()));
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, 1.0, Some(460.0), Alignment::Start, None), "short-base");
        assert!(!pl0.waiting());
        let paste: String = (0..breaks).map(|i| format!("short ascii row {i:02}\n")).collect();
        let at = ranges[20].0 + "café ".len();
        let doc1 = splice_str(&doc0, at, at, &paste);
        let _ = note_splice_edit(&doc1, model, 1, h0, at, 0, paste.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, 1.0, Some(460.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "short-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "short-{breaks}: must stay on deferred splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "short-{breaks}: cache_cost must stay O(1)");
        assert!(pl1.waiting(), "short-{breaks}: must defer middle ASCII lines");
        let cold1 = cold_settled(&doc1, &[], style, 1.0, Some(460.0));
        assert_pre_fill_invariants(&pl1, &cold1, &format!("short-{breaks}-pre"));
        let filled = settle(&mut ts, pl1);
        assert_layouts_bit_exact(&filled, &cold1, &format!("short-{breaks}"));
    }

    // 2. 65-break wrapped paste (<= 16 KiB) and 40-break >16 KiB wrapped paste must fall back.
    let big_pad = "amber lantern orchard café Ω ".repeat(15);
    for (label, paste, model) in [
        ("over-64-breaks", wrapped_paste(splice::CLASSIFIED_SPLICE_MAX_NEWLINES + 1, "\n", WRAP_PAD), 76380u64),
        ("over-16kib-bytes", wrapped_paste(40, "\n", &big_pad), 76381u64),
    ] {
        if label == "over-64-breaks" {
            assert!(paste.len() <= splice::CLASSIFIED_SPLICE_MAX_BYTES);
        } else {
            assert!(paste.len() > splice::CLASSIFIED_SPLICE_MAX_BYTES);
        }
        let (doc0, ranges) = build_doc(80, "\n", |i| format!("café settled Ω line {i:02}"));
        let mut ts = local_text_system();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, 1.0, Some(280.0), Alignment::Start, None), label);
        let at = ranges[20].0 + "café ".len();
        let doc1 = splice_str(&doc0, at, at, &paste);
        let _ = note_splice_edit(&doc1, model, 1, h0, at, 0, paste.len());
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, 1.0, Some(280.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))), label);
        assert!(layout::take_staged_found_stats().0 > 0, "{label}: must fall back past classifier cap");
        assert!(!pl1.waiting());
        assert_layouts_bit_exact(&pl1, &cold_settled(&doc1, &[], style, 1.0, Some(280.0)), label);
    }

    // 3. Mixed Hebrew/CRLF 32-break wrapped paste flipping tail direction must fall back.
    let (doc0, ranges) = build_doc(120, "\r\n", |i| {
        if i <= 10 { format!("alpha ltr settled row {i:03}") } else { format!("12345 {i:04} 67890") }
    });
    let mut ts = local_text_system();
    let h0 = keying::fx_hash_bytes(doc0.as_bytes());
    ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), 76382, 1, h0, None);
    let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, 1.0, Some(280.0), Alignment::Start, None), "bidi-base");
    let pl0 = settle(&mut ts, pl0_raw);
    assert!(pl0.paragraphs.iter().all(|p| p.flow() == Flow::Ltr));
    let mut bidi_paste = String::new();
    for i in 0..32 {
        bidi_paste.push_str(&format!("wrapped ltr prose segment {i:02} {WRAP_PAD}\r\n"));
    }
    bidi_paste.push_str("שלום עולם שלום עולם שלום עולם שלום עולם");
    assert!(bidi_paste.len() <= splice::CLASSIFIED_SPLICE_MAX_BYTES);
    let (r0, r1) = ranges[10];
    let doc1 = splice_str(&doc0, r0, r1, &bidi_paste);
    let _ = note_splice_edit(&doc1, 76382, 1, h0, r0, r1 - r0, bidi_paste.len());
    let _ = layout::take_staged_found_stats();
    let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, 1.0, Some(280.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "bidi-paste");
    assert!(layout::take_staged_found_stats().0 > 0, "Hebrew/CRLF tail flip must fall back");
    assert_eq!(pl1.paragraphs[10 + 32].flow(), Flow::Rtl);
    assert!(pl1.paragraphs[10 + 33..].iter().all(|p| p.flow() == Flow::Rtl));
    let filled = settle(&mut ts, pl1);
    assert_layouts_bit_exact(&filled, &cold_settled(&doc1, &[], style, 1.0, Some(280.0)), "bidi-crlf-32");

    // 4. Fallback controls for `by_line`, `max_width: None`, and `max_width: Some(0.0)` at 28 breaks.
    let mono = TextStyle::new(14.0, 400.0).mono();
    let short28 = short_paste(28, "\n");
    for (label, by_line, st, max_w, model) in [
        ("ctrl-by-line", true, mono, Some(460.0), 76383u64),
        ("ctrl-width-none", false, style, None, 76384u64),
        ("ctrl-width-zero", false, style, Some(0.0), 76385u64),
    ] {
        let (doc0, ranges) = build_doc(60, "\n", |i| format!("café settled Ω row {i:02}"));
        let mut ts_c = local_text_system();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        fn mk_input<'a>(d: &'a str, by_line: bool, st: TextStyle) -> TextInput<'a> {
            TextInput { by_line, ..editor_input(d, &[], st) }
        }
        let pl0 = expect_pl(ts_c.layout_text_owned(&mk_input(&doc0, by_line, st), true, 1.0, max_w, Alignment::Start, None), label);
        assert!(!pl0.waiting());
        let at = ranges[20].0 + "café ".len();
        let doc1 = splice_str(&doc0, at, at, &short28);
        let _ = note_splice_edit(&doc1, model, 1, h0, at, 0, short28.len());
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts_c.layout_text_owned(&mk_input(&doc1, by_line, st), true, 1.0, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), label);
        assert!(layout::take_staged_found_stats().0 > 0, "{label}: must fall back");
        let filled = settle(&mut ts_c, pl1);
        assert_layouts_bit_exact(&filled, &cold_settled_input(&mk_input(&doc1, by_line, st), 1.0, max_w), label);
    }
}

#[test]
fn classified_splice_borrowed_spans_and_fractional_scales() {
    let style_int = TextStyle::new(14.0, 400.0).lh(20.0);
    let style_rel = TextStyle::new(14.0, 400.0);
    let paste32 = wrapped_paste(32, "\n", WRAP_PAD);

    // 1. Borrowed `layout_text` path splices 32-break wrapped prose with zero cost scans.
    {
        let (doc0, ranges) = build_doc(120, "\n", |i| format!("row {i:03} settled"));
        let mut ts = local_text_system();
        let pl0_raw = expect_pl(ts.layout_text(&editor_input(&doc0, &[], style_int), true, 1.0, Some(280.0), Alignment::Start, None), "borrowed-base");
        let pl0 = settle(&mut ts, pl0_raw);
        let (head_ptr, tail_ptr) = (Rc::as_ptr(&pl0.paragraphs[0].layout), Rc::as_ptr(&pl0.paragraphs.last().unwrap().layout));
        let at = ranges[50].0 + 4;
        let doc1 = splice_str(&doc0, at, at, &paste32);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl1 = expect_pl(ts.layout_text(&editor_input(&doc1, &[], style_int), true, 1.0, Some(280.0), Alignment::Start, Some(&TextLayout::Paragraphs(pl0.clone()))), "borrowed-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "borrowed 32-break paste must stay on splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "borrowed 32-break paste must stay O(1)");
        assert!(!pl1.waiting());
        assert_eq!(Rc::as_ptr(&pl1.paragraphs[0].layout), head_ptr);
        assert_eq!(Rc::as_ptr(&pl1.paragraphs.last().unwrap().layout), tail_ptr);
        assert_layouts_bit_exact(&pl1, &cold_settled(&doc1, &[], style_int, 1.0, Some(280.0)), "borrowed-32");
    }

    // 2. Paint-only vs layout-affecting `Span`s on both wrapped and short ASCII 32-break pastes.
    {
        let (doc0, ranges) = build_doc(80, "\n", |i| format!("café span Ω line {i:02}"));
        let spans0 = vec![
            Span::new(ranges[1].0, ranges[1].1).color(Color::WHITE),
            Span::new(ranges[2].0, ranges[2].1).bold(),
            Span::new(ranges[60].0, ranges[60].1).color(Color::BLACK),
            Span::new(ranges[65].0, ranges[65].1).bold(),
        ];
        let mut ts = local_text_system();
        let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &spans0, style_rel), true, 1.0, Some(280.0), Alignment::Start, None), "spans-base");
        let (head_ptr, tail_ptr) = (Rc::as_ptr(&pl0.paragraphs[0].layout), Rc::as_ptr(&pl0.paragraphs.last().unwrap().layout));
        let at = ranges[20].0 + "café ".len();
        let doc1 = splice_str(&doc0, at, at, &paste32);
        let d = paste32.len();
        let spans1 = vec![
            Span::new(ranges[1].0, ranges[1].1).color(Color::WHITE),
            Span::new(ranges[2].0, ranges[2].1).bold(),
            Span::new(at, at + 24).color(Color::WHITE),
            Span::new(at + 32, at + 64).bold(),
            Span::new(ranges[60].0 + d, ranges[60].1 + d).color(Color::BLACK),
            Span::new(ranges[65].0 + d, ranges[65].1 + d).bold(),
        ];
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &spans1, style_rel), true, 1.0, Some(280.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "spans-wrapped");
        assert_eq!(layout::take_staged_found_stats().0, 0, "wrapped paste with mixed spans must splice");
        assert!(!pl1.waiting());
        assert_eq!(Rc::as_ptr(&pl1.paragraphs[0].layout), head_ptr);
        assert_eq!(Rc::as_ptr(&pl1.paragraphs.last().unwrap().layout), tail_ptr);
        assert_layouts_bit_exact(&pl1, &cold_settled(&doc1, &spans1, style_rel, 1.0, Some(280.0)), "spans-wrapped");

        // Short 32-break ASCII paste: layout-affecting `.bold()` disables deferral while paint-only
        // `.color(...)` preserves deferral — both stay on O(dirty) splice.
        let short32: String = (0..32).map(|i| format!("short span row {i:02}\n")).collect();
        for (paint_only, label) in [(false, "short-layout-span"), (true, "short-paint-span")] {
            let mut ts_s = local_text_system();
            let p0 = expect_pl(ts_s.layout_text_owned(&editor_input(&doc0, &[], style_rel), true, 1.0, Some(460.0), Alignment::Start, None), label);
            let doc_s = splice_str(&doc0, at, at, &short32);
            let sp = if paint_only { Span::new(at, at + short32.len()).color(Color::WHITE) } else { Span::new(at, at + short32.len()).bold() };
            let _ = layout::take_staged_found_stats();
            let p1 = expect_pl(ts_s.layout_text_owned(&editor_input(&doc_s, &[sp.clone()], style_rel), true, 1.0, Some(460.0), Alignment::Start, Some(TextLayout::Paragraphs(p0))), label);
            assert_eq!(layout::take_staged_found_stats().0, 0, "{label}: must stay on O(dirty) splice");
            assert_eq!(p1.waiting(), paint_only, "{label}: waiting mismatch");
            let cold_s = cold_settled(&doc_s, &[sp], style_rel, 1.0, Some(460.0));
            assert_pre_fill_invariants(&p1, &cold_s, &format!("{label}-pre"));
            let filled = settle(&mut ts_s, p1);
            assert_layouts_bit_exact(&filled, &cold_s, label);
        }
    }

    // 3. Fractional scales `1.25` and `1.5`: Paste -> Undo -> Redo keep splice and exact `y_frac`.
    for scale in [1.25f32, 1.5] {
        let max_w = Some(280.0 * scale);
        let (doc0, ranges) = build_doc(260, "\n", |i| format!("fractional prose row {i:03} {WRAP_PAD}"));
        let mut ts = local_text_system();
        let pl0 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style_rel), true, scale, max_w, Alignment::Start, None), "frac-base");
        assert!(!pl0.waiting());
        let at = ranges[30].0 + 10;
        let doc1 = splice_str(&doc0, at, at, &paste32);
        let cold0 = cold_settled(&doc0, &[], style_rel, scale, max_w);
        let cold1 = cold_settled(&doc1, &[], style_rel, scale, max_w);

        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style_rel), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "frac-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "scale {scale} paste must splice");
        assert!(!pl1.waiting());
        assert_layouts_bit_exact(&pl1, &cold1, &format!("frac-{scale}-paste"));

        let _ = layout::take_staged_found_stats();
        let pl2 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style_rel), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))), "frac-undo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "scale {scale} undo must splice");
        assert!(!pl2.waiting());
        assert_layouts_bit_exact(&pl2, &cold0, &format!("frac-{scale}-undo"));

        let _ = layout::take_staged_found_stats();
        let pl3 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style_rel), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl2))), "frac-redo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "scale {scale} redo must splice");
        assert!(!pl3.waiting());
        assert_layouts_bit_exact(&pl3, &cold1, &format!("frac-{scale}-redo"));
    }
}

#[test]
fn deferred_classified_splice_short_breaks_large_settled_doc_owned_and_borrowed() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (scale, max_w) = (1.0f32, Some(460.0));
    let (doc0, ranges) = build_doc(2_056, "\n", |i| format!("row {i:04} settled"));
    let cold0 = cold_settled(&doc0, &[], style, scale, max_w);

    for breaks in [27usize, 28, 48, splice::CLASSIFIED_SPLICE_MAX_NEWLINES] {
        let paste = short_paste(breaks, "\n");
        let expect_wait = breaks >= EAGER_START + EAGER_END;
        let at = ranges[1_024].0 + 4;
        let doc1 = splice_str(&doc0, at, at, &paste);
        let cold1 = cold_settled(&doc1, &[], style, scale, max_w);

        // Owned path: Paste -> immediate Undo (before fill drains) -> Redo.
        let mut ts = local_text_system();
        let (model, h0) = (76550 + breaks as u64, keying::fx_hash_bytes(doc0.as_bytes()));
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None), "base");
        let pl0 = settle(&mut ts, pl0_raw);
        let (head_ptr, tail_ptr) = (Rc::as_ptr(&pl0.paragraphs[0].layout), Rc::as_ptr(&pl0.paragraphs.last().unwrap().layout));

        let h1 = note_splice_edit(&doc1, model, 1, h0, at, 0, paste.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "owned-paste-{breaks}: must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "owned-paste-{breaks}: cache_cost must stay O(1)");
        assert_eq!(pl1.waiting(), expect_wait, "owned-paste-{breaks}: waiting mismatch");
        assert_eq!(Rc::as_ptr(&pl1.paragraphs[0].layout), head_ptr);
        assert_eq!(Rc::as_ptr(&pl1.paragraphs.last().unwrap().layout), tail_ptr);
        assert_pre_fill_invariants(&pl1, &cold1, &format!("owned-paste-{breaks}-pre"));
        let vec_ptr = pl1.paragraphs.as_ptr();
        assert_layouts_bit_exact(&settle(&mut local_text_system(), pl1.clone()), &cold1, &format!("owned-paste-{breaks}-post"));

        // Immediate Undo before fill drains: Lazy -> Settled in place with identical Vec ptr.
        let h2 = note_splice_edit(&doc0, model, 2, h1, at, paste.len(), 0);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl2 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))), "undo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "owned-undo-{breaks}: must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "owned-undo-{breaks}: cache_cost must stay O(1)");
        assert!(!pl2.waiting() && pl2.lazy.is_none());
        assert_eq!(pl2.paragraphs.as_ptr(), vec_ptr, "owned-undo-{breaks}: must keep Vec ptr");
        assert_eq!(Rc::as_ptr(&pl2.paragraphs[0].layout), head_ptr);
        assert_eq!(Rc::as_ptr(&pl2.paragraphs.last().unwrap().layout), tail_ptr);
        assert_pre_fill_invariants(&pl2, &cold0, &format!("owned-undo-{breaks}-pre"));
        assert_layouts_bit_exact(&pl2, &cold0, &format!("owned-undo-{breaks}"));

        // Immediate Redo: Settled -> Lazy reusing the exact same Vec<Paragraph> backing buffer.
        let _ = note_splice_edit(&doc1, model, 3, h2, at, 0, paste.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl3 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl2))), "redo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "owned-redo-{breaks}: must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "owned-redo-{breaks}: cache_cost must stay O(1)");
        assert_eq!(pl3.waiting(), expect_wait);
        assert_eq!(pl3.paragraphs.as_ptr(), vec_ptr, "owned-redo-{breaks}: must keep Vec ptr");
        assert_pre_fill_invariants(&pl3, &cold1, &format!("owned-redo-{breaks}-pre"));
        assert_layouts_bit_exact(&settle(&mut ts, pl3), &cold1, &format!("owned-redo-{breaks}-post"));

        // Borrowed CoW path (`layout_text`) with held external `Rc<ParagraphLayout>` snapshots.
        if matches!(breaks, 28 | 64) {
            let mut ts_b = local_text_system();
            let b0_raw = expect_pl(ts_b.layout_text(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None), "cow-base");
            let b0 = settle(&mut ts_b, b0_raw);
            let b0_cost = b0.cache_cost_fast();
            let b0_len = b0.paragraphs.len();
            let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
            let b1 = expect_pl(ts_b.layout_text(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(&TextLayout::Paragraphs(b0.clone()))), "cow-paste");
            assert_eq!(layout::take_staged_found_stats().0, 0, "cow-paste-{breaks}: must splice");
            assert_eq!(types::take_cache_cost_scans(), 0, "cow-paste-{breaks}: cache_cost must stay O(1)");
            assert!(b1.waiting() && !b0.waiting() && b0.paragraphs.len() == b0_len && b0.cache_cost_fast() == b0_cost);
            assert_pre_fill_invariants(&b1, &cold1, &format!("cow-paste-{breaks}-pre"));
            let b1_snap = b1.clone();
            let b1_waiting_n = b1_snap.paragraphs.iter().filter(|p| !p.is_shaped()).count();
            let doc_cow_done = splice_str(&doc1, at, at + paste.len(), "cow");
            let cold_cow_done = cold_settled(&doc_cow_done, &[], style, scale, max_w);
            let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
            let b2 = expect_pl(ts_b.layout_text(&editor_input(&doc_cow_done, &[], style), true, scale, max_w, Alignment::Start, Some(&TextLayout::Paragraphs(b1))), "cow-undo");
            assert_eq!(layout::take_staged_found_stats().0, 0, "cow-undo-{breaks}: must splice");
            assert_eq!(types::take_cache_cost_scans(), 0, "cow-undo-{breaks}: cache_cost must stay O(1)");
            assert!(!b2.waiting() && b1_snap.waiting());
            assert_eq!(b1_snap.paragraphs.iter().filter(|p| !p.is_shaped()).count(), b1_waiting_n);
            assert_pre_fill_invariants(&b2, &cold_cow_done, &format!("cow-undo-{breaks}-pre"));
            assert_layouts_bit_exact(&b2, &cold_cow_done, &format!("cow-undo-{breaks}"));
            assert_layouts_bit_exact(&settle(&mut local_text_system(), b1_snap), &cold1, &format!("cow-snap-{breaks}-post"));
        }
    }
}

#[test]
fn deferred_classified_splice_partial_fill_edit_drain_undo_redo_and_snapshots() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (scale, max_w) = (1.0f32, Some(460.0));
    let (doc0, ranges) = build_doc(320, "\n", |i| format!("settled line {i:03} alpha"));
    let paste = short_paste(64, "\n");
    let at = ranges[120].0 + 8;
    let doc1 = splice_str(&doc0, at, at, &paste);
    let cold0 = cold_settled(&doc0, &[], style, scale, max_w);
    let cold1 = cold_settled(&doc1, &[], style, scale, max_w);

    for steps in [1usize, 4, 64] {
        let mut ts = local_text_system();
        let (model, h0) = (76560 + steps as u64, keying::fx_hash_bytes(doc0.as_bytes()));
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, None), "pf-base");
        let pl0 = settle(&mut ts, pl0_raw);
        let h1 = note_splice_edit(&doc1, model, 1, h0, at, 0, paste.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let mut pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "pf-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "steps-{steps}: paste must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "steps-{steps}: paste cost must stay O(1)");
        assert!(pl1.waiting());
        assert_pre_fill_invariants(&pl1, &cold1, &format!("steps-{steps}-paste"));

        // Partial fill of `steps` waiting lines (with an external snapshot held on `steps == 4`).
        let lh = pl1.waiting_ascii().expect("ascii").height;
        let run_y = pl1.resolved_paragraphs().find(|p| !p.is_shaped()).expect("waiting run").y;
        let held_snap = (steps == 4).then(|| pl1.clone());
        let rows = (run_y + 0.25 * lh, run_y + (steps as f32 - 0.75) * lh);
        let _ = ts.fill_paragraphs_in_place(&mut pl1, std::time::Duration::MAX, rows, 0.0);
        if let Some(snap) = held_snap {
            assert!(snap.waiting() && !Rc::ptr_eq(&snap, &pl1), "held snapshot must stay immutable across fill");
            assert_pre_fill_invariants(&snap, &cold1, "steps-4-held-snap");
        }
        assert_eq!(pl1.waiting(), steps < 37, "steps-{steps}: expected waiting={}", steps < 37);
        assert_pre_fill_invariants(&pl1, &cold1, &format!("steps-{steps}-after-fill"));

        // Follow-up edit before full drain (on a waiting line if still waiting, else a shaped line).
        let edit_at = pl1.resolved_paragraphs().find(|p| !p.is_shaped()).unwrap_or_else(|| pl1.paragraph(120).unwrap()).end_byte();
        let doc2 = splice_str(&doc1, edit_at, edit_at, "!");
        let cold2 = cold_settled(&doc2, &[], style, scale, max_w);
        let h2 = note_splice_edit(&doc2, model, 2, h1, edit_at, 0, 1);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl2 = expect_pl(ts.layout_text_owned(&editor_input(&doc2, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))), "pf-edit");
        assert_eq!(layout::take_staged_found_stats().0, 0, "steps-{steps}: mid-fill edit must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "steps-{steps}: mid-fill edit cost must stay O(1)");
        assert_pre_fill_invariants(&pl2, &cold2, &format!("steps-{steps}-mid-edit"));

        // Full drain -> Undo edit -> Undo paste -> Redo paste.
        let drained = settle(&mut ts, pl2);
        assert_pre_fill_invariants(&drained, &cold2, &format!("steps-{steps}-drained"));
        assert_layouts_bit_exact(&drained, &cold2, &format!("steps-{steps}-drained"));

        let h3 = note_splice_edit(&doc1, model, 3, h2, edit_at, 1, 0);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let u1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(drained))), "pf-undo-edit");
        assert_eq!(layout::take_staged_found_stats().0, 0, "steps-{steps}: undo-edit must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "steps-{steps}: undo-edit cost must stay O(1)");
        assert_layouts_bit_exact(&u1, &cold1, &format!("steps-{steps}-undo-edit"));

        let h4 = note_splice_edit(&doc0, model, 4, h3, at, paste.len(), 0);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let u2 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(u1))), "pf-undo-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "steps-{steps}: undo-paste must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "steps-{steps}: undo-paste cost must stay O(1)");
        assert_layouts_bit_exact(&u2, &cold0, &format!("steps-{steps}-undo-paste"));

        let _ = note_splice_edit(&doc1, model, 5, h4, at, 0, paste.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let r1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(u2))), "pf-redo-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "steps-{steps}: redo-paste must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "steps-{steps}: redo-paste cost must stay O(1)");
        assert!(r1.waiting());
        assert_pre_fill_invariants(&r1, &cold1, &format!("steps-{steps}-redo-pre"));
        assert_layouts_bit_exact(&settle(&mut ts, r1), &cold1, &format!("steps-{steps}-redo-post"));
    }
}

#[test]
fn deferred_classified_splice_fractional_scales_selection_and_blank_replacements() {
    let style_rel = TextStyle::new(14.0, 400.0);
    let paste32 = short_paste(32, "\n");

    // 1. Fractional scales 1.25x, 1.5x, 1.75x: Paste (Settled -> Lazy) -> Undo -> Redo -> drain.
    for scale in [1.25f32, 1.5, 1.75] {
        let max_w = Some(460.0 * scale);
        let (doc0, ranges) = build_doc(260, "\n", |i| format!("fractional wrapped row {i:03} {WRAP_PAD}"));
        let at = ranges[40].0 + 10;
        let doc1 = splice_str(&doc0, at, at, &paste32);
        let cold0 = cold_settled(&doc0, &[], style_rel, scale, max_w);
        let cold1 = cold_settled(&doc1, &[], style_rel, scale, max_w);

        let mut ts = local_text_system();
        let (model, h0) = (76570 + scale.to_bits() as u64, keying::fx_hash_bytes(doc0.as_bytes()));
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), model, 1, h0, None);
        let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style_rel), true, scale, max_w, Alignment::Start, None), "frac-base");
        let pl0 = settle(&mut ts, pl0_raw);

        let h1 = note_splice_edit(&doc1, model, 1, h0, at, 0, paste32.len());
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style_rel), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "frac-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "scale {scale} paste must splice");
        assert!(pl1.waiting(), "scale {scale} paste must defer interior lines");
        assert_pre_fill_invariants(&pl1, &cold1, &format!("frac-{scale}-paste-pre"));
        assert_layouts_bit_exact(&settle(&mut local_text_system(), pl1.clone()), &cold1, &format!("frac-{scale}-paste-post"));

        let h2 = note_splice_edit(&doc0, model, 2, h1, at, paste32.len(), 0);
        let _ = layout::take_staged_found_stats();
        let pl2 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style_rel), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl1))), "frac-undo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "scale {scale} undo must splice");
        assert!(!pl2.waiting());
        assert_layouts_bit_exact(&pl2, &cold0, &format!("frac-{scale}-undo"));

        let _ = note_splice_edit(&doc1, model, 3, h2, at, 0, paste32.len());
        let _ = layout::take_staged_found_stats();
        let pl3 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style_rel), true, scale, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl2))), "frac-redo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "scale {scale} redo must splice");
        assert!(pl3.waiting());
        assert_layouts_bit_exact(&settle(&mut ts, pl3), &cold1, &format!("frac-{scale}-redo-post"));
    }

    // 2. Multi-paragraph selection replacement -> Undo (Lazy -> Settled).
    {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let (doc0, ranges) = build_doc(260, "\n", |i| format!("selection row {i:03} settled"));
        let (sel_a, sel_b) = (ranges[20].0, ranges[24].1);
        let paste36 = short_paste(36, "\n");
        let doc1 = splice_str(&doc0, sel_a, sel_b, &paste36);
        let cold0 = cold_settled(&doc0, &[], style, 1.0, Some(460.0));
        let cold1 = cold_settled(&doc1, &[], style, 1.0, Some(460.0));

        let mut ts = local_text_system();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), 76580, 1, h0, None);
        let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, 1.0, Some(460.0), Alignment::Start, None), "sel-base");
        let pl0 = settle(&mut ts, pl0_raw);
        let h1 = note_splice_edit(&doc1, 76580, 1, h0, sel_a, sel_b - sel_a, paste36.len());
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, 1.0, Some(460.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "sel-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "multi-para selection paste must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "multi-para selection paste cost must stay O(1)");
        assert!(pl1.waiting());
        assert_pre_fill_invariants(&pl1, &cold1, "sel-paste-pre");
        assert_layouts_bit_exact(&settle(&mut local_text_system(), pl1.clone()), &cold1, "sel-paste-post");

        let _ = note_splice_edit(&doc0, 76580, 2, h1, sel_a, paste36.len(), sel_b - sel_a);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl2 = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, 1.0, Some(460.0), Alignment::Start, Some(TextLayout::Paragraphs(pl1))), "sel-undo");
        assert_eq!(layout::take_staged_found_stats().0, 0, "multi-para selection undo must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "multi-para selection undo cost must stay O(1)");
        assert!(!pl2.waiting());
        assert_layouts_bit_exact(&pl2, &cold0, "sel-undo");
    }

    // 3. Blank-paragraph replacements: self-heals cost_units/cost_shaped/cost_stats, then next edit is O(1).
    {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let (doc0, ranges) = build_doc(260, "\n", |i| if (10..=13).contains(&i) { String::new() } else { format!("blank test row {i:03}") });
        let paste_with_blank = format!("\n{}\n", short_paste(30, "\n"));
        let (sel_a, sel_b) = (ranges[10].0, ranges[12].1);
        let doc1 = splice_str(&doc0, sel_a, sel_b, &paste_with_blank);
        let cold1 = cold_settled(&doc1, &[], style, 1.0, Some(460.0));

        let mut ts = local_text_system();
        let h0 = keying::fx_hash_bytes(doc0.as_bytes());
        ParagraphLayout::note_edit_hint(doc0.as_ptr().addr(), doc0.len(), 76581, 1, h0, None);
        let pl0_raw = expect_pl(ts.layout_text_owned(&editor_input(&doc0, &[], style), true, 1.0, Some(460.0), Alignment::Start, None), "blank-base");
        let pl0 = settle(&mut ts, pl0_raw);
        let h1 = note_splice_edit(&doc1, 76581, 1, h0, sel_a, sel_b - sel_a, paste_with_blank.len());
        let _ = layout::take_staged_found_stats();
        let pl1 = expect_pl(ts.layout_text_owned(&editor_input(&doc1, &[], style), true, 1.0, Some(460.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))), "blank-paste");
        assert_eq!(layout::take_staged_found_stats().0, 0, "blank replacement paste must splice");
        assert!(pl1.waiting());
        assert_pre_fill_invariants(&pl1, &cold1, "blank-paste-pre");

        // Follow-up non-blank edit after self-heal runs with zero cost scans.
        let doc2 = splice_str(&doc1, ranges[1].1, ranges[1].1, "x");
        let cold2 = cold_settled(&doc2, &[], style, 1.0, Some(460.0));
        let _ = note_splice_edit(&doc2, 76581, 2, h1, ranges[1].1, 0, 1);
        let _ = (layout::take_staged_found_stats(), types::take_cache_cost_scans());
        let pl2 = expect_pl(ts.layout_text_owned(&editor_input(&doc2, &[], style), true, 1.0, Some(460.0), Alignment::Start, Some(TextLayout::Paragraphs(pl1))), "blank-followup");
        assert_eq!(layout::take_staged_found_stats().0, 0, "post-blank followup must splice");
        assert_eq!(types::take_cache_cost_scans(), 0, "post-blank followup cost must stay O(1)");
        assert_pre_fill_invariants(&pl2, &cold2, "blank-followup-pre");
        assert_layouts_bit_exact(&settle(&mut ts, pl2), &cold2, "blank-followup-post");
    }
}
