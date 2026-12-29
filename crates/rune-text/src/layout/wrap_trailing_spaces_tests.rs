use crate::layout::cursor::{cursor_from_point, cursor_geometry, range_boxes};
use crate::layout::rich::TextInput;
use crate::{
    Affinity, Alignment, Cursor, Flow, RichLayoutOptions, TextDir, TextStyle, TextSystem,
    mix_wrap_trailing_spaces,
};

fn body() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn mono() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0).mono()
}

fn slices<'a>(layout: &crate::BrokenParagraph, text: &'a str) -> Vec<&'a str> {
    layout.lines().map(|l| &text[l.text_range()]).collect()
}

#[test]
fn cache_key_is_unchanged_when_off_and_distinct_when_on() {
    let style = body();
    let base = 0x1234_5678_9abc_def0_u64;
    assert_eq!(mix_wrap_trailing_spaces(base, false), base);
    assert_ne!(mix_wrap_trailing_spaces(base, true), base);

    let text = "hello        ";
    let off = TextInput::plain(text, &[], style);
    let on = TextInput { wrap_trailing_spaces: true, ..off };
    assert_ne!(off.fresh_shape_key(1.0), on.fresh_shape_key(1.0));

    let mut ts = TextSystem::default();
    let hello_w = ts.layout_rich("hello", &[], style, 1.0, None).full_width();
    let space_w = ts.layout_rich(" ", &[], style, 1.0, None).full_width();
    let max_w = hello_w + space_w * 2.5;

    let l_off = ts.layout_rich_with(text, &[], style, 1.0, Some(max_w), RichLayoutOptions::new());
    assert_eq!(l_off.len(), 1, "default hangs trailing spaces on one line");
    assert!(l_off.get(0).unwrap().metrics().hanging_advance > 0.0);

    let l_on = ts.layout_rich_with(
        text,
        &[],
        style,
        1.0,
        Some(max_w),
        RichLayoutOptions::new().wrap_trailing_spaces(),
    );
    assert!(l_on.len() >= 2, "opt-in must wrap overflowing spaces without cache collision");
    for line in l_on.lines() {
        assert_eq!(line.metrics().hanging_advance, 0.0);
    }

    let l_off_again =
        ts.layout_rich_with(text, &[], style, 1.0, Some(max_w), RichLayoutOptions::new());
    assert_eq!(l_off_again.len(), 1, "default layout must stay isolated in cache");
}

#[test]
fn wraps_only_overflowing_spaces_and_keeps_preceding_word_on_line_one() {
    let mut ts = TextSystem::default();
    let style = mono();
    let ch = ts.layout_rich("a", &[], style, 1.0, None).full_width();

    // "foo bar" is 7 cols, plus 6 spaces = 13 cols. At 10.5 cols, "foo bar   " (10) stays on
    // line 1 and only the remaining 3 spaces wrap to line 2 — even without `wrap_anywhere`.
    let text = "foo bar      ";
    let max_w = ch * 10.5;
    for wrap_anywhere in [false, true] {
        let mut opts = RichLayoutOptions::new().wrap_trailing_spaces();
        if wrap_anywhere {
            opts = opts.wrap_anywhere();
        }
        let laid = ts.layout_rich_with(text, &[], style, 1.0, Some(max_w), opts);
        assert_eq!(
            slices(&laid, text),
            vec!["foo bar   ", "   "],
            "wrap_anywhere={wrap_anywhere}"
        );
        assert_eq!(laid.width().to_bits(), laid.full_width().to_bits());
        for line in laid.lines() {
            let m = line.metrics();
            assert_eq!(m.hanging_advance, 0.0);
            assert!(m.advance <= max_w + 0.01, "line advance {} > {max_w}", m.advance);
        }
    }

    // CSS `break-spaces` breaks *after* spaces, not before the first space after a word, so
    // "foo bar baz" at 7.5 cols (where "foo bar" fits and "foo bar " overflows) moves "bar baz"
    // to line 2 instead of leaving a leading space before "baz".
    let prose = "foo bar baz";
    let laid = ts.layout_rich_with(
        prose,
        &[],
        style,
        1.0,
        Some(ch * 7.5),
        RichLayoutOptions::new().wrap_trailing_spaces(),
    );
    assert_eq!(slices(&laid, prose), vec!["foo ", "bar baz"]);
}

