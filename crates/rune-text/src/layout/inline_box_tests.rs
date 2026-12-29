//! Unit tests for in-flow `InlineBox` / `InlineAlign` layout, hashing, measurement,
//! caret hit testing, and selection ranges.

use crate::{Alignment, PositionedItem};
use rune_core::tok::TextStyle;

use crate::{
    Direction, INLINE_BOX, InlineAlign, InlineBox, InlineBoxRun, RichLayoutOptions,
    TextInput, TextSystem, cursor_from_point, cursor_geometry, measure, measure_inline,
    measure_inline_with, measure_with, mix_inline_boxes, range_boxes, shape_key, spec_height,
    text_width,
};

#[derive(Clone, Copy, Debug)]
struct PlacedBox {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    id: u64,
}

fn positioned_boxes(layout: &crate::BrokenParagraph) -> Vec<(usize, PlacedBox)> {
    let mut out = Vec::new();
    for (li, line) in layout.lines().enumerate() {
        for item in line.items() {
            if let PositionedItem::InlineBox(b) = item
                && b.id & INLINE_BOX != 0
            {
                out.push((li, PlacedBox { x: b.x, y: b.y, width: b.width, height: b.height, id: b.id }));
            }
        }
    }
    out
}

fn lay(
    ts: &mut TextSystem,
    text: &str,
    boxes: &[InlineBoxRun],
    style: TextStyle,
    scale: f32,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> std::rc::Rc<crate::BrokenParagraph> {
    ts.layout_inline_with(text, &[], boxes, style, scale, max_width, options)
}

#[test]
fn empty_slice_keeps_shape_key_and_layout_bit_identical() {
    let style = TextStyle::new(14.0, 400.0);
    let body = "Open the file and edit it.";
    let base_key = shape_key(body, &[], style, 2.0, false, &[]);
    assert_eq!(mix_inline_boxes(base_key, &[]), base_key);

    let with_box = [InlineBoxRun { at: 5, slot: InlineBox::new(40.0, 16.0), child: 0 }];
    assert_ne!(mix_inline_boxes(base_key, &with_box), base_key);

    // Child ordinal does not affect shaping key.
    let with_child_9 = [InlineBoxRun { at: 5, slot: InlineBox::new(40.0, 16.0), child: 9 }];
    assert_eq!(mix_inline_boxes(base_key, &with_box), mix_inline_boxes(base_key, &with_child_9));

    // Empty inline boxes measure bit-identically to measure / measure_with.
    assert_eq!(measure(body, &[], style, Some(180.0)), measure_inline(body, &[], &[], style, Some(180.0)));
    let opts = RichLayoutOptions::new().wrap_anywhere().align(Alignment::Center);
    assert_eq!(
        measure_with(body, &[], style, Some(120.0), opts),
        measure_inline_with(body, &[], &[], style, Some(120.0), opts),
    );

    // Layout with empty inline_boxes is bit-identical to layout_rich.
    let mut ts = TextSystem::default();
    let plain = ts.layout_rich(body, &[], style, 2.0, Some(220.0));
    let empty_inline = lay(&mut ts, body, &[], style, 2.0, Some(220.0), RichLayoutOptions::default());
    assert_eq!(plain.width().to_bits(), empty_inline.width().to_bits());
    assert_eq!(plain.full_width().to_bits(), empty_inline.full_width().to_bits());
    assert_eq!(plain.height().to_bits(), empty_inline.height().to_bits());
    assert_eq!(plain.len(), empty_inline.len());
}

#[test]
fn inline_box_clamps_negative_and_non_finite_values() {
    let bad = InlineBox::new(-10.0, f32::NAN).baseline(f32::INFINITY);
    assert_eq!(bad.width(), 0.0);
    assert_eq!(bad.height(), 0.0);
    assert_eq!(bad.baseline_offset(), Some(0.0));

    let neg_base = InlineBox::new(f32::NEG_INFINITY, -0.5).baseline(-4.0);
    assert_eq!(neg_base.width(), 0.0);
    assert_eq!(neg_base.height(), 0.0);
    assert_eq!(neg_base.baseline_offset(), Some(0.0));

    let nan_base = InlineBox::new(20.0, 12.0).baseline(f32::NAN);
    assert_eq!(nan_base.baseline_offset().unwrap().to_bits(), 0.0_f32.to_bits());
    let neg_zero = InlineBox::new(20.0, 12.0).baseline(-0.0);
    assert_eq!(neg_zero.baseline_offset().unwrap().to_bits(), 0.0_f32.to_bits());

    // Huge finite dimension never produces NaN/Inf in layout.
    let huge = InlineBox::new(f32::MAX, 16.0);
    let (w, h) = measure_inline("a b", &[], &[(1, huge)], TextStyle::new(14.0, 400.0), Some(200.0));
    assert!(w.is_finite() && h.is_finite());
}

#[test]
fn all_inline_align_variants_and_custom_baseline_position_correctly() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let body = "Open  now";

    let run = |ts: &mut TextSystem, slot: InlineBox| {
        let boxes = [InlineBoxRun { at: 5, slot, child: 0 }];
        let l = lay(ts, body, &boxes, style, scale, None, RichLayoutOptions::default());
        let line = l.get(0).unwrap();
        let m = line.metrics();
        let placed = positioned_boxes(&l);
        assert_eq!(placed.len(), 1);
        (l, m, placed[0].1)
    };

    // Baseline (default): bottom of box sits on line baseline.
    let (_, m_base, b_base) = run(&mut ts, InlineBox::new(20.0, 12.0));
    assert!(
        ((b_base.y + b_base.height) - m_base.baseline).abs() <= 1.0,
        "default Baseline sits on line baseline: y={} h={} baseline={}",
        b_base.y,
        b_base.height,
        m_base.baseline
    );

    // Custom baseline(6.0) on 12pt box: midpoint sits on line baseline (6pt above, 6pt below).
    let (_, m_cb, b_cb) = run(&mut ts, InlineBox::new(20.0, 12.0).baseline(6.0));
    assert!(
        ((b_cb.y + 6.0 * scale) - m_cb.baseline).abs() <= 1.0,
        "custom baseline sits at y + baseline*scale: y={} baseline={}",
        b_cb.y,
        m_cb.baseline
    );
    assert!(b_cb.y > b_base.y, "lowering box baseline pushes box down relative to default bottom baseline");

    // TextTop sits higher than TextBottom for a small box.
    let (_, _, b_top) = run(&mut ts, InlineBox::new(20.0, 8.0).align(InlineAlign::TextTop));
    let (_, _, b_bot) = run(&mut ts, InlineBox::new(20.0, 8.0).align(InlineAlign::TextBottom));
    assert!(b_top.y < b_bot.y, "TextTop ({}) must sit above TextBottom ({})", b_top.y, b_bot.y);

    // Middle sits between TextTop and TextBottom.
    let (_, _, b_mid) = run(&mut ts, InlineBox::new(20.0, 8.0).align(InlineAlign::Middle));
    assert!(
        b_top.y < b_mid.y && b_mid.y < b_bot.y,
        "Middle ({}) must sit between TextTop ({}) and TextBottom ({})",
        b_mid.y,
        b_top.y,
        b_bot.y
    );

    // TextCenter centres a taller box symmetrically around the font's ascent/descent box.
    let plain = ts.layout_rich(body, &[], style, scale, None);
    let plain_h = plain.height();
    let (l_tall, m_tall, b_tall) = run(&mut ts, InlineBox::new(24.0, 36.0).align(InlineAlign::TextCenter));
    assert!(l_tall.height() > plain_h + 10.0, "taller TextCenter box grows line height: {} vs {}", l_tall.height(), plain_h);
    let above_baseline = m_tall.baseline - b_tall.y;
    let below_baseline = (b_tall.y + b_tall.height) - m_tall.baseline;
    assert!(
        above_baseline > 0.0 && below_baseline > 0.0 && (above_baseline - below_baseline).abs() < style.size * scale,
        "TextCenter splits tall box symmetrically around text: above={above_baseline} below={below_baseline}"
    );
}

