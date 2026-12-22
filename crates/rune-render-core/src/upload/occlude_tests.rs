//! Pure CPU unit tests for inline-layer empty-occlusion preservation and bounded
//! `Occlusion::rebuild_from` parity against full `Occlusion::rebuild`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

use crate::{
    Blend, BlendMode, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_RECT, Kind,
    LAYER_MASK_PARAM, LayerSpec, NO_CLIP,
};

use super::{Occlusion, patched_slot_preserves_unoccluded_empty, tail_breaks_empty_occlusion};

fn rect(x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.4, 0.6, alpha],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn inline_layer(bounds: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance::begin_layer(bounds, clip, LayerSpec::default())
}

fn assert_occ_matches_full(occ: &Occlusion, instances: &[Instance], fences: &[u32], ctx: &str) {
    let mut full = Occlusion::default();
    full.rebuild_with_fences(instances, fences);
    assert_eq!(occ.culled_count(), full.culled_count(), "{ctx}: culled_count mismatch");
    assert_eq!(occ.is_empty(), full.is_empty(), "{ctx}: is_empty mismatch");
    for i in 0..instances.len() {
        assert_eq!(
            occ.occluded_by(i),
            full.occluded_by(i),
            "{ctx}: occluded_by({i}) mismatch"
        );
    }
}

#[test]
fn tail_breaks_empty_occlusion_allows_pure_inline_layers_and_rejects_effects_and_occluders() {
    let pure = inline_layer([0.0, 0.0, 400.0, 300.0], [0.0, 0.0, 400.0, 300.0]);
    assert!(!tail_breaks_empty_occlusion(&pure));
    assert!(!tail_breaks_empty_occlusion(&Instance::end_layer()));

    // Non-inline / disabling layer variants must break empty occlusion.
    let translucent = Instance::begin_layer(
        [0.0, 0.0, 400.0, 300.0],
        NO_CLIP,
        LayerSpec { opacity: 0.75, ..LayerSpec::default() },
    );
    let additive = Instance::begin_layer(
        [0.0, 0.0, 400.0, 300.0],
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
    );
    let blurred = Instance::begin_layer(
        [0.0, 0.0, 400.0, 300.0],
        NO_CLIP,
        LayerSpec { blur: 4.0, ..LayerSpec::default() },
    );
    let blended = pure.with_blend_mode(BlendMode::Multiply);
    let isolated = pure.isolated();
    let turned = pure.turned(0.25, [100.0, 100.0]);
    let mut masked = pure;
    masked.params[3] = LAYER_MASK_PARAM;

    for bad in [translucent, additive, blurred, blended, isolated, turned, masked] {
        assert!(tail_breaks_empty_occlusion(&bad));
    }

    // Large opaque rect still breaks; small opaque rect does not.
    assert!(tail_breaks_empty_occlusion(&rect(0.0, 0.0, 128.0, 128.0, 1.0)));
    assert!(!tail_breaks_empty_occlusion(&rect(0.0, 0.0, 32.0, 32.0, 1.0)));
}

#[test]
fn bounded_rebuild_stops_at_scrollport_layer_fence_and_preserves_prefix_occlusion() {
    // Prefix [0..60): sidebar with its own occluded glyph (index 10 covered by modal at 20).
    // Index 60: pure inline scrollport Kind::Layer (the boundary fence).
    // Tail [61..120): scrolled content inside the scrollport + closing Kind::LayerEnd at 120.
    let mut frame1 = Vec::new();
    for i in 0..60 {
        if i == 10 {
            frame1.push(glyph(30.0, 30.0));
        } else if i == 20 {
            frame1.push(rect(0.0, 0.0, 120.0, 120.0, 1.0));
        } else {
            frame1.push(glyph(300.0 + i as f32, 10.0));
        }
    }
    frame1.push(inline_layer([0.0, 140.0, 800.0, 600.0], [0.0, 140.0, 800.0, 740.0])); // 60
    for i in 0..59 {
        frame1.push(glyph(20.0 + (i as f32) * 8.0, 200.0));
    }
    frame1.push(Instance::end_layer()); // 120

    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&frame1, &[]);
    assert_eq!(occ.occluded_by(10), Some(20));
    assert_eq!(occ.culled_count(), 1);
    let bounded_before = occ.bounded_rebuilds;

    // Frame 2: scroll content [61..120) and introduce an opaque card covering a scrolled glyph.
    let mut frame2 = frame1.clone();
    frame2[70] = glyph(200.0, 300.0);
    frame2[85] = rect(180.0, 280.0, 160.0, 160.0, 1.0);
    occ.invalidate_from(61);
    occ.ensure_for_test(&frame2);

    assert_eq!(occ.bounded_rebuilds, bounded_before + 1, "must take bounded rebuild at Layer fence");
    assert_eq!(occ.last_scanned, frame2.len() - 61, "must scan only [61..len)");
    assert_occ_matches_full(&occ, &frame2, &[], "scrollport bounded rebuild with card");
    assert_eq!(occ.occluded_by(10), Some(20));
    assert_eq!(occ.occluded_by(70), Some(85));

    // Frame 3: scroll card away AND grow length inside scrollport.
    let mut frame3 = frame2.clone();
    frame3[85] = glyph(220.0, 300.0);
    frame3.insert(119, glyph(400.0, 400.0));
    occ.invalidate_from(61);
    occ.ensure_for_test(&frame3);

    assert_eq!(occ.bounded_rebuilds, bounded_before + 2);
    assert_eq!(occ.last_scanned, frame3.len() - 61);
    assert_occ_matches_full(&occ, &frame3, &[], "scrollport bounded rebuild after card leaves");
    assert_eq!(occ.occluded_by(10), Some(20));
    assert_eq!(occ.occluded_by(70), None);
}

