use super::selection::INLINE_STOPS;
use super::*;

#[test]
fn line_stops_and_line_for_offset_match_reference_on_bidi_and_multiline() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    // Mixed LTR + RTL line: single-pass O(C log C) line_stops must match primary_x_on_line at every stop.
    let bidi = "Hello مرحبا world שלום 123";
    let layout = ts.layout_rich(bidi, &[], style, 1.0, None);
    let line = layout.get(0).expect("line 0");
    for base_rtl in [false, true] {
        let stops = line_stops(&line, base_rtl);
        assert!(!stops.is_empty());
        for &(byte, x) in &stops {
            let expected = primary_x_on_line(&line, base_rtl, byte);
            assert!(
                (x - expected).abs() <= 1e-4,
                "base_rtl={base_rtl} byte={byte}: got {x}, expected {expected}",
            );
        }
        assert!(stops.windows(2).all(|w| w[0].1 <= w[1].1));
    }

    // Pure LTR and pure RTL lines skip unnecessary sorts while preserving exact stop parity.
    for sample in ["Plain ASCII line", "مرحبا بالعالم"] {
        let l = ts.layout_rich(sample, &[], style, 1.0, None);
        let ln = l.get(0).expect("line 0");
        for base_rtl in [false, true] {
            let stops = line_stops(&ln, base_rtl);
            for &(byte, x) in &stops {
                let expected = primary_x_on_line(&ln, base_rtl, byte);
                assert!((x - expected).abs() <= 1e-4, "sample={sample:?} byte={byte}");
            }
            assert!(stops.windows(2).all(|w| w[0].1 <= w[1].1));
        }
    }

    // Multi-line vertical binary search: probe above, inside every line, and past the bottom.
    let multi = (0..24).map(|i| format!("Line {i}")).collect::<Vec<_>>().join("\n");
    let ml = ts.layout_rich(&multi, &[], style, 1.0, None);
    assert_eq!(ml.len(), 24);
    assert_eq!(line_for_offset(&ml, -10.0).map(|(i, _)| i), Some(0));
    assert_eq!(line_for_offset(&ml, f32::NAN).map(|(i, _)| i), None);
    let last_bottom = ml.get(23).unwrap().metrics().block_max_coord;
    assert_eq!(line_for_offset(&ml, last_bottom + 5.0).map(|(i, _)| i), None);
    for i in 0..ml.len() {
        let m = ml.get(i).unwrap().metrics();
        let mid = (m.block_min_coord + m.block_max_coord) * 0.5;
        assert_eq!(line_for_offset(&ml, mid).map(|(idx, _)| idx), Some(i));
    }
}