#[test]
fn box_wraps_whole_and_never_splits() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let body = "Open  now";
    let slot = InlineBox::new(80.0, 16.0).align(InlineAlign::TextCenter);
    let boxes = [InlineBoxRun { at: 5, slot, child: 0 }];

    // Wide enough for one line.
    let wide = lay(&mut ts, body, &boxes, style, 1.0, Some(300.0), RichLayoutOptions::default());
    assert_eq!(wide.len(), 1);
    let p_wide = positioned_boxes(&wide);
    assert_eq!(p_wide.len(), 1);
    assert_eq!(p_wide[0].0, 0);
    assert!((p_wide[0].1.width - 80.0).abs() < 0.01);

    // Narrower than "Open " + 80pt: box moves whole onto line 1.
    let open_w = measure("Open ", &[], style, None).0;
    let cap = open_w + 40.0; // enough for "Open " and half the box, not the whole box
    let wrapped = lay(&mut ts, body, &boxes, style, 1.0, Some(cap), RichLayoutOptions::default());
    assert!(wrapped.len() >= 2, "expected wrap onto second line, got {} lines", wrapped.len());
    let p_wrap = positioned_boxes(&wrapped);
    assert_eq!(p_wrap.len(), 1);
    assert_eq!(p_wrap[0].0, 1, "box must move whole to line 1");
    assert!((p_wrap[0].1.width - 80.0).abs() < 0.01, "box width stays atomic");
}

#[test]
fn trailing_end_offset_empty_string_multiple_and_out_of_order_boxes() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Trailing box at at == text.len() (e.g. external-link arrow).
    let link = "Docs";
    let arrow = InlineBox::new(12.0, 12.0).align(InlineAlign::TextCenter);
    let (plain_w, _) = measure(link, &[], style, None);
    let (with_w, _) = measure_inline(link, &[], &[(link.len(), arrow)], style, None);
    assert!((with_w - plain_w - 12.0).abs() <= 0.5, "trailing box adds width: {plain_w} -> {with_w}");

    // Empty string with an inline box reserves the box's exact room.
    let solo = InlineBox::new(48.0, 28.0);
    let l_empty = lay(
        &mut ts,
        "",
        &[InlineBoxRun { at: 0, slot: solo, child: 0 }],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    let p_empty = positioned_boxes(&l_empty);
    assert_eq!(p_empty.len(), 1);
    assert!((p_empty[0].1.width - 48.0).abs() < 0.01);
    assert!((p_empty[0].1.height - 28.0).abs() < 0.01);
    let (ew, eh) = measure_inline("", &[], &[(0, solo)], style, None);
    assert!((ew - 48.0).abs() <= 0.5 && eh >= 28.0, "empty string measure: ({ew}, {eh})");

    // Multiple boxes supplied out of order still lay out in logical order with preserved ids.
    let body = "A B C";
    let boxes = [
        InlineBoxRun { at: 4, slot: InlineBox::new(20.0, 14.0), child: 1 },
        InlineBoxRun { at: 2, slot: InlineBox::new(30.0, 14.0), child: 0 },
    ];
    let l_multi = lay(&mut ts, body, &boxes, style, 1.0, None, RichLayoutOptions::default());
    let placed = positioned_boxes(&l_multi);
    assert_eq!(placed.len(), 2);
    let b0 = &placed.iter().find(|(_, b)| b.id == INLINE_BOX).unwrap().1;
    let b1 = &placed.iter().find(|(_, b)| b.id == (INLINE_BOX | 1)).unwrap().1;
    assert!(b1.x < b0.x, "box at byte 2 ({}) precedes box at byte 4 ({})", b1.x, b0.x);

    // Out-of-bounds and mid-UTF-8-char offsets are silently ignored.
    let utf8 = "café";
    let invalid = [
        InlineBoxRun { at: 4, slot: InlineBox::new(20.0, 14.0), child: 0 }, // inside 'é' (bytes 3..5)
        InlineBoxRun { at: 99, slot: InlineBox::new(20.0, 14.0), child: 1 },
    ];
    let l_inv = lay(&mut ts, utf8, &invalid, style, 1.0, None, RichLayoutOptions::default());
    assert!(positioned_boxes(&l_inv).is_empty());
}

