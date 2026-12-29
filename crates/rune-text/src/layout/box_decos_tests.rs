use super::*;
use crate::layout::rich::TextInput;
use crate::Alignment;

const KEY_BG: Color = Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 };
const VAL_BG: Color = Color { r: 0.15, g: 0.4, b: 0.75, a: 1.0 };
const RING: Color = Color { r: 0.5, g: 0.7, b: 1.0, a: 1.0 };
const OVER_C: Color = Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 };
const STRIKE_C: Color = Color { r: 0.2, g: 0.8, b: 0.3, a: 1.0 };
const UNDER_C: Color = Color { r: 0.2, g: 0.4, b: 0.95, a: 1.0 };

fn layout_with_boxes(
    ts: &mut TextSystem,
    content: &str,
    span_boxes: &[SpanBoxRun],
    style: TextStyle,
    scale: f32,
    max_width: Option<f32>,
    dir: TextDir,
) -> Rc<BrokenParagraph> {
    let input = TextInput {
        content,
        spans: &[],
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[],
        span_boxes,
        inline_boxes: &[],
        line_widgets: &[],
        no_wrap_ranges: &[], span_styles: &[], element_features: &[], mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS, line_height_mode: crate::LineHeightMode::Relative,
        text_indent: 0.0,
        hanging_indent: crate::HangingIndent::None,
        line_layouts: &[],
        style,
        shape_key: None,
        wrap_anywhere: false,
        pretty: false,
        total_fit: false,
        redacted: false,
        masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
        by_line: false,
        by_paragraph: false,
        dir, language: None,
    };
    ts.layout_for_spec(&input, scale, max_width, Alignment::Start)
}

#[test]
fn span_box_padding_grows_layout_width_and_adjacent_chips_meet_without_overlap() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0;
    let src = "search from:ada now";
    let key_s = src.find("from:").unwrap();
    let key_e = key_s + "from:".len();
    let val_e = key_e + "ada".len();

    let plain = layout_with_boxes(&mut ts, src, &[], style, scale, None, TextDir::Auto);
    let boxes = vec![
        SpanBoxRun {
            start: key_s as u32,
            end: key_e as u32,
            style: SpanBox::new().bg(KEY_BG).pad_x(6.0, 4.0).corners([5.0, 0.0, 0.0, 5.0]),
        },
        SpanBoxRun {
            start: key_e as u32,
            end: val_e as u32,
            style: SpanBox::new()
                .bg(VAL_BG)
                .pad_x(4.0, 6.0)
                .corners([0.0, 5.0, 5.0, 0.0])
                .border(RING, 1.0),
        },
    ];
    let padded = layout_with_boxes(&mut ts, src, &boxes, style, scale, None, TextDir::Auto);

    // Total added horizontal padding = (6 + 4 + 4 + 6) pt = 20 pt = 40 device px at scale 2.
    let grew = padded.full_width() - plain.full_width();
    assert!((grew - 40.0).abs() < 1.5, "expected +40 px width growth, got {grew}");

    // Padded shape key differs from plain; changing only bg/corners keeps the same shape key.
    let base_key = shape_key(src, &[], style, scale, false, &[]);
    let pad_key = mix_span_boxes(base_key, &boxes);
    assert_ne!(pad_key, base_key);
    let recolored = vec![
        SpanBoxRun { style: boxes[0].style.bg(VAL_BG).corners([2.0; 4]), ..boxes[0] },
        boxes[1],
    ];
    assert_eq!(mix_span_boxes(base_key, &recolored), pad_key);

    let mut out = Vec::new();
    span_box_decorations(&padded, &boxes, style.size, scale, [10.0, 20.0], &mut out);
    assert_eq!(out.len(), 2, "adjacent boxes must never merge");
    let (k, v) = (&out[0], &out[1]);
    assert_eq!(k.color, KEY_BG);
    assert_eq!(v.color, VAL_BG);
    assert_eq!(k.corners, Some([10.0, 0.0, 0.0, 10.0]));
    assert_eq!(v.corners, Some([0.0, 10.0, 10.0, 0.0]));
    assert_eq!(k.ring, None);
    assert_eq!(v.ring, Some((RING, 2.0)));
    // Right edge of key box equals left edge of value box pixel-for-pixel, same vertical band.
    assert!((k.rect[0] + k.rect[2] - v.rect[0]).abs() < 0.01, "k={:?} v={:?}", k.rect, v.rect);
    assert_eq!(k.rect[1], v.rect[1], "adjacent chips share top edge");
    assert_eq!(k.rect[3], v.rect[3], "adjacent chips share height");
}

#[test]
fn span_box_zero_pad_covers_exact_subrange_without_changing_shape_key() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let src = "hello world";
    let boxes = vec![SpanBoxRun {
        start: 6,
        end: 11,
        style: SpanBox::new().bg(KEY_BG).corners([3.0, 1.0, 2.0, 4.0]),
    }];
    let base_key = shape_key(src, &[], style, 1.0, false, &[]);
    assert_eq!(mix_span_boxes(base_key, &boxes), base_key, "zero-pad SpanBox adds no shaping key salt");

    let layout = layout_with_boxes(&mut ts, src, &boxes, style, 1.0, None, TextDir::Auto);
    let mut out = Vec::new();
    span_box_decorations(&layout, &boxes, style.size, 1.0, [0.0, 0.0], &mut out);
    assert_eq!(out.len(), 1);
    assert!(out[0].rect[0] > 15.0, "starts at 'world', not 'hello': {:?}", out[0].rect);
    assert!(out[0].rect[2] > 15.0 && out[0].rect[0] + out[0].rect[2] <= layout.full_width() + 1.5);
    assert_eq!(out[0].corners, Some([3.0, 1.0, 2.0, 4.0]));
}

#[test]
fn span_box_wraps_cleanly_slicing_corners_and_sanitizing_bad_numbers() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let src = "prefix alpha beta gamma delta suffix";
    let start = src.find("alpha").unwrap();
    let end = src.find("delta").unwrap() + "delta".len();
    let boxes = vec![SpanBoxRun {
        start: start as u32,
        end: end as u32,
        style: SpanBox::new().bg(KEY_BG).pad(6.0).corners([5.0, 6.0, 7.0, 8.0]),
    }];
    let layout = layout_with_boxes(&mut ts, src, &boxes, style, 1.0, Some(110.0), TextDir::Auto);
    assert!(layout.len() >= 2, "expected wrapped lines, got {}", layout.len());

    let mut out = Vec::new();
    span_box_decorations(&layout, &boxes, style.size, 1.0, [0.0, 0.0], &mut out);
    assert!(out.len() >= 2, "wrapped span box emits one rect per line, got {}", out.len());
    // First line keeps left corners [tl, 0, 0, bl]; last line keeps right corners [0, tr, br, 0].
    let first = out.first().unwrap().corners.unwrap();
    let last = out.last().unwrap().corners.unwrap();
    assert_eq!((first[0], first[1], first[2], first[3]), (5.0, 0.0, 0.0, 8.0));
    assert_eq!((last[0], last[1], last[2], last[3]), (0.0, 6.0, 7.0, 0.0));
    for mid in &out[1..out.len() - 1] {
        assert_eq!(mid.corners, Some([0.0; 4]));
    }

    // Negative / NaN / infinite inputs sanitize to 0 or None cleanly.
    let bad = SpanBox::new()
        .pad(-4.0)
        .pad_x(f32::NAN, f32::INFINITY)
        .corners([-1.0, f32::NAN, f32::INFINITY, 3.0])
        .border(RING, 0.0);
    assert_eq!((bad.pad_left(), bad.pad_right()), (0.0, 0.0));
    assert_eq!(bad.corner_radii(), [0.0, 0.0, 0.0, 3.0]);
    assert_eq!(bad.border_ring(), None);
    let neg_border = SpanBox::new().border(RING, -2.0);
    assert_eq!(neg_border.border_ring(), None);
}

