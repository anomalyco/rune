use crate::Affinity;
use rune_core::color::Color;

use crate::layout::hash;
use crate::layout::rich::TextInput;
use crate::{
    Alignment, Flow, PillChip, TextDir, TextLayout, TextStyle, TextSystem, cursor_from_point,
    cursor_geometry, range_boxes,
};

fn body() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn spec<'a>(content: &'a str, text_indent: f32, dir: TextDir, pretty: bool, by_paragraph: bool) -> TextInput<'a> {
    TextInput {
        content,
        spans: &[],
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[],
        span_boxes: &[],
        inline_boxes: &[],
        line_widgets: &[],
        no_wrap_ranges: &[], span_styles: &[], element_features: &[], mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS, line_height_mode: crate::LineHeightMode::Relative,
        text_indent,
        hanging_indent: crate::HangingIndent::None,
        line_layouts: &[],
        style: body(),
        shape_key: None,
        wrap_anywhere: false,
        pretty,
        total_fit: false,
        redacted: false,
        masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
        by_line: false,
        by_paragraph,
        dir, language: None,
    }
}

#[test]
fn positive_indent_shifts_only_first_line_and_shrinks_available_advance() {
    let mut ts = TextSystem::default();
    let sample = "First paragraph with enough words to wrap across multiple lines cleanly.
Second paragraph starts after an explicit newline and stays flush.";
    for scale in [1.0f32, 2.0] {
        let max_w = 200.0 * scale;
        let plain = ts.layout_for_spec(&spec(sample, 0.0, TextDir::Fixed(Flow::Ltr), false, false), scale, Some(max_w), Alignment::Start);
        let indented = ts.layout_for_spec(&spec(sample, 24.0, TextDir::Fixed(Flow::Ltr), false, false), scale, Some(max_w), Alignment::Start);

        assert!(indented.len() >= 3, "expected multiple wrapped lines");
        let l0 = indented.get(0).unwrap();
        let l1 = indented.get(1).unwrap();
        assert!((l0.metrics().indent - 24.0 * scale).abs() < 0.5);
        assert!((l0.metrics().offset - 24.0 * scale).abs() < 0.5);
        assert_eq!(l1.metrics().indent, 0.0);
        assert_eq!(l1.metrics().offset, 0.0);

        // Reduced first-line advance fits fewer or equal characters than unindented line 0, and
        // its right edge stays inside `max_w`.
        let p0 = plain.get(0).unwrap();
        assert!(l0.text_range().end <= p0.text_range().end);
        assert!(l0.metrics().offset + l0.metrics().advance - l0.metrics().hanging_advance <= max_w + 1.0);

        // Explicit `\n` paragraph stays unindented (CSS Text 3 §9.1 without `each-line`).
        let para2_byte = sample.find("Second").unwrap();
        let para2_line = indented.lines().find(|l| l.text_range().contains(&para2_byte)).unwrap();
        assert_eq!(para2_line.metrics().indent, 0.0);
        assert_eq!(para2_line.metrics().offset, 0.0);
    }
}