#[test]
fn rtl_text_places_inline_box_in_visual_order() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    // Hebrew "שלום  עולם" with box between the two words.
    let rtl = "שלום  עולם";
    let mid = "שלום ".len();
    let slot = InlineBox::new(32.0, 16.0).align(InlineAlign::TextCenter);
    let boxes = [InlineBoxRun { at: mid as u32, slot, child: 0 }];
    let opts = RichLayoutOptions::new().direction(Direction::Rtl);
    let l = lay(&mut ts, rtl, &boxes, style, 1.0, Some(240.0), opts);
    let placed = positioned_boxes(&l);
    assert_eq!(placed.len(), 1);
    let b = &placed[0].1;
    assert!((b.width - 32.0).abs() < 0.01);
    // In RTL with width 240, the line aligns to the right edge so the box sits in the right half.
    assert!(b.x > 100.0 && b.x + b.width <= 240.5, "RTL box visual x={}..{}", b.x, b.x + b.width);

    // Clicking inside the RTL inline box snaps cleanly to its byte index.
    let hit = cursor_from_point(&l, b.x + b.width * 0.5, b.y + b.height * 0.5);
    assert_eq!(hit.index(), mid);
}

#[test]
fn caret_hit_test_and_selection_pass_over_inline_box_like_inline_block() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let body = "Open  and edit";
    let slot = InlineBox::new(50.0, 16.0).align(InlineAlign::TextCenter);
    let boxes = [InlineBoxRun { at: 5, slot, child: 0 }];
    let l = lay(&mut ts, body, &boxes, style, 1.0, None, RichLayoutOptions::default());
    let placed = positioned_boxes(&l);
    assert_eq!(placed.len(), 1);
    let b = &placed[0].1;

    // Clicking anywhere inside the inline box snaps cleanly to byte 5.
    for frac in [0.1, 0.5, 0.9] {
        let c = cursor_from_point(&l, b.x + b.width * frac, b.y + b.height * 0.5);
        assert_eq!(c.index(), 5, "click at frac {frac} inside inline box snaps to ib.index");
    }

    // Selection range across byte 5 highlights glyphs before and after, skipping the box's interior.
    let sel = range_boxes(&l, 0, body.len(), true);
    assert_eq!(sel.len(), 2, "selection splits cleanly around the atomic inline box: {sel:?}");
    assert!(sel[0].0.x1 <= (b.x) + 1.0, "left selection stops at box start: {:?} vs {}", sel[0].0, b.x);
    assert!(sel[1].0.x0 >= (b.x + b.width) - 1.0, "right selection starts after box: {:?} vs {}", sel[1].0, b.x + b.width);

    // Link range_boxes(..., false) also excludes the inline box and keeps exact glyph bounds.
    let link_left = range_boxes(&l, 0, 4, false);
    assert_eq!(link_left.len(), 1);
    assert!(link_left[0].0.x1 <= (b.x));
    let link_right = range_boxes(&l, 6, 9, false);
    assert_eq!(link_right.len(), 1);
    assert!(link_right[0].0.x0 >= (b.x + b.width));

    // Caret geometry at byte 5 is finite and sits at the box boundary.
    let cur = crate::Cursor::from_byte_index(&l, 5, crate::Affinity::Downstream);
    let bb = cursor_geometry(&cur, &l, 1.5);
    assert!(bb.x0.is_finite() && (bb.x0 - (b.x)).abs() <= 1.5);

    // Box-only empty string: clicking left, inside, or right of the box stays at byte 0 without panicking.
    let l_solo = lay(
        &mut ts,
        "",
        &[InlineBoxRun { at: 0, slot, child: 0 }],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(cursor_from_point(&l_solo, -5.0, 5.0).index(), 0);
    assert_eq!(cursor_from_point(&l_solo, 25.0, 5.0).index(), 0);
    assert_eq!(cursor_from_point(&l_solo, 999.0, 5.0).index(), 0);
}

