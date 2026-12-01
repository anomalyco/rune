use super::{Effect, Event, FRACTIONAL_DENOMINATOR, State, SurfaceScale, step};

#[test]
fn fractional_buffer_size_rounds_halfway_away_from_zero_without_f32_drift() {
    // 1.0x (120/120)
    assert_eq!(SurfaceScale::Fractional(120).buffer_size((1241.0, 40.0), 8192), (1241, 40));
    assert_eq!(SurfaceScale::Fractional(120).as_f32(), 1.0);

    // 1.25x (150/120): 1241 * 1.25 = 1551.25 -> 1551, 40 * 1.25 = 50 -> 50
    assert_eq!(SurfaceScale::Fractional(150).buffer_size((1241.0, 40.0), 8192), (1551, 50));
    assert_eq!(SurfaceScale::Fractional(150).as_f32(), 1.25);

    // 1.5x (180/120): 1241 * 1.5 = 1861.5 -> 1862, 40 * 1.5 = 60 -> 60
    assert_eq!(SurfaceScale::Fractional(180).buffer_size((1241.0, 40.0), 8192), (1862, 60));
    assert_eq!(SurfaceScale::Fractional(180).as_f32(), 1.5);

    // 1.75x (210/120): 1241 * 1.75 = 2171.75 -> 2172, 40 * 1.75 = 70 -> 70
    assert_eq!(SurfaceScale::Fractional(210).buffer_size((1241.0, 40.0), 8192), (2172, 70));
    assert_eq!(SurfaceScale::Fractional(210).as_f32(), 1.75);

    // 2.0x (240/120)
    assert_eq!(SurfaceScale::Fractional(240).buffer_size((1241.0, 40.0), 8192), (2482, 80));
    assert_eq!(SurfaceScale::Fractional(240).as_f32(), 2.0);

    // Non-terminating 7/6 (140/120): 15 * 140 / 120 = 17.5 -> 18 (f32 would under-round to 17).
    assert_eq!(SurfaceScale::Fractional(140).buffer_size((15.0, 15.0), 8192), (18, 18));

    // Non-terminating 4/3 (160/120): 1000 * 160 / 120 = 1333.333 -> 1333, 3 * 160 / 120 = 4.
    assert_eq!(SurfaceScale::Fractional(160).buffer_size((1000.0, 3.0), 8192), (1333, 4));
}

#[test]
fn buffer_size_clamps_small_large_and_non_finite_edges_safely() {
    // Sub-1x and tiny fractional scales never produce a 0px buffer.
    assert_eq!(SurfaceScale::Fractional(60).buffer_size((1.0, 1.0), 8192), (1, 1));
    assert_eq!(SurfaceScale::Fractional(1).buffer_size((1.0, 1.0), 8192), (1, 1));
    assert_eq!(SurfaceScale::Fractional(180).buffer_size((0.0, -10.0), 8192), (2, 2));
    assert_eq!(SurfaceScale::Fractional(180).buffer_size((f32::NAN, f32::INFINITY), 8192), (2, 2));

    // Large dimensions clamp to max_dim (and a zero max_dim still yields 1x1).
    assert_eq!(SurfaceScale::Fractional(180).buffer_size((10_000.0, 40.0), 8192), (8192, 60));
    assert_eq!(SurfaceScale::Fractional(180).buffer_size((100.0, 40.0), 0), (1, 1));

    // Integer fallback preserves divisibility by factor when clamped to max_dim >= factor,
    // preventing wl_surface::error::invalid_size.
    assert_eq!(SurfaceScale::Integer(2).buffer_size((300.3, 40.0), 8192), (602, 80));
    assert_eq!(SurfaceScale::Integer(3).buffer_size((5000.0, 40.0), 8192), (8190, 120));
    assert_eq!(SurfaceScale::Integer(2).buffer_size((5000.0, 40.0), 8192), (8192, 80));
}

#[test]
fn monitor_scale_maps_to_fractional_or_ceiling_integer() {
    assert_eq!(SurfaceScale::from_monitor(1.0, false), SurfaceScale::Integer(1));
    assert_eq!(SurfaceScale::from_monitor(1.25, false), SurfaceScale::Integer(2));
    assert_eq!(SurfaceScale::from_monitor(1.5, false), SurfaceScale::Integer(2));
    assert_eq!(SurfaceScale::from_monitor(2.0, false), SurfaceScale::Integer(2));
    assert_eq!(SurfaceScale::from_monitor(0.0, false), SurfaceScale::Integer(1));
    assert_eq!(SurfaceScale::from_monitor(f64::NAN, false), SurfaceScale::Integer(1));

    assert_eq!(SurfaceScale::from_monitor(1.0, true), SurfaceScale::Fractional(120));
    assert_eq!(SurfaceScale::from_monitor(1.25, true), SurfaceScale::Fractional(150));
    assert_eq!(SurfaceScale::from_monitor(1.5, true), SurfaceScale::Fractional(180));
    assert_eq!(SurfaceScale::from_monitor(1.75, true), SurfaceScale::Fractional(210));
    assert_eq!(SurfaceScale::from_monitor(2.0, true), SurfaceScale::Fractional(240));
    assert_eq!(SurfaceScale::from_monitor(0.0, true), SurfaceScale::Fractional(FRACTIONAL_DENOMINATOR));
    assert_eq!(SurfaceScale::from_monitor(-1.5, true), SurfaceScale::Fractional(FRACTIONAL_DENOMINATOR));
}

