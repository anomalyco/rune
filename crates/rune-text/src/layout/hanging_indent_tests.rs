use parley::layout::Affinity;
use rune_core::tok::Family;

use crate::layout::hash;
use crate::layout::rich::TextInput;
use crate::{
    Alignment, Flow, HangingIndent, Span, TextDir, TextLayout, TextStyle, TextSystem,
    cursor_from_point, cursor_geometry, range_boxes,
};

fn body() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn mono() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(18.0).family(Family::Mono)
}

fn spec<'a>(
    content: &'a str,
    style: TextStyle,
    hanging_indent: HangingIndent,
    dir: TextDir,
) -> TextInput<'a> {
    TextInput {
        hanging_indent,
        dir,
        ..TextInput::plain(content, &[], style)
    }
}

fn line_start_x(line: &parley::Line<'_, crate::Ink>) -> f32 {
    let m = line.metrics();
    m.inline_min_coord + m.offset
}

fn line_right_x(line: &parley::Line<'_, crate::Ink>) -> f32 {
    let m = line.metrics();
    m.inline_min_coord + m.offset + m.advance - m.hanging_advance
}

#[test]
fn points_indents_every_paragraphs_continuation_lines_and_keeps_first_lines_flush() {
    let mut ts = TextSystem::default();
    let logs = "web    | GET /api/v2/deployments/status/healthcheck/very-long-unbroken-segment-to-force-wrap 200 OK\n\
                worker | POST /jobs/enqueue/batch-processing-with-many-words-that-wrap-cleanly-across-lines 201 Created\n\
                db     | OK";

    for scale in [1.0f32, 2.0] {
        let max_w = 240.0 * scale;
        let indent_pt = 64.0;
        let indent_px = (indent_pt * scale).round();

        let mut input = spec(logs, mono(), HangingIndent::Points(indent_pt), TextDir::Fixed(Flow::Ltr));
        input.wrap_anywhere = true;
        let laid = ts.layout_for_spec(&input, scale, Some(max_w), Alignment::Start);

        let worker_byte = logs.find("worker").unwrap();
        let db_byte = logs.find("db").unwrap();

        let para0: Vec<_> = laid.lines().filter(|l| l.text_range().end <= worker_byte).collect();
        let para1: Vec<_> = laid.lines().filter(|l| l.text_range().start >= worker_byte && l.text_range().end <= db_byte).collect();
        let para2: Vec<_> = laid.lines().filter(|l| l.text_range().start >= db_byte).collect();

        assert!(para0.len() >= 2, "web log line must wrap (got {} lines)", para0.len());
        assert!(para1.len() >= 2, "worker log line must wrap (got {} lines)", para1.len());
        assert_eq!(para2.len(), 1, "short db line must stay one line");

        // Paragraph 0: line 0 flush at 0; continuation lines indented by indent_px.
        assert_eq!(line_start_x(&para0[0]), 0.0);
        for (i, line) in para0.iter().enumerate().skip(1) {
            assert!(
                (line_start_x(line) - indent_px).abs() < 0.5,
                "scale={scale} para0 cont line {i} start={} expected={indent_px}",
                line_start_x(line),
            );
            assert!(
                line_right_x(line) <= max_w + 1.0,
                "scale={scale} para0 cont line {i} right={} exceeded max_w={max_w}",
                line_right_x(line),
            );
        }

        // Paragraph 1 (after explicit `\n`): line 0 flush at 0; continuation lines indented by indent_px.
        assert_eq!(line_start_x(&para1[0]), 0.0, "line after explicit newline must start flush at 0");
        for (i, line) in para1.iter().enumerate().skip(1) {
            assert!(
                (line_start_x(line) - indent_px).abs() < 0.5,
                "scale={scale} para1 cont line {i} start={} expected={indent_px}",
                line_start_x(line),
            );
            assert!(
                line_right_x(line) <= max_w + 1.0,
                "scale={scale} para1 cont line {i} right={} exceeded max_w={max_w}",
                line_right_x(line),
            );
        }

        // Short paragraph 2: single line stays flush at 0.
        assert_eq!(line_start_x(&para2[0]), 0.0);
    }
}

