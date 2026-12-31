//! Unit and headless integration tests for shared secondary window `vsync`, `ambient_fps`, and
//! `unfocused_fps` propagation/override and frame observability hooks (`on_frame_encoded`,
//! `on_frame_presented`, `on_frame_drawn`, `on_frame_stage`).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use super::{SharedFrameConfig, take_shared_frame_config};
use crate::app::Shared;
use crate::frame::encoded::FrameReports;
use crate::frame::presented::FramePresentReports;
use crate::frame::stage::StageGuard;
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
use crate::runtime::{Env, Runtime, SharedState};
use crate::window::host::app::{TypedWindowApp, WindowApp};
use crate::{App, AppSpec, Cx, El, FrameOutcome, FrameStage, SharedWindowSpec, StageBoundary, el};

fn unit_view(_: &(), _: &mut Cx<()>) -> El {
    el().size(40.0, 20.0)
}

#[test]
fn shared_window_spec_with_vsync_and_frame_hooks_is_send_even_for_non_send_state() {
    fn assert_send<T: Send + 'static>(_: T) {}

    fn non_send_view(_: &Rc<Cell<u32>>, _: &mut Cx<Rc<Cell<u32>>>) -> El {
        el().size(40.0, 20.0)
    }

    let spec = SharedWindowSpec::new("inspector", "Inspector", (200.0, 120.0), non_send_view)
        .present_mode(rune_gpu::PresentMode::Mailbox)
        .vsync(false)
        .ambient_fps(30.0)
        .unfocused_fps(15.0)
        .on_frame_encoded(|_| {})
        .on_frame_presented(|_| {})
        .on_frame_drawn(|_| {})
        .on_frame_stage(|_| {});
    assert_send(spec);
}

#[test]
fn shared_window_vsync_inherits_primary_app_and_allows_per_window_override() {
    let app_default = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view));
    let app_no_vsync = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view)).vsync(false);
    let app_re_enabled = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view))
        .vsync(false)
        .vsync(true);

    let defaults_on = SharedWindowDefaults::from_app(&app_default);
    let defaults_off = SharedWindowDefaults::from_app(&app_no_vsync);
    let defaults_re_enabled = SharedWindowDefaults::from_app(&app_re_enabled);

    assert!(defaults_on.vsync, "primary App defaults to vsync = true");
    assert!(!defaults_off.vsync, "SharedWindowDefaults must capture App::vsync(false)");
    assert!(defaults_re_enabled.vsync, "SharedWindowDefaults must capture re-enabled App::vsync(true)");

    // Inherit primary App::vsync(true) when SharedWindowSpec::vsync is unset.
    let mut spec = SharedWindowSpec::new("s1", "S1", (100.0, 80.0), unit_view);
    assert!(take_shared_frame_config(&mut spec, &defaults_on, "s1").vsync);

    // Inherit primary App::vsync(false) when SharedWindowSpec::vsync is unset.
    let mut spec = SharedWindowSpec::new("s2", "S2", (100.0, 80.0), unit_view);
    assert!(
        !take_shared_frame_config(&mut spec, &defaults_off, "s2").vsync,
        "shared window must inherit App::vsync(false) from primary app"
    );

    // Per-window override: disable vsync on a shared window even when primary has vsync(true).
    let mut spec = SharedWindowSpec::new("s3", "S3", (100.0, 80.0), unit_view).vsync(false);
    assert!(
        !take_shared_frame_config(&mut spec, &defaults_on, "s3").vsync,
        "SharedWindowSpec::vsync(false) must override primary vsync(true)"
    );

    // Per-window override: enable vsync on a shared window even when primary has vsync(false).
    let mut spec = SharedWindowSpec::new("s4", "S4", (100.0, 80.0), unit_view).vsync(true);
    assert!(
        take_shared_frame_config(&mut spec, &defaults_off, "s4").vsync,
        "SharedWindowSpec::vsync(true) must override primary vsync(false)"
    );
}

