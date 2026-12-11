//! When a window that opened without its accessibility adapter makes it.

use crate::window::surface::native::A11yStart;

#[test]
fn after_first_frame_is_owed_only_once_the_frame_is_up_then_made() {
    let waiting = A11yStart::AfterFirstFrame;
    assert!(!waiting.owed(false), "not owed before the first frame");
    assert!(waiting.owed(true), "owed after the first frame");
    assert_eq!(waiting.made(), A11yStart::Made);
    assert!(!waiting.made().owed(true), "made once, never owed again");
    assert_eq!(A11yStart::default(), A11yStart::Made);
}

#[test]
fn made_starts_owed_to_nobody() {
    assert!(!A11yStart::Made.owed(true));
    assert_eq!(A11yStart::Made.made(), A11yStart::Made);
}
