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

fn build_doc(count: usize, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push('\n');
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

fn assert_prefill_parity(inc: &ParagraphLayout, cold: &ParagraphLayout, label: &str) {
    assert_eq!(inc.paragraphs.len(), cold.paragraphs.len(), "{label}: pre-fill paragraph count");
    assert_eq!(inc.height.to_bits(), cold.height.to_bits(), "{label}: pre-fill height");
    assert_eq!(inc.width.to_bits(), cold.width.to_bits(), "{label}: pre-fill width");
    assert_eq!(inc.full_width.to_bits(), cold.full_width.to_bits(), "{label}: pre-fill full_width");
    assert_eq!(inc.total_visual_lines(), cold.total_visual_lines(), "{label}: pre-fill visual lines");
    for (i, (a, b)) in inc.paragraphs.iter().zip(cold.paragraphs.iter()).enumerate() {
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
    for (i, (a, b)) in inc.paragraphs.iter().zip(cold.paragraphs.iter()).enumerate() {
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
fn narrow_and_widen_skip_remeasuring_fitting_runs_and_match_cold_before_and_after_fill() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc, ranges) = build_doc(120, |i| format!("line {i:03} short text"));
    let samples = [0, ranges[4].0, ranges[50].0 + 5, ranges[95].1, ranges[119].1];
    let spec = editor_input(&doc, &[], style);

    for use_owned in [false, true] {
        let mode = if use_owned { "owned" } else { "borrowed" };
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(mut cur) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("{mode}: expected initial ParagraphLayout");
        };
        assert!(cur.waiting(), "{mode}: initial layout must defer waiting ASCII run");

        for (step, next_w) in [("narrow-300", Some(300.0)), ("widen-460", Some(460.0)), ("unbounded", None)] {
            let _ = layout::take_rebreak_run_rescans();
            let next = relayout(&mut ts, &spec, true, scale, next_w, Alignment::Start, cur, use_owned, step);
            assert_eq!(layout::take_rebreak_run_rescans(), 0, "{mode}/{step}: fitting waiting run must skip rescan");
            assert!(next.waiting(), "{mode}/{step}: waiting run must remain deferred");
            assert_prefill_parity(&next, &cold_raw(&spec, true, scale, next_w, Alignment::Start), &format!("{mode}/{step}"));
            assert_full_parity(
                &drain_isolated(&next),
                &cold_drained(&spec, true, scale, next_w, Alignment::Start),
                &samples,
                &format!("{mode}/{step}"),
            );
            cur = next;
        }
    }
}

#[test]
fn narrow_past_fit_min_content_and_fractional_line_height_still_remeasure() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc, ranges) = build_doc(120, |i| format!("line {i:03} short text"));
    let samples = [0, ranges[10].0, ranges[60].0 + 4, ranges[119].1];
    let spec = editor_input(&doc, &[], style);

    // 1. Narrowing past the waiting run's fit threshold (`Some(79.0)`) must rescan and wrap.
    {
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected initial ParagraphLayout");
        };
        assert!(pl0.waiting());
        let _ = layout::take_rebreak_run_rescans();
        let pl1 = relayout(&mut ts, &spec, true, scale, Some(79.0), Alignment::Start, pl0.clone(), false, "narrow-79");
        assert!(layout::take_rebreak_run_rescans() >= 1, "narrowing past fit must rescan waiting run");
        assert!(pl1.height > pl0.height && pl1.total_visual_lines() > 120, "narrowing to 79 px must wrap lines");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec, true, scale, Some(79.0), Alignment::Start), &samples, "narrow-79");
    }

    // 2. Min-content probe (`Some(0.0)`) and widening back (`Some(0.0)` -> `Some(300.0)`) must rescan.
    {
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected initial ParagraphLayout");
        };
        let _ = layout::take_rebreak_run_rescans();
        let pl_min = relayout(&mut ts, &spec, true, scale, Some(0.0), Alignment::Start, pl0, false, "min-content");
        assert!(layout::take_rebreak_run_rescans() >= 1, "entering min-content probe must rescan waiting run");
        assert!(pl_min.waiting(), "min-content probe keeps waiting run via narrowest()");

        let _ = layout::take_rebreak_run_rescans();
        let pl_wide = relayout(&mut ts, &spec, true, scale, Some(300.0), Alignment::Start, pl_min, false, "min-to-300");
        assert!(layout::take_rebreak_run_rescans() >= 1, "widening out of min-content probe must rescan waiting run");
        let cold = cold_drained(&spec, true, scale, Some(300.0), Alignment::Start);
        assert_eq!(pl_wide.height.to_bits(), cold.height.to_bits(), "min-to-300 pre-fill height");
        assert_full_parity(&drain_isolated(&pl_wide), &cold, &samples, "min-to-300");
    }

    // 3. Fractional line height (`.lh(19.3)`) must conservatively rescan even when lines still fit.
    {
        let frac_style = TextStyle::new(14.0, 400.0).lh(19.3);
        let frac_spec = editor_input(&doc, &[], frac_style);
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&frac_spec, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected fractional ParagraphLayout");
        };
        assert!(pl0.waiting());
        let _ = layout::take_rebreak_run_rescans();
        let pl1 = relayout(&mut ts, &frac_spec, true, scale, Some(300.0), Alignment::Start, pl0, false, "frac-lh");
        assert!(layout::take_rebreak_run_rescans() >= 1, "fractional line height must rescan waiting run");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&frac_spec, true, scale, Some(300.0), Alignment::Start), &samples, "frac-lh");
    }
}

