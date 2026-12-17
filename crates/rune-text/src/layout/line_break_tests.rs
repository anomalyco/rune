use crate::PositionedItem;

use crate::layout::rich::TextInput;
use crate::{
    Alignment, Flow, INLINE_BOX, InlineBox, InlineBoxRun, PILL_BOX, PillChip, SpanBox, SpanBoxRun,
    TextDir, TextStyle, TextSystem, measure,
};

fn body() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn plain_pill(start: usize, end: usize) -> PillChip {
    PillChip {
        start: start as u32,
        end: end as u32,
        icon: None,
        icon_anim_rate: None, icon_playback: None,
        image: None,
        bg: None,
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: None,
    }
}

fn inline_boxes_on_line(line: &crate::LineView<'_>, mask: u64) -> usize {
    line.items()
        .filter(|it| matches!(it, PositionedItem::InlineBox(b) if b.id & mask != 0))
        .count()
}

#[test]
fn inline_box_only_line_at_same_byte_offset_does_not_inherit_text_line_cap() {
    let mut ts = TextSystem::default();
    let style = body();
    let prefix = "hello ";
    let pill_text = "@alice_smith_team";
    let content = format!("{prefix}{pill_text}");

    let prefix_word_w = measure("hello", &[], style, None).0;
    let prefix_w = measure(prefix, &[], style, None).0;
    let box_w = (prefix_w * 0.65).ceil().max(22.0);
    let max_w = (3.0 * box_w + prefix_word_w * 0.4).ceil();
    assert!(3.0 * box_w + 1.0 < max_w);
    assert!(3.0 * box_w + prefix_word_w > max_w + 4.0);
    assert!(2.0 * box_w > prefix_w + 8.0);

    let boxes = [
        InlineBoxRun { at: 0, slot: InlineBox::new(box_w, 16.0), child: 0 },
        InlineBoxRun { at: 0, slot: InlineBox::new(box_w, 16.0), child: 1 },
        InlineBoxRun { at: 0, slot: InlineBox::new(box_w, 16.0), child: 2 },
    ];
    let pills = [plain_pill(prefix.len(), content.len())];
    let input = TextInput {
        content: &content,
        spans: &[],
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &pills,
        span_boxes: &[],
        inline_boxes: &boxes,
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
        masked_display: false,
        by_line: false,
        by_paragraph: false,
        dir: TextDir::Fixed(Flow::Ltr), language: None,
    };

    let _ = super::take_line_break_passes();
    let layout = ts.layout_for_spec(&input, 1.0, Some(max_w), Alignment::Start);
    let passes = super::take_line_break_passes();

    assert_eq!(
        inline_boxes_on_line(&layout.get(0).expect("line 0"), INLINE_BOX),
        3,
        "all 3 inline boxes at byte 0 fit on line 0 without inheriting line 1's narrow pill cap",
    );
    assert_eq!(layout.len(), 3, "expected [3 inline boxes], ['hello '], ['@alice_smith_team']");
    let pill_line = layout.get(2).expect("pill line 2");
    assert_eq!(
        inline_boxes_on_line(&pill_line, PILL_BOX),
        2,
        "pill lead and trail stay together on line 2",
    );
    assert!(passes <= 4, "expected <= 4 passes without cascading box splits, got {passes}");
}