#[test]
fn wraps_pure_spaces_tabs_and_ideographic_spaces_but_not_after_nbsp() {
    let mut ts = TextSystem::default();
    let style = mono();
    let ch = ts.layout_rich(" ", &[], style, 1.0, None).full_width();
    let opts = RichLayoutOptions::new().wrap_trailing_spaces();

    let spaces = "          ";
    let laid = ts.layout_rich_with(spaces, &[], style, 1.0, Some(ch * 4.5), opts);
    assert_eq!(slices(&laid, spaces), vec!["    ", "    ", "  "]);

    let tabs = "\t\t\t";
    let tab_w = ts.layout_rich("\t", &[], style, 1.0, None).full_width();
    let laid_tabs = ts.layout_rich_with(tabs, &[], style, 1.0, Some(tab_w * 1.5), opts);
    assert_eq!(slices(&laid_tabs, tabs), vec!["\t", "\t", "\t"]);

    let ideo = "\u{3000}\u{3000}\u{3000}";
    let ideo_w = ts.layout_rich("\u{3000}", &[], style, 1.0, None).full_width();
    if ideo_w > 0.0 {
        let laid_ideo = ts.layout_rich_with(ideo, &[], style, 1.0, Some(ideo_w * 1.5), opts);
        assert_eq!(laid_ideo.len(), 3, "got {:?}", slices(&laid_ideo, ideo));
    }

    // NBSP does not gain a soft break opportunity after it.
    let nbsp = "a\u{00A0}b";
    let laid_nbsp = ts.layout_rich_with(nbsp, &[], style, 1.0, Some(ch * 2.2), opts);
    assert_eq!(laid_nbsp.len(), 1, "NBSP must stay glued: {:?}", slices(&laid_nbsp, nbsp));
}

#[test]
fn alignment_and_content_widths_count_non_hanging_trailing_spaces() {
    let mut ts = TextSystem::default();
    let style = mono();
    let ch = ts.layout_rich("a", &[], style, 1.0, None).full_width();
    let text = "hi    ";
    let max_w = ch * 10.0;

    let end_on = ts.layout_rich_with(
        text,
        &[],
        style,
        1.0,
        Some(max_w),
        RichLayoutOptions::new().align(Alignment::End).wrap_trailing_spaces(),
    );
    let m = end_on.get(0).unwrap().metrics();
    assert_eq!(m.hanging_advance, 0.0);
    assert!((m.offset - (max_w - m.advance)).abs() < 0.01, "offset={} max={max_w} adv={}", m.offset, m.advance);

    let opts = RichLayoutOptions::new().wrap_trailing_spaces();
    let (min_w, max_cw) = ts.content_widths_with("foo   bar  ", &[], style, opts);
    let zero = ts.layout_rich_with("foo   bar  ", &[], style, 1.0, Some(0.0), opts);
    let unbounded = ts.layout_rich_with("foo   bar  ", &[], style, 1.0, None, opts);
    assert_eq!(min_w.to_bits(), zero.width().to_bits());
    assert_eq!(max_cw.to_bits(), unbounded.width().to_bits());
}