#[test]
fn span_box_rtl_grows_width_and_slices_corners_in_visual_order() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let src = "مرحبا بالعالم الجميل";
    let first_end = "مرحبا".len();
    let boxes = vec![SpanBoxRun {
        start: 0,
        end: first_end as u32,
        style: SpanBox::new().bg(KEY_BG).pad_x(5.0, 7.0).corners([4.0, 6.0, 6.0, 4.0]),
    }];
    let plain = layout_with_boxes(&mut ts, src, &[], style, 1.0, None, TextDir::Fixed(Flow::Rtl));
    let padded = layout_with_boxes(&mut ts, src, &boxes, style, 1.0, None, TextDir::Fixed(Flow::Rtl));
    let grew = padded.full_width() - plain.full_width();
    assert!((grew - 12.0).abs() < 1.5, "RTL span box width grew by {grew}, expected ~12");

    let mut out = Vec::new();
    span_box_decorations(&padded, &boxes, style.size, 1.0, [0.0, 0.0], &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].corners, Some([4.0, 6.0, 6.0, 4.0]));
    assert!(out[0].rect[2] >= 12.0);

    // Wrapped RTL span box: line 0 gets visual-right corners & open left border,
    // middle lines get top+bottom border only, last line gets visual-left corners & open right border.
    let rtl_long = "مرحبا بالعالم الجميل الرائع السعيد";
    let whole = vec![SpanBoxRun {
        start: 0,
        end: rtl_long.len() as u32,
        style: SpanBox::new().bg(KEY_BG).pad(4.0).corners([2.0, 5.0, 6.0, 3.0]).border(RING, 1.0),
    }];
    let rtl_flat = layout_with_boxes(&mut ts, rtl_long, &whole, style, 1.0, None, TextDir::Fixed(Flow::Rtl));
    let wrapped = layout_with_boxes(
        &mut ts,
        rtl_long,
        &whole,
        style,
        1.0,
        Some((rtl_flat.full_width() * 0.45).max(1.0)),
        TextDir::Fixed(Flow::Rtl),
    );
    assert!(wrapped.len() >= 2, "expected wrapped RTL lines, got {}", wrapped.len());
    let mut wout = Vec::new();
    span_box_decorations(&wrapped, &whole, style.size, 1.0, [0.0, 0.0], &mut wout);
    assert!(wout.len() >= 2);
    assert_eq!(wout.first().unwrap().corners, Some([0.0, 5.0, 6.0, 0.0]));
    assert_eq!(wout.first().unwrap().ring_sides, Some([1.0, 1.0, 1.0, 0.0]));
    for mid in &wout[1..wout.len() - 1] {
        assert_eq!(mid.corners, Some([0.0; 4]));
        assert_eq!(mid.ring_sides, Some([1.0, 0.0, 1.0, 0.0]));
    }
    assert_eq!(wout.last().unwrap().corners, Some([2.0, 0.0, 0.0, 3.0]));
    assert_eq!(wout.last().unwrap().ring_sides, Some([1.0, 0.0, 1.0, 1.0]));
}

#[test]
fn span_box_mixed_direction_uses_fragment_range_and_bidi_direction() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let box_style = SpanBox::new().bg(KEY_BG).pad(4.0).corners([2.0, 5.0, 6.0, 3.0]).border(RING, 1.0);

    let wrap_span = |ts: &mut TextSystem, src: &str, start: usize, end: usize, boxes: &[SpanBoxRun], dir: TextDir| {
        let flat = layout_with_boxes(ts, src, boxes, style, 1.0, None, dir);
        let mut w = flat.full_width() - 4.0;
        while w > 20.0 {
            let cand = layout_with_boxes(ts, src, boxes, style, 1.0, Some(w), dir);
            let splits = cand.lines().any(|l| {
                let r = l.text_range();
                r.start <= start && start < r.end && r.end < end
            });
            if cand.len() >= 2 && splits {
                return cand;
            }
            w -= 4.0;
        }
        panic!("expected {start}..{end} in {src:?} to wrap across >= 2 lines");
    };

    // 1. Wrapped RTL SpanBox inside an LTR paragraph:
    //    first fragment is RTL -> keeps visual-right corners & open left border;
    //    last fragment is RTL -> keeps visual-left corners & open right border.
    let ltr_para = "prefix مرحبا بالعالم الجميل الرائع suffix";
    let rtl_start = ltr_para.find("مرحبا").unwrap();
    let rtl_end = ltr_para.find("الرائع").unwrap() + "الرائع".len();
    let rtl_in_ltr = [SpanBoxRun { start: rtl_start as u32, end: rtl_end as u32, style: box_style }];
    let wrapped_rtl = wrap_span(&mut ts, ltr_para, rtl_start, rtl_end, &rtl_in_ltr, TextDir::Fixed(Flow::Ltr));
    assert!(!wrapped_rtl.is_rtl(), "outer paragraph must stay LTR");
    let mut out = Vec::new();
    span_box_decorations(&wrapped_rtl, &rtl_in_ltr, style.size, 1.0, [0.0, 0.0], &mut out);
    assert!(out.len() >= 2, "expected >= 2 RTL fragments in LTR paragraph, got {}", out.len());
    assert_eq!(out.first().unwrap().corners, Some([0.0, 5.0, 6.0, 0.0]));
    assert_eq!(out.first().unwrap().ring_sides, Some([1.0, 1.0, 1.0, 0.0]));
    for mid in &out[1..out.len() - 1] {
        assert_eq!(mid.corners, Some([0.0; 4]));
        assert_eq!(mid.ring_sides, Some([1.0, 0.0, 1.0, 0.0]));
    }
    assert_eq!(out.last().unwrap().corners, Some([2.0, 0.0, 0.0, 3.0]));
    assert_eq!(out.last().unwrap().ring_sides, Some([1.0, 0.0, 1.0, 1.0]));

    // 2. Wrapped LTR SpanBox inside an RTL paragraph:
    //    first fragment is LTR -> keeps visual-left corners & open right border;
    //    last fragment is LTR -> keeps visual-right corners & open left border.
    let rtl_para = "مرحبا alpha beta gamma delta العالم";
    let ltr_start = rtl_para.find("alpha").unwrap();
    let ltr_end = rtl_para.find("delta").unwrap() + "delta".len();
    let ltr_in_rtl = [SpanBoxRun { start: ltr_start as u32, end: ltr_end as u32, style: box_style }];
    let wrapped_ltr = wrap_span(&mut ts, rtl_para, ltr_start, ltr_end, &ltr_in_rtl, TextDir::Fixed(Flow::Rtl));
    assert!(wrapped_ltr.is_rtl(), "outer paragraph must stay RTL");
    let mut out = Vec::new();
    span_box_decorations(&wrapped_ltr, &ltr_in_rtl, style.size, 1.0, [0.0, 0.0], &mut out);
    assert!(out.len() >= 2, "expected >= 2 LTR fragments in RTL paragraph, got {}", out.len());
    assert_eq!(out.first().unwrap().corners, Some([2.0, 0.0, 0.0, 3.0]));
    assert_eq!(out.first().unwrap().ring_sides, Some([1.0, 0.0, 1.0, 1.0]));
    for mid in &out[1..out.len() - 1] {
        assert_eq!(mid.corners, Some([0.0; 4]));
        assert_eq!(mid.ring_sides, Some([1.0, 0.0, 1.0, 0.0]));
    }
    assert_eq!(out.last().unwrap().corners, Some([0.0, 5.0, 6.0, 0.0]));
    assert_eq!(out.last().unwrap().ring_sides, Some([1.0, 1.0, 1.0, 0.0]));

    // 3. Single-line BiDi split (LTR paragraph): one SpanBox spanning LTR + partial RTL splits
    //    into two disjoint visual fragments on the same line.
    let split_src = "alpha مرحبا بالعالم beta";
    let split_end = split_src.find("مرحبا").unwrap() + "مرحبا".len();
    let split_style = SpanBox::new().bg(KEY_BG).corners([2.0, 5.0, 6.0, 3.0]).border(RING, 1.0);
    let split_boxes = [SpanBoxRun { start: 0, end: split_end as u32, style: split_style }];
    let split_layout = layout_with_boxes(&mut ts, split_src, &split_boxes, style, 1.0, None, TextDir::Fixed(Flow::Ltr));
    assert_eq!(split_layout.len(), 1);
    let mut split_out = Vec::new();
    span_box_decorations(&split_layout, &split_boxes, style.size, 1.0, [0.0, 0.0], &mut split_out);
    assert_eq!(split_out.len(), 2, "BiDi reordering splits span into 2 visual fragments on one line");
    assert_eq!(split_out[0].corners, Some([2.0, 0.0, 0.0, 3.0]));
    assert_eq!(split_out[0].ring_sides, Some([1.0, 0.0, 1.0, 1.0]));
    assert_eq!(split_out[1].corners, Some([2.0, 0.0, 0.0, 3.0]));
    assert_eq!(split_out[1].ring_sides, Some([1.0, 0.0, 1.0, 1.0]));
    assert!(split_out[0].rect[0] + split_out[0].rect[2] < split_out[1].rect[0]);

    // 4. Single-line BiDi split (RTL paragraph): mirror case spanning RTL + partial LTR.
    let rtl_split_src = "مرحبا alpha beta العالم";
    let rtl_split_end = rtl_split_src.find("alpha").unwrap() + "alpha".len();
    let rtl_split_boxes = [SpanBoxRun { start: 0, end: rtl_split_end as u32, style: split_style }];
    let rtl_split_layout = layout_with_boxes(&mut ts, rtl_split_src, &rtl_split_boxes, style, 1.0, None, TextDir::Fixed(Flow::Rtl));
    assert_eq!(rtl_split_layout.len(), 1);
    let mut rtl_split_out = Vec::new();
    span_box_decorations(&rtl_split_layout, &rtl_split_boxes, style.size, 1.0, [0.0, 0.0], &mut rtl_split_out);
    assert_eq!(rtl_split_out.len(), 2, "RTL BiDi reordering splits span into 2 visual fragments on one line");
    assert_eq!(rtl_split_out[0].corners, Some([0.0, 5.0, 6.0, 0.0]));
    assert_eq!(rtl_split_out[0].ring_sides, Some([1.0, 1.0, 1.0, 0.0]));
    assert_eq!(rtl_split_out[1].corners, Some([0.0, 5.0, 6.0, 0.0]));
    assert_eq!(rtl_split_out[1].ring_sides, Some([1.0, 1.0, 1.0, 0.0]));
    assert!(rtl_split_out[0].rect[0] + rtl_split_out[0].rect[2] < rtl_split_out[1].rect[0]);
}

