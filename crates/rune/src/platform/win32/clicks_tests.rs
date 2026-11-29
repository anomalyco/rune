use super::*;

#[test]
fn matching_clicks_come_out_in_order() {
    let mut clicks = VecDeque::from([(true, (1.0, 2.0)), (false, (3.0, 4.0))]);
    assert_eq!(take_click(&mut clicks, true), Some((1.0, 2.0)));
    assert_eq!(take_click(&mut clicks, false), Some((3.0, 4.0)));
    assert!(clicks.is_empty());
    assert_eq!(take_click(&mut clicks, true), None);
    assert_eq!(take_click(&mut clicks, false), None);
}

#[test]
fn a_mismatched_dispatch_keeps_the_queued_click() {
    let mut clicks = VecDeque::from([(true, (1.0, 2.0)), (false, (3.0, 4.0))]);
    assert_eq!(take_click(&mut clicks, false), None);
    assert_eq!(clicks, VecDeque::from([(true, (1.0, 2.0)), (false, (3.0, 4.0))]));
    assert_eq!(take_click(&mut clicks, true), Some((1.0, 2.0)));
    assert_eq!(take_click(&mut clicks, true), None);
    assert_eq!(clicks, VecDeque::from([(false, (3.0, 4.0))]));
    assert_eq!(take_click(&mut clicks, false), Some((3.0, 4.0)));
    assert!(clicks.is_empty());
}
