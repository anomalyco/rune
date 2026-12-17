//! Deterministic end-to-end virtual-desktop (`--desktop`) tests for combined window frame springs
//! (`Tx::set_window_frame`, `WindowHandle::set_frame`) and `on_frame_landed` (#4737).

use std::sync::{Arc, Mutex};

use super::*;
use crate::{App, AppSpec, El, FrameLanded, SharedWindowSpec, Spring, WindowHandle, WindowOptions, WindowSpec, col, el, tok};

#[derive(Default)]
struct LandState {
    events: Vec<FrameLanded>,
    step: usize,
    chain_target: Option<[f32; 4]>,
}

fn plain_view(_s: &LandState, _: &mut crate::Cx<LandState>) -> El {
    el().key("root").size(100.0, 100.0)
}

fn open_window(app: App<LandState>, handle: Option<WindowHandle>, scale: f32) -> (Window, VirtualDesktop) {
    let mut w = Window::new(WindowSpec::from_app("panel", app), handle, &Args::default(), true, true, scale);
    let desktop = VirtualDesktop::from_script(None, f64::from(scale)).unwrap();
    w.start(&desktop);
    w.advance(0.0);
    (w, desktop)
}

#[test]
fn set_window_frame_animates_all_four_components_and_commits_on_landing_frame() {
    let app = App::new(AppSpec::new("panel", (400.0, 300.0), LandState::default, plain_view))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((100, 100)); __o })
        .on_frame_landed(|s, landed, _tx| {
            s.events.push(landed);
            s.step += 1;
        });
    let (mut w, _desktop) = open_window(app, None, 1.0);
    assert_eq!(w.frame(), [100.0, 100.0, 400.0, 300.0]);

    let target = [700.0, 400.0, 800.0, 600.0];
    w.rt_mut::<LandState>().update(move |_, tx| tx.set_window_frame(target));

    let dt = 1.0 / 60.0;
    let mut intermediate_frames = 0usize;
    let mut landing_step = None;
    for i in 0..480 {
        let commits_before = w.rt_mut::<LandState>().stats.commits;
        w.advance(dt);
        let f = w.frame();
        if f != [100.0, 100.0, 400.0, 300.0] && f != target {
            intermediate_frames += 1;
            // All four components advance together (no edge left behind).
            assert!(f[0] > 100.0 && f[1] > 100.0 && f[2] > 400.0 && f[3] > 300.0, "frame {f:?} sheared at step {i}");
            assert!(w.rt_mut::<LandState>().state.events.is_empty(), "on_frame_landed must not fire mid-flight");
        }
        if !w.rt_mut::<LandState>().state.events.is_empty() {
            assert_eq!(f, target, "hook must fire on the exact frame target lands");
            let commits_after = w.rt_mut::<LandState>().stats.commits;
            assert!(commits_after > commits_before, "hook commit must land on the settling frame");
            landing_step = Some(i);
            break;
        }
    }
    assert!(intermediate_frames >= 5, "expected multi-frame spring move, got {intermediate_frames}");
    assert!(landing_step.is_some(), "spring must settle and fire on_frame_landed");

    // Advance additional idle frames: hook must fire strictly once.
    for _ in 0..20 {
        w.advance(dt);
    }
    assert_eq!(w.rt_mut::<LandState>().state.step, 1);
    assert_eq!(
        w.rt_mut::<LandState>().state.events,
        vec![FrameLanded { frame: target, superseded: false }],
    );
}

#[test]
fn retargeting_mid_flight_reports_superseded_then_landed_exactly_once_each() {
    let app = App::new(AppSpec::new("panel", (400.0, 300.0), LandState::default, plain_view))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((100, 100)); __o })
        .on_frame_landed(|s, landed, _tx| s.events.push(landed));
    let (mut w, _desktop) = open_window(app, None, 1.0);

    let first = [700.0, 400.0, 800.0, 600.0];
    let second = [250.0, 180.0, 520.0, 360.0];
    let dt = 1.0 / 60.0;

    w.rt_mut::<LandState>().update(move |_, tx| tx.set_window_frame(first));
    for _ in 0..6 {
        w.advance(dt);
    }
    let mid = w.frame();
    assert_ne!(mid, [100.0, 100.0, 400.0, 300.0]);
    assert_ne!(mid, first);
    assert!(w.rt_mut::<LandState>().state.events.is_empty());

    // Retarget mid-flight before the first request settles.
    w.rt_mut::<LandState>().update(move |_, tx| tx.set_window_frame(second));
    w.advance(dt);
    assert_eq!(w.rt_mut::<LandState>().state.events.len(), 1);
    assert!(w.rt_mut::<LandState>().state.events[0].superseded);

    for _ in 0..480 {
        w.advance(dt);
    }
    assert_eq!(w.frame(), second);
    let events = &w.rt_mut::<LandState>().state.events;
    assert_eq!(events.len(), 2, "expected superseded + landed, got {events:?}");
    assert!(events[0].superseded);
    assert_eq!(events[1], FrameLanded { frame: second, superseded: false });
}