#[test]
fn chars_aligns_continuation_lines_under_prefix_for_mono_and_varying_proportional_paragraphs() {
    let mut ts = TextSystem::default();

    // 1. Monospace container log with blank + short + wrapping paragraphs (9-char prefix `"web    | "`).
    let logs = "short\n\n\
                web    | GET /health 200 OK with extra details that definitely wrap onto a second line\n\
                worker | POST /jobs 201 Created with enough payload words to wrap onto a second line";
    let scale = 1.0;
    let max_w = 240.0;
    let mut mono_in = spec(logs, mono(), HangingIndent::chars(9), TextDir::Fixed(Flow::Ltr));
    mono_in.wrap_anywhere = true;
    let laid = ts.layout_for_spec(&mono_in, scale, Some(max_w), Alignment::Start);

    let web_start = logs.find("web").unwrap();
    let get_byte = logs.find("GET").unwrap();
    let worker_start = logs.find("worker").unwrap();
    let post_byte = logs.find("POST").unwrap();

    // Exact x of 'G' in "GET" on line 0 of paragraph "web".
    let get_x = cursor_geometry(
        &parley::editing::Cursor::from_byte_index(&laid, get_byte, Affinity::Downstream),
        &laid,
        1.0,
    ).x0 as f32;
    let post_x = cursor_geometry(
        &parley::editing::Cursor::from_byte_index(&laid, post_byte, Affinity::Downstream),
        &laid,
        1.0,
    ).x0 as f32;
    assert!(get_x > 30.0, "9 mono chars must have positive width: {get_x}");
    assert!((get_x - post_x).abs() < 0.5, "mono 9-char prefix widths should match: {get_x} vs {post_x}");

    let web_lines: Vec<_> = laid.lines().filter(|l| l.text_range().start >= web_start && l.text_range().end <= worker_start).collect();
    let worker_lines: Vec<_> = laid.lines().filter(|l| l.text_range().start >= worker_start).collect();
    assert!(web_lines.len() >= 2 && worker_lines.len() >= 2);
    assert_eq!(line_start_x(&web_lines[0]), 0.0);
    assert!((line_start_x(&web_lines[1]) - get_x).abs() < 0.5, "web cont line={} vs GET x={get_x}", line_start_x(&web_lines[1]));
    assert_eq!(line_start_x(&worker_lines[0]), 0.0);
    assert!((line_start_x(&worker_lines[1]) - post_x).abs() < 0.5, "worker cont line={} vs POST x={post_x}", line_start_x(&worker_lines[1]));

    // 2. Proportional font with TWO paragraphs whose 6-char prefixes have DIFFERENT widths ("iii | " vs "WWW | ").
    let prop = "iii | Narrow prefix paragraph with plenty of words so it wraps onto a continuation line.\n\
                WWW | Wide prefix paragraph with plenty of words so it wraps onto a continuation line.";
    let prop_in = spec(prop, body(), HangingIndent::chars(6), TextDir::Fixed(Flow::Ltr));
    let prop_laid = ts.layout_for_spec(&prop_in, scale, Some(220.0), Alignment::Start);

    let narrow_byte = prop.find("Narrow").unwrap();
    let wide_start = prop.find("WWW").unwrap();
    let wide_byte = prop.find("Wide").unwrap();

    let narrow_x = cursor_geometry(
        &parley::editing::Cursor::from_byte_index(&prop_laid, narrow_byte, Affinity::Downstream),
        &prop_laid,
        1.0,
    ).x0 as f32;
    let wide_x = cursor_geometry(
        &parley::editing::Cursor::from_byte_index(&prop_laid, wide_byte, Affinity::Downstream),
        &prop_laid,
        1.0,
    ).x0 as f32;
    assert!(wide_x > narrow_x + 10.0, "expected WWW prefix ({wide_x}) wider than iii prefix ({narrow_x})");

    let p0: Vec<_> = prop_laid.lines().filter(|l| l.text_range().end <= wide_start).collect();
    let p1: Vec<_> = prop_laid.lines().filter(|l| l.text_range().start >= wide_start).collect();
    assert!(p0.len() >= 2 && p1.len() >= 2);
    assert_eq!(line_start_x(&p0[0]), 0.0);
    assert!((line_start_x(&p0[1]) - narrow_x).abs() < 0.5, "p0 cont={} vs narrow_x={narrow_x}", line_start_x(&p0[1]));
    assert_eq!(line_start_x(&p1[0]), 0.0);
    assert!((line_start_x(&p1[1]) - wide_x).abs() < 0.5, "p1 cont={} vs wide_x={wide_x}", line_start_x(&p1[1]));
}

