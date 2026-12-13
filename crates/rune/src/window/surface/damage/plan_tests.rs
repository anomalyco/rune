use super::{Damage, GlyphAtlas, Plan};

#[test]
fn unchanged_diff_marks_the_placeholder_before_it_becomes_a_present_rect() {
    let mut damage = Damage::default();
    let mut draw = |previous| {
        damage.plan_with(
            previous,
            &[],
            (640, 480),
            [0., 0., 0., 1.],
            1,
            GlyphAtlas::default(),
            [0.; 2],
            true,
            false,
        )
    };
    assert!(matches!(draw(None), Plan::All(_)));
    assert_eq!(
        draw(Some(&[])),
        Plan::Part {
            draw: vec![[0, 0, 1, 1]],
            present: vec![[0, 0, 1, 1]]
        }
    );
    assert!(damage.synthetic_present);
    let whole = damage.plan_with(
        None,
        &[],
        (0, 0),
        [0.; 4],
        1,
        GlyphAtlas::default(),
        [0.; 2],
        true,
        false,
    );
    assert!(matches!(whole, Plan::All("empty")));
    assert!(!damage.synthetic_present);
    damage.synthetic_present = true;
    damage.reset();
    assert!(!damage.synthetic_present);
}

#[test]
fn surface_rects_keep_stationary_frames_quiet_and_localize_advancing_surfaces() {
    use crate::render::{Instance, KIND_RECT, NO_CLIP};

    let mut damage = Damage::default();
    let size = (1000u32, 800u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let rect = |x: f32, y: f32, w: f32, h: f32, fill: f32| Instance {
        rect: [x, y, w, h],
        radii: [0.0; 4],
        fill: [fill, fill, fill, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let base = [rect(10.0, 10.0, 20.0, 20.0, 0.5)];
    let edited = [rect(10.0, 10.0, 20.0, 20.0, 0.9)];

    // Frame 0: initial swapchain baseline draws whole.
    let p0 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            None,
            &base,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[400, 100, 900, 500]],
            0,
            true,
        )
        .plan
        .into_plan();
    assert!(matches!(p0, Plan::All("no previous frame")));

    // Frame 1: stationary NativeSurface (&[]) + unchanged UI -> 0 dirty rects (1x1 synthetic present).
    let p1 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&base),
            &base,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[],
            0,
            true,
        )
        .plan
        .into_plan();
    assert_eq!(
        p1,
        Plan::Part {
            draw: vec![[0, 0, 1, 1]],
            present: vec![[0, 0, 1, 1]],
        }
    );
    assert!(damage.synthetic_present);

    // Frame 2: advancing NativeSurface sub-rect ([420, 140, 460, 180]) + unchanged UI -> tight partial!
    let p2 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&base),
            &base,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[420, 140, 460, 180]],
            0,
            true,
        )
        .plan
        .into_plan();
    assert_eq!(
        p2,
        Plan::Part {
            draw: vec![[420, 140, 40, 40]],
            present: vec![[420, 140, 460, 180]],
        }
    );
    assert!(!damage.synthetic_present);

    // Frame 3: simultaneous UI edit ([10, 10, 20, 20]) + advancing surface sub-rect merges cleanly into 2 rects.
    let p3 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&base),
            &edited,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[420, 140, 460, 180]],
            0,
            true,
        )
        .plan
        .into_plan();
    let Plan::Part { draw, present } = p3 else {
        panic!("expected merged partial plan, got {p3:?}");
    };
    assert_eq!(draw.len(), 2);
    assert_eq!(present.len(), 2);
    assert!(present.contains(&[420, 140, 460, 180]));

    // Frame 4: full-screen advancing NativeSurface (> 60% of 1000x800) falls back to Plan::All.
    let p4 = damage
        .plan_with_images_surfaces_and_whole_prefix_scroll_inline(
            Some(&edited),
            &edited,
            size,
            clear,
            1,
            GlyphAtlas::default(),
            [0.0; 2],
            true,
            false,
            &[],
            &[[0, 0, 950, 750]],
            0,
            true,
        )
        .plan
        .into_plan();
    assert_eq!(p4, Plan::All("most of it changed"));
}

#[test]
fn note_whole_updates_shape_and_atlas_baseline_without_diffing() {
    let size = (1000, 800);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas { resets: 2, rasterized: 17, dirty_rows: false, pending_fills: false };
    let mut damage = Damage::default();
    assert!(!damage.current(size, clear, 3));

    damage.note_whole(size, clear, 3, atlas, [0.25, 0.75]);
    assert!(damage.current(size, clear, 3));
    assert!(!damage.synthetic_present);
    assert_eq!(damage.seen, None);
    assert!(damage.scratch.counts_is_empty());
}