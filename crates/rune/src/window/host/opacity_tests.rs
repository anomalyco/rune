use super::{OpacitySeam, apply_opacity_with};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Call {
    Hittest(bool),
    Alpha(f32, bool),
}

#[derive(Default)]
struct FakeSeam {
    calls: Vec<Call>,
}

impl OpacitySeam for FakeSeam {
    fn set_cursor_hittest(&mut self, hittest: bool) {
        self.calls.push(Call::Hittest(hittest));
    }

    fn set_native_alpha(&mut self, alpha: f32, keep_layered: bool) {
        self.calls.push(Call::Alpha(alpha, keep_layered));
    }
}

#[test]
fn partial_fades_never_churn_cursor_hittest_until_crossing_zero() {
    let mut zero = false;
    let mut seam = FakeSeam::default();

    apply_opacity_with(0.8, false, false, true, &mut zero, &mut seam);
    apply_opacity_with(0.4, false, false, true, &mut zero, &mut seam);
    apply_opacity_with(0.01, false, false, true, &mut zero, &mut seam);
    assert!(!zero);
    assert_eq!(
        seam.calls,
        vec![Call::Alpha(0.8, false), Call::Alpha(0.4, false), Call::Alpha(0.01, false)],
    );

    seam.calls.clear();
    apply_opacity_with(0.0, false, false, true, &mut zero, &mut seam);
    assert!(zero);
    assert_eq!(seam.calls, vec![Call::Hittest(false), Call::Alpha(0.0, true)]);

    seam.calls.clear();
    apply_opacity_with(0.02, false, false, true, &mut zero, &mut seam);
    assert!(!zero);
    assert_eq!(seam.calls, vec![Call::Hittest(true), Call::Alpha(0.02, false)]);
}

#[test]
fn click_through_and_concealed_override_hittest_and_suppress_visual_when_disallowed() {
    let mut zero = false;
    let mut seam = FakeSeam::default();

    // Crossing 0 -> >0 while `click_through = true` keeps hit-testing disabled.
    apply_opacity_with(0.0, true, false, true, &mut zero, &mut seam);
    apply_opacity_with(0.5, true, false, true, &mut zero, &mut seam);
    assert_eq!(
        seam.calls,
        vec![
            Call::Hittest(false),
            Call::Alpha(0.0, true),
            Call::Hittest(false),
            Call::Alpha(0.5, true),
        ],
    );

    // While concealed on macOS (`allow_visual = false`), visual alpha is not touched.
    seam.calls.clear();
    apply_opacity_with(0.0, false, true, false, &mut zero, &mut seam);
    apply_opacity_with(0.4, false, true, false, &mut zero, &mut seam);
    assert_eq!(seam.calls, vec![Call::Hittest(false), Call::Hittest(false)]);
}