#[test]
fn chars_respects_rich_spans_in_prefix() {
    let mut ts = TextSystem::default();
    let text = "ALERT | A rich message whose bold larger prefix determines the exact continuation column cleanly.";
    let spans = [Span::new(0, 8).bold().size(20.0)];
    let plain_in = TextInput {
        hanging_indent: HangingIndent::chars(8),
        dir: TextDir::Fixed(Flow::Ltr),
        ..TextInput::plain(text, &[], body())
    };
    let rich_in = TextInput {
        hanging_indent: HangingIndent::chars(8),
        dir: TextDir::Fixed(Flow::Ltr),
        ..TextInput::plain(text, &spans, body())
    };
    let plain_l = ts.layout_for_spec(&plain_in, 1.0, Some(220.0), Alignment::Start);
    let rich_l = ts.layout_for_spec(&rich_in, 1.0, Some(220.0), Alignment::Start);
    assert!(plain_l.len() >= 2 && rich_l.len() >= 2);

    let msg_byte = text.find("A rich").unwrap();
    let rich_msg_x = cursor_geometry(
        &parley::editing::Cursor::from_byte_index(&rich_l, msg_byte, Affinity::Downstream),
        &rich_l,
        1.0,
    ).x0 as f32;
    let rich_cont_x = line_start_x(&rich_l.get(1).unwrap());
    let plain_cont_x = line_start_x(&plain_l.get(1).unwrap());

    assert!(rich_cont_x > plain_cont_x + 8.0, "bold 20pt prefix ({rich_cont_x}) must indent further than plain 14pt ({plain_cont_x})");
    assert!((rich_cont_x - rich_msg_x).abs() < 0.5, "rich cont x={rich_cont_x} must align under msg x={rich_msg_x}");
}