#[test]
fn bounded_rebuild_handles_unfenced_occluders_early_fence_stop_and_disable_layers_soundly() {
    // 1. Unfenced prefix with zero prior occluders: new occluder in tail MUST continue past
    //    `first_changed` to cull earlier prefix glyphs covered by it, then stop at earlier fence.
    let mut base = Vec::new();
    for i in 0..40 {
        base.push(glyph(500.0 + i as f32, 10.0));
    }
    base.push(inline_layer([0.0, 0.0, 400.0, 400.0], [0.0, 0.0, 400.0, 400.0])); // 40 (fence)
    base.push(glyph(50.0, 50.0)); // 41 (inside layer, before first_changed)
    base.push(glyph(60.0, 50.0)); // 42
    base.push(glyph(300.0, 300.0)); // 43 (first_changed)
    base.push(Instance::end_layer()); // 44

    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&base, &[]);
    assert!(occ.is_empty());

    let mut next = base.clone();
    next[43] = rect(0.0, 0.0, 160.0, 160.0, 1.0); // covers 41 & 42 (< first_changed = 43)!
    occ.invalidate_from(43);
    occ.ensure_for_test(&next);

    assert_occ_matches_full(&occ, &next, &[], "unfenced occluder must cull 41 & 42 then stop at 40");
    assert_eq!(occ.occluded_by(41), Some(43));
    assert_eq!(occ.occluded_by(42), Some(43));
    assert!(occ.last_scanned < next.len(), "must stop at Layer fence 40 without scanning 0..40");
    assert_eq!(occ.bounded_rebuilds, 1);

    // 2. Enclosing disable_inside layer (`PlusLighter`) at index 0 MUST fail closed to full rebuild
    //    so tentatively occluded slots inside [first_changed..) are cleared back to VISIBLE.
    let mut disable_scene = vec![
        Instance::begin_layer(
            [0.0, 0.0, 400.0, 400.0],
            NO_CLIP,
            LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
        ),
        inline_layer([0.0, 0.0, 400.0, 400.0], [0.0, 0.0, 400.0, 400.0]), // 1 (inner fence)
        glyph(40.0, 40.0),                                                // 2
        glyph(200.0, 200.0),                                              // 3
        Instance::end_layer(),                                            // 4
        Instance::end_layer(),                                            // 5
    ];
    let mut occ2 = Occlusion::default();
    occ2.rebuild_with_fences(&disable_scene, &[]);
    assert!(occ2.is_empty());

    disable_scene[3] = rect(0.0, 0.0, 200.0, 200.0, 1.0); // would occlude 2 without outer PlusLighter!
    occ2.invalidate_from(2);
    occ2.ensure_for_test(&disable_scene);
    assert_eq!(occ2.bounded_rebuilds, 0, "disable_inside layer must force full rebuild");
    assert_occ_matches_full(&occ2, &disable_scene, &[], "PlusLighter ancestor clears inner occlusion");
    assert!(occ2.is_empty());

    // 3. Unfenced non-empty prefix where an occluder in `[first_changed..)` previously occluded
    //    slot 0 MUST fail closed to full rebuild when that occluder disappears.
    let mut unfenced = vec![
        glyph(40.0, 40.0),                     // 0
        glyph(300.0, 300.0),                   // 1
        rect(0.0, 0.0, 160.0, 160.0, 1.0),     // 2 (occludes 0)
    ];
    let mut occ3 = Occlusion::default();
    occ3.rebuild_with_fences(&unfenced, &[]);
    assert_eq!(occ3.occluded_by(0), Some(2));
    unfenced[2] = glyph(320.0, 300.0);
    occ3.invalidate_from(2);
    occ3.ensure_for_test(&unfenced);
    assert_eq!(occ3.bounded_rebuilds, 0);
    assert_occ_matches_full(&occ3, &unfenced, &[], "removed unfenced tail occluder uncovers slot 0");
    assert_eq!(occ3.occluded_by(0), None);
}