#[test]
fn multiple_wrapped_inline_box_lines_and_mid_paragraph_offsets_keep_distinct_anchors() {
    let mut ts = TextSystem::default();
    let style = body();

    // 1. Five inline boxes at byte 0 wrapping into [3 boxes, 2 boxes] before "hello @alice_smith_team",
    // with `2 * box_w + "hello" > max_w` so line 1 is also an inline-box-only line at byte 0.
    let prefix = "hello ";
    let pill_text = "@alice_smith_team";
    let content = format!("{prefix}{pill_text}");
    let prefix_word_w = measure("hello", &[], style, None).0;
    let prefix_w = measure(prefix, &[], style, None).0;
    let box_w = (prefix_w * 0.72).ceil().max(26.0);
    let max_w = 3.0 * box_w + 2.0;
    assert!(2.0 * box_w + prefix_word_w > max_w + 2.0, "2 boxes + 'hello' must wrap 'hello' to line 2");
    assert!(2.0 * box_w > prefix_w + 8.0, "2 boxes must exceed narrowed text cap");

    let five_boxes: Vec<InlineBoxRun> = (0..5)
        .map(|i| InlineBoxRun { at: 0, slot: InlineBox::new(box_w, 16.0), child: i })
        .collect();
    let pills = [plain_pill(prefix.len(), content.len())];
    let input5 = TextInput {
        content: &content,
        spans: &[],
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &pills,
        span_boxes: &[],
        inline_boxes: &five_boxes,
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
        masked_display: false,
        by_line: false,
        by_paragraph: false,
        dir: TextDir::Fixed(Flow::Ltr), language: None,
    };
    let l5 = ts.layout_for_spec(&input5, 1.0, Some(max_w), Alignment::Start);
    assert_eq!(inline_boxes_on_line(&l5.get(0).unwrap(), INLINE_BOX), 3, "line 0 holds 3 boxes");
    assert_eq!(inline_boxes_on_line(&l5.get(1).unwrap(), INLINE_BOX), 2, "line 1 holds both remaining boxes");
    assert_eq!(l5.len(), 4);

    // 2. Mid-paragraph offset `at > 0` where `opener` fills line 0 so all 3 boxes wrap onto
    // an inline-box-only line 1 at `at`, followed by `"hello "` + padded `SpanBox` on line 2 at `at`.
    let opener = "introduction ";
    let opener_word_w = measure("introduction", &[], style, None).0;
    let opener_w = measure(opener, &[], style, None).0;
    assert!(opener_word_w < max_w && opener_w + box_w > max_w + 2.0);
    let mid_content = format!("{opener}{prefix}{pill_text}");
    let at = opener.len() as u32;
    let mid_boxes = [
        InlineBoxRun { at, slot: InlineBox::new(box_w, 16.0), child: 0 },
        InlineBoxRun { at, slot: InlineBox::new(box_w, 16.0), child: 1 },
        InlineBoxRun { at, slot: InlineBox::new(box_w, 16.0), child: 2 },
    ];
    let span_start = (opener.len() + prefix.len()) as u32;
    let span_boxes = [SpanBoxRun {
        start: span_start,
        end: mid_content.len() as u32,
        style: SpanBox::new().pad_x(6.0, 6.0),
    }];
    let mid_input = TextInput {
        content: &mid_content,
        spans: &[],
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[],
        span_boxes: &span_boxes,
        inline_boxes: &mid_boxes,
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
        masked_display: false,
        by_line: false,
        by_paragraph: false,
        dir: TextDir::Fixed(Flow::Ltr), language: None,
    };
    let l_mid = ts.layout_for_spec(&mid_input, 1.0, Some(max_w), Alignment::Start);
    let box_line_counts: Vec<usize> = l_mid
        .lines()
        .map(|l| inline_boxes_on_line(&l, INLINE_BOX))
        .filter(|&n| n > 0)
        .collect();
    assert_eq!(box_line_counts, vec![3], "all 3 mid-paragraph inline boxes stay on one line");
}

