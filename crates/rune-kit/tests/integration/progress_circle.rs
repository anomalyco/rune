//! Integration tests for continuous vector `ProgressCircle` rendering and customization builders
//! re-exported through `rune_kit`.

use std::f32::consts::{FRAC_PI_2, TAU};

use rune::render::{KIND_GLYPH, KIND_SEGMENT, KIND_TRIANGLE};
use rune::{Color, Cx, El, Env, Runtime, col};
use rune_kit::{Kit, ProgressCircle};

fn last_segment_end(rt: &Runtime<f32>) -> [f32; 2] {
    let seg = rt
        .instances
        .iter()
        .rfind(|i| i.params[1] == KIND_SEGMENT)
        .expect("indicator segment");
    [seg.radii[2], seg.radii[3]]
}

#[test]
fn progress_circle_renders_exact_61_vs_62_percent_and_custom_builders_via_facade() {
    fn ring_view(v: &f32, _: &mut Cx<f32>) -> El {
        let k = Kit::neutral(true);
        col().child(ProgressCircle::new(*v).size(48.0).build(&k).key("ring"))
    }

    let mut rt_61 = Runtime::new(0.61f32, ring_view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt_61.frame(0.0));
    let mut rt_62 = Runtime::new(0.62f32, ring_view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt_62.frame(0.0));

    assert!(rt_61.instances.iter().all(|i| i.params[1] != KIND_GLYPH));
    assert!(rt_62.instances.iter().all(|i| i.params[1] != KIND_GLYPH));

    let end_61 = last_segment_end(&rt_61);
    let end_62 = last_segment_end(&rt_62);
    let angle_61 = -FRAC_PI_2 + 0.61 * TAU;
    let angle_62 = -FRAC_PI_2 + 0.62 * TAU;
    let (s61, c61) = angle_61.sin_cos();
    let (s62, c62) = angle_62.sin_cos();
    assert!((end_61[0] - (24.0 + 18.0 * c61)).abs() < 0.05);
    assert!((end_61[1] - (24.0 + 18.0 * s61)).abs() < 0.05);
    assert!((end_62[0] - (24.0 + 18.0 * c62)).abs() < 0.05);
    assert!((end_62[1] - (24.0 + 18.0 * s62)).abs() < 0.05);
    assert!(((end_61[0] - end_62[0]).powi(2) + (end_61[1] - end_62[1]).powi(2)).sqrt() > 1.0);

    // Custom thickness, color, and track_color work independently of size.
    fn custom_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(false);
        col().child(
            ProgressCircle::new(0.5)
                .size(40.0)
                .thickness(4.0)
                .color(Color { r: 0.1, g: 0.7, b: 0.3, a: 1.0 })
                .track_color(Color { r: 0.2, g: 0.2, b: 0.2, a: 0.3 })
                .label("Sync")
                .build(&k)
                .key("custom"),
        )
    }

    let mut custom = Runtime::new((), custom_view, (64.0, 64.0), Env::new(false, 1.0));
    assert!(!custom.frame(0.0));
    assert!(custom.instances.iter().all(|i| i.params[1] != KIND_GLYPH));
    assert!(custom.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));
    let segs: Vec<_> = custom.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).collect();
    assert!(!segs.is_empty());
    for seg in segs {
        assert!((seg.params[0] - 2.0).abs() < 1e-4, "4pt thickness => 2pt half-width");
        assert!((seg.params[2] - 1.0).abs() < 1e-4, "round caps");
    }
}