#[test]
fn span_box_wrapped_rtl_with_ascii_digits_in_ltr_paragraph_keeps_visual_outer_edges() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let box_style = SpanBox::new().bg(KEY_BG).pad(4.0).corners([2.0, 5.0, 6.0, 3.0]).border(RING, 1.0);

    // Wrapped RTL Arabic span containing embedded LTR ASCII digits inside an LTR paragraph.
    // Both first and last wrapped fragments mix RTL and LTR runs, so open/closed edges must
    // follow the fragment's visual boundary clusters rather than falling back to LTR paragraph dir.
    let src = "prefix مرحبا 123 بالعالم الجميل 456 الرائع suffix";
    let start = src.find("مرحبا").unwrap();
    let end = src.find("الرائع").unwrap() + "الرائع".len();
    let d1 = src.find("123").unwrap();
    let d2 = src.find("456").unwrap();
    let boxes = [SpanBoxRun { start: start as u32, end: end as u32, style: box_style }];

    let flat = layout_with_boxes(&mut ts, src, &boxes, style, 1.0, None, TextDir::Fixed(Flow::Ltr));
    let mut w = flat.full_width() - 4.0;
    let wrapped = loop {
        assert!(w > 20.0, "expected RTL+digits span to wrap with digits on both first and last fragments");
        let cand = layout_with_boxes(&mut ts, src, &boxes, style, 1.0, Some(w), TextDir::Fixed(Flow::Ltr));
        let first_has_d1 = cand.lines().any(|l| {
            let r = l.text_range();
            r.start <= start && d1 + 3 <= r.end && r.end < end
        });
        let last_has_d2 = cand.lines().any(|l| {
            let r = l.text_range();
            start < r.start && r.start <= d2 && end <= r.end
        });
        if cand.len() >= 2 && first_has_d1 && last_has_d2 {
            break cand;
        }
        w -= 4.0;
    };
    assert!(!wrapped.is_rtl(), "outer paragraph must stay LTR");

    // Confirm both the first and last span-bearing lines actually contain mixed LTR + RTL runs.
    let span_lines: Vec<_> = wrapped
        .lines()
        .filter(|l| {
            let r = l.text_range();
            r.start < end && start < r.end
        })
        .collect();
    assert!(span_lines.len() >= 2);
    for line in [span_lines.first().unwrap(), span_lines.last().unwrap()] {
        let mut saw_ltr = false;
        let mut saw_rtl = false;
        for run in line.runs() {
            let r = run.text_range();
            if r.start < end && start < r.end && run.advance() > 0.0 {
                if run.is_rtl() {
                    saw_rtl = true;
                } else {
                    saw_ltr = true;
                }
            }
        }
        assert!(saw_ltr && saw_rtl, "expected mixed LTR+RTL runs inside span on wrapped line {:?}", line.text_range());
    }

    let mut out = Vec::new();
    span_box_decorations(&wrapped, &boxes, style.size, 1.0, [0.0, 0.0], &mut out);
    assert!(out.len() >= 2, "expected >= 2 wrapped fragments, got {}", out.len());
    // First fragment (RTL flow): visual-right corners closed, visual-left border open.
    assert_eq!(out.first().unwrap().corners, Some([0.0, 5.0, 6.0, 0.0]));
    assert_eq!(out.first().unwrap().ring_sides, Some([1.0, 1.0, 1.0, 0.0]));
    for mid in &out[1..out.len() - 1] {
        assert_eq!(mid.corners, Some([0.0; 4]));
        assert_eq!(mid.ring_sides, Some([1.0, 0.0, 1.0, 0.0]));
    }
    // Last fragment (RTL flow): visual-left corners closed, visual-right border open.
    assert_eq!(out.last().unwrap().corners, Some([2.0, 0.0, 0.0, 3.0]));
    assert_eq!(out.last().unwrap().ring_sides, Some([1.0, 0.0, 1.0, 1.0]));
}