#[test]
fn tx_instant_and_reduced_motion_snap_and_fire_on_next_frame() {
    let app = App::new(AppSpec::new("panel", (400.0, 300.0), LandState::default, plain_view))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((100, 100)); __o })
        .on_frame_landed(|s, landed, _tx| s.events.push(landed));
    let (mut w, _desktop) = open_window(app, None, 1.0);
    let dt = 1.0 / 60.0;

    // Tx::instant jumps and fires on the next step frame.
    let target_a = [600.0, 300.0, 500.0, 400.0];
    w.rt_mut::<LandState>().update(move |_, tx| {
        tx.instant();
        tx.set_window_frame(target_a);
    });
    w.advance(dt);
    w.advance(dt);
    assert_eq!(w.frame(), target_a);
    assert_eq!(
        w.rt_mut::<LandState>().state.events,
        vec![FrameLanded { frame: target_a, superseded: false }],
    );

    // Reduce Motion snaps even without Tx::instant.
    w.rt_mut::<LandState>().set_system_reduced_motion(true);
    w.advance(dt);
    let target_b = [120.0, 80.0, 460.0, 320.0];
    w.rt_mut::<LandState>().update(move |_, tx| tx.set_window_frame(target_b));
    w.advance(dt);
    w.advance(dt);
    assert_eq!(w.frame(), target_b);
    assert_eq!(
        w.rt_mut::<LandState>().state.events,
        vec![
            FrameLanded { frame: target_a, superseded: false },
            FrameLanded { frame: target_b, superseded: false },
        ],
    );
}

#[test]
fn window_handle_set_frame_honors_custom_spring_none_jump_and_clamping() {
    let handle = WindowHandle::new("panel");
    let app = App::new(AppSpec::new("panel", (400.0, 300.0), LandState::default, plain_view))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((100, 100)); __o })
        .on_frame_landed(|s, landed, _tx| s.events.push(landed));
    let (mut w, desktop) = open_window(app, Some(handle.clone()), 1.0);
    let dt = 1.0 / 60.0;

    // Invalid inputs are silently ignored.
    handle.set_frame([f32::NAN, 0.0, 400.0, 300.0], Some(tok::motion::DEFAULT));
    handle.set_frame([100.0, 100.0, 0.0, 300.0], None);
    w.drain(&desktop, 0.01);
    w.advance(dt);
    assert_eq!(w.frame(), [100.0, 100.0, 400.0, 300.0]);
    assert!(w.rt_mut::<LandState>().state.events.is_empty());

    // Custom spring animates and lands cleanly inside default 1920x1080 virtual desktop.
    handle.set_frame([500.0, 250.0, 640.0, 420.0], Some(Spring::new(0.25, 0.0)));
    w.drain(&desktop, 0.02);
    w.advance(dt);
    w.advance(dt);
    assert_ne!(w.frame(), [500.0, 250.0, 640.0, 420.0], "custom spring moves over frames");
    for _ in 0..180 {
        w.advance(dt);
    }
    assert_eq!(w.frame(), [500.0, 250.0, 640.0, 420.0]);

    // `None` jumps immediately and clamps overflowing target to visible work area [0, 0, 1920, 1080].
    handle.set_frame([1700.0, 900.0, 600.0, 400.0], None);
    w.drain(&desktop, 4.0);
    w.advance(dt);
    w.advance(dt);
    assert_eq!(w.frame(), [1320.0, 680.0, 600.0, 400.0]);
    assert_eq!(
        w.rt_mut::<LandState>().state.events,
        vec![
            FrameLanded { frame: [500.0, 250.0, 640.0, 420.0], superseded: false },
            FrameLanded { frame: [1320.0, 680.0, 600.0, 400.0], superseded: false },
        ],
    );
}

#[test]
fn chaining_next_move_inside_on_frame_landed_sequences_without_timeouts() {
    const STEP1: [f32; 4] = [300.0, 200.0, 500.0, 350.0];
    const STEP2: [f32; 4] = [800.0, 420.0, 620.0, 440.0];
    let app = App::new(AppSpec::new("panel", (400.0, 300.0), || LandState {
        chain_target: Some(STEP2),
        ..Default::default()
    }, plain_view))
    .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((100, 100)); __o })
    .on_frame_landed(|s, landed, tx| {
        s.events.push(landed);
        if !landed.superseded
            && let Some(next) = s.chain_target.take()
        {
            tx.instant();
            tx.set_window_frame(next);
        }
    });
    let (mut w, _desktop) = open_window(app, None, 1.0);
    let dt = 1.0 / 60.0;

    w.rt_mut::<LandState>().update(|_, tx| {
        tx.instant();
        tx.set_window_frame(STEP1);
    });
    for _ in 0..5 {
        w.advance(dt);
    }
    assert_eq!(w.frame(), STEP2);
    assert_eq!(
        w.rt_mut::<LandState>().state.events,
        vec![
            FrameLanded { frame: STEP1, superseded: false },
            FrameLanded { frame: STEP2, superseded: false },
        ],
    );
}

