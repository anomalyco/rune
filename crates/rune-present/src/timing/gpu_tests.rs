use super::gpu::{DamageFastPathSnapshot, DamageWholeReasons, FrameGpuStats, damage_area_pct};

#[test]
fn damage_whole_reasons_classifies_all_known_reasons_and_deltas() {
    let mut r = DamageWholeReasons::default();
    r.record_reason("most of it changed");
    r.record_reason("many changed");
    r.record_reason("reordered");
    r.record_reason("surface forces whole");
    r.record_reason("legacy intel dx12");
    r.record_reason("dx12 warp");
    r.record_reason("discrete gpu");
    r.record_reason("whole frames");
    r.record_reason("not in place");
    r.record_reason("alpha");
    r.record_reason("compositor");
    r.record_reason("translucent clear");
    r.record_reason("drag resize sync");
    r.record_reason("kept behind");
    r.record_reason("no previous frame");
    r.record_reason("a new swap chain");
    r.record_reason("first");
    r.record_reason("size");
    r.record_reason("clear");
    r.record_reason("no copy or blit");
    r.record_reason("empty");
    r.record_reason("glyph atlas");
    r.record_reason("glyph atlas reset");
    r.record_reason("glyph atlas fill");
    r.record_reason("fade stops");
    r.record_reason("image");
    r.record_reason("retained pose");
    r.record_reason("retained pose arm");
    for reason in [
        "layer",
        "backdrop blur",
        "effect",
        "surface",
        "damage gate",
        "apple tbdr area",
        "apple tbdr size",
        "low fill rate uma area",
        "new size, colour or swap chain",
        "scroll",
        "scroll blit",
        "unfocused",
    ] {
        r.record_reason(reason);
    }
    r.record_reason("whole");

    assert_eq!(r.most_changed, 2);
    assert_eq!(r.many_changed, 1);
    assert_eq!(r.reordered, 1);
    assert_eq!(r.layer_or_effect, 4);
    assert_eq!(r.surface_forces_whole, 9);
    assert_eq!(r.kept_behind_or_init, 9);
    assert_eq!(r.glyph_atlas, 4);
    assert_eq!(r.image, 1);
    assert_eq!(r.retained_pose, 2);
    assert_eq!(r.unfocused_gate, 1);
    assert_eq!(r.damage_gate, 1);
    assert_eq!(r.tbdr_area, 1);
    assert_eq!(r.tbdr_size, 1);
    assert_eq!(r.scroll_fallback, 2);
    assert_eq!(r.drag_resize, 1);
    assert_eq!(r.other, 1);
    assert_eq!(r.total(), 41);

    let mut next = r;
    next.record_reason("most of it changed");
    next.record_reason("many changed");
    next.record_reason("unfocused");
    next.record_reason("drag resize sync");
    let delta = next.checked_delta_since(&r).expect("monotonic delta");
    assert_eq!(delta.most_changed, 1);
    assert_eq!(delta.many_changed, 1);
    assert_eq!(delta.unfocused_gate, 1);
    assert_eq!(delta.drag_resize, 1);
    assert_eq!(delta.total(), 4);
    assert_eq!(r.checked_delta_since(&next), None);
}

#[test]
fn damage_whole_reasons_splits_gate_tbdr_scroll_and_drag_buckets() {
    let mut r = DamageWholeReasons::default();
    r.record_reason("apple tbdr area");
    assert_eq!(r.tbdr_area, 1);
    assert_eq!(r.most_changed, 0);
    assert_eq!(r.surface_forces_whole, 0);

    r.record_reason("low fill rate uma area");
    assert_eq!(r.most_changed, 1);
    assert_eq!(r.tbdr_area, 1);

    r.record_reason("apple tbdr size");
    assert_eq!(r.tbdr_size, 1);
    assert_eq!(r.surface_forces_whole, 0);

    r.record_reason("unfocused");
    assert_eq!(r.unfocused_gate, 1);
    assert_eq!(r.kept_behind_or_init, 0);
    assert_eq!(r.surface_forces_whole, 0);

    r.record_reason("damage gate");
    r.record_reason("scroll");
    r.record_reason("scroll blit");
    r.record_reason("drag resize sync");
    assert_eq!(r.damage_gate, 1);
    assert_eq!(r.scroll_fallback, 2);
    assert_eq!(r.drag_resize, 1);
    assert_eq!(r.total(), 8);

    r.record_reason("whole present");
    assert_eq!(r.kept_behind_or_init, 0);
    assert_eq!(r.other, 1);
    assert_eq!(r.total(), 9);
}

#[test]
fn damage_snapshot_tracks_producer_isolation_and_monotonic_deltas() {
    let mut a = DamageFastPathSnapshot::new().with_producer(10);
    a.record_frame(12, None);
    a.record_frame(100, Some("most of it changed"));
    assert_eq!(a.partial_frames, 1);
    assert_eq!(a.whole_frames, 1);
    assert_eq!(a.total_frames(), 2);
    assert_eq!(a.damage_pct_sum, 112);

    let mut a2 = a;
    a2.record_frame(8, None);
    a2.record_frame(150, Some("surface forces whole")); // clamped to 100
    let delta = a2.checked_delta_since(&a).expect("same producer monotonic");
    assert_eq!(delta.partial_frames, 1);
    assert_eq!(delta.whole_frames, 1);
    assert_eq!(delta.damage_pct_sum, 108);
    assert_eq!(delta.whole_reasons.surface_forces_whole, 1);

    let b = DamageFastPathSnapshot::new().with_producer(11);
    assert_eq!(b.checked_delta_since(&a), None);
}

#[test]
fn damage_area_pct_handles_empty_zero_clamping_and_full_coverage() {
    assert_eq!(damage_area_pct(&[], (1000, 1000)), 0);
    assert_eq!(damage_area_pct(&[[0, 0, 100, 100]], (0, 1000)), 0);
    assert_eq!(damage_area_pct(&[[0, 0, 1000, 1000]], (1000, 1000)), 100);
    assert_eq!(damage_area_pct(&[[0, 0, 500, 500]], (1000, 1000)), 25);
    assert_eq!(
        damage_area_pct(&[[0, 0, 500, 500], [500, 500, 1000, 1000]], (1000, 1000)),
        50
    );
    // Negative and out-of-bounds rects clamp cleanly without panicking.
    assert_eq!(
        damage_area_pct(&[[-50, -50, 2000, 2000]], (1000, 1000)),
        100
    );
    // Even a single real pixel at the origin must remain distinguishable from no damage.
    assert_eq!(damage_area_pct(&[[0, 0, 1, 1]], (1000, 1000)), 1);
    // Inverted rect contributes zero.
    assert_eq!(damage_area_pct(&[[200, 200, 100, 100]], (1000, 1000)), 0);

    let stats = FrameGpuStats::new(Some(420), 12, 2, 180, None);
    assert_eq!(stats.damage_pct, 100);
}