#[test]
fn shared_window_ambient_and_unfocused_fps_inherit_primary_and_allow_override() {
    use std::time::Duration;
    use crate::app::ambient_period_from_fps;

    let default_values = SharedWindowDefaults::default();
    assert_eq!(default_values.ambient_period, None);
    assert_eq!(default_values.unfocused_period, None);

    let app_default = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view));
    let defaults_none = SharedWindowDefaults::from_app(&app_default);
    assert_eq!(defaults_none.ambient_period, None);
    assert_eq!(defaults_none.unfocused_period, None);

    let mut plain = SharedWindowSpec::new("s1", "S1", (100.0, 80.0), unit_view);
    let plain_cfg = take_shared_frame_config(&mut plain, &defaults_none, "s1");
    assert_eq!(plain_cfg.ambient_period, None);
    assert_eq!(plain_cfg.unfocused_period, None);

    let p60 = ambient_period_from_fps(60.0);
    let p30 = ambient_period_from_fps(30.0);
    let p20 = ambient_period_from_fps(20.0);
    let p15 = ambient_period_from_fps(15.0);
    let p1 = Some(Duration::from_secs(1));
    assert_eq!(p30, Some(Duration::from_secs_f64(1.0 / 30.0)));
    assert_eq!(p15, Some(Duration::from_secs_f64(1.0 / 15.0)));

    // Inherit primary App::ambient_fps and App::unfocused_fps when SharedWindowSpec leaves them unset.
    let app_capped = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view))
        .ambient_fps(30.0)
        .unfocused_fps(15.0);
    let defaults_capped = SharedWindowDefaults::from_app(&app_capped);
    assert_eq!(defaults_capped.ambient_period, p30);
    assert_eq!(defaults_capped.unfocused_period, p15);

    let mut inherited = SharedWindowSpec::new("s2", "S2", (100.0, 80.0), unit_view);
    let inherited_cfg = take_shared_frame_config(&mut inherited, &defaults_capped, "s2");
    assert_eq!(inherited_cfg.ambient_period, p30);
    assert_eq!(inherited_cfg.unfocused_period, p15);

    // Clearing caps on primary App resets inherited defaults back to None.
    let app_cleared = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view))
        .ambient_fps(30.0)
        .ambient_fps(0.0)
        .unfocused_fps(15.0)
        .unfocused_fps(0.0);
    let defaults_cleared = SharedWindowDefaults::from_app(&app_cleared);
    assert_eq!(defaults_cleared.ambient_period, None);
    assert_eq!(defaults_cleared.unfocused_period, None);

    // Per-window overrides replace inherited caps (including independently per field).
    let mut partial = SharedWindowSpec::new("s3", "S3", (100.0, 80.0), unit_view).ambient_fps(60.0);
    let partial_cfg = take_shared_frame_config(&mut partial, &defaults_capped, "s3");
    assert_eq!(partial_cfg.ambient_period, p60);
    assert_eq!(partial_cfg.unfocused_period, p15);

    let mut both = SharedWindowSpec::new("s4", "S4", (100.0, 80.0), unit_view)
        .ambient_fps(60.0)
        .unfocused_fps(20.0);
    let both_cfg = take_shared_frame_config(&mut both, &defaults_none, "s4");
    assert_eq!(both_cfg.ambient_period, p60);
    assert_eq!(both_cfg.unfocused_period, p20);

    // Positive sub-1 Hz clamps to 1 Hz, matching App and WindowSpec.
    let mut clamped = SharedWindowSpec::new("s5", "S5", (100.0, 80.0), unit_view)
        .ambient_fps(0.25)
        .unfocused_fps(1e-38);
    let clamped_cfg = take_shared_frame_config(&mut clamped, &defaults_none, "s5");
    assert_eq!(clamped_cfg.ambient_period, p1);
    assert_eq!(clamped_cfg.unfocused_period, p1);

    // Non-positive, non-finite, or overflowing rates explicitly override inherited caps to None.
    for raw in [0.0, -0.0, -30.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
        let mut uncapped = SharedWindowSpec::new("s6", "S6", (100.0, 80.0), unit_view)
            .ambient_fps(raw)
            .unfocused_fps(raw);
        let uncapped_cfg = take_shared_frame_config(&mut uncapped, &defaults_capped, "s6");
        assert_eq!(uncapped_cfg.ambient_period, None, "raw={raw:?} must override inherited ambient_period to None");
        assert_eq!(uncapped_cfg.unfocused_period, None, "raw={raw:?} must override inherited unfocused_period to None");
    }

    // Dynamic promotion (Owned -> Shared via Tx::open_shared_window) retains primary pacing defaults.
    let dyn_app = App::new(AppSpec::new("dyn", (120.0, 80.0), || (), unit_view))
        .ambient_fps(30.0)
        .unfocused_fps(15.0);
    let mut dyn_primary = TypedWindowApp::from_app(dyn_app, Arc::new(|| {}));
    dyn_primary.rt.update(|_, tx| {
        tx.open_shared_window(SharedWindowSpec::new("popup", "Popup", (80.0, 60.0), unit_view));
    });
    let pending = dyn_primary.take_pending_shared_windows();
    assert_eq!(pending.len(), 1);
    let promoted_defaults = match &dyn_primary.rt {
        HostRuntime::Shared(s) => s.shared.defaults_clone::<SharedWindowDefaults>(),
        _ => panic!("expected primary to promote to HostRuntime::Shared"),
    };
    assert_eq!(promoted_defaults.ambient_period, p30);
    assert_eq!(promoted_defaults.unfocused_period, p15);
}