#[test]
fn span_box_wrapped_border_omits_broken_vertical_edges_on_two_and_three_lines() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0;
    let ring_px = 1.5 * scale;
    let chip_style = SpanBox::new()
        .bg(KEY_BG)
        .pad(4.0)
        .corners([4.0, 5.0, 6.0, 7.0])
        .border(RING, 1.5);

    // 1. Single-line unbroken box keeps full 4-sided uniform border (ring_sides == None).
    let single_src = "hello token world";
    let s0 = single_src.find("token").unwrap();
    let s1 = s0 + "token".len();
    let single_boxes = [SpanBoxRun { start: s0 as u32, end: s1 as u32, style: chip_style }];
    let single_layout = layout_with_boxes(&mut ts, single_src, &single_boxes, style, scale, None, TextDir::Auto);
    let mut single_out = Vec::new();
    span_box_decorations(&single_layout, &single_boxes, style.size, scale, [0.0, 0.0], &mut single_out);
    assert_eq!(single_out.len(), 1);
    assert_eq!(single_out[0].ring, Some((RING, ring_px)));
    assert_eq!(single_out[0].ring_sides, None, "single-line unbroken box keeps uniform 4-sided border");

    // 2. Two-line wrapped box: first fragment omits right edge, second fragment omits left edge.
    let two_src = "alpha beta gamma delta";
    let two_boxes = [SpanBoxRun { start: 0, end: two_src.len() as u32, style: chip_style }];
    let two_flat = layout_with_boxes(&mut ts, two_src, &two_boxes, style, scale, None, TextDir::Auto);
    let two_layout = layout_with_boxes(
        &mut ts,
        two_src,
        &two_boxes,
        style,
        scale,
        Some(two_flat.full_width() * 0.62),
        TextDir::Auto,
    );
    assert_eq!(two_layout.len(), 2, "expected 2-line wrap, got {}", two_layout.len());
    let mut two_out = Vec::new();
    span_box_decorations(&two_layout, &two_boxes, style.size, scale, [0.0, 0.0], &mut two_out);
    assert_eq!(two_out.len(), 2);
    assert_eq!(two_out[0].ring, Some((RING, ring_px)));
    assert_eq!(two_out[0].ring_sides, Some([ring_px, 0.0, ring_px, ring_px]));
    assert_eq!(two_out[1].ring, Some((RING, ring_px)));
    assert_eq!(two_out[1].ring_sides, Some([ring_px, ring_px, ring_px, 0.0]));

    // 3. Three-line wrapped box: middle fragment omits BOTH vertical edges (top + bottom only).
    let three_src = "alpha beta gamma delta epsilon zeta";
    let three_boxes = [SpanBoxRun { start: 0, end: three_src.len() as u32, style: chip_style }];
    let three_flat = layout_with_boxes(&mut ts, three_src, &three_boxes, style, scale, None, TextDir::Auto);
    let three_layout = layout_with_boxes(
        &mut ts,
        three_src,
        &three_boxes,
        style,
        scale,
        Some(three_flat.full_width() * 0.40),
        TextDir::Auto,
    );
    assert!(three_layout.len() >= 3, "expected >= 3-line wrap, got {}", three_layout.len());
    let mut three_out = Vec::new();
    span_box_decorations(&three_layout, &three_boxes, style.size, scale, [0.0, 0.0], &mut three_out);
    assert!(three_out.len() >= 3);
    assert_eq!(three_out.first().unwrap().ring_sides, Some([ring_px, 0.0, ring_px, ring_px]));
    for mid in &three_out[1..three_out.len() - 1] {
        assert_eq!(mid.ring_sides, Some([ring_px, 0.0, ring_px, 0.0]));
        assert_eq!(mid.corners, Some([0.0; 4]));
    }
    assert_eq!(three_out.last().unwrap().ring_sides, Some([ring_px, ring_px, ring_px, 0.0]));

    // 4. Paragraph-clipped open edges omit the clipped vertical border even on a single-line piece.
    for (open_start, open_end, want_sides) in [
        (false, true, [ring_px, 0.0, ring_px, ring_px]),
        (true, true, [ring_px, 0.0, ring_px, 0.0]),
        (true, false, [ring_px, ring_px, ring_px, 0.0]),
    ] {
        let clipped = [SpanBoxRun {
            start: s0 as u32,
            end: s1 as u32,
            style: chip_style.with_open_edges(open_start, open_end),
        }];
        let mut cout = Vec::new();
        span_box_decorations(&single_layout, &clipped, style.size, scale, [0.0, 0.0], &mut cout);
        assert_eq!(cout.len(), 1);
        assert_eq!(cout[0].ring_sides, Some(want_sides));
    }
}

#[test]
fn span_box_pad_y_and_vpad_control_vertical_bounds_and_default_matches_legacy() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(24.0);
    let src = "inline_chip";
    let base_key = shape_key(src, &[], style, 1.0, false, &[]);

    let default_box = SpanBox::new().bg(KEY_BG);
    assert_eq!((default_box.pad_top(), default_box.pad_bottom()), (1.0, 1.0));
    assert_eq!(default_box, SpanBox::new().bg(KEY_BG).pad_y(1.0, 1.0));
    assert_eq!(default_box, SpanBox::new().bg(KEY_BG).vpad(1.0));

    // Vertical padding does not alter horizontal shaping key.
    let custom = SpanBox::new().bg(KEY_BG).pad_y(3.0, 2.0);
    assert_eq!(
        mix_span_boxes(base_key, &[SpanBoxRun { start: 0, end: src.len() as u32, style: custom }]),
        base_key,
    );

    // Invalid inputs sanitize cleanly to 0.0.
    let bad = SpanBox::new().pad_y(-2.0, f32::NAN);
    assert_eq!((bad.pad_top(), bad.pad_bottom()), (0.0, 0.0));
    let bad_v = SpanBox::new().vpad(f32::INFINITY);
    assert_eq!((bad_v.pad_top(), bad_v.pad_bottom()), (0.0, 0.0));

    for scale in [1.0_f32, 2.0] {
        let layout = layout_with_boxes(&mut ts, src, &[], style, scale, None, TextDir::Auto);
        let emit = |sb: SpanBox| -> [f32; 4] {
            let mut out = Vec::new();
            span_box_decorations(
                &layout,
                &[SpanBoxRun { start: 0, end: src.len() as u32, style: sb }],
                style.size,
                scale,
                [10.0, 20.0],
                &mut out,
            );
            assert_eq!(out.len(), 1);
            out[0].rect
        };
        let def_r = emit(default_box);
        let eq_r = emit(SpanBox::new().bg(KEY_BG).pad_y(1.0, 1.0));
        assert_eq!(def_r, eq_r, "explicit pad_y(1.0, 1.0) matches legacy default at scale {scale}");

        let tall_r = emit(custom);
        assert_eq!(tall_r[0], def_r[0]);
        assert_eq!(tall_r[2], def_r[2]);
        assert!(
            ((def_r[1] - tall_r[1]) - 2.0 * scale).abs() <= 0.01,
            "pad_top=3 grows upward by 2*scale over default 1: def={def_r:?} tall={tall_r:?}",
        );
        let def_bot = def_r[1] + def_r[3];
        let tall_bot = tall_r[1] + tall_r[3];
        assert!(
            ((tall_bot - def_bot) - 1.0 * scale).abs() <= 0.01,
            "pad_bottom=2 grows downward by 1*scale over default 1: def={def_r:?} tall={tall_r:?}",
        );

        let zero_r = emit(SpanBox::new().bg(KEY_BG).vpad(0.0));
        assert!(
            ((zero_r[1] - def_r[1]) - 1.0 * scale).abs() <= 0.01,
            "vpad(0) moves top down by 1*scale: def={def_r:?} zero={zero_r:?}",
        );
        let zero_bot = zero_r[1] + zero_r[3];
        assert!(
            ((def_bot - zero_bot) - 1.0 * scale).abs() <= 0.01,
            "vpad(0) moves bottom up by 1*scale: def={def_r:?} zero={zero_r:?}",
        );
    }
}

