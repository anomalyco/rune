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
fn narrow_past_fit_and_min_content_remeasure_while_fractional_lh_reuses() {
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

    // 3. Fractional line height (`.lh(19.3)`) reuses fitting waiting runs with bit-exact parity.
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
        assert_eq!(layout::take_rebreak_run_rescans(), 0, "fitting fractional line height waiting run must be reused");
        let cold = cold_drained(&frac_spec, true, scale, Some(300.0), Alignment::Start);
        assert_eq!(pl1.height.to_bits(), cold.height.to_bits(), "frac-lh pre-fill height");
        assert_full_parity(&drain_isolated(&pl1), &cold, &samples, "frac-lh");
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
    assert_eq!(after_runs, 5, "overflowing Run 1 must split into disjoint single-line and wrapped subruns around line 700");
    let wide_p = pl1
        .resolved_paragraphs()
        .find(|p| p.start_byte() == ranges[700].0 && p.end_byte() == ranges[700].1)
        .expect("line 700 must split into its own waiting record after Run 1 splits");
    assert!(!wide_p.is_shaped() && wide_p.is_fixed_wrap() && wide_p.lines >= 2, "line 700 must defer as a wrapped waiting run at 220 px");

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
        .resolved_paragraphs()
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
            pl1.resolved_paragraphs().any(|p| !p.is_shaped() && p.is_run() && p.start == s && p.end == e && p.lines == lines && p.key == key),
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

fn build_double_newline_doc(count: usize) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str("\n\n");
        }
        let s = doc.len();
        match i {
            0 => doc.push_str("header alpha beta gamma delta epsilon zeta eta theta"),
            1 => doc.push_str("subhead alpha beta gamma delta epsilon zeta"),
            _ => {
                use std::fmt::Write as _;
                write!(doc, "entry {i:04} unique payload").ok();
            }
        }
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn assert_zero_scan_fills(ts: &mut TextSystem, pl: &mut Rc<ParagraphLayout>, steps: usize, label: &str) {
    let _ = types::take_cache_cost_scans();
    let _ = types::take_top2_scans();
    for step in 0..steps {
        let Some(moved) = ts.fill_paragraphs_in_place(pl, std::time::Duration::ZERO, (0.0, 200.0), f32::INFINITY) else {
            panic!("{label} step {step}: expected waiting paragraphs");
        };
        assert!(!moved, "{label} step {step}: fill must not move heights");
        assert_eq!(types::take_cache_cost_scans(), 0, "{label} step {step}: unexpected cache_cost_parts scan");
        assert_eq!(types::take_top2_scans(), 0, "{label} step {step}: unexpected Top2Width::scan_paragraphs scan");
        assert_eq!(pl.cache_cost_fast(), pl.cache_cost_parts_uncounted().0, "{label} step {step}: cache_cost parity");
        assert_eq!(types::take_cache_cost_scans(), 0, "{label} step {step}: cache_cost_fast must stay O(1)");
    }
    assert!(pl.waiting(), "{label}: expected waiting paragraphs after {steps} zero-budget fills");
}

#[test]
fn blank_separated_and_trailing_newline_fills_avoid_full_scans() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(600.0);

    // (a) `\n\n`-separated unique lines.
    {
        let (doc, ranges) = build_double_newline_doc(160);
        let samples = [0, ranges[0].1, ranges[1].0, ranges[40].0 + 4, ranges[120].1, ranges[159].1];
        let spec = editor_input(&doc, &[], style);
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(mut pl) = ts.layout_text(&spec, true, scale, max_w, Alignment::Start, None) else {
            panic!("double-newline: expected ParagraphLayout");
        };
        assert!(pl.waiting(), "double-newline: expected deferred waiting paragraphs");
        assert!(pl.paragraphs.iter().any(|p| p.is_shaped() && p.is_blank()), "double-newline: expected shaped blank separators");
        assert_zero_scan_fills(&mut ts, &mut pl, 128, "double-newline");
        let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!pl.waiting(), "double-newline: drain must complete");
        let cold = cold_drained(&spec, true, scale, max_w, Alignment::Start);
        assert_eq!(pl.cache_cost(), cold.cache_cost(), "double-newline: drained cache_cost parity");
        assert_full_parity(&pl, &cold, &samples, "double-newline");
    }

    // (b) Single-`\n` log with a trailing `\n`.
    {
        let (mut doc, ranges) = build_doc(180, |i| match i {
            0 => "header alpha beta gamma delta epsilon zeta eta theta".to_string(),
            1 => "subhead alpha beta gamma delta epsilon zeta".to_string(),
            _ => format!("log {i:04} event payload"),
        });
        doc.push('\n');
        let samples = [0, ranges[1].0, ranges[50].0 + 3, ranges[140].1, doc.len()];
        let spec = editor_input(&doc, &[], style);
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(mut pl) = ts.layout_text(&spec, true, scale, max_w, Alignment::Start, None) else {
            panic!("trailing-newline: expected ParagraphLayout");
        };
        assert!(pl.waiting(), "trailing-newline: expected deferred waiting paragraphs");
        assert!(pl.paragraphs.last().is_some_and(|p| p.is_shaped() && p.is_blank()), "trailing-newline: expected trailing shaped blank");
        assert_zero_scan_fills(&mut ts, &mut pl, 128, "trailing-newline");
        let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!pl.waiting(), "trailing-newline: drain must complete");
        let cold = cold_drained(&spec, true, scale, max_w, Alignment::Start);
        assert_eq!(pl.cache_cost(), cold.cache_cost(), "trailing-newline: drained cache_cost parity");
        assert_full_parity(&pl, &cold, &samples, "trailing-newline");
    }
}

