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
    let mut ts = local_text_system();
    let mut out = pl.clone();
    let _ = ts.fill_paragraphs_in_place(&mut out, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!out.waiting(), "isolated drain must finish all waiting paragraphs");
    out
}

fn cold_raw(spec: &TextInput<'_>, input: bool, scale: f32, max_w: Option<f32>, align: Alignment) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let TextLayout::Paragraphs(pl) = ts.layout_text(spec, input, scale, max_w, align, None) else {
        panic!("expected cold ParagraphLayout");
    };
    pl
}

fn cold_drained(spec: &TextInput<'_>, input: bool, scale: f32, max_w: Option<f32>, align: Alignment) -> Rc<ParagraphLayout> {
    drain_isolated(&cold_raw(spec, input, scale, max_w, align))
}

#[allow(clippy::too_many_arguments)]
fn relayout(
    ts: &mut TextSystem,
    spec: &TextInput<'_>,
    input: bool,
    scale: f32,
    max_w: Option<f32>,
    align: Alignment,
    prev: Rc<ParagraphLayout>,
    use_owned: bool,
    label: &str,
) -> Rc<ParagraphLayout> {
    let tl = if use_owned {
        ts.layout_text_owned(spec, input, scale, max_w, align, Some(TextLayout::Paragraphs(prev)))
    } else {
        ts.layout_text(spec, input, scale, max_w, align, Some(&TextLayout::Paragraphs(prev)))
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

#[derive(Debug, PartialEq, Eq)]
struct SnapshotDigest {
    para_count: usize,
    height_bits: u32,
    width_bits: u32,
    full_width_bits: u32,
    max_width_bits: Option<u32>,
    visual_lines: usize,
    sampled: Vec<(u32, u32, u32, u32, u32, u32, u32, u32, bool, bool, Vec<u32>)>,
}

fn snapshot_digest(pl: &ParagraphLayout, indices: &[usize]) -> SnapshotDigest {
    let sampled = indices
        .iter()
        .map(|&i| {
            let p = pl.paragraph(i).unwrap();
            (
                p.start,
                p.end,
                p.y.to_bits(),
                p.y_frac.to_bits(),
                p.height.to_bits(),
                p.widths[0].to_bits(),
                p.widths[1].to_bits(),
                p.line_offset,
                p.is_shaped(),
                p.is_run(),
                if p.is_shaped() { glyph_bits(&p.layout) } else { Vec::new() },
            )
        })
        .collect();
    SnapshotDigest {
        para_count: pl.paragraphs.len(),
        height_bits: pl.height.to_bits(),
        width_bits: pl.width.to_bits(),
        full_width_bits: pl.full_width.to_bits(),
        max_width_bits: pl.max_width.map(f32::to_bits),
        visual_lines: pl.total_visual_lines(),
        sampled,
    }
}

fn assert_prefill_parity(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: pre-fill paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: pre-fill height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: pre-fill width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: pre-fill full_width");
    assert_eq!(inc.total_visual_lines(), cold.total_visual_lines(), "{label}: pre-fill visual lines");
    for (i, (a, b)) in inc.resolved_paragraphs().zip(cold.resolved_paragraphs()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: pre-fill para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: pre-fill para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: pre-fill para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: pre-fill para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: pre-fill para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: pre-fill para {i} full_width");
        assert_eq!(a.lines, b.lines, "{label}: pre-fill para {i} lines");
        assert_eq!(a.line_offset, b.line_offset, "{label}: pre-fill para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: pre-fill para {i} flow");
        assert_eq!(a.key, b.key, "{label}: pre-fill para {i} key");
        assert_eq!((a.is_shaped(), a.is_run()), (b.is_shaped(), b.is_run()), "{label}: pre-fill para {i} flags");
    }
}

fn assert_full_parity(inc: &ParagraphLayout, cold: &ParagraphLayout, sample_bytes: &[usize], label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: full_width");
    assert_eq!(inc.line_widgets.len(), cold.line_widgets.len(), "{label}: line_widgets len");
    for (i, (a, b)) in inc.line_widgets.iter().zip(&cold.line_widgets).enumerate() {
        assert_eq!(
            (a.child, a.y.to_bits(), a.height.to_bits()),
            (b.child, b.y.to_bits(), b.height.to_bits()),
            "{label}: placed widget {i}"
        );
    }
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
fn width_reflow_of_blank_separated_note_stages_only_last_record_and_preserves_held_snapshot() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc, ranges) = build_doc_sep(2_049, "\n", |i| {
        if i % 2 == 0 {
            format!("note {:04} alpha beta", i / 2)
        } else {
            String::new()
        }
    });
    let samples = [0, ranges[0].1, ranges[4].0, ranges[512].0, ranges[1_024].0, ranges[2_048].0, ranges[2_048].1];
    let digest_indices = [0, 1, 4, 512, 1_024, 2_047, 2_048];
    let spec = editor_input(&doc, &[], style);
    let widths = [("narrow-300", Some(300.0)), ("widen-460", Some(460.0)), ("unbounded", None), ("wrap-120", Some(120.0))];
    let cold_raws: Vec<_> = widths.iter().map(|&(_, w)| cold_raw(&spec, true, scale, w, Alignment::Start)).collect();
    let cold_fulls: Vec<_> = cold_raws.iter().map(drain_isolated).collect();

    for settled in [false, true] {
        for use_owned in [false, true] {
            let mode = format!("{}/{}", if settled { "settled" } else { "waiting" }, if use_owned { "owned" } else { "borrowed" });
            let mut ts = local_text_system();
            let TextLayout::Paragraphs(mut cur) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
                panic!("{mode}: expected initial ParagraphLayout");
            };
            assert_eq!(cur.paragraphs.len(), 2_049, "{mode}: blank-separated note must produce 2,049 records");
            assert!(cur.waiting(), "{mode}: initial layout must have waiting single-line runs");
            if settled {
                let _ = ts.fill_paragraphs_in_place(&mut cur, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
                assert!(!cur.waiting(), "{mode}: settled mode must drain all waiting records");
            }
            let held = cur.clone();
            let held_before = snapshot_digest(&held, &digest_indices);

            for (wi, &(step, next_w)) in widths.iter().enumerate() {
                let label = format!("{mode}/{step}");
                let _ = layout::take_staged_found_stats();
                let next = relayout(&mut ts, &spec, true, scale, next_w, Alignment::Start, cur, use_owned, &label);
                let (staged_len, staged_cap) = layout::take_staged_found_stats();
                assert_eq!(staged_len, 0, "{label}: unchanged reflow must stage 0 records");
                assert!(staged_cap <= 8, "{label}: staged Vec capacity ({staged_cap}) must stay <= 8");
                assert_eq!(snapshot_digest(&held, &digest_indices), held_before, "{label}: held snapshot must remain bit-exact");
                if settled {
                    // At >= DEFER_SHAPED_REBREAK_MIN (2,048) rows, settled width reflows
                    // intentionally re-defer eligible interior ASCII rows (#9614).
                    assert!(2_049 >= layout::DEFER_SHAPED_REBREAK_MIN);
                    assert!(
                        next.waiting(),
                        "{label}: settled reflow at >= DEFER_SHAPED_REBREAK_MIN must defer interior rows"
                    );
                    assert_eq!(
                        next.height.to_bits(),
                        cold_fulls[wi].height.to_bits(),
                        "{label}: pre-fill height"
                    );
                    assert_full_parity(&drain_isolated(&next), &cold_fulls[wi], &samples, &label);
                } else {
                    assert_prefill_parity(&next, &cold_raws[wi], &label);
                    assert_full_parity(&drain_isolated(&next), &cold_fulls[wi], &samples, &label);
                }
                cur = next;
            }
        }
    }
}

#[test]
fn hebrew_rtl_head_flow_and_direction_flip_suffix_rekey_preserve_prefill_eager_window() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;

    // 1. Neutral last line after a Hebrew RTL `head` inherits `Flow::Rtl` across resize and edit+resize.
    {
        let (doc0, ranges0) = build_doc_sep(20, "\n", |i| {
            if i < 19 {
                format!("שלום עולם {i:02}")
            } else {
                "12345 - 67890 !!!".to_string()
            }
        });
        let samples0 = [0, ranges0[0].1, ranges0[18].0, ranges0[19].0, ranges0[19].1];
        let spec0 = editor_input(&doc0, &[], style);
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec0, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected RTL head ParagraphLayout");
        };
        assert_eq!(pl0.paragraphs[19].flow(), Flow::Rtl, "initial neutral line after Hebrew head must be RTL");

        let _ = layout::take_staged_found_stats();
        let pl1 = relayout(&mut ts, &spec0, true, scale, Some(200.0), Alignment::Start, pl0, false, "rtl-head-resize");
        let (staged_len, staged_cap) = layout::take_staged_found_stats();
        assert_eq!(staged_len, 0, "unchanged Hebrew note resize must stage 0 records");
        assert!(staged_cap <= 8, "staged capacity ({staged_cap}) must stay <= 8");
        assert_eq!(pl1.paragraphs[19].flow(), Flow::Rtl, "trailing neutral line must inherit head_flow == Flow::Rtl");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec0, true, scale, Some(200.0), Alignment::Start), &samples0, "rtl-head-resize");

        let mut doc1 = doc0.clone();
        doc1.replace_range(ranges0[19].0..ranges0[19].1, "98765 - 43210 ???");
        let samples1 = [0, ranges0[18].0, ranges0[19].0, doc1.len()];
        let spec1 = editor_input(&doc1, &[], style);
        let _ = layout::take_staged_found_stats();
        let pl2 = relayout(&mut ts, &spec1, true, scale, Some(160.0), Alignment::Start, pl1, true, "rtl-head-edit-resize");
        let (staged_len, staged_cap) = layout::take_staged_found_stats();
        assert_eq!(staged_len, 1, "editing only the trailing neutral line must stage 1 record");
        assert!(staged_cap <= 8, "staged capacity ({staged_cap}) must stay <= 8");
        assert_eq!(pl2.paragraphs[19].flow(), Flow::Rtl, "edited neutral line after RTL head must stay Flow::Rtl");
        assert_full_parity(&drain_isolated(&pl2), &cold_drained(&spec1, true, scale, Some(160.0), Alignment::Start), &samples1, "rtl-head-edit-resize");
    }

    // 2. Direction-flipping middle edit at line 2 before 80 neutral ASCII lines invalidates `cand_tail`
    //    and re-keys the suffix with `mid_flow` and `eager_s.saturating_sub(head.len() + mid.len())`.
    {
        let (doc0, ranges0) = build_doc_sep(83, "\n", |i| match i {
            0 => "alpha zero".to_string(),
            1 => "alpha one".to_string(),
            2 => "middle english line".to_string(),
            _ => format!("12345 - {:04}", i - 3),
        });
        let spec0 = editor_input(&doc0, &[], style);
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec0, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected initial ParagraphLayout");
        };
        assert!(pl0.waiting(), "83-line note must defer middle neutral ASCII lines");
        assert!(pl0.paragraphs[3].is_shaped() && pl0.paragraphs[3].flow() == Flow::Ltr);
        assert!(!pl0.paragraphs[4].is_shaped() && pl0.paragraphs[4].is_run() && pl0.paragraphs[4].flow() == Flow::Ltr);

        let mut doc1 = doc0.clone();
        doc1.replace_range(ranges0[2].0..ranges0[2].1, "שלום עולם");
        let line3_start = doc1.find("12345 - 0000").expect("line 3 must exist");
        let samples1 = [0, ranges0[1].0, ranges0[2].0, line3_start, doc1.len()];
        let spec1 = editor_input(&doc1, &[], style);
        let pl1 = relayout(&mut ts, &spec1, true, scale, Some(300.0), Alignment::Start, pl0, false, "dir-flip-rtl");
        assert!(pl1.waiting(), "re-keyed 80-line neutral suffix must still defer non-eager lines");
        assert!(pl1.paragraphs[3].is_shaped() && pl1.paragraphs[3].flow() == Flow::Rtl, "global line 3 must stay in EAGER_START window with Flow::Rtl");
        assert!(!pl1.paragraphs[4].is_shaped() && pl1.paragraphs[4].is_run() && pl1.paragraphs[4].flow() == Flow::Rtl, "global line 4+ must defer in a Flow::Rtl run");
        assert_prefill_parity(&pl1, &cold_raw(&spec1, true, scale, Some(300.0), Alignment::Start), "dir-flip-rtl");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec1, true, scale, Some(300.0), Alignment::Start), &samples1, "dir-flip-rtl");

        let mut doc2 = doc1.clone();
        let rtl_end = doc2.find('\n').and_then(|a| doc2[a + 1..].find('\n').map(|b| a + 1 + b + 1)).expect("line 2 start");
        let line2_end = rtl_end + doc2[rtl_end..].find('\n').expect("line 2 end");
        doc2.replace_range(rtl_end..line2_end, "back to english");
        let line3_start2 = doc2.find("12345 - 0000").expect("line 3 must exist");
        let samples2 = [0, rtl_end, line3_start2, doc2.len()];
        let spec2 = editor_input(&doc2, &[], style);
        let pl2 = relayout(&mut ts, &spec2, true, scale, Some(260.0), Alignment::Start, pl1, true, "dir-flip-ltr");
        assert!(pl2.waiting());
        assert_prefill_parity(&pl2, &cold_raw(&spec2, true, scale, Some(260.0), Alignment::Start), "dir-flip-ltr");
        assert_full_parity(&drain_isolated(&pl2), &cold_drained(&spec2, true, scale, Some(260.0), Alignment::Start), &samples2, "dir-flip-ltr");
    }
}