#[test]
fn shared_window_on_frame_drawn_runs_via_typed_window_app_with_window_key_and_shared_state() {
    struct State {
        count: u32,
    }

    fn main_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("main-root").size(120.0, 80.0)
    }

    fn insp_view(s: &State, _: &mut Cx<State>) -> El {
        el().key(format!("insp-count-{}", s.count)).size(100.0, 60.0)
    }

    let primary_rt = Runtime::new(State { count: 42 }, main_view, (120.0, 80.0), Env::default());
    let shared_state = SharedState::empty();
    let defaults = SharedWindowDefaults::default();
    let mut primary_host = HostRuntime::from_owned_with_shared(
        Box::new(primary_rt),
        Rc::clone(&shared_state),
        Arc::new(|| {}),
        defaults.clone(),
    );

    let observed = Arc::new(Mutex::new(Vec::new()));
    let observed_hook = Arc::clone(&observed);
    let mut spec = SharedWindowSpec::new("inspector", "Inspector", (100.0, 60.0), insp_view)
        .on_frame_drawn(move |rt| {
            let key = rt.window_key().map(str::to_owned);
            let count = rt.state.count;
            let has_el = rt.find(&format!("insp-count-{count}")).is_some();
            observed_hook.lock().unwrap().push((key, count, has_el));
        });

    let SharedFrameConfig { on_frame_drawn, .. } =
        take_shared_frame_config(&mut spec, &defaults, "inspector");
    assert!(on_frame_drawn.is_some(), "on_frame_drawn hook must be wired from SharedWindowSpec");

    let shared_rt = shared_runtime_for_spec(
        &spec,
        Rc::clone(&shared_state),
        (100.0, 60.0),
        Env::default(),
        Arc::new(|| {}),
        None,
        false,
    );
    let mut typed = TypedWindowApp {
        rt: HostRuntime::Shared(shared_rt),
        shared: Arc::new(Shared::default()),
        shared_waker: Arc::new(|| {}),
        shared_defaults: Some(defaults),
        comp: None,
        on_frame_drawn,
        on_close_request: None,
        on_quit_request: None,
        on_quit_key: None,
        on_open_failed: None,
        on_close: None,
        on_rest: None,
        on_memory_warning: None,
        on_active_trim: None,
        on_quit: None,
        on_quit_cleanup: None,
        keep_visible_during_quit_cleanup: false,
        on_reopen: None,
        on_power: None,
        on_clipboard_change: None,
        on_active_space: None,
        on_open_args: None,
        on_spotlight_open: None, on_share: None, on_services: Default::default(),
        on_window_event: None,
        on_geometry: None,
        on_placement: None,
        on_edr: None,
        turn_scope: None,
        turn_scope_key: None,
        keep_layout: None,
        kept_layout: None,
        remote_notifications: None,
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        dev_state: None,
    };

    // Build initial frame and invoke inspect_frame just as desktop GPU/CPU/resize-sync hosts do.
    typed.with_driver(&mut |core, app| {
        core.frame(app, 0.0);
    });
    typed.inspect_frame();

    // Mutate shared state from the primary window and verify inspect_frame sees the updated state
    // and leaves SharedState cleanly restored.
    primary_host.update(|s, _| {
        s.count = 99;
    });
    typed.with_driver(&mut |core, app| {
        core.frame(app, 1.0 / 60.0);
    });
    typed.inspect_frame();

    let log = observed.lock().unwrap();
    assert_eq!(
        *log,
        vec![
            (Some("inspector".to_owned()), 42, true),
            (Some("inspector".to_owned()), 99, true),
        ],
        "on_frame_drawn must run for shared windows with window_key, shared state, and elements"
    );
    drop(log);

    // State remains intact in SharedState after inspect_frame finishes.
    primary_host.with_state_ref(|s| assert_eq!(s.count, 99));
}

