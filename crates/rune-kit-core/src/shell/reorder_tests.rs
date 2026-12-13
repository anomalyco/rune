use super::*;

#[test]
fn rows_between_the_place_and_the_target_step_aside() {
    let mut r = Reorder::new().gap(4.0);
    r.follow(1, 5, 0.0, 3.0, 45.0);
    assert_eq!(r.dragging(), None, "inside the slop it's still a press");
    r.follow(1, 5, 0.0, 100.0, 45.0);
    assert_eq!((r.dragging(), r.target()), (Some(1), Some(3)));
    let shifts: Vec<f32> = (0..5).map(|i| r.shift(i)).collect();
    assert_eq!(shifts, [0.0, 100.0, -49.0, -49.0, 0.0]);
    r.follow(1, 5, 0.0, -500.0, 45.0);
    assert_eq!(r.target(), Some(0), "clamped to the list");
    assert_eq!(r.shift(0), 49.0);
    assert_eq!(r.end(false), Some((1, 0)));
    assert_eq!(r.shift(0), 0.0);
    r.follow(2, 5, 0.0, 60.0, 45.0);
    assert_eq!(r.end(true), None, "a cancel moves nothing");
}

#[test]
fn a_press_after_a_lost_release_drags_its_own_row() {
    let mut r = Reorder::new();
    r.press(1, [0.0, 0.0]);
    r.drag(1, 5, [0.0, 100.0], 0.0, 100.0, 45.0);
    assert_eq!(r.dragging(), Some(1));
    // Row 1's release never came. Row 3 is pressed and dragged down a row.
    r.press(3, [0.0, 200.0]);
    assert_eq!(r.dragging(), None, "the stale drag let go");
    r.drag(3, 5, [0.0, 250.0], 0.0, 50.0, 45.0);
    assert_eq!(r.end(false), Some((3, 4)));
}

#[test]
fn moves_the_drag_never_hears_put_the_row_back() {
    let mut r = Reorder::new();
    r.press(1, [0.0, 0.0]);
    r.drag(1, 5, [0.0, 100.0], 0.0, 100.0, 45.0);
    assert!(!r.pointer([0.0, 100.0]), "the drag heard it");
    assert!(!r.pointer([0.0, 110.0]), "one it hasn't yet");
    assert!(r.pointer([0.0, 120.0]), "a second: the release was lost");
    assert_eq!((r.dragging(), r.shift(2), r.end(false)), (None, 0.0, None));
}

#[test]
fn nearest_and_half_row_landing_rules() {
    // Issue #1396 repro: 3 rows, 24 pt tall + 2 pt gap (26 pt pitch), dragged 39 pt down
    // (1.5 pitches, into the gap below row 1).
    let mut nearest = Reorder::new().gap(2.0);
    nearest.follow(0, 3, 0.0, 39.0, 24.0);
    assert_eq!(nearest.target(), Some(2));
    assert_eq!(nearest.end(false), Some((0, 2)));

    let mut half = Reorder::new().gap(2.0).landing(ReorderLanding::HalfRow);
    half.follow(0, 3, 0.0, 25.0, 24.0);
    assert_eq!(half.target(), Some(0), "upper half of row 1 stays at 0");
    half.follow(0, 3, 0.0, 26.0, 24.0);
    assert_eq!(half.target(), Some(1), "crossing row 1 middle lands at 1");
    half.follow(0, 3, 0.0, 39.0, 24.0);
    assert_eq!(half.target(), Some(1), "gap below row 1 stays at 1");
    half.follow(0, 3, 0.0, 51.0, 24.0);
    assert_eq!(half.target(), Some(1), "upper half of row 2 stays at 1");
    half.follow(0, 3, 0.0, 52.0, 24.0);
    assert_eq!(half.target(), Some(2), "crossing row 2 middle lands at 2");
    half.follow(0, 3, 0.0, 39.0, 24.0);
    assert_eq!(half.end(false), Some((0, 1)));

    // Dragging upward mirrors the rule toward zero.
    let mut up_nearest = Reorder::new().gap(2.0);
    up_nearest.follow(2, 3, 0.0, -39.0, 24.0);
    assert_eq!(up_nearest.end(false), Some((2, 0)));

    let mut up_half = Reorder::new().gap(2.0).landing(ReorderLanding::HalfRow);
    up_half.follow(2, 3, 0.0, -25.0, 24.0);
    assert_eq!(up_half.target(), Some(2));
    up_half.follow(2, 3, 0.0, -39.0, 24.0);
    assert_eq!(up_half.target(), Some(1));
    assert_eq!(up_half.end(false), Some((2, 1)));
}

