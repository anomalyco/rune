//! Unit tests for the run spatial slots [`CompactGlyphPlan`] keeps across idle CPU payload
//! release (`CompactGlyphPlan::release_cpu_payload` / `spatial_slots_all`).

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;

use super::CompactGlyphPlan;
use crate::{Instance, KIND_GLYPH, NO_CLIP};

fn glyph(i: usize, page: u32, sid: u16) -> Instance {
    Instance {
        rect: [i as f32 * 9.0, 10.0, 8.0, 14.0],
        uv: [4.0, 8.0, 0.0, 0.0],
        fill: [1.0; 4],
        clip: NO_CLIP,
        params: [0.0, KIND_GLYPH, page as f32, 1.0],
        ..Instance::zeroed()
    }
    .with_spatial_id(sid)
}

/// Three 12-glyph runs on pages `0..3`: slot `0`, slot `2`, and one alternating slots `1` and `2`.
fn three_runs() -> Vec<Instance> {
    (0..36)
        .map(|i| match i / 12 {
            0 => glyph(i, 0, 0),
            1 => glyph(i, 1, 2),
            _ => glyph(i, 2, 1 + (i % 2) as u16),
        })
        .collect()
}

fn packed(instances: &[Instance]) -> CompactGlyphPlan {
    let mut plan = CompactGlyphPlan::default();
    plan.pack_with_lcd(instances, false);
    plan
}

fn not_slot_two(sid: u16) -> bool {
    sid != 2
}

fn any_slot(_: u16) -> bool {
    true
}

/// Whole run, blocked run, sub-range of a run, range spanning two runs, and both uniform runs.
fn probe(plan: &CompactGlyphPlan) -> [bool; 5] {
    [
        plan.spatial_slots_all(0..12, not_slot_two),
        plan.spatial_slots_all(12..24, not_slot_two),
        plan.spatial_slots_all(4..9, not_slot_two),
        plan.spatial_slots_all(8..16, not_slot_two),
        plan.spatial_slots_all(0..24, any_slot),
    ]
}

#[test]
fn released_payload_resolves_uniform_runs_like_the_resident_payload() {
    let mut plan = packed(&three_runs());
    assert_eq!(plan.runs.len(), 3);
    let resident = probe(&plan);
    assert_eq!(resident, [true, false, true, false, true]);
    assert!(plan.spatial_slots_all(24..36, any_slot));
    let resident_bytes = plan.heap_bytes();

    plan.release_cpu_payload();
    assert!(plan.glyphs.is_empty());
    assert_eq!(probe(&plan), resident);
    assert!(plan.heap_bytes() < resident_bytes);

    // A repeated idle trim finds no payload and keeps the captured slots.
    plan.release_cpu_payload();
    assert_eq!(probe(&plan), resident);
}

#[test]
fn released_payload_fails_closed_for_mixed_runs_and_uncovered_ranges() {
    let mut plan = packed(&three_runs());
    plan.release_cpu_payload();
    assert!(!plan.spatial_slots_all(24..36, any_slot), "run mixing slots 1 and 2");
    assert!(!plan.spatial_slots_all(20..28, any_slot), "range reaching the mixed run");
    assert!(!plan.spatial_slots_all(30..40, any_slot), "range past the uploaded glyphs");
    #[allow(clippy::reversed_empty_ranges)]
    let inverted = 9..4;
    assert!(!plan.spatial_slots_all(inverted, any_slot));

    // A payload that does not cover every run captures nothing.
    let mut partial = packed(&three_runs());
    partial.glyphs.pop();
    partial.release_cpu_payload();
    assert!(!partial.spatial_slots_all(0..12, any_slot));
}

#[test]
fn repack_after_release_drops_the_kept_slots() {
    let mut instances = three_runs();
    let mut plan = packed(&instances);
    plan.release_cpu_payload();
    assert!(!plan.spatial_slots_all(12..24, not_slot_two));

    for (i, inst) in instances.iter_mut().enumerate().skip(12).take(12) {
        *inst = glyph(i, 1, 3);
    }
    assert_eq!(plan.pack_from_with_lcd(&instances, 12, false), 0);
    assert_eq!(plan.glyphs.len(), 36);
    assert!(plan.spatial_slots_all(12..24, not_slot_two));
    assert!(plan.spatial_slots_all(24..36, any_slot), "per-glyph ids are exact again");

    plan.release_cpu_payload();
    assert!(plan.spatial_slots_all(12..24, not_slot_two));
    assert!(!plan.spatial_slots_all(12..24, |sid| sid != 3));

    plan.clear();
    assert!(!plan.spatial_slots_all(0..12, any_slot));
}

#[test]
fn untagged_release_keeps_no_heap() {
    let untagged: Vec<Instance> = (0..24).map(|i| glyph(i, (i / 12) as u32, 0)).collect();
    let tagged: Vec<Instance> = (0..24).map(|i| glyph(i, (i / 12) as u32, 4)).collect();
    let (mut plain, mut spatial) = (packed(&untagged), packed(&tagged));
    assert_eq!(plain.runs.len(), 2);
    assert_eq!(plain.heap_bytes(), spatial.heap_bytes());

    plain.release_cpu_payload();
    spatial.release_cpu_payload();
    assert_eq!(spatial.heap_bytes() - plain.heap_bytes(), 2 * std::mem::size_of::<u16>());

    let mut seen = Vec::new();
    assert!(plain.spatial_slots_all(3..20, |sid| {
        seen.push(sid);
        true
    }));
    assert_eq!(seen, [0]);
    assert!(spatial.spatial_slots_all(3..20, |sid| sid == 4));
}