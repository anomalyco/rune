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
fn single_page_sized_image_qualifies_for_scroll_blit() {
    let size = (1600u32, 1200u32);
    let clip = [0.0, 0.0, 1600.0, 1200.0];
    let page = |y: f32, w: f32, h: f32| Instance {
        rect: [80.0, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, crate::render::KIND_IMAGE, 0.0, 0.0],
        uv: [0.0, 0.0, w, h],
        clip,
        ..Instance::zeroed()
    };
    let mut pulse0 = rect(0.0, 4.0, 4.0);
    pulse0.fill = [1.0, 0.0, 0.0, 1.0];
    let mut pulse1 = rect(0.0, 4.0, 4.0);
    pulse1.fill = [0.0, 1.0, 0.0, 1.0];

    let old = [page(0.0, 1428.0, 1848.0), pulse0];
    let new = [page(-24.0, 1428.0, 1848.0), pulse1];
    let mut s = ScrollScratch::default();
    let plan = super::super::plan_scroll(&old, &new, size, &[], 0, None, &mut s)
        .expect("single page-sized Kind::Image should qualify for ScrollBlit");
    assert_eq!(plan.blit.delta(), (0, -24));
    assert!(plan.blit.is_valid_for(size));

    let hinted = super::super::plan_scroll_hinted(&old, &new, 0, 0, 0, -24, size, &[], &mut s);
    assert!(matches!(hinted, super::super::HintedScrollOutcome::Planned(_)));

    // A single small image (< 1/6 of the viewport) still stays below the scroll-blit threshold.
    let small_old = [page(100.0, 128.0, 128.0)];
    let small_new = [page(76.0, 128.0, 128.0)];
    assert!(super::super::plan_scroll(&small_old, &small_new, size, &[], 0, None, &mut s).is_none());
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
