use std::collections::HashSet;

use super::{rewrap_width, run_micro_rewrap};

#[test]
fn micro_rewrap_widths_alternate_bands_and_stay_distinct() {
    let mut seen = HashSet::with_capacity(2048);
    let mut prev: Option<f32> = None;
    for step in 0..2048usize {
        let w = rewrap_width(step);
        assert!(
            (320.0..960.0).contains(&w),
            "step {step}: width {w} outside 320..960"
        );
        assert!(
            seen.insert(w.to_bits()),
            "step {step}: duplicate width bit pattern {w}"
        );
        if let Some(p) = prev {
            assert!(
                (w - p).abs() >= 320.0,
                "step {step}: consecutive width delta {} too small ({p} -> {w})",
                (w - p).abs()
            );
        }
        prev = Some(w);
    }
}

#[test]
fn micro_rewrap_exercises_uncached_rebreaks_without_reshaping() {
    for (runs, expected_rebreaks) in [(5usize, 224usize), (11usize, 416usize)] {
        let res = run_micro_rewrap(runs);
        assert_eq!(res.name, "micro_rewrap");
        assert_eq!(res.runs, runs);
        assert!(
            res.notes
                .contains(&format!("({expected_rebreaks} rebroken, 0 extra shapes)")),
            "unexpected notes for runs={runs}: {}",
            res.notes
        );
    }
}