#[test]
fn multi_run_mixed_widths_skip_fitting_runs_and_split_only_overflowing_run() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc, ranges) = build_doc(1_200, |i| {
        if i == 700 {
            "row 0700 wide ascii segment alpha beta gamma delta".to_string()
        } else {
            format!("row {i:04} ok")
        }
    });
    let samples = [0, ranges[10].0, ranges[516].0, ranges[700].0 + 10, ranges[1028].0, ranges[1199].1];
    let spec = editor_input(&doc, &[], style);

    let mut ts = local_text_system();
    let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
        panic!("expected initial ParagraphLayout");
    };
    let initial_runs = pl0.paragraphs.iter().filter(|p| !p.is_shaped() && p.is_run()).count();
    assert_eq!(initial_runs, 3, "1,200 lines must produce 3 waiting runs (RUN_LINES = 512)");

    let _ = layout::take_rebreak_run_rescans();
    let pl1 = relayout(&mut ts, &spec, true, scale, Some(220.0), Alignment::Start, pl0, false, "mixed-220");
    assert_eq!(layout::take_rebreak_run_rescans(), 1, "only Run 1 containing the wide line may rescan at 220 px");
    let after_runs = pl1.paragraphs.iter().filter(|p| !p.is_shaped() && p.is_run()).count();
    assert_eq!(after_runs, 4, "overflowing Run 1 must split into two subruns around shaped line 700");
    let wide_p = pl1
        .paragraphs
        .iter()
        .find(|p| p.start_byte() == ranges[700].0 && p.end_byte() == ranges[700].1)
        .expect("line 700 must be its own shaped paragraph after Run 1 splits");
    assert!(wide_p.is_shaped() && wide_p.layout.len() >= 2, "line 700 must shape and wrap at 220 px");

    let cold = cold_drained(&spec, true, scale, Some(220.0), Alignment::Start);
    assert_eq!(pl1.height.to_bits(), cold.height.to_bits(), "mixed-220 pre-fill height");
    assert_eq!(pl1.total_visual_lines(), cold.total_visual_lines(), "mixed-220 pre-fill visual lines");
    assert_full_parity(&drain_isolated(&pl1), &cold, &samples, "mixed-220");
}

#[test]
fn partially_filled_alignment_change_and_edit_plus_resize_preserve_metrics_and_skip_subruns() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc0, ranges0) = build_doc(120, |i| format!("line {i:03} short text"));
    let samples0 = [0, ranges0[25].0, ranges0[30].1, ranges0[75].0, ranges0[119].1];
    let spec0 = editor_input(&doc0, &[], style);

    let mut ts = local_text_system();
    let TextLayout::Paragraphs(mut pl0) = ts.layout_text(&spec0, true, scale, Some(420.0), Alignment::Start, None) else {
        panic!("expected initial ParagraphLayout");
    };
    let _ = ts.fill_paragraphs_in_place(&mut pl0, std::time::Duration::MAX, (25.0 * 20.0 + 1.0, 30.0 * 20.0 + 19.0), 0.0);
    assert!(pl0.waiting(), "partial fill of lines 25..=30 must leave waiting paragraphs");
    let single_waiting = pl0.paragraphs.iter().filter(|p| !p.is_shaped() && !p.is_run()).count();
    let packed_subruns: Vec<_> = pl0
        .paragraphs
        .iter()
        .filter(|p| !p.is_shaped() && p.is_run())
        .map(|p| (p.start, p.end, p.lines, p.key))
        .collect();
    assert!(!packed_subruns.is_empty(), "partial fill must leave at least one packed waiting subrun");

    // 1. Rebreak to `(Some(300.0), Alignment::Center)`: packed waiting subruns are skipped.
    let _ = layout::take_rebreak_run_rescans();
    let pl1 = relayout(&mut ts, &spec0, true, scale, Some(300.0), Alignment::Center, pl0, false, "center-300");
    assert_eq!(
        layout::take_rebreak_run_rescans(),
        single_waiting,
        "only unpacked single-line waiting paragraphs may rescan; packed subruns must be skipped"
    );
    for &(s, e, lines, key) in &packed_subruns {
        assert!(
            pl1.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run() && p.start == s && p.end == e && p.lines == lines && p.key == key),
            "packed subrun {s}..{e} must stay intact across alignment + width rebreak"
        );
    }
    let cold1 = cold_drained(&spec0, true, scale, Some(300.0), Alignment::Center);
    assert_eq!(pl1.height.to_bits(), cold1.height.to_bits(), "center-300 pre-fill height");
    assert_eq!(pl1.total_visual_lines(), cold1.total_visual_lines(), "center-300 pre-fill visual lines");
    assert_full_parity(&drain_isolated(&pl1), &cold1, &samples0, "center-300");

    // 2. Simultaneous byte-0 edit + narrow to `Some(260.0)`: all waiting subruns in retained tail skip.
    let mut doc1 = doc0.clone();
    doc1.insert(0, 'X');
    let samples1 = [0, 1, ranges0[25].0 + 1, ranges0[75].0 + 1, doc1.len()];
    let spec1 = editor_input(&doc1, &[], style);
    let _ = layout::take_rebreak_run_rescans();
    let pl2 = relayout(&mut ts, &spec1, true, scale, Some(260.0), Alignment::Center, pl1, false, "edit-narrow-260");
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "byte-0 edit + narrow must skip all waiting subruns in retained tail");
    assert!(pl2.waiting(), "waiting subruns must remain deferred after byte-0 edit + narrow");
    let cold2 = cold_drained(&spec1, true, scale, Some(260.0), Alignment::Center);
    assert_eq!(pl2.height.to_bits(), cold2.height.to_bits(), "edit-narrow-260 pre-fill height");
    assert_eq!(pl2.total_visual_lines(), cold2.total_visual_lines(), "edit-narrow-260 pre-fill visual lines");
    assert_full_parity(&drain_isolated(&pl2), &cold2, &samples1, "edit-narrow-260");
}