#[test]
fn measure_inline_matches_layout_to_the_bit() {
    let style = TextStyle::new(14.0, 400.0);
    let body = "Open  and check  done";
    let b0 = InlineBox::new(64.0, 18.0).align(InlineAlign::TextCenter);
    let b1 = InlineBox::new(16.0, 24.0).align(InlineAlign::Baseline);
    let pairs = [(5, b0), (16, b1)];
    let runs = [
        InlineBoxRun { at: 5, slot: b0, child: 0 },
        InlineBoxRun { at: 16, slot: b1, child: 1 },
    ];
    let mut ts = TextSystem::default();
    for max_w in [None, Some(220.0), Some(110.0), Some(0.0)] {
        let measured = crate::lend(&mut ts, || measure_inline(body, &[], &pairs, style, max_w));
        let input = TextInput {
            content: body,
            spans: &[],
            blocks: &[],
            code_block: crate::CodeBlockLayout::DEFAULT,
            pills: &[],
            span_boxes: &[],
            inline_boxes: &runs,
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
            dir: crate::TextDir::Auto, language: None,
        };
        let laid = ts.layout_for_spec(&input, 1.0, max_w, Alignment::Start);
        let w = text_width(if max_w.is_some() { laid.width() } else { laid.full_width() });
        let h = spec_height(&laid, style, 1.0, true);
        assert_eq!(measured.0.to_bits(), w.to_bits(), "width parity at max_w={max_w:?}");
        assert_eq!(measured.1.to_bits(), h.to_bits(), "height parity at max_w={max_w:?}");
    }
}

#[test]
fn replaced_zero_advance_inline_box_included_in_selection_range_boxes_only() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let slot = InlineBox::new(54.0, 18.0).align(InlineAlign::TextCenter);

    // Standalone U+2060 and LRI/PDI-isolated U+2060 (matching shortcut-only Markdown spans).
    for (label, body, at) in [
        ("bare", "\u{2060}", 0usize),
        ("isolated", "\u{2066}\u{2060}\u{2069}", "\u{2066}".len()),
    ] {
        let ph_end = at + "\u{2060}".len();
        let l = lay(&mut ts, body, &[InlineBoxRun { at: at as u32, slot, child: 0 }], style, 1.0, None, RichLayoutOptions::default());
        let placed = positioned_boxes(&l);
        let b = &placed[0].1;

        let sel = range_boxes(&l, at, ph_end, true);
        assert_eq!(sel.len(), 1, "{label}: selection must cover replaced inline box: {sel:?}");
        assert!((sel[0].0.x0 - (b.x)).abs() < 0.5 && (sel[0].0.x1 - (b.x + b.width)).abs() < 0.5, "{label}: {sel:?} vs {b:?}");
        assert!(sel[0].0.y0 <= (b.y) + 0.5 && sel[0].0.y1 >= (b.y + b.height) - 0.5, "{label}: {sel:?} vs {b:?}");

        let partial = range_boxes(&l, at + 1, ph_end, true);
        assert_eq!(partial.len(), 1, "{label}: partial byte overlap must include replaced inline box");

        assert!(range_boxes(&l, at, ph_end, false).is_empty(), "{label}: pill_boxes=false must exclude INLINE_BOX so decorations don't double-strike");
        assert!(range_boxes(&l, 0, body.len(), false).is_empty(), "{label}: full pill_boxes=false must stay empty");
    }

    // Embedded in surrounding text: selection spans the keycap while pill_boxes=false skips it.
    let body = "Press \u{2066}\u{2060}\u{2069} now";
    let at = "Press \u{2066}".len();
    let ph_end = at + "\u{2060}".len();
    let l = lay(&mut ts, body, &[InlineBoxRun { at: at as u32, slot, child: 0 }], style, 1.0, None, RichLayoutOptions::default());
    let placed = positioned_boxes(&l);
    let b = &placed[0].1;

    let chip_only = range_boxes(&l, at, ph_end, true);
    assert_eq!(chip_only.len(), 1);
    assert!((chip_only[0].0.x1 - chip_only[0].0.x0 - (b.width)).abs() < 0.5);
    assert!(range_boxes(&l, at, ph_end, false).is_empty());

    let before = range_boxes(&l, 0, at, true);
    assert!(before.iter().all(|(r, _)| r.x1 <= (b.x) + 0.5), "before range must not include box: {before:?}");
    let after = range_boxes(&l, ph_end, body.len(), true);
    assert!(after.iter().all(|(r, _)| r.x0 >= (b.x + b.width) - 0.5), "after range must not include box: {after:?}");

    let all_sel = range_boxes(&l, 0, body.len(), true);
    assert_eq!(all_sel.len(), 1, "full selection merges seamlessly across replaced inline box: {all_sel:?}");
    assert!(all_sel[0].0.x0 <= (b.x) && all_sel[0].0.x1 >= (b.x + b.width));

    let all_deco = range_boxes(&l, 0, body.len(), false);
    assert_eq!(all_deco.len(), 2, "pill_boxes=false splits around replaced inline box: {all_deco:?}");
    assert!(all_deco[0].0.x1 <= (b.x) + 0.5 && all_deco[1].0.x0 >= (b.x + b.width) - 0.5);
}

#[allow(clippy::too_many_arguments)]
fn lay_spec(
    ts: &mut TextSystem,
    content: &str,
    inline_boxes: &[InlineBoxRun],
    style: TextStyle,
    max_width: Option<f32>,
    alignment: Alignment,
    wrap_anywhere: bool,
    pretty: bool,
    total_fit: bool,
    dir: crate::TextDir,
) -> std::rc::Rc<crate::BrokenParagraph> {
    let input = TextInput {
        content,
        spans: &[],
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[],
        span_boxes: &[],
        inline_boxes,
        line_widgets: &[],
        no_wrap_ranges: &[],
        span_styles: &[],
        element_features: &[],
        mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
        line_height_mode: crate::LineHeightMode::Relative,
        text_indent: 0.0,
        hanging_indent: crate::HangingIndent::None,
        line_layouts: &[],
        style,
        shape_key: None,
        wrap_anywhere,
        pretty,
        total_fit,
        redacted: false,
        masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
        by_line: false,
        by_paragraph: false,
        dir, language: None,
    };
    ts.layout_for_spec(&input, 1.0, max_width, alignment)
}

