use std::ops::Range;

use super::super::{
    GlobalsWritePlan, WASM_WIDE_HOLE_COALESCE_MAX, for_each_excluding_coalesced,
    plan_globals_write,
};

fn collect(span: Range<usize>, excluded: &[Range<u32>], max_hole: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for_each_excluding_coalesced(span, excluded, max_hole, |r| out.push(r));
    out
}

#[test]
fn for_each_excluding_coalesced_bridges_small_holes_and_splits_large_ones() {
    // Small interior compact holes (<= 64 instances) coalesce into one contiguous write.
    assert_eq!(
        collect(0..200, &[20..40, 80..120, 140..160], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![0..200],
    );

    // Exact boundary: hole == 64 coalesces; hole == 65 splits into two writes.
    assert_eq!(collect(0..200, &[20..84], 64), vec![0..200]);
    assert_eq!(collect(0..200, &[20..85], 64), vec![0..20, 85..200]);

    // Leading and trailing excluded compact runs stay unwritten (only interior holes bridge).
    assert_eq!(
        collect(0..200, &[0..30, 50..70, 170..200], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![30..170],
    );

    // Mixed small and large holes: small neighbors coalesce, large > 64 hole splits cleanly.
    assert_eq!(
        collect(0..400, &[10..30, 50..200, 220..260], WASM_WIDE_HOLE_COALESCE_MAX),
        vec![0..50, 200..400],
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