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
    assert_eq!((empty.dragging(), empty.target(), empty.end(false)), (None, None, None));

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
    assert_eq!(r.dragging(), None, "exact threshold equality stays pressed to match click_slop");
    r.follow(0, 3, 0.0, 6.5, 24.0);
    assert_eq!(r.dragging(), Some(0), "strictly past 6 pt threshold starts dragging");
    assert_eq!(r.click_slop(), Some(6.0));

    let mut tight = Reorder::new().gap(2.0).drag_threshold(2.0);
    tight.follow(0, 3, 0.0, 2.0, 24.0);
    assert_eq!(tight.dragging(), None, "exact threshold equality stays pressed");
    tight.follow(0, 3, 0.0, 2.5, 24.0);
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

#[test]
fn sidebar_row_at_exact_drag_threshold_selects_without_arming_reorder() {
    struct App {
        reorder: Reorder,
        selected: usize,
        drops: Vec<(usize, usize)>,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> rune::El {
        let k = crate::Kit::neutral(true);
        let row0 = crate::shell::SidebarRow::new("Alpha")
            .on_select(|s: &mut App, _| s.selected += 1)
            .reorder(&s.reorder, 0, 2, |s: &mut App| &mut s.reorder, |s: &mut App, from, to| s.drops.push((from, to)))
            .build(&k)
            .key("row-0");
        let row1 = crate::shell::SidebarRow::new("Beta")
            .reorder(&s.reorder, 1, 2, |s: &mut App| &mut s.reorder, |s: &mut App, from, to| s.drops.push((from, to)))
            .build(&k)
            .key("row-1");
        rune::col().size(220.0, 100.0).gap(2.0).child(row0).child(row1)
    }

    let mut rt = rune::Runtime::new(
        App { reorder: Reorder::new().gap(2.0).drag_threshold(6.0), selected: 0, drops: Vec::new() },
        view,
        (220.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let r0 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("row-0")).expect("row-0").rect;
    let (x, y) = (r0[0] + r0[2] / 2.0, r0[1] + r0[3] / 2.0);

    // Exact threshold (6.0 pt): stays within click_slop so on_select fires and reorder never arms.
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 6.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorder.dragging(), None, "exact threshold must not arm reorder");
    rt.pointer_up(x, y + 6.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, 1, "exact threshold release must still fire on_select");

    // Strictly past threshold (6.5 pt): reorder arms and click is suppressed.
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 6.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorder.dragging(), Some(0), "past threshold must arm reorder");
    rt.pointer_move(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected, 1, "past threshold drag must not fire on_select");
}

#[test]
fn mid_drag_list_shrink_past_dragged_index_clears_target_and_never_emits_oob_drop() {
    let mut r = Reorder::new().gap(2.0);
    r.follow(4, 5, 0.0, -52.0, 24.0);
    assert_eq!((r.dragging(), r.target()), (Some(4), Some(2)));
    assert_eq!((r.shift(2), r.shift(3)), (26.0, 26.0));

    // List shrinks past the dragged index (4 >= 2): target clears, neighbours reset, release cancels.
    r.follow(1, 2, 0.0, -52.0, 24.0);
    assert_eq!((r.dragging(), r.target()), (Some(4), None));
    assert_eq!((r.shift(0), r.shift(1), r.shift(2), r.shift(3)), (0.0, 0.0, 0.0, 0.0));
    assert_eq!(r.end(false), None);
    assert_eq!((r.held(), r.dragging(), r.target(), r.shift(4)), (false, None, None, 0.0));

    // Exact boundary (from == count) also clears target and cancels release.
    r.follow(3, 4, 0.0, -52.0, 24.0);
    assert_eq!(r.target(), Some(1));
    r.follow(3, 3, 0.0, -52.0, 24.0);
    assert_eq!((r.target(), r.end(false)), (None, None));

    // Pressed row shrinks out of bounds before entering Dragging (both inside and past slop).
    let mut pressed_in_slop = Reorder::new().gap(2.0);
    pressed_in_slop.press(4, [0.0, 100.0]);
    pressed_in_slop.drag(1, 2, [0.0, 102.0], 0.0, 2.0, 24.0);
    assert_eq!((pressed_in_slop.held(), pressed_in_slop.dragging(), pressed_in_slop.target()), (false, None, None));

    let mut pressed = Reorder::new().gap(2.0);
    pressed.press(4, [0.0, 100.0]);
    pressed.drag(1, 2, [0.0, 60.0], 0.0, -40.0, 24.0);
    assert_eq!((pressed.held(), pressed.dragging(), pressed.target(), pressed.end(false)), (false, None, None, None));

    // Idle follow with index >= count never enters Dragging.
    let mut idle = Reorder::new().gap(2.0);
    idle.follow(2, 2, 0.0, -40.0, 24.0);
    assert_eq!((idle.held(), idle.dragging(), idle.target(), idle.end(false)), (false, None, None, None));

    // Partial shrink that keeps from < count clamps target to the new last index.
    let mut partial = Reorder::new().gap(2.0);
    partial.follow(1, 5, 0.0, 78.0, 24.0);
    assert_eq!(partial.target(), Some(4));
    partial.follow(1, 3, 0.0, 78.0, 24.0);
    assert_eq!(partial.target(), Some(2));
    assert_eq!(partial.end(false), Some((1, 2)));
}

