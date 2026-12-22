use super::*;
use crate::{Direction, RichLayoutOptions, Span, TextStyle};

const BG: Color = Color { r: 0.2, g: 0.4, b: 0.8, a: 0.5 };

/// Wrapped inline code inside an RTL paragraph keeps `CodePad` padding only on its real outer
/// edges (opening pad on line 1, closing pad on line 2) and never expands leftward over a
/// trailing sentence period `.` opposite `CodePad` on line 2.
#[test]
fn wrapped_rtl_inline_code_and_highlight_suppress_pad_on_interior_break_edges() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let pad = 6.0_f32;
    let scale = 1.0_f32;

    // Exact Markdown byte layout for RTL prose followed by `` `dir_rtl = true`. ``:
    // outer LRI wraps [CodePad_open + Code + CodePad_close], followed by trailing `.`.
    let prefix = "مرحبا بالعالم و ";
    let open_pad = "\u{202f}\u{202f}\u{2066}";
    let code = "dir_rtl = true";
    let close_pad = "\u{2069}\u{202f}\u{202f}";
    let text = format!("{prefix}\u{2066}{open_pad}{code}{close_pad}\u{2069}.");

    let open_start = prefix.len() + "\u{2066}".len();
    let code_start = open_start + open_pad.len();
    let code_end = code_start + code.len();
    let close_end = code_end + close_pad.len();
    let dot_byte = text.len() - 1;
    assert_eq!(&text[dot_byte..], ".");

    let spans = [
        Span::new(open_start, code_start).size(12.0),
        Span::new(code_start, code_end).mono().bg(BG, pad),
        Span::new(code_end, close_end).size(12.0),
    ];

    let full = ts.layout_rich_with(&text, &spans, style, scale, None, RichLayoutOptions::new().direction(Direction::Rtl));
    assert!(full.is_rtl(), "Arabic paragraph must resolve RTL");

    // Shrink wrap width until the code span splits across line 0 ("dir_rtl = ") and line 1 ("true").
    let mut wrapped = None;
    let mut w = full.full_width() - 4.0;
    while w > 40.0 {
        let cand = ts.layout_rich_with(&text, &spans, style, scale, Some(w), RichLayoutOptions::new().direction(Direction::Rtl));
        if cand.len() >= 2 {
            let l0 = cand.get(0).unwrap().text_range();
            let l1 = cand.get(1).unwrap().text_range();
            if code_start >= l0.start && code_start < l0.end && code_end > l0.end && code_end <= l1.end {
                wrapped = Some(cand);
                break;
            }
        }
        w -= 4.0;
    }
    let layout = wrapped.expect("code span should wrap across two lines inside RTL paragraph");
    let line0 = layout.get(0).unwrap();
    let line1 = layout.get(1).unwrap();

    // Span background pills: line 0 gets (pad, 0), line 1 gets (0, pad).
    let mut decos = Vec::new();
    ts.decorations(&layout, &spans, scale, [0.0, 0.0], &mut decos);
    assert_eq!(decos.len(), 2, "wrapped code span emits one pill per line: {decos:?}");

    let (dot_x0, dot_x1) = line1
        .items()
        .find_map(|it| match it {
            PositionedItem::GlyphRun(gr) if gr.run().text_range().contains(&dot_byte) => {
                Some((gr.offset(), gr.offset() + gr.advance()))
            }
            _ => None,
        })
        .expect("trailing '.' run on line 1");
    let (true_x0, true_x1) = line1
        .items()
        .find_map(|it| match it {
            PositionedItem::GlyphRun(gr) => {
                let r = gr.run().text_range();
                (r.start >= code_start && r.end <= code_end).then_some((gr.offset(), gr.offset() + gr.advance()))
            }
            _ => None,
        })
        .expect("code run on line 1");
    assert!(dot_x1 <= true_x0 + 0.5, "RTL trailing '.' sits left of 'true': dot=({dot_x0},{dot_x1}) true=({true_x0},{true_x1})");

    let pill1 = decos[1].rect;
    assert!(
        pill1[0] >= dot_x1 - 0.5 && (pill1[0] - true_x0.round()).abs() <= 1.0,
        "line 1 code pill must not expand leftward over '.': pill={pill1:?} dot=({dot_x0},{dot_x1}) true=({true_x0},{true_x1})"
    );
    assert!(
        pill1[0] + pill1[2] >= true_x1 + pad - 1.0,
        "line 1 code pill must preserve right-side CodePad padding: pill={pill1:?} true_x1={true_x1}"
    );

    // Line 0 keeps opening pad on the left and suppresses pad on its wrapped right edge.
    let (part0_x0, part0_x1) = line0
        .items()
        .find_map(|it| match it {
            PositionedItem::GlyphRun(gr) => {
                let r = gr.run().text_range();
                (r.start >= code_start && r.end <= code_end).then_some((gr.offset(), gr.offset() + gr.advance()))
            }
            _ => None,
        })
        .expect("code run on line 0");
    let pill0 = decos[0].rect;
    assert!(
        pill0[0] <= part0_x0 - pad + 1.0,
        "line 0 code pill must preserve left-side opening pad: pill={pill0:?} part0_x0={part0_x0}"
    );
    assert!(
        pill0[0] + pill0[2] <= part0_x1 + 1.0,
        "line 0 code pill must suppress pad on wrapped right edge: pill={pill0:?} part0_x1={part0_x1}"
    );

    // Highlight decorations over the same wrapped code range obey the identical edge-pad rule.
    let mut hl_out = Vec::new();
    let hl = [TextHighlight::new(code_start..code_end, BG).pad(pad).radius(4.0)];
    ts.highlight_decorations(&layout, &hl, text.len(), scale, [0.0, 0.0], &mut hl_out);
    assert_eq!(hl_out.len(), 2, "wrapped highlight emits one box per line");
    assert!(
        hl_out[1].rect[0] >= dot_x1 - 0.5,
        "wrapped RTL highlight must not paint over trailing '.': hl={:?} dot_x1={dot_x1}",
        hl_out[1].rect
    );
    assert!(
        hl_out[1].rect[0] + hl_out[1].rect[2] >= true_x1 + pad - 1.0,
        "wrapped RTL highlight must keep right-side CodePad pad: hl={:?} true_x1={true_x1}",
        hl_out[1].rect
    );
}