#[test]
fn fit_content_height_stays_silent_while_resize_center_and_noop_frame_notify() {
    fn fit_view(rows: &usize, _: &mut crate::Cx<usize>) -> El {
        col().key("root").w_full()
            .children((0..*rows).map(|i| el().key(format!("r{i}")).size(100.0, 40.0)))
    }
    let log: Arc<Mutex<Vec<FrameLanded>>> = Arc::new(Mutex::new(Vec::new()));
    let log_cb = Arc::clone(&log);
    let spec = WindowSpec::new(
        "fit",
        AppSpec::new("fit", (300.0, 400.0), || 1usize, fit_view),
    )
    .fit_content_height()
    .on_frame_landed(move |_rows, landed, _tx| {
        log_cb.lock().unwrap().push(landed);
    });
    let mut w = Window::new(spec, None, &Args::default(), true, true, 1.0);
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    w.start(&desktop);
    w.advance(0.0);
    let dt = 1.0 / 60.0;

    // Automatic fit_content_height resize must not emit on_frame_landed.
    w.rt_mut::<usize>().update(|rows, _| *rows = 3);
    for _ in 0..120 {
        w.advance(dt);
    }
    assert_eq!(w.frame()[2..4], [300.0, 120.0]);
    assert!(log.lock().unwrap().is_empty(), "automatic fit_content_height must not fire on_frame_landed");

    // Explicit resize_window_instant and center_window notify once each.
    w.rt_mut::<usize>().update(|_, tx| tx.resize_window_instant((360.0, 120.0)));
    w.advance(dt);
    w.advance(dt);
    w.rt_mut::<usize>().update(|_, tx| tx.center_window());
    w.advance(dt);
    w.advance(dt);
    let cur = w.frame();
    // Explicit no-op set_window_frame to the current frame still notifies once (never hangs callers).
    w.rt_mut::<usize>().update(move |_, tx| tx.set_window_frame(cur));
    w.advance(dt);
    w.advance(dt);

    let recorded = log.lock().unwrap().clone();
    assert_eq!(recorded.len(), 3, "expected resize + center + noop notifications: {recorded:?}");
    assert!(recorded.iter().all(|e| !e.superseded));
    assert_eq!(recorded[2].frame, cur);
}

#[test]
fn unset_on_frame_landed_is_zero_cost_and_shared_window_spec_wires_closure() {
    let app = App::new(AppSpec::new("quiet", (300.0, 200.0), LandState::default, plain_view));
    let (mut w, _desktop) = open_window(app, None, 1.0);
    assert!(!w.rt_mut::<LandState>().core().host.has_on_frame_landed);
    w.rt_mut::<LandState>().update(|_, tx| {
        tx.instant();
        tx.set_window_frame([200.0, 150.0, 420.0, 310.0]);
    });
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame(), [200.0, 150.0, 420.0, 310.0]);
    assert!(!w.stale(), "no pending FrameLanded action when hook is unset");

    let shared_seen = Arc::new(Mutex::new(Vec::new()));
    let shared_cb = Arc::clone(&shared_seen);
    let shared_spec = SharedWindowSpec::<()>::new("peer", "Peer", (320.0, 240.0), |_, _| el())
        .on_frame_landed(move |_, landed, _| {
            shared_cb.lock().unwrap().push(landed);
        });
    assert!(shared_spec.on_frame_landed.is_some());
    let shared_state = crate::runtime::SharedState::new(());
    let mut peer_rt = crate::app::shared_runtime::shared_runtime_for_spec(
        &shared_spec,
        shared_state,
        (320.0, 240.0),
        crate::runtime::Env::default(),
        Arc::new(|| {}),
        None,
        true,
    );
    assert!(peer_rt.core().host.has_on_frame_landed);
    let expected = FrameLanded { frame: [40.0, 50.0, 320.0, 240.0], superseded: false };
    assert!(peer_rt.core_mut().push_frame_landed(expected));
    peer_rt.with_driver(&mut |core, app| {
        core.frame(app, 0.0);
    });
    assert_eq!(*shared_seen.lock().unwrap(), vec![expected]);
}