#[test]
fn rtl_mirrors_points_and_chars_hanging_indent_to_right_edge() {
    let mut ts = TextSystem::default();
    let arabic = "مرحبا بالعالم هذه فقرة عربية طويلة نسبيا تلتف عبر عدة أسطر لاختبار المسافة المعلقة\n\
                  سطر عربي ثان طويل أيضا يلتف عبر عدة أسطر ليبدأ السطر الأول من الحافة اليمنى";
    let max_w = 160.0;

    // 1. Points hanging indent in RTL: line 0 of each paragraph ends at max_w, continuation lines end at max_w - 36.
    let pts = ts.layout_for_spec(
        &spec(arabic, body(), HangingIndent::Points(36.0), TextDir::Fixed(Flow::Rtl)),
        1.0,
        Some(max_w),
        Alignment::Start,
    );
    assert!(pts.is_rtl());
    let para2_byte = arabic.find('\n').unwrap() + 1;
    let p0: Vec<_> = pts.lines().filter(|l| l.text_range().end <= para2_byte).collect();
    let p1: Vec<_> = pts.lines().filter(|l| l.text_range().start >= para2_byte).collect();
    assert!(p0.len() >= 2 && p1.len() >= 2);

    let r0 = p0[0].metrics().inline_min_coord + p0[0].metrics().offset + p0[0].metrics().advance;
    let r0_cont = p0[1].metrics().inline_min_coord + p0[1].metrics().offset + p0[1].metrics().advance;
    let r1 = p1[0].metrics().inline_min_coord + p1[0].metrics().offset + p1[0].metrics().advance;
    let r1_cont = p1[1].metrics().inline_min_coord + p1[1].metrics().offset + p1[1].metrics().advance;

    assert!((r0 - max_w).abs() < 1.5, "RTL para0 line0 right={r0} expected={max_w}");
    assert!((r0_cont - (max_w - 36.0)).abs() < 1.5, "RTL para0 cont right={r0_cont} expected={}", max_w - 36.0);
    assert!((r1 - max_w).abs() < 1.5, "RTL para1 line0 right={r1} expected={max_w}");
    assert!((r1_cont - (max_w - 36.0)).abs() < 1.5, "RTL para1 cont right={r1_cont} expected={}", max_w - 36.0);

    // 2. Per-paragraph Chars hanging indent in RTL (two paragraphs with different 6-char prefix widths).
    let rtl_chars = "ا ا ا هذه فقرة عربية طويلة نسبيا تلتف عبر عدة أسطر لاختبار المحاذاة\n\
                     شمسكم هذه فقرة عربية ثانية طويلة أيضا تلتف عبر عدة أسطر لاختبار المحاذاة";
    let chars_l = ts.layout_for_spec(
        &spec(rtl_chars, body(), HangingIndent::chars(6), TextDir::Fixed(Flow::Rtl)),
        1.0,
        Some(max_w),
        Alignment::Start,
    );
    assert!(chars_l.is_rtl());
    let p2_start = rtl_chars.find('\n').unwrap() + 1;
    let cp0: Vec<_> = chars_l.lines().filter(|l| l.text_range().end <= p2_start).collect();
    let cp1: Vec<_> = chars_l.lines().filter(|l| l.text_range().start >= p2_start).collect();
    assert!(cp0.len() >= 2 && cp1.len() >= 2);
    let cr0 = cp0[0].metrics().inline_min_coord + cp0[0].metrics().offset + cp0[0].metrics().advance;
    let cr0_cont = cp0[1].metrics().inline_min_coord + cp0[1].metrics().offset + cp0[1].metrics().advance;
    let cr1 = cp1[0].metrics().inline_min_coord + cp1[0].metrics().offset + cp1[0].metrics().advance;
    let cr1_cont = cp1[1].metrics().inline_min_coord + cp1[1].metrics().offset + cp1[1].metrics().advance;
    assert!((cr0 - max_w).abs() < 1.5, "RTL chars para0 line0 right={cr0}");
    assert!(cr0_cont < max_w - 8.0, "RTL chars para0 cont right={cr0_cont} must be indented from {max_w}");
    assert!((cr1 - max_w).abs() < 1.5, "RTL chars para1 line0 right={cr1}");
    assert!(cr1_cont < max_w - 8.0, "RTL chars para1 cont right={cr1_cont} must be indented from {max_w}");
}

