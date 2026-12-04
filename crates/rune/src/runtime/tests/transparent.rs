//! Tests for `Runtime::set_transparent` and `Runtime::transparent`.
use crate::{Color, Env, Runtime, el};

#[test]
fn set_transparent_toggles_clear_color_dirty_state_and_backdrop_dark() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| el().w_full().h_full().fill(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 }),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.transparent(), "runtime defaults to opaque");
    rt.frame(0.0);
    assert!(!rt.core().commit.dirty);
    let opaque_clear = rt.clear_color();
    assert_eq!(opaque_clear[3], 1.0, "opaque runtime clears with alpha 1.0");
    assert_eq!(rt.core().backdrop_dark(), Some(true));

    // Redundant set_transparent(false) must not mark the runtime dirty.
    rt.set_transparent(false);
    assert!(!rt.transparent());
    assert!(!rt.core().commit.dirty);

    // Enabling transparency flips getter, marks dirty, and clears to transparent black.
    rt.set_transparent(true);
    assert!(rt.transparent());
    assert!(rt.core().commit.dirty);
    assert_eq!(rt.clear_color(), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(rt.core().backdrop_dark(), None);

    rt.frame(0.0);
    assert!(!rt.core().commit.dirty);
    // Redundant set_transparent(true) must not mark dirty again.
    rt.set_transparent(true);
    assert!(!rt.core().commit.dirty);

    // Disabling transparency restores opaque clear_color and marks dirty.
    rt.set_transparent(false);
    assert!(!rt.transparent());
    assert!(rt.core().commit.dirty);
    assert_eq!(rt.clear_color(), opaque_clear);
    assert_eq!(rt.core().backdrop_dark(), Some(true));
}

#[test]
fn set_transparent_respects_opaque_backdrop_fallback() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| el().w_full().h_full(),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.set_transparent(true);
    assert_eq!(rt.clear_color(), [0.0, 0.0, 0.0, 0.0]);

    // When the host activates opaque backdrop fallback, clear_color stays opaque even while transparent.
    rt.core_mut().host.backdrop_opaque_fallback = true;
    assert!(rt.transparent());
    assert_eq!(rt.clear_color()[3], 1.0);
}