#[test]
fn multi_paragraph_mixed_base_direction_visual_step_space_ahead_and_cluster_hit() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(15.0, 400.0).lh(20.0);
    let auto = RichLayoutOptions::new().direction(Direction::Auto);

    // Paragraph 0 is LTR (`layout.is_rtl() == false`), paragraph 1 is RTL with embedded digits.
    let mixed_para = "Hello\nو123";
    let p1 = "Hello\n".len();
    let l = ts.layout_rich_with(mixed_para, &[], style, 2.0, Some(400.0), auto);
    assert!(!l.is_rtl());
    assert!(!line_is_rtl(&l, &l.get(0).expect("line 0")));
    let line1 = l.get(1).expect("line 1");
    assert!(line_is_rtl(&l, &line1));

    let mut at = (p1, Affinity::Downstream);
    let mut left_walk = vec![at.0 - p1];
    while let Some(next) = visual_step(&l, at.0, at.1, false, false) {
        at = next;
        left_walk.push(at.0 - p1);
    }
    assert_eq!(left_walk, vec![0, 2, 4, 3, 5]);

    let mut right_walk = vec![at.0 - p1];
    while let Some(next) = visual_step(&l, at.0, at.1, true, false) {
        at = next;
        right_walk.push(at.0 - p1);
    }
    assert_eq!(right_walk, vec![5, 3, 4, 2, 0]);

    let m1 = line1.metrics();
    let mid_y1 = (m1.block_min_coord + m1.block_max_coord) * 0.5;
    let c3 = line1
        .visual_clusters()
        .find(|vc| vc.cluster.text_range().start == p1 + 4)
        .expect("digit 3 cluster");
    assert_eq!(cluster_start_at_point(&l, (c3.x0 + c3.x1) * 0.5, mid_y1), Some(p1 + 4));

    // Pure-RTL second paragraph under an LTR first paragraph is not mixed-direction, and its
    // leading space lies visually to the left of the paragraph start.
    let lr = ts.layout_rich_with("Hello\n و", &[], style, 2.0, Some(400.0), auto);
    let lr_line1 = lr.get(1).expect("rtl line 1");
    assert!(!lr.is_rtl() && line_is_rtl(&lr, &lr_line1));
    assert!(space_ahead(&lr, p1, Affinity::Downstream, false));
    let lr_m1 = lr_line1.metrics();
    let lr_mid_y = (lr_m1.block_min_coord + lr_m1.block_max_coord) * 0.5;
    let cw = lr_line1
        .visual_clusters()
        .find(|vc| vc.cluster.text_range().start == p1 + 1)
        .expect("arabic cluster");
    assert_eq!(cluster_start_at_point(&lr, (cw.x0 + cw.x1) * 0.5, lr_mid_y), None);

    // Mirror: pure-LTR second paragraph under an RTL first paragraph is not mixed-direction, and
    // its leading space lies visually to the right of the paragraph start.
    let q1 = "و\n".len();
    let ll = ts.layout_rich_with("و\n a", &[], style, 2.0, Some(400.0), auto);
    let ll_line1 = ll.get(1).expect("ltr line 1");
    assert!(ll.is_rtl() && !line_is_rtl(&ll, &ll_line1));
    assert!(space_ahead(&ll, q1, Affinity::Downstream, true));
    let ll_m1 = ll_line1.metrics();
    let ll_mid_y = (ll_m1.block_min_coord + ll_m1.block_max_coord) * 0.5;
    let ca = ll_line1
        .visual_clusters()
        .find(|vc| vc.cluster.text_range().start == q1 + 1)
        .expect("latin cluster");
    assert_eq!(cluster_start_at_point(&ll, (ca.x0 + ca.x1) * 0.5, ll_mid_y), None);
}

#[test]
fn cursor_queries_sanitize_non_finite_coords_caret_width_and_move_goal() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let l = ts.layout_rich("Hello world\nSecond line", &[], style, 1.0, Some(400.0));
    assert_eq!(l.len(), 2);

    let cur = Cursor::from_byte_index(&l, 5, Affinity::Downstream);
    let base_bb = cursor_geometry(&cur, &l, 0.0);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -3.0] {
        let bb = cursor_geometry(&cur, &l, bad);
        assert!(bb.x0.is_finite() && bb.x1.is_finite());
        assert_eq!(bb.x0, base_bb.x0);
        assert_eq!(bb.x1, base_bb.x0);
    }

    assert_eq!(clamped_line_for_y(&l, 0, l.len(), f32::NAN).map(|(i, _)| i), Some(0));
    assert_eq!(clamped_line_for_y(&l, 0, l.len(), f32::NEG_INFINITY).map(|(i, _)| i), Some(0));
    assert_eq!(clamped_line_for_y(&l, 0, l.len(), f32::INFINITY).map(|(i, _)| i), Some(1));

    let origin = cursor_from_point_in_lines(&l, 0..l.len(), 0.0, 0.0);
    assert_eq!(cursor_from_point_in_lines(&l, 0..l.len(), f32::NAN, f32::NAN), origin);
    assert_eq!(
        cursor_from_point_in_lines(&l, 0..l.len(), f32::NAN, 10.0),
        cursor_from_point_in_lines(&l, 0..l.len(), 0.0, 10.0),
    );
    assert_eq!(hit_line_middle(&l, 1, f32::NAN), hit_line_middle(&l, 1, 0.0));

    let bidi = ts.layout_rich("Hello مرحبا 123", &[], style, 1.0, Some(400.0));
    for (x, y) in [(f32::NAN, 10.0), (10.0, f32::NAN), (f32::INFINITY, 10.0), (10.0, f32::NEG_INFINITY)] {
        assert_eq!(cluster_start_at_point_in_lines(&bidi, 0..bidi.len(), x, y), None);
    }

    let expected_move = move_line(&l, 5, true, None).expect("move down");
    let expected_strict = move_line_strict(&l, 5, Affinity::Downstream, true, None).expect("move strict down");
    assert!(expected_move.1.is_finite() && expected_strict.2.is_finite());
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(move_line(&l, 5, true, Some(bad)), Some(expected_move));
        assert_eq!(
            move_line_strict(&l, 5, Affinity::Downstream, true, Some(bad)),
            Some(expected_strict),
        );
    }
}