#[test]
fn alignments_and_combined_text_indent_with_hanging_indent() {
    let mut ts = TextSystem::default();
    let prose = "First line has its own indent while every wrapped continuation line respects the hanging indent cleanly across multiple lines.";
    let max_w = 220.0;

    // 1. Alignments with hanging_indent.
    for align in [Alignment::Start, Alignment::Center, Alignment::End, Alignment::Justify] {
        let laid = ts.layout_for_spec(
            &spec(prose, body(), HangingIndent::Points(40.0), TextDir::Fixed(Flow::Ltr)),
            1.0,
            Some(max_w),
            align,
        );
        assert!(laid.len() >= 3, "expected 3+ lines for align={align:?}");
        let l0 = laid.get(0).unwrap();
        let l1 = laid.get(1).unwrap();
        assert!(line_start_x(&l1) >= 39.5, "align={align:?}: cont line start={} must be >= 40", line_start_x(&l1));
        assert!(line_right_x(&l1) <= max_w + 1.5, "align={align:?}: cont line right={} exceeded {max_w}", line_right_x(&l1));
        if align == Alignment::End {
            assert!((line_right_x(&l0) - max_w).abs() < 2.0);
            assert!((line_right_x(&l1) - max_w).abs() < 2.0);
        }
    }

    // 2. Combined first-line text_indent (+20 / -20) + hanging_indent (48).
    for first in [20.0f32, -20.0] {
        let input = TextInput {
            text_indent: first,
            hanging_indent: HangingIndent::Points(48.0),
            dir: TextDir::Fixed(Flow::Ltr),
            ..TextInput::plain(prose, &[], body())
        };
        let laid = ts.layout_for_spec(&input, 1.0, Some(max_w), Alignment::Start);
        assert!(laid.len() >= 2);
        let l0 = laid.get(0).unwrap();
        let l1 = laid.get(1).unwrap();
        assert!((line_start_x(&l0) - first).abs() < 0.5, "line 0 start={} expected={first}", line_start_x(&l0));
        assert!((line_start_x(&l1) - 48.0).abs() < 0.5, "line 1 start={} expected=48", line_start_x(&l1));
        assert!(line_right_x(&l1) <= max_w + 1.0);
    }
}

