use super::*;

#[test]
fn grow_hole_expands_fractional_rects_outward_and_clamps() {
    assert_eq!(grow_hole([10.3, 20.8, 100.2, 50.1], (1920, 1080)), Some([10, 20, 101, 51]));
    // Negative origin clipped to 0, extending past right/bottom edge clipped to bounds.
    assert_eq!(grow_hole([-10.5, -2.0, 30.2, 12.1], (100, 100)), Some([0, 0, 20, 11]));
    assert_eq!(grow_hole([90.4, 95.1, 50.0, 20.0], (100, 100)), Some([90, 95, 10, 5]));
    // Invalid / non-positive / out-of-bounds holes are ignored.
    assert_eq!(grow_hole([0.0, 0.0, 0.0, 10.0], (100, 100)), None);
    assert_eq!(grow_hole([0.0, 0.0, -5.0, 10.0], (100, 100)), None);
    assert_eq!(grow_hole([f32::NAN, 0.0, 10.0, 10.0], (100, 100)), None);
    assert_eq!(grow_hole([0.0, f32::INFINITY, 10.0, 10.0], (100, 100)), None);
    assert_eq!(grow_hole([200.0, 0.0, 10.0, 10.0], (100, 100)), None);
    assert_eq!(grow_hole([0.0, 0.0, 10.0, 10.0], (0, 100)), None);
}

fn assert_exact_complement(bounds: (u32, u32), holes: &[[f32; 4]]) {
    let grown = normalize_holes(bounds, holes);
    let rects = subtract_holes(bounds, holes);
    // All output rects must be positive-area, inside bounds, and pairwise disjoint.
    for (i, &[x, y, w, h]) in rects.iter().enumerate() {
        assert!(w > 0 && h > 0, "non-positive rect: [{x}, {y}, {w}, {h}]");
        assert!(x >= 0 && y >= 0 && x + w <= bounds.0 as i32 && y + h <= bounds.1 as i32);
        for &[ox, oy, ow, oh] in &rects[i + 1..] {
            let disjoint = x + w <= ox || ox + ow <= x || y + h <= oy || oy + oh <= y;
            assert!(disjoint, "rects overlap: [{x},{y},{w},{h}] vs [{ox},{oy},{ow},{oh}]");
        }
    }
    // Check every cell in the small test grid matches exact complement of grown holes.
    for py in 0..bounds.1 as i32 {
        for px in 0..bounds.0 as i32 {
            let in_hole = grown.iter().any(|&[hx, hy, hw, hh]| {
                px >= hx && py >= hy && px < hx + hw && py < hy + hh
            });
            let covered_count = rects
                .iter()
                .filter(|&&[rx, ry, rw, rh]| px >= rx && py >= ry && px < rx + rw && py < ry + rh)
                .count();
            assert_eq!(
                covered_count,
                usize::from(!in_hole),
                "mismatch at ({px}, {py}): in_hole={in_hole}, rects={rects:?}"
            );
        }
    }
}

#[test]
fn subtract_holes_matches_exact_complement_across_geometries() {
    // No holes -> full output.
    assert_eq!(subtract_holes((1920, 1080), &[]), vec![[0, 0, 1920, 1080]]);
    // Full-output hole -> empty input region.
    assert_eq!(subtract_holes((1920, 1080), &[[0.0, 0.0, 1920.0, 1080.0]]), Vec::<[i32; 4]>::new());
    // Single centered card hole -> 4 strips.
    assert_exact_complement((40, 30), &[[10.2, 8.7, 15.1, 10.4]]);
    // Top bar + popover card below it.
    assert_exact_complement((40, 30), &[[0.0, 0.0, 40.0, 4.0], [20.0, 5.0, 12.0, 14.0]]);
    // Overlapping holes + partially off-screen holes + invalid hole.
    assert_exact_complement(
        (32, 24),
        &[
            [-4.0, 2.0, 12.5, 10.0],
            [5.0, 6.0, 14.0, 12.0],
            [24.0, 18.0, 20.0, 20.0],
            [f32::NAN, 0.0, 5.0, 5.0],
        ],
    );
    // Corner-to-corner covering via two overlapping halves.
    assert_exact_complement((20, 20), &[[0.0, 0.0, 12.0, 20.0], [10.0, 0.0, 10.0, 20.0]]);
    assert_eq!(
        subtract_holes((20, 20), &[[0.0, 0.0, 12.0, 20.0], [10.0, 0.0, 10.0, 20.0]]),
        Vec::<[i32; 4]>::new()
    );
}

