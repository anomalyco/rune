use std::ops::Range;

use crate::draw::compact_glyph::for_each_repair_range;

use super::super::{
    GlobalsWritePlan, NATIVE_WIDE_HOLE_COALESCE_MAX, WASM_WIDE_COALESCE_MAX_SKIPPED,
    WASM_WIDE_HOLE_COALESCE_MAX, WIDE_COALESCE_MAX_SKIPPED, WIDE_HOLE_COALESCE_MAX,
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

#[test]
fn native_for_each_excluding_coalesced_bridges_small_holes_and_preserves_repair_parity() {
    assert_eq!(NATIVE_WIDE_HOLE_COALESCE_MAX, 32);
    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(WIDE_HOLE_COALESCE_MAX, NATIVE_WIDE_HOLE_COALESCE_MAX);
    #[cfg(target_arch = "wasm32")]
    assert_eq!(WIDE_HOLE_COALESCE_MAX, WASM_WIDE_HOLE_COALESCE_MAX);

    // Native threshold = 32 instances (4 KiB): <= 32 bridges, 33 splits cleanly.
    // Span len = 400 -> 25% budget = 100; holes = 16 + 32 + 24 = 72 <= 100 -> 1 write!
    assert_eq!(
        collect(0..400, &[20..36, 100..132, 220..244], NATIVE_WIDE_HOLE_COALESCE_MAX),
        vec![0..400],
    );
    assert_eq!(
        collect(0..400, &[20..53], NATIVE_WIDE_HOLE_COALESCE_MAX),
        vec![0..20, 53..400],
    );

    // Mixed scroll span: several small (8..32) runs + one large (120) compact text run splits
    // around the large run while coalescing the small holes on both sides.
    let excluded = &[10..26u32, 50..74, 120..240, 270..294, 320..340];
    let emitted = collect(0..500, excluded, NATIVE_WIDE_HOLE_COALESCE_MAX);
    assert_eq!(emitted, vec![0..120, 240..500]);

    // Verify `prev_wide_skipped` repair parity across a 2-frame transition:
    // Frame 1 had `prev_skipped` (some bridged by coalescing, some skipped);
    // Frame 2 dirties `dirty_2` with `new_skipped`. Every slot NOT in `new_skipped` must be
    // covered by either Frame 1 wide writes (when unchanged & never skipped), Frame 2 wide
    // writes (`for_each_excluding_coalesced`), or `for_each_repair_range`.
    let total_len = 500usize;
    let prev_skipped: Vec<Range<u32>> = vec![10..26, 50..74, 120..240, 270..294, 320..340];
    let new_skipped: Vec<Range<u32>> = vec![50..74, 150..210, 320..340];
    let dirty_2 = 100..300usize;

    let mut written_or_valid = vec![true; total_len];
    // Mark every `prev_skipped` slot as potentially stale in the wide GPU buffer.
    for r in &prev_skipped {
        for slot in r.start as usize..r.end as usize {
            written_or_valid[slot] = false;
        }
    }
    // Mark every dirty slot in frame 2 as needing fresh wide bytes unless in `new_skipped`.
    for slot in dirty_2.clone() {
        written_or_valid[slot] = false;
    }
    // Frame 2 coalesced wide flush:
    for_each_excluding_coalesced(dirty_2.clone(), &new_skipped, NATIVE_WIDE_HOLE_COALESCE_MAX, |sub| {
        for slot in sub {
            written_or_valid[slot] = true;
        }
    });
    // Frame 2 repair pass (exact same arguments as `sync_compact_and_flush_wide`):
    for_each_repair_range(&prev_skipped, &new_skipped, &[dirty_2], total_len, |repair| {
        for slot in repair {
            written_or_valid[slot] = true;
        }
    });

    for slot in 0..total_len {
        let in_new_compact = new_skipped
            .iter()
            .any(|r| (r.start as usize..r.end as usize).contains(&slot));
        if !in_new_compact {
            assert!(
                written_or_valid[slot],
                "wide slot {slot} left stale after native coalesced flush + repair pass"
            );
        }
    }

    // Cumulative cap still enforces <= WIDE_COALESCE_MAX_SKIPPED (256) on native.
    let many_small: Vec<Range<u32>> = (0..40u32).map(|i| (10 + i * 50)..(10 + i * 50 + 24)).collect();
    let out = collect(0..2_500, &many_small, NATIVE_WIDE_HOLE_COALESCE_MAX);
    let bridged: usize = out
        .iter()
        .map(|r| {
            many_small
                .iter()
                .map(|h| (h.end as usize).min(r.end).saturating_sub((h.start as usize).max(r.start)))
                .sum::<usize>()
        })
        .sum();
    assert!(bridged <= WIDE_COALESCE_MAX_SKIPPED);
}