#[test]
fn caret_hit_test_and_selection_follow_wrapped_trailing_spaces() {
    let mut ts = TextSystem::default();
    let style = mono();
    let ch = ts.layout_rich("a", &[], style, 1.0, None).full_width();
    let text = "hi        "; // 2 + 8 = 10 cols
    let max_w = ch * 5.5;
    let opts = RichLayoutOptions::new().wrap_anywhere().wrap_trailing_spaces();
    let laid = ts.layout_rich_with(text, &[], style, 1.0, Some(max_w), opts);
    assert_eq!(slices(&laid, text), vec!["hi   ", "     "]);

    // Every caret position stays inside the wrap width and moves down to line 2 after byte 5.
    let mut prev_y = -1.0_f32;
    let mut prev_x = -1.0_f32;
    for at in 0..=text.len() {
        let cur = Cursor::from_byte_index(&laid, at, Affinity::Downstream);
        let rect = cursor_geometry(&cur, &laid, 1.0);
        assert!(rect.x0 <= max_w + 0.01, "at={at} caret x0={} > {max_w}", rect.x0);
        if at == 5 {
            assert!(rect.y0 > prev_y, "downstream caret at break should be on line 2");
            assert!(rect.x0 < ch * 0.5, "line 2 start caret x0={}", rect.x0);
        } else if at > 0 {
            assert_eq!(rect.y0, prev_y, "at={at} stayed on same line");
            assert!(rect.x0 > prev_x, "at={at} caret must advance past {prev_x}, got {}", rect.x0);
        }
        let mid_y = 0.5 * (rect.y0 + rect.y1);
        let hit = cursor_from_point(&laid, rect.x0, mid_y);
        assert_eq!(hit.index(), at, "hit-test round-trip failed for byte {at}");
        prev_y = rect.y0;
        prev_x = rect.x0;
    }

    // Selecting across the wrapped trailing spaces produces non-empty boxes on both lines.
    let boxes = range_boxes(&laid, 3, 9, false);
    assert_eq!(boxes.len(), 2, "expected selection boxes on both lines, got {boxes:?}");
    assert_eq!(boxes[0].1, 0);
    assert_eq!(boxes[1].1, 1);
    assert!(boxes[0].0.x1 > boxes[0].0.x0 && boxes[0].0.x1 <= max_w + 0.01);
    assert!(boxes[1].0.x1 > boxes[1].0.x0 && boxes[1].0.x1 <= max_w + 0.01);
}

#[test]
fn width_resize_and_multi_paragraph_rebreak_do_not_reuse_stale_intervals() {
    let mut ts = TextSystem::default();
    let style = mono();
    let ch = ts.layout_rich("a", &[], style, 1.0, None).full_width();
    let text = "hi        ";
    let opts = RichLayoutOptions::new().wrap_trailing_spaces();

    let w5 = ts.layout_rich_with(text, &[], style, 1.0, Some(ch * 5.5), opts);
    assert_eq!(slices(&w5, text), vec!["hi   ", "     "]);
    let w6 = ts.layout_rich_with(text, &[], style, 1.0, Some(ch * 6.5), opts);
    assert_eq!(slices(&w6, text), vec!["hi    ", "    "]);
    let w4 = ts.layout_rich_with(text, &[], style, 1.0, Some(ch * 4.5), opts);
    assert_eq!(slices(&w4, text), vec!["hi  ", "    ", "  "]);

    // Multi-paragraph (`by_paragraph: true`) wraps trailing spaces and rebreaks on width change.
    let doc = "hi      \nok      ";
    let spec = TextInput {
        wrap_trailing_spaces: true,
        by_paragraph: true,
        dir: TextDir::Fixed(Flow::Ltr),
        ..TextInput::plain(doc, &[], style)
    };
    let p_narrow = ts.layout_text(&spec, true, 1.0, Some(ch * 5.5), Alignment::Start, None);
    let p_wide = ts.layout_text(&spec, true, 1.0, Some(ch * 12.0), Alignment::Start, Some(&p_narrow));
    let p_narrow_again = ts.layout_text(&spec, true, 1.0, Some(ch * 4.5), Alignment::Start, Some(&p_wide));
    assert!(p_narrow.view().height() > p_wide.view().height(), "narrow={} wide={}", p_narrow.view().height(), p_wide.view().height());
    assert!(p_narrow_again.view().height() >= p_narrow.view().height());
}
