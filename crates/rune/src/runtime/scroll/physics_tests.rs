use std::sync::Arc;

use rune::{
    App, AppSpec, Cx, El, Env, GesturePhase, HostMomentum, HostTrackpadScrollPhysics, OsVersion,
    OverscrollBehavior, Runtime, ScrollMotion, ScrollPhysics, ScrollPhysicsBounds, ScrollSpec,
    SharedScrollPhysics, TouchScrollPhysics, TrackpadScrollPhysics, WheelEvent, col, el,
    os_version, row,
};

use crate::app::shared_runtime::SharedWindowDefaults;
use crate::runtime::scroll_touch::{HOST_REBOUND_OMEGA, rebound_with, rubber_band};

const DT: f64 = 1.0 / 60.0;

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("missing scroll node")
        .id;
    let st = &rt.scroll.scrolls[&id];
    (st.offset, st.x.offset)
}

fn wheel_at(x: f32, y: f32, dx: f32, dy: f32, phase: GesturePhase) -> WheelEvent {
    WheelEvent::new(dx, dy).at(x, y).phase(phase).precise(true)
}

fn wheel(dx: f32, dy: f32, phase: GesturePhase) -> WheelEvent {
    wheel_at(150.0, 150.0, dx, dy, phase)
}

/// Deterministic test law:
/// - stretches linearly by `pull * factor * (view_len / 300.0)` (uses default bisection `unstretch`);
/// - when overscrolled on release, halves displacement each frame until `|disp| <= 1.0`, then lands;
/// - when in bounds with non-zero velocity, steps `10.0` pt in the velocity's direction for 3 frames.
#[derive(Clone, Copy)]
struct StepPhysics {
    factor: f64,
    host: HostMomentum,
    dead_zone: f64,
}

impl StepPhysics {
    const fn new(factor: f64) -> Self {
        Self { factor, host: HostMomentum::Ignore, dead_zone: 0.0 }
    }

    const fn follow(factor: f64, dead_zone: f64) -> Self {
        Self { factor, host: HostMomentum::Follow, dead_zone }
    }
}

impl ScrollPhysics for StepPhysics {
    fn stretch(&self, pull: f64, view_len: f64) -> f64 {
        pull * self.factor * (view_len / 300.0)
    }

    fn release(&self, offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> ScrollMotion {
        let dir = if velocity > 0.0 { 1.0 } else if velocity < 0.0 { -1.0 } else { 0.0 };
        ScrollMotion::new(offset, velocity, bounds).with_data([3.0, dir, 0.0, 0.0])
    }

    fn step(&self, motion: &mut ScrollMotion, _dt: f32) -> (f64, f32, bool) {
        let edge = motion.offset.clamp(0.0, motion.max);
        let disp = motion.offset - edge;
        if disp != 0.0 {
            let next_disp = disp * 0.5;
            if next_disp.abs() <= 1.0 {
                return (edge, 0.0, true);
            }
            return (edge + next_disp, (-next_disp * 10.0) as f32, false);
        }
        let rem = motion.data[0];
        let dir = motion.data[1];
        if rem <= 0.0 || dir == 0.0 {
            return (motion.offset, 0.0, true);
        }
        let next_rem = rem - 1.0;
        motion.data[0] = next_rem;
        let next = (motion.offset + dir * 10.0).clamp(0.0, motion.max);
        let done = next_rem <= 0.0;
        let vel = if done { 0.0 } else { (dir * 600.0) as f32 };
        (next, vel, done)
    }

    fn host_momentum(&self) -> HostMomentum {
        self.host
    }

    fn host_edge_dead_zone(&self) -> f64 {
        self.dead_zone
    }
}

fn make_list_rt(height: f32, physics: SharedScrollPhysics, behavior: OverscrollBehavior) -> Runtime<(f32, SharedScrollPhysics, OverscrollBehavior)> {
    let mut rt = Runtime::new(
        (height, physics, behavior),
        |(h, p, b): &(f32, SharedScrollPhysics, OverscrollBehavior), _: &mut Cx<_>| {
            col().size(300.0, *h).child(
                col()
                    .key("list")
                    .size(300.0, *h)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .overscroll_behavior(*b)
                    .scroll_physics(p.clone())
                    .child(el().w_full().h(3000.0)),
            )
        },
        (300.0, height),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt
}

#[test]
fn custom_scroll_physics_pins_stretch_bounce_catch_and_coast_on_phased_wheel() {
    let physics = SharedScrollPhysics::new(StepPhysics::new(0.25));
    let mut rt = make_list_rt(300.0, physics.clone(), OverscrollBehavior::Auto);
    rt.set_trackpad_momentum(true);
    assert!(rt.wheel_glide(), "smooth mouse-wheel scrolling stays enabled by default");

    // 1. Pull 120 pt past top on a 300 pt viewport -> -30.0 pt.
    rt.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - (-30.0)).abs() < 1e-6);
    assert!(!rt.frame(DT), "held stretched pan must not animate before lift");
    assert!((scroll_offset(&rt, "list").0 - (-30.0)).abs() < 1e-6);