#[test]
fn line_stops_inline_and_spill_parity_across_empty_ltr_rtl_and_bidi() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    let empty = ts.layout_rich("", &[], style, 1.0, None);
    if let Some(line) = empty.get(0) {
        for base_rtl in [false, true] {
            let stops = line_stops(&line, base_rtl);
            assert!(!stops.is_empty() && !stops.spilled());
        }
    }
    let newline_only = ts.layout_rich("\n", &[], style, 1.0, None);
    if let Some(line) = newline_only.get(0) {
        for base_rtl in [false, true] {
            let stops = line_stops(&line, base_rtl);
            assert_eq!(stops.len(), 1);
            assert!(!stops.spilled());
        }
    }

    let long_ltr = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron";
    let long_rtl = "مرحبا بالعالم ".repeat(8);
    let long_bidi = "Hello مرحبا ".repeat(8);
    for (sample, expect_spill) in [
        ("Hi", false),
        ("مرحبا", false),
        ("Hello مرحبا 123", false),
        (long_ltr, true),
        (long_rtl.as_str(), true),
        (long_bidi.as_str(), true),
    ] {
        let layout = ts.layout_rich(sample, &[], style, 1.0, None);
        let line = layout.get(0).expect("line 0");
        for base_rtl in [false, true] {
            let stops = line_stops(&line, base_rtl);
            assert_eq!(stops.spilled(), expect_spill, "sample={sample:?} len={}", stops.len());
            if expect_spill {
                assert!(stops.len() > INLINE_STOPS);
            } else {
                assert!(stops.len() <= INLINE_STOPS);
            }
            for &(byte, x) in &stops {
                let expected = primary_x_on_line(&line, base_rtl, byte);
                assert!((x - expected).abs() <= 1e-4, "sample={sample:?} byte={byte}: {x} vs {expected}");
            }
            assert!(stops.windows(2).all(|w| w[0].1 <= w[1].1));
        }
    }

    // Exercise `visual_step` (char & word, inline & spilled `word_flags`) and `space_ahead`.
    for sample in ["alpha beta", long_ltr] {
        let layout = ts.layout_rich(sample, &[], style, 1.0, None);
        assert!(space_ahead(&layout, 5, Affinity::Downstream, true));
        assert!(!space_ahead(&layout, 0, Affinity::Downstream, false));
        for word in [false, true] {
            let mut at = (0usize, Affinity::Downstream);
            let mut fwd = 0usize;
            while let Some(next) = visual_step(&layout, at.0, at.1, true, word) {
                assert!(next.0 > at.0);
                at = next;
                fwd += 1;
                assert!(fwd <= sample.len());
            }
            assert_eq!(at.0, sample.len());
            let mut bwd = 0usize;
            while let Some(prev) = visual_step(&layout, at.0, at.1, false, word) {
                assert!(prev.0 < at.0);
                at = prev;
                bwd += 1;
                assert!(bwd <= sample.len());
            }
            assert_eq!(at.0, 0);
        }
    }
}