fn line_of_byte(layout: &crate::BrokenParagraph, byte: usize) -> usize {
    layout
        .lines()
        .enumerate()
        .find_map(|(li, line)| {
            let r = line.text_range();
            (r.start <= byte && byte < r.end).then_some(li)
        })
        .unwrap_or_else(|| panic!("byte {byte} not found in any line of layout (len={})", layout.len()))
}

#[test]
fn inline_box_size_locks_and_keep_with_cache_keys() {
    assert_eq!(std::mem::size_of::<InlineBox>(), 20);
    assert_eq!(std::mem::size_of::<InlineBoxRun>(), 28);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::engine::InlineBox>(), 48);
    assert_eq!(std::mem::size_of::<crate::engine::breaker::BreakerCursor>(), 48);

    let style = TextStyle::new(14.0, 400.0);
    let base = shape_key("prev In the beginning", &[], style, 1.0, false, &[]);
    let plain = [InlineBoxRun { at: 5, slot: InlineBox::new(20.0, 14.0), child: 0 }];
    let next = [InlineBoxRun { at: 5, slot: InlineBox::new(20.0, 14.0).keep_with_next(true), child: 0 }];
    let prev = [InlineBoxRun { at: 5, slot: InlineBox::new(20.0, 14.0).keep_with_prev(true), child: 0 }];
    let both = [InlineBoxRun {
        at: 5,
        slot: InlineBox::new(20.0, 14.0).keep_with_prev(true).keep_with_next(true),
        child: 0,
    }];

    let k_plain = mix_inline_boxes(base, &plain);
    let k_next = mix_inline_boxes(base, &next);
    let k_prev = mix_inline_boxes(base, &prev);
    let k_both = mix_inline_boxes(base, &both);
    assert_ne!(k_plain, k_next);
    assert_ne!(k_plain, k_prev);
    assert_ne!(k_plain, k_both);
    assert_ne!(k_next, k_prev);
    assert_ne!(k_next, k_both);
    assert_ne!(k_prev, k_both);
}

#[test]
fn keep_with_next_width_sweep_glues_box_to_following_word() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let slot_keep = InlineBox::new(24.0, 16.0).keep_with_next(true);
    let slot_plain = InlineBox::new(24.0, 16.0);
    let modes = [
        ("greedy", Alignment::Start, false, false, false),
        ("pretty", Alignment::Start, false, true, false),
        ("justify", Alignment::Justify, false, false, true),
        ("wrap_anywhere", Alignment::Start, true, false, false),
    ];

    // Attached, ASCII-space, tab, and ideographic-space separated ("prev [2]<ws>In...").
    for (case_label, body, box_at, next_byte, check_plain_orphan) in [
        ("attached", "prev In the beginning there was light", 5usize, 5usize, true),
        ("spaced", "prev  In the beginning there was light", 5usize, 6usize, true),
        ("tabbed", "prev \tIn the beginning there was light", 5usize, 6usize, false),
        ("ideographic", "prev \u{3000}In the beginning there was light", 5usize, 5 + '\u{3000}'.len_utf8(), false),
    ] {
        let keep_run = [InlineBoxRun { at: box_at as u32, slot: slot_keep, child: 0 }];
        if check_plain_orphan {
            let plain_run = [InlineBoxRun { at: box_at as u32, slot: slot_plain, child: 0 }];
            let mut saw_orphan_without_flag = false;
            for w in (1..=240).rev() {
                let l = lay_spec(&mut ts, body, &plain_run, style, Some(w as f32), Alignment::Start, false, false, false, crate::TextDir::Auto);
                if positioned_boxes(&l)[0].0 != line_of_byte(&l, next_byte) {
                    saw_orphan_without_flag = true;
                    break;
                }
            }
            assert!(saw_orphan_without_flag, "{case_label}: expected plain box to orphan at some width");
        }

        for (mode, align, wrap_any, pretty, total_fit) in modes {
            let mut widths: Vec<f32> = (1..=240).rev().step_by(3).map(|w| w as f32).collect();
            widths.push(1.0);
            widths.push(0.0);
            for w in widths {
                let l = lay_spec(&mut ts, body, &keep_run, style, Some(w), align, wrap_any, pretty, total_fit, crate::TextDir::Auto);
                let placed = positioned_boxes(&l);
                assert_eq!(placed.len(), 1, "{case_label}/{mode} w={w}");
                assert_eq!(
                    placed[0].0,
                    line_of_byte(&l, next_byte),
                    "{case_label}/{mode} w={w}: keep_with_next box orphaned from following word",
                );
            }
        }
    }

    // Explicit newline after keep_with_next still breaks normally.
    let nl_run = [InlineBoxRun { at: 5, slot: slot_keep, child: 0 }];
    let nl = lay_spec(&mut ts, "prev \nIn", &nl_run, style, Some(200.0), Alignment::Start, false, false, false, crate::TextDir::Auto);
    assert_eq!(nl.len(), 2);
    assert_eq!(positioned_boxes(&nl)[0].0, 0);
    assert_eq!(line_of_byte(&nl, 6), 1);
}