#[test]
fn hit_testing_caret_and_selection_boxes_on_hanging_continuation_lines_ltr_and_rtl() {
    let mut ts = TextSystem::default();
    let max_w = 210.0;

    // 1. LTR multi-paragraph hanging indent.
    let ltr = "web | First wrapped paragraph with enough words to spill onto continuation lines.\n\
               api | Second wrapped paragraph with enough words to spill onto continuation lines.";
    let laid = ts.layout_for_spec(
        &spec(ltr, body(), HangingIndent::Points(44.0), TextDir::Fixed(Flow::Ltr)),
        1.0,
        Some(max_w),
        Alignment::Start,
    );
    assert!(laid.len() >= 4);

    let l1 = laid.get(1).unwrap();
    let l1_start = l1.text_range().start;
    let m1 = *l1.metrics();
    let y1 = (m1.block_min_coord + m1.block_max_coord) * 0.5;

    // Caret at start of line 0 is at x=0; caret at start of continuation line 1 is at x=44.
    let bb0 = cursor_geometry(&parley::editing::Cursor::from_byte_index(&laid, 0, Affinity::Downstream), &laid, 1.5);
    let bb1 = cursor_geometry(&parley::editing::Cursor::from_byte_index(&laid, l1_start, Affinity::Downstream), &laid, 1.5);
    assert!(bb0.x0.abs() < 1.0, "line 0 caret x0={:?}", bb0);
    assert!((bb1.x0 as f32 - 44.0).abs() < 1.0, "line 1 caret x0={:?}", bb1);

    // Clicking in the empty hanging margin on line 1 (x=10 < 44) lands at the start of line 1.
    let hit_margin = cursor_from_point(&laid, 10.0, y1);
    assert_eq!(hit_margin.index(), l1_start, "clicking in continuation indent margin must land at line 1 start");

    // Selection across the entire text produces boxes starting at 0 on paragraph-start lines and 44 on continuation lines.
    let boxes = range_boxes(&laid, 0, ltr.len(), false);
    assert!(boxes.len() >= 4);
    assert!(boxes[0].0.x0.abs() < 1.0, "para0 line0 box: {:?}", boxes[0].0);
    assert!((boxes[1].0.x0 as f32 - 44.0).abs() < 1.0, "para0 cont box: {:?}", boxes[1].0);
    let api_byte = ltr.find("api").unwrap();
    let api_line_ix = laid.lines().position(|l| l.text_range().contains(&api_byte)).unwrap();
    let api_box = boxes.iter().find(|&&(_, li)| li == api_line_ix).unwrap();
    assert!(api_box.0.x0.abs() < 1.0, "para1 line0 box must start at 0: {:?}", api_box.0);
    let api_cont_box = boxes.iter().find(|&&(_, li)| li == api_line_ix + 1).unwrap();
    assert!((api_cont_box.0.x0 as f32 - 44.0).abs() < 1.0, "para1 cont box must start at 44: {:?}", api_cont_box.0);

    // 2. RTL hanging indent caret, hit-test in right margin, and selection boxes.
    let arabic = "مرحبا بالعالم هذه فقرة عربية طويلة نسبيا تلتف عبر عدة أسطر";
    let rtl = ts.layout_for_spec(
        &spec(arabic, body(), HangingIndent::Points(32.0), TextDir::Fixed(Flow::Rtl)),
        1.0,
        Some(180.0),
        Alignment::Start,
    );
    assert!(rtl.len() >= 2);
    let rl1 = rtl.get(1).unwrap();
    let rl1_start = rl1.text_range().start;
    let rm1 = *rl1.metrics();
    let ry1 = (rm1.block_min_coord + rm1.block_max_coord) * 0.5;
    let r_bb1 = cursor_geometry(&parley::editing::Cursor::from_byte_index(&rtl, rl1_start, Affinity::Downstream), &rtl, 1.5);
    assert!((r_bb1.x0 as f32 - (180.0 - 32.0)).abs() < 2.0, "RTL cont caret x0={:?}", r_bb1);
    let r_hit = cursor_from_point(&rtl, 175.0, ry1);
    assert_eq!(r_hit.index(), rl1_start, "clicking in RTL right hanging margin must land at line 1 start");
    let r_boxes = range_boxes(&rtl, 0, arabic.len(), false);
    assert!(r_boxes.len() >= 2);
    assert!((r_boxes[0].0.x1 as f32 - 180.0).abs() < 2.0, "RTL line0 selection x1={:?}", r_boxes[0].0);
    assert!((r_boxes[1].0.x1 as f32 - (180.0 - 32.0)).abs() < 2.0, "RTL cont selection x1={:?}", r_boxes[1].0);
}

#[test]
fn pretty_wrap_respects_hanging_indent_points_and_chars() {
    let mut ts = TextSystem::default();
    let prose = "10:42 Ada: A short prose paragraph designed to end with a lone word.";
    let max_w = 210.0;

    for (hang, align) in [
        (HangingIndent::Points(36.0), Alignment::Start),
        (HangingIndent::Points(36.0), Alignment::Center),
        (HangingIndent::Points(36.0), Alignment::End),
        (HangingIndent::chars(11), Alignment::Start),
    ] {
        let mut input = spec(prose, body(), hang, TextDir::Fixed(Flow::Ltr));
        input.pretty = true;
        let laid = ts.layout_for_spec(&input, 1.0, Some(max_w), align);
        assert!(laid.len() >= 2);
        for (i, line) in laid.lines().enumerate() {
            assert!(
                line_right_x(&line) <= max_w + 1.5,
                "pretty wrap overflow on line {i} (hang={hang:?}, align={align:?}): right={} max_w={max_w}",
                line_right_x(&line),
            );
            if i > 0 && align == Alignment::Start {
                assert!(line_start_x(&line) > 20.0, "pretty wrap cont line {i} lost hanging indent: {}", line_start_x(&line));
            }
        }
    }
}