#[test]
fn non_finite_move_after_shrink_validates_bounds_without_poisoning_offset() {
    for bad_dy in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        // Active drag shrunk past `from` (4 >= 2): clears target and neighbours, preserves offset.
        let mut r = Reorder::new().gap(2.0);
        r.follow(4, 5, 0.0, -52.0, 24.0);
        assert_eq!((r.dragging(), r.target(), r.last_count()), (Some(4), Some(2), Some(5)));
        r.follow(1, 2, 0.0, bad_dy, 24.0);
        assert_eq!((r.dragging(), r.target(), r.offset(), r.last_count()), (Some(4), None, Some(-52.0), Some(2)));
        assert_eq!((r.shift(0), r.shift(1), r.shift(2)), (0.0, 0.0, 0.0));
        assert_eq!(r.end(false), None);
        assert_eq!((r.held(), r.dragging(), r.target(), r.last_count()), (false, None, None, None));

        // Exact boundary (`from == count`) and empty list (`count == 0`).
        r.follow(3, 4, 0.0, -52.0, 24.0);
        r.follow(3, 3, 0.0, bad_dy, 24.0);
        assert_eq!((r.dragging(), r.target(), r.offset(), r.end(false)), (Some(3), None, Some(-52.0), None));

        r.follow(0, 3, 0.0, 52.0, 24.0);
        r.follow(0, 0, 0.0, bad_dy, 24.0);
        assert_eq!((r.dragging(), r.target(), r.offset(), r.end(false)), (Some(0), None, Some(52.0), None));

        // Partial shrink (`from < count`, `to >= count`): clamps target to `count - 1`.
        let mut partial = Reorder::new().gap(2.0);
        partial.follow(1, 5, 0.0, 78.0, 24.0);
        assert_eq!(partial.target(), Some(4));
        partial.follow(1, 3, 0.0, bad_dy, 24.0);
        assert_eq!(
            (partial.dragging(), partial.target(), partial.offset(), partial.last_count()),
            (Some(1), Some(2), Some(78.0), Some(3)),
        );
        assert_eq!(partial.end(false), Some((1, 2)));

        // Pressed row shrunk out of bounds releases; in-bounds stays pressed.
        let mut pressed = Reorder::new().gap(2.0);
        pressed.press(4, [0.0, 100.0]);
        pressed.follow(1, 2, 0.0, bad_dy, 24.0);
        assert_eq!((pressed.held(), pressed.dragging(), pressed.target(), pressed.end(false)), (false, None, None, None));

        let mut pressed_ok = Reorder::new().gap(2.0);
        pressed_ok.press(1, [0.0, 100.0]);
        pressed_ok.follow(1, 2, 0.0, bad_dy, 24.0);
        assert_eq!((pressed_ok.held(), pressed_ok.dragging(), pressed_ok.target()), (true, None, None));

        // Idle out-of-bounds follow stays released.
        let mut idle = Reorder::new().gap(2.0);
        idle.follow(2, 2, 0.0, bad_dy, 24.0);
        assert_eq!((idle.held(), idle.dragging(), idle.target(), idle.end(false)), (false, None, None, None));
    }
}

#[test]
fn non_finite_gap_cancel_margin_height_and_dx_stay_finite_and_bounded() {
    // 1. Non-finite gap is ignored; negative finite gap clamps to 0.0.
    let g = Reorder::new().gap(6.0).gap(f32::NAN).gap(f32::INFINITY).gap(f32::NEG_INFINITY);
    assert_eq!(g.gap, 6.0);
    assert_eq!(g.gap(-4.0).gap, 0.0);

    // 2. cancel_outside_x ignores NaN and -Inf, clears to None on +Inf, and clamps finite >= 0.0.
    let c = Reorder::new().cancel_outside_x(40.0).cancel_outside_x(f32::NAN).cancel_outside_x(f32::NEG_INFINITY);
    assert_eq!(c.cancel_x, Some(40.0));
    let cleared = c.cancel_outside_x(f32::INFINITY);
    assert_eq!(cleared.cancel_x, None);
    assert_eq!(cleared.cancel_outside_x(f32::NAN).cancel_x, None);
    assert_eq!(cleared.cancel_outside_x(f32::NEG_INFINITY).cancel_x, None);
    assert_eq!(cleared.cancel_outside_x(-5.0).cancel_x, Some(0.0));

    // 3. Non-finite / negative row height and f32-overflowing h + gap stay finite in [1.0, f32::MAX].
    let mut bad_h = Reorder::new().gap(4.0);
    bad_h.follow(0, 3, 0.0, 20.0, f32::NAN);
    assert_eq!(bad_h.pitch(), Some(4.0));
    let mut neg_h = Reorder::new().gap(4.0);
    neg_h.follow(0, 3, 0.0, 20.0, -10.0);
    assert_eq!(neg_h.pitch(), Some(4.0));
    let mut inf_h = Reorder::new().gap(0.0);
    inf_h.follow(0, 3, 0.0, 20.0, f32::INFINITY);
    assert_eq!(inf_h.pitch(), Some(1.0));
    let mut overflow = Reorder::new().gap(f32::MAX);
    overflow.follow(0, 3, 0.0, 20.0, f32::MAX);
    assert_eq!(overflow.pitch(), Some(f32::MAX));

    // 4. Non-finite dx counts as outside only when a horizontal cancel margin is configured.
    for bad_dx in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut bounded = Reorder::new().gap(2.0).cancel_outside_x(80.0);
        bounded.follow(0, 3, 0.0, 39.0, 24.0);
        assert_eq!(bounded.target(), Some(2));
        bounded.follow(0, 3, bad_dx, 39.0, 24.0);
        assert_eq!(bounded.target(), None, "bad_dx={bad_dx} must cancel when cancel_outside_x is set");
        assert_eq!(bounded.end(false), None);

        let mut unbounded = Reorder::new().gap(2.0);
        unbounded.follow(0, 3, bad_dx, 39.0, 24.0);
        assert_eq!(unbounded.target(), Some(2), "bad_dx={bad_dx} must stay inside without cancel_outside_x");
    }

    // 5. Horizontal cancellation (including non-finite dx) clears a stale target even when dy is non-finite.
    for bad_dx in [f32::NAN, f32::INFINITY, 200.0] {
        let mut bounded = Reorder::new().gap(2.0).cancel_outside_x(80.0);
        bounded.follow(0, 3, 0.0, 39.0, 24.0);
        assert_eq!(bounded.target(), Some(2));
        bounded.follow(0, 3, bad_dx, f32::NAN, 24.0);
        assert_eq!((bounded.dragging(), bounded.target(), bounded.offset()), (Some(0), None, Some(39.0)));
        assert_eq!(bounded.shift(1), 0.0);
        assert_eq!(bounded.end(false), None);
    }
    let mut unbounded = Reorder::new().gap(2.0);
    unbounded.follow(0, 3, 0.0, 39.0, 24.0);
    unbounded.follow(0, 3, f32::NAN, f32::NAN, 24.0);
    assert_eq!((unbounded.target(), unbounded.offset()), (Some(2), Some(39.0)));
}
