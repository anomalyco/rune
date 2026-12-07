use super::*;

#[test]
fn presses_on_one_element_close_in_time_and_place_count_up() {
    let mut run = PressRun::default();
    assert_eq!(run.press("a", 0.0, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press("a", 0.3, (12.0, 9.0), 0.5), 2);
    assert_eq!(run.press("a", 0.6, (13.0, 9.0), 0.5), 3, "the interval runs from the last press, not the first");
}

#[test]
fn another_element_a_late_press_or_a_far_one_starts_again() {
    let mut run = PressRun::default();
    run.press("a", 0.0, (10.0, 10.0), 0.5);
    assert_eq!(run.press("b", 0.1, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press("b", 0.7, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press("b", 0.8, (10.0 + CLICK_SLOP + 1.0, 10.0), 0.5), 1);
}

#[test]
fn clearing_or_moving_away_ends_the_run() {
    let mut run = PressRun::default();
    run.press("a", 0.0, (0.0, 0.0), 0.5);
    run.keep_on(Some("a"));
    assert_eq!(run.press("a", 0.1, (0.0, 0.0), 0.5), 2);
    run.keep_on(Some("b"));
    assert_eq!(run.press("a", 0.2, (0.0, 0.0), 0.5), 1);
    run.clear();
    assert_eq!(run.press("a", 0.3, (0.0, 0.0), 0.5), 1);
}

#[test]
fn press_button_counts_per_button_and_resets_when_switching_buttons() {
    use crate::PointerButton;

    let mut run = PressRun::default();
    for button in [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
    ] {
        run.clear();
        assert_eq!(run.press_button("canvas", button, 0.0, (10.0, 10.0), 0.5), 1, "{button:?}");
        assert_eq!(run.press_button("canvas", button, 0.2, (12.0, 11.0), 0.5), 2, "{button:?}");
        assert_eq!(run.press_button("canvas", button, 0.4, (14.0, 12.0), 0.5), 3, "{button:?}");
    }

    run.clear();
    assert_eq!(run.press_button("canvas", PointerButton::Primary, 0.0, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Secondary, 0.1, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Primary, 0.2, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Middle, 0.3, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Middle, 0.4, (10.0, 10.0), 0.5), 2);
    assert_eq!(run.press_button("canvas", PointerButton::Secondary, 0.45, (10.0, 10.0), 0.5), 1);
    assert_eq!(run.press_button("canvas", PointerButton::Secondary, 0.5, (10.0, 10.0), 0.5), 2);
    assert_eq!(run.press_button("canvas", PointerButton::Middle, 0.55, (10.0, 10.0), 0.5), 1);
}

#[test]
fn press_button_resets_on_element_time_and_distance_expiry() {
    use crate::PointerButton;

    let mut run = PressRun::default();
    for button in [PointerButton::Secondary, PointerButton::Middle] {
        run.clear();
        assert_eq!(run.press_button("a", button, 0.0, (10.0, 10.0), 0.3), 1);
        assert_eq!(run.press_button("b", button, 0.1, (10.0, 10.0), 0.3), 1);
        assert_eq!(run.press_button("b", button, 0.45, (10.0, 10.0), 0.3), 1);
        assert_eq!(run.press_button("b", button, 0.55, (10.0 + CLICK_SLOP, 10.0), 0.3), 2);
        assert_eq!(run.press_button("b", button, 0.65, (10.0 + 2.0 * CLICK_SLOP + 0.5, 10.0), 0.3), 1);
    }
}
