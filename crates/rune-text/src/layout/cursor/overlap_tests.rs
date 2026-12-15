//! Regression tests verifying selection and highlight line boxes never vertically overlap across
//! consecutive wrapped lines, fractional DPI line heights, negative half-leading, multi-paragraph
//! layouts, multi-column flows, and positioned text.

use super::*;

const WRAPPED_PROSE: &str = "Selected text highlighting must tile cleanly between wrapped lines without leaving a bright double-blended horizontal seam when fractional display scales interact with quantized line heights across five or more consecutive lines of ordinary prose.";

fn assert_no_line_overlap(boxes: &[(crate::BoundingBox, usize)], label: &str) {
    let mut prev: Option<(usize, f32, f32)> = None;
    for &(bb, li) in boxes {
        assert!(bb.y1 > bb.y0, "{label}: degenerate box on line {li}: {bb:?}");
        match prev {
            Some((pli, _, py1)) if li > pli => {
                assert!(
                    py1 <= bb.y0 + 1e-6,
                    "{label}: vertical overlap between line {pli} (y1={py1}) and line {li} (y0={})",
                    bb.y0
                );
                prev = Some((li, bb.y0, bb.y1));
            }
            Some((pli, py0, py1)) if li == pli => {
                prev = Some((pli, py0.min(bb.y0), py1.max(bb.y1)));
            }
            _ => prev = Some((li, bb.y0, bb.y1)),
        }
    }
}

#[test]
fn fractional_dpi_line_heights_tile_with_zero_overlap_and_zero_gap() {
    let mut ts = TextSystem::default();
    let scale = 1.5_f32;
    // Exact repros: 23.0 * 1.5 = 34.5 px/line and 22.4 * 1.5 = 33.6 px/line (fractional part >= 0.5).
    for lh in [23.0_f32, 22.4_f32] {
        let style = TextStyle::new(14.5, 400.0).lh(lh);
        let layout = ts.layout_rich(WRAPPED_PROSE, &[], style, scale, Some(220.0 * scale));
        assert!(
            layout.len() >= 5,
            "lh={lh}: expected >= 5 wrapped lines, got {}",
            layout.len()
        );

        let boxes = range_boxes(&layout, 0, WRAPPED_PROSE.len(), true);
        assert_eq!(boxes.len(), layout.len(), "lh={lh}: one box per wrapped line");
        for w in boxes.windows(2) {
            let (prev_bb, prev_li) = w[0];
            let (next_bb, next_li) = w[1];
            assert_eq!(next_li, prev_li + 1);
            assert!(
                prev_bb.y1 <= next_bb.y0,
                "lh={lh}: lines {prev_li}..{next_li} overlap: prev={prev_bb:?} next={next_bb:?}"
            );
            assert!(
                (prev_bb.y1 - next_bb.y0).abs() <= 1e-6,
                "lh={lh}: lines {prev_li}..{next_li} must tile with zero gap: prev={prev_bb:?} next={next_bb:?}"
            );
        }

        // Single-line selection stays identical to the line's own vertical bounds.
        let r0 = layout.get(0).unwrap().text_range();
        let single = range_boxes(&layout, r0.start, r0.end, true);
        let (raw_y0, raw_y1) = line_vertical_bounds(&layout.get(0).unwrap().metrics());
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].0.y0, raw_y0 as f32);
        assert_eq!(single[0].0.y1, raw_y1 as f32);
    }
}