#[test]
fn negative_hanging_indent_pulls_line_zero_left_and_widens_first_line_advance() {
    let mut ts = TextSystem::default();
    let sample = "10:42 Ada: This compact chat message hangs its timestamp into the left padding and wraps its body cleanly.";
    for scale in [1.0f32, 2.0] {
        let max_w = 180.0 * scale;
        let plain = ts.layout_for_spec(&spec(sample, 0.0, TextDir::Fixed(Flow::Ltr), false, false), scale, Some(max_w), Alignment::Start);
        let hanging = ts.layout_for_spec(&spec(sample, -48.0, TextDir::Fixed(Flow::Ltr), false, false), scale, Some(max_w), Alignment::Start);

        assert!(hanging.len() >= 2, "expected hanging paragraph to wrap");
        let l0 = hanging.get(0).unwrap();
        let l1 = hanging.get(1).unwrap();
        assert!((l0.metrics().indent - (-48.0 * scale)).abs() < 0.5);
        assert!((l0.metrics().offset - (-48.0 * scale)).abs() < 0.5);
        assert_eq!(l1.metrics().indent, 0.0);
        assert_eq!(l1.metrics().offset, 0.0);

        // Negative text_indent widens available advance on line 0 (`max_w + 48*scale`), so line 0
        // packs strictly more text than unindented while still ending inside `max_w`.
        let p0 = plain.get(0).unwrap();
        assert!(
            l0.text_range().end > p0.text_range().end,
            "hanging line 0 must fit more text: hanging_end={} plain_end={}",
            l0.text_range().end,
            p0.text_range().end,
        );
        let right_edge = l0.metrics().offset + l0.metrics().advance - l0.metrics().hanging_advance;
        assert!(right_edge <= max_w + 1.0, "hanging line 0 right edge {right_edge} exceeded {max_w}");
    }
}

#[test]
fn rtl_mirrors_positive_and_negative_indent_to_inline_start_edge() {
    let mut ts = TextSystem::default();
    let arabic = "مرحبا بالعالم هذه فقرة عربية طويلة نسبيا تلتف عبر عدة أسطر لاختبار المسافة البادئة";
    let scale = 1.0;
    let max_w = 180.0;

    let pos = ts.layout_for_spec(&spec(arabic, 28.0, TextDir::Fixed(Flow::Rtl), false, false), scale, Some(max_w), Alignment::Start);
    let neg = ts.layout_for_spec(&spec(arabic, -28.0, TextDir::Fixed(Flow::Rtl), false, false), scale, Some(max_w), Alignment::Start);
    assert!(pos.is_rtl() && neg.is_rtl());
    assert!(pos.len() >= 2 && neg.len() >= 2);

    // Positive RTL indent shifts line 0's right (inline-start) edge inward by 28 px; line 1 ends at `max_w`.
    let p0 = pos.get(0).unwrap().metrics();
    let p1 = pos.get(1).unwrap().metrics();
    let p0_right = p0.offset + p0.advance;
    let p1_right = p1.offset + p1.advance;
    assert!((p0_right - (max_w - 28.0)).abs() < 1.5, "RTL positive indent right edge={p0_right}, expected {}", max_w - 28.0);
    assert!((p1_right - max_w).abs() < 1.5, "RTL line 1 right edge={p1_right}, expected {max_w}");

    // Negative RTL indent shifts line 0's right (inline-start) edge outward past `max_w` by 28 px,
    // fitting more characters on line 0 while keeping its visible left edge inside `>= 0`
    // (Parley hangs trailing RTL whitespace to the left by `hanging_advance`, mirroring LTR's
    // `advance - hanging_advance` at the right edge).
    let n0 = neg.get(0).unwrap().metrics();
    let n1 = neg.get(1).unwrap().metrics();
    let n0_right = n0.offset + n0.advance;
    let n0_left = n0.offset + n0.hanging_advance;
    let n1_right = n1.offset + n1.advance;
    assert!((n0_right - (max_w + 28.0)).abs() < 1.5, "RTL hanging right edge={n0_right}, expected {}", max_w + 28.0);
    assert!(
        n0_left >= -1.0,
        "RTL hanging line 0 visible left edge should stay within container: {n0_left} (offset={}, hanging_advance={})",
        n0.offset,
        n0.hanging_advance,
    );
    assert!((n1_right - max_w).abs() < 1.5, "RTL hanging line 1 right edge={n1_right}, expected {max_w}");
    assert!(neg.get(0).unwrap().text_range().end > pos.get(0).unwrap().text_range().end);
}