#[test]
fn unwrapped_highlight_and_span_keep_symmetric_pad_on_both_sides() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let pad = 4.0_f32;
    let src = "see alpha now";
    let a = src.find("alpha").unwrap();
    let b = a + "alpha".len();
    let spans = [Span::new(a, b).mono().bg(BG, pad)];
    let layout = ts.layout_rich(src, &spans, style, 1.0, None);
    let line = layout.get(0).unwrap();
    let (ax0, ax1) = line
        .items()
        .find_map(|it| match it {
            PositionedItem::GlyphRun(gr) if gr.run().text_range() == (a..b) => {
                Some((gr.offset(), gr.offset() + gr.advance()))
            }
            _ => None,
        })
        .expect("alpha run");

    let mut decos = Vec::new();
    ts.decorations(&layout, &spans, 1.0, [0.0, 0.0], &mut decos);
    assert_eq!(decos.len(), 1);
    assert!((decos[0].rect[0] - (ax0 - pad).round()).abs() <= 0.5);
    assert!(((decos[0].rect[0] + decos[0].rect[2]) - (ax1 + pad).round()).abs() <= 0.5);

    let mut hl_out = Vec::new();
    ts.highlight_decorations(&layout, &[TextHighlight::new(a..b, BG).pad(pad)], src.len(), 1.0, [0.0, 0.0], &mut hl_out);
    assert_eq!(hl_out.len(), 1);
    assert!((hl_out[0].rect[0] - (ax0 - pad)).abs() <= 0.5);
    assert!(((hl_out[0].rect[0] + hl_out[0].rect[2]) - (ax1 + pad)).abs() <= 0.5);
}