fn holes_only(holes: &[[f32; 4]]) -> AreaRef<'_> {
    AreaRef { holes, bands: [0.0; 4], hole_origin: (0.0, 0.0) }
}

#[test]
fn lifecycle_waits_for_overlay_configure_output_and_protocols_then_maps_and_updates() {
    let mut s = LifecycleState::default();
    let holes = [[100.0, 50.0, 300.0, 200.0]];
    let area = holes_only(&holes);

    // Overlay not ready yet -> nothing created.
    assert!(step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: false,
        output: Some(3),
        area: Some(area),
        protocols_available: true,
    }).is_empty());
    assert_eq!(s, LifecycleState::Inactive);

    // Overlay ready, output unknown -> nothing created.
    assert!(step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: true,
        output: None,
        area: Some(area),
        protocols_available: true,
    }).is_empty());

    // Protocols unavailable -> nothing created.
    assert!(step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: true,
        output: Some(3),
        area: Some(area),
        protocols_available: false,
    }).is_empty());

    // Ready + known output + protocols -> creates bufferless catcher.
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(3),
            area: Some(area),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Create { output: 3 }]
    );
    assert_eq!(s, LifecycleState::Configuring { output: 3 });

    // Zero configure is ignored until compositor sends real dimensions.
    assert!(step_lifecycle(&mut s, LifecycleEvent::Configure { width: 0, height: 0, area }).is_empty());
    assert_eq!(s, LifecycleState::Configuring { output: 3 });

    // First non-zero configure maps catcher with subtracted region.
    let expected_rects = subtract_holes((1920, 1080), &holes);
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Configure { width: 1920, height: 1080, area })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![LifecycleEffect::Map { width: 1920, height: 1080, input_rects: expected_rects.clone() }]
    );
    assert_eq!(s.mapped_size(), Some((1920, 1080)));

    // Same holes again -> zero effects (no redundant commit).
    assert!(step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: true,
        output: Some(3),
        area: Some(area),
        protocols_available: true,
    }).is_empty());

    // Updated holes -> single UpdateRegion effect.
    let holes2 = [[200.0, 50.0, 300.0, 200.0]];
    let area2 = holes_only(&holes2);
    let expected_rects2 = subtract_holes((1920, 1080), &holes2);
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(3),
            area: Some(area2),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::UpdateRegion { input_rects: expected_rects2 }]
    );

    // Output changed -> Destroy old catcher and Create new catcher on new output.
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(7),
            area: Some(area2),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Destroy, LifecycleEffect::Create { output: 7 }]
    );
    assert_eq!(s, LifecycleState::Configuring { output: 7 });

    // set_outside(None) -> Destroy.
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(7),
            area: None,
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Destroy]
    );
    assert_eq!(s, LifecycleState::Inactive);
}

#[test]
fn lifecycle_end_and_catcher_closed_destroy_once_and_block_after_end() {
    let mut s = LifecycleState::default();
    let area = AreaRef::default();
    let _ = step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: true,
        output: Some(1),
        area: Some(area),
        protocols_available: true,
    });
    // Compositor closes catcher itself -> destroys catcher, returns to Inactive.
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::CatcherClosed).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Destroy]
    );
    assert_eq!(s, LifecycleState::Inactive);
    assert!(step_lifecycle(&mut s, LifecycleEvent::CatcherClosed).is_empty());

    // Recreate, then End (hide/close/drop) -> Destroy once and permanently Ended.
    let _ = step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: true,
        output: Some(1),
        area: Some(area),
        protocols_available: true,
    });
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::End).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Destroy]
    );
    assert!(s.is_ended());
    assert!(step_lifecycle(&mut s, LifecycleEvent::End).is_empty());
    assert!(step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: true,
        output: Some(1),
        area: Some(area),
        protocols_available: true,
    }).is_empty());
}