#[test]
fn negative_half_leading_clamps_interior_seams_while_preserving_outer_extents() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(16.0, 400.0).lh(12.0);
    for scale in [1.0_f32, 1.5_f32] {
        let layout = ts.layout_rich(WRAPPED_PROSE, &[], style, scale, Some(200.0 * scale));
        assert!(layout.len() >= 4, "scale={scale}: expected >= 4 wrapped lines");
        let boxes = range_boxes(&layout, 0, WRAPPED_PROSE.len(), true);
        assert_eq!(boxes.len(), layout.len());
        assert_no_line_overlap(&boxes, &format!("neg_lh scale={scale}"));

        // First line keeps full top ascender coverage and last line keeps full bottom descender coverage.
        let (first_y0, _) = line_vertical_bounds(&layout.get(0).unwrap().metrics());
        let (_, last_y1) = line_vertical_bounds(&layout.get(layout.len() - 1).unwrap().metrics());
        assert_eq!(boxes.first().unwrap().0.y0, first_y0 as f32, "scale={scale}: first line top preserved");
        assert_eq!(boxes.last().unwrap().0.y1, last_y1 as f32, "scale={scale}: last line bottom preserved");
    }
}

#[test]
fn paragraph_layout_consecutive_lines_never_overlap_across_newlines() {
    let mut ts = TextSystem::default();
    let multi = "First paragraph wraps onto another line here.\nSecond paragraph continues.\n\nFourth paragraph ends cleanly.";
    for (size, lh, scale) in [(14.5_f32, 23.0_f32, 1.5_f32), (16.0, 12.0, 1.0)] {
        let style = TextStyle::new(size, 400.0).lh(lh);
        let spec = TextInput {
            by_paragraph: true,
            dir: TextDir::Fixed(Flow::Ltr),
            ..TextInput::plain(multi, &[], style)
        };
        let laid = ts.layout_text(&spec, true, scale, Some(180.0 * scale), Alignment::Start, None);
        let boxes: Vec<(crate::BoundingBox, usize)> = laid
            .view()
            .range_boxes_with_lines(0, multi.len(), true)
            .into_iter()
            .map(|(bb, _, li)| (bb, li))
            .collect();
        assert!(boxes.len() >= 5, "lh={lh}: expected >= 5 boxes across paragraphs, got {}", boxes.len());
        assert_no_line_overlap(&boxes, &format!("paragraphs lh={lh} scale={scale}"));
    }
}

#[test]
fn multi_column_clamps_within_each_column_without_clipping_column_break() {
    let mut ts = TextSystem::default();
    let scale = 1.5_f32;
    let style = TextStyle::new(14.5, 400.0).lh(23.0);
    let cfg = TextColumns::new(2, 20.0);
    let cl = ts.layout_columns(
        WRAPPED_PROSE,
        &[],
        style,
        scale,
        Some(340.0 * scale),
        None,
        cfg,
        RichLayoutOptions::new(),
    );
    assert_eq!(cl.column_count(), 2, "expected 2 columns");
    let c0_end = cl.columns[0].lines.end;
    assert!(c0_end >= 3, "expected >= 3 lines in column 0");

    let flow = TextFlow::Columns(&cl);
    let boxes = flow.range_boxes_with_lines(0, WRAPPED_PROSE.len(), true);
    for col in &cl.columns {
        let col_boxes: Vec<(crate::BoundingBox, usize)> = boxes
            .iter()
            .filter(|(_, _, li)| col.lines.contains(li))
            .map(|&(bb, _, li)| (bb, li))
            .collect();
        assert_no_line_overlap(&col_boxes, "column internal");
    }

    // Last line of column 0 must NOT be clipped against column 1's first line.
    let c0_last_li = c0_end - 1;
    let c0_last_box = boxes.iter().find(|&&(_, _, li)| li == c0_last_li).unwrap().0;
    let (_, raw_last_y1) = line_vertical_bounds(&cl.layout.get(c0_last_li).unwrap().metrics());
    let expected_y1 = raw_last_y1 as f32 + cl.columns[0].y_offset;
    assert!(
        (c0_last_box.y1 - expected_y1).abs() <= 1e-6,
        "column 0 bottom line was clipped against column 1: got {} expected {}",
        c0_last_box.y1,
        expected_y1
    );
}

