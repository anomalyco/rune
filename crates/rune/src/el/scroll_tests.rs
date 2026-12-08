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
    let plain = crate::el();
    assert!(!plain.cold.scroll_edges.anchor && !plain.cold.scroll_edges.no_anchor);

    let anchored = crate::el().scroll_anchor();
    assert!(anchored.cold.scroll_edges.anchor && !anchored.cold.scroll_edges.no_anchor);

    let opted_out = anchored.no_scroll_anchor();
    assert!(!opted_out.cold.scroll_edges.anchor && opted_out.cold.scroll_edges.no_anchor);

    let re_enabled = opted_out.scroll_anchor();
    assert!(re_enabled.cold.scroll_edges.anchor && !re_enabled.cold.scroll_edges.no_anchor);
}

#[test]
fn scroll_resize_proportion_builder_toggles_without_growing_el_or_tx() {
    let plain = crate::el();
    assert!(!plain.cold.scroll_edges.resize_proportion);

    let mut enabled = plain.scroll_resize_proportion(true);
    assert!(enabled.cold.scroll_edges.resize_proportion);

    enabled.set_scroll_resize_proportion(false);
    assert!(!enabled.cold.scroll_edges.resize_proportion);

    assert_eq!(std::mem::size_of::<crate::El>(), 192);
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

    assert_eq!(std::mem::size_of::<crate::El>(), 192);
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

    assert_eq!(std::mem::size_of::<crate::El>(), 192);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}