#[test]
fn pill_starting_a_shifted_line_keeps_its_whole_chip_when_earlier_line_wraps() {
    let mut ts = TextSystem::default();
    let style = body();
    let p0_prefix = "check with ";
    let p0 = "@alex_morgan";
    let mid = " and then ";
    let p1 = "@taylor_swift_dev";
    let content = format!("{p0_prefix}{p0}{mid}{p1}");
    let pills = [
        plain_pill(p0_prefix.len(), p0_prefix.len() + p0.len()),
        plain_pill(p0_prefix.len() + p0.len() + mid.len(), content.len()),
    ];
    let _ = super::take_line_break_passes();
    let layout = ts.layout_blocks(&content, &[], &[], &pills, style, 1.0, Some(120.0), Alignment::Start);
    let passes = super::take_line_break_passes();
    for p in &pills {
        let start_line = layout.lines().position(|l| l.text_range().contains(&(p.start as usize))).unwrap();
        let end_line = layout.lines().position(|l| l.text_range().contains(&(p.end as usize - 1))).unwrap();
        assert_eq!(start_line, end_line, "pill {:?} stayed whole", &content[p.start as usize..p.end as usize]);
    }
    assert!(passes <= 4, "converged cleanly in {passes} passes");
}


fn line_slices<'a>(layout: &crate::BrokenParagraph, text: &'a str) -> Vec<&'a str> {
    layout.lines().map(|l| &text[l.text_range()]).collect()
}

fn no_wrap_input<'a>(content: &'a str, no_wrap_ranges: &'a [(u32, u32)], style: TextStyle) -> TextInput<'a> {
    TextInput {
        no_wrap_ranges,
        dir: TextDir::Fixed(Flow::Ltr),
        ..TextInput::plain(content, &[], style)
    }
}

#[test]
fn no_wrap_range_moves_suffix_to_next_line_as_a_unit_and_keeps_outer_breaks() {
    let mut ts = TextSystem::default();
    let style = body();
    let content = "A long paragraph with enough words before (Edit description)";
    let parens = content.find("(Edit").unwrap()..content.len();
    let with_space = (parens.start - 1)..content.len();

    // Pick a width where "(Edit" fits on line 0 but "description)" wraps onto line 1.
    let fit_edit = measure("A long paragraph with enough words before (Edit", &[], style, None).0;
    let fit_all = measure(content, &[], style, None).0;
    let max_w = ((fit_edit + fit_all) * 0.5).ceil();
    assert!(fit_edit + 2.0 < max_w && max_w + 2.0 < fit_all);

    // Baseline without no_wrap_ranges splits "(Edit" and "description)" across lines.
    let plain = ts.layout_for_spec(&no_wrap_input(content, &[], style), 1.0, Some(max_w), Alignment::Start);
    let plain_lines = line_slices(&plain, content);
    assert_eq!(plain_lines.len(), 2, "baseline should wrap into 2 lines: {plain_lines:?}");
    assert!(plain_lines[0].contains("(Edit") && plain_lines[1].contains("description)"), "{plain_lines:?}");

    // With no_wrap_range over "(Edit description)", break BEFORE start still applies and the
    // whole range moves to line 1 as a unit.
    let r1 = [(parens.start as u32, parens.end as u32)];
    let laid1 = ts.layout_for_spec(&no_wrap_input(content, &r1, style), 1.0, Some(max_w), Alignment::Start);
    let lines1 = line_slices(&laid1, content);
    assert_eq!(lines1.len(), 2, "expected 2 lines: {lines1:?}");
    assert_eq!(lines1[1], "(Edit description)", "whole suffix should move to next line: {lines1:?}");
    assert!(!lines1[0].contains("(Edit"), "line 0 must break before range: {lines1:?}");

    // With no_wrap_range over " (Edit description)" (leading space inside range, matching CSS
    // `white-space: nowrap`), zero line break falls strictly inside the range.
    let r2 = [(with_space.start as u32, with_space.end as u32)];
    let laid2 = ts.layout_for_spec(&no_wrap_input(content, &r2, style), 1.0, Some(max_w), Alignment::Start);
    let lines2 = line_slices(&laid2, content);
    assert!(lines2.len() >= 2, "expected wrapping: {lines2:?}");
    assert!(
        lines2.iter().any(|l| l.contains(" (Edit description)")),
        "leading-space no_wrap_range must never split internally: {lines2:?}",
    );

    // Break AFTER end remains active, including when the range ends with a breakable space or hyphen.
    let trailing = "alpha beta-gamma delta";
    let head = [(0u32, "alpha beta-".len() as u32)];
    let head_w = measure("alpha beta-", &[], style, None).0 + 2.0;
    let laid_t = ts.layout_for_spec(&no_wrap_input(trailing, &head, style), 1.0, Some(head_w), Alignment::Start);
    let lines_t = line_slices(&laid_t, trailing);
    assert_eq!(lines_t[0], "alpha beta-", "break right after hyphen at range.end must remain active: {lines_t:?}");
    assert!(lines_t.len() >= 2 && lines_t[1].starts_with("gamma"), "{lines_t:?}");
}