#[test]
fn cache_key_separates_hanging_indents_and_rebreaks_without_reshaping() {
    let mut ts = TextSystem::default();
    let sample = "web | Rebreaking a cached paragraph across hanging_indent modes must never shape twice.";
    let s0 = spec(sample, body(), HangingIndent::None, TextDir::Fixed(Flow::Ltr));
    let shape = s0.fresh_shape_key(1.0);

    assert_eq!(hash::break_key(shape, None, Alignment::Start, None, 0.0, HangingIndent::None), shape);
    assert_ne!(hash::break_key(shape, Some(180.0), Alignment::Start, None, 0.0, HangingIndent::Points(32.0)), hash::break_key(shape, Some(180.0), Alignment::Start, None, 0.0, HangingIndent::None));
    assert_ne!(hash::break_key(shape, Some(180.0), Alignment::Start, None, 0.0, HangingIndent::Points(32.0)), hash::break_key(shape, Some(180.0), Alignment::Start, None, 0.0, HangingIndent::chars(6)));

    let before = ts.shaped;
    let l_none = ts.layout_for_spec(&s0, 1.0, Some(180.0), Alignment::Start);
    let l_pts = ts.layout_for_spec(&spec(sample, body(), HangingIndent::Points(32.0), TextDir::Fixed(Flow::Ltr)), 1.0, Some(180.0), Alignment::Start);
    let l_chars = ts.layout_for_spec(&spec(sample, body(), HangingIndent::chars(6), TextDir::Fixed(Flow::Ltr)), 1.0, Some(180.0), Alignment::Start);
    let l_none2 = ts.layout_for_spec(&s0, 1.0, Some(180.0), Alignment::Start);

    assert_eq!(ts.shaped - before, 1, "changing hanging_indent must rebreak without reshaping");
    assert_eq!(line_start_x(&l_none.get(1).unwrap()), 0.0);
    assert!((line_start_x(&l_pts.get(1).unwrap()) - 32.0).abs() < 0.5);
    assert!(line_start_x(&l_chars.get(1).unwrap()) > 15.0);
    assert_eq!(line_start_x(&l_none2.get(1).unwrap()), 0.0);
}

#[test]
fn by_paragraph_applies_hanging_indent_to_every_paragraph_and_rebreaks_on_change() {
    let mut ts = TextSystem::default();
    let sample = "web    | First wrapped log line with enough content to spill onto a second line cleanly.\n\
                  worker | Second wrapped log line with enough content to spill onto a second line cleanly.";
    let mut input = spec(sample, mono(), HangingIndent::Points(56.0), TextDir::Fixed(Flow::Ltr));
    input.by_paragraph = true;
    input.by_line = true;
    input.wrap_anywhere = true;

    let laid = ts.layout_text(&input, false, 1.0, Some(220.0), Alignment::Start, None);
    let TextLayout::Paragraphs(pl) = &laid else { panic!("expected ParagraphLayout") };
    assert_eq!(pl.paragraphs.len(), 2);
    for (k, p) in pl.paragraphs.iter().enumerate() {
        assert!(p.layout.len() >= 2, "paragraph {k} must wrap");
        assert_eq!(line_start_x(&p.layout.get(0).unwrap()), 0.0);
        assert!((line_start_x(&p.layout.get(1).unwrap()) - 56.0).abs() < 0.5, "paragraph {k} cont line must indent 56");
    }

    // Changing hanging_indent to Chars(9) rebreaks every paragraph without reshaping.
    let shaped_before = ts.shaped;
    input.hanging_indent = HangingIndent::chars(9);
    let laid2 = ts.layout_text(&input, false, 1.0, Some(220.0), Alignment::Start, Some(&laid));
    assert_eq!(ts.shaped, shaped_before, "changing hanging_indent on ParagraphLayout must rebreak without reshaping");
    let TextLayout::Paragraphs(pl2) = &laid2 else { panic!("expected ParagraphLayout") };
    for (k, p) in pl2.paragraphs.iter().enumerate() {
        assert!(p.layout.len() >= 2);
        assert_eq!(line_start_x(&p.layout.get(0).unwrap()), 0.0);
        assert!(line_start_x(&p.layout.get(1).unwrap()) > 40.0, "paragraph {k} chars cont indent");
        assert!((line_start_x(&p.layout.get(1).unwrap()) - 56.0).abs() > 1.0 || p.layout.get(1).unwrap().metrics().indent > 0.0);
    }

    // Clearing hanging_indent restores flush continuation lines.
    input.hanging_indent = HangingIndent::None;
    let laid3 = ts.layout_text(&input, false, 1.0, Some(220.0), Alignment::Start, Some(&laid2));
    let TextLayout::Paragraphs(pl3) = &laid3 else { panic!("expected ParagraphLayout") };
    for p in pl3.paragraphs.iter() {
        assert_eq!(line_start_x(&p.layout.get(1).unwrap()), 0.0);
    }
}