#[test]
fn shared_window_frame_hooks_tag_window_key_correlate_seq_and_stay_zero_cost_when_unset() {
    let defaults = SharedWindowDefaults::default();

    // Unset hooks must leave every optional hook empty (zero-cost fast path).
    let mut plain = SharedWindowSpec::new("plain", "Plain", (100.0, 60.0), unit_view);
    let plain_cfg = take_shared_frame_config(&mut plain, &defaults, "plain");
    assert!(plain_cfg.on_frame_drawn.is_none());
    assert!(plain_cfg.on_frame_encoded.is_none());
    assert!(plain_cfg.on_frame_presented.is_none());
    assert!(!plain_cfg.observability.wants_stages());

    let encoded_log = Arc::new(Mutex::new(Vec::new()));
    let presented_log = Arc::new(Mutex::new(Vec::new()));
    let stage_log = Arc::new(Mutex::new(Vec::new()));

    let enc = Arc::clone(&encoded_log);
    let pres = Arc::clone(&presented_log);
    let stg = Arc::clone(&stage_log);

    let mut spec = SharedWindowSpec::new("inspector", "Inspector", (100.0, 60.0), unit_view)
        .on_frame_encoded(move |f| {
            enc.lock().unwrap().push((f.seq(), f.outcome(), f.window().map(str::to_owned)));
        })
        .on_frame_presented(move |p| {
            pres.lock().unwrap().push((p.seq(), p.window().map(str::to_owned), p.presented_at().is_some()));
        })
        .on_frame_stage(move |e| {
            stg.lock().unwrap().push((e.seq(), e.window().map(str::to_owned), e.stage(), e.boundary()));
        });

    let cfg = take_shared_frame_config(&mut spec, &defaults, "inspector");
    assert!(cfg.observability.wants_stages());

    let mut frame_presented = FramePresentReports::new(cfg.on_frame_presented, Some("inspector"));
    assert!(frame_presented.wanted());
    let mut frame_reports = FrameReports::with_presented_seq(
        cfg.on_frame_encoded,
        frame_presented.wanted() || cfg.observability.wants_stages(),
        Some("inspector"),
    );
    assert!(frame_reports.wanted());

    let started = crate::time::now();
    let seq = frame_reports.next_seq();
    assert_eq!(seq, Some(0));
    {
        let _guard = cfg.observability.scope_stages(seq);
        let _redraw = StageGuard::enter(FrameStage::Redraw);
    }
    let at = frame_reports.stamp();
    let drawn_seq = frame_reports.drawn(at, None, started, 0.5);
    assert_eq!(drawn_seq, Some(0));

    frame_presented.push_pending(1, 0);
    frame_presented.apply_completions([(1, Some(crate::time::now()))]);

    assert_eq!(
        *encoded_log.lock().unwrap(),
        vec![(0, FrameOutcome::Drawn, Some("inspector".to_owned()))]
    );
    assert_eq!(
        *presented_log.lock().unwrap(),
        vec![(0, Some("inspector".to_owned()), true)]
    );
    assert_eq!(
        *stage_log.lock().unwrap(),
        vec![
            (Some(0), Some("inspector".to_owned()), FrameStage::Redraw, StageBoundary::Begin),
            (Some(0), Some("inspector".to_owned()), FrameStage::Redraw, StageBoundary::End),
        ]
    );
}