#[test]
fn bounded_rebuild_respects_effect_backdrop_blur_and_native_surface_fences() {
    let mut scene = Vec::new();
    for i in 0..30 {
        scene.push(glyph(20.0 + i as f32, 20.0));
    }
    scene.push(Instance {
        rect: [0.0, 0.0, 160.0, 160.0],
        params: [1.0, KIND_EFFECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }); // 30: Effect fence
    scene.push(glyph(40.0, 40.0)); // 31
    scene.push(Instance {
        rect: [0.0, 0.0, 160.0, 160.0],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }); // 32: BackdropBlur overlapping 31
    scene.push(rect(0.0, 0.0, 160.0, 160.0, 1.0)); // 33: opaque occluder blocked by blur 32

    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&scene, &[15]);
    assert_occ_matches_full(&occ, &scene, &[15], "initial effect + blur + surface fence");

    // Mutate after Effect fence at 30: bounded rebuild stops at 31!
    let mut next = scene.clone();
    next[32] = glyph(400.0, 400.0); // remove blur -> 33 now occludes 31, not 0..30!
    occ.invalidate_from(31);
    occ.ensure_for_test(&next);
    assert_eq!(occ.bounded_rebuilds, 1);
    assert_eq!(occ.last_scanned, next.len() - 31);
    assert_occ_matches_full(&occ, &next, &[15], "effect fence bounded rebuild");
    assert_eq!(occ.occluded_by(31), Some(33));

    // Mutate right after surface fence 15: bounded rebuild stops at 15!
    let mut next2 = next.clone();
    next2[16] = rect(0.0, 0.0, 160.0, 160.0, 1.0); // occludes 15, blocked from 0..15 by fence 15
    occ.invalidate_from(15);
    occ.ensure_for_test(&next2);
    assert_eq!(occ.bounded_rebuilds, 2);
    assert_eq!(occ.last_scanned, next2.len() - 15);
    assert_occ_matches_full(&occ, &next2, &[15], "surface fence bounded rebuild");
    assert_eq!(occ.occluded_by(14), None);
    assert_eq!(occ.occluded_by(15), Some(16));
}

#[test]
fn single_instance_disabling_layer_records_flag_and_forces_full_rebuild_on_append() {
    // Frame 1: single unclosed PlusLighter layer (len == 1 hits early return in `rebuild`).
    let frame1 = vec![Instance::begin_layer(
        [0.0, 0.0, 400.0, 400.0],
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
    )];
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&frame1, &[]);
    assert!(occ.is_empty());

    // Frame 2: append glyph + covering opaque rect + LayerEnd. Because frame1[0] is a
    // disabling PlusLighter layer, `rebuild_from(1)` MUST fail closed to full rebuild so
    // the outer PlusLighter clears the glyph's tentative occlusion back to VISIBLE.
    let mut frame2 = frame1;
    frame2.push(glyph(40.0, 40.0));
    frame2.push(rect(0.0, 0.0, 200.0, 200.0, 1.0));
    frame2.push(Instance::end_layer());

    occ.invalidate_from(1);
    occ.ensure_for_test(&frame2);
    assert_eq!(occ.bounded_rebuilds, 0, "1-instance disabling layer must force full rebuild");
    assert!(occ.is_empty(), "PlusLighter layer must clear appended glyph occlusion");
    assert_occ_matches_full(&occ, &frame2, &[], "1-instance PlusLighter followed by append");
}