#[test]
fn hit_testing_caret_and_selection_boxes_on_indented_and_hanging_lines_ltr_and_rtl() {
    let mut ts = TextSystem::default();
    let ltr = "10:42 Ada: Hanging prefix sits in negative x while line two starts at zero cleanly.";
    let scale = 1.0;
    let max_w = 180.0;

    // 1. LTR hanging indent (-48).
    let hang = ts.layout_for_spec(&spec(ltr, -48.0, TextDir::Fixed(Flow::Ltr), false, false), scale, Some(max_w), Alignment::Start);
    let m0 = hang.get(0).unwrap().metrics();
    let y0 = (m0.block_min_coord + m0.block_max_coord) * 0.5;
    let c0 = crate::Cursor::from_byte_index(&hang, 0, Affinity::Downstream);
    let bb0 = cursor_geometry(&c0, &hang, 1.5);
    assert!((bb0.x0 - (-48.0)).abs() < 1.0, "LTR hanging caret at byte 0: {:?}", bb0);

    // Hit-test inside the hanging negative-x prefix hits leading bytes rather than clamping past them.
    let hit_start = cursor_from_point(&hang, -47.0, y0);
    assert_eq!(hit_start.index(), 0);
    let ada_byte = ltr.find("Ada").unwrap();
    let c_ada = crate::Cursor::from_byte_index(&hang, ada_byte, Affinity::Downstream);
    let bb_ada = cursor_geometry(&c_ada, &hang, 1.5);
    assert!(bb_ada.x0 < 0.0, "Ada should sit inside negative hanging strip: {:?}", bb_ada);
    let hit_ada = cursor_from_point(&hang, bb_ada.x0 + 1.0, y0);
    assert!(
        (hit_ada.index() as isize - ada_byte as isize).abs() <= 1,
        "expected hit near Ada ({ada_byte}), got {}",
        hit_ada.index(),
    );

    // Selection boxes across line 0 and line 1 start at -48 on line 0 and 0 on line 1.
    let boxes = range_boxes(&hang, 0, ltr.len(), false);
    assert!(boxes.len() >= 2);
    assert!((boxes[0].0.x0 - (-48.0)).abs() < 1.0, "line 0 selection box: {:?}", boxes[0].0);
    assert!(boxes[1].0.x0.abs() < 1.0, "line 1 selection box: {:?}", boxes[1].0);

    // 2. LTR positive indent (+32).
    let pos = ts.layout_for_spec(&spec(ltr, 32.0, TextDir::Fixed(Flow::Ltr), false, false), scale, Some(max_w), Alignment::Start);
    let pm0 = pos.get(0).unwrap().metrics();
    let py0 = (pm0.block_min_coord + pm0.block_max_coord) * 0.5;
    let p_bb0 = cursor_geometry(&crate::Cursor::from_byte_index(&pos, 0, Affinity::Downstream), &pos, 1.5);
    assert!((p_bb0.x0 - 32.0).abs() < 1.0);
    assert_eq!(cursor_from_point(&pos, 4.0, py0).index(), 0, "clicking in positive indent margin lands at byte 0");

    // 3. RTL hanging indent (-28).
    let arabic = "مرحبا بالعالم هذه فقرة عربية طويلة نسبيا تلتف عبر عدة أسطر";
    let rtl_hang = ts.layout_for_spec(&spec(arabic, -28.0, TextDir::Fixed(Flow::Rtl), false, false), scale, Some(max_w), Alignment::Start);
    let rm0 = rtl_hang.get(0).unwrap().metrics();
    let ry0 = (rm0.block_min_coord + rm0.block_max_coord) * 0.5;
    let r_bb0 = cursor_geometry(&crate::Cursor::from_byte_index(&rtl_hang, 0, Affinity::Downstream), &rtl_hang, 1.5);
    assert!((r_bb0.x0 - (max_w + 28.0)).abs() < 2.0, "RTL hanging byte 0 caret: {:?}", r_bb0);
    let rtl_hit_start = cursor_from_point(&rtl_hang, max_w + 27.0, ry0);
    assert_eq!(rtl_hit_start.index(), 0, "clicking right hanging edge in RTL hits byte 0");
    let rtl_boxes = range_boxes(&rtl_hang, 0, arabic.len(), false);
    assert!(rtl_boxes.len() >= 2);
    assert!((rtl_boxes[0].0.x1 - (max_w + 28.0)).abs() < 2.0, "RTL line 0 selection extends into hanging right edge: {:?}", rtl_boxes[0].0);
    assert!((rtl_boxes[1].0.x1 - max_w).abs() < 2.0, "RTL line 1 selection ends at container edge: {:?}", rtl_boxes[1].0);
}