#[test]
fn crlf_splits_merges_and_duplicate_line_edits_concurrent_with_resize_match_cold() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (base_doc, _) = build_doc_sep(400, "\r\n", |i| {
        if (180..200).contains(&i) {
            "duplicate ascii record".to_string()
        } else {
            format!("crlf line {i:03} body text")
        }
    });

    for (settled, use_owned) in [(true, false), (true, true), (false, false)] {
        let mode = format!("{}/{}", if settled { "settled" } else { "waiting" }, if use_owned { "owned" } else { "borrowed" });
        let mut ts = local_text_system();
        let mut doc = base_doc.clone();
        let spec0 = editor_input(&doc, &[], style);
        let TextLayout::Paragraphs(mut cur) = ts.layout_text(&spec0, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("{mode}: expected initial CRLF ParagraphLayout");
        };
        if settled {
            let _ = ts.fill_paragraphs_in_place(&mut cur, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
            assert!(!cur.waiting());
        }

        // 1. Start edit + narrow to 310 px.
        doc.insert_str(0, "head ");
        {
            let spec = editor_input(&doc, &[], style);
            let _ = layout::take_staged_found_stats();
            let next = relayout(&mut ts, &spec, true, scale, Some(310.0), Alignment::Start, cur, use_owned, &format!("{mode}/start"));
            let (staged_len, staged_cap) = layout::take_staged_found_stats();
            assert_eq!(staged_len, 1, "{mode}/start: line-0 edit must stage 1 record");
            assert!(staged_cap <= 8, "{mode}/start: staged cap ({staged_cap}) must stay <= 8");
            let samples = [0, 5, doc.len() / 2, doc.len()];
            assert_full_parity(&drain_isolated(&next), &cold_drained(&spec, true, scale, Some(310.0), Alignment::Start), &samples, &format!("{mode}/start"));
            cur = next;
        }

        // 2. CRLF split in the middle + widen to 350 px.
        let split_at = doc.find("crlf line 120 body text").expect("line 120");
        doc.replace_range(split_at..split_at + "crlf line 120 body text".len(), "crlf line 120\r\nbody text");
        {
            let spec = editor_input(&doc, &[], style);
            let _ = layout::take_staged_found_stats();
            let next = relayout(&mut ts, &spec, true, scale, Some(350.0), Alignment::Start, cur, use_owned, &format!("{mode}/split"));
            let (staged_len, _) = layout::take_staged_found_stats();
            if settled {
                assert!(staged_len <= 4, "{mode}/split: settled split staged {staged_len} records");
            }
            let samples = [0, split_at, split_at + 15, doc.len()];
            assert_full_parity(&drain_isolated(&next), &cold_drained(&spec, true, scale, Some(350.0), Alignment::Start), &samples, &format!("{mode}/split"));
            cur = next;
        }

        // 3. CRLF merge in the middle + narrow to 240 px.
        let merge_pat = "crlf line 250 body text\r\ncrlf line 251 body text";
        let merge_at = doc.find(merge_pat).expect("lines 250..251");
        doc.replace_range(merge_at..merge_at + merge_pat.len(), "crlf line 250 merged 251");
        {
            let spec = editor_input(&doc, &[], style);
            let _ = layout::take_staged_found_stats();
            let next = relayout(&mut ts, &spec, true, scale, Some(240.0), Alignment::Start, cur, use_owned, &format!("{mode}/merge"));
            let (staged_len, _) = layout::take_staged_found_stats();
            if settled {
                assert!(staged_len <= 4, "{mode}/merge: settled merge staged {staged_len} records");
            }
            let samples = [0, merge_at, merge_at + 12, doc.len()];
            assert_full_parity(&drain_isolated(&next), &cold_drained(&spec, true, scale, Some(240.0), Alignment::Start), &samples, &format!("{mode}/merge"));
            cur = next;
        }

        // 4. Duplicate-line insert inside identical block + widen to 330 px.
        let dup_line = "duplicate ascii record\r\n";
        let dup_at = doc.find(dup_line).expect("duplicate block") + dup_line.len() * 5;
        doc.insert_str(dup_at, dup_line);
        {
            let spec = editor_input(&doc, &[], style);
            let _ = layout::take_staged_found_stats();
            let next = relayout(&mut ts, &spec, true, scale, Some(330.0), Alignment::Start, cur, use_owned, &format!("{mode}/dup-ins"));
            let (staged_len, _) = layout::take_staged_found_stats();
            if settled {
                assert!(staged_len <= 4, "{mode}/dup-ins: settled duplicate insert staged {staged_len} records");
            }
            let samples = [0, dup_at, dup_at + dup_line.len(), doc.len()];
            assert_full_parity(&drain_isolated(&next), &cold_drained(&spec, true, scale, Some(330.0), Alignment::Start), &samples, &format!("{mode}/dup-ins"));
            cur = next;
        }

        // 5. Duplicate-line delete inside identical block + narrow to 260 px.
        doc.replace_range(dup_at..dup_at + dup_line.len(), "");
        {
            let spec = editor_input(&doc, &[], style);
            let _ = layout::take_staged_found_stats();
            let next = relayout(&mut ts, &spec, true, scale, Some(260.0), Alignment::Start, cur, use_owned, &format!("{mode}/dup-del"));
            let (staged_len, _) = layout::take_staged_found_stats();
            if settled {
                assert!(staged_len <= 4, "{mode}/dup-del: settled duplicate delete staged {staged_len} records");
            }
            let samples = [0, dup_at, doc.len() / 2, doc.len()];
            assert_full_parity(&drain_isolated(&next), &cold_drained(&spec, true, scale, Some(260.0), Alignment::Start), &samples, &format!("{mode}/dup-del"));
        }
    }
}