fn backdrop_blur(x: f32, y: f32, w: f32, h: f32, sigma: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn fully_occluded_backdrop_blur_is_culled_and_skips_blur_guard() {
    // 0: background glyph under both blur and modal
    // 1: backdrop blur [40..160, 40..140] (bounds [39..161, 39..141])
    // 2: opaque modal [0..300, 0..300] (opaque core [1..299, 1..299]) covering 1 and 0
    let scene = vec![
        glyph(60.0, 60.0),
        backdrop_blur(40.0, 40.0, 120.0, 100.0, 8.0),
        rect(0.0, 0.0, 300.0, 300.0, 1.0),
    ];
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&scene, &[]);
    assert_eq!(occ.occluded_by(1), Some(2), "covered BackdropBlur must be culled by opaque modal");
    assert_eq!(occ.occluded_by(0), Some(2), "culled BackdropBlur must not push BlurGuard blocking glyph 0");
    assert!(occ.is_occluded_within(1, 3));
    assert!(!occ.is_occluded_within(1, 2), "partial range stopping before occluder 2 keeps blur visible");
    assert!(!occ.is_occluded_within(2, 3));

    // Partial coverage (blur peeks past modal right edge) must NOT be culled and MUST push BlurGuard.
    let partial = vec![
        glyph(60.0, 60.0),
        backdrop_blur(40.0, 40.0, 280.0, 100.0, 8.0),
        rect(0.0, 0.0, 300.0, 300.0, 1.0),
    ];
    let mut occ_partial = Occlusion::default();
    occ_partial.rebuild_with_fences(&partial, &[]);
    assert_eq!(occ_partial.occluded_by(1), None, "partially visible BackdropBlur must stay visible");
    assert_eq!(occ_partial.occluded_by(0), None, "visible BackdropBlur must keep BlurGuard protecting glyph 0");
    assert!(!occ_partial.is_occluded_within(1, 3));

    // A covered earlier blur sampled by a later visible blur must NOT be culled.
    let chained = vec![
        backdrop_blur(40.0, 40.0, 100.0, 80.0, 8.0),   // 0: inside modal 2, sampled by visible blur 1
        backdrop_blur(120.0, 40.0, 220.0, 80.0, 12.0), // 1: peeks past modal 2, reach overlaps 0
        rect(0.0, 0.0, 300.0, 300.0, 1.0),             // 2: covers 0, not 1
    ];
    let mut occ_chained = Occlusion::default();
    occ_chained.rebuild_with_fences(&chained, &[]);
    assert_eq!(occ_chained.occluded_by(1), None);
    assert_eq!(occ_chained.occluded_by(0), None, "later visible blur reach must block culling earlier blur");

    // Covered BackdropBlur inside a PlusLighter layer is cleared back to visible.
    let additive = vec![
        Instance::begin_layer(
            [0.0, 0.0, 300.0, 300.0],
            NO_CLIP,
            LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
        ),
        backdrop_blur(40.0, 40.0, 100.0, 80.0, 8.0),
        rect(0.0, 0.0, 300.0, 300.0, 1.0),
        Instance::end_layer(),
    ];
    let mut occ_add = Occlusion::default();
    occ_add.rebuild_with_fences(&additive, &[]);
    assert!(occ_add.is_empty());
    assert_eq!(occ_add.occluded_by(1), None);
}

#[test]
fn covered_blur_guard_protects_partial_draw_range_while_full_frame_still_culls() {
    // 0: background glyph inside both intermediate occluder 2 and blur 1's reach
    // 1: backdrop blur [40..160, 40..140] (covered by modal 3, NOT covered by occluder 2)
    // 2: intermediate opaque rect [50..130, 50..130] covering glyph 0, smaller than blur 1
    // 3: fullscreen modal [0..300, 0..300] covering 0, 1, and 2
    let scene = vec![
        glyph(70.0, 70.0),
        backdrop_blur(40.0, 40.0, 120.0, 100.0, 8.0),
        rect(50.0, 50.0, 80.0, 80.0, 1.0),
        rect(0.0, 0.0, 300.0, 300.0, 1.0),
    ];
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&scene, &[]);
    // Blur 1 is occluded by modal 3; glyph 0 MUST be occluded by modal 3 (NOT by intermediate
    // occluder 2!) so a partial draw_range(0..3) where blur 1 IS visible still paints glyph 0.
    assert_eq!(occ.occluded_by(1), Some(3));
    assert_eq!(occ.occluded_by(0), Some(3));
    assert!(occ.is_occluded_within(0, 4), "full frame culls glyph 0 behind modal 3");
    assert!(occ.is_occluded_within(1, 4), "full frame culls blur 1 behind modal 3");
    assert!(!occ.is_occluded_within(1, 3), "partial range 0..3 keeps blur 1 visible");
    assert!(!occ.is_occluded_within(0, 3), "partial range 0..3 must NOT cull glyph 0 behind visible blur 1");

    // Same invariant when glyph 0 sits in blur 1's 3σ+2 halo OUTSIDE modal 3, covered only by
    // intermediate occluder 2 (which is larger in area than modal 3):
    // 0: glyph at (205, 70) — inside blur 1's halo (sigma=20 -> reach=63 -> x1=223)
    // 1: blur [40..160, 40..140] with sigma=20 (reach x = -23..223)
    // 2: intermediate occluder [180..420, 0..300] (covers glyph 0, does NOT cover blur 1!)
    // 3: modal [0..190, 0..300] (covers blur 1, does NOT cover glyph 0!)
    let halo_scene = vec![
        glyph(205.0, 70.0),
        backdrop_blur(40.0, 40.0, 120.0, 100.0, 20.0),
        rect(180.0, 0.0, 240.0, 300.0, 1.0),
        rect(0.0, 0.0, 190.0, 300.0, 1.0),
    ];
    let mut occ_halo = Occlusion::default();
    occ_halo.rebuild_with_fences(&halo_scene, &[]);
    assert_eq!(occ_halo.occluded_by(1), Some(3), "modal 3 covers blur 1");
    assert_eq!(
        occ_halo.occluded_by(0),
        None,
        "intermediate occluder 2 (< covered_by 3) must NOT cull halo glyph 0",
    );
    assert!(!occ_halo.is_occluded_within(0, 3));
}

