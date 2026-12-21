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
