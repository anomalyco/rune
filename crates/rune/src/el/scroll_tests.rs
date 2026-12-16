use crate::el::{KeyboardDismissMode, col};

use super::ScrollSpec;

#[test]
fn scroll_spec_default_and_stick_bottom() {
    const STICK: ScrollSpec = ScrollSpec::stick_bottom();
    assert_eq!(ScrollSpec::default(), ScrollSpec { stick_bottom: false });
    assert!(!ScrollSpec::default().stick_bottom);
    assert_eq!(STICK, ScrollSpec { stick_bottom: true });
    assert!(ScrollSpec::stick_bottom().stick_bottom);
}

#[test]
fn scroll_anchor_and_no_scroll_anchor_override_each_other() {
    use super::ScrollEdges;

    let plain = crate::el();
    assert_eq!(plain.cold.scroll_edges.anchor, 0);
    assert!(!plain.cold.scroll_edges.viewport_anchor());
    assert!(!plain.cold.scroll_edges.anchor_off_top());
    assert!(!plain.cold.scroll_edges.no_anchor);

    let anchored = crate::el().scroll_anchor();
    assert!(anchored.cold.scroll_edges.viewport_anchor());
    assert!(!anchored.cold.scroll_edges.anchor_off_top());
    assert!(!anchored.cold.scroll_edges.no_anchor);

    let opted_out = anchored.no_scroll_anchor();
    assert_eq!(opted_out.cold.scroll_edges.anchor, 0);
    assert!(!opted_out.cold.scroll_edges.viewport_anchor());
    assert!(!opted_out.cold.scroll_edges.anchor_off_top());
    assert!(opted_out.cold.scroll_edges.no_anchor);

    let re_enabled = opted_out.scroll_anchor();
    assert!(re_enabled.cold.scroll_edges.viewport_anchor());
    assert!(!re_enabled.cold.scroll_edges.anchor_off_top());
    assert!(!re_enabled.cold.scroll_edges.no_anchor);

    // scroll_anchor_off_top sets its own bit and composes with scroll_anchor in either order.
    let off_top = crate::el().scroll_anchor_off_top();
    assert!(!off_top.cold.scroll_edges.viewport_anchor());
    assert!(off_top.cold.scroll_edges.anchor_off_top());
    assert!(!off_top.cold.scroll_edges.no_anchor);

    let both_a = crate::el().scroll_anchor().scroll_anchor_off_top();
    let both_b = crate::el().scroll_anchor_off_top().scroll_anchor();
    for both in [&both_a, &both_b] {
        assert!(both.cold.scroll_edges.viewport_anchor());
        assert!(both.cold.scroll_edges.anchor_off_top());
        assert!(!both.cold.scroll_edges.no_anchor);
        assert_eq!(
            both.cold.scroll_edges.anchor,
            ScrollEdges::ANCHOR_VIEWPORT | ScrollEdges::ANCHOR_OFF_TOP
        );
    }

    // no_scroll_anchor clears both bits; re-enabling scroll_anchor_off_top restores only its bit.
    let cleared = both_a.no_scroll_anchor();
    assert_eq!(cleared.cold.scroll_edges.anchor, 0);
    assert!(!cleared.cold.scroll_edges.viewport_anchor());
    assert!(!cleared.cold.scroll_edges.anchor_off_top());
    assert!(cleared.cold.scroll_edges.no_anchor);

    let restored = cleared.scroll_anchor_off_top();
    assert!(!restored.cold.scroll_edges.viewport_anchor());
    assert!(restored.cold.scroll_edges.anchor_off_top());
    assert!(!restored.cold.scroll_edges.no_anchor);

    // ScrollEdges equality reflects anchor bitmask changes (used by memo diffing).
    let mut a = ScrollEdges::default();
    let b = ScrollEdges::default();
    assert_eq!(a, b);
    a.anchor = ScrollEdges::ANCHOR_OFF_TOP;
    assert_ne!(a, b);
    a.anchor = ScrollEdges::ANCHOR_VIEWPORT;
    assert_ne!(a, b);

    // 0-byte size lock on ScrollEdges, El, Node, and ElCold (NodeCold is locked in node_cold.rs).
    assert_eq!(std::mem::size_of::<ScrollEdges>(), 120);
    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn scroll_resize_proportion_builder_toggles_without_growing_el_or_tx() {
    let plain = crate::el();
    assert!(!plain.cold.scroll_edges.resize_proportion);

    let mut enabled = plain.scroll_resize_proportion(true);
    assert!(enabled.cold.scroll_edges.resize_proportion);

    enabled.set_scroll_resize_proportion(false);
    assert!(!enabled.cold.scroll_edges.resize_proportion);

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn scroll_x_wheel_builder_toggles_without_growing_el_or_tx() {
    let plain = crate::el().scroll_x();
    assert!(!plain.cold.scroll_edges.x_wheel);

    let mut enabled = plain.scroll_x_wheel(true);
    assert!(enabled.cold.scroll_edges.x_wheel);

    enabled.set_scroll_x_wheel(false);
    assert!(!enabled.cold.scroll_edges.x_wheel);

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn stick_bottom_stop_at_normalizes_and_clears_without_growing_el_or_tx() {
    let plain = crate::el().scroll(ScrollSpec::stick_bottom());
    assert!(plain.cold.stick_bottom_stop.is_none());

    let mut guarded = plain.stick_bottom_stop_at("reply-1", 12.0);
    let (k, off) = guarded.cold.stick_bottom_stop.as_ref().expect("guard set");
    assert_eq!(k.as_ref(), "reply-1");
    assert_eq!(*off, 12.0);

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0] {
        guarded.set_stick_bottom_stop_at("reply-2", bad);
        let (k, off) = guarded.cold.stick_bottom_stop.as_ref().expect("guard set");
        assert_eq!(k.as_ref(), "reply-2");
        assert_eq!(off.to_bits(), 0.0f32.to_bits());
    }

    guarded.set_stick_bottom_stop_at("reply-3", -8.0);
    assert_eq!(guarded.cold.stick_bottom_stop.as_ref().unwrap().1, -8.0);

    // Passing an empty key clears the guard.
    guarded.set_stick_bottom_stop_at("", 4.0);
    assert!(guarded.cold.stick_bottom_stop.is_none());

    // Passing an empty key on a fresh El does not allocate ElCold.
    let untouched = crate::el().stick_bottom_stop_at("", 4.0);
    assert!(untouched.cold.stick_bottom_stop.is_none());

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn overscroll_behavior_builders_and_invariants() {
    use super::OverscrollBehavior;

    assert_eq!(OverscrollBehavior::default(), OverscrollBehavior::Auto);
    assert!(!OverscrollBehavior::Auto.stops_chaining());
    assert!(OverscrollBehavior::Auto.allows_rubber_band());
    assert!(OverscrollBehavior::Contain.stops_chaining());
    assert!(OverscrollBehavior::Contain.allows_rubber_band());
    assert!(OverscrollBehavior::None.stops_chaining());
    assert!(!OverscrollBehavior::None.allows_rubber_band());

    // Default Auto does not allocate ElCold on a plain element.
    let plain = crate::el().overscroll_behavior(OverscrollBehavior::Auto);
    assert!(plain.cold.is_empty());
    assert_eq!(plain.cold.scroll_edges.overscroll(true), OverscrollBehavior::Auto);
    assert_eq!(plain.cold.scroll_edges.overscroll(false), OverscrollBehavior::Auto);

    let mut both = crate::el()
        .scroll(ScrollSpec::default())
        .overscroll_behavior(OverscrollBehavior::Contain);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::Contain);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Contain);

    both.set_overscroll_behavior_x(OverscrollBehavior::None);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::None);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Contain);

    both.set_overscroll_behavior_y(OverscrollBehavior::Auto);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::None);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Auto);

    both.set_overscroll_behavior(OverscrollBehavior::Auto);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::Auto);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Auto);

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn keyboard_dismiss_mode_defaults_to_none_and_updates_in_cold_storage() {
    let plain = col().scroll(ScrollSpec::default());
    assert_eq!(plain.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::None);

    let mut on_drag = col()
        .scroll(ScrollSpec::default())
        .keyboard_dismiss_mode(KeyboardDismissMode::OnDrag);
    assert_eq!(on_drag.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::OnDrag);

    on_drag.set_keyboard_dismiss_mode(KeyboardDismissMode::Interactive);
    assert_eq!(on_drag.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::Interactive);

    on_drag.set_keyboard_dismiss_mode(KeyboardDismissMode::None);
    assert_eq!(on_drag.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::None);

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<crate::El>(), 160);
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    }
}