#[test]
fn keep_with_prev_width_sweep_glues_box_to_preceding_word() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let slot_keep = InlineBox::new(18.0, 14.0).keep_with_prev(true);
    let slot_plain = InlineBox::new(18.0, 14.0);
    let modes = [
        ("greedy", Alignment::Start, false, false, false),
        ("pretty", Alignment::Start, false, true, false),
        ("justify", Alignment::Justify, false, false, true),
        ("wrap_anywhere", Alignment::Start, true, false, false),
    ];

    // Attached, ASCII-space, tab, and ideographic-space separated across ALL 4 modes (incl. wrap_anywhere).
    for (case_label, body, box_at, check_plain_break) in [
        ("attached", "see word next paragraph tail", 8usize, true),
        ("spaced", "see word  next paragraph tail", 9usize, false),
        ("tabbed", "see word\t next paragraph tail", 9usize, false),
        ("ideographic", "see word\u{3000} next paragraph tail", 8 + '\u{3000}'.len_utf8(), false),
    ] {
        let keep_run = [InlineBoxRun { at: box_at as u32, slot: slot_keep, child: 0 }];
        if check_plain_break {
            let plain_run = [InlineBoxRun { at: box_at as u32, slot: slot_plain, child: 0 }];
            let mut saw_break_without_flag = false;
            for w in (1..=240).rev() {
                let l = lay_spec(&mut ts, body, &plain_run, style, Some(w as f32), Alignment::Start, false, false, false, crate::TextDir::Auto);
                if positioned_boxes(&l)[0].0 != line_of_byte(&l, 7) {
                    saw_break_without_flag = true;
                    break;
                }
            }
            assert!(saw_break_without_flag, "{case_label}: plain trailing box should wrap away from 'word'");
        }

        for (mode, align, wrap_any, pretty, total_fit) in modes {
            let mut widths: Vec<f32> = (1..=240).rev().step_by(3).map(|w| w as f32).collect();
            widths.push(1.0);
            widths.push(0.0);
            for w in widths {
                let l = lay_spec(&mut ts, body, &keep_run, style, Some(w), align, wrap_any, pretty, total_fit, crate::TextDir::Auto);
                let placed = positioned_boxes(&l);
                assert_eq!(placed.len(), 1, "{case_label}/{mode} w={w}");
                assert_eq!(
                    placed[0].0,
                    line_of_byte(&l, 7),
                    "{case_label}/{mode} w={w}: keep_with_prev box separated from preceding word",
                );
            }
        }
    }

    // Adjacent boxes "[a][1]": keep_with_prev box never splits away from preceding positive-width box.
    let pair_body = "see  next paragraph tail";
    let pair_runs = [
        InlineBoxRun { at: 4, slot: InlineBox::new(22.0, 14.0), child: 0 },
        InlineBoxRun { at: 4, slot: slot_keep, child: 1 },
    ];
    for (mode, align, wrap_any, pretty, total_fit) in modes {
        let mut widths: Vec<f32> = (1..=240).rev().step_by(3).map(|w| w as f32).collect();
        widths.push(1.0);
        widths.push(0.0);
        for w in widths {
            let l = lay_spec(&mut ts, pair_body, &pair_runs, style, Some(w), align, wrap_any, pretty, total_fit, crate::TextDir::Auto);
            let placed = positioned_boxes(&l);
            assert_eq!(placed.len(), 2, "pair/{mode} w={w}");
            assert_eq!(
                placed[0].0, placed[1].0,
                "pair/{mode} w={w}: keep_with_prev box [1] orphaned from preceding box [a]",
            );
        }
    }
}