#[test]
fn edge_cases_unwrapped_single_line_empty_invalid_and_oversized_hanging_indent() {
    let mut ts = TextSystem::default();
    let sample = "Edge case words wrapping neatly.";

    // 1. Unwrapped (max_width = None): hanging indent never shifts line 0 or explicit newline lines.
    let multi = "first line\nsecond line";
    let unw = ts.layout_for_spec(
        &spec(multi, body(), HangingIndent::Points(48.0), TextDir::Fixed(Flow::Ltr)),
        1.0,
        None,
        Alignment::Start,
    );
    assert_eq!(unw.len(), 2);
    assert_eq!(line_start_x(&unw.get(0).unwrap()), 0.0);
    assert_eq!(line_start_x(&unw.get(1).unwrap()), 0.0);

    // 2. Single line that fits inside max_width: stays flush at 0.
    let fits = ts.layout_for_spec(
        &spec("short line", body(), HangingIndent::Points(48.0), TextDir::Fixed(Flow::Ltr)),
        1.0,
        Some(400.0),
        Alignment::Start,
    );
    assert_eq!(fits.len(), 1);
    assert_eq!(line_start_x(&fits.get(0).unwrap()), 0.0);

    // 3. Empty string & invalid / clearing constructors.
    assert_eq!(HangingIndent::points(0.0), Some(HangingIndent::None));
    assert_eq!(HangingIndent::points(-0.0), Some(HangingIndent::None));
    assert_eq!(HangingIndent::points(-12.0), Some(HangingIndent::None));
    assert_eq!(HangingIndent::points(f32::NAN), None);
    assert_eq!(HangingIndent::points(f32::INFINITY), None);
    assert_eq!(HangingIndent::points(f32::NEG_INFINITY), None);
    assert_eq!(HangingIndent::chars(0), HangingIndent::None);

    for hang in [HangingIndent::None, HangingIndent::Points(32.0), HangingIndent::chars(8)] {
        let empty = ts.layout_for_spec(&spec("", body(), hang, TextDir::Fixed(Flow::Ltr)), 1.0, Some(160.0), Alignment::Start);
        let bb = cursor_geometry(&parley::editing::Cursor::from_byte_index(&empty, 0, Affinity::Downstream), &empty, 1.5);
        assert!(bb.x0.is_finite() && bb.x0.abs() < 0.5);
    }

    // 4. Oversized hanging indent (> max_width) and Chars(n > paragraph.len()) stay finite and never panic/loop.
    for hang in [HangingIndent::Points(10_000.0), HangingIndent::Points(1e20), HangingIndent::chars(500)] {
        let mut input = spec(sample, body(), hang, TextDir::Fixed(Flow::Ltr));
        input.wrap_anywhere = true;
        input.pretty = true;
        let laid = ts.layout_for_spec(&input, 1.0, Some(90.0), Alignment::Start);
        assert!(laid.len() >= 2);
        for line in laid.lines() {
            let m = line.metrics();
            assert!(m.offset.is_finite() && m.advance.is_finite() && m.indent.is_finite() && m.inline_min_coord.is_finite());
        }
    }
}