#[test]
fn pretty_wrap_respects_positive_and_negative_first_line_indent() {
    let mut ts = TextSystem::default();
    let prose = "A short prose paragraph designed to end with a single orphan word.";
    let max_w = 190.0;

    for (indent, align) in [
        (24.0, Alignment::Start),
        (-32.0, Alignment::Start),
        (24.0, Alignment::Center),
        (-32.0, Alignment::End),
    ] {
        let laid = ts.layout_for_spec(&spec(prose, indent, TextDir::Fixed(Flow::Ltr), true, false), 1.0, Some(max_w), align);
        assert!(laid.len() >= 2);
        let l0 = laid.get(0).unwrap().metrics();
        assert!((l0.indent - indent).abs() < 0.5);
        for (i, line) in laid.lines().enumerate() {
            let m = line.metrics();
            let used = m.advance - m.hanging_advance;
            let avail = max_w - if i == 0 { indent } else { 0.0 };
            assert!(used <= avail + 1.5, "line {i} overflowed under pretty wrap (indent={indent}, align={align:?}): used={used} avail={avail}");
            if align == Alignment::End {
                assert!((m.offset + used - max_w).abs() < 2.0, "End alignment stayed anchored to max_w: offset={} used={used}", m.offset);
            }
        }
    }
}

#[test]
fn cache_key_separates_indents_and_rebreaks_without_reshaping() {
    let mut ts = TextSystem::default();
    let sample = "Rebreaking a cached paragraph across text_indent values never shapes twice.";
    let s0 = spec(sample, 0.0, TextDir::Fixed(Flow::Ltr), false, false);
    let shape = s0.fresh_shape_key(1.0);
    assert_eq!(hash::break_key(shape, None, Alignment::Start, None, 0.0, crate::HangingIndent::None), shape);
    assert_eq!(hash::break_key(shape, None, Alignment::Start, None, -0.0, crate::HangingIndent::None), shape);
    assert_ne!(hash::break_key(shape, None, Alignment::Start, None, 16.0, crate::HangingIndent::None), shape);
    assert_ne!(
        hash::break_key(shape, Some(180.0), Alignment::Start, None, 16.0, crate::HangingIndent::None),
        hash::break_key(shape, Some(180.0), Alignment::Start, None, -16.0, crate::HangingIndent::None),
    );

    let before = ts.shaped;
    let l0 = ts.layout_for_spec(&s0, 1.0, Some(180.0), Alignment::Start);
    let l_pos = ts.layout_for_spec(&spec(sample, 24.0, TextDir::Fixed(Flow::Ltr), false, false), 1.0, Some(180.0), Alignment::Start);
    let l_neg = ts.layout_for_spec(&spec(sample, -24.0, TextDir::Fixed(Flow::Ltr), false, false), 1.0, Some(180.0), Alignment::Start);
    let l0_again = ts.layout_for_spec(&s0, 1.0, Some(180.0), Alignment::Start);

    assert_eq!(ts.shaped - before, 1, "changing text_indent must rebreak without reshaping");
    assert_eq!(l0.get(0).unwrap().metrics().offset, 0.0);
    assert!((l_pos.get(0).unwrap().metrics().offset - 24.0).abs() < 0.5);
    assert!((l_neg.get(0).unwrap().metrics().offset - (-24.0)).abs() < 0.5);
    assert_eq!(l0_again.get(0).unwrap().metrics().offset, 0.0);
}