#[test]
fn exhaustive_lifecycle_sequences_match_creates_and_destroys() {
    let area_a = AreaRef { holes: &[[10.0, 10.0, 50.0, 50.0]], bands: [0.0; 4], hole_origin: (0.0, 0.0) };
    let area_b = AreaRef { holes: &[[20.0, 20.0, 50.0, 50.0]], bands: [0.0, 0.0, 10.0, 0.0], hole_origin: (0.0, 0.0) };
    let events = [
        LifecycleEvent::Sync { overlay_ready: true, output: Some(1), area: Some(area_a), protocols_available: true },
        LifecycleEvent::Sync { overlay_ready: true, output: Some(2), area: Some(area_b), protocols_available: true },
        LifecycleEvent::Sync { overlay_ready: true, output: Some(1), area: None, protocols_available: true },
        LifecycleEvent::Configure { width: 800, height: 600, area: area_a },
        LifecycleEvent::CatcherClosed,
        LifecycleEvent::End,
    ];

    fn walk(state: LifecycleState, live: u32, creates: u32, destroys: u32, depth: usize, events: &[LifecycleEvent<'_>]) {
        assert!(live <= 1);
        assert_eq!(state.has_surface(), live == 1);
        assert_eq!(creates, destroys + live);
        if state.is_ended() {
            assert_eq!(live, 0);
        }
        if depth == 0 {
            let mut end = state;
            let mut end_live = live;
            let mut end_destroys = destroys;
            for effect in step_lifecycle(&mut end, LifecycleEvent::End) {
                match effect {
                    LifecycleEffect::Destroy => {
                        assert_eq!(end_live, 1);
                        end_live -= 1;
                        end_destroys += 1;
                    }
                    other => panic!("End emitted {other:?}"),
                }
            }
            assert_eq!(end_live, 0);
            assert_eq!(creates, end_destroys);
            return;
        }
        for ev in events {
            let mut next = state.clone();
            let mut next_live = live;
            let mut next_creates = creates;
            let mut next_destroys = destroys;
            for effect in step_lifecycle(&mut next, ev.clone()) {
                match effect {
                    LifecycleEffect::Create { .. } => {
                        assert!(!state.is_ended());
                        assert_eq!(next_live, 0);
                        next_live += 1;
                        next_creates += 1;
                    }
                    LifecycleEffect::Destroy => {
                        assert_eq!(next_live, 1);
                        next_live -= 1;
                        next_destroys += 1;
                    }
                    LifecycleEffect::Map { .. } | LifecycleEffect::Resize { .. } | LifecycleEffect::UpdateRegion { .. } => {
                        assert_eq!(next_live, 1);
                    }
                }
            }
            walk(next, next_live, next_creates, next_destroys, depth - 1, events);
        }
    }

    walk(LifecycleState::default(), 0, 0, 0, 4, &events);
}

#[test]
fn gesture_fires_on_clean_pointer_release_and_cancels_on_interference_or_drag_into_hole() {
    let bounds = (1000, 800);
    let holes = normalize_holes(bounds, &[[200.0, 200.0, 300.0, 200.0]]);
    let mut g = GestureState::default();

    // Clean primary press + release outside holes fires Primary on release (not press-down).
    assert!(step_gesture(&mut g, GestureEvent::PointerEnter { x: 50.0, y: 50.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &holes).is_empty());
    assert_eq!(
        step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &holes)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Primary)]
    );

    // Secondary button works too without needing a new PointerEnter.
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Secondary, pressed: true }, bounds, &holes).is_empty());
    assert_eq!(
        step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Secondary, pressed: false }, bounds, &holes)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Secondary)]
    );

    // Drag starting outside and ending inside a hole reports nothing.
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 250.0, y: 250.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &holes).is_empty());

    // Multi-button chord cancels until all buttons release.
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 50.0, y: 50.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Secondary, pressed: true }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Secondary, pressed: false }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &holes).is_empty());

    // Invalidate covering the press point cancels the in-flight press while preserving hover.
    let covering_holes = normalize_holes(bounds, &[[0.0, 0.0, 100.0, 100.0]]);
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, bounds, &covering_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &covering_holes).is_empty());
    // Next clean press without moving mouse still fires once the point is outside holes again.
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &holes).is_empty());
    assert_eq!(
        step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &holes)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Primary)]
    );

    // Pointer leave cancels an in-flight press.
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerLeave, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &holes).is_empty());

    // Reset clears both hover and in-flight contacts.
    assert!(step_gesture(&mut g, GestureEvent::PointerEnter { x: 50.0, y: 50.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Reset, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &holes).is_empty());
}