#[test]
fn no_wrap_range_overflows_cleanly_when_wider_than_container_and_honors_explicit_newlines() {
    let mut ts = TextSystem::default();
    let style = body();

    // A no-wrap range wider than the container overflows on one line even under wrap_anywhere.
    let wide = "Unbreakable multi word suffix phrase";
    let full_w = measure(wide, &[], style, None).0;
    let ranges = [(0u32, wide.len() as u32)];
    let mut input = no_wrap_input(wide, &ranges, style);
    input.wrap_anywhere = true;
    let laid = ts.layout_for_spec(&input, 1.0, Some(40.0), Alignment::Start);
    assert_eq!(laid.len(), 1, "oversized no-wrap range must stay on one line and overflow cleanly");
    assert!(laid.full_width() >= full_w - 1.0);

    // Explicit hard newlines inside a no-wrap range still break lines while suppressing soft breaks.
    let multi = "first line here\nsecond line here";
    let all = [(0u32, multi.len() as u32)];
    let laid_nl = ts.layout_for_spec(&no_wrap_input(multi, &all, style), 1.0, Some(40.0), Alignment::Start);
    let lines_nl = line_slices(&laid_nl, multi);
    assert_eq!(lines_nl, vec!["first line here\n", "second line here"]);
}

#[test]
fn no_wrap_range_handles_multiple_overlapping_adjacent_out_of_bounds_and_non_char_boundary() {
    let mut ts = TextSystem::default();
    let style = body();

    // Overlapping ranges merge into one unbroken span; touching adjacent ranges stay breakable at their seam.
    let text = "one two three four";
    let overlap = [(0u32, 11u32), (4u32, text.len() as u32)];
    let laid_ov = ts.layout_for_spec(&no_wrap_input(text, &overlap, style), 1.0, Some(40.0), Alignment::Start);
    assert_eq!(laid_ov.len(), 1, "overlapping ranges should merge across the full string");

    let split = "one two ".len() as u32;
    let adjacent = [(0u32, split), (split, text.len() as u32)];
    let first_w = measure("one two", &[], style, None).0 + 2.0;
    let laid_adj = ts.layout_for_spec(&no_wrap_input(text, &adjacent, style), 1.0, Some(first_w), Alignment::Start);
    let lines_adj = line_slices(&laid_adj, text);
    assert_eq!(lines_adj, vec!["one two ", "three four"], "touching adjacent ranges must still allow break at seam");

    // Out-of-bounds, empty, inverted, and mid-UTF-8-char-boundary ranges never panic.
    let utf8 = "caf\u{00e9} \u{1f680} rocket launch";
    // 'é' occupies bytes 3..5 (byte 4 is mid-char); '🚀' occupies bytes 6..10 (byte 7 is mid-char).
    assert!(!utf8.is_char_boundary(4) && !utf8.is_char_boundary(7));
    let launch_start = utf8.find("rocket").unwrap() as u32;
    let hostile = [
        (5, 5),                  // empty
        (12, 4),                 // inverted
        (4, 10),                 // non-char-boundary start
        (0, 7),                  // non-char-boundary end
        (500, 600),              // wholly out of bounds
        (launch_start, 9999),    // end past length clamps to utf8.len()
    ];
    let laid_h = ts.layout_for_spec(&no_wrap_input(utf8, &hostile, style), 1.0, Some(60.0), Alignment::Start);
    let lines_h = line_slices(&laid_h, utf8);
    assert!(
        lines_h.iter().any(|l| l.contains("rocket launch")),
        "valid clamped range survives hostile neighbors: {lines_h:?}",
    );
}