    // 2. Lift -> halves each frame: -15, -7.5, -3.75, -1.875, then 0.0 (done).
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    for expected in [-15.0, -7.5, -3.75, -1.875] {
        assert!(rt.frame(DT), "expected active rebound at {expected}");
        assert!(
            (scroll_offset(&rt, "list").0 - expected).abs() < 1e-6,
            "expected {expected}, got {}",
            scroll_offset(&rt, "list").0
        );
    }
    assert!(!rt.frame(DT), "rebound should finish when |next_disp| <= 1.0");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);

    // 3. Catch mid-rebound: default bisection `unstretch` maps -15.0 -> -60.0; pulling 40 pt more
    //    gives raw -100.0 -> stretched -25.0.
    rt.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!(rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - (-15.0)).abs() < 1e-6);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Began));
    rt.wheel_event(wheel(0.0, 40.0, GesturePhase::Moved));
    assert!(
        (scroll_offset(&rt, "list").0 - (-25.0)).abs() < 1e-5,
        "expected -25.0 after catch + 40 pt pull, got {}",
        scroll_offset(&rt, "list").0
    );
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    for _ in 0..10 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);

    // 4. `view_len` is forwarded to `stretch`: 600 pt viewport doubles the stretch (-60.0 pt).
    let mut tall = make_list_rt(600.0, physics, OverscrollBehavior::Auto);
    tall.set_trackpad_momentum(true);
    tall.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert!((scroll_offset(&tall, "list").0 - (-60.0)).abs() < 1e-6);

    // 5. Fast in-bounds swipe -> exact 3-frame coast: 80 -> 90 -> 100 -> 110 (done).
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!((scroll_offset(&rt, "list").0 - 80.0).abs() < 1e-6);
    assert!(rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - 90.0).abs() < 1e-6);
    assert!(rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - 100.0).abs() < 1e-6);
    assert!(!rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - 110.0).abs() < 1e-6);
}

#[test]
fn custom_scroll_physics_ignores_host_momentum_without_explicit_trackpad_flag() {
    let physics = SharedScrollPhysics::new(StepPhysics::new(0.25));
    let mut rt = make_list_rt(300.0, physics, OverscrollBehavior::Auto);
    // Simulate macOS host defaults: `host_trackpad_momentum = true`, `trackpad_momentum` unset.
    rt.core_mut().apply_trackpad_momentum(None, false);
    rt.core_mut().set_host_trackpad_momentum(true);

    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!((scroll_offset(&rt, "list").0 - 80.0).abs() < 1e-6);

    // Implicit AppKit momentum phase (within MOMENTUM_GAP) and explicit `momentum = true` deltas
    // must both be ignored so the custom coast runs undisturbed.
    rt.wheel_event(wheel(0.0, -500.0, GesturePhase::Began));
    assert!(rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - 90.0).abs() < 1e-6);

    let mut explicit = wheel(0.0, -500.0, GesturePhase::Moved);
    explicit.momentum = true;
    rt.wheel_event(explicit);
    assert!(rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - 100.0).abs() < 1e-6);

    let mut explicit_end = wheel(0.0, 0.0, GesturePhase::Ended);
    explicit_end.momentum = true;
    rt.wheel_event(explicit_end);
    assert!(!rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - 110.0).abs() < 1e-6);
}

