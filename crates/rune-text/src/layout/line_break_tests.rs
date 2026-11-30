use parley::PositionedLayoutItem;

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

fn inline_boxes_on_line(line: &parley::Line<'_, crate::Ink>, mask: u64) -> usize {
    line.items()
        .filter(|it| matches!(it, PositionedLayoutItem::InlineBox(b) if b.id & mask != 0))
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
        pills: &pills,
        span_boxes: &[],
        inline_boxes: &boxes,
        text_indent: 0.0,
        style,
        shape_key: None,
        wrap_anywhere: false,
        pretty: false,
        redacted: false,
        by_line: false,
        by_paragraph: false,
        dir: TextDir::Fixed(Flow::Ltr),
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
        pills: &pills,
        span_boxes: &[],
        inline_boxes: &five_boxes,
        text_indent: 0.0,
        style,
        shape_key: None,
        wrap_anywhere: false,
        pretty: false,
        redacted: false,
        by_line: false,
        by_paragraph: false,
        dir: TextDir::Fixed(Flow::Ltr),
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
        pills: &[],
        span_boxes: &span_boxes,
        inline_boxes: &mid_boxes,
        text_indent: 0.0,
        style,
        shape_key: None,
        wrap_anywhere: false,
        pretty: false,
        redacted: false,
        by_line: false,
        by_paragraph: false,
        dir: TextDir::Fixed(Flow::Ltr),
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