#[test]
fn gesture_handles_single_touch_tap_multi_touch_cancel_and_drag_into_hole() {
    let bounds = (1000, 800);
    let holes = normalize_holes(bounds, &[[200.0, 200.0, 300.0, 200.0]]);
    let mut g = GestureState::default();

    // Single-finger tap outside holes reports PointerButton::Primary.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 1, x: 50.0, y: 50.0 }, bounds, &holes).is_empty());
    assert!(g.owns_touch(1));
    assert!(!g.owns_touch(2));
    assert_eq!(
        step_gesture(&mut g, GestureEvent::TouchUp { id: 1 }, bounds, &holes).into_iter().collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Primary)]
    );
    assert!(!g.owns_touch(1));

    // Touch dragged into hole reports nothing.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 2, x: 50.0, y: 50.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchMotion { id: 2, x: 300.0, y: 300.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 2 }, bounds, &holes).is_empty());

    // Second finger cancels both touches until all fingers lift.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 3, x: 50.0, y: 50.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 4, x: 80.0, y: 80.0 }, bounds, &holes).is_empty());
    assert!(g.owns_touch(3) && g.owns_touch(4));
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 4 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 3 }, bounds, &holes).is_empty());
    assert!(!g.owns_touch(3) && !g.owns_touch(4));

    // TouchCancel clears active touch.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 5, x: 50.0, y: 50.0 }, bounds, &holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchCancel, bounds, &holes).is_empty());
    assert!(!g.owns_touch(5));
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 5 }, bounds, &holes).is_empty());
}

#[test]
fn gesture_invalidate_preserves_or_cancels_pointer_press_based_on_new_holes() {
    let bounds = (1000, 800);
    let initial_holes = normalize_holes(bounds, &[[200.0, 200.0, 300.0, 200.0]]);
    let grown_elsewhere = normalize_holes(bounds, &[[200.0, 200.0, 300.0, 350.0]]);
    let covering_press = normalize_holes(bounds, &[[0.0, 0.0, 100.0, 100.0]]);
    let mut g = GestureState::default();

    // 1. Press outside, Invalidate with holes that still leave the press point outside, release -> fires.
    assert!(step_gesture(&mut g, GestureEvent::PointerEnter { x: 50.0, y: 50.0 }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, bounds, &grown_elsewhere).is_empty());
    assert_eq!(
        step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &grown_elsewhere)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Primary)]
    );

    // 2. Press outside, Invalidate with a hole covering the press point -> cancelled (even if dragged back out).
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, bounds, &covering_press).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 150.0, y: 150.0 }, bounds, &covering_press).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &covering_press).is_empty());

    // 3. Press outside, holes grow under the pointer, release inside the new hole -> fires nothing.
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 50.0, y: 50.0 }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &covering_press).is_empty());

    // 4. Catcher resize: stays armed if press stays inside new bounds and outside holes; cancels if clipped.
    let resized_keep = (600, 500);
    let resized_holes = normalize_holes(resized_keep, &[[200.0, 200.0, 200.0, 200.0]]);
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Secondary, pressed: true }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, resized_keep, &resized_holes).is_empty());
    assert_eq!(
        step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Secondary, pressed: false }, resized_keep, &resized_holes)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Secondary)]
    );

    let resized_clip = (40, 40);
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, resized_clip, &[]).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, resized_clip, &[]).is_empty());
}

#[test]
fn gesture_invalidate_preserves_or_cancels_touch_press_based_on_new_holes() {
    let bounds = (1000, 800);
    let initial_holes = normalize_holes(bounds, &[[200.0, 200.0, 300.0, 200.0]]);
    let grown_elsewhere = normalize_holes(bounds, &[[200.0, 200.0, 300.0, 350.0]]);
    let covering_press = normalize_holes(bounds, &[[0.0, 0.0, 100.0, 100.0]]);
    let mut g = GestureState::default();

    // 1. Touch down outside, Invalidate with holes still leaving touch outside, lift -> fires Primary.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 1, x: 50.0, y: 50.0 }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, bounds, &grown_elsewhere).is_empty());
    assert!(g.owns_touch(1));
    assert_eq!(
        step_gesture(&mut g, GestureEvent::TouchUp { id: 1 }, bounds, &grown_elsewhere)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Primary)]
    );
    assert!(!g.owns_touch(1));

    // 2. Touch down outside, Invalidate with a hole covering the touch point -> cancelled even after dragging out.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 2, x: 50.0, y: 50.0 }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, bounds, &covering_press).is_empty());
    assert!(g.owns_touch(2));
    assert!(step_gesture(&mut g, GestureEvent::TouchMotion { id: 2, x: 150.0, y: 150.0 }, bounds, &covering_press).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 2 }, bounds, &covering_press).is_empty());
    assert!(!g.owns_touch(2));

    // 3. Touch down outside, holes grow under the touch, lift inside the new hole -> fires nothing.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 3, x: 50.0, y: 50.0 }, bounds, &initial_holes).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 3 }, bounds, &covering_press).is_empty());
    assert!(!g.owns_touch(3));
}