#[test]
fn shared_window_headless_and_desktop_report_on_frame_encoded_and_on_frame_stage() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::app::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-shared-frame-hooks-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Headless `--window inspector` reports both `on_frame_encoded` and `on_frame_stage`
    //    for the shared secondary window with its window key.
    let snap = dir.join("inspector.png");
    let enc_events = Arc::new(Mutex::new(Vec::new()));
    let stage_events = Arc::new(Mutex::new(Vec::new()));
    let enc_hook = Arc::clone(&enc_events);
    let stage_hook = Arc::clone(&stage_events);

    let mut app = App::new(AppSpec::new("Main", (120.0, 80.0), || (), unit_view));
    let _insp = app.shared_window(
        SharedWindowSpec::new("inspector", "Inspector", (100.0, 60.0), unit_view)
            .on_frame_encoded(move |f| {
                enc_hook.lock().unwrap().push((f.seq(), f.outcome(), f.window().map(str::to_owned)));
            })
            .on_frame_stage(move |e| {
                if e.boundary() == StageBoundary::End {
                    stage_hook.lock().unwrap().push((e.seq(), e.window().map(str::to_owned), e.stage()));
                }
            }),
    );

    let args = [
        "--window", "inspector",
        "--at", "0.05",
        "--fps", "30",
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
    ];
    app.args(args.map(String::from)).try_run().unwrap();

    let encoded = enc_events.lock().unwrap();
    assert!(!encoded.is_empty(), "shared window must report frames to on_frame_encoded in headless");
    for (i, (seq, outcome, win)) in encoded.iter().enumerate() {
        assert_eq!((*seq, *outcome, win.as_deref()), (i as u64, FrameOutcome::Drawn, Some("inspector")));
    }
    let stages = stage_events.lock().unwrap();
    assert!(
        stages.iter().any(|(seq, win, st)| *seq == Some(0) && win.as_deref() == Some("inspector") && *st == FrameStage::Redraw),
        "shared window must report FrameStage::Redraw to on_frame_stage: {stages:?}"
    );

    // 2. Virtual desktop (`--desktop`) reports `on_frame_encoded` independently for both primary
    //    and shared secondary windows, each tagged with its own window key.
    let backdrop = dir.join("backdrop.png");
    crate::tooling::test_png::RgbaImage::from_pixel(160, 120, [48, 48, 48, 255]).save(&backdrop).unwrap();
    let desktop_snap = dir.join("desktop.png");

    let main_enc = Arc::new(Mutex::new(Vec::new()));
    let insp_enc = Arc::new(Mutex::new(Vec::new()));
    let main_hook = Arc::clone(&main_enc);
    let insp_hook = Arc::clone(&insp_enc);

    let mut desktop_app = App::new(AppSpec::new("Main", (60.0, 40.0), || (), unit_view))
        .on_frame_encoded(move |f| {
            main_hook.lock().unwrap().push((f.seq(), f.window().map(str::to_owned)));
        });
    let _insp2 = desktop_app.shared_window(
        SharedWindowSpec::new("inspector", "Inspector", (60.0, 40.0), unit_view)
            .on_frame_encoded(move |f| {
                insp_hook.lock().unwrap().push((f.seq(), f.window().map(str::to_owned)));
            }),
    );

    let desktop_args = [
        "--desktop", backdrop.to_str().unwrap(),
        "--at", "0.05",
        "--fps", "30",
        "--scale", "1",
        "--snap", desktop_snap.to_str().unwrap(),
    ];
    desktop_app.args(desktop_args.map(String::from)).try_run().unwrap();

    let main_frames = main_enc.lock().unwrap();
    let insp_frames = insp_enc.lock().unwrap();
    assert!(!main_frames.is_empty(), "primary window must report frames in --desktop");
    assert!(!insp_frames.is_empty(), "shared secondary window must report frames in --desktop");
    assert!(main_frames.iter().all(|(_, w)| w.as_deref() == Some("main")));
    assert!(insp_frames.iter().all(|(_, w)| w.as_deref() == Some("inspector")));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn shared_window_typed_window_app_inherits_turn_scope_with_key_on_startup_and_dynamic_open() {
    #[derive(Default)]
    struct Log {
        events: Vec<(char, Option<String>)>,
        active: Option<String>,
        depth: usize,
    }

    fn enter(s: &mut Log, key: Option<&str>) {
        assert_eq!(s.depth, 0, "native turn_scope must never nest");
        s.depth += 1;
        s.active = key.map(str::to_owned);
        s.events.push(('E', key.map(str::to_owned)));
    }

    fn leave(s: &mut Log, key: Option<&str>) {
        assert_eq!(s.depth, 1);
        assert_eq!(s.active.as_deref(), key);
        s.depth -= 1;
        s.active = None;
        s.events.push(('L', key.map(str::to_owned)));
    }

    fn scoped_view(s: &Log, _: &mut Cx<Log>) -> El {
        let k = s.active.as_deref().expect("view runs inside turn_scope");
        el().key(format!("scoped-{k}")).size(60.0, 40.0)
    }

    // 1. Startup App::shared_window inherits turn_scope_with_key through SharedState.
    let mut app = App::new(AppSpec::new("Main", (120.0, 80.0), Log::default, scoped_view))
        .turn_scope_with_key(enter, leave);
    let _handle = app.shared_window(SharedWindowSpec::new("inspector", "Inspector", (100.0, 60.0), scoped_view));
    let shared_state = Rc::clone(app.shared_state.as_ref().expect("shared_state allocated"));
    let secondary_any = app.windows.pop().expect("shared window spec");
    let (secondary_spec, _secondary_handle) = secondary_any.into_shared_spec::<Log>().ok().unwrap();

    let mut primary = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let mut secondary = TypedWindowApp::from_shared_spec(secondary_spec, Rc::clone(&shared_state), Arc::new(|| {}));

    // Primary turn enters with Some("main") and leaves with Some("main").
    assert!(primary.enter_turn());
    primary.with_driver(&mut |core, driver| { core.frame(driver, 0.0); });
    primary.leave_turn();

    // Shared secondary turn inherits turn_scope and enters/leaves with Some("inspector").
    assert!(secondary.enter_turn(), "shared secondary TypedWindowApp must inherit turn_scope");
    secondary.with_driver(&mut |core, driver| { core.frame(driver, 0.0); });
    secondary.leave_turn();

    shared_state.borrow().events.as_slice().iter().for_each(|_| {});
    assert_eq!(
        shared_state.borrow().events,
        vec![
            ('E', Some("main".to_owned())),
            ('L', Some("main".to_owned())),
            ('E', Some("inspector".to_owned())),
            ('L', Some("inspector".to_owned())),
        ]
    );
    assert_eq!(shared_state.borrow().depth, 0);
    assert!(shared_state.borrow().active.is_none());

    // 2. Dynamic Tx::open_shared_window promotion from Owned -> Shared also propagates turn_scope.
    let dyn_app = App::new(AppSpec::new("Dyn", (120.0, 80.0), Log::default, scoped_view))
        .turn_scope_with_key(enter, leave);
    let mut dyn_primary = TypedWindowApp::from_app(dyn_app, Arc::new(|| {}));
    assert!(dyn_primary.enter_turn());
    dyn_primary.rt.update(|_, tx| {
        tx.open_shared_window(SharedWindowSpec::new("popup", "Popup", (80.0, 60.0), scoped_view));
    });
    dyn_primary.leave_turn();

    let pending = dyn_primary.take_pending_shared_windows();
    assert_eq!(pending.len(), 1);
    let promoted_shared = match &dyn_primary.rt {
        HostRuntime::Shared(s) => Rc::clone(&s.shared),
        _ => panic!("expected primary to promote to HostRuntime::Shared"),
    };
    let (popup_spec, _) = pending.into_iter().next().unwrap().into_shared_spec::<Log>().ok().unwrap();
    let mut popup = TypedWindowApp::from_shared_spec(popup_spec, Rc::clone(&promoted_shared), Arc::new(|| {}));
    assert!(popup.enter_turn(), "dynamically opened shared window must inherit turn_scope");
    popup.with_driver(&mut |core, driver| { core.frame(driver, 0.0); });
    popup.leave_turn();

    assert_eq!(
        promoted_shared.borrow().events,
        vec![
            ('E', Some("main".to_owned())),
            ('L', Some("main".to_owned())),
            ('E', Some("popup".to_owned())),
            ('L', Some("popup".to_owned())),
        ]
    );
}