#[test]
fn positioned_text_clamps_overlapping_consecutive_lines_and_preserves_columns() {
    // Two vertically overlapping lines in column 1 (y=10..26 and y=24..40 -> 2px overlap)
    // followed by a disjoint column 2 line at y=10..26.
    let mut text = String::new();
    let mut rects = Vec::new();
    for (s, x0, y0, h, br) in [
        ("alpha", 10.0_f32, 10.0_f32, 16.0_f32, "\n"),
        ("beta!", 10.0_f32, 24.0_f32, 16.0_f32, "\n"),
        ("col2!", 200.0_f32, 10.0_f32, 16.0_f32, ""),
    ] {
        let mut x = x0;
        for c in s.chars() {
            text.push(c);
            rects.push([x, y0, 8.0, h]);
            x += 8.0;
        }
        for c in br.chars() {
            text.push(c);
            rects.push([0.0; 4]);
        }
    }
    let pt = PositionedText::new(text, rects);
    let boxes = pt.range_boxes(0, pt.len());
    assert_eq!(boxes.len(), 3);
    // Column 1 lines split cleanly at midpoint 25.0: [10..25] and [25..40].
    assert!((boxes[0][1] + boxes[0][3] - boxes[1][1]).abs() <= 1e-4);
    assert!(boxes[0][1] + boxes[0][3] <= boxes[1][1] + 1e-5);
    assert!((boxes[1][1] - 25.0).abs() <= 1e-4);
    // Column 2 is horizontally disjoint and untouched.
    assert_eq!(boxes[2], [200.0, 10.0, 40.0, 16.0]);
}

#[test]
fn positioned_text_clamps_reverse_visual_order_lines_and_preserves_columns() {
    // Same-column lines supplied in reverse visual order (y=38..54, y=24..40, y=10..26)
    // followed by a horizontally disjoint column 2 line at y=24..40.
    let mut text = String::new();
    let mut rects = Vec::new();
    for (s, x0, y0, h, br) in [
        ("lower", 10.0_f32, 38.0_f32, 16.0_f32, "\n"),
        ("middl", 10.0_f32, 24.0_f32, 16.0_f32, "\n"),
        ("upper", 10.0_f32, 10.0_f32, 16.0_f32, "\n"),
        ("col2!", 200.0_f32, 24.0_f32, 16.0_f32, ""),
    ] {
        let mut x = x0;
        for c in s.chars() {
            text.push(c);
            rects.push([x, y0, 8.0, h]);
            x += 8.0;
        }
        for c in br.chars() {
            text.push(c);
            rects.push([0.0; 4]);
        }
    }
    let pt = PositionedText::new(text, rects);
    let boxes = pt.range_boxes(0, pt.len());
    assert_eq!(boxes.len(), 4);

    // Split cleanly at midpoints 39.0 and 25.0: [39..54], [25..39], [10..25].
    assert!((boxes[0][1] - 39.0).abs() <= 1e-4 && (boxes[0][1] + boxes[0][3] - 54.0).abs() <= 1e-4);
    assert!((boxes[1][1] - 25.0).abs() <= 1e-4 && (boxes[1][1] + boxes[1][3] - 39.0).abs() <= 1e-4);
    assert!((boxes[2][1] - 10.0).abs() <= 1e-4 && (boxes[2][1] + boxes[2][3] - 25.0).abs() <= 1e-4);

    // Zero overlap across every pair of emitted boxes.
    for a in 0..boxes.len() {
        for b in (a + 1)..boxes.len() {
            let (ra, rb) = (boxes[a], boxes[b]);
            let h_overlap = ra[0] < rb[0] + rb[2] - 1e-4 && rb[0] < ra[0] + ra[2] - 1e-4;
            let v_overlap = ra[1] < rb[1] + rb[3] - 1e-4 && rb[1] < ra[1] + ra[3] - 1e-4;
            assert!(!(h_overlap && v_overlap), "reverse-order boxes [{a}]={ra:?} and [{b}]={rb:?} overlap");
        }
    }
    // Column 2 stays completely untouched.
    assert_eq!(boxes[3], [200.0, 24.0, 40.0, 16.0]);
}