#[test]
fn waiting_runs_partial_fill_and_overflow_split_compose_with_streamed_head_and_tail() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc0, ranges0) = build_doc_sep(1_200, "\n", |i| {
        if i == 700 {
            "row 0700 wide ascii segment alpha beta gamma delta".to_string()
        } else {
            format!("row {i:04} ok")
        }
    });
    let samples0 = [0, ranges0[20].0, ranges0[25].1, ranges0[516].0, ranges0[700].0 + 10, ranges0[1_028].0, ranges0[1_199].1];
    let spec0 = editor_input(&doc0, &[], style);

    let mut ts = local_text_system();
    let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec0, true, scale, Some(520.0), Alignment::Start, None) else {
        panic!("expected initial 1,200-line ParagraphLayout");
    };
    let initial_runs = pl0.paragraphs.iter().filter(|p| !p.is_shaped() && p.is_run()).count();
    assert_eq!(initial_runs, 3, "1,200 lines must produce 3 waiting runs (RUN_LINES = 512)");

    // 1. Fitting narrow (520 -> 460): streams head/tail with 0 staged records and 0 run rescans.
    let _ = layout::take_staged_found_stats();
    let _ = layout::take_rebreak_run_rescans();
    let mut pl1 = relayout(&mut ts, &spec0, true, scale, Some(460.0), Alignment::Start, pl0, false, "fit-460");
    let (staged_len, staged_cap) = layout::take_staged_found_stats();
    assert_eq!(staged_len, 0, "fit-460 must stage 0 records");
    assert!(staged_cap <= 8, "fit-460 staged cap ({staged_cap}) must stay <= 8");
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "fit-460 must skip all 3 waiting runs");
    assert_prefill_parity(&pl1, &cold_raw(&spec0, true, scale, Some(460.0), Alignment::Start), "fit-460");

    // 2. Partial fill around lines 20..=25 splits Run 0, then fitting resize (460 -> 420) skips packed subruns.
    let _ = ts.fill_paragraphs_in_place(&mut pl1, std::time::Duration::MAX, (20.0 * 20.0 + 1.0, 25.0 * 20.0 + 19.0), 0.0);
    assert!(pl1.waiting(), "partial fill must leave waiting subruns");
    let single_waiting = pl1.paragraphs.iter().filter(|p| !p.is_shaped() && !p.is_run()).count();
    let _ = layout::take_staged_found_stats();
    let _ = layout::take_rebreak_run_rescans();
    let pl2 = relayout(&mut ts, &spec0, true, scale, Some(420.0), Alignment::Start, pl1, false, "partial-420");
    let (staged_len, staged_cap) = layout::take_staged_found_stats();
    assert_eq!(staged_len, 0, "partial-420 must stage 0 records");
    assert!(staged_cap <= 8, "partial-420 staged cap ({staged_cap}) must stay <= 8");
    assert_eq!(layout::take_rebreak_run_rescans(), single_waiting, "partial-420 must skip all packed subruns");
    let cold420 = cold_drained(&spec0, true, scale, Some(420.0), Alignment::Start);
    assert_eq!(pl2.height.to_bits(), cold420.height.to_bits(), "partial-420 pre-fill height");
    assert_eq!(pl2.total_visual_lines(), cold420.total_visual_lines(), "partial-420 pre-fill visual lines");
    assert_full_parity(&drain_isolated(&pl2), &cold420, &samples0, "partial-420");

    // 3. Overflowing narrow (420 -> 220): only the 1 run containing wide line 700 rescans and splits.
    let _ = layout::take_staged_found_stats();
    let _ = layout::take_rebreak_run_rescans();
    let pl3 = relayout(&mut ts, &spec0, true, scale, Some(220.0), Alignment::Start, pl2, false, "overflow-220");
    let (staged_len, staged_cap) = layout::take_staged_found_stats();
    assert_eq!(staged_len, 0, "overflow-220 must stage 0 records");
    assert!(staged_cap <= 8, "overflow-220 staged cap ({staged_cap}) must stay <= 8");
    assert_eq!(layout::take_rebreak_run_rescans(), 1, "overflow-220 must rescan only the overflowing run");
    let wide_p = pl3
        .resolved_paragraphs()
        .find(|p| p.start_byte() == ranges0[700].0 && p.end_byte() == ranges0[700].1)
        .expect("line 700 must split into its own waiting record");
    assert!(!wide_p.is_shaped() && wide_p.is_fixed_wrap() && wide_p.lines >= 2, "line 700 must defer as wrapped at 220 px");
    let cold220 = cold_drained(&spec0, true, scale, Some(220.0), Alignment::Start);
    assert_eq!(pl3.height.to_bits(), cold220.height.to_bits(), "overflow-220 pre-fill height");
    assert_eq!(pl3.total_visual_lines(), cold220.total_visual_lines(), "overflow-220 pre-fill visual lines");
    assert_full_parity(&drain_isolated(&pl3), &cold220, &samples0, "overflow-220");

    // 4. Simultaneous line-0 edit + fitting narrow (220 -> 200): streams tail with 1 staged record and 0 run rescans.
    let mut doc1 = doc0.clone();
    doc1.insert(0, 'X');
    let samples1 = [0, 1, ranges0[20].0 + 1, ranges0[700].0 + 11, doc1.len()];
    let spec1 = editor_input(&doc1, &[], style);
    let _ = layout::take_staged_found_stats();
    let _ = layout::take_rebreak_run_rescans();
    let pl4 = relayout(&mut ts, &spec1, true, scale, Some(200.0), Alignment::Start, pl3, true, "tail-edit-200");
    let (staged_len, staged_cap) = layout::take_staged_found_stats();
    assert_eq!(staged_len, 1, "tail-edit-200 must stage only edited line 0");
    assert!(staged_cap <= 8, "tail-edit-200 staged cap ({staged_cap}) must stay <= 8");
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "tail-edit-200 must serve the wrapped run via wrap interval cache and skip all fitting single-line runs");
    let cold200 = cold_drained(&spec1, true, scale, Some(200.0), Alignment::Start);
    assert_full_parity(&drain_isolated(&pl4), &cold200, &samples1, "tail-edit-200");
}

