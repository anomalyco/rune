//! Tests for `Runtime` / `RuntimeCore` Tier 1 configuration accessors (`env`, `viewport`,
//! `reduced_motion`, `time_scale`, `transparent`) and Tier 2 latch helpers (`take_copy_request`,
//! `take_shell_request`), verifying invariant preservation alongside `pub(crate)` Tier 1
//! encapsulation (`#4055`).

use super::*;

#[test]
fn env_getter_and_set_system_dark_preserve_dirty_flag_and_disjoint_borrow() {
    fn view(_: &bool, cx: &mut Cx<bool>) -> El {
        el().key(if cx.env().system_dark { "dark" } else { "light" }).size(20.0, 20.0)
    }
    let mut rt = Runtime::new(false, view, (200.0, 120.0), Env::new(true, 2.0));
    assert!(rt.env().system_dark);
    assert_eq!(rt.env().scale, 2.0);
    assert_eq!(rt.core().env().scale, 2.0);

    rt.frame(0.0);
    assert!(!rt.core().commit.dirty);
    assert!(rt.find("dark").is_some());

    // Redundant set_system_dark(true) must not dirty the runtime.
    rt.set_system_dark(true);
    assert!(!rt.core().commit.dirty);
    assert!(rt.env().system_dark);

    // Toggling updates env() immediately and dirties the next commit.
    rt.set_system_dark(false);
    assert!(!rt.env().system_dark);
    assert!(rt.core().commit.dirty);
    rt.frame(0.0);
    assert!(!rt.core().commit.dirty);
    assert!(rt.find("light").is_some());

    // `Env` is `Copy`, so compositors can copy it before taking `&mut rt.state`.
    let env = rt.env();
    let state: &mut bool = &mut rt.state;
    *state = env.system_dark;
    assert!(!rt.state);
    assert_eq!(env.scale, 2.0);
}

#[test]
fn viewport_and_env_scale_stay_synced_across_set_viewport_and_zoom() {
    fn view(zoom: &f32, cx: &mut Cx<f32>) -> El {
        cx.zoom(*zoom);
        el().w_full().h_full()
    }
    let mut rt = Runtime::new(1.0_f32, view, (320.0, 240.0), Env::new(true, 1.0));
    assert_eq!(rt.viewport(), (320.0, 240.0));
    assert_eq!(rt.window_viewport(), (320.0, 240.0));
    assert_eq!(rt.env().scale, 1.0);
    assert_eq!(rt.window_scale(), 1.0);
    assert_eq!(rt.scene.store().pixel_scale(), 1.0);

    rt.frame(0.0);
    assert!(!rt.core().commit.relayout);

    // set_viewport updates viewport, env.scale, scene pixel scale, and marks relayout.
    rt.set_viewport((400.0, 200.0), 2.0);
    assert_eq!(rt.viewport(), (400.0, 200.0));
    assert_eq!(rt.window_viewport(), (400.0, 200.0));
    assert_eq!(rt.env().scale, 2.0);
    assert_eq!(rt.window_scale(), 2.0);
    assert_eq!(rt.scene.store().pixel_scale(), 2.0);
    assert!(rt.core().commit.relayout);

    rt.frame(0.0);
    assert!(!rt.core().commit.relayout);

    // Redundant set_viewport does not mark relayout again.
    rt.set_viewport((400.0, 200.0), 2.0);
    assert!(!rt.core().commit.relayout);

    // Cx::zoom divides viewport() and multiplies env().scale while window_* stays unzoomed.
    rt.update(|z, _| *z = 2.0);
    rt.frame(0.0);
    assert_eq!(rt.window_viewport(), (400.0, 200.0));
    assert_eq!(rt.viewport(), (200.0, 100.0));
    assert_eq!(rt.window_scale(), 2.0);
    assert_eq!(rt.env().scale, 4.0);
    assert_eq!(rt.scene.store().pixel_scale(), 4.0);

    // Resizing while zoomed preserves the zoom ratio across viewport() and env().scale.
    rt.set_viewport((600.0, 300.0), 1.5);
    assert_eq!(rt.window_viewport(), (600.0, 300.0));
    assert_eq!(rt.viewport(), (300.0, 150.0));
    assert_eq!(rt.window_scale(), 1.5);
    assert_eq!(rt.env().scale, 3.0);
    assert_eq!(rt.scene.store().pixel_scale(), 3.0);
    assert!(rt.core().commit.relayout);
}

