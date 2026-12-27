use super::*;
use crate::Affinity;

#[test]
fn layout_styled_matches_measure_and_reuses_cache() {
    let style = TextStyle::new(14.0, 400.0);
    let opts = RichLayoutOptions::default();
    let sample = "alpha beta gamma delta epsilon";
    let mut bold = Span::new(0, 5);
    bold.weight = Some(700.0);
    let spans = [bold];

    let mut ts = TextSystem::default();
    let (plain, styled, expected_size, expected_lines, shaped_after_first, shaped_after_second) =
        lend(&mut ts, || {
            let plain = layout(sample, &[], style, None);
            let styled = layout_styled(sample, &spans, &[], style, Some(110.0), opts);
            let expected_size = measure_styled(sample, &spans, &[], style, Some(110.0), opts);
            let expected_lines = measure_line_metrics_styled(sample, &spans, style, Some(110.0), opts);
            (plain, styled, expected_size, expected_lines, 0usize, 0usize)
        });
    let _ = (shaped_after_first, shaped_after_second);

    assert_eq!(styled.size(), expected_size);
    assert_eq!(styled.lines(), expected_lines);
    assert!(styled.lines().len() >= 2, "expected wrapped lines: {:?}", styled.lines());

    // Bold span advances the caret past "alpha" relative to plain text.
    let styled_unwrapped = lend(&mut ts, || layout_styled(sample, &spans, &[], style, None, opts));
    let plain_x = plain.caret(5, Affinity::Downstream, 1.5)[0];
    let bold_x = styled_unwrapped.caret(5, Affinity::Downstream, 1.5)[0];
    assert!(bold_x > plain_x, "expected bold caret {bold_x} > plain caret {plain_x}");

    // Repeating the same call hits the existing TextSystem layout cache.
    let shaped_before = ts.shaped;
    let again = lend(&mut ts, || layout_styled(sample, &spans, &[], style, Some(110.0), opts));
    assert_eq!(ts.shaped, shaped_before);
    assert_eq!(again.size(), styled.size());

    // Empty layout matches measure_styled and returns no lines.
    let empty = lend(&mut ts, || layout("", &[], style, None));
    assert_eq!(empty.size(), lend(&mut ts, || measure("", &[], style, None)));
    assert!(empty.lines().is_empty());
    assert_eq!(empty.visual_line(0, Affinity::Downstream), (0, 1));
    assert!(empty.range_boxes(0..0).is_empty());
}

#[test]
fn layout_styled_cursor_hit_line_moves_and_range_boxes() {
    let style = TextStyle::new(14.0, 400.0);
    let sample = "first line words second line words";
    let mut ts = TextSystem::default();
    let laid = lend(&mut ts, || layout_with(sample, &[], style, Some(110.0), RichLayoutOptions::default()));
    let lines = laid.lines();
    assert!(lines.len() >= 2);

    let (line0, total) = laid.visual_line(0, Affinity::Downstream);
    assert_eq!(line0, 0);
    assert_eq!(total, lines.len());

    // Moving up from the first line returns None; moving down reaches line 1.
    assert!(laid.move_line(0, Affinity::Downstream, false, None).is_none());
    let (down_byte, down_aff, goal_x) = laid
        .move_line(0, Affinity::Downstream, true, None)
        .expect("expected second visual line");
    assert_eq!(laid.visual_line(down_byte, down_aff).0, 1);
    assert!(goal_x.is_finite());

    // Line edges preserve visual line membership.
    let (end_byte, end_aff) = laid.line_edge(0, Affinity::Downstream, true);
    assert_eq!(laid.visual_line(end_byte, end_aff).0, 0);
    let (start_byte, start_aff) = laid.line_edge(end_byte, end_aff, false);
    assert_eq!(start_byte, 0);
    assert_eq!(laid.visual_line(start_byte, start_aff).0, 0);

    // Hit-testing the center of the caret returns a valid byte offset.
    let c = laid.caret(3, Affinity::Downstream, 1.0);
    let (hit_byte, _) = laid.hit(c[0], c[1] + c[3] * 0.5);
    assert_eq!(hit_byte, 3);

    // Selection boxes cover a non-empty range with positive dimensions.
    let boxes = laid.range_boxes(0..sample.len());
    assert!(boxes.len() >= 2);
    assert!(boxes.iter().all(|(r, base)| r[2] >= 0.0 && r[3] > 0.0 && base.is_finite()));
}