#[test]
fn overline_sits_above_strike_and_underline_splits_on_wrap_and_follows_font_size() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(22.0);
    let scale = 2.0;
    let origin = [10.0, 20.0];
    let src = "OVER plain\nwrap this overlined text across lines";
    let spans = vec![Span::new(0, 4).color(UNDER_C).underline(UNDER_C)];
    let layout = ts.layout_rich(src, &spans, style, scale, Some(180.0));

    let mut under = Vec::new();
    ts.decorations_with_rings(&layout, &spans, &[], SPAN_RADIUS, scale, origin, &mut under);
    let mut strikes = Vec::new();
    ts.strike_decorations(&layout, &spans, &[(0, 4, Some(STRIKE_C))], Color::BLACK, scale, origin, &mut strikes);
    let mut overs = Vec::new();
    ts.overline_decorations(
        &layout,
        &spans,
        &[
            (0, 4, Some(OVER_C)),
            (11, src.len() as u32, None),
            (5, 5, Some(OVER_C)), // empty ignored
            (8, 6, Some(OVER_C)), // inverted ignored
        ],
        Color::BLACK,
        scale,
        origin,
        &mut overs,
    );

    assert!(!under.is_empty());
    assert_eq!(strikes.len(), 1);
    assert!(overs.len() >= 3, "expected 1 segment for OVER + >=2 wrapped segments, got {}", overs.len());
    let over0 = &overs[0];
    let strike0 = &strikes[0];
    let under0 = &under[0];
    assert_eq!(over0.color, OVER_C);
    assert_eq!(over0.radius, 0.0);
    assert_eq!(over0.corners, None);
    assert!(
        over0.rect[1] < strike0.rect[1] && strike0.rect[1] < under0.rect[1],
        "expected overline ({}) < strike ({}) < underline ({})",
        over0.rect[1],
        strike0.rect[1],
        under0.rect[1],
    );
    assert!(over0.rect[3] >= 1.0, "overline thickness must be >= 1 px");
    // Uncolored second range falls back to default_color (Color::BLACK).
    assert_eq!(overs[1].color, Color::BLACK);

    // Mixed font size: larger run puts its overline higher (smaller y) than the smaller run.
    let mixed = "BIG small";
    let m_spans = vec![Span::new(0, 3).size(28.0).color(OVER_C)];
    let m_layout = ts.layout_rich(mixed, &m_spans, style, scale, None);
    let mut m_overs = Vec::new();
    ts.overline_decorations(&m_layout, &m_spans, &[(0, 3, None), (4, 9, None)], Color::BLACK, scale, origin, &mut m_overs);
    assert_eq!(m_overs.len(), 2);
    assert_eq!(m_overs[0].color, OVER_C, "None color inherits covering span color");
    assert_eq!(m_overs[1].color, Color::BLACK, "uncovered range inherits default color");
    assert!(
        m_overs[0].rect[1] < m_overs[1].rect[1],
        "28pt run overline y={} must sit higher than 14pt run y={}",
        m_overs[0].rect[1],
        m_overs[1].rect[1],
    );
}

#[test]
fn double_underline_and_double_strike_emit_crisp_parallel_pairs_across_scales() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(22.0);
    let origin = [10.0, 20.0];
    let src = "TOTAL amount";
    let spans = vec![Span::new(0, 5).color(OVER_C)];

    for scale in [0.75_f32, 1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
        let layout = ts.layout_rich(src, &spans, style, scale, None);
        let line = layout.get(0).expect("line 0");
        let baseline = origin[1] + line.metrics().baseline;
        let fm = line
            .items()
            .find_map(|it| match it {
                PositionedItem::GlyphRun(gr) => Some(gr.run().font_metrics()),
                _ => None,
            })
            .expect("glyph run");

        let mut overs = Vec::new();
        let mut du = Vec::new();
        let mut ds = Vec::new();
        ts.overline_decorations(&layout, &spans, &[(0, 5, Some(OVER_C))], Color::BLACK, scale, origin, &mut overs);
        ts.double_underline_decorations(
            &layout,
            &spans,
            &[
                (0, 5, Some(UNDER_C)),
                (6, src.len() as u32, None),
                (3, 3, Some(UNDER_C)), // empty ignored
                (5, 2, Some(UNDER_C)), // inverted ignored
            ],
            Color::BLACK,
            scale,
            origin,
            &mut du,
        );
        ts.double_strike_decorations(
            &layout,
            &spans,
            &[
                (0, 5, None), // inherits covering span color (OVER_C)
                (6, src.len() as u32, Some(STRIKE_C)),
                (4, 4, Some(STRIKE_C)),
                (7, 3, Some(STRIKE_C)),
            ],
            Color::BLACK,
            scale,
            origin,
            &mut ds,
        );

        assert_eq!(du.len(), 4, "two double-underline ranges => 4 strokes at scale {scale}");
        assert_eq!(ds.len(), 4, "two double-strike ranges => 4 strokes at scale {scale}");

        // Custom color, span-inherited color, and default fallback color.
        assert_eq!((du[0].color, du[1].color), (UNDER_C, UNDER_C));
        assert_eq!((du[2].color, du[3].color), (Color::BLACK, Color::BLACK));
        assert_eq!((ds[0].color, ds[1].color), (OVER_C, OVER_C));
        assert_eq!((ds[2].color, ds[3].color), (STRIKE_C, STRIKE_C));

        for (label, pair) in [("double_underline", &du[0..2]), ("double_strike", &ds[0..2])] {
            let (top, bot) = (&pair[0], &pair[1]);
            assert_eq!(top.rect[0], bot.rect[0], "{label} x0 mismatch at scale {scale}");
            assert_eq!(top.rect[2], bot.rect[2], "{label} width mismatch at scale {scale}");
            assert_eq!(top.rect[3], bot.rect[3], "{label} height mismatch at scale {scale}");
            assert!(top.rect[2] > 0.0, "{label} positive width at scale {scale}");
            assert!(top.rect[3] >= 1.0, "{label} thickness >= 1px at scale {scale}");
            assert_eq!(top.rect[1].fract(), 0.0, "{label} top y crisp integer at scale {scale}");
            assert_eq!(bot.rect[1].fract(), 0.0, "{label} bot y crisp integer at scale {scale}");
            assert_eq!(top.rect[3].fract(), 0.0, "{label} height crisp integer at scale {scale}");
            let gap = bot.rect[1] - (top.rect[1] + top.rect[3]);
            assert!(gap >= 1.0 && gap.fract() == 0.0, "{label} clear gap={gap} >= 1px integer at scale {scale}");
            assert_eq!((top.radius, bot.radius), (0.0, 0.0));
            assert_eq!((top.corners, bot.corners), (None, None));
        }

        // Ordering: overline < double_strike < baseline < double_underline.
        assert!(overs[0].rect[1] < ds[0].rect[1], "overline above double strike at scale {scale}");
        assert!(ds[1].rect[1] < baseline, "double strike above baseline at scale {scale}");
        assert!(
            du[0].rect[1] >= baseline.round() + 1.0,
            "double underline top y={} strictly below baseline={} at scale {scale}",
            du[0].rect[1],
            baseline,
        );

        // Double strike centers on the font's single-strikethrough midpoint (within half-px round).
        let raw_off = if fm.strikethrough_offset != 0.0 { fm.strikethrough_offset } else { fm.ascent * 0.32 };
        let raw_size = if fm.strikethrough_size > 0.0 { fm.strikethrough_size } else { scale };
        let single_center = baseline - raw_off + raw_size * 0.5;
        let double_center = (ds[0].rect[1] + ds[1].rect[1] + ds[1].rect[3]) * 0.5;
        assert!(
            (double_center - single_center).abs() <= 0.51,
            "double strike center {double_center} tracks single strike {single_center} at scale {scale}",
        );
    }

    // Wrapped lines emit a parallel pair per line, and mixed font sizes follow each run's metrics.
    let wrap_src = "double decorated paragraph that wraps onto multiple visual lines";
    let wrap_layout = ts.layout_rich(wrap_src, &[], style, 2.0, Some(160.0));
    let mut wrap_du = Vec::new();
    let mut wrap_ds = Vec::new();
    ts.double_underline_decorations(&wrap_layout, &[], &[(0, wrap_src.len() as u32, Some(UNDER_C))], Color::BLACK, 2.0, origin, &mut wrap_du);
    ts.double_strike_decorations(&wrap_layout, &[], &[(0, wrap_src.len() as u32, Some(STRIKE_C))], Color::BLACK, 2.0, origin, &mut wrap_ds);
    let mut du_rows: Vec<u32> = wrap_du.iter().map(|d| d.rect[1].to_bits()).collect();
    du_rows.sort_unstable();
    du_rows.dedup();
    assert!(du_rows.len() >= 4 && du_rows.len().is_multiple_of(2), "expected >=2 wrapped row pairs, got {}", du_rows.len());
    assert_eq!(du_rows.len(), wrap_ds.len(), "each wrapped line emits 2 double-underline rows matching double-strike");
    assert!(wrap_du.len() >= wrap_ds.len(), "skip-ink may split double-underline rows around descenders");

    let mixed = "BIG small";
    let m_spans = vec![Span::new(0, 3).size(32.0)];
    let m_layout = ts.layout_rich(mixed, &m_spans, style, 2.0, None);
    let mut m_ds = Vec::new();
    let mut m_du = Vec::new();
    ts.double_strike_decorations(&m_layout, &m_spans, &[(0, 3, None), (4, 9, None)], Color::BLACK, 2.0, origin, &mut m_ds);
    ts.double_underline_decorations(&m_layout, &m_spans, &[(0, 3, None), (4, 9, None)], Color::BLACK, 2.0, origin, &mut m_du);
    assert_eq!(m_ds.len(), 4);
    assert_eq!(m_du.len(), 4);
    assert!(m_ds[0].rect[1] < m_ds[2].rect[1], "32pt double strike sits higher than 14pt run");
    assert!(m_du[0].rect[3] >= m_du[2].rect[3], "32pt double underline stroke >= 14pt stroke");
}

