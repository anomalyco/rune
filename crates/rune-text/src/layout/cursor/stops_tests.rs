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