#[test]
fn zero_width_inline_box_is_break_transparent_at_every_boundary() {
    let mut ts = TextSystem::default();
    // Use the embedded proportional font (Inter) so pretty_wrap and total_fit are both active.
    let style = TextStyle::new(14.0, 400.0);
    let body = "alpha beta supercalifragilistic gamma delta epsilon zeta end";
    let zero = InlineBox::new(0.0, 0.0);

    let cases = [
        ("greedy_narrow", Some(95.0), Alignment::Start, false, false, false),
        ("min_content", Some(0.0), Alignment::Start, false, false, false),
        ("total_fit", Some(150.0), Alignment::Justify, false, false, true),
        ("pretty", Some(150.0), Alignment::Start, false, true, false),
        ("wrap_anywhere", Some(60.0), Alignment::Start, true, false, false),
    ];

    for (label, max_w, align, wrap_any, pretty, total_fit) in cases {
        let base = lay_spec(&mut ts, body, &[], style, max_w, align, wrap_any, pretty, total_fit, crate::TextDir::Auto);
        let base_ranges: Vec<_> = base.lines().map(|l| l.text_range()).collect();
        for at in body.char_indices().map(|(i, _)| i).chain(std::iter::once(body.len())) {
            let runs = [InlineBoxRun { at: at as u32, slot: zero, child: 0 }];
            let laid = lay_spec(&mut ts, body, &runs, style, max_w, align, wrap_any, pretty, total_fit, crate::TextDir::Auto);
            let ranges: Vec<_> = laid.lines().map(|l| l.text_range()).collect();
            assert_eq!(ranges, base_ranges, "{label} at={at}: line ranges diverged from plain text");
            assert_eq!(
                laid.width().to_bits(),
                base.width().to_bits(),
                "{label} at={at}: width {} vs base {}",
                laid.width(),
                base.width(),
            );
            assert_eq!(positioned_boxes(&laid).len(), 1, "{label} at={at}: zero-width box missing");
        }
    }

    // Kerning ("AV"), ligature ("fi"), and CRLF ("\r\n") remain completely unsplit.
    let caret_slot = InlineBox::new(0.0, 14.0);
    for pair in ["AV", "fi"] {
        let plain = lay_spec(&mut ts, pair, &[], style, None, Alignment::Start, false, false, false, crate::TextDir::Auto);
        let with_zero = lay_spec(
            &mut ts,
            pair,
            &[InlineBoxRun { at: 1, slot: caret_slot, child: 0 }],
            style,
            None,
            Alignment::Start,
            false,
            false,
            false,
            crate::TextDir::Auto,
        );
        assert_eq!(with_zero.width().to_bits(), plain.width().to_bits(), "{pair}: kerning/ligature width must stay bit-identical");
        assert_eq!(with_zero.full_width().to_bits(), plain.full_width().to_bits(), "{pair}: full_width must stay bit-identical");
        let b = positioned_boxes(&with_zero)[0];
        assert!(b.1.x > 0.0 && b.1.x < plain.width(), "{pair}: zero-width box must sit strictly inside run: x={} w={}", b.1.x, plain.width());
    }
    let crlf_plain = lay_spec(&mut ts, "alpha\r\nbeta", &[], style, Some(200.0), Alignment::Start, false, false, false, crate::TextDir::Auto);
    let crlf_mid = lay_spec(
        &mut ts,
        "alpha\r\nbeta",
        &[InlineBoxRun { at: 6, slot: caret_slot, child: 0 }],
        style,
        Some(200.0),
        Alignment::Start,
        false,
        false,
        false,
        crate::TextDir::Auto,
    );
    assert_eq!(crlf_plain.len(), 2);
    assert_eq!(crlf_mid.len(), 2, "zero-width box between \\r and \\n must produce 1 explicit break, not 2");
    assert_eq!(
        crlf_mid.lines().map(|l| l.text_range()).collect::<Vec<_>>(),
        crlf_plain.lines().map(|l| l.text_range()).collect::<Vec<_>>(),
    );
    assert_eq!(positioned_boxes(&crlf_mid)[0].0, 0);

    // RTL parity sweep at every UTF-8 char boundary.
    let rtl_body = "שלום עולם טוב";
    let rtl_dir = crate::TextDir::Fixed(crate::Flow::Rtl);
    let rtl_base = lay_spec(&mut ts, rtl_body, &[], style, Some(55.0), Alignment::Start, false, false, false, rtl_dir);
    let rtl_ranges: Vec<_> = rtl_base.lines().map(|l| l.text_range()).collect();
    assert!(rtl_ranges.len() >= 2, "RTL test string should wrap");
    for at in rtl_body.char_indices().map(|(i, _)| i).chain(std::iter::once(rtl_body.len())) {
        let runs = [InlineBoxRun { at: at as u32, slot: zero, child: 0 }];
        let laid = lay_spec(&mut ts, rtl_body, &runs, style, Some(55.0), Alignment::Start, false, false, false, rtl_dir);
        let ranges: Vec<_> = laid.lines().map(|l| l.text_range()).collect();
        assert_eq!(ranges, rtl_ranges, "RTL at={at}: line ranges diverged from plain RTL");
        assert_eq!(positioned_boxes(&laid).len(), 1, "RTL at={at}: zero-width box missing");
    }

    // Caret affinity at soft wrap: "alpha| beta" stays on line 0; "alpha |beta" moves to line 1.
    let pair = "alpha beta";
    let w_alpha = measure("alpha", &[], style, None).0;
    let w_both = measure(pair, &[], style, None).0;
    let wrap_w = (w_alpha + w_both) * 0.5;

    let before_sp = lay_spec(
        &mut ts,
        pair,
        &[InlineBoxRun { at: 5, slot: caret_slot, child: 0 }],
        style,
        Some(wrap_w),
        Alignment::Start,
        false,
        false,
        false,
        crate::TextDir::Auto,
    );
    assert_eq!(before_sp.len(), 2);
    let b_end = positioned_boxes(&before_sp)[0];
    assert_eq!(b_end.0, 0, "\"alpha| beta\" caret stays at end of line 0");
    assert!(b_end.1.x > 1.0, "\"alpha| beta\" sits after 'alpha': x={}", b_end.1.x);

    let after_sp = lay_spec(
        &mut ts,
        pair,
        &[InlineBoxRun { at: 6, slot: caret_slot, child: 0 }],
        style,
        Some(wrap_w),
        Alignment::Start,
        false,
        false,
        false,
        crate::TextDir::Auto,
    );
    assert_eq!(after_sp.len(), 2);
    let b_start = positioned_boxes(&after_sp)[0];
    assert_eq!(b_start.0, 1, "\"alpha |beta\" caret moves to start of line 1");
    assert!(b_start.1.x <= 1.0, "\"alpha |beta\" sits at start of line 1: x={}", b_start.1.x);
}

