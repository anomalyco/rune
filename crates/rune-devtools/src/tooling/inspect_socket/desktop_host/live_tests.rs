use super::live::window_foreground_result;

#[test]
fn window_foreground_result_reports_observed_state_separately_from_background_lock() {
    let denied = window_foreground_result("main", 7, false);
    assert_eq!(denied["window"], "main");
    assert_eq!(denied["frame"], 7);
    assert_eq!(denied["foreground"], false);
    assert_eq!(denied["backgroundLocked"], false);

    let granted = window_foreground_result("secondary", 12, true);
    assert_eq!(granted["window"], "secondary");
    assert_eq!(granted["frame"], 12);
    assert_eq!(granted["foreground"], true);
    assert_eq!(granted["backgroundLocked"], false);
}