#[test]
fn shared_window_present_mode_inherits_primary_app_and_respects_vsync_last_call_wins() {
    use rune_gpu::PresentMode::{AutoNoVsync, FifoRelaxed, Immediate, Mailbox};

    let app_mailbox = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view))
        .present_mode(Mailbox);
    let app_immediate = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view))
        .present_mode(Immediate);
    let app_cleared = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view))
        .present_mode(Mailbox)
        .vsync(false);

    let defaults_mailbox = SharedWindowDefaults::from_app(&app_mailbox);
    assert_eq!(defaults_mailbox.present_mode, Some(Mailbox));
    assert!(defaults_mailbox.vsync);

    let defaults_immediate = SharedWindowDefaults::from_app(&app_immediate);
    assert_eq!(defaults_immediate.present_mode, Some(Immediate));
    assert!(!defaults_immediate.vsync);

    let defaults_cleared = SharedWindowDefaults::from_app(&app_cleared);
    assert_eq!(defaults_cleared.present_mode, None);
    assert!(!defaults_cleared.vsync);

    // Unset child inherits primary present_mode and vsync.
    let mut s1 = SharedWindowSpec::new("s1", "S1", (100.0, 80.0), unit_view);
    let c1 = take_shared_frame_config(&mut s1, &defaults_mailbox, "s1");
    assert_eq!((c1.vsync, c1.present_mode), (true, Some(Mailbox)));

    let mut s2 = SharedWindowSpec::new("s2", "S2", (100.0, 80.0), unit_view);
    let c2 = take_shared_frame_config(&mut s2, &defaults_immediate, "s2");
    assert_eq!((c2.vsync, c2.present_mode), (false, Some(Immediate)));

    // Calling `.vsync(bool)` on the child clears inherited primary `present_mode`.
    let mut s3 = SharedWindowSpec::new("s3", "S3", (100.0, 80.0), unit_view).vsync(true);
    let c3 = take_shared_frame_config(&mut s3, &defaults_mailbox, "s3");
    assert_eq!((c3.vsync, c3.present_mode), (true, None));

    let mut s4 = SharedWindowSpec::new("s4", "S4", (100.0, 80.0), unit_view).vsync(false);
    let c4 = take_shared_frame_config(&mut s4, &defaults_mailbox, "s4");
    assert_eq!((c4.vsync, c4.present_mode), (false, None));

    // Explicit child `.present_mode(...)` overrides primary and updates `vsync` (last call wins).
    let mut s5 = SharedWindowSpec::new("s5", "S5", (100.0, 80.0), unit_view)
        .vsync(false)
        .present_mode(FifoRelaxed);
    let c5 = take_shared_frame_config(&mut s5, &defaults_cleared, "s5");
    assert_eq!((c5.vsync, c5.present_mode), (true, Some(FifoRelaxed)));

    let mut s6 = SharedWindowSpec::new("s6", "S6", (100.0, 80.0), unit_view)
        .present_mode(AutoNoVsync);
    let c6 = take_shared_frame_config(&mut s6, &defaults_mailbox, "s6");
    assert_eq!((c6.vsync, c6.present_mode), (false, Some(AutoNoVsync)));

    // retain_large_damage defaults false, inherits from primary App, and can be overridden per window.
    assert!(!defaults_mailbox.retain_large_damage);
    let app_large = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view)).retain_large_damage(true);
    let defaults_large = SharedWindowDefaults::from_app(&app_large);
    assert!(defaults_large.retain_large_damage);
    let mut s7 = SharedWindowSpec::new("s7", "S7", (100.0, 80.0), unit_view);
    assert!(take_shared_frame_config(&mut s7, &defaults_large, "s7").retain_large_damage);
    let mut s8 = SharedWindowSpec::new("s8", "S8", (100.0, 80.0), unit_view).retain_large_damage(false);
    assert!(!take_shared_frame_config(&mut s8, &defaults_large, "s8").retain_large_damage);
    let mut s9 = SharedWindowSpec::new("s9", "S9", (100.0, 80.0), unit_view).retain_large_damage(true);
    assert!(take_shared_frame_config(&mut s9, &defaults_mailbox, "s9").retain_large_damage);

    let mut s7 = SharedWindowSpec::new("s7", "S7", (100.0, 80.0), unit_view)
        .present_mode(Mailbox)
        .vsync(false);
    let c7 = take_shared_frame_config(&mut s7, &defaults_mailbox, "s7");
    assert_eq!((c7.vsync, c7.present_mode), (false, None));
}