#[test]
fn code_blocks_line_widgets_indents_and_alignment_reflow_without_next_starts_vec() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let lines = [
        ("Intro paragraph that wraps nicely when narrowed across multiple lines", "\n"),
        ("fn alpha(x: usize) -> usize {", "\r\n"),
        ("    let sum = x + 42;", "\n"),
        ("    sum * 2", "\n"),
        ("}", "\r\n"),
        ("", "\r\n"),
        ("Second wrapped paragraph with enough words to trigger interior widget placement", "\n"),
        ("let trailing_code_line = [1, 2, 3, 4];", "\n"),
        ("let last_code_line = trailing_code_line.len();", ""),
    ];
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(lines.len());
    for &(text, sep) in &lines {
        let s = doc.len();
        doc.push_str(text);
        ranges.push((s, doc.len()));
        doc.push_str(sep);
    }
    let samples = [0, ranges[0].0 + 12, ranges[1].0, ranges[4].1, ranges[5].0, ranges[6].0 + 18, ranges[8].0, ranges[8].1];

    // Oversized `blocks` slice (`14 > 9`) with extra trailing `Block::Code` entries tests `active_blocks` slicing.
    let blocks = [
        Block::Paragraph,
        Block::Code,
        Block::Code,
        Block::Code,
        Block::Code,
        Block::Paragraph,
        Block::Paragraph,
        Block::Code,
        Block::Code,
        Block::Code,
        Block::Code,
        Block::Code,
        Block::Code,
        Block::Code,
    ];
    let code_block = crate::CodeBlockLayout {
        pad_x: Some(12.0),
        pad_y: Some(6.0),
        margin_y: 8.0,
        line_numbers: true,
        digits_override: 0,
    };
    let line_layouts = [
        LineLayout { first_line_x: 10.0, wrap_x: 6.0, nowrap: false },
        LineLayout::default(),
        LineLayout::default(),
        LineLayout::default(),
        LineLayout::default(),
        LineLayout::default(),
        LineLayout { first_line_x: 14.0, wrap_x: 8.0, nowrap: false },
    ];
    let sorted_widgets = [
        LineWidgetRun { at: ranges[0].0 as u32, height: 12.0, child: 0, auto: false },
        LineWidgetRun { at: ranges[5].0 as u32, height: 14.0, child: 1, auto: false },
        LineWidgetRun { at: (ranges[6].0 + 8) as u32, height: 18.0, child: 2, auto: false },
        LineWidgetRun { at: (ranges[6].0 + 8) as u32, height: 10.0, child: 3, auto: false },
        LineWidgetRun { at: doc.len() as u32, height: 16.0, child: 4, auto: false },
    ];
    let unsorted_widgets = [
        sorted_widgets[4],
        sorted_widgets[2],
        sorted_widgets[0],
        sorted_widgets[3],
        sorted_widgets[1],
    ];

    for (w_label, widgets) in [("sorted-widgets", &sorted_widgets[..]), ("unsorted-widgets", &unsorted_widgets[..])] {
        let make_spec = |text_indent: f32, hanging_indent: HangingIndent| TextInput {
            by_paragraph: true,
            dir: TextDir::Plaintext(Some(Flow::Ltr)),
            blocks: &blocks,
            code_block,
            text_indent,
            hanging_indent,
            line_layouts: &line_layouts,
            line_widgets: widgets,
            ..TextInput::plain(&doc, &[], style)
        };

        let mut ts = local_text_system();
        let spec0 = make_spec(12.0, HangingIndent::Points(10.0));
        let TextLayout::Paragraphs(mut cur) = ts.layout_text(&spec0, false, scale, Some(420.0), Alignment::Start, None) else {
            panic!("{w_label}: expected initial ParagraphLayout");
        };
        assert_eq!(cur.line_widgets.len(), widgets.len(), "{w_label}: all line widgets must be placed");
        assert_full_parity(&cur, &cold_drained(&spec0, false, scale, Some(420.0), Alignment::Start), &samples, &format!("{w_label}/init"));

        let steps = [
            ("narrow-center-pts", 12.0, HangingIndent::Points(10.0), Some(180.0), Alignment::Center),
            ("mid-end-chars", 18.0, HangingIndent::Chars(4), Some(240.0), Alignment::End),
            ("wide-start-none", 0.0, HangingIndent::None, Some(360.0), Alignment::Start),
            ("unbounded-start", 12.0, HangingIndent::Points(10.0), None, Alignment::Start),
        ];
        for (step, ti, hi, max_w, align) in steps {
            let spec = make_spec(ti, hi);
            let label = format!("{w_label}/{step}");
            let next = relayout(&mut ts, &spec, false, scale, max_w, align, cur, false, &label);
            assert_eq!(next.line_widgets.len(), widgets.len(), "{label}: widget count");
            assert_full_parity(&next, &cold_drained(&spec, false, scale, max_w, align), &samples, &label);
            cur = next;
        }
    }
}

