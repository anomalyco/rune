use std::ops::Range;

use super::super::{
    GlobalsWritePlan, WASM_WIDE_COALESCE_MAX_SKIPPED, WASM_WIDE_HOLE_COALESCE_MAX,
    for_each_excluding_coalesced, plan_globals_write,
};

fn collect(span: Range<usize>, excluded: &[Range<u32>], max_hole: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for_each_excluding_coalesced(span, excluded, max_hole, |r| out.push(r));
    out
}

#[test]
fn for_each_excluding_coalesced_bridges_small_holes_and_enforces_waste_budget() {
    // Small interior compact holes within the 25% / 32 KiB budget coalesce into one write.
    // Span len = 400 -> budget = 100; holes = 20 + 40 + 20 = 80 <= 100.
    assert_eq!(
        collect(0..400, &[20..40, 120..160, 260..280], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![0..400],
    );

    // Exact single-hole boundary (span len = 256 -> budget = 64): 64 coalesces, 65 splits.
    assert_eq!(collect(0..256, &[20..84], 64), vec![0..256]);
    assert_eq!(collect(0..400, &[20..85], 64), vec![0..20, 85..400]);

    // Leading and trailing excluded compact runs stay unwritten (only interior holes bridge).
    assert_eq!(
        collect(0..256, &[0..30, 60..80, 226..256], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![30..226],
    );

    // Relative 25% cumulative budget: span len = 200 -> max 50 skipped total.
    // Hole 1 (30) bridges; hole 2 (30 -> 60 > 50) splits cleanly instead of over-writing.
    assert_eq!(
        collect(0..200, &[20..50, 90..120, 150..180], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![0..90, 120..150, 180..200],
    );

    // Absolute 32 KiB (256-instance) cumulative budget prevents 100 small holes from amplifying
    // into 800 KiB of redundant writes.
    let many_holes: Vec<Range<u32>> = (0..100u32)
        .map(|i| {
            let s = 10 + i * 80;
            s..s + 64
        })
        .collect();
    let out = collect(0..9_000, &many_holes, WASM_WIDE_HOLE_COALESCE_MAX);
    let bridged: usize = out
        .iter()
        .map(|r| {
            let mut ex_in_r = 0usize;
            for h in &many_holes {
                let s = (h.start as usize).max(r.start);
                let e = (h.end as usize).min(r.end);
                if e > s {
                    ex_in_r += e - s;
                }
            }
            ex_in_r
        })
        .sum();
    assert!(
        bridged <= WASM_WIDE_COALESCE_MAX_SKIPPED,
        "cumulative bridged slots ({bridged}) exceeded 32 KiB cap ({WASM_WIDE_COALESCE_MAX_SKIPPED})"
    );

    // Fully excluded or empty spans emit nothing.
    assert!(collect(0..100, &[0..100], WASM_WIDE_HOLE_COALESCE_MAX).is_empty());
    assert!(collect(50..50, &[10..20], WASM_WIDE_HOLE_COALESCE_MAX).is_empty());
}

#[test]
fn plan_globals_write_coalesces_combined_update_for_wasm_and_preserves_partial_updates() {
    assert_eq!(plan_globals_write(false, false, true), GlobalsWritePlan::None);
    assert_eq!(plan_globals_write(false, false, false), GlobalsWritePlan::None);
    assert_eq!(plan_globals_write(true, false, true), GlobalsWritePlan::ViewportOnly);
    assert_eq!(plan_globals_write(true, false, false), GlobalsWritePlan::ViewportOnly);
    assert_eq!(plan_globals_write(false, true, true), GlobalsWritePlan::ModeOnly);
    assert_eq!(plan_globals_write(false, true, false), GlobalsWritePlan::ModeOnly);
    assert_eq!(plan_globals_write(true, true, true), GlobalsWritePlan::Combined);
    assert_eq!(plan_globals_write(true, true, false), GlobalsWritePlan::Separate);
}