#[test]
fn custom_scroll_physics_follows_host_momentum_with_custom_stretch_and_bounce() {
    let physics = SharedScrollPhysics::new(StepPhysics::follow(0.1, 0.0));
    let mut rt = make_list_rt(300.0, physics, OverscrollBehavior::Auto);
    rt.core_mut().apply_trackpad_momentum(None, false);
    rt.core_mut().set_host_trackpad_momentum(true);

    // Custom stretch (0.1 instead of default 1/20 = 0.05) and 0 pt dead zone.
    rt.wheel_event(wheel(0.0, 100.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - (-10.0)).abs() < 1e-6);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    for expected in [-5.0, -2.5, -1.25] {
        assert!(rt.frame(DT));
        assert!((scroll_offset(&rt, "list").0 - expected).abs() < 1e-6);
    }
    assert!(!rt.frame(DT));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);

    // Advance past MOMENTUM_GAP, then swipe in bounds and verify host momentum moves 1:1.
    for _ in 0..4 {
        rt.frame(DT);
    }
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!((scroll_offset(&rt, "list").0 - 80.0).abs() < 1e-6);
    assert!(!rt.frame(DT), "Follow mode must not synthesize an in-bounds coast");

    rt.wheel_event(wheel(0.0, -25.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - 105.0).abs() < 1e-6);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
}

#[test]
fn app_scroll_physics_applies_by_default_el_overrides_and_explicit_opt_out_wins() {
    fn two_lists(vp_physics: &SharedScrollPhysics, _: &mut Cx<SharedScrollPhysics>) -> El {
        row().size(600.0, 300.0).children([
            col()
                .key("a")
                .size(300.0, 300.0)
                .scroll(ScrollSpec::default())
                .child(el().w_full().h(2000.0)),
            col()
                .key("b")
                .size(300.0, 300.0)
                .scroll(ScrollSpec::default())
                .scroll_physics(vp_physics.clone())
                .child(el().w_full().h(2000.0)),
        ])
    }

    let app_p = SharedScrollPhysics::new(StepPhysics::new(0.5));
    let app = App::new(AppSpec::new(
        "sp",
        (600.0, 300.0),
        || SharedScrollPhysics::new(StepPhysics::new(0.25)),
        two_lists,
    ))
    .scroll_physics(app_p.clone());
    assert_eq!(SharedWindowDefaults::from_app(&app).scroll_physics.as_ref(), Some(&app_p));

    let mut rt = app.headless_runtime((600.0, 300.0), Env::new(true, 1.0));
    assert!(rt.trackpad_momentum());
    assert_eq!(rt.scroll_physics().as_ref(), Some(&app_p));
    rt.frame(0.0);

    rt.pointer_move(150.0, 150.0);
    rt.wheel_event(wheel_at(150.0, 150.0, 0.0, 100.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "a").0 - (-50.0)).abs() < 1e-6);
    rt.wheel_event(wheel_at(150.0, 150.0, 0.0, 0.0, GesturePhase::Ended));

    rt.pointer_move(450.0, 150.0);
    rt.wheel_event(wheel_at(450.0, 150.0, 0.0, 100.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "b").0 - (-25.0)).abs() < 1e-6);
    rt.wheel_event(wheel_at(450.0, 150.0, 0.0, 0.0, GesturePhase::Ended));

    // Explicit `trackpad_momentum(false)` wins in either builder order.
    for after in [false, true] {
        let spec = AppSpec::new(
            "sp-off",
            (600.0, 300.0),
            || SharedScrollPhysics::new(StepPhysics::new(0.25)),
            two_lists,
        );
        let app_off = if after {
            App::new(spec).scroll_physics(app_p.clone()).trackpad_momentum(false)
        } else {
            App::new(spec).trackpad_momentum(false).scroll_physics(app_p.clone())
        };
        let mut rt_off = app_off.headless_runtime((600.0, 300.0), Env::new(true, 1.0));
        assert!(!rt_off.trackpad_momentum());
        rt_off.frame(0.0);
        rt_off.pointer_move(150.0, 150.0);
        rt_off.wheel_event(wheel_at(150.0, 150.0, 0.0, 100.0, GesturePhase::Began));
        assert_eq!(scroll_offset(&rt_off, "a").0, 0.0);
        rt_off.wheel_event(wheel_at(150.0, 150.0, 0.0, 0.0, GesturePhase::Ended));
    }
}