#[test]
fn prepending_crlf_to_blank_note_during_resize_matches_keys_in_o_mid() {
    const BLANK_LINES: usize = 10_000;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let doc0 = "\n".repeat(BLANK_LINES);
    let doc1 = format!("\r\n{doc0}");
    let spec0 = editor_input(&doc0, &[], style);
    let spec1 = editor_input(&doc1, &[], style);
    let cold1 = cold_raw(&spec1, true, scale, Some(260.0), Alignment::Start);
    let cold2 = cold_raw(&spec0, true, scale, Some(320.0), Alignment::Start);

    for use_owned in [false, true] {
        let mode = if use_owned { "owned" } else { "borrowed" };
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec0, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("{mode}: expected initial blank ParagraphLayout");
        };
        assert_eq!(pl0.paragraphs.len(), BLANK_LINES + 1);

        // Prepend `\r\n` during resize (`n > old.len()`, 10,000 identical retained tail records).
        let _ = layout::take_staged_found_stats();
        let _ = layout::take_match_key_cmps();
        let pl1 = relayout(&mut ts, &spec1, true, scale, Some(260.0), Alignment::Start, pl0, use_owned, &format!("{mode}/prepend-crlf"));
        let (staged_len, staged_cap) = layout::take_staged_found_stats();
        let key_cmps = layout::take_match_key_cmps();
        assert!(staged_len <= 16, "{mode}/prepend-crlf: staged_len ({staged_len}) must stay O(|mid|) <= 16");
        assert!(staged_cap <= 16, "{mode}/prepend-crlf: staged_cap ({staged_cap}) must stay <= 16");
        assert!(key_cmps <= 16, "{mode}/prepend-crlf: key_cmps ({key_cmps}) must stay O(|mid|) <= 16, not O(N)");
        assert_prefill_parity(&pl1, &cold1, &format!("{mode}/prepend-crlf"));

        // Delete leading `\r\n` during follow-up resize (`n < old.len()`, 10,000 retained tail records).
        let _ = layout::take_staged_found_stats();
        let _ = layout::take_match_key_cmps();
        let pl2 = relayout(&mut ts, &spec0, true, scale, Some(320.0), Alignment::Start, pl1, use_owned, &format!("{mode}/delete-crlf"));
        let (staged_len, staged_cap) = layout::take_staged_found_stats();
        let key_cmps = layout::take_match_key_cmps();
        assert!(staged_len <= 16, "{mode}/delete-crlf: staged_len ({staged_len}) must stay O(|mid|) <= 16");
        assert!(staged_cap <= 16, "{mode}/delete-crlf: staged_cap ({staged_cap}) must stay <= 16");
        assert!(key_cmps <= 16, "{mode}/delete-crlf: key_cmps ({key_cmps}) must stay O(|mid|) <= 16, not O(N)");
        assert_prefill_parity(&pl2, &cold2, &format!("{mode}/delete-crlf"));
    }
}