#[test]
fn surface_scale_helpers_handle_mode_coercion_and_zero_validation() {
    assert_eq!(SurfaceScale::fractional(0), None);
    assert_eq!(SurfaceScale::fractional(150), Some(SurfaceScale::Fractional(150)));
    assert_eq!(SurfaceScale::Fractional(180).buffer_scale(), 1);
    assert_eq!(SurfaceScale::Integer(2).buffer_scale(), 2);
    assert_eq!(SurfaceScale::Integer(0).buffer_scale(), 1);

    assert_eq!(SurfaceScale::Integer(2).coerce_mode(true), SurfaceScale::Fractional(240));
    assert_eq!(SurfaceScale::Fractional(150).coerce_mode(false), SurfaceScale::Integer(2));
    assert_eq!(SurfaceScale::Fractional(120).coerce_mode(false), SurfaceScale::Integer(1));
    assert_eq!(SurfaceScale::Fractional(241).coerce_mode(false), SurfaceScale::Integer(3));
}

#[test]
fn fractional_state_machine_prefers_fractional_scale_keeps_buffer_scale_one_and_deduplicates_viewport() {
    let mut state = State::fractional();
    assert!(state.is_fractional());

    // Zero wire value is ignored.
    assert!(step(&mut state, Event::PreferredFractional(0)).is_empty());

    // Legacy integer hint is ignored both before and after a fractional scale arrives.
    assert!(step(&mut state, Event::PreferredInteger(2)).is_empty());

    // Compositor sends 1.5x (180/120).
    let eff: Vec<_> = step(&mut state, Event::PreferredFractional(180)).into_iter().collect();
    assert_eq!(eff, [Effect::ReportScale(SurfaceScale::Fractional(180))]);

    // Duplicate 180 is ignored; legacy integer hint after fractional is also ignored.
    assert!(step(&mut state, Event::PreferredFractional(180)).is_empty());
    assert!(step(&mut state, Event::PreferredInteger(2)).is_empty());

    // First Apply sends both buffer_scale(1) and viewport set_destination(1241, 40).
    let eff: Vec<_> = step(
        &mut state,
        Event::Apply { logical: (1241.0, 40.0), scale: SurfaceScale::Fractional(180) },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, [Effect::SetBufferScale(1), Effect::SetDestination(1241, 40)]);

    // Scale changes to 1.25x (150/120) at the same logical size: reports scale, Apply sends nothing.
    let eff: Vec<_> = step(&mut state, Event::PreferredFractional(150)).into_iter().collect();
    assert_eq!(eff, [Effect::ReportScale(SurfaceScale::Fractional(150))]);
    assert!(step(
        &mut state,
        Event::Apply { logical: (1241.0, 40.0), scale: SurfaceScale::Fractional(150) },
    )
    .is_empty());

    // Logical resize sends only SetDestination without re-sending SetBufferScale(1).
    let eff: Vec<_> = step(
        &mut state,
        Event::Apply { logical: (1241.0, 80.0), scale: SurfaceScale::Fractional(150) },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, [Effect::SetDestination(1241, 80)]);

    // Non-integer logical size rounds up to match zwlr_layer_surface_v1.set_size.
    let eff: Vec<_> = step(
        &mut state,
        Event::Apply { logical: (300.2, 40.0), scale: SurfaceScale::Fractional(150) },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, [Effect::SetDestination(301, 40)]);
}

#[test]
fn integer_fallback_state_machine_uses_set_buffer_scale_only() {
    let mut state = State::integer();
    assert!(!state.is_fractional());

    // Fractional events are ignored in integer mode.
    assert!(step(&mut state, Event::PreferredFractional(180)).is_empty());

    // Non-positive integer hints clamp to 1.
    let eff: Vec<_> = step(&mut state, Event::PreferredInteger(0)).into_iter().collect();
    assert_eq!(eff, [Effect::ReportScale(SurfaceScale::Integer(1))]);

    let eff: Vec<_> = step(&mut state, Event::PreferredInteger(2)).into_iter().collect();
    assert_eq!(eff, [Effect::ReportScale(SurfaceScale::Integer(2))]);

    // Apply emits SetBufferScale(2) and never SetDestination.
    let eff: Vec<_> = step(
        &mut state,
        Event::Apply { logical: (1241.0, 40.0), scale: SurfaceScale::Integer(2) },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, [Effect::SetBufferScale(2)]);

    // Same scale on resize sends nothing; new integer scale updates buffer_scale.
    assert!(step(
        &mut state,
        Event::Apply { logical: (1241.0, 80.0), scale: SurfaceScale::Integer(2) },
    )
    .is_empty());
    let eff: Vec<_> = step(
        &mut state,
        Event::Apply { logical: (1241.0, 80.0), scale: SurfaceScale::Integer(3) },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, [Effect::SetBufferScale(3)]);
}
