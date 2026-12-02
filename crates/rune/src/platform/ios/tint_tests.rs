use std::cell::Cell;
use std::rc::Rc;

use crate::{Color, Cx, El, Env, Runtime, SystemAccent, el, memo};

use super::tint::{color_from_srgb_rgba, color_from_white_alpha, system_accent_from_pair};

#[test]
fn converts_uikit_srgb_rgba_to_linear_color_and_rejects_non_finite() {
    // Apple's iOS systemBlue: #007AFF light, #0A84FF dark.
    let light = color_from_srgb_rgba(0.0, 122.0 / 255.0, 1.0, 1.0).expect("valid light blue");
    let dark = color_from_srgb_rgba(10.0 / 255.0, 132.0 / 255.0, 1.0, 1.0).expect("valid dark blue");
    assert_eq!(light.hex(), "#007affff");
    assert_eq!(dark.hex(), "#0a84ffff");

    // Out-of-range extended sRGB values clamp cleanly to [0, 1].
    let clamped = color_from_srgb_rgba(1.25, -0.1, 0.5, 1.5).expect("clamped");
    assert_eq!(clamped.r, 1.0);
    assert_eq!(clamped.g, 0.0);
    assert_eq!(clamped.a, 1.0);

    // Non-finite channels are rejected.
    assert!(color_from_srgb_rgba(f64::NAN, 0.0, 0.0, 1.0).is_none());
    assert!(color_from_srgb_rgba(0.0, f64::INFINITY, 0.0, 1.0).is_none());
    assert!(color_from_srgb_rgba(0.0, 0.0, 0.0, f64::NEG_INFINITY).is_none());
}

#[test]
fn converts_grayscale_white_alpha_fallback() {
    let mid = color_from_white_alpha(0.5, 0.8).expect("valid gray");
    assert_eq!(mid.r, mid.g);
    assert_eq!(mid.g, mid.b);
    assert!((mid.a - 0.8).abs() < 1e-6);
    assert!(color_from_white_alpha(f64::NAN, 1.0).is_none());
}

#[test]
fn combines_light_and_dark_tint_variants_into_system_accent() {
    let light = color_from_srgb_rgba(1.0, 0.2, 0.4, 1.0).unwrap();
    let dark = color_from_srgb_rgba(1.0, 0.4, 0.6, 1.0).unwrap();

    let both = system_accent_from_pair(Some(light), Some(dark)).unwrap();
    assert_eq!(both.accent(false), light);
    assert_eq!(both.accent(true), dark);
    assert!((both.focus(false).a - 0.5).abs() < 1e-6);
    assert!((both.focus(true).a - 0.5).abs() < 1e-6);

    let light_only = system_accent_from_pair(Some(light), None).unwrap();
    assert_eq!(light_only.accent(false), light);
    assert_eq!(light_only.accent(true), light);

    let dark_only = system_accent_from_pair(None, Some(dark)).unwrap();
    assert_eq!(dark_only.accent(false), dark);
    assert_eq!(dark_only.accent(true), dark);

    assert!(system_accent_from_pair(None, None).is_none());
}

#[test]
fn ios_tint_updates_cx_accent_and_focus_color_across_appearances() {
    struct Probe {
        accent: Rc<Cell<Color>>,
        focus: Rc<Cell<Color>>,
        memo_builds: Rc<Cell<usize>>,
    }

    let accent_cell = Rc::new(Cell::new(Color::TRANSPARENT));
    let focus_cell = Rc::new(Cell::new(Color::TRANSPARENT));
    let memo_builds = Rc::new(Cell::new(0));

    let mut rt = Runtime::new(
        Probe {
            accent: accent_cell.clone(),
            focus: focus_cell.clone(),
            memo_builds: memo_builds.clone(),
        },
        |s: &Probe, cx: &mut Cx<Probe>| -> El {
            let a = cx.accent();
            let f = cx.focus_color();
            s.accent.set(a);
            s.focus.set(f);
            let builds = s.memo_builds.clone();
            el().size(390.0, 844.0).child(memo("tint-probe", 0u8, move || {
                builds.set(builds.get() + 1);
                el().fill(a)
            }))
        },
        (390.0, 844.0),
        Env::new(false, 3.0),
    );

    rt.frame(0.0);
    assert_eq!(accent_cell.get(), SystemAccent::DEFAULT.accent(false));
    assert_eq!(memo_builds.get(), 1);

    let light_purple = color_from_srgb_rgba(0.686, 0.322, 0.871, 1.0).unwrap();
    let dark_purple = color_from_srgb_rgba(0.749, 0.353, 0.949, 1.0).unwrap();
    let purple = system_accent_from_pair(Some(light_purple), Some(dark_purple)).unwrap();
    rt.set_system_accent(purple);
    rt.frame(0.0);
    assert_eq!(accent_cell.get(), light_purple);
    assert_eq!(focus_cell.get(), purple.focus(false));
    assert_eq!(memo_builds.get(), 2);

    rt.set_system_dark(true);
    rt.frame(0.0);
    assert_eq!(accent_cell.get(), dark_purple);
    assert_eq!(focus_cell.get(), purple.focus(true));
    assert_eq!(memo_builds.get(), 3);
}