#[test]
fn shared_window_rest_after_inherits_primary_and_allows_override() {
    use std::time::Duration;
    use crate::WindowOptions;
    use crate::window::rest::REST_AFTER;

    let ten_s = Duration::from_secs(10);
    let five_s = Duration::from_secs(5);
    let default_app = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view));
    let long_app = App::new(AppSpec::new("main", (200.0, 120.0), || (), unit_view)).rest_after(ten_s);

    let defaults_default = SharedWindowDefaults::from_app(&default_app);
    let defaults_long = SharedWindowDefaults::from_app(&long_app);
    assert_eq!(defaults_default.rest_after, REST_AFTER);
    assert_eq!(defaults_long.rest_after, ten_s);

    let mut plain = SharedWindowSpec::new("s1", "S1", (100.0, 80.0), unit_view);
    assert_eq!(take_shared_frame_config(&mut plain, &defaults_default, "s1").rest_after, REST_AFTER);

    let mut inherited = SharedWindowSpec::new("s2", "S2", (100.0, 80.0), unit_view);
    assert_eq!(take_shared_frame_config(&mut inherited, &defaults_long, "s2").rest_after, ten_s);

    let mut overridden = SharedWindowSpec::new("s3", "S3", (100.0, 80.0), unit_view).rest_after(five_s);
    assert_eq!(take_shared_frame_config(&mut overridden, &defaults_long, "s3").rest_after, five_s);

    let mut via_opts = SharedWindowSpec::new("s4", "S4", (100.0, 80.0), unit_view)
        .options(WindowOptions::default().rest_after(ten_s));
    assert_eq!(take_shared_frame_config(&mut via_opts, &defaults_default, "s4").rest_after, ten_s);
}