#[test]
fn patched_slot_preserves_unoccluded_empty_classifies_all_kinds_and_slot0() {
    let with_kind = |kind: Kind, w: f32, h: f32, alpha: f32| Instance {
        rect: [0.0, 0.0, w, h],
        fill: [0.2, 0.4, 0.6, alpha],
        params: [0.0, kind.as_f32(), 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    let small = rect(0.0, 0.0, 16.0, 16.0, 1.0);
    let plain_kinds = [
        Kind::Rect,
        Kind::Shadow,
        Kind::Glyph,
        Kind::Inset,
        Kind::Gradient,
        Kind::Segment,
        Kind::Triangle,
        Kind::Image,
        Kind::Dashed,
        Kind::Radial,
    ];
    for kind in plain_kinds {
        let inst = with_kind(kind, 16.0, 16.0, 1.0);
        assert!(patched_slot_preserves_unoccluded_empty(1, &small, &inst));
        assert!(patched_slot_preserves_unoccluded_empty(1, &inst, &small));
        assert!(patched_slot_preserves_unoccluded_empty(0, &small, &inst));
        if kind != Kind::Rect {
            let large_non_rect = with_kind(kind, 200.0, 200.0, 1.0);
            assert!(patched_slot_preserves_unoccluded_empty(
                1,
                &small,
                &large_non_rect,
            ));
        }
    }

    // Translucent and soft-edged large rects are not opaque occluders.
    let translucent = rect(0.0, 0.0, 200.0, 200.0, 0.5);
    let mut soft = rect(0.0, 0.0, 200.0, 200.0, 1.0);
    soft.params[2] = 1.0;
    assert!(patched_slot_preserves_unoccluded_empty(1, &small, &translucent));
    assert!(patched_slot_preserves_unoccluded_empty(1, &small, &soft));

    // Qualifying opaque box at index > 0 breaks; slot 0 cannot occlude any earlier slot.
    let opaque_box = rect(0.0, 0.0, 200.0, 200.0, 1.0);
    assert!(!patched_slot_preserves_unoccluded_empty(1, &small, &opaque_box));
    assert!(patched_slot_preserves_unoccluded_empty(0, &small, &opaque_box));
    assert!(patched_slot_preserves_unoccluded_empty(0, &opaque_box, &small));

    // Structural kinds (including pure inline layers) and unknown `None` kinds fail closed on
    // either side at both slot 0 and slot > 0.
    let pure_layer = inline_layer([0.0, 0.0, 400.0, 300.0], NO_CLIP);
    let disable_layer = Instance::begin_layer(
        [0.0, 0.0, 400.0, 300.0],
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
    );
    let effect = with_kind(Kind::Effect, 160.0, 160.0, 1.0);
    let blur = backdrop_blur(0.0, 0.0, 160.0, 160.0, 8.0);
    let unknown_num = Instance { params: [0.0, 99.0, 0.0, 0.0], ..small };
    let unknown_nan = Instance { params: [0.0, f32::NAN, 0.0, 0.0], ..small };
    for barrier in [pure_layer, disable_layer, Instance::end_layer(), effect, blur, unknown_num, unknown_nan] {
        for idx in [0, 1] {
            assert!(!patched_slot_preserves_unoccluded_empty(idx, &small, &barrier));
            assert!(!patched_slot_preserves_unoccluded_empty(idx, &barrier, &small));
        }
    }
}

#[test]
fn can_keep_unoccluded_empty_requires_valid_empty_without_occluders_or_disable_layers() {
    let mut occ = Occlusion::default();
    assert!(!occ.can_keep_unoccluded_empty(0));

    // Large opaque root rect at slot 0 does not set `any_occluder`.
    let plain = vec![
        rect(0.0, 0.0, 1280.0, 800.0, 1.0),
        rect(10.0, 10.0, 12.0, 12.0, 1.0),
        glyph(40.0, 40.0),
    ];
    occ.rebuild_with_fences(&plain, &[]);
    assert!(occ.can_keep_unoccluded_empty(plain.len()));
    assert!(!occ.can_keep_unoccluded_empty(plain.len() - 1));
    assert!(!occ.can_keep_unoccluded_empty(plain.len() + 1));

    occ.invalidate_from(1);
    assert!(!occ.can_keep_unoccluded_empty(plain.len()));
    occ.invalidate();
    assert!(!occ.can_keep_unoccluded_empty(plain.len()));

    // Non-disabling inline layer without `i > 0` occluders remains eligible.
    let inline_scene = vec![
        inline_layer([0.0, 0.0, 400.0, 300.0], NO_CLIP),
        rect(10.0, 10.0, 12.0, 12.0, 1.0),
        Instance::end_layer(),
    ];
    occ.rebuild_with_fences(&inline_scene, &[]);
    assert!(occ.can_keep_unoccluded_empty(inline_scene.len()));

    // Uncovering opaque occluder at `i > 0` (`culled_count == 0`, `any_occluder == true`).
    let idle_occ = vec![
        rect(500.0, 500.0, 10.0, 10.0, 1.0),
        rect(0.0, 0.0, 300.0, 300.0, 1.0),
    ];
    occ.rebuild_with_fences(&idle_occ, &[]);
    assert!(occ.is_valid_empty_for(idle_occ.len()));
    assert!(!occ.can_keep_unoccluded_empty(idle_occ.len()));

    // Non-empty occlusion map (`culled_count > 0`).
    let culled = vec![
        rect(40.0, 40.0, 10.0, 10.0, 1.0),
        rect(0.0, 0.0, 300.0, 300.0, 1.0),
    ];
    occ.rebuild_with_fences(&culled, &[]);
    assert_eq!(occ.culled_count(), 1);
    assert!(!occ.can_keep_unoccluded_empty(culled.len()));

    // Disabling layer (`any_disable_layer == true`), both multi-instance and single-instance.
    let disable_layer = Instance::begin_layer(
        [0.0, 0.0, 400.0, 300.0],
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
    );
    let disabled_scene = vec![disable_layer, rect(10.0, 10.0, 12.0, 12.0, 1.0), Instance::end_layer()];
    occ.rebuild_with_fences(&disabled_scene, &[]);
    assert!(occ.is_valid_empty_for(disabled_scene.len()));
    assert!(!occ.can_keep_unoccluded_empty(disabled_scene.len()));

    let single_disabled = vec![disable_layer];
    occ.rebuild_with_fences(&single_disabled, &[]);
    assert!(occ.is_valid_empty_for(1));
    assert!(!occ.can_keep_unoccluded_empty(1));
}

#[test]
fn disabled_occlusion_clears_cached_map_and_skips_ensure_until_reenabled() {
    let scene = vec![
        rect(40.0, 40.0, 10.0, 10.0, 1.0),
        rect(0.0, 0.0, 300.0, 300.0, 1.0),
    ];
    let mut occ = Occlusion::default();
    assert!(!occ.is_disabled());
    occ.rebuild_with_fences(&scene, &[2]);
    assert_eq!(occ.culled_count(), 1);
    assert_eq!(occ.occluded_by(0), Some(1));
    assert!(occ.heap_bytes() > 0);
    let rebuilds = occ.rebuilds;

    occ.set_disabled(true);
    assert!(occ.is_disabled());
    assert!(occ.is_empty());
    assert!(!occ.is_valid());
    assert_eq!(occ.culled_count(), 0);
    assert_eq!(occ.occluded_by(0), None);
    assert!(!occ.is_occluded_within(0, 2));
    assert!(occ.surface_fences.is_empty());
    assert_eq!(occ.heap_bytes(), 0);
    let mut visible = Vec::new();
    occ.for_each_visible(0..2, 2, |r| visible.push(r));
    assert_eq!(visible, vec![0..2]);

    occ.ensure_for_test(&scene);
    occ.invalidate_from(1);
    occ.ensure_for_test(&scene);
    assert_eq!(occ.rebuilds, rebuilds);
    assert!(occ.is_empty());
    assert!(!occ.is_valid());
    assert_eq!(occ.heap_bytes(), 0);

    // Rest reclamation must keep occlusion disabled on discrete GPUs.
    occ.give_back();
    assert!(occ.is_disabled());

    occ.set_disabled(false);
    assert!(!occ.is_disabled());
    occ.ensure_for_test(&scene);
    assert!(occ.is_valid());
    assert_eq!(occ.occluded_by(0), Some(1));
    assert_eq!(occ.rebuilds, rebuilds + 1);
}

fn plain_scene(len: usize) -> Vec<Instance> {
    (0..len).map(|i| glyph(500.0 + i as f32, 10.0)).collect()
}

#[test]
fn bounded_rebuild_nonempty_prefix_interior_edit_and_shrink_stop_at_enclosing_fence() {
    // [0..40): occluded pair (10, 20); 40: inline Layer fence; 41..45: interior; 45: LayerEnd.
    let mut frame1 = plain_scene(46);
    frame1[10] = glyph(30.0, 30.0);
    frame1[20] = rect(0.0, 0.0, 120.0, 120.0, 1.0);
    frame1[40] = inline_layer([0.0, 0.0, 400.0, 400.0], NO_CLIP);
    frame1[41] = glyph(30.0, 30.0);
    frame1[42] = glyph(160.0, 30.0);
    frame1[45] = Instance::end_layer();

    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&frame1, &[]);
    assert_eq!((occ.occluded_by(10), occ.culled_count()), (Some(20), 1));

    // Add occluder at interior slot 44 (non-empty prior map, not boundary-fenced).
    let mut frame2 = frame1.clone();
    frame2[44] = rect(0.0, 0.0, 240.0, 120.0, 1.0);
    occ.invalidate_from(44);
    occ.ensure_for_test(&frame2);
    assert_eq!((occ.bounded_rebuilds, occ.last_scanned), (1, frame2.len() - 40));
    assert_eq!((occ.occluded_by(10), occ.occluded_by(41), occ.occluded_by(42)), (Some(20), Some(44), Some(44)));
    assert_occ_matches_full(&occ, &frame2, &[], "non-empty interior add occluder");

    // Remove occluder at 44: clears 41 & 42 back to visible without scanning [0..40).
    let mut frame3 = frame2.clone();
    frame3[44] = glyph(520.0, 100.0);
    occ.invalidate_from(44);
    occ.ensure_for_test(&frame3);
    assert_eq!((occ.bounded_rebuilds, occ.last_scanned, occ.culled_count()), (2, frame3.len() - 40, 1));
    assert_eq!((occ.occluded_by(10), occ.occluded_by(41), occ.occluded_by(42)), (Some(20), None, None));
    assert_occ_matches_full(&occ, &frame3, &[], "non-empty interior remove occluder");

    // Smaller occluder at 43 (covers 41) + larger at 44 (covers 41, 42, 43), then shrink at 44.
    let mut frame4 = frame1;
    frame4[43] = rect(10.0, 10.0, 100.0, 100.0, 1.0);
    frame4[44] = rect(0.0, 0.0, 240.0, 120.0, 1.0);
    occ.invalidate_from(43);
    occ.ensure_for_test(&frame4);
    assert_eq!(occ.bounded_rebuilds, 3);
    assert_occ_matches_full(&occ, &frame4, &[], "non-empty two-occluder setup");

    let frame5 = frame4[..44].to_vec();
    occ.invalidate_from(44);
    occ.ensure_for_test(&frame5);
    assert_eq!((occ.bounded_rebuilds, occ.last_scanned), (4, frame5.len() - 40));
    assert_eq!((occ.occluded_by(10), occ.occluded_by(41), occ.occluded_by(42), occ.occluded_by(43)), (Some(20), Some(43), None, None));
    assert_occ_matches_full(&occ, &frame5, &[], "non-empty interior truncate shrink");
}

#[test]
fn bounded_rebuild_nonempty_prefix_respects_surface_fence_and_nested_layers() {
    // Surface fence at 25 with occluded pair (5, 10) below it; edit at 28 stops before slot 24.
    let mut surf = plain_scene(30);
    for i in [5, 24, 25, 26] {
        surf[i] = glyph(30.0, 30.0);
    }
    for i in [10, 28] {
        surf[i] = rect(0.0, 0.0, 160.0, 160.0, 1.0);
    }
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&surf, &[25]);
    assert_eq!((occ.occluded_by(5), occ.occluded_by(24), occ.occluded_by(25), occ.occluded_by(26)), (Some(10), None, Some(28), Some(28)));

    surf[28] = glyph(600.0, 200.0);
    occ.invalidate_from(28);
    occ.ensure_for_test(&surf);
    assert_eq!((occ.bounded_rebuilds, occ.last_scanned), (1, surf.len() - 25));
    assert_eq!((occ.occluded_by(5), occ.occluded_by(25), occ.occluded_by(26)), (Some(10), None, None));
    assert_occ_matches_full(&occ, &surf, &[25], "non-empty surface fence interior edit");

    // Nested pure inline layers: outer [10..26), inner [15..19). Edit at 22 stops at LayerEnd 18.
    let mut nested = plain_scene(26);
    for i in [2, 16, 19] {
        nested[i] = glyph(30.0, 30.0);
    }
    for i in [6, 17, 22] {
        nested[i] = rect(0.0, 0.0, 160.0, 160.0, 1.0);
    }
    nested[10] = inline_layer([0.0, 0.0, 400.0, 400.0], NO_CLIP);
    nested[15] = inline_layer([0.0, 0.0, 400.0, 400.0], NO_CLIP);
    nested[18] = Instance::end_layer();
    nested[25] = Instance::end_layer();
    let mut occ_n = Occlusion::default();
    occ_n.rebuild_with_fences(&nested, &[]);
    assert_eq!(occ_n.culled_count(), 3);

    nested[22] = glyph(600.0, 10.0);
    occ_n.invalidate_from(22);
    occ_n.ensure_for_test(&nested);
    assert_eq!((occ_n.bounded_rebuilds, occ_n.last_scanned), (1, nested.len() - 18));
    assert_eq!((occ_n.occluded_by(2), occ_n.occluded_by(16), occ_n.occluded_by(19)), (Some(6), Some(17), None));
    assert_occ_matches_full(&occ_n, &nested, &[], "non-empty nested LayerEnd fence");
}