#[test]
fn unchanged_resize_across_end_commit_reuses_snapshot_and_unshares_on_edit() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc, ranges) = build_doc_sep(120, "\n", |i| {
        if i == 0 {
            "paragraph 000 with enough words to wrap cleanly across resized widths 420 400 450 380 360".to_string()
        } else {
            format!("line {i:03} alpha beta")
        }
    });
    let spans = [Span::new(ranges[0].0, ranges[0].0 + 9).bold()];
    let samples = [0, ranges[0].0 + 1, ranges[0].1, ranges[10].0, ranges[60].0, ranges[119].0, ranges[119].1];
    let spec = editor_input(&doc, &spans, style);

    let mut edited_doc = doc.clone();
    let edit_pos = ranges[0].0;
    assert_eq!(edited_doc.as_bytes()[edit_pos], b'p');
    edited_doc.replace_range(edit_pos..edit_pos + 1, "P");
    assert_eq!(edited_doc.len(), doc.len(), "1-byte edit must preserve byte length");
    let edited_spec = editor_input(&edited_doc, &spans, style);
    let cold_edited = cold_drained(&edited_spec, true, scale, Some(379.0), Alignment::Start);

    for drained in [false, true] {
        for use_owned in [false, true] {
            let mode = format!("{}/{}", if drained { "drained" } else { "pending" }, if use_owned { "owned" } else { "borrowed" });
            let mut ts = local_text_system();
            let TextLayout::Paragraphs(mut cur) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
                panic!("{mode}: expected initial ParagraphLayout");
            };
            assert!(cur.waiting(), "{mode}: initial layout must leave interior lines waiting");
            if drained {
                let _ = ts.fill_paragraphs_in_place(&mut cur, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
                assert!(!cur.waiting(), "{mode}: drained mode must finish all waiting paragraphs");
            }
            let init_keyed = cur.keyed.as_ref().expect("initial layout must carry Keyed");
            let init_content = init_keyed.content.as_ref().expect("initial layout must retain keyed.content").clone();
            let init_spans = init_keyed.spans.as_ref().expect("initial layout must retain keyed.spans").clone();

            for width in [400.0f32, 450.0, 380.0, 360.0] {
                ts.end_commit();
                let label = format!("{mode}/w{width}");
                let next = relayout(&mut ts, &spec, true, scale, Some(width), Alignment::Start, cur, use_owned, &label);
                assert_eq!(next.waiting(), !drained, "{label}: waiting state must match mode");
                let k = next.keyed.as_ref().expect("resized layout must carry Keyed");
                let c = k.content.as_ref().expect("resized layout must retain keyed.content");
                let s = k.spans.as_ref().expect("resized layout must retain keyed.spans");
                assert!(Rc::ptr_eq(c, &init_content), "{label}: keyed.content must share initial Rc<str>");
                assert!(Rc::ptr_eq(s, &init_spans), "{label}: keyed.spans must share initial Rc<[Span]>");
                if !drained {
                    let lz = next.lazy.as_deref().expect("pending layout must carry Lazy");
                    let whole_rc = lz.content.as_whole_rc().expect("unchanged pending LazyContent must expose whole Rc<str>");
                    assert!(Rc::ptr_eq(whole_rc, &init_content), "{label}: lazy.content must share initial Rc<str>");
                }
                cur = next;
            }

            ts.end_commit();
            let edit_label = format!("{mode}/edit-w379");
            let edited = relayout(&mut ts, &edited_spec, true, scale, Some(379.0), Alignment::Start, cur, use_owned, &edit_label);
            let ek = edited.keyed.as_ref().expect("edited layout must carry Keyed");
            let ec = ek.content.as_ref().expect("edited layout must retain keyed.content");
            assert!(!Rc::ptr_eq(ec, &init_content), "{edit_label}: 1-byte same-length edit must immediately unshare keyed.content");
            assert_eq!(&**ec, edited_doc.as_str(), "{edit_label}: keyed.content must match edited bytes");
            assert_full_parity(&drain_isolated(&edited), &cold_edited, &samples, &edit_label);
        }
    }
}

