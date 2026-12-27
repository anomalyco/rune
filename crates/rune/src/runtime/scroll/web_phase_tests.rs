use rune::{
    App, AppSpec, Cx, Env, GesturePhase, HostMomentum, HostTrackpadScrollPhysics,
    OverscrollBehavior, Runtime, ScrollPhysics, ScrollPhysicsBounds, ScrollSpec,
    SharedScrollPhysics, WebTrackpadScrollPhysics, WheelEvent, col, el, row,
};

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

fn make_vertical_rt(behavior: OverscrollBehavior) -> Runtime<OverscrollBehavior> {
    let mut rt = Runtime::new(
        behavior,
        |b: &OverscrollBehavior, _: &mut Cx<_>| {
            col().size(300.0, 300.0).child(
                col()
                    .key("list")
                    .size(300.0, 300.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .overscroll_behavior(*b)
                    .child(el().w_full().h(1200.0)),
            )
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt
}

fn make_horizontal_rt() -> Runtime<()> {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<_>| {
            col().size(300.0, 300.0).child(
                row()
                    .key("strip")
                    .size(300.0, 300.0)
                    .scroll_x()
                    .child(el().size(1200.0, 300.0)),
            )
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt
}

fn unphased(dx: f32, dy: f32) -> WheelEvent {
    WheelEvent::new(dx, dy).at(150.0, 150.0).precise(true)
}

#[test]
fn web_trackpad_preset_is_stiffer_than_host_trackpad() {
    assert_eq!(WebTrackpadScrollPhysics.host_momentum(), HostMomentum::Follow);
    assert_eq!(WebTrackpadScrollPhysics.host_edge_dead_zone(), 12.0);
    assert!((WebTrackpadScrollPhysics.stretch(-128.0, 300.0) - (-4.0)).abs() < 1e-12);
    assert!((WebTrackpadScrollPhysics.unstretch(-4.0, 300.0) - (-128.0)).abs() < 1e-12);
    assert!(
        WebTrackpadScrollPhysics.stretch(-128.0, 300.0).abs()
            < HostTrackpadScrollPhysics.stretch(-128.0, 300.0).abs()
    );
    let bounds = ScrollPhysicsBounds { max: 900.0, view_len: 300.0, allow_overscroll: true };
    let mut m = WebTrackpadScrollPhysics.release(-4.0, 0.0, bounds);
    let (next, vel, done) = WebTrackpadScrollPhysics.step(&mut m, DT as f32);
    assert!(!done);
    assert!(next > -4.0 && next < 0.0);
    assert!(vel > 0.0);
}

#[test]
fn web_trackpad_bounce_scopes_to_full_page_macos_and_respects_opt_out() {
    let app = App::new(AppSpec::new("Web", (300.0, 300.0), || (), |_, _| el()));
    assert!(!app.runtime.web_trackpad_bounce);
    let app = app.web_trackpad_bounce(true);
    assert!(app.runtime.web_trackpad_bounce);

    for (requested, full_page, is_mac, disabled, expected) in [
        (false, true, true, false, false),
        (true, false, true, false, false),
        (true, true, false, false, false),
        (true, true, true, true, false),
        (true, true, true, false, true),
    ] {
        let mut rt = make_vertical_rt(OverscrollBehavior::Auto);
        if disabled {
            rt.set_trackpad_momentum(false);
        }
        rt.core_mut().set_web_trackpad_bounce_requested(requested);
        rt.core_mut().apply_web_trackpad_bounce(full_page, is_mac);
        assert_eq!(
            rt.web_trackpad_bounce(),
            expected,
            "requested={requested} full_page={full_page} is_mac={is_mac} disabled={disabled}"
        );
    }
}

#[test]
fn unphased_vertical_swipe_stretches_bounces_on_decay_and_lands_at_zero() {
    let mut rt = make_vertical_rt(OverscrollBehavior::Auto);
    rt.set_web_trackpad_bounce(true);

    // Growing finger pull followed by shrinking browser-momentum tail past the top edge.
    let pull = [20.0_f32, 40.0, 60.0, 50.0, 40.0];
    for dy in pull {
        assert_eq!(rt.web_wheel_event(unphased(0.0, dy)), (true, true));
        rt.frame(DT);
    }
    // 20 + 40 + 60 + 50 + 40 = 210 pt pulled at 1/32 stiffness before the 3rd shrinking sample.
    let before_coast = scroll_offset(&rt, "list").0;
    assert!((before_coast - (-210.0 / 32.0)).abs() < 1e-6, "got {before_coast}");

    // 3rd shrinking sample (30.0) infers momentum, launches the rebound, and suppresses the tail.
    let mut peak = before_coast;
    for dy in [30.0_f32, 20.0, 10.0, 5.0] {
        assert_eq!(rt.web_wheel_event(unphased(0.0, dy)), (true, true));
        rt.frame(DT);
        peak = peak.min(scroll_offset(&rt, "list").0);
    }
    for _ in 0..90 {
        rt.frame(DT);
        peak = peak.min(scroll_offset(&rt, "list").0);
    }
    assert!(peak < before_coast && peak > -40.0, "unexpected peak stretch {peak}");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    assert!(!rt.frame(DT));
}

#[test]
fn unphased_constant_pull_springs_back_after_idle_gap() {
    let mut rt = make_vertical_rt(OverscrollBehavior::Auto);
    rt.set_web_trackpad_bounce(true);

    for _ in 0..3 {
        assert_eq!(rt.web_wheel_event(unphased(0.0, 32.0)), (true, true));
        rt.frame(DT);
    }
    let held = scroll_offset(&rt, "list").0;
    assert!((held - (-3.0)).abs() < 1e-6, "got {held}");
    assert!(rt.wake_deadline().is_some(), "idle expiry deadline must be armed");

    // Step past the 100 ms idle gap and let the critically damped rebound settle to 0.
    let mut min_seen = held;
    for _ in 0..60 {
        rt.frame(DT);
        min_seen = min_seen.min(scroll_offset(&rt, "list").0);
    }
    assert!((min_seen - (-3.0)).abs() < 1e-6, "idle release must not overshoot: {min_seen}");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
}

#[test]
fn unphased_in_bounds_swipe_follows_browser_deltas_without_double_coasting() {
    let mut rt = make_vertical_rt(OverscrollBehavior::Auto);
    rt.set_web_trackpad_bounce(true);

    let deltas = [-20.0_f32, -40.0, -60.0, -50.0, -40.0, -30.0, -20.0, -10.0];
    let expected: f64 = deltas.iter().map(|d| f64::from(-*d)).sum();
    for dy in deltas {
        assert_eq!(rt.web_wheel_event(unphased(0.0, dy)), (true, true));
        rt.frame(DT);
    }
    for _ in 0..30 {
        rt.frame(DT);
    }
    let landed = scroll_offset(&rt, "list").0;
    assert!((landed - expected).abs() < 1e-6, "expected {expected}, got {landed}");
}

#[test]
fn sideways_swipe_at_edge_stays_unclaimed_for_browser_navigation() {
    let mut h_rt = make_horizontal_rt();
    h_rt.set_web_trackpad_bounce(true);
    // Outward pull at left edge (x == 0) stays unclaimed for browser Back/Forward.
    assert_eq!(h_rt.web_wheel_event(unphased(40.0, 0.0)), (false, false));
    assert_eq!(scroll_offset(&h_rt, "strip").1, 0.0);

    // Reversing inward after the idle gap scrolls normally and is claimed.
    for _ in 0..10 {
        h_rt.frame(DT);
    }
    assert_eq!(h_rt.web_wheel_event(unphased(-40.0, 0.0)), (true, true));
    assert!((scroll_offset(&h_rt, "strip").1 - 40.0).abs() < 1e-6);

    // Sideways swipe over a vertical-only list is also left to the browser.
    let mut v_rt = make_vertical_rt(OverscrollBehavior::Auto);
    v_rt.set_web_trackpad_bounce(true);
    assert_eq!(v_rt.web_wheel_event(unphased(40.0, 0.0)), (false, false));
    assert_eq!(scroll_offset(&v_rt, "list").0, 0.0);
}

#[test]
fn explicit_phased_web_wheel_event_drives_stretch_and_bounce_directly() {
    let mut rt = make_vertical_rt(OverscrollBehavior::Auto);
    rt.set_trackpad_momentum(true);
    rt.core_mut().set_host_trackpad_momentum(true);
    rt.set_scroll_physics(Some(SharedScrollPhysics::web_trackpad()));

    assert_eq!(
        rt.web_wheel_event(unphased(0.0, 64.0).phase(GesturePhase::Began)),
        (true, true)
    );
    assert!((scroll_offset(&rt, "list").0 - (-2.0)).abs() < 1e-6);
    assert_eq!(
        rt.web_wheel_event(unphased(0.0, 0.0).phase(GesturePhase::Ended)),
        (true, true)
    );
    for _ in 0..60 {
        rt.frame(DT);
    }
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
}
