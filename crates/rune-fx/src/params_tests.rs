use super::*;

fn assert_knobs_match<T: Default>(
    type_name: &str,
    knobs: &[Knob],
    expected_len: usize,
    field_of: impl Fn(&T, &str) -> Option<f32>,
) {
    assert_eq!(knobs.len(), expected_len, "{type_name}: KNOBS count changed; update test mapping");
    let def = T::default();
    let mut seen = Vec::with_capacity(knobs.len());
    for knob in knobs {
        assert!(!seen.contains(&knob.name), "{type_name}: duplicate knob {:?}", knob.name);
        seen.push(knob.name);
        assert!(
            knob.min.is_finite() && knob.max.is_finite() && knob.default.is_finite(),
            "{type_name}.{}: non-finite knob {knob:?}",
            knob.name,
        );
        assert!(knob.min < knob.max, "{type_name}.{}: min >= max ({}..={})", knob.name, knob.min, knob.max);
        assert!(
            (knob.min..=knob.max).contains(&knob.default),
            "{type_name}.{}: default {} outside {}..={}",
            knob.name,
            knob.default,
            knob.min,
            knob.max,
        );
        let value = field_of(&def, knob.name)
            .unwrap_or_else(|| panic!("{type_name}: unmapped knob {:?}", knob.name));
        assert_eq!(
            knob.default, value,
            "{type_name}.{}: KNOBS default {} disagrees with Default::default() {value}",
            knob.name, knob.default,
        );
    }
}

#[test]
fn all_params_knobs_match_default_and_sit_within_bounds() {
    assert_knobs_match::<GlowParams>("GlowParams", GlowParams::KNOBS, 11, |d, name| match name {
        "radius" => Some(d.radius),
        "intensity" => Some(d.intensity),
        "inner" => Some(d.inner),
        "occlusion" => Some(d.occlusion),
        "breathe" => Some(d.breathe),
        "breathe_period" => Some(d.breathe_period),
        "heat" => Some(d.heat),
        "hot" => Some(d.hot),
        "aura_speed" => Some(d.aura_speed),
        "rim_width" => Some(d.rim_width),
        "reach" => Some(d.reach),
        _ => None,
    });

    assert_knobs_match::<PulseParams>("PulseParams", PulseParams::KNOBS, 10, |d, name| match name {
        "count" => Some(d.count as f32),
        "period" => Some(d.period),
        "reach" => Some(d.reach),
        "width" => Some(d.width),
        "intensity" => Some(d.intensity),
        "duration" => Some(d.duration),
        "repeat" => Some(d.repeat),
        "lag" => Some(d.lag),
        "head_radius" => Some(d.head_radius),
        "occlusion" => Some(d.occlusion),
        _ => None,
    });

    assert_knobs_match::<ElectricParams>("ElectricParams", ElectricParams::KNOBS, 12, |d, name| match name {
        "amplitude" => Some(d.amplitude),
        "frequency" => Some(d.frequency),
        "speed" => Some(d.speed),
        "core_width" => Some(d.core_width),
        "intensity" => Some(d.intensity),
        "glow" => Some(d.glow),
        "forks" => Some(d.forks),
        "flicker" => Some(d.flicker),
        "strands" => Some(d.strands as f32),
        "gap" => Some(d.gap),
        "fork_len" => Some(d.fork_len),
        "occlusion" => Some(d.occlusion),
        _ => None,
    });

    assert_knobs_match::<FireParams>("FireParams", FireParams::KNOBS, 14, |d, name| match name {
        "height" => Some(d.height),
        "scale" => Some(d.scale),
        "speed" => Some(d.speed),
        "intensity" => Some(d.intensity),
        "embers" => Some(d.embers as f32),
        "ember_rise" => Some(d.ember_rise),
        "ember_size" => Some(d.ember_size),
        "ember_life" => Some(d.ember_life),
        "warp" => Some(d.warp),
        "sides" => Some(d.sides),
        "base_glow" => Some(d.base_glow),
        "occlusion" => Some(d.occlusion),
        "swirl" => Some(d.swirl),
        "smoke" => Some(d.smoke),
        _ => None,
    });

    assert_knobs_match::<MotionBlurParams>("MotionBlurParams", MotionBlurParams::KNOBS, 3, |d, name| match name {
        "shutter_angle" => Some(d.shutter_angle),
        "max_samples" => Some(d.max_samples as f32),
        "px_per_sample" => Some(d.px_per_sample),
        _ => None,
    });
}