#[test]
fn span_box_decorations_linear_visits_and_bit_exact_parity_across_ltr_rtl_and_bidi() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0;
    let origin = [4.0, 8.0];
    let chip_style = SpanBox::new().bg(KEY_BG).border(RING, 1.0).corners([4.0; 4]).pad_x(4.0, 4.0);

    // 1. Long single line with 100 chips: strictly linear RangeBoxCache + SpanBoxLine visits.
    let mut src = String::new();
    let mut runs = Vec::new();
    for i in 0..100 {
        if i > 0 { src.push(' '); }
        let a = src.len() as u32;
        src.push_str("chip");
        let b = src.len() as u32;
        runs.push(SpanBoxRun { start: a, end: b, style: chip_style });
    }
    let layout = layout_with_boxes(&mut ts, &src, &runs, style, scale, None, TextDir::Fixed(Flow::Ltr));
    let _ = crate::layout::cursor::take_range_box_cluster_visits();
    let _ = crate::layout::decorations::take_span_box_run_visits();
    let _ = take_span_box_cluster_visits();
    let mut got = Vec::new();
    span_box_decorations(&layout, &runs, style.size, scale, origin, &mut got);
    let rb_visits = crate::layout::cursor::take_range_box_cluster_visits();
    let sb_run_visits = crate::layout::decorations::take_span_box_run_visits();
    let sb_cl_visits = take_span_box_cluster_visits();
    assert_eq!(got.len(), runs.len());
    assert!(rb_visits <= src.len() * 3, "expected linear range_box cluster visits, got {rb_visits}");
    assert!(sb_cl_visits <= src.len() * 3, "expected linear span_box cluster visits, got {sb_cl_visits}");
    assert!(sb_run_visits <= runs.len() * 12 + 64, "expected linear span_box run visits, got {sb_run_visits}");

    // 2. 0-ULP bit-exact parity of RangeBoxCache & SpanBoxLine vs direct scan across LTR, RTL & mixed bidi.
    let bidi = "from:ada مرحبا بالعالم tag:beta שלום עולם key:gamma";
    let mut bidi_runs = Vec::new();
    for tok in ["from:ada", "مرحبا", "tag:beta", "שלום", "key:gamma"] {
        let a = bidi.find(tok).unwrap() as u32;
        bidi_runs.push(SpanBoxRun { start: a, end: a + tok.len() as u32, style: chip_style });
    }
    for dir in [TextDir::Fixed(Flow::Ltr), TextDir::Fixed(Flow::Rtl)] {
        let bl = layout_with_boxes(&mut ts, bidi, &bidi_runs, style, scale, Some(160.0), dir);
        let mut box_cache = RangeBoxCache::default();
        let mut line_cache: FxHashMap<usize, SpanBoxLine> = FxHashMap::default();
        for (i, sb) in bidi_runs.iter().enumerate() {
            let (a, b) = (sb.start as usize, sb.end as usize);
            let cached_boxes = box_cache.range_boxes(&bl, 0, a, b);
            let direct_boxes = range_boxes(&bl, a, b, false);
            assert_eq!(cached_boxes.len(), direct_boxes.len(), "box count mismatch for {dir:?} chip {i}");
            let lead_id = SPAN_BOX | (i as u64) << 1;
            let trail_id = lead_id | 1;
            for (&(cb, cli), &(db, dli)) in cached_boxes.iter().zip(&direct_boxes) {
                assert_eq!(cli, dli);
                assert_eq!([cb.x0.to_bits(), cb.y0.to_bits(), cb.x1.to_bits(), cb.y1.to_bits()],
                    [db.x0.to_bits(), db.y0.to_bits(), db.x1.to_bits(), db.y1.to_bits()],
                    "RangeBoxCache must be 0-ULP identical for {dir:?} chip {i}");
                let line = bl.get(cli).unwrap();
                let gx = (cb.x0, cb.x1);
                let cs = line_cache.entry(cli).or_insert_with(|| SpanBoxLine::new(&line)).scan((lead_id, trail_id), a..b, gx);
                let ds = scan_span_box_line(&line, (lead_id, trail_id), a..b, gx);
                assert_eq!(cs.lead_box.map(|(x, w)| (x.to_bits(), w.to_bits())), ds.lead_box.map(|(x, w)| (x.to_bits(), w.to_bits())));
                assert_eq!(cs.trail_box.map(|(x, w)| (x.to_bits(), w.to_bits())), ds.trail_box.map(|(x, w)| (x.to_bits(), w.to_bits())));
                let eff = |sc: &FragmentScan| if sc.min_y <= sc.max_y { (sc.min_y, sc.max_y) } else { (sc.any_min_y, sc.any_max_y) };
                let (cy0, cy1) = eff(&cs);
                let (dy0, dy1) = eff(&ds);
                assert_eq!((cy0.to_bits(), cy1.to_bits()), (dy0.to_bits(), dy1.to_bits()));
                assert_eq!((cs.frag_start, cs.frag_end), (ds.frag_start, ds.frag_end));
                assert_eq!(cs.left_cl.map(|(x, _, b0, r, _)| (x.to_bits(), b0, r)), ds.left_cl.map(|(x, _, b0, r, _)| (x.to_bits(), b0, r)));
                assert_eq!(cs.right_cl.map(|(x, _, b0, _)| (x.to_bits(), b0)), ds.right_cl.map(|(x, _, b0, _)| (x.to_bits(), b0)));
            }
        }
    }

    // 3. Zero-padding span boxes + underline brush spans genuinely split one shaped Run into many
    //    GlyphRuns sharing the same `run().index()`: cluster visits must remain O(G) (no O(S * G)).
    let zero_pad_style = SpanBox::new().bg(KEY_BG).border(RING, 1.0).corners([4.0; 4]);
    let zero_pad_runs: Vec<SpanBoxRun> = runs.iter().map(|r| SpanBoxRun { style: zero_pad_style, ..*r }).collect();
    let brush_spans: Vec<Span> = zero_pad_runs
        .iter()
        .enumerate()
        .map(|(i, r)| Span::new(r.start as usize, r.end as usize).weight(style.weight).underline(if i % 2 == 0 { OVER_C } else { UNDER_C }))
        .collect();
    let split_input = TextInput {
        content: &src, spans: &brush_spans, blocks: &[], code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[], span_boxes: &zero_pad_runs, inline_boxes: &[], line_widgets: &[], no_wrap_ranges: &[],
        span_styles: &[], element_features: &[], mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
        line_height_mode: crate::LineHeightMode::Relative, text_indent: 0.0,
        hanging_indent: crate::HangingIndent::None, line_layouts: &[], style, shape_key: None,
        wrap_anywhere: false, pretty: false, total_fit: false, redacted: false, masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
        by_line: false, by_paragraph: false, dir: TextDir::Fixed(Flow::Ltr), language: None,
    };
    let split_layout = ts.layout_for_spec(&split_input, scale, None, Alignment::Start);
    let split_line = split_layout.get(0).expect("single line");
    let mut glyph_run_count = 0usize;
    let mut shared_run_indices = FxHashSet::default();
    for item in split_line.items() {
        if let PositionedItem::GlyphRun(gr) = item {
            glyph_run_count += 1;
            shared_run_indices.insert(gr.run().index());
        }
    }
    assert!(
        glyph_run_count >= 50 && shared_run_indices.len() < glyph_run_count,
        "expected many GlyphRuns sharing an underlying Run, got {glyph_run_count} GlyphRuns across {} Run(s)",
        shared_run_indices.len(),
    );
    let _ = crate::layout::cursor::take_range_box_cluster_visits();
    let _ = crate::layout::decorations::take_span_box_run_visits();
    let _ = take_span_box_cluster_visits();
    let mut split_got = Vec::new();
    span_box_decorations(&split_layout, &zero_pad_runs, style.size, scale, origin, &mut split_got);
    let split_cl = take_span_box_cluster_visits();
    let split_runs = crate::layout::decorations::take_span_box_run_visits();
    assert_eq!(split_got.len(), zero_pad_runs.len());
    assert!(split_cl <= src.len() * 3, "split GlyphRuns must not duplicate cluster indexing, got {split_cl}");
    assert!(split_runs <= zero_pad_runs.len() * 12 + 64, "split GlyphRuns must stay linear, got {split_runs}");
}

fn pair_bits(v: Option<(f32, f32)>) -> Option<(u32, u32)> { v.map(|(x, w)| (x.to_bits(), w.to_bits())) }

fn empty_span_box_line(scan_gen: u32) -> SpanBoxLine {
    SpanBoxLine {
        inline_boxes: SpanBoxInlineBoxes::from_entries(SmallVec::new()), shaped_runs: Vec::new(), clusters: Vec::new(),
        scan_gen, zero_adv_runs: Vec::new(), glyph_runs: IntervalIndex::new(Vec::new(), true, |a: &SpanBoxGlyphRun, b: &SpanBoxGlyphRun| a.x0.total_cmp(&b.x0), f32::NEG_INFINITY, f32::max),
    }
}

#[test]
fn span_box_inline_boxes_smallvec_threshold_and_last_write_wins() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<SpanBoxShapedRun>(), 40);
    #[cfg(target_pointer_width = "32")]
    assert_eq!(std::mem::size_of::<SpanBoxShapedRun>(), 32);
    for count in [0usize, 1, 4, 5, 16, 17, 20, 40] {
        let (mut entries, mut expected): (SmallVec<(u64, f32, f32), 4>, FxHashMap<u64, (f32, f32)>) = (SmallVec::new(), FxHashMap::default());
        for i in 0..count {
            let key = if i + 1 == count && count > 1 { 0 } else if i == 2 { u64::MAX } else { ((count - i) as u64) * 3 };
            let (x, w) = (i as f32 + 0.25, i as f32 * 2.0 + 1.0);
            entries.push((key, x, w)); expected.insert(key, (x, w));
        }
        let boxes = SpanBoxInlineBoxes::from_entries(entries);
        assert_eq!(boxes.0.spilled(), count > 4, "count={count}");
        for (&k, &v) in &expected { assert_eq!(pair_bits(boxes.get(k)), pair_bits(Some(v)), "count={count} key={k}"); }
        assert!(boxes.get(1).is_none() && boxes.get(u64::MAX - 1).is_none(), "count={count}");
    }
    // Duplicate-key last-write-wins across inline (4), unsorted spill (5), and sorted spill (17, 20, 40).
    for extra in [0u64, 1, 13, 16, 36] {
        let mut entries: SmallVec<(u64, f32, f32), 4> = SmallVec::new();
        entries.extend_from_slice(&[(90, 1.0, 2.0), (10, 3.0, 4.0)]);
        for k in 0..extra { entries.push((200 + (extra - k), k as f32, 5.0)); }
        entries.extend_from_slice(&[(90, 7.5, 8.5), (10, 11.25, 12.75)]);
        let boxes = SpanBoxInlineBoxes::from_entries(entries);
        assert_eq!((pair_bits(boxes.get(90)), pair_bits(boxes.get(10))), (pair_bits(Some((7.5, 8.5))), pair_bits(Some((11.25, 12.75)))));
        assert!(boxes.get(0).is_none() && boxes.get(50).is_none() && boxes.get(u64::MAX).is_none());
    }
}