#[test]
fn reduced_motion_stays_synced_with_scene_across_system_overrides_and_internal_desync() {
    fn view(override_: &Option<bool>, cx: &mut Cx<Option<bool>>) -> El {
        if let Some(on) = *override_ {
            cx.reduced_motion(on);
        }
        el().size(40.0, 40.0)
    }
    let mut rt = Runtime::new(None, view, (100.0, 100.0), Env::default());
    assert!(!rt.system_reduced_motion());
    assert!(!rt.reduced_motion());
    assert!(!rt.scene.store().reduced_motion());

    rt.frame(0.0);
    assert!(!rt.core().commit.dirty);

    // Host preference flips immediately and dirties the commit; effective reduced_motion updates on commit.
    rt.set_system_reduced_motion(true);
    assert!(rt.system_reduced_motion());
    assert!(rt.core().commit.dirty);
    assert!(!rt.reduced_motion());
    assert!(!rt.scene.store().reduced_motion());

    rt.frame(0.0);
    assert!(!rt.core().commit.dirty);
    assert!(rt.reduced_motion());
    assert!(rt.scene.store().reduced_motion());

    // Redundant setter call leaves commit clean.
    rt.set_system_reduced_motion(true);
    assert!(!rt.core().commit.dirty);

    // Per-commit view override overrides effective reduced_motion and Scene without changing host preference.
    rt.update(|o, _| *o = Some(false));
    rt.frame(0.0);
    assert!(rt.system_reduced_motion());
    assert!(!rt.reduced_motion());
    assert!(!rt.scene.store().reduced_motion());

    // Removing the override returns both effective state and Scene to the host preference.
    rt.update(|o, _| *o = None);
    rt.frame(0.0);
    assert!(rt.reduced_motion());
    assert!(rt.scene.store().reduced_motion());

    // Crate-internal desync reconciliation: if internal code mutates `rt.reduced_motion = true`
    // while `Scene` still holds `false`, the next commit asking for `true` still syncs `Scene`.
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!(!rt.reduced_motion() && !rt.scene.store().reduced_motion());
    rt.reduced_motion = true;
    assert!(!rt.scene.store().reduced_motion());
    rt.update(|o, _| *o = Some(true));
    rt.frame(0.0);
    assert!(rt.reduced_motion());
    assert!(rt.scene.store().reduced_motion(), "apply must reconcile Scene even after a stale direct write");

    // Clearing the view override while host preference is false resets both back to false.
    rt.update(|o, _| *o = None);
    rt.frame(0.0);
    assert!(!rt.reduced_motion());
    assert!(!rt.scene.store().reduced_motion());
}

#[test]
fn time_scale_getter_tracks_clamped_cx_scale_and_normalizes_nan() {
    fn view(scale: &Option<f32>, cx: &mut Cx<Option<f32>>) -> El {
        if let Some(k) = *scale {
            cx.time_scale(k);
        }
        el().size(40.0, 40.0)
    }
    let mut rt = Runtime::new(None, view, (100.0, 100.0), Env::default());
    assert_eq!(rt.time_scale(), 1.0);
    rt.frame(0.0);
    assert_eq!(rt.time_scale(), 1.0);

    for (input, expected) in [
        (0.5_f32, 0.5_f32),
        (-3.0, 0.0),
        (f32::NEG_INFINITY, 0.0),
        (16.0, 8.0),
        (f32::INFINITY, 8.0),
        (f32::NAN, 1.0),
        (0.25, 0.25),
    ] {
        rt.update(|s, _| *s = Some(input));
        rt.frame(0.0);
        assert_eq!(rt.time_scale(), expected, "input {input}");
        assert!(rt.time_scale().is_finite(), "input {input} must stay finite");
    }

    // Paused time_scale (0.0) halts animation clock t while advancing unscaled clock.
    rt.update(|s, _| *s = Some(0.0));
    rt.frame(0.0);
    assert_eq!(rt.time_scale(), 0.0);
    let t0 = rt.t;
    let c0 = rt.clock();
    rt.frame(0.25);
    assert_eq!(rt.t, t0);
    assert!((rt.clock() - (c0 + 0.25)).abs() < 1e-9);
}