#[test]
fn cancel_outside_x_clears_target_resets_neighbors_and_cancels_drop() {
    // Default has no horizontal cancel margin: large dx still lands.
    let mut default_r = Reorder::new().gap(2.0);
    default_r.follow(0, 3, 500.0, 39.0, 24.0);
    assert_eq!(default_r.target(), Some(2));
    assert_eq!(default_r.end(false), Some((0, 2)));

    let mut r = Reorder::new().gap(2.0).landing(ReorderLanding::HalfRow).cancel_outside_x(80.0);
    // Exact boundary (both sides) stays inside.
    r.follow(0, 3, 80.0, 39.0, 24.0);
    assert_eq!((r.dragging(), r.target()), (Some(0), Some(1)));
    assert_eq!((r.shift(0), r.shift(1), r.shift(2)), (39.0, -26.0, 0.0));
    r.follow(0, 3, -80.0, 39.0, 24.0);
    assert_eq!(r.target(), Some(1));

    // Past the margin (right and left): target is None, neighbours return to 0, dragged row keeps dy.
    r.follow(0, 3, 81.0, 39.0, 24.0);
    assert_eq!((r.dragging(), r.target(), r.offset(), r.pitch()), (Some(0), None, Some(39.0), Some(26.0)));
    assert_eq!((r.shift(0), r.shift(1), r.shift(2)), (39.0, 0.0, 0.0));

    r.follow(0, 3, -81.0, 39.0, 24.0);
    assert_eq!(r.target(), None);
    assert_eq!((r.shift(0), r.shift(1), r.shift(2)), (39.0, 0.0, 0.0));

    // Returning inside restores target and neighbour shifts.
    r.follow(0, 3, 20.0, 39.0, 24.0);
    assert_eq!(r.target(), Some(1));
    assert_eq!((r.shift(0), r.shift(1), r.shift(2)), (39.0, -26.0, 0.0));

    // Releasing outside cancels the drop and resets state.
    r.follow(0, 3, 120.0, 39.0, 24.0);
    assert_eq!(r.end(false), None);
    assert_eq!((r.dragging(), r.target(), r.offset(), r.pitch()), (None, None, None, None));
    assert_eq!((r.shift(0), r.shift(1), r.shift(2)), (0.0, 0.0, 0.0));
}

#[test]
fn offset_pitch_and_shift_getters_track_active_drag() {
    let mut r = Reorder::new().gap(2.0);
    assert_eq!((r.offset(), r.pitch(), r.shift(0)), (None, None, 0.0));

    r.press(0, [10.0, 12.0]);
    assert_eq!((r.offset(), r.pitch(), r.shift(0)), (None, None, 0.0), "pressed inside slop");

    r.drag(0, 3, [10.0, 15.0], 0.0, 3.0, 24.0);
    assert_eq!((r.offset(), r.pitch()), (None, None), "still inside slop");

    r.drag(0, 3, [10.0, 51.0], 0.0, 39.0, 24.0);
    assert_eq!((r.offset(), r.pitch()), (Some(39.0), Some(26.0)));
    assert_eq!((r.shift(0), r.shift(1), r.shift(2)), (39.0, -26.0, -26.0));

    assert_eq!(r.end(false), Some((0, 2)));
    assert_eq!((r.offset(), r.pitch(), r.shift(0)), (None, None, 0.0));
}

#[test]
fn edges_empty_single_zero_height_negative_cancel_and_huge_dy() {
    let mut empty = Reorder::new().gap(2.0);
    empty.follow(0, 0, 0.0, 30.0, 24.0);
    assert_eq!((empty.dragging(), empty.target(), empty.end(false)), (Some(0), None, None));

    let mut single = Reorder::new().gap(2.0);
    single.follow(0, 1, 0.0, 30.0, 24.0);
    assert_eq!((single.dragging(), single.target(), single.end(false)), (Some(0), Some(0), None));

    let mut zero_h = Reorder::new().gap(0.0);
    zero_h.follow(0, 3, 0.0, 10.0, 0.0);
    assert_eq!(zero_h.pitch(), Some(1.0));
    assert_eq!(zero_h.target(), Some(2));

    let mut neg_cancel = Reorder::new().cancel_outside_x(-10.0);
    neg_cancel.follow(0, 3, 0.0, 30.0, 24.0);
    assert_eq!(neg_cancel.target(), Some(1), "negative max_dx clamps to 0 so vertical drags stay valid");
    neg_cancel.follow(0, 3, 1.0, 30.0, 24.0);
    assert_eq!(neg_cancel.target(), None);

    let mut huge = Reorder::new().gap(2.0).landing(ReorderLanding::HalfRow);
    huge.follow(1, 1000, 0.0, f32::NAN, 24.0);
    assert_eq!(huge.dragging(), None, "non-finite dy is ignored");
    huge.follow(1, 1000, 0.0, 1e9, 24.0);
    assert_eq!(huge.target(), Some(999));
    huge.follow(1, 1000, 0.0, -1e9, 24.0);
    assert_eq!(huge.target(), Some(0));
}

#[test]
fn drag_threshold_customizes_slop_and_clamps_invalid_values() {
    let mut r = Reorder::new().gap(2.0).drag_threshold(6.0);
    r.follow(0, 3, 0.0, 5.5, 24.0);
    assert_eq!(r.dragging(), None, "inside custom 6 pt threshold stays pressed");
    r.follow(0, 3, 0.0, 6.0, 24.0);
    assert_eq!(r.dragging(), Some(0), "at 6 pt threshold starts dragging");
    assert_eq!(r.click_slop(), Some(6.0));

    let mut tight = Reorder::new().gap(2.0).drag_threshold(2.0);
    tight.follow(0, 3, 0.0, 2.0, 24.0);
    assert_eq!(tight.dragging(), Some(0));

    for raw in [0.0, -4.0, f32::NAN, f32::INFINITY] {
        let mut clamped = Reorder::new().gap(2.0).drag_threshold(raw);
        assert_eq!(clamped.click_slop(), Some(0.0));
        clamped.follow(0, 3, 0.0, 0.0, 24.0);
        assert_eq!(clamped.dragging(), None, "zero travel never starts dragging");
        clamped.follow(0, 3, 0.0, 0.5, 24.0);
        assert_eq!(clamped.dragging(), Some(0));
    }

    assert_eq!(Reorder::default().click_slop(), None);
}