#[test]
fn catcher_exclusive_zone_follows_resolved_overlay_zone() {
    use crate::el::Align;
    use crate::{ExclusiveZone, OverlayPlacement, ScreenEdge};

    let non_fullscreen = [
        None,
        Some(OverlayPlacement::Edge { edge: ScreenEdge::Top, margin: 0.0, align: Align::Start, inset: 0.0 }),
        Some(OverlayPlacement::Rect { x: 10.0, y: 20.0, width: 320.0, height: 240.0 }),
        Some(OverlayPlacement::AtPointer { offset: (4.0, 8.0) }),
    ];
    let fullscreen = Some(OverlayPlacement::FullScreen);

    for p in non_fullscreen {
        assert_eq!(catcher_exclusive_zone(ExclusiveZone::Auto.resolve(p)), 0);
        assert_eq!(catcher_exclusive_zone(ExclusiveZone::None.resolve(p)), 0);
        assert_eq!(catcher_exclusive_zone(ExclusiveZone::Reserve(0).resolve(p)), 0);
        assert_eq!(catcher_exclusive_zone(ExclusiveZone::Reserve(36).resolve(p)), 0);
        assert_eq!(catcher_exclusive_zone(ExclusiveZone::Reserve(u32::MAX).resolve(p)), 0);
        assert_eq!(catcher_exclusive_zone(ExclusiveZone::Ignore.resolve(p)), -1);
    }

    assert_eq!(catcher_exclusive_zone(ExclusiveZone::Auto.resolve(fullscreen)), -1);
    assert_eq!(catcher_exclusive_zone(ExclusiveZone::None.resolve(fullscreen)), 0);
    assert_eq!(catcher_exclusive_zone(ExclusiveZone::Reserve(44).resolve(fullscreen)), 0);
    assert_eq!(catcher_exclusive_zone(ExclusiveZone::Ignore.resolve(fullscreen)), -1);

    assert_eq!(catcher_exclusive_zone(i32::MIN), -1);
    assert_eq!(catcher_exclusive_zone(-1), -1);
    assert_eq!(catcher_exclusive_zone(0), 0);
    assert_eq!(catcher_exclusive_zone(1), 0);
    assert_eq!(catcher_exclusive_zone(i32::MAX), 0);
}

#[test]
fn grow_bands_uses_css_order_rounds_outward_and_clamps() {
    // CSS [top, right, bottom, left] order on 1000x600.
    assert_eq!(
        grow_bands([12.0, 0.0, 0.0, 0.0], (1000, 600)),
        [Some([0, 0, 1000, 12]), None, None, None]
    );
    assert_eq!(
        grow_bands([0.0, 15.0, 0.0, 0.0], (1000, 600)),
        [None, Some([985, 0, 15, 600]), None, None]
    );
    assert_eq!(
        grow_bands([0.0, 0.0, 10.0, 0.0], (1000, 600)),
        [None, None, Some([0, 590, 1000, 10]), None]
    );
    assert_eq!(
        grow_bands([0.0, 0.0, 0.0, 8.0], (1000, 600)),
        [None, None, None, Some([0, 0, 8, 600])]
    );

    // Fractional positive bands grow inward to whole points via ceil (including subnormals).
    assert_eq!(
        grow_bands([1.1, 2.3, 10.2, 0.01], (1000, 600)),
        [
            Some([0, 0, 1000, 2]),
            Some([997, 0, 3, 600]),
            Some([0, 589, 1000, 11]),
            Some([0, 0, 1, 600]),
        ]
    );
    assert_eq!(
        grow_bands([f32::MIN_POSITIVE, 0.0, 0.0, 0.0], (1000, 600)),
        [Some([0, 0, 1000, 1]), None, None, None]
    );

    // Zero, -0.0, negative, NaN, and infinities are ignored.
    assert_eq!(grow_bands([0.0, -0.0, -12.0, f32::NAN], (1000, 600)), [None; 4]);
    assert_eq!(grow_bands([f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.1], (1000, 600)), [None; 4]);

    // Bands larger than configured dimensions clamp cleanly without underflow.
    assert_eq!(
        grow_bands([900.0, f32::MAX, 600.0, 1500.0], (1000, 600)),
        [
            Some([0, 0, 1000, 600]),
            Some([0, 0, 1000, 600]),
            Some([0, 0, 1000, 600]),
            Some([0, 0, 1000, 600]),
        ]
    );

    // Zero bounds yield no bands; u32::MAX bounds clamp to i32::MAX without overflow.
    assert_eq!(grow_bands([10.0, 10.0, 10.0, 10.0], (0, 600)), [None; 4]);
    assert_eq!(grow_bands([10.0, 10.0, 10.0, 10.0], (1000, 0)), [None; 4]);
    assert_eq!(
        grow_bands([0.0, 10.0, 20.0, 0.0], (u32::MAX, u32::MAX)),
        [
            None,
            Some([i32::MAX - 10, 0, 10, i32::MAX]),
            Some([0, i32::MAX - 20, i32::MAX, 20]),
            None,
        ]
    );
}