#[test]
fn bounded_rebuild_nonempty_prefix_handles_dirty_slot0_and_clear_to_empty() {
    // Dirty slot 0 + non-empty unfenced edit at 35: stops at Layer 30, preserves (15, 20),
    // uncovers 32, and re-evaluates slot 0 up to Layer 10.
    let mut scene = plain_scene(37);
    for i in [0, 15, 32] {
        scene[i] = glyph(30.0, 30.0);
    }
    for i in [5, 20, 35] {
        scene[i] = rect(0.0, 0.0, 160.0, 160.0, 1.0);
    }
    scene[10] = inline_layer([0.0, 0.0, 400.0, 400.0], NO_CLIP);
    scene[25] = Instance::end_layer();
    scene[30] = inline_layer([0.0, 0.0, 400.0, 400.0], NO_CLIP);
    scene[36] = Instance::end_layer();
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&scene, &[]);
    assert_eq!(occ.culled_count(), 3);

    scene[0] = glyph(40.0, 40.0);
    scene[35] = glyph(600.0, 10.0);
    occ.invalidate_slot0_and_from(35);
    occ.ensure_for_test(&scene);
    assert_eq!((occ.bounded_rebuilds, occ.last_scanned), (1, (scene.len() - 30) + 9 + 1));
    assert_eq!((occ.occluded_by(0), occ.occluded_by(15), occ.occluded_by(32)), (Some(5), Some(20), None));
    assert_occ_matches_full(&occ, &scene, &[], "non-empty dirty slot 0 + interior edit");

    // Removing the sole occluder clears culled_count to 0 and empties occluded_by boundedly.
    let mut solo = plain_scene(26);
    solo[20] = inline_layer([0.0, 0.0, 400.0, 400.0], NO_CLIP);
    solo[21] = glyph(30.0, 30.0);
    solo[23] = rect(0.0, 0.0, 160.0, 160.0, 1.0);
    solo[25] = Instance::end_layer();
    let mut occ_s = Occlusion::default();
    occ_s.rebuild_with_fences(&solo, &[]);
    solo[23] = glyph(600.0, 10.0);
    occ_s.invalidate_from(23);
    occ_s.ensure_for_test(&solo);
    assert_eq!((occ_s.bounded_rebuilds, occ_s.last_scanned, occ_s.culled_count()), (1, solo.len() - 20, 0));
    assert!(occ_s.is_empty());
    assert_occ_matches_full(&occ_s, &solo, &[], "non-empty clears back to empty");
}