#[test]
fn post_splice_blank_separator_edits_and_unseeded_self_heal_avoid_fill_scans() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 1.0;
    let max_w = Some(600.0);

    // (c) Post-splice edits inserting and removing blank separators (both borrowed and owned prev).
    for use_owned in [false, true] {
        let mode = if use_owned { "owned" } else { "borrowed" };

        // Insert a blank separator inside the eager head.
        {
            let (doc0, ranges0) = build_doc(180, |i| match i {
                0 => "header alpha beta gamma delta epsilon zeta eta theta".to_string(),
                1 => "subhead alpha beta gamma delta epsilon zeta".to_string(),
                2 => "intro line".to_string(),
                3 => "anchor line".to_string(),
                _ => format!("row {i:04} payload"),
            });
            let mut doc1 = doc0.clone();
            doc1.insert(ranges0[2].1, '\n');
            let samples1 = [0, ranges0[2].1, ranges0[2].1 + 1, ranges0[50].0 + 1, doc1.len()];
            let spec0 = editor_input(&doc0, &[], style);
            let spec1 = editor_input(&doc1, &[], style);
            let mut ts = local_text_system();
            let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec0, true, scale, max_w, Alignment::Start, None) else {
                panic!("{mode}/splice-insert: expected initial ParagraphLayout");
            };
            assert!(pl0.waiting());
            let mut pl1 = relayout(&mut ts, &spec1, true, scale, max_w, Alignment::Start, pl0, use_owned, "splice-insert");
            assert!(pl1.waiting(), "{mode}/splice-insert: must stay waiting after splice");
            assert!(pl1.paragraphs.get(3).is_some_and(|p| p.is_shaped() && p.is_blank()), "{mode}/splice-insert: expected inserted blank");
            assert_zero_scan_fills(&mut ts, &mut pl1, 128, &format!("{mode}/splice-insert"));
            let _ = ts.fill_paragraphs_in_place(&mut pl1, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
            assert!(!pl1.waiting());
            let cold1 = cold_drained(&spec1, true, scale, max_w, Alignment::Start);
            assert_eq!(pl1.cache_cost(), cold1.cache_cost(), "{mode}/splice-insert: drained cache_cost parity");
            assert_full_parity(&pl1, &cold1, &samples1, &format!("{mode}/splice-insert"));
        }

        // Remove a blank separator inside the eager head.
        {
            let mut doc0 = String::from("header alpha beta gamma delta epsilon zeta eta theta\nsubhead alpha beta gamma delta epsilon zeta\n\nintro line");
            let remove_pos = doc0.find("\n\nintro line").expect("blank before intro");
            let intro_end = doc0.len();
            for i in 0..160usize {
                use std::fmt::Write as _;
                write!(doc0, "\n\nentry {i:04} unique payload").ok();
            }
            let mut doc1 = doc0.clone();
            doc1.replace_range(remove_pos..intro_end, "\nintro line!");
            let samples1 = [0, remove_pos, remove_pos + 1, doc1.len() / 2, doc1.len()];
            let spec0 = editor_input(&doc0, &[], style);
            let spec1 = editor_input(&doc1, &[], style);
            let mut ts = local_text_system();
            let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec0, true, scale, max_w, Alignment::Start, None) else {
                panic!("{mode}/splice-remove: expected initial ParagraphLayout");
            };
            assert!(pl0.waiting());
            let mut pl1 = relayout(&mut ts, &spec1, true, scale, max_w, Alignment::Start, pl0, use_owned, "splice-remove");
            assert!(pl1.waiting(), "{mode}/splice-remove: must stay waiting after splice");
            assert_zero_scan_fills(&mut ts, &mut pl1, 128, &format!("{mode}/splice-remove"));
            let _ = ts.fill_paragraphs_in_place(&mut pl1, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
            assert!(!pl1.waiting());
            let cold1 = cold_drained(&spec1, true, scale, max_w, Alignment::Start);
            assert_eq!(pl1.cache_cost(), cold1.cache_cost(), "{mode}/splice-remove: drained cache_cost parity");
            assert_full_parity(&pl1, &cold1, &samples1, &format!("{mode}/splice-remove"));
        }
    }

    // (d) Unseeded `Lazy::cost_stats` self-heals on fill #1 across both in-place and shared fills.
    let (doc_dn, ranges_dn) = build_double_newline_doc(160);
    let samples_dn = [0, ranges_dn[0].1, ranges_dn[40].0 + 4, ranges_dn[159].1];
    let spec_dn = editor_input(&doc_dn, &[], style);
    let cold_dn = cold_drained(&spec_dn, true, scale, max_w, Alignment::Start);
    for use_in_place in [true, false] {
        let mode = if use_in_place { "self-heal-inplace" } else { "self-heal-shared" };
        let mut ts = local_text_system();
        let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec_dn, true, scale, max_w, Alignment::Start, None) else {
            panic!("{mode}: expected ParagraphLayout");
        };
        let mut pl = pl0.with_span_proof(pl0.disjoint_spans, pl0.span_proof);
        if let Some(lz) = pl.lazy.as_mut() {
            Rc::make_mut(lz).cost_stats.0 = types::ParagraphLayoutId::next();
        }
        let mut pl = Rc::new(pl);
        assert!(pl.waiting(), "{mode}: expected waiting paragraphs");
        let _ = types::take_cache_cost_scans();
        let _ = types::take_top2_scans();
        for step in 0..128usize {
            if use_in_place {
                let Some(moved) = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::ZERO, (0.0, 200.0), f32::INFINITY) else {
                    panic!("{mode} step {step}: expected in-place fill");
                };
                assert!(!moved, "{mode} step {step}: fill must not move heights");
            } else {
                let Some((next, moved)) = ts.fill_paragraphs(&pl, std::time::Duration::ZERO, (0.0, 200.0), f32::INFINITY) else {
                    panic!("{mode} step {step}: expected shared fill");
                };
                assert!(!moved, "{mode} step {step}: fill must not move heights");
                pl = next;
            }
            let want_cost_scans = usize::from(step == 0);
            assert_eq!(types::take_cache_cost_scans(), want_cost_scans, "{mode} step {step}: cache_cost_parts scans");
            assert_eq!(types::take_top2_scans(), 0, "{mode} step {step}: Top2Width::scan_paragraphs scans");
            assert_eq!(pl.cache_cost_fast(), pl.cache_cost_parts_uncounted().0, "{mode} step {step}: cache_cost parity");
            assert_eq!(types::take_cache_cost_scans(), 0, "{mode} step {step}: cache_cost_fast must stay O(1)");
        }
        assert!(pl.waiting(), "{mode}: expected waiting paragraphs after 128 fills");
        let _ = ts.fill_paragraphs_in_place(&mut pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!pl.waiting(), "{mode}: drain must complete");
        assert_eq!(pl.cache_cost(), cold_dn.cache_cost(), "{mode}: drained cache_cost parity");
        assert_full_parity(&pl, &cold_dn, &samples_dn, mode);
    }
}