#[test]
fn column_highlights_match_linear_scan_across_empty_boundary_and_multi_rect_columns() {
    use std::rc::Rc;
    use crate::{ColumnLayout, PaintedDecoKind, TextColumns};

    type Snap = ([u32; 4], [u32; 4], u32, u32, u32, u32, u32, PaintedDecoKind);
    let snap = |list: &[PaintedDeco]| -> Vec<Snap> {
        list.iter().map(|d| (
            d.rect.map(f32::to_bits),
            [d.color.r, d.color.g, d.color.b, d.color.a].map(f32::to_bits),
            d.radius.to_bits(),
            d.byte,
            d.start_byte,
            d.end_byte,
            d.line_index,
            d.kind,
        )).collect()
    };
    let linear = |cl: &ColumnLayout, highlights: &[TextHighlight], len: usize, scale: f32, origin: [f32; 2], rows: std::ops::Range<f32>| {
        let mut scratch = HighlightScratch {
            lines: (highlights.len() > 1).then(HighlightLineCache::default),
            boxes: (highlights.len() > 1).then(super::super::super::cursor::RangeBoxCache::default),
            rects: Vec::new(),
            intervals: Vec::new(),
            para_lines: None,
        };
        let (mut col_boxes, mut out) = (Vec::new(), Vec::new());
        for h in highlights {
            let (a, b) = ((h.start as usize).min(len), (h.end as usize).min(len));
            if a >= b || (h.bg.a <= 0.0 && h.ring.is_none()) { continue; }
            let (pad, radius, vpad) = (h.pad * scale, h.radius * scale, h.vpad * scale);
            let ring = h.ring.map(|(c, rw)| (c, rw * scale));
            let byte = (b as u32).saturating_sub(1);
            let (a, b) = snap_range_to_clusters(&cl.layout, a, b);
            fill_range_boxes(&cl.layout, 0, (a, b), &mut scratch);
            for (ci, col) in cl.columns.iter().enumerate() {
                if col.height < rows.start || 0.0 > rows.end { continue; }
                col_boxes.clear();
                col_boxes.extend(scratch.rects.iter().copied().filter(|&(_, li)| col.lines.contains(&li)));
                if col_boxes.is_empty() { continue; }
                push_highlight_boxes(
                    &cl.layout, ci, 0, scratch.lines.as_mut(), &col_boxes, a..b,
                    [origin[0] + col.x, origin[1] + col.y_offset], pad, vpad, radius, h.bg, ring, byte, None, &mut out,
                );
            }
        }
        out
    };
    let check = |ts: &TextSystem, cl: &ColumnLayout, hls: &[TextHighlight], len: usize, rows: std::ops::Range<f32>| {
        let mut got = Vec::new();
        ts.highlight_decorations_flow(TextFlow::Columns(cl), hls, len, 1.0, [10.0, 20.0], rows.clone(), &mut got);
        let want = linear(cl, hls, len, 1.0, [10.0, 20.0], rows);
        assert_eq!(snap(&got), snap(&want));
        got.len()
    };

    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let prose = "alpha مرحبا beta gamma سلام delta epsilon zeta eta theta ".repeat(6);
    let cfg = TextColumns::new(3, 16.0);
    let cl_rc = ts.layout_columns(&prose, &[], style, 1.0, Some(300.0), None, cfg, RichLayoutOptions::new());
    let mut cl = Rc::try_unwrap(cl_rc).ok().expect("unique ColumnLayout");
    assert_eq!(cl.columns.len(), 3);
    let c1_start = cl.columns[1].byte_range.start;
    let c1_end = cl.columns[1].byte_range.end;
    let line0_last_end = cl.layout.get(cl.columns[0].lines.end - 1).expect("col 0 last line").text_range().start;
    let line1_first_end = cl.layout.get(cl.columns[1].lines.start).expect("col 1 first line").text_range().end;
    let bidi_mid = prose.find("مرحبا").expect("arabic word") + "مر".len();
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let hls = [
        TextHighlight::new(0..prose.len(), BG).pad(2.0).radius(3.0),
        TextHighlight::new(c1_start..c1_end, BG),
        TextHighlight::new(line0_last_end..line1_first_end, BG),
        TextHighlight::new(0..bidi_mid, BG),
        TextHighlight::new(5..5, BG),
    ];
    assert!(check(&ts, &cl, &hls, prose.len(), all.clone()) >= cl.layout.len());
    assert_eq!(check(&ts, &cl, &hls, prose.len(), -50.0..-1.0), 0);

    // Empty column, height-skipped column, overlapping columns, and non-monotonic column order.
    let mut empty_col = cl.columns[0].clone();
    let mid = cl.columns[1].lines.start;
    empty_col.lines = mid..mid;
    let mut short_col = cl.columns[2].clone();
    short_col.height = 5.0;
    let mut overlap_col = cl.columns[0].clone();
    overlap_col.lines = cl.columns[0].lines.start..cl.columns[1].lines.end;
    let orig = cl.columns.clone();
    cl.columns = vec![orig[0].clone(), empty_col, overlap_col, orig[1].clone(), short_col];
    assert!(check(&ts, &cl, &hls, prose.len(), 10.0..f32::INFINITY) > 0);
    cl.columns = vec![orig[2].clone(), orig[0].clone(), orig[1].clone()];
    assert!(check(&ts, &cl, &hls, prose.len(), all) > 0);
}