#[test]
fn no_wrap_range_cache_key_rebreak_pretty_paragraphs_and_layout_cut_rich() {
    let mut ts = TextSystem::default();
    let style = body();
    let content = "A long paragraph with enough words before (Edit description)";
    let suffix = content.find("(Edit").unwrap()..content.len();
    let ranges = [(suffix.start as u32, suffix.end as u32)];

    let base_key = crate::shape_key(content, &[], style, 1.0, false, &[]);
    assert_eq!(crate::mix_no_wrap_ranges(base_key, &[]), base_key);
    assert_ne!(crate::mix_no_wrap_ranges(base_key, &ranges), base_key);

    // Rebreaking across widths reuses the shaped layout without reshaping while keeping the range whole.
    let fit_edit = measure("A long paragraph with enough words before (Edit", &[], style, None).0;
    let fit_all = measure(content, &[], style, None).0;
    let mid_w = ((fit_edit + fit_all) * 0.5).ceil();

    let mut input = no_wrap_input(content, &ranges, style);
    input.pretty = true;
    let before_shape = ts.shaped;
    let wide = ts.layout_for_spec(&input, 1.0, Some(fit_all + 20.0), Alignment::Start);
    assert_eq!(wide.len(), 1);
    let narrow = ts.layout_for_spec(&input, 1.0, Some(mid_w), Alignment::Start);
    assert_eq!(ts.shaped - before_shape, 1, "rebreaking with no_wrap_ranges must not reshape");
    let narrow_lines = line_slices(&narrow, content);
    assert!(
        narrow_lines.iter().any(|l| l.contains("(Edit description)")),
        "pretty rebreak must never split inside no_wrap_range: {narrow_lines:?}",
    );

    // layout_cut_rich preserves remapped no_wrap_ranges across cuts.
    let cut = "A long paragraph … (Edit description)";
    let cut_suffix = cut.find("(Edit").unwrap() as u32..cut.len() as u32;
    let cut_edit_w = measure("A long paragraph … (Edit", &[], style, None).0;
    let cut_all_w = measure(cut, &[], style, None).0;
    let cut_w = ((cut_edit_w + cut_all_w) * 0.5).ceil();
    let cut_laid = ts.layout_cut_rich(
        &input,
        cut,
        &[],
        &[],
        &[],
        &[],
        &[(cut_suffix.start, cut_suffix.end)],
        &[],
        1.0,
        Some(cut_w),
        Alignment::Start,
        true,
    );
    let cut_lines = line_slices(&cut_laid, cut);
    assert!(
        cut_lines.iter().any(|l| l.contains("(Edit description)")),
        "layout_cut_rich must keep no_wrap_range unbroken: {cut_lines:?}",
    );

    // by_paragraph (ParagraphLayout) preserves per-paragraph no_wrap_ranges.
    let para_text = format!("First paragraph\n{content}");
    let offset = "First paragraph\n".len() as u32;
    let para_ranges = [(offset + suffix.start as u32, offset + suffix.end as u32)];
    let mut para_in = no_wrap_input(&para_text, &para_ranges, style);
    para_in.by_paragraph = true;
    let pl = ts.layout_text(&para_in, false, 1.0, Some(mid_w), Alignment::Start, None);
    let crate::TextLayout::Paragraphs(pl) = pl else { panic!("expected ParagraphLayout") };
    let p1 = &pl.paragraphs[1];
    let p1_lines = line_slices(&p1.layout, content);
    assert!(
        p1_lines.iter().any(|l| l.contains("(Edit description)")),
        "ParagraphLayout must preserve no_wrap_ranges on paragraph 1: {p1_lines:?}",
    );
}