#[test]
fn fractional_scale_rebreak_reuses_fitting_run_after_wrapping_header() {
    let style = TextStyle::new(14.0, 400.0).lh(17.5);
    let (doc, ranges) = build_doc(160, |i| {
        if i == 0 {
            "header line wide enough to wrap cleanly when narrowed past three hundred logical points ok".to_string()
        } else {
            format!("row {i:03} ok")
        }
    });
    let samples = [0, ranges[0].0 + 20, ranges[10].0, ranges[80].0 + 4, ranges[159].1];
    let spec = editor_input(&doc, &[], style);

    for scale in [1.25_f32, 1.333] {
        for use_owned in [false, true] {
            let label = format!("scale={scale}/owned={use_owned}");
            let (wide_w, narrow_w) = (1000.0 * scale, 300.0 * scale);
            let mut ts = local_text_system();
            let TextLayout::Paragraphs(pl0) = ts.layout_text(&spec, true, scale, Some(wide_w), Alignment::Start, None) else {
                panic!("{label}: expected initial ParagraphLayout");
            };
            assert!(pl0.waiting(), "{label}: expected waiting run");
            let orig_lines = pl0.total_visual_lines();
            let _ = layout::take_rebreak_run_rescans();
            let pl1 = relayout(&mut ts, &spec, true, scale, Some(narrow_w), Alignment::Start, pl0, use_owned, &label);
            assert_eq!(layout::take_rebreak_run_rescans(), 0, "{label}: fitting fractional-height waiting run must not rescan");
            assert!(pl1.waiting(), "{label}: waiting run must remain deferred");
            assert!(pl1.total_visual_lines() > orig_lines, "{label}: eager header line must wrap");

            let mut cold_ts = local_text_system();
            let TextLayout::Paragraphs(cold_pre) = cold_ts.layout_text(&spec, true, scale, Some(narrow_w), Alignment::Start, None) else {
                panic!("{label}: expected cold pre-fill ParagraphLayout");
            };
            assert_prefill_parity(&pl1, &cold_pre, &label);
            assert_full_parity(&drain_isolated(&pl1), &cold_drained(&spec, true, scale, Some(narrow_w), Alignment::Start), &samples, &label);
        }
    }
}
