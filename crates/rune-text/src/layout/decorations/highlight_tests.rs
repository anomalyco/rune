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
            PositionedLayoutItem::GlyphRun(gr) if gr.run().text_range().contains(&dot_byte) => {
                Some((gr.offset(), gr.offset() + gr.advance()))
            }
            _ => None,
        })
        .expect("trailing '.' run on line 1");
    let (true_x0, true_x1) = line1
        .items()
        .find_map(|it| match it {
            PositionedLayoutItem::GlyphRun(gr) => {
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
            PositionedLayoutItem::GlyphRun(gr) => {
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
            PositionedLayoutItem::GlyphRun(gr) if gr.run().text_range() == (a..b) => {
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