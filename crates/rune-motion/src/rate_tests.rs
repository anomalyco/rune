use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::AnimRate;
use crate::Cycle;

fn hash_of(rate: AnimRate) -> u64 {
    let mut h = DefaultHasher::new();
    rate.hash(&mut h);
    h.finish()
}

#[test]
fn anim_rate_defaults_normalizes_and_computes_steps() {
    assert_eq!(AnimRate::ICON_DEFAULT.fps(), 30.0);
    assert!(!AnimRate::ICON_DEFAULT.is_display_rate());
    assert_eq!(AnimRate::ICON_DEFAULT.step_secs(), Some(1.0 / 30.0));

    assert_eq!(AnimRate::DISPLAY_RATE.fps(), Cycle::DISPLAY_RATE);
    assert!(AnimRate::DISPLAY_RATE.is_display_rate());
    assert_eq!(AnimRate::DISPLAY_RATE.step_secs(), None);

    for raw in [Cycle::DISPLAY_RATE, -0.0, -12.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let r = AnimRate::from_fps(raw);
        assert_eq!(r, AnimRate::DISPLAY_RATE, "raw {raw:?} normalizes to DISPLAY_RATE");
        assert!(r.is_display_rate());
        assert_eq!(r.step_secs(), None);
        assert_eq!(hash_of(r), hash_of(AnimRate::DISPLAY_RATE));
    }

    for small in [1e-30, 0.25, 0.99, 1.0] {
        let r = AnimRate::from_fps(small);
        assert_eq!(r.fps(), 1.0, "small positive {small} clamps to 1.0 Hz");
        assert_eq!(r.step_secs(), Some(1.0));
    }

    for hz in [12.0, 30.0, 60.0, 120.0] {
        let r = AnimRate::from_fps(hz);
        assert_eq!(r.fps(), hz);
        assert!(!r.is_display_rate());
        assert_eq!(r.step_secs(), Some(1.0 / f64::from(hz)));
    }
}