fn assert_exact_area_complement(bounds: (u32, u32), area: AreaRef<'_>) {
    let grown = normalize_area(bounds, area);
    let rects = subtract_area(bounds, area);
    for (i, &[x, y, w, h]) in rects.iter().enumerate() {
        assert!(w > 0 && h > 0, "non-positive rect: [{x}, {y}, {w}, {h}]");
        assert!(x >= 0 && y >= 0 && x + w <= bounds.0 as i32 && y + h <= bounds.1 as i32);
        for &[ox, oy, ow, oh] in &rects[i + 1..] {
            let disjoint = x + w <= ox || ox + ow <= x || y + h <= oy || oy + oh <= y;
            assert!(disjoint, "rects overlap: [{x},{y},{w},{h}] vs [{ox},{oy},{ow},{oh}]");
        }
    }
    for py in 0..bounds.1 as i32 {
        for px in 0..bounds.0 as i32 {
            let excluded = grown.iter().any(|&[hx, hy, hw, hh]| {
                px >= hx && py >= hy && px < hx + hw && py < hy + hh
            });
            let covered_count = rects
                .iter()
                .filter(|&&[rx, ry, rw, rh]| px >= rx && py >= ry && px < rx + rw && py < ry + rh)
                .count();
            assert_eq!(
                covered_count,
                usize::from(!excluded),
                "mismatch at ({px}, {py}): excluded={excluded}, rects={rects:?}"
            );
        }
    }
}

#[test]
fn subtract_area_combines_holes_and_bands_as_exact_complement() {
    // Bottom band of 10 on 1000x600 leaves out y 590..600.
    assert_eq!(
        subtract_area((1000, 600), AreaRef { holes: &[], bands: [0.0, 0.0, 10.0, 0.0], hole_origin: (0.0, 0.0) }),
        vec![[0, 0, 1000, 590]]
    );
    // All four CSS bands shrink the catcher to one compact interior rect.
    assert_eq!(
        subtract_area((1000, 600), AreaRef { holes: &[], bands: [10.0, 20.0, 30.0, 40.0], hole_origin: (0.0, 0.0) }),
        vec![[40, 10, 940, 560]]
    );
    // Overlapping or oversized opposing bands leave an empty input region.
    assert_eq!(
        subtract_area((1000, 600), AreaRef { holes: &[], bands: [350.0, 0.0, 300.0, 0.0], hole_origin: (0.0, 0.0) }),
        Vec::<[i32; 4]>::new()
    );
    assert_eq!(
        subtract_area((1000, 600), AreaRef { holes: &[], bands: [0.0, 600.0, 0.0, 400.0], hole_origin: (0.0, 0.0) }),
        Vec::<[i32; 4]>::new()
    );
    assert_eq!(
        subtract_area((1000, 600), AreaRef { holes: &[], bands: [0.0, 0.0, 999.0, 0.0], hole_origin: (0.0, 0.0) }),
        Vec::<[i32; 4]>::new()
    );

    // Combined fractional bands, interior card hole, overlapping edge hole, and invalid inputs.
    assert_exact_area_complement(
        (40, 30),
        AreaRef {
            holes: &[[10.2, 8.7, 12.1, 9.4], [15.0, 24.0, 10.0, 8.0], [f32::NAN, 0.0, 4.0, 4.0]],
            bands: [1.2, 2.5, 3.1, 0.5], hole_origin: (0.0, 0.0),
        },
    );
    assert_exact_area_complement(
        (24, 18),
        AreaRef {
            holes: &[[2.0, 2.0, 8.0, 6.0]],
            bands: [-2.0, f32::INFINITY, 4.0, f32::NAN], hole_origin: (0.0, 0.0),
        },
    );
}