#[test]
fn highlight_scratch_reuses_capacity_and_returns_bit_identical_decos() {
    use rune_core::rest_hooks::run_thread_rest_hooks;
    use crate::{Alignment, PaintedDecoKind, TextDir, TextInput, TextLayout};

    #[derive(Debug, PartialEq, Eq)]
    struct FullSnap {
        rect: [u32; 4],
        color: [u32; 4],
        radius: u32,
        ring: Option<([u32; 4], u32)>,
        ring_sides: Option<[u32; 4]>,
        corners: Option<[u32; 4]>,
        pattern: Option<[u32; 5]>,
        byte: u32,
        start_byte: u32,
        end_byte: u32,
        line_index: u32,
        kind: PaintedDecoKind,
    }
    let snap = |list: &[PaintedDeco]| -> Vec<FullSnap> {
        list.iter()
            .map(|d| {
                let PaintedDeco {
                    deco,
                    ring,
                    ring_sides,
                    corners,
                    pattern,
                    byte,
                    start_byte,
                    end_byte,
                    line_index,
                    kind,
                } = d;
                let Deco { rect, color, radius } = *deco;
                FullSnap {
                    rect: rect.map(f32::to_bits),
                    color: [color.r, color.g, color.b, color.a].map(f32::to_bits),
                    radius: radius.to_bits(),
                    ring: ring.map(|(c, w)| ([c.r, c.g, c.b, c.a].map(f32::to_bits), w.to_bits())),
                    ring_sides: ring_sides.map(|s| s.map(f32::to_bits)),
                    corners: corners.map(|c| c.map(f32::to_bits)),
                    pattern: pattern.map(|p| {
                        [p.mode, p.thickness, p.period, p.aux, p.phase].map(f32::to_bits)
                    }),
                    byte: *byte,
                    start_byte: *start_byte,
                    end_byte: *end_byte,
                    line_index: *line_index,
                    kind: *kind,
                }
            })
            .collect()
    };
    let make_para = |ts: &mut TextSystem, src: &str, st: TextStyle, mw: Option<f32>| {
        let mut spec = TextInput::plain(src, &[], st);
        spec.by_paragraph = true;
        spec.by_line = true;
        spec.dir = TextDir::Fixed(Flow::Ltr);
        let mut pl = match ts.layout_text(&spec, true, 1.0, mw, Alignment::Start, None) {
            TextLayout::Paragraphs(pl) => pl,
            _ => panic!("expected ParagraphLayout"),
        };
        if pl.waiting() {
            let done = ts.fill_paragraphs_in_place(
                &mut pl,
                std::time::Duration::MAX,
                (0.0, f32::INFINITY),
                f32::INFINITY,
            );
            assert!(done.is_some());
        }
        pl
    };

    scratch::with_highlight_scratch(false, |_| {});
    run_thread_rest_hooks();
    assert!(scratch::pooled_stats().is_none());

    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let ring_color = Color { r: 0.1, g: 0.2, b: 0.9, a: 1.0 };

    let mut big_src = String::new();
    let mut big_spans = Vec::with_capacity(20);
    for i in 0..20 {
        if i > 0 {
            big_src.push('\n');
        }
        let start = big_src.len();
        big_src.push_str(&format!("line {i:02} alpha beta gamma"));
        big_spans.push((start, big_src.len()));
    }
    let big_layout = ts.layout_rich(&big_src, &[], style, 1.5, None);
    let mut big_hls: Vec<_> = big_spans
        .iter()
        .map(|&(s, _)| {
            TextHighlight::new((s + 5)..(s + 14), BG)
                .pad(1.5)
                .vpad(1.0)
                .radius(2.0)
                .ring(ring_color, 1.0)
        })
        .collect();
    big_hls.push(TextHighlight::new(0..big_src.len(), BG).vpad(0.0));

    let small_src = "one two three\nfour five six\nseven eight nine";
    let small_layout = ts.layout_rich(small_src, &[], style, 1.0, None);
    let small_hls = [
        TextHighlight::new(0..3, BG).pad(2.0).radius(3.0),
        TextHighlight::new(14..18, BG).pad(1.0).ring(ring_color, 0.5),
        TextHighlight::new(28..33, BG),
    ];
    let small_single = [TextHighlight::new(0..3, BG).pad(2.0)];

    let big_para_src =
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu ".repeat(4);
    let small_para_src = "short one two three four five six seven eight nine ten eleven twelve";
    let big_para = make_para(&mut ts, &big_para_src, style, Some(100.0));
    let small_para = make_para(
        &mut ts,
        small_para_src,
        TextStyle::new(14.0, 400.0).lh(30.0),
        Some(100.0),
    );
    let big_para_hls = [
        TextHighlight::new(0..20, BG),
        TextHighlight::new(10..big_para_src.len(), BG),
    ];
    let small_para_hls = [
        TextHighlight::new(0..12, BG),
        TextHighlight::new(6..small_para_src.len(), BG),
    ];

    let mut out = Vec::new();
    run_thread_rest_hooks();
    ts.highlight_decorations(&small_layout, &small_hls, small_src.len(), 1.0, [2.0, 3.0], &mut out);
    let baseline_small = snap(&out);
    assert_eq!(baseline_small.len(), 3);

    out.clear();
    run_thread_rest_hooks();
    ts.highlight_decorations(&small_layout, &small_single, small_src.len(), 1.0, [2.0, 3.0], &mut out);
    let baseline_single = snap(&out);
    assert_eq!(baseline_single.len(), 1);

    out.clear();
    run_thread_rest_hooks();
    ts.highlight_decorations_flow(
        TextFlow::Paragraphs(&small_para),
        &small_para_hls,
        small_para_src.len(),
        1.0,
        [0.0, 0.0],
        0.0..45.0,
        &mut out,
    );
    let baseline_para = snap(&out);
    assert!(!baseline_para.is_empty());

    // Warm the pool with a larger multi-highlight set.
    out.clear();
    run_thread_rest_hooks();
    ts.highlight_decorations(&big_layout, &big_hls, big_src.len(), 1.5, [10.0, 20.0], &mut out);
    let after_big = scratch::pooled_stats().expect("pool retained after multi-highlight call");
    assert_eq!(after_big.lines_len, 0);
    assert!(after_big.lines_cap >= 20);
    assert_eq!(after_big.free_runs_len, 20);
    assert!(after_big.free_runs_cap <= scratch::MAX_FREE_RUN_VECS);
    assert!(after_big.free_runs_max_vec_cap > 0);
    assert!(after_big.free_runs_max_vec_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(after_big.free_runs_total_len, 0);
    assert_eq!(after_big.boxes_lens, [0, 0, 0]);
    assert!(after_big.boxes_caps[0] >= 20);
    assert!(after_big.boxes_caps[1] >= 1);
    assert!(!after_big.boxes_spilled);
    assert_eq!(after_big.rects_len, 0);
    assert!(after_big.rects_cap >= 20);
    assert_eq!(after_big.intervals_len, 0);

    // Repeated smaller multi-highlight calls reuse capacity and produce bit-identical output.
    for _ in 0..3 {
        out.clear();
        ts.highlight_decorations(&small_layout, &small_hls, small_src.len(), 1.0, [2.0, 3.0], &mut out);
        assert_eq!(snap(&out), baseline_small);
        let after_small = scratch::pooled_stats().expect("pool retained across steady calls");
        assert_eq!(after_small.lines_cap, after_big.lines_cap);
        assert_eq!(after_small.boxes_caps[0], after_big.boxes_caps[0]);
        assert_eq!(after_small.rects_cap, after_big.rects_cap);
        assert_eq!(after_small.free_runs_len, after_big.free_runs_len);
    }

    // Single-highlight call stays on the direct scan path while preserving parked caches.
    assert!(scratch::with_highlight_scratch(false, |s| s.lines.is_none() && s.boxes.is_none()));
    out.clear();
    ts.highlight_decorations(&small_layout, &small_single, small_src.len(), 1.0, [2.0, 3.0], &mut out);
    assert_eq!(snap(&out), baseline_single);
    let after_single = scratch::pooled_stats().expect("pool retained after single-highlight call");
    assert_eq!(after_single.lines_cap, after_big.lines_cap);
    assert_eq!(after_single.boxes_caps[0], after_big.boxes_caps[0]);
    assert_eq!(after_single.free_runs_len, after_big.free_runs_len);
    assert!(after_single.intervals_cap > 0);
    assert_eq!(after_single.intervals_len, 0);

    out.clear();
    ts.highlight_decorations(&small_layout, &small_hls, small_src.len(), 1.0, [2.0, 3.0], &mut out);
    assert_eq!(snap(&out), baseline_small);
    let after_again = scratch::pooled_stats().expect("pool retained after interleaved single call");
    assert_eq!(after_again.intervals_cap, after_single.intervals_cap);

    // Interleaved paragraph call with identical `(para_idx, rows)` key must not leak `para_lines`.
    out.clear();
    ts.highlight_decorations_flow(
        TextFlow::Paragraphs(&big_para),
        &big_para_hls,
        big_para_src.len(),
        1.0,
        [0.0, 0.0],
        0.0..45.0,
        &mut out,
    );
    out.clear();
    ts.highlight_decorations_flow(
        TextFlow::Paragraphs(&small_para),
        &small_para_hls,
        small_para_src.len(),
        1.0,
        [0.0, 0.0],
        0.0..45.0,
        &mut out,
    );
    assert_eq!(snap(&out), baseline_para);

    run_thread_rest_hooks();
}

#[test]
fn highlight_scratch_bounds_free_list_and_caps_range_box_cache() {
    use rune_core::rest_hooks::run_thread_rest_hooks;
    use crate::hash_usable_cap;
    use crate::layout::cursor::RangeBoxCache;

    let sample_run = || HighlightRun { start: 0, end: 1, x0: 0.0, x1: 1.0, y0: 0.0, y1: 1.0 };
    let usable64 = hash_usable_cap(scratch::MAX_MAP_ENTRIES);

    scratch::with_highlight_scratch(false, |_| {});
    run_thread_rest_hooks();

    scratch::with_highlight_scratch(true, |s| {
        let lines = s.lines.as_mut().expect("multi scratch provides lines cache");
        lines.free_runs.push(Vec::new());
        lines.free_runs.push(Vec::with_capacity(scratch::MAX_VEC_CAP + 32));
        lines.free_runs.reserve(64);
        lines.lines.insert((0, 0), HighlightLine { index: IntervalIndex { entries: Vec::new(), cursor: 0 }, has_shift: false });
        for i in 1..=5 {
            let mut runs = Vec::with_capacity(scratch::MAX_VEC_CAP + 64);
            runs.push((sample_run(), 1));
            lines.lines.insert((0, i), HighlightLine { index: IntervalIndex { entries: runs, cursor: 0 }, has_shift: false });
        }
        for i in 6..160 {
            let mut runs = Vec::with_capacity(8);
            runs.push((sample_run(), 1));
            lines.lines.insert((0, i), HighlightLine { index: IntervalIndex { entries: runs, cursor: 0 }, has_shift: false });
        }
        assert!(lines.lines.capacity() > usable64);
        s.rects.reserve(scratch::MAX_VEC_CAP + 128);
        s.rects.push((BoundingBox::new(0.0, 0.0, 1.0, 1.0), 0));
        s.intervals.reserve(scratch::MAX_VEC_CAP + 128);
        s.intervals.push((0.0, 1.0, 0.0, 1.0));
    });

    let st = scratch::pooled_stats().expect("pool retained after cap check");
    assert_eq!(st.lines_len, 0);
    assert!(st.lines_cap <= usable64);
    assert_eq!(st.free_runs_len, scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_cap <= scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_max_vec_cap > 0);
    assert!(st.free_runs_max_vec_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.free_runs_total_len, 0);
    assert_eq!(st.rects_len, 0);
    assert!(st.rects_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.intervals_len, 0);
    assert!(st.intervals_cap <= scratch::MAX_VEC_CAP);

    // Zero-capacity run vectors are not parked in the free-list.
    run_thread_rest_hooks();
    scratch::with_highlight_scratch(true, |s| {
        let lines = s.lines.as_mut().expect("multi scratch provides lines cache");
        for i in 0..8 {
            lines.lines.insert((0, i), HighlightLine { index: IntervalIndex { entries: Vec::new(), cursor: 0 }, has_shift: false });
        }
    });
    assert_eq!(scratch::pooled_stats().expect("pool present").free_runs_len, 0);

    // RangeBoxCache::clear_and_cap clears entries, shrinks maps via hash_usable_cap, and drops oversized spilled intervals.
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let long_src = "a b c d e f g h ".repeat(10);
    let long_layout = ts.layout_rich(&long_src, &[], style, 1.0, None);
    let mut cache = RangeBoxCache::default();
    let mut rects = Vec::new();
    for pi in 0..150 {
        cache.range_boxes_into(&long_layout, pi, 0, 1, &mut rects);
    }
    cache.range_boxes_into(&long_layout, 0, 0, 120, &mut rects);
    let (lens, caps, spilled) = cache.stats();
    assert_eq!(lens[0], 150);
    assert!(caps[0] > usable64);
    assert_eq!(lens[1], 150);
    assert!(caps[1] > usable64);
    assert!(spilled);
    assert!(caps[2] > 64);

    cache.clear_and_cap(64);
    let (lens, caps, spilled) = cache.stats();
    assert_eq!(lens, [0, 0, 0]);
    assert!(caps[0] <= usable64);
    assert!(caps[1] <= usable64);
    assert!(!spilled);
    assert!(caps[2] <= 64);

    // Under-cap buffers stay warm across clear_and_cap(64).
    cache.clear_and_cap(0);
    let (_, zero_caps, zero_spilled) = cache.stats();
    assert_eq!(zero_caps[0], 0);
    assert_eq!(zero_caps[1], 0);
    assert!(!zero_spilled);
    for pi in 0..10 {
        cache.range_boxes_into(&long_layout, pi, 0, 1, &mut rects);
    }
    cache.range_boxes_into(&long_layout, 0, 0, 24, &mut rects);
    let (_, warm_caps, warm_spilled) = cache.stats();
    assert!(warm_caps[0] >= 10 && warm_caps[0] <= usable64);
    assert!(warm_caps[1] >= 10 && warm_caps[1] <= usable64);
    assert!(warm_spilled && warm_caps[2] <= 64);
    cache.clear_and_cap(64);
    let (cleared_lens, kept_caps, kept_spilled) = cache.stats();
    assert_eq!(cleared_lens, [0, 0, 0]);
    assert_eq!(kept_caps, warm_caps);
    assert!(kept_spilled);

    run_thread_rest_hooks();
}

#[test]
fn highlight_scratch_reentrancy_uses_fresh_fallback() {
    use rune_core::rest_hooks::run_thread_rest_hooks;

    scratch::with_highlight_scratch(false, |_| {});
    run_thread_rest_hooks();
    scratch::with_highlight_scratch(true, |s| {
        s.rects.reserve(32);
        s.intervals.reserve(32);
    });

    scratch::with_highlight_scratch(true, |outer| {
        assert!(scratch::pooled_stats().is_none());
        outer.rects.push((BoundingBox::new(0.0, 0.0, 2.0, 2.0), 0));
        outer.intervals.push((0.0, 2.0, 0.0, 2.0));
        let outer_ptr = outer.rects.as_ptr();
        let outer_cap = outer.rects.capacity();

        scratch::with_highlight_scratch(true, |inner| {
            assert!(inner.rects.is_empty());
            assert!(inner.intervals.is_empty());
            assert!(inner.lines.as_ref().expect("inner lines").lines.is_empty());
            assert!(inner.boxes.is_some());
            inner.rects.push((BoundingBox::new(1.0, 1.0, 3.0, 3.0), 1));
            inner.rects.push((BoundingBox::new(2.0, 2.0, 4.0, 4.0), 2));
        });

        scratch::with_highlight_scratch(false, |inner_single| {
            assert!(inner_single.lines.is_none());
            assert!(inner_single.boxes.is_none());
            inner_single.intervals.push((3.0, 4.0, 0.0, 1.0));
        });

        assert_eq!(outer.rects.len(), 1);
        assert_eq!(outer.intervals.len(), 1);
        assert_eq!(outer.rects.as_ptr(), outer_ptr);
        assert_eq!(outer.rects.capacity(), outer_cap);
    });

    let st = scratch::pooled_stats().expect("outer scratch restored");
    assert_eq!(st.rects_len, 0);
    assert!(st.rects_cap >= 32);
    assert_eq!(st.intervals_len, 0);
    assert!(st.intervals_cap >= 32);

    run_thread_rest_hooks();
}

#[cfg(panic = "unwind")]
#[test]
fn highlight_scratch_panic_clears_caps_and_returns_slot() {
    use rune_core::rest_hooks::run_thread_rest_hooks;

    scratch::with_highlight_scratch(false, |_| {});
    run_thread_rest_hooks();
    let usable64 = crate::hash_usable_cap(scratch::MAX_MAP_ENTRIES);

    let res = std::panic::catch_unwind(|| {
        scratch::with_highlight_scratch(true, |s| {
            let lines = s.lines.as_mut().expect("multi scratch provides lines cache");
            for i in 0..150 {
                let cap = if i < 5 { scratch::MAX_VEC_CAP + 32 } else { 8 };
                let mut runs = Vec::with_capacity(cap);
                runs.push((HighlightRun { start: 0, end: 1, x0: 0.0, x1: 1.0, y0: 0.0, y1: 1.0 }, 1));
                lines.lines.insert((0, i), HighlightLine { index: IntervalIndex { entries: runs, cursor: 0 }, has_shift: false });
            }
            s.rects.reserve(scratch::MAX_VEC_CAP + 80);
            s.rects.push((BoundingBox::new(0.0, 0.0, 1.0, 1.0), 0));
            s.intervals.reserve(scratch::MAX_VEC_CAP + 80);
            s.intervals.push((0.0, 1.0, 0.0, 1.0));
            s.para_lines = Some(((1, 0, 0), LineWindow::All));
            panic!("simulated highlight panic");
        });
    });
    let err = res.expect_err("closure must panic");
    assert_eq!(err.downcast_ref::<&str>().copied(), Some("simulated highlight panic"));

    let st = scratch::pooled_stats().expect("guard returns scratch on unwind");
    assert_eq!(st.lines_len, 0);
    assert!(st.lines_cap <= usable64);
    assert_eq!(st.free_runs_len, scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_cap <= scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_max_vec_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.free_runs_total_len, 0);
    assert_eq!(st.rects_len, 0);
    assert!(st.rects_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.intervals_len, 0);
    assert!(st.intervals_cap <= scratch::MAX_VEC_CAP);

    scratch::with_highlight_scratch(false, |s| {
        assert!(s.para_lines.is_none());
        assert!(s.rects.is_empty());
        assert!(s.intervals.is_empty());
    });
    run_thread_rest_hooks();
}

#[test]
fn highlight_scratch_trim_and_rest_hooks_release_and_fence_checked_out_guard() {
    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

    scratch::with_highlight_scratch(true, |s| s.rects.reserve(64));
    assert!(scratch::pooled_stats().is_some());

    // Trim hook drops parked slot and bumps generation once.
    let g0 = scratch::rest_gen();
    run_thread_trim_hooks();
    assert!(scratch::pooled_stats().is_none());
    assert_eq!(scratch::rest_gen(), g0.wrapping_add(1));

    // Hook registration survives reset and is not duplicated by repeated calls.
    for _ in 0..8 {
        scratch::with_highlight_scratch(true, |s| s.rects.reserve(64));
    }
    assert!(scratch::pooled_stats().is_some());
    let g1 = scratch::rest_gen();
    run_thread_rest_hooks();
    assert!(scratch::pooled_stats().is_none());
    assert_eq!(scratch::rest_gen(), g1.wrapping_add(1));

    // Trim hook firing while checked out prevents put-back on guard drop.
    scratch::with_highlight_scratch(true, |s| {
        s.rects.reserve(64);
        run_thread_trim_hooks();
    });
    assert!(scratch::pooled_stats().is_none());

    // Rest hook firing while checked out prevents put-back on guard drop.
    scratch::with_highlight_scratch(true, |s| {
        s.rects.reserve(64);
        run_thread_rest_hooks();
    });
    assert!(scratch::pooled_stats().is_none());

    // A stale outer guard cannot overwrite a newer inner scratch created after the hook fired.
    scratch::with_highlight_scratch(true, |outer| {
        outer.rects.reserve(128);
        run_thread_rest_hooks();
        scratch::with_highlight_scratch(true, |inner| {
            inner.rects.reserve(32);
        });
    });
    let st = scratch::pooled_stats().expect("post-hook inner scratch retained");
    assert!(st.rects_cap >= 32 && st.rects_cap < 128);

    run_thread_rest_hooks();
    assert!(scratch::pooled_stats().is_none());
}
