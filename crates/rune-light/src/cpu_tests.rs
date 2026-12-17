#![forbid(unsafe_code)]

use super::{blocked, estimate, ground_truth};
use crate::{Light, Prim};

#[test]
fn coinciding_and_non_finite_queries_stay_finite() {
    let p = [12.0, 24.0, 4.0];
    let light = Light::point(p[0], p[1], p[2]);
    let occ = [Prim::rect(0.0, 0.0, 40.0, 40.0).raised(2.0)];

    assert_eq!(estimate(&occ, &light, p), 1.0);
    assert_eq!(ground_truth(&occ, &light, p, 4), 1.0);
    assert_eq!(ground_truth(&occ, &light, p, 0), 0.0);
    assert!(!blocked(&occ, p, p));

    // Coinciding with negative radius still avoids 0/0 NaN instead of entering the loop.
    let neg_r = light.radius(-8.0);
    assert_eq!(estimate(&occ, &neg_r, p), 1.0);

    // Non-finite receiver, light position, and radius remain finite and do not hang.
    let bad_pts = [
        [f32::NAN, 0.0, 0.0],
        [f32::INFINITY, 0.0, 0.0],
        [0.0, f32::NEG_INFINITY, 0.0],
    ];
    for bad in bad_pts {
        assert!(estimate(&occ, &light, bad).is_finite());
        assert!(ground_truth(&occ, &light, bad, 4).is_finite());
        assert!(!blocked(&occ, bad, p));
        assert!(!blocked(&occ, p, bad));

        let bad_light = Light::point(bad[0], bad[1], bad[2]);
        assert!(estimate(&occ, &bad_light, p).is_finite());
        assert!(ground_truth(&occ, &bad_light, p, 4).is_finite());
    }
    for r in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad_r = light.radius(r);
        assert!(estimate(&occ, &bad_r, [100.0, 24.0, 4.0]).is_finite());
        assert!(ground_truth(&occ, &bad_r, [100.0, 24.0, 4.0], 4).is_finite());
    }
}

#[test]
fn march_terminates_at_extreme_distances_and_preserves_occlusion() {
    let origin = [0.0, 0.0, 0.0];
    let beyond_stall = 2.0f32.powi(39);
    let far_targets = [
        [beyond_stall, 0.0, 0.0],
        [f32::MAX, 0.0, 0.0],
        [f32::MAX, f32::MAX, f32::MAX],
        [-f32::MAX, f32::MAX, -f32::MAX],
    ];
    for tgt in far_targets {
        assert!(!blocked(&[], origin, tgt));
        let light = Light::point(tgt[0], tgt[1], tgt[2]);
        let est = estimate(&[], &light, origin);
        let gt = ground_truth(&[], &light, origin, 4);
        assert!(est.is_finite() && (0.0..=1.0).contains(&est));
        assert!(gt.is_finite() && (0.0..=1.0).contains(&gt));
    }

    // Opposite extremes overflow f32 distance, yet f64 direction stays finite and finds a near slab.
    let wall = [Prim::rect(10.0, -5.0, 10.0, 10.0).floating(-5.0, 5.0)];
    assert!(blocked(&wall, [-10.0, 0.0, 0.0], [f32::MAX, 0.0, 0.0]));
    assert!(!blocked(&wall, [-10.0, 50.0, 0.0], [beyond_stall, 50.0, 0.0]));
    assert!(!blocked(&wall, [-10.0, 50.0, 0.0], [f32::MAX, 50.0, 0.0]));
}

#[test]
fn grazing_ray_reaches_blocker_past_4096_steps() {
    // 600 px ray at z = 0 grazing a slab 0.125 px below it; hits the blocker at x = 550 on step
    // 4,401 (a 4,096-step cap would cut off at 512.05 px and miss it).
    let floor = Prim::rect(-10.0, -20.0, 620.0, 40.0).floating(-10.0, -0.125);
    let blocker = Prim::rect(550.0, -20.0, 10.0, 40.0).floating(-20.0, 20.0);
    let p = [0.0, 0.0, 0.0];
    let target = [600.0, 0.0, 0.0];

    assert!(blocked(&[floor, blocker], p, target));
    assert!(!blocked(&[floor], p, target));

    let light = Light::point(target[0], target[1], target[2]).radius(0.0);
    assert_eq!(ground_truth(&[floor, blocker], &light, p, 4), 0.0);
    assert_eq!(ground_truth(&[floor], &light, p, 4), 1.0);
}