#[test]
fn lifecycle_recomputes_bands_on_update_and_resize() {
    let mut s = LifecycleState::default();
    let initial = AreaRef { holes: &[], bands: [0.0, 0.0, 10.0, 0.0], hole_origin: (0.0, 0.0) };

    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(1),
            area: Some(initial),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Create { output: 1 }]
    );
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Configure { width: 1000, height: 600, area: initial })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![LifecycleEffect::Map { width: 1000, height: 600, input_rects: vec![[0, 0, 1000, 590]] }]
    );

    // Non-positive / NaN additions produce the same region -> no redundant commit.
    let same_effective = AreaRef { holes: &[], bands: [-1.0, f32::NAN, 10.0, 0.0], hole_origin: (0.0, 0.0) };
    assert!(step_lifecycle(&mut s, LifecycleEvent::Sync {
        overlay_ready: true,
        output: Some(1),
        area: Some(same_effective),
        protocols_available: true,
    }).is_empty());

    // Changing only bands (no holes) emits UpdateRegion.
    let updated = AreaRef { holes: &[], bands: [0.0, 4.2, 10.0, 0.0], hole_origin: (0.0, 0.0) };
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(1),
            area: Some(updated),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::UpdateRegion { input_rects: vec![[0, 0, 995, 590]] }]
    );

    // Clear-area resize (another panel grew) shifts right and bottom bands automatically.
    assert_eq!(
        step_lifecycle(&mut s, LifecycleEvent::Configure { width: 960, height: 550, area: updated })
            .into_iter()
            .collect::<Vec<_>>(),
        vec![LifecycleEffect::Resize { width: 960, height: 550, input_rects: vec![[0, 0, 955, 540]] }]
    );
}

#[test]
fn gesture_filters_and_invalidates_against_bands_and_resize() {
    let bounds = (1000, 600);
    let area = AreaRef { holes: &[], bands: [0.0, 20.0, 10.0, 15.0], hole_origin: (0.0, 0.0) };
    let exclusions = normalize_area(bounds, area);
    let mut g = GestureState::default();

    // Press inside bottom band (y = 595 in 590..600) does not fire.
    assert!(step_gesture(&mut g, GestureEvent::PointerEnter { x: 200.0, y: 595.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &exclusions).is_empty());

    // Drag starting outside and ending inside bottom band (y = 590) does not fire.
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 200.0, y: 500.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 200.0, y: 590.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &exclusions).is_empty());

    // Touch tap inside right band (x = 980 in 980..1000) does not fire; drag into left band cancels.
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 1, x: 980.0, y: 300.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 1 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchDown { id: 2, x: 200.0, y: 300.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchMotion { id: 2, x: 10.0, y: 300.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::TouchUp { id: 2 }, bounds, &exclusions).is_empty());

    // Resize shifts bottom band over an in-flight press at y = 545 -> Invalidate cancels it.
    let shrunk = (1000, 550);
    let shrunk_exclusions = normalize_area(shrunk, area);
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 200.0, y: 545.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, shrunk, &shrunk_exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, shrunk, &shrunk_exclusions).is_empty());

    // In-flight press far from updated band stays armed and fires on release.
    let deeper_bottom = normalize_area(bounds, AreaRef { holes: &[], bands: [0.0, 20.0, 30.0, 15.0], hole_origin: (0.0, 0.0) });
    assert!(step_gesture(&mut g, GestureEvent::PointerMotion { x: 200.0, y: 100.0 }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: true }, bounds, &exclusions).is_empty());
    assert!(step_gesture(&mut g, GestureEvent::Invalidate, bounds, &deeper_bottom).is_empty());
    assert_eq!(
        step_gesture(&mut g, GestureEvent::PointerButton { button: PointerButton::Primary, pressed: false }, bounds, &deeper_bottom)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![GestureEffect::Press(PointerButton::Primary)]
    );
}

#[test]
fn catcher_layer_override_pins_layer_and_ignores_live_updates() {
    use crate::WaylandLayer;
    let all = [
        WaylandLayer::Background,
        WaylandLayer::Bottom,
        WaylandLayer::Top,
        WaylandLayer::Overlay,
    ];
    assert!(catcher_follows_overlay_layer(None));
    for overlay in all {
        assert_eq!(catcher_layer(overlay, None), overlay);
        for pinned in all {
            assert!(!catcher_follows_overlay_layer(Some(pinned)));
            assert_eq!(catcher_layer(overlay, Some(pinned)), pinned);
        }
    }
}