#[test]
fn two_distinct_fields_resized_in_same_commit_preserve_respective_snapshots() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc_a, _) = build_doc_sep(120, "\n", |i| format!("field A line {i:03} alpha beta gamma delta"));
    let (doc_b, _) = build_doc_sep(120, "\n", |i| format!("field B line {i:03} epsilon zeta eta theta"));
    let spans_a = [Span::new(0, 7).bold()];
    let spans_b = [Span::new(0, 9).bold()];
    let spec_a = editor_input(&doc_a, &spans_a, style);
    let spec_b = editor_input(&doc_b, &spans_b, style);

    for use_owned in [false, true] {
        let mode = if use_owned { "owned" } else { "borrowed" };
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(mut a) = ts.layout_text(&spec_a, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("{mode}: expected field A ParagraphLayout");
        };
        let TextLayout::Paragraphs(mut b) = ts.layout_text(&spec_b, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("{mode}: expected field B ParagraphLayout");
        };
        let rc_a0 = a.keyed.as_ref().and_then(|k| k.content.clone()).expect("field A keyed.content");
        let sp_a0 = a.keyed.as_ref().and_then(|k| k.spans.clone()).expect("field A keyed.spans");
        let rc_b0 = b.keyed.as_ref().and_then(|k| k.content.clone()).expect("field B keyed.content");
        let sp_b0 = b.keyed.as_ref().and_then(|k| k.spans.clone()).expect("field B keyed.spans");
        assert!(!Rc::ptr_eq(&rc_a0, &rc_b0));
        assert!(!Rc::ptr_eq(&sp_a0, &sp_b0));

        for (step, end_commit_first, width) in [("same-commit-400", false, 400.0f32), ("after-end-commit-380", true, 380.0)] {
            if end_commit_first {
                ts.end_commit();
            }
            a = relayout(&mut ts, &spec_a, true, scale, Some(width), Alignment::Start, a, use_owned, &format!("{mode}/{step}/a"));
            b = relayout(&mut ts, &spec_b, true, scale, Some(width), Alignment::Start, b, use_owned, &format!("{mode}/{step}/b"));
            let ka = a.keyed.as_ref().expect("field A Keyed");
            let kb = b.keyed.as_ref().expect("field B Keyed");
            assert!(Rc::ptr_eq(ka.content.as_ref().expect("field A content"), &rc_a0), "{mode}/{step}: field A must preserve prev keyed.content");
            assert!(Rc::ptr_eq(ka.spans.as_ref().expect("field A spans"), &sp_a0), "{mode}/{step}: field A must preserve prev keyed.spans");
            assert!(Rc::ptr_eq(kb.content.as_ref().expect("field B content"), &rc_b0), "{mode}/{step}: field B must preserve prev keyed.content");
            assert!(Rc::ptr_eq(kb.spans.as_ref().expect("field B spans"), &sp_b0), "{mode}/{step}: field B must preserve prev keyed.spans");
        }
    }
}

