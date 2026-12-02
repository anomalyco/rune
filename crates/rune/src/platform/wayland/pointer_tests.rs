use super::*;

#[test]
fn pointer_enter_and_motion_track_output_and_clear_stale_coords_on_output_switch() {
    let mut tracker = Tracker::default();
    assert_eq!(tracker.last_pointer(), None);

    // Enter without motion records output with no coordinates yet.
    tracker.record_pointer_enter(10);
    assert_eq!(tracker.last_pointer(), Some(PointerSnapshot { output_id: 10, position: None }));
    assert_eq!(tracker.pointer_position_for(Some(10)), None);

    // Motion records coordinates on output 10.
    tracker.record_pointer_motion(10, (320.5, 180.25));
    assert_eq!(tracker.pointer_position_for(Some(10)), Some((320.5, 180.25)));
    assert_eq!(tracker.pointer_position_for(Some(20)), None, "coordinates on output 10 never apply to output 20");
    assert_eq!(tracker.pointer_position_for(None), Some((320.5, 180.25)));

    // Re-entering the same output preserves last known coordinates until the next motion.
    tracker.record_pointer_enter(10);
    assert_eq!(tracker.pointer_position_for(Some(10)), Some((320.5, 180.25)));

    // Entering a different output drops stale coordinates from output 10.
    tracker.record_pointer_enter(20);
    assert_eq!(tracker.last_pointer(), Some(PointerSnapshot { output_id: 20, position: None }));
    assert_eq!(tracker.pointer_position_for(Some(20)), None);

    // Non-finite motion records the output without storing NaN/infinity coordinates.
    tracker.record_pointer_motion(30, (f32::NAN, 12.0));
    assert_eq!(tracker.last_pointer(), Some(PointerSnapshot { output_id: 30, position: None }));
}

#[test]
fn fallback_order_is_tracked_pointer_then_focused_window_then_primary_then_first() {
    let mut tracker = Tracker::default();
    let outputs = [10, 20, 30];

    // Nothing tracked: primary wins, else first output.
    assert_eq!(tracker.resolve_output(&outputs, Some(30)), Some(30));
    assert_eq!(tracker.choose_output_index(&outputs, Some(2)), Some(2));
    assert_eq!(tracker.resolve_output(&outputs, None), None);
    assert_eq!(tracker.choose_output_index(&outputs, None), Some(0));
    assert_eq!(tracker.choose_output_index(&[], None), None);

    // Focused window on output 20 wins over primary (30) when pointer has never entered Rune.
    tracker.record_focus(FocusOwner(1), true, Some(20));
    assert_eq!(tracker.resolve_output(&outputs, Some(30)), Some(20));
    assert_eq!(tracker.choose_output_index(&outputs, Some(2)), Some(1));

    // Pointer observed on output 10 wins over focused window (20) and primary (30).
    tracker.record_pointer_motion(10, (100.0, 50.0));
    assert_eq!(tracker.resolve_output(&outputs, Some(30)), Some(10));
    assert_eq!(tracker.choose_output_index(&outputs, Some(2)), Some(0));

    // Unplugging output 10 (stale pointer output) falls back to focused window output 20.
    let after_unplug_10 = [20, 30];
    assert_eq!(tracker.resolve_output(&after_unplug_10, Some(30)), Some(20));
    assert_eq!(tracker.choose_output_index(&after_unplug_10, Some(1)), Some(0));

    // Unplugging both pointer output 10 and focused window output 20 falls back to primary 30.
    let only_30 = [30];
    assert_eq!(tracker.resolve_output(&only_30, Some(30)), Some(30));
    assert_eq!(tracker.choose_output_index(&only_30, Some(0)), Some(0));

    // Disconnected primary also degrades gracefully to None / first connected output.
    assert_eq!(tracker.resolve_output(&[40], Some(30)), None);
    assert_eq!(tracker.choose_output_index(&[40], None), Some(0));
}

#[test]
fn multi_window_focus_ownership_and_monitor_moves_do_not_clobber_active_window() {
    let mut tracker = Tracker::default();
    let win_a = FocusOwner(101);
    let win_b = FocusOwner(202);

    tracker.record_focus(win_a, true, Some(5));
    assert_eq!(tracker.focused_output(), Some(5));

    // Window B gains focus on output 7; delayed blur from Window A must not clear Window B.
    tracker.record_focus(win_b, true, Some(7));
    tracker.record_focus(win_a, false, None);
    assert_eq!(tracker.focused_output(), Some(7));

    // Window A moving does not alter Window B's tracked output; Window B moving does.
    tracker.update_focused_output(win_a, Some(9));
    assert_eq!(tracker.focused_output(), Some(7));
    tracker.update_focused_output(win_b, Some(11));
    assert_eq!(tracker.focused_output(), Some(11));

    // Closing or blurring Window B clears focus cleanly.
    tracker.clear_focus(win_b);
    assert_eq!(tracker.focused_output(), None);
}

#[test]
fn global_store_isolates_displays_and_resolves_multi_monitor_outputs() {
    let display_a = 0xDEAD_BEEF_0001usize;
    let display_b = 0xDEAD_BEEF_0002usize;
    clear_display_for_test(display_a);
    clear_display_for_test(display_b);

    record_pointer_motion(display_a, 7, (640.0, 360.0));
    record_focus(display_b, FocusOwner(1), true, Some(9));

    assert_eq!(resolve_under_pointer_output(Some(display_a), &[5, 7, 9], Some(5)), Some(7));
    assert_eq!(choose_under_pointer_index(Some(display_a), &[5, 7, 9], Some(0)), Some(1));
    assert_eq!(pointer_position_for_output(Some(display_a), Some(7)), Some((640.0, 360.0)));
    assert_eq!(pointer_position_for_output(Some(display_a), Some(9)), None);

    assert_eq!(resolve_under_pointer_output(Some(display_b), &[5, 7, 9], Some(5)), Some(9));
    assert_eq!(choose_under_pointer_index(Some(display_b), &[5, 7, 9], Some(0)), Some(2));
    assert_eq!(pointer_position_for_output(Some(display_b), Some(9)), None);

    // Unknown display falls back to primary / first output cleanly.
    assert_eq!(resolve_under_pointer_output(None, &[5, 7], Some(7)), Some(7));
    assert_eq!(choose_under_pointer_index(None, &[5, 7], Some(1)), Some(1));
    assert_eq!(choose_under_pointer_index(None, &[5, 7], None), Some(0));

    clear_display_for_test(display_a);
    clear_display_for_test(display_b);
}