#[test]
fn paint_only_color_spans_skip_while_layout_spans_by_line_and_hanging_indent_changes_remeasure() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let (doc, ranges) = build_doc(120, |i| format!("line {i:03} short text"));
    let samples = [0, ranges[2].0, ranges[50].0, ranges[119].1];

    // 1. Paint-only color spans skip rescanning.
    {
        let spans = [
            Span::new(ranges[2].0, ranges[2].1).color(Color::WHITE),
            Span::new(ranges[50].0, ranges[50].1).color(Color::BLACK),
        ];
        let spec = editor_input(&doc, &spans, style);
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected ParagraphLayout");
        };
        assert!(pl0.waiting());
        let _ = layout::take_rebreak_run_rescans();
        let pl1 = relayout(&mut ts, &spec, true, scale, Some(300.0), Alignment::Start, pl0, false, "paint-spans");
        assert_eq!(layout::take_rebreak_run_rescans(), 0, "paint-only color spans must skip waiting-run rescan");
        assert_prefill_parity(&pl1, &cold_raw(&spec, true, scale, Some(300.0), Alignment::Start), "paint-spans");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec, true, scale, Some(300.0), Alignment::Start), &samples, "paint-spans");
    }

    // 2. Layout-affecting spans (e.g. bold) remeasure.
    {
        let spans = [Span::new(ranges[2].0, ranges[2].1).bold()];
        let spec = editor_input(&doc, &spans, style);
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected ParagraphLayout");
        };
        assert!(pl0.waiting());
        let _ = layout::take_rebreak_run_rescans();
        let pl1 = relayout(&mut ts, &spec, true, scale, Some(300.0), Alignment::Start, pl0, false, "layout-spans");
        assert!(layout::take_rebreak_run_rescans() >= 1, "layout-affecting spans must remeasure waiting runs");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec, true, scale, Some(300.0), Alignment::Start), &samples, "layout-spans");
    }

    // 3. `by_line: true` remeasures.
    {
        let mono_style = TextStyle::new(14.0, 400.0).mono().lh(20.0);
        let spec = TextInput {
            by_paragraph: true,
            by_line: true,
            dir: TextDir::Fixed(Flow::Ltr),
            ..TextInput::plain(&doc, &[], mono_style)
        };
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, false, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected by_line ParagraphLayout");
        };
        assert!(pl0.waiting());
        let _ = layout::take_rebreak_run_rescans();
        let pl1 = relayout(&mut ts, &spec, false, scale, Some(300.0), Alignment::Start, pl0, false, "by-line");
        assert!(layout::take_rebreak_run_rescans() >= 1, "by_line layouts must remeasure waiting runs");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec, false, scale, Some(300.0), Alignment::Start), &samples, "by-line");
    }

    // 4. Hanging indent changes remeasure.
    {
        let spec0 = editor_input(&doc, &[], style);
        let spec1 = TextInput { hanging_indent: HangingIndent::Points(16.0), ..spec0 };
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec0, true, scale, Some(420.0), Alignment::Start, None) else {
            panic!("expected ParagraphLayout");
        };
        assert!(pl0.waiting());
        let _ = layout::take_rebreak_run_rescans();
        let pl1 = relayout(&mut ts, &spec1, true, scale, Some(300.0), Alignment::Start, pl0, false, "hanging-indent");
        assert!(layout::take_rebreak_run_rescans() >= 1, "hanging_indent changes must remeasure waiting runs");
        assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec1, true, scale, Some(300.0), Alignment::Start), &samples, "hanging-indent");
    }
}