#[test]
fn transparent_disjoint_borrow_and_tier2_take_request_latches() {
    let mut rt = Runtime::new(0u32, |_: &u32, _| el().size(40.0, 40.0), (100.0, 100.0), Env::default());
    assert!(!rt.transparent());
    assert!(rt.take_copy_request().is_none());
    assert!(rt.take_shell_request().is_none());

    rt.set_transparent(true);
    let transparent = rt.transparent();
    let state: &mut u32 = &mut rt.state;
    *state = u32::from(transparent);
    assert_eq!(rt.state, 1);

    rt.update(|_, tx| {
        tx.copy("copied-via-latch");
        tx.close_window();
    });
    assert_eq!(rt.take_copy_request().as_deref(), Some("copied-via-latch"));
    assert!(rt.take_copy_request().is_none(), "second take must return None");
    assert_eq!(rt.take_shell_request(), Some(Shell::Close));
    assert!(rt.take_shell_request().is_none(), "second take must return None");

    // Crate-internal Tier 1 fields stay aligned with the public accessors.
    assert_eq!(rt.env.scale, rt.env().scale);
    assert_eq!(rt.viewport, rt.viewport());
    assert_eq!(rt.reduced_motion, rt.reduced_motion());
    assert_eq!(rt.time_scale, rt.time_scale());
    assert_eq!(rt.transparent, rt.transparent());
    assert!(rt.wall_start.is_none());
    assert!(rt.copy_request.is_none());
    assert!(rt.shell_request.is_none());
    assert_eq!(rt.scene.store().reduced_motion(), rt.reduced_motion());
}

#[test]
fn safe_area_forwards_runtime_core_and_matches_cx_across_updates() {
    use std::cell::Cell;
    use std::rc::Rc;

    fn view(seen: &Rc<Cell<[f32; 4]>>, cx: &mut Cx<Rc<Cell<[f32; 4]>>>) -> El {
        seen.set(cx.safe_area());
        el().size(390.0, 844.0)
    }

    let seen = Rc::new(Cell::new([-1.0; 4]));
    let mut rt = Runtime::new(seen.clone(), view, (390.0, 844.0), Env::default());
    assert_eq!(rt.safe_area(), [0.0; 4]);
    assert_eq!(rt.core().safe_area(), [0.0; 4]);
    rt.frame(0.0);
    assert_eq!(seen.get(), [0.0; 4]);
    assert!(!rt.core().commit.dirty);

    // Setting insets through Runtime updates immediately and agrees with RuntimeCore and Cx.
    let portrait = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(portrait);
    assert_eq!(rt.safe_area(), portrait);
    assert_eq!(rt.core().safe_area(), portrait);
    assert!(rt.core().commit.dirty);
    rt.frame(0.0);
    assert_eq!(rt.safe_area(), portrait);
    assert_eq!(seen.get(), portrait);
    assert!(!rt.core().commit.dirty);

    // Redundant set_safe_area is a no-op and does not dirty the next commit.
    rt.set_safe_area(portrait);
    assert!(!rt.core().commit.dirty);

    // Rotating to distinct [top, right, bottom, left] insets on RuntimeCore stays in sync.
    let landscape = [4.0, 59.0, 21.0, 12.0];
    rt.core_mut().set_safe_area(landscape);
    assert_eq!(rt.safe_area(), landscape);
    assert_eq!(rt.core().safe_area(), landscape);
    assert!(rt.core().commit.dirty);
    rt.frame(0.0);
    assert_eq!(rt.safe_area(), landscape);
    assert_eq!(seen.get(), landscape);

    // Negative and non-finite inputs clamp to 0.0; the Copy array allows borrowing rt.state next.
    rt.set_safe_area([12.0, -4.0, f32::NAN, f32::INFINITY]);
    assert_eq!(rt.safe_area(), [12.0, 0.0, 0.0, 0.0]);
    assert_eq!(rt.core().safe_area(), [12.0, 0.0, 0.0, 0.0]);
    rt.set_safe_area([0.0, 0.0, 0.0, f32::NEG_INFINITY]);
    let insets = rt.safe_area();
    assert_eq!(insets, [0.0; 4]);
    rt.frame(0.0);
    assert_eq!(rt.safe_area(), [0.0; 4]);
    assert_eq!(seen.get(), insets);
    let state: &mut Rc<Cell<[f32; 4]>> = &mut rt.state;
    assert_eq!(state.get(), insets);
}