#[test]
fn target_outputs_resolves_single_and_all_connected_outputs_sorted_unique() {
    assert_eq!(target_outputs(false, None, &[3, 4]), Vec::<u32>::new());
    assert_eq!(target_outputs(false, Some(3), &[3, 4, 5]), vec![3]);
    assert_eq!(target_outputs(false, Some(7), &[]), vec![7]);

    assert_eq!(target_outputs(true, Some(3), &[]), Vec::<u32>::new());
    assert_eq!(target_outputs(true, Some(3), &[9, 3, 5, 3, 9]), vec![3, 5, 9]);
    // Unknown overlay output still covers every connected output in all-outputs mode.
    assert_eq!(target_outputs(true, None, &[4, 2]), vec![2, 4]);
    // Hot-plug adds the new global; removal drops only the unplugged global.
    assert_eq!(target_outputs(true, Some(2), &[2, 4, 8]), vec![2, 4, 8]);
    assert_eq!(target_outputs(true, Some(2), &[2, 8]), vec![2, 8]);
}

#[test]
fn area_for_output_applies_holes_only_on_overlay_output_and_bands_everywhere() {
    let holes = [[400.0, 200.0, 300.0, 200.0]];
    let bands = [0.0, 0.0, 10.0, 0.0];
    let full = AreaRef { holes: &holes, bands, hole_origin: (0.0, 0.0) };

    assert_eq!(area_for_output(full, 3, Some(3)), full);
    assert_eq!(area_for_output(full, 4, Some(3)), AreaRef { holes: &[], bands, hole_origin: (0.0, 0.0) });
    assert_eq!(area_for_output(full, 3, None), AreaRef { holes: &[], bands, hole_origin: (0.0, 0.0) });

    // On a secondary output (4), coordinates inside the overlay's hole still trigger OutsidePress
    // while coordinates inside the bottom edge band stay click-through.
    let other_bounds = (2560, 1440);
    let other_area = area_for_output(full, 4, Some(3));
    assert_eq!(subtract_area(other_bounds, other_area), vec![[0, 0, 2560, 1430]]);
    let other_grown = normalize_area(other_bounds, other_area);
    assert!(point_outside_holes(other_bounds, &other_grown, 450.0, 250.0));
    assert!(!point_outside_holes(other_bounds, &other_grown, 450.0, 1435.0));

    // Moving the overlay from output 3 to output 4 updates both mapped catchers in place via
    // UpdateRegion (output 3 drops holes while keeping bands; output 4 adds holes + bands).
    let mut s3 = LifecycleState::Inactive;
    let mut s4 = LifecycleState::Inactive;
    assert_eq!(
        step_lifecycle(&mut s3, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(3),
            area: Some(area_for_output(full, 3, Some(3))),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Create { output: 3 }],
    );
    assert_eq!(
        step_lifecycle(&mut s4, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(4),
            area: Some(area_for_output(full, 4, Some(3))),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Create { output: 4 }],
    );
    assert_eq!(
        step_lifecycle(&mut s3, LifecycleEvent::Configure {
            width: 1000,
            height: 600,
            area: area_for_output(full, 3, Some(3)),
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Map {
            width: 1000,
            height: 600,
            input_rects: subtract_area((1000, 600), full),
        }],
    );
    assert_eq!(
        step_lifecycle(&mut s4, LifecycleEvent::Configure {
            width: 1000,
            height: 600,
            area: area_for_output(full, 4, Some(3)),
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::Map {
            width: 1000,
            height: 600,
            input_rects: vec![[0, 0, 1000, 590]],
        }],
    );
    // Hole-only edit leaves secondary output 4 untouched (no commit / region update).
    let moved_holes = [[100.0, 100.0, 200.0, 100.0]];
    let hole_edit = AreaRef { holes: &moved_holes, bands, hole_origin: (0.0, 0.0) };
    assert!(step_lifecycle(&mut s4, LifecycleEvent::Sync {
        overlay_ready: true,
        output: Some(4),
        area: Some(area_for_output(hole_edit, 4, Some(3))),
        protocols_available: true,
    }).is_empty());

    // Overlay moves to output 4: output 3 strips holes (keeps bottom band), output 4 gains holes.
    assert_eq!(
        step_lifecycle(&mut s3, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(3),
            area: Some(area_for_output(hole_edit, 3, Some(4))),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::UpdateRegion { input_rects: vec![[0, 0, 1000, 590]] }],
    );
    assert_eq!(
        step_lifecycle(&mut s4, LifecycleEvent::Sync {
            overlay_ready: true,
            output: Some(4),
            area: Some(area_for_output(hole_edit, 4, Some(4))),
            protocols_available: true,
        }).into_iter().collect::<Vec<_>>(),
        vec![LifecycleEffect::UpdateRegion {
            input_rects: subtract_area((1000, 600), hole_edit),
        }],
    );
}