#[test]
fn edge_cases_empty_zero_negative_zero_huge_and_non_finite() {
    let mut ts = TextSystem::default();
    let max_w = 180.0;

    // Empty string with positive and negative indent stays finite and places caret at indent.
    for indent in [0.0, 24.0, -24.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let l = ts.layout_for_spec(&spec("", indent, TextDir::Fixed(Flow::Ltr), false, false), 1.0, Some(max_w), Alignment::Start);
        let bb = cursor_geometry(&crate::Cursor::from_byte_index(&l, 0, Affinity::Downstream), &l, 1.5);
        assert!(bb.x0.is_finite() && bb.x1.is_finite());
        let expected = if indent.is_finite() { indent } else { 0.0 };
        assert!((bb.x0 - expected).abs() < 0.5, "empty caret x0={} expected={expected}", bb.x0);
    }

    // 0.0 and -0.0 produce identical layouts.
    let sample = "Edge test words wrapping neatly.";
    let lz = ts.layout_for_spec(&spec(sample, 0.0, TextDir::Fixed(Flow::Ltr), false, false), 1.0, Some(100.0), Alignment::Start);
    let lnz = ts.layout_for_spec(&spec(sample, -0.0, TextDir::Fixed(Flow::Ltr), false, false), 1.0, Some(100.0), Alignment::Start);
    assert_eq!(lz.get(0).unwrap().metrics().offset, lnz.get(0).unwrap().metrics().offset);

    // Huge positive and negative indents never panic or produce NaN and still place text on line 0.
    for huge in [10_000.0, -10_000.0, 1e20, -1e20] {
        let l = ts.layout_for_spec(&spec(sample, huge, TextDir::Fixed(Flow::Ltr), true, false), 1.0, Some(120.0), Alignment::Start);
        assert!(!l.is_empty());
        let m0 = l.get(0).unwrap().metrics();
        assert!(m0.offset.is_finite() && m0.advance.is_finite() && m0.indent.is_finite());
        assert!(!l.get(0).unwrap().text_range().is_empty(), "line 0 keeps at least its first word under huge indent {huge}");
    }
}