#[test]
fn always_bounce_bitmask_builders_equality_and_size_lock() {
    use super::ScrollEdges;

    // Default false does not allocate ElCold on a plain element.
    let plain = crate::el()
        .always_bounce(false)
        .always_bounce_x(false)
        .always_bounce_y(false);
    assert!(plain.cold.is_empty());
    assert_eq!(plain.cold.scroll_edges.always_bounce, 0);
    assert!(!plain.cold.scroll_edges.always_bounce(true));
    assert!(!plain.cold.scroll_edges.always_bounce(false));

    let mut vp = col().scroll(ScrollSpec::default()).always_bounce_y(true);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_Y);
    assert!(!vp.cold.scroll_edges.always_bounce(true));
    assert!(vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce_x(true);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_BOTH);
    assert!(vp.cold.scroll_edges.always_bounce(true));
    assert!(vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce_y(false);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_X);
    assert!(vp.cold.scroll_edges.always_bounce(true));
    assert!(!vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce(false);
    assert_eq!(vp.cold.scroll_edges.always_bounce, 0);
    assert!(!vp.cold.scroll_edges.always_bounce(true));
    assert!(!vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce(true);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_BOTH);

    let x_only = col().scroll_x().always_bounce_x(true);
    assert_eq!(x_only.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_X);

    let both = col().scroll_xy().always_bounce(true);
    assert_eq!(both.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_BOTH);

    // ScrollEdges equality reflects always_bounce bit changes (used by memo diffing).
    let mut a = ScrollEdges::default();
    let b = ScrollEdges::default();
    assert_eq!(a, b);
    a.always_bounce = ScrollEdges::ALWAYS_BOUNCE_Y;
    assert_ne!(a, b);
    a.always_bounce = ScrollEdges::ALWAYS_BOUNCE_X;
    assert_ne!(a, b);

    // 0-byte size lock on ScrollEdges, El, Node, and ElCold (NodeCold is locked in runtime::size_tests).
    assert_eq!(std::mem::size_of::<ScrollEdges>(), 120);
    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}