#[test]
fn span_box_flat_clusters_bidi_ranges_and_seen_gen_wraparound() {
    let (mut ts, style, chip) = (TextSystem::default(), TextStyle::new(14.0, 400.0).lh(20.0), SpanBox::new().bg(KEY_BG).border(RING, 1.0).pad_x(4.0, 4.0));
    let src = "alpha مرحبا beta שלום gamma";
    let runs: Vec<_> = ["alpha", "مرحبا", "beta", "שלום", "gamma"].into_iter().map(|t| {
        let a = src.find(t).unwrap() as u32;
        SpanBoxRun { start: a, end: a + t.len() as u32, style: chip }
    }).collect();
    for dir in [TextDir::Fixed(Flow::Ltr), TextDir::Fixed(Flow::Rtl)] {
        let layout = layout_with_boxes(&mut ts, src, &runs, style, 2.0, None, dir);
        let line = layout.get(0).unwrap();
        let ib_cnt = line.items().filter(|it| matches!(it, PositionedItem::InlineBox(ib) if ib.id & SPAN_BOX != 0)).count();
        let (sbl, mut cur) = (SpanBoxLine::new(&line), 0u32);
        assert_eq!((sbl.inline_boxes.0.len(), sbl.inline_boxes.0.spilled()), (ib_cnt, ib_cnt > 4));
        assert!(sbl.shaped_runs.len() >= 2, "{dir:?} expected multiple shaped runs");
        for sr in &sbl.shaped_runs {
            assert!(sr.seen_gen == 0 && sr.cluster_range.start == cur && cur <= sr.cluster_range.end);
            cur = sr.cluster_range.end;
            let (mut prev_s, mut pmax) = (0usize, 0usize);
            for cl in &sbl.clusters[sr.cluster_range.start as usize..sr.cluster_range.end as usize] {
                assert!(cl.start >= prev_s && cl.max_end == pmax.max(cl.end));
                (prev_s, pmax) = (cl.start, pmax.max(cl.end));
            }
        }
        assert_eq!(cur as usize, sbl.clusters.len());
    }
    let mut ibs: SmallVec<(u64, f32, f32), 4> = SmallVec::new();
    ibs.extend_from_slice(&[(SPAN_BOX, 0.0, 4.0), (SPAN_BOX | 1, 46.0, 4.0)]);
    let gr = |x0, x1, start, end, run_slot| (SpanBoxGlyphRun { start, end, x0, x1, ry0: 0.0, ry1: 10.0, run_slot }, x1);
    let cl = |start, end, cx, adv, order| SpanBoxCluster { start, end, max_end: end, cx, adv, order, is_ws: false };
    let sr = |start, end, cluster_range, rtl| SpanBoxShapedRun { start, end, any_ry0: 0.0, any_ry1: 10.0, cluster_range, seen_gen: 1, rtl };
    let mut sbl = SpanBoxLine {
        inline_boxes: SpanBoxInlineBoxes::from_entries(ibs), scan_gen: u32::MAX, zero_adv_runs: Vec::new(),
        shaped_runs: vec![sr(0, 5, 0..2, false), sr(6, 9, 2..3, true)],
        clusters: vec![cl(0, 3, 4.0, 20.0, 0), cl(3, 5, 24.0, 22.0, 1), cl(6, 9, 60.0, 18.0, 2)],
        glyph_runs: IntervalIndex::new(vec![gr(4.0, 24.0, 0, 5, 0), gr(24.0, 46.0, 0, 5, 0), gr(60.0, 78.0, 6, 9, 1)], true, |a: &SpanBoxGlyphRun, b: &SpanBoxGlyphRun| a.x0.total_cmp(&b.x0), f32::NEG_INFINITY, f32::max),
    };
    let _ = take_span_box_cluster_visits();
    let s1 = sbl.scan((SPAN_BOX, SPAN_BOX | 1), 0..5, (4.0, 46.0));
    assert_eq!((sbl.scan_gen, sbl.shaped_runs[0].seen_gen, sbl.shaped_runs[1].seen_gen, take_span_box_cluster_visits()), (1, 1, 0, 2));
    assert_eq!((s1.frag_start, s1.frag_end, pair_bits(s1.lead_box), pair_bits(s1.trail_box)), (0, 5, pair_bits(Some((0.0, 4.0))), pair_bits(Some((46.0, 4.0)))));
    let s2 = sbl.scan((SPAN_BOX, SPAN_BOX | 1), 6..9, (60.0, 78.0));
    assert_eq!((sbl.scan_gen, sbl.shaped_runs[1].seen_gen, s2.frag_start, s2.frag_end), (2, 2, 6, 9));
}

#[test]
fn span_box_line_cache_dense_sparse_and_window_parity() {
    let (mut dense, mut builds, empty_at, rev_hi) = (SpanBoxLineCache::new(1000..1020), 0usize, 5usize, 10usize);
    assert!(matches!(&dense, SpanBoxLineCache::Dense { min_line: 1000, span: 20, slots } if slots.is_empty()));
    assert_eq!(dense.get_or_insert_with(1005, || { builds += 1; empty_span_box_line(77) }).scan_gen, 77);
    assert_eq!(dense.get_or_insert_with(1005, || { builds += 1; empty_span_box_line(99) }).scan_gen, 77);
    assert!(builds == 1 && matches!(&dense, SpanBoxLineCache::Dense { slots, .. } if slots.len() == 20));
    assert_eq!(dense.get_or_insert_with(1020, || empty_span_box_line(11)).scan_gen, 11);
    assert!(matches!(&dense, SpanBoxLineCache::Sparse(_)));
    assert_eq!(dense.get_or_insert_with(1005, || empty_span_box_line(0)).scan_gen, 77);
    assert!(matches!(SpanBoxLineCache::new(1000..1064), SpanBoxLineCache::Dense { min_line: 1000, span: 64, .. }));
    assert!(matches!(SpanBoxLineCache::new(1000..1065), SpanBoxLineCache::Sparse(_)) && matches!(SpanBoxLineCache::new(empty_at..5), SpanBoxLineCache::Sparse(_)) && matches!(SpanBoxLineCache::new(rev_hi..5), SpanBoxLineCache::Sparse(_)));
    let (mut ts, style, chip, mut src, mut runs) = (TextSystem::default(), TextStyle::new(14.0, 400.0).lh(20.0), SpanBox::new().bg(KEY_BG).border(RING, 1.0).pad_x(4.0, 4.0), String::new(), Vec::new());
    for li in 0..70 {
        if li > 0 { src.push('\n'); }
        let a = src.len() as u32;
        src.push_str("chip");
        if [0, 10, 60, 68, 69].contains(&li) { runs.push(SpanBoxRun { start: a, end: src.len() as u32, style: chip }); }
    }
    let (layout, mut full, mut single) = (layout_with_boxes(&mut ts, &src, &runs, style, 2.0, None, TextDir::Fixed(Flow::Ltr)), Vec::new(), Vec::new());
    span_box_decorations(&layout, &runs, style.size, 2.0, [0.0, 0.0], &mut full);
    assert_eq!((layout.len(), full.len()), (70, 5));
    let key = |d: &PaintedDeco| (d.line_index, d.start_byte, d.end_byte, d.rect.map(f32::to_bits));
    for win in [0..64, 10..70, 5..70, 68..70] {
        let mut got = Vec::new();
        span_box_decorations_in_lines(&layout, win.clone(), &runs, style.size, 2.0, [0.0, 0.0], &mut got);
        let want: Vec<_> = full.iter().filter(|d| win.contains(&(d.line_index as usize))).map(key).collect();
        assert_eq!(got.iter().map(key).collect::<Vec<_>>(), want, "win={win:?}");
    }
    span_box_decorations_in_lines(&layout, 0..1, &runs[..1], style.size, 2.0, [0.0, 0.0], &mut single);
    assert_eq!(single.iter().map(key).collect::<Vec<_>>(), vec![key(&full[0])]);
}