#[test]
fn lazy_content_as_whole_rc_rejects_sliced_and_multi_piece_and_bridges_hint_fallback() {
    let big = "a".repeat(5_000);
    let big_rc: Rc<str> = Rc::from(big.as_str());
    let whole = lazy::LazyContent::whole(big_rc.clone());
    assert!(Rc::ptr_eq(whole.as_whole_rc().expect("whole LazyContent must expose Rc<str>"), &big_rc));

    let sliced = whole
        .splice_checked(big.len(), 0, 1, "", &big[1..], true)
        .expect("single-byte prefix delete must produce sliced LazyContent");
    assert!(sliced.as_whole_rc().is_none(), "sliced single-piece LazyContent must not expose backing Rc<str>");

    let big2 = "a".repeat(10_000);
    let mut inserted = big2.clone();
    inserted.insert(5_000, 'X');
    let multi = lazy::LazyContent::whole(Rc::from(big2.as_str()))
        .splice_checked(big2.len(), 5_000, 5_000, "X", &inserted, true)
        .expect("mid-document insert must produce multi-piece LazyContent");
    assert!(multi.piece_count() > 1, "expected multi-piece LazyContent");
    assert!(multi.as_whole_rc().is_none(), "multi-piece LazyContent must not expose backing Rc<str>");

    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, _) = build_doc_sep(260, "\n", |i| format!("hint line {i:03} alpha beta"));
    assert!(doc.len() > 4096, "fixture must exceed 4 KiB coalescing threshold");
    let spec = editor_input(&doc, &[], style);
    keying::clear_edit_hints();
    let hash = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), 7468, 1, hash, None);
    let mut ts = local_text_system();
    let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, true, 1.0, Some(420.0), Alignment::Start, None) else {
        panic!("expected hinted ParagraphLayout");
    };
    assert!(pl0.keyed.as_ref().is_some_and(|k| k.content.is_none()), "hinted layout must omit keyed.content");
    let lazy_rc = pl0.lazy.as_deref().and_then(|lz| lz.content.as_whole_rc()).expect("pending hinted layout must retain whole lazy.content").clone();

    ts.end_commit();
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), 7468, 1, hash, None);
    let pl_hint = relayout(&mut ts, &spec, true, 1.0, Some(410.0), Alignment::Start, pl0, false, "hint-resize-410");
    assert!(pl_hint.keyed.as_ref().is_some_and(|k| k.content.is_none()), "hinted resize must still omit keyed.content");
    let hint_lazy_rc = pl_hint.lazy.as_deref().and_then(|lz| lz.content.as_whole_rc()).expect("hinted resize must keep whole lazy.content");
    assert!(Rc::ptr_eq(hint_lazy_rc, &lazy_rc), "hinted >=4 KiB resize must reuse whole Rc<str> without splicing");

    ts.end_commit();
    keying::clear_edit_hints();
    let pl1 = relayout(&mut ts, &spec, true, 1.0, Some(400.0), Alignment::Start, pl_hint, false, "hint-to-unhinted-400");
    let c1 = pl1.keyed.as_ref().and_then(|k| k.content.as_ref()).expect("unhinted resize must populate keyed.content");
    let l1 = pl1.lazy.as_deref().and_then(|lz| lz.content.as_whole_rc()).expect("unhinted >=4 KiB resize must keep whole lazy.content");
    assert!(Rc::ptr_eq(c1, &lazy_rc), "unhinted resize must reuse whole Rc<str> from prev.lazy.content");
    assert!(Rc::ptr_eq(l1, &lazy_rc), "unhinted >=4 KiB resize must reuse whole Rc<str> in lazy.content");
}