#[test]
fn by_paragraph_indents_only_first_paragraph_and_rebreaks_on_indent_change() {
    let mut ts = TextSystem::default();
    let multi = "First paragraph wraps onto another line when narrow.
Second paragraph stays unindented.";
    let first = ts.layout_text(&spec(multi, 24.0, TextDir::Fixed(Flow::Ltr), false, true), true, 1.0, Some(160.0), Alignment::Start, None);
    let TextLayout::Paragraphs(pl) = &first else { panic!("expected ParagraphLayout") };
    assert_eq!(pl.paragraphs.len(), 2);
    assert!((pl.paragraphs[0].layout.get(0).unwrap().metrics().offset - 24.0).abs() < 0.5);
    assert_eq!(pl.paragraphs[1].layout.get(0).unwrap().metrics().offset, 0.0);

    // Updating text_indent rebreaks paragraph 0 instead of reusing the stale offset.
    let updated = ts.layout_text(&spec(multi, -32.0, TextDir::Fixed(Flow::Ltr), false, true), true, 1.0, Some(160.0), Alignment::Start, Some(&first));
    let TextLayout::Paragraphs(pl2) = &updated else { panic!("expected ParagraphLayout") };
    assert!((pl2.paragraphs[0].layout.get(0).unwrap().metrics().offset - (-32.0)).abs() < 0.5);
    assert_eq!(pl2.paragraphs[1].layout.get(0).unwrap().metrics().offset, 0.0);

    // Blank first paragraph still places byte-0 caret at the indented start.
    let blank_first = ts.layout_text(&spec("
Second line", 20.0, TextDir::Fixed(Flow::Ltr), false, true), true, 1.0, Some(160.0), Alignment::Start, None);
    let caret = blank_first.view().caret(0, Affinity::Downstream, 1.5);
    assert!((caret.x0 - 20.0).abs() < 0.5, "blank first paragraph caret={:?}", caret);
}


#[test]
fn misplaced_pills_single_paragraph_scales_sublinearly_and_keeps_every_pill_whole() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0;
    let max_w = 165.0 * scale;

    let verify_and_count_passes = |ts: &mut TextSystem, content: &str, pills: &[PillChip]| -> usize {
        let _ = super::take_line_break_passes();
        let layout = ts.layout_blocks(content, &[], &[], pills, style, scale, Some(max_w), Alignment::Start);
        let passes = super::take_line_break_passes();

        for (li, line) in layout.lines().enumerate() {
            assert!(
                line.metrics().line_height > 0.0 && !line.text_range().is_empty(),
                "pills={} line {li} collapsed",
                pills.len()
            );
        }
        let line_of = |byte: usize| {
            layout
                .lines()
                .position(|l| l.text_range().contains(&byte))
                .expect("pill byte on a line")
        };
        for (pi, p) in pills.iter().enumerate() {
            assert_eq!(
                line_of(p.start as usize),
                line_of(p.end as usize - 1),
                "pills={} pill {pi} ({:?}) was split across lines",
                pills.len(),
                &content[p.start as usize..p.end as usize]
            );
        }
        let (mut chips, mut icons) = (Vec::new(), Vec::new());
        crate::pill_chips(&layout, pills, style.size, scale, [0.0, 0.0], Color::BLACK, &mut chips, &mut icons);
        assert_eq!(chips.len(), pills.len());
        for (ci, c) in chips.iter().enumerate() {
            assert!(
                c.rect[0] + c.rect[2] <= max_w + 0.5,
                "pills={} chip {ci} {:?} overflowed {max_w}",
                pills.len(),
                c.rect
            );
        }
        passes
    };

    // 1. Single paragraph (no '\n') with 30 vs 60 misplaced pills across prose clauses:
    // origin/dev's 1-cap-per-paragraph limit forced O(P) passes; collecting across all lines
    // per pass converges in O(1) passes.
    let build_prose = |count: usize| -> (String, Vec<PillChip>) {
        let mut content = String::new();
        let mut pills = Vec::with_capacity(count);
        for _ in 0..count {
            content.push_str("review notes with ");
            let start = content.len() as u32;
            content.push_str("@alex_morgan_team");
            let end = content.len() as u32;
            pills.push(PillChip {
                start,
                end,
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
            });
            content.push_str(" before shipping the next release candidate today. ");
        }
        (content, pills)
    };
    let (prose30, pills30) = build_prose(30);
    let (prose60, pills60) = build_prose(60);
    let p30 = verify_and_count_passes(&mut ts, &prose30, &pills30);
    let p60 = verify_and_count_passes(&mut ts, &prose60, &pills60);
    assert!(
        p30 <= 8 && p60 <= 8,
        "prose paragraph with 30/60 misplaced pills should converge in <= 8 passes, got p30={p30}, p60={p60}"
    );

    // 2. Dense cascading single-paragraph torture case (every pill shifts downstream line starts):
    // byte-anchored caps must never leave a stale narrow cap or collapse any shifted line.
    let mut dense = String::new();
    let mut dense_pills = Vec::with_capacity(60);
    for i in 0..60 {
        dense.push_str(if i == 0 { "hello world " } else if i % 2 == 0 { " ok " } else { " hello world " });
        let start = dense.len() as u32;
        dense.push_str(if i % 2 == 0 { "@alice_smith" } else { "@bob_jones_dev" });
        let end = dense.len() as u32;
        dense_pills.push(PillChip {
            start,
            end,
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
        });
    }
    let dense_passes = verify_and_count_passes(&mut ts, &dense, &dense_pills);
    assert!(dense_passes < 30, "dense 60-pill cascade took too many passes: {dense_passes}");
}