#[test]
fn custom_scroll_physics_governs_touch_and_respects_overscroll_none() {
    let physics = SharedScrollPhysics::new(StepPhysics::new(0.25));
    let mut rt = make_list_rt(300.0, physics.clone(), OverscrollBehavior::Auto);
    let start = rt.core_mut().touch_scroll_start(150.0, 150.0);
    let (Some(id), false) = rt.core_mut().touch_scroll_pan(150.0, 150.0, false, start.vertical) else {
        panic!("expected vertical touch scroll viewport");
    };
    rt.core_mut().touch_scroll_move(id, 120.0);
    assert!((scroll_offset(&rt, "list").0 - (-30.0)).abs() < 1e-6);
    rt.core_mut().touch_scroll_end(Some(id), 0.0);
    assert!(rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - (-15.0)).abs() < 1e-6);

    // `OverscrollBehavior::None` keeps clamping flush at 0.0 even with custom physics.
    let mut clamped = make_list_rt(300.0, physics, OverscrollBehavior::None);
    clamped.set_trackpad_momentum(true);
    clamped.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert_eq!(scroll_offset(&clamped, "list").0, 0.0);
    clamped.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!(!clamped.frame(DT));
}

#[test]
fn shipped_presets_match_builtin_laws_and_os_version_is_exported() {
    assert_eq!(SharedScrollPhysics::touch(), SharedScrollPhysics::touch());
    assert_eq!(SharedScrollPhysics::trackpad(), SharedScrollPhysics::trackpad());
    assert_eq!(SharedScrollPhysics::host_trackpad(), SharedScrollPhysics::host_trackpad());
    assert_ne!(SharedScrollPhysics::touch(), SharedScrollPhysics::trackpad());
    assert_ne!(SharedScrollPhysics::trackpad(), SharedScrollPhysics::host_trackpad());

    let arc: Arc<dyn ScrollPhysics> = Arc::new(TouchScrollPhysics);
    let from_arc = SharedScrollPhysics::from_arc(Arc::clone(&arc));
    assert!((from_arc.stretch(-120.0, 300.0) - rubber_band(-120.0, 0.0)).abs() < 1e-12);
    assert!((TouchScrollPhysics.unstretch(TouchScrollPhysics.stretch(-120.0, 300.0), 300.0) + 120.0).abs() < 1e-9);

    let bounds = ScrollPhysicsBounds { max: 1000.0, view_len: 300.0, allow_overscroll: true };
    let mut touch_m = TouchScrollPhysics.release(100.0, 5.0, bounds);
    let (_, tv, tdone) = TouchScrollPhysics.step(&mut touch_m, 1.0 / 60.0);
    assert_eq!(tv, 0.0);
    assert!(tdone, "TouchScrollPhysics stops below 10 pt/s");

    let mut tp_m = TrackpadScrollPhysics.release(100.0, 5.0, bounds);
    let (_, tpv, tpdone) = TrackpadScrollPhysics.step(&mut tp_m, 1.0 / 60.0);
    assert!(tpv > 1.0 && !tpdone, "TrackpadScrollPhysics keeps coasting above 1 pt/s");

    assert_eq!(HostTrackpadScrollPhysics.host_momentum(), HostMomentum::Follow);
    assert_eq!(HostTrackpadScrollPhysics.host_edge_dead_zone(), 10.0);
    assert!((HostTrackpadScrollPhysics.stretch(-120.0, 300.0) - (-6.0)).abs() < 1e-12);
    assert!((HostTrackpadScrollPhysics.unstretch(-6.0, 300.0) - (-120.0)).abs() < 1e-12);
    let mut host_m = HostTrackpadScrollPhysics.release(-6.0, 0.0, bounds);
    let (ho, hv, hdone) = HostTrackpadScrollPhysics.step(&mut host_m, 1.0 / 60.0);
    let (eo, ev) = rebound_with(-6.0, (HOST_REBOUND_OMEGA * 6.0) as f32, 0.0, 1.0 / 60.0, HOST_REBOUND_OMEGA);
    assert!((ho - eo).abs() < 1e-9 && (hv - ev).abs() < 1e-5 && !hdone);

    // Typed state helper on ScrollMotion.
    let mut stateful = ScrollMotion::new(0.0, 0.0, bounds).with_state(41u32);
    assert_eq!(stateful.state::<u32>(), Some(&41));
    *stateful.state_mut::<u32>().expect("u32 state") += 1;
    assert_eq!(stateful.state::<u32>(), Some(&42));

    // Public `rune::os_version` / `rune::OsVersion` re-export.
    let ver: Option<&'static OsVersion> = os_version();
    #[cfg(all(
        any(target_vendor = "apple", windows, unix),
        not(target_arch = "wasm32"),
        not(target_abi = "sim")
    ))]
    assert!(ver.is_some_and(|v| !v.name().is_empty()));
    #[cfg(not(all(
        any(target_vendor = "apple", windows, unix),
        not(target_arch = "wasm32"),
        not(target_abi = "sim")
    )))]
    let _ = ver;
}