#[test]
fn zero_width_caret_adjacent_to_positive_width_box_and_keep_with_shaping() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let badge = InlineBox::new(28.0, 16.0);
    let caret = InlineBox::new(0.0, 14.0);

    // Caret AFTER positive-width box at same byte index (mid-text and end-of-text):
    // must resolve to the trailing edge of the positive-width box.
    for (label, body, at) in [("mid_text", "hello world", 5u32), ("end_text", "hello", 5u32)] {
        let after = lay_spec(
            &mut ts,
            body,
            &[
                InlineBoxRun { at, slot: badge, child: 0 },
                InlineBoxRun { at, slot: caret, child: 1 },
            ],
            style,
            Some(240.0),
            Alignment::Start,
            false,
            false,
            false,
            crate::TextDir::Auto,
        );
        let placed = positioned_boxes(&after);
        let b_pos = placed.iter().find(|(_, b)| b.id == INLINE_BOX).expect("badge").1;
        let c_pos = placed.iter().find(|(_, b)| b.id == (INLINE_BOX | 1)).expect("caret").1;
        assert!(
            (c_pos.x - (b_pos.x + b_pos.width)).abs() < 0.01,
            "{label}: caret after badge must sit at badge trailing edge ({} + {} = {}), got {}",
            b_pos.x,
            b_pos.width,
            b_pos.x + b_pos.width,
            c_pos.x,
        );

        // Caret BEFORE positive-width box at same byte index sits at badge leading edge.
        let before = lay_spec(
            &mut ts,
            body,
            &[
                InlineBoxRun { at, slot: caret, child: 0 },
                InlineBoxRun { at, slot: badge, child: 1 },
            ],
            style,
            Some(240.0),
            Alignment::Start,
            false,
            false,
            false,
            crate::TextDir::Auto,
        );
        let placed_b = positioned_boxes(&before);
        let c_before = placed_b.iter().find(|(_, b)| b.id == INLINE_BOX).expect("caret").1;
        let b_after = placed_b.iter().find(|(_, b)| b.id == (INLINE_BOX | 1)).expect("badge").1;
        assert!(
            (c_before.x - b_after.x).abs() < 0.01,
            "{label}: caret before badge must sit at badge leading edge {}, got {}",
            b_after.x,
            c_before.x,
        );
    }

    // Zero-width box WITH keep_with_next(true) still never splits kerning, ligatures, or CRLF,
    // while still gluing across spaces when wrapping.
    let zero_keep_next = InlineBox::new(0.0, 14.0).keep_with_next(true);
    for pair in ["AV", "fi"] {
        let plain = lay_spec(&mut ts, pair, &[], style, None, Alignment::Start, false, false, false, crate::TextDir::Auto);
        let laid = lay_spec(
            &mut ts,
            pair,
            &[InlineBoxRun { at: 1, slot: zero_keep_next, child: 0 }],
            style,
            None,
            Alignment::Start,
            false,
            false,
            false,
            crate::TextDir::Auto,
        );
        assert_eq!(laid.width().to_bits(), plain.width().to_bits(), "{pair}: zero-width keep_with_next must not split shaping");
        let b = positioned_boxes(&laid)[0];
        assert!(b.1.x > 0.0 && b.1.x < plain.width(), "{pair}: box inside run: x={}", b.1.x);
    }
    let crlf_keep = lay_spec(
        &mut ts,
        "alpha\r\nbeta",
        &[InlineBoxRun { at: 6, slot: zero_keep_next, child: 0 }],
        style,
        Some(200.0),
        Alignment::Start,
        false,
        false,
        false,
        crate::TextDir::Auto,
    );
    assert_eq!(crlf_keep.len(), 2, "zero-width keep_with_next between \\r and \\n must produce 1 explicit break, not 2");
    assert_eq!(positioned_boxes(&crlf_keep)[0].0, 0);

    // Two 28 px badges + zero-width caret at the exact same byte in a 30 px line:
    // badge 1 sits on line 0, badge 2 wraps to line 1, and the caret follows badge 2 onto line 1
    // at badge 2's trailing edge (never attaching to badge 1 on line 0).
    let two_badges = lay_spec(
        &mut ts,
        "a",
        &[
            InlineBoxRun { at: 0, slot: badge, child: 0 },
            InlineBoxRun { at: 0, slot: badge, child: 1 },
            InlineBoxRun { at: 0, slot: caret, child: 2 },
        ],
        style,
        Some(30.0),
        Alignment::Start,
        false,
        false,
        false,
        crate::TextDir::Auto,
    );
    let placed_two = positioned_boxes(&two_badges);
    let (l_b0, _) = placed_two.iter().copied().find(|(_, b)| b.id == INLINE_BOX).expect("badge 0");
    let (l_b1, b1) = placed_two.iter().copied().find(|(_, b)| b.id == (INLINE_BOX | 1)).expect("badge 1");
    let (l_c, c) = placed_two.iter().copied().find(|(_, b)| b.id == (INLINE_BOX | 2)).expect("caret");
    assert_eq!(l_b0, 0, "badge 0 stays on line 0");
    assert_eq!(l_b1, 1, "badge 1 wraps onto line 1");
    assert_eq!(l_c, l_b1, "caret after badge 1 must follow badge 1 onto line 1");
    assert!(
        (c.x - (b1.x + b1.width)).abs() < 0.01,
        "caret must sit at badge 1 trailing edge ({} + {} = {}), got {}",
        b1.x,
        b1.width,
        b1.x + b1.width,
        c.x,
    );

    // Zero-width keep_with_next(true) still glues across space ("prev | In ...").
    let glue_body = "prev  In the beginning";
    let glue_run = [InlineBoxRun { at: 5, slot: zero_keep_next, child: 0 }];
    for w in (1..=160).rev().step_by(4) {
        let l = lay_spec(&mut ts, glue_body, &glue_run, style, Some(w as f32), Alignment::Start, false, false, false, crate::TextDir::Auto);
        assert_eq!(
            positioned_boxes(&l)[0].0,
            line_of_byte(&l, 6),
            "w={w}: zero-width keep_with_next must stay on same line as 'I'",
        );
    }
}