#[test]
fn layer_cache_budget_defaults_none_and_propagates_across_specs() {
    use crate::WindowSpec;
    use rune_host::overlay::{OverlayHost, OverlaySpec};

    let spec = || AppSpec::new("main", (200.0, 120.0), || (), unit_view);
    let big = 96u64 << 20;

    let default_app = App::new(spec());
    assert_eq!(default_app.layer_cache_budget, None);
    let custom_app = App::new(spec()).layer_cache_budget(big);
    assert_eq!(custom_app.layer_cache_budget, Some(big));
    assert_eq!(App::new(spec()).layer_cache_budget(0).layer_cache_budget, Some(0));
    assert_eq!(App::new(spec()).layer_cache_budget(u64::MAX).layer_cache_budget, Some(u64::MAX));

    let from_app = WindowSpec::from_app("editor", App::new(spec()).layer_cache_budget(big));
    assert_eq!(from_app.app.layer_cache_budget, Some(big));
    let via_spec = WindowSpec::new("editor", spec()).layer_cache_budget(big);
    assert_eq!(via_spec.app.layer_cache_budget, Some(big));
    assert_eq!(via_spec.layer_cache_budget(0).app.layer_cache_budget, Some(0));

    let defaults_none = SharedWindowDefaults::from_app(&default_app);
    let defaults_big = SharedWindowDefaults::from_app(&custom_app);
    assert_eq!(defaults_none.layer_cache_budget, None);
    assert_eq!(defaults_big.layer_cache_budget, Some(big));

    let mut plain = SharedWindowSpec::new("s1", "S1", (100.0, 80.0), unit_view);
    assert_eq!(take_shared_frame_config(&mut plain, &defaults_none, "s1").layer_cache_budget, None);
    let mut inherited = SharedWindowSpec::new("s2", "S2", (100.0, 80.0), unit_view);
    assert_eq!(take_shared_frame_config(&mut inherited, &defaults_big, "s2").layer_cache_budget, Some(big));
    let mut zero = SharedWindowSpec::new("s3", "S3", (100.0, 80.0), unit_view).layer_cache_budget(0);
    assert_eq!(take_shared_frame_config(&mut zero, &defaults_big, "s3").layer_cache_budget, Some(0));
    let mut max = SharedWindowSpec::new("s4", "S4", (100.0, 80.0), unit_view).layer_cache_budget(u64::MAX);
    assert_eq!(take_shared_frame_config(&mut max, &defaults_none, "s4").layer_cache_budget, Some(u64::MAX));

    let app_spec = spec();
    let ov_default = OverlaySpec::new("ov-default", app_spec.size, unit_view);
    assert_eq!(ov_default.layer_cache_budget, None);
    let (ov_default_host, _) = OverlayHost::new(ov_default, (), &app_spec, Default::default());
    assert_eq!(ov_default_host.core.layer_cache_budget, None);

    for bytes in [0, big, u64::MAX] {
        let ov = OverlaySpec::new("ov-custom", app_spec.size, unit_view).layer_cache_budget(bytes);
        assert_eq!(ov.layer_cache_budget, Some(bytes));
        let (ov_host, _) = OverlayHost::new(ov, (), &app_spec, Default::default());
        assert_eq!(ov_host.core.layer_cache_budget, Some(bytes));
    }
}
