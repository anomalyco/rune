use super::super::{MatchKind, ScrollScratch, match_order::match_middle_instances_sorted};
use crate::render::{Instance, KIND_RECT, NO_CLIP};
use bytemuck::Zeroable;

fn rect(x: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, 0.0, w, h],
        fill: [0.3, 0.7, 0.8, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn run(old: &[Instance], new: &[Instance], s: &mut ScrollScratch) {
    match_middle_instances_sorted(old, new, 0, 0, 3, 0, [3, 0, 32768, 512], (32768, 512), s);
}

#[test]
fn thin_columns_still_match_exact_and_shifted() {
    let mut s = ScrollScratch::default();
    run(
        &[rect(5.0, 1.0, 32.0), rect(12.0, 1.0, 24.0)],
        &[rect(5.0, 1.0, 32.0), rect(15.0, 1.0, 24.0)],
        &mut s,
    );
    assert_eq!(s.pairs.len(), 2);
    assert_eq!(s.pairs[0].kind, MatchKind::Stationary);
    assert_eq!(s.pairs[1].kind, MatchKind::Shifted);
}

#[test]
fn flat_resized_respects_minimum_interior_boundary() {
    let mut s = ScrollScratch::default();
    // 34x34 minus 1 px AA margin on each side leaves a 32x32 = 1024 px inscribed opaque interior.
    run(&[rect(5.0, 40.0, 40.0)], &[rect(8.0, 34.0, 34.0)], &mut s);
    assert_eq!(s.pairs.len(), 1);
    assert_eq!(s.pairs[0].kind, MatchKind::FlatResized);

    // 33x34 leaves 31x32 = 992 px, below MIN_FLAT_PAIR_AREA.
    run(&[rect(5.0, 40.0, 40.0)], &[rect(8.0, 33.0, 34.0)], &mut s);
    assert!(s.pairs.is_empty());
}

#[test]
fn thin_old_columns_do_not_shadow_large_resizing_panel() {
    let mut old: Vec<Instance> = (0..80).map(|i| rect((i * 2) as f32, 1.0, 48.0)).collect();
    old.push(rect(200.0, 60.0, 60.0));
    let new = [rect(203.0, 50.0, 50.0)];
    let mut s = ScrollScratch::default();
    run(&old, &new, &mut s);
    assert_eq!(s.pairs.len(), 1);
    assert_eq!(s.pairs[0].kind, MatchKind::FlatResized);
}
