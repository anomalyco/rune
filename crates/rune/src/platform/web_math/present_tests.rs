use super::*;
use crate::platform::web_math::should_record_presented;

#[test]
fn web_frame_touch_preserves_full_priority_over_scroll() {
    let mut touch = WebFrameTouch::default();
    assert!(touch.is_untouched());
    assert!(!touch.is_scroll_only());

    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
    assert!(touch.is_scroll_only());
    assert!(!touch.is_untouched());

    // Full always wins over ScrollOnly and cannot be downgraded back via mark_scroll or mark_wheel.
    touch.mark_full();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::Full);

    assert_eq!(touch.take(), WebFrameTouch::Full);
    assert!(touch.is_untouched());

    // mark_wheel aliases mark_scroll cleanly.
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
    assert!(should_record_presented(true, false, false, false));
}
