//! Pure-Rust unit tests for `App::window_key` propagation, sibling `WebIsland` frame-stage /
//! observation / encoded hook wiring, and primary-only isolation of `App::on_frame_stage` (#6746).

use std::sync::{Arc, Mutex};

use super::{SharedIslandDefaults, SharedIslandRuntime};
use crate::frame::encoded::FrameReports;
use crate::frame::stage::{HostObservability, StageGuard, new_host_observability};
use crate::{
    App, AppSpec, Cx, El, Env, FrameGate, FrameObservation, FrameOutcome, FrameStage,
    FrameStageEvent, SharedWindowSpec, StageBoundary, WebIsland, WindowSpec, col, el, text,
};

#[derive(Default)]
struct IslandState {
    a: u32,
    b: u32,
    seen_tx_keys: Vec<Option<String>>,
}

#[derive(Clone, Debug)]
struct StageRecord {
    stage: FrameStage,
    boundary: StageBoundary,
    window: Option<String>,
    seq: Option<u64>,
}

impl StageRecord {
    fn from_event(ev: &FrameStageEvent) -> Self {
        Self {
            stage: ev.stage(),
            boundary: ev.boundary(),
            window: ev.window().map(str::to_owned),
            seq: ev.seq(),
        }
    }
}

fn view_a(s: &IslandState, cx: &mut Cx<IslandState>) -> El {
    let key = cx.window_key().unwrap_or("none");
    col()
        .key(format!("root-a-{key}"))
        .size(200.0, 80.0)
        .child(text(format!("a={}:{key}", s.a)))
}

fn view_b(s: &IslandState, cx: &mut Cx<IslandState>) -> El {
    let key = cx.window_key().unwrap_or("none");
    col()
        .key(format!("root-b-{key}"))
        .size(200.0, 80.0)
        .child(text(format!("b={}:{key}", s.b)))
}

fn assert_balanced(events: &[StageRecord], expected_seq: Option<u64>, expected_window: &str) {
    assert!(!events.is_empty(), "expected non-empty stage events for {expected_window:?}");
    let mut stack = Vec::new();
    for ev in events {
        assert_eq!(
            ev.window.as_deref(),
            Some(expected_window),
            "stage event carried wrong window key: {ev:?}"
        );
        assert_eq!(
            ev.seq,
            expected_seq,
            "stage event carried wrong seq for {expected_window:?}: {ev:?}"
        );
        match ev.boundary {
            StageBoundary::Begin => stack.push(ev.stage),
            StageBoundary::End => {
                assert_eq!(
                    stack.pop(),
                    Some(ev.stage),
                    "mismatched stage End for {expected_window:?}: {ev:?}"
                );
            }
        }
    }
    assert!(stack.is_empty(), "unclosed stages for {expected_window:?}: {stack:?}");
}

fn drive_shared_frame<S: 'static>(
    island: &mut SharedIslandRuntime<S>,
    obs: &HostObservability,
    reports: &mut FrameReports,
    dt: f64,
) -> Option<u64> {
    let started = crate::time::now();
    let mut frame_scope = obs.enter_frame(reports);
    let saved = frame_scope.saved_attempt();
    {
        let _rt = StageGuard::enter(FrameStage::Runtime);
        island.with_driver(&mut |core, app| {
            let _ = core.frame(app, dt);
        });
    }
    frame_scope.end();
    let at = reports.stamp();
    let seq = reports.drawn(at, None, started, 0.25);
    reports.end_attempt(saved);
    seq
}

#[test]
fn app_window_key_defaults_normalizes_and_propagates() {
    fn view(_: &IslandState, cx: &mut Cx<IslandState>) -> El {
        el().key(format!("view-{}", cx.window_key().unwrap_or("none"))).size(100.0, 40.0)
    }

    // Default key is "main" across App, Runtime, Cx, Tx, and WindowHandle.
    let default_ready_key = Arc::new(Mutex::new(None::<String>));
    let ready_slot = Arc::clone(&default_ready_key);
    let default_app = App::new(AppSpec::new("Default", (160.0, 100.0), IslandState::default, view))
        .on_ready(move |handle| {
            *ready_slot.lock().unwrap() = Some(handle.key().to_owned());
        });
    assert_eq!(default_app.primary_window_key(), "main");
    let mut default_rt = default_app.headless_runtime_with_on_ready((160.0, 100.0), Env::default());
    assert_eq!(default_rt.window_key(), Some("main"));
    default_rt.frame(0.0);
    assert!(default_rt.find("view-main").is_some());
    assert_eq!(default_ready_key.lock().unwrap().as_deref(), Some("main"));
    default_rt.update(|s, tx| s.seen_tx_keys.push(tx.window_key().map(str::to_owned)));
    assert_eq!(default_rt.state.seen_tx_keys, vec![Some("main".to_owned())]);

    // Custom key flows through Runtime, Cx, Tx, WindowHandle, and shared-window duplicate checks.
    let custom_ready_key = Arc::new(Mutex::new(None::<String>));
    let custom_slot = Arc::clone(&custom_ready_key);
    let mut custom_app = App::new(AppSpec::new("Custom", (160.0, 100.0), IslandState::default, view))
        .canvas_id("island")
        .window_key("island")
        .on_ready(move |handle| {
            *custom_slot.lock().unwrap() = Some(handle.key().to_owned());
        });
    assert_eq!(custom_app.primary_window_key(), "island");
    let _dup_primary = custom_app.shared_window(SharedWindowSpec::new(
        "island",
        "Dup Primary",
        (120.0, 80.0),
        view,
    ));
    let _named_main = custom_app.shared_window(SharedWindowSpec::new(
        "main",
        "Named Main",
        (120.0, 80.0),
        view,
    ));
    let mut custom_rt = custom_app.headless_runtime_with_on_ready((160.0, 100.0), Env::default());
    assert_eq!(custom_rt.window_key(), Some("island"));
    assert_eq!(
        custom_rt.shared_window_keys(),
        ["main"],
        "duplicate of custom primary key must be rejected while 'main' is free"
    );
    custom_rt.frame(0.0);
    assert!(custom_rt.find("view-island").is_some());
    assert_eq!(custom_ready_key.lock().unwrap().as_deref(), Some("island"));
    custom_rt.update(|s, tx| s.seen_tx_keys.push(tx.window_key().map(str::to_owned)));
    assert_eq!(custom_rt.state.seen_tx_keys, vec![Some("island".to_owned())]);

    // Empty and whitespace-only keys fall back to "main".
    let cleared_empty = App::new(AppSpec::new("Empty", (160.0, 100.0), || (), |_, _| el()))
        .window_key("island")
        .window_key("");
    assert_eq!(cleared_empty.primary_window_key(), "main");

    let cleared_ws = App::new(AppSpec::new("Whitespace", (160.0, 100.0), || (), |_, _| el()))
        .window_key("island")
        .window_key("   \t\n ");
    assert_eq!(cleared_ws.primary_window_key(), "main");

    // Explicit WindowSpec::from_app key takes precedence over App::window_key.
    let wrapped = WindowSpec::from_app(
        "explicit",
        App::new(AppSpec::new("Wrapped", (160.0, 100.0), || (), |_, _| el())).window_key("island"),
    );
    assert_eq!(wrapped.key, "explicit");
}

#[test]
fn web_island_observability_builders_stay_send_and_wire_startup_stage_and_encoded_hooks() {
    fn assert_send<T: Send>(_: &T) {}

    let stages = Arc::new(Mutex::new(Vec::<StageRecord>::new()));
    let encoded = Arc::new(Mutex::new(Vec::<(u64, Option<String>, FrameOutcome)>::new()));
    let stages_cb = Arc::clone(&stages);
    let encoded_cb = Arc::clone(&encoded);

    let mut island = WebIsland::new("second", view_b)
        .size((240.0, 120.0))
        .on_frame_stage(move |e| stages_cb.lock().unwrap().push(StageRecord::from_event(e)))
        .on_frame_encoded(move |f| {
            encoded_cb
                .lock()
                .unwrap()
                .push((f.seq(), f.window().map(str::to_owned), f.outcome()));
        });
    assert_send(&island);

    let app = App::new(AppSpec::new("Primary", (200.0, 80.0), IslandState::default, view_a))
        .canvas_id("island")
        .window_key("island");
    let wake: crate::Waker = Arc::new(|| {});
    let (mut rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (200.0, 80.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake.clone(),
    );
    rt.core_mut().set_window_key(Some("island"));
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false, inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );

    let on_frame_encoded = island.take_frame_encoded();
    let (state, sibling_defaults) = primary.sibling_blueprint();
    let (mut sibling, sibling_obs) = SharedIslandRuntime::start_sibling(
        state,
        sibling_defaults,
        &mut island,
        (240.0, 120.0),
        Env::new(false, 1.0),
        wake,
        None,
    );
    assert_eq!(sibling.rt().window_key(), Some("second"));
    assert!(sibling_obs.wants_stages());

    // Startup stages are scoped to seq == None and tagged with the sibling's canvas id.
    let startup_events: Vec<_> = stages.lock().unwrap().drain(..).collect();
    assert_balanced(&startup_events, None, "second");
    assert!(
        startup_events
            .iter()
            .any(|e| e.stage == FrameStage::TextWarm && e.boundary == StageBoundary::Begin),
        "sibling startup must emit TextWarm: {startup_events:?}"
    );

    let mut sibling_reports = FrameReports::with_observability(
        on_frame_encoded,
        sibling_obs.wants_stages(),
        sibling_obs.observation_slot(),
        Some("second"),
    );

    let seq0 = drive_shared_frame(&mut sibling, &sibling_obs, &mut sibling_reports, 0.0);
    assert_eq!(seq0, Some(0));
    let frame0: Vec<_> = stages.lock().unwrap().drain(..).collect();
    assert_balanced(&frame0, Some(0), "second");
    for required in [
        FrameStage::Redraw,
        FrameStage::Runtime,
        FrameStage::Commit,
        FrameStage::Layout,
        FrameStage::Paint,
    ] {
        assert!(
            frame0
                .iter()
                .any(|e| e.stage == required && e.boundary == StageBoundary::Begin),
            "sibling frame 0 must emit {required:?}: {frame0:?}"
        );
    }

    let encoded_log = encoded.lock().unwrap().clone();
    assert_eq!(encoded_log, vec![(0, Some("second".to_owned()), FrameOutcome::Drawn)]);
}

#[test]
fn web_island_gated_stage_and_observation_hooks_respect_gate_and_keep_encoded_independent() {
    let stage_gate = FrameGate::new(false);
    let obs_gate = FrameGate::new(false);
    let log = Arc::new(Mutex::new(Vec::<String>::new()));

    let stage_log = Arc::clone(&log);
    let obs_log = Arc::clone(&log);
    let enc_log = Arc::clone(&log);

    // Replacing on_frame_stage with on_frame_stage_when keeps on_frame_observation_when intact.
    let mut island = WebIsland::new("third", view_b)
        .on_frame_stage(|_| unreachable!("replaced by on_frame_stage_when"))
        .on_frame_stage_when(stage_gate.clone(), move |e| {
            if e.stage() == FrameStage::Redraw {
                stage_log
                    .lock()
                    .unwrap()
                    .push(format!("stage:{:?}:{:?}:{:?}", e.boundary(), e.seq(), e.window()));
            }
        })
        .on_frame_observation_when(obs_gate.clone(), move |obs| match obs {
            FrameObservation::Stage(e) if e.stage() == FrameStage::Redraw => {
                obs_log
                    .lock()
                    .unwrap()
                    .push(format!("obs-stage:{:?}:{:?}:{:?}", e.boundary(), e.seq(), e.window()));
            }
            FrameObservation::Encoded(f) => {
                obs_log
                    .lock()
                    .unwrap()
                    .push(format!("obs-enc:{}:{:?}", f.seq(), f.window()));
            }
            _ => {}
        })
        .on_frame_encoded(move |f| {
            enc_log
                .lock()
                .unwrap()
                .push(format!("enc:{}:{:?}", f.seq(), f.window()));
        });

    let app = App::new(AppSpec::new("Primary", (200.0, 80.0), IslandState::default, view_a));
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (200.0, 80.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake.clone(),
    );
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false, inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );

    let on_frame_encoded = island.take_frame_encoded();
    let (state, sibling_defaults) = primary.sibling_blueprint();
    let (mut sibling, sibling_obs) = SharedIslandRuntime::start_sibling(
        state,
        sibling_defaults,
        &mut island,
        (200.0, 80.0),
        Env::new(false, 1.0),
        wake,
        None,
    );
    let mut reports = FrameReports::with_observability(
        on_frame_encoded,
        sibling_obs.wants_stages(),
        sibling_obs.observation_slot(),
        Some("third"),
    );

    // Frame 0: both gates off -> only independent on_frame_encoded runs.
    assert_eq!(drive_shared_frame(&mut sibling, &sibling_obs, &mut reports, 0.0), Some(0));
    assert_eq!(
        *log.lock().unwrap(),
        vec!["enc:0:Some(\"third\")".to_owned()]
    );

    // Frame 1: enable both gates -> stage + observation stages close before encoded delivery.
    log.lock().unwrap().clear();
    stage_gate.set_enabled(true);
    obs_gate.set_enabled(true);
    assert_eq!(drive_shared_frame(&mut sibling, &sibling_obs, &mut reports, 1.0 / 60.0), Some(1));
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "stage:Begin:Some(1):Some(\"third\")".to_owned(),
            "obs-stage:Begin:Some(1):Some(\"third\")".to_owned(),
            "stage:End:Some(1):Some(\"third\")".to_owned(),
            "obs-stage:End:Some(1):Some(\"third\")".to_owned(),
            "enc:1:Some(\"third\")".to_owned(),
            "obs-enc:1:Some(\"third\")".to_owned(),
        ]
    );
}

#[test]
fn primary_app_on_frame_stage_stays_isolated_from_sibling_islands() {
    let primary_stages = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let primary_encoded = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let sibling_stages = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let sibling_encoded = Arc::new(Mutex::new(Vec::<Option<String>>::new()));

    let p_stage = Arc::clone(&primary_stages);
    let p_enc = Arc::clone(&primary_encoded);
    let mut app = App::new(AppSpec::new("Primary", (200.0, 80.0), IslandState::default, view_a))
        .canvas_id("island")
        .window_key("island")
        .on_frame_stage(move |e| p_stage.lock().unwrap().push(e.window().map(str::to_owned)))
        .on_frame_encoded(move |f| p_enc.lock().unwrap().push(f.window().map(str::to_owned)));

    let handle = app.handle();
    let primary_key = app.primary_window_key().to_owned();
    let primary_on_encoded = app.on_frame_encoded.take();
    let primary_obs = new_host_observability(app.observability.take(), Some(&primary_key));
    let wake: crate::Waker = Arc::new(|| {});
    let (mut rt, shared, _, _, spec_fonts) = {
        let _startup = primary_obs.scope_stages(None);
        crate::platform::web_math::start_web_runtime(
            app,
            (200.0, 80.0),
            Env::new(false, 1.0),
            wake.clone(),
            wake.clone(),
        )
    };
    rt.core_mut().set_window_key(Some(&primary_key));
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false, inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let mut primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let mut primary_reports = FrameReports::with_observability(
        primary_on_encoded,
        primary_obs.wants_stages(),
        primary_obs.observation_slot(),
        Some(&primary_key),
    );

    let s_stage = Arc::clone(&sibling_stages);
    let s_enc = Arc::clone(&sibling_encoded);
    let mut observed_spec = WebIsland::new("second", view_b)
        .on_frame_stage(move |e| s_stage.lock().unwrap().push(e.window().map(str::to_owned)))
        .on_frame_encoded(move |f| s_enc.lock().unwrap().push(f.window().map(str::to_owned)));
    let observed_on_encoded = observed_spec.take_frame_encoded();
    let (state1, defaults1) = primary.sibling_blueprint();
    let (mut observed_sibling, observed_obs) = SharedIslandRuntime::start_sibling(
        state1,
        defaults1,
        &mut observed_spec,
        (200.0, 80.0),
        Env::new(false, 1.0),
        wake.clone(),
        None,
    );
    let mut observed_reports = FrameReports::with_observability(
        observed_on_encoded,
        observed_obs.wants_stages(),
        observed_obs.observation_slot(),
        Some("second"),
    );

    let mut plain_spec = WebIsland::new("plain", view_b);
    let plain_on_encoded = plain_spec.take_frame_encoded();
    let (state2, defaults2) = primary.sibling_blueprint();
    let (mut plain_sibling, plain_obs) = SharedIslandRuntime::start_sibling(
        state2,
        defaults2,
        &mut plain_spec,
        (200.0, 80.0),
        Env::new(false, 1.0),
        wake,
        None,
    );
    let mut plain_reports = FrameReports::with_observability(
        plain_on_encoded,
        plain_obs.wants_stages(),
        plain_obs.observation_slot(),
        Some("plain"),
    );
    assert!(!plain_obs.wants_stages(), "unobserved sibling must leave stage tracking off");

    primary_stages.lock().unwrap().clear();
    sibling_stages.lock().unwrap().clear();

    // Drive primary, observed sibling, and plain sibling (plus a sibling-only state mutation).
    drive_shared_frame(&mut primary, &primary_obs, &mut primary_reports, 0.0);
    drive_shared_frame(&mut observed_sibling, &observed_obs, &mut observed_reports, 0.0);
    drive_shared_frame(&mut plain_sibling, &plain_obs, &mut plain_reports, 0.0);

    let primary_after_frame0 = primary_stages.lock().unwrap().len();
    handle.update(|s, _| s.b += 1);
    assert!(primary.drain_updates_checked().0);
    assert!(observed_sibling.sync_from_shared());
    assert!(plain_sibling.sync_from_shared());

    // Step only the siblings: primary's stage/encoded hooks must not receive any sibling events.
    drive_shared_frame(&mut observed_sibling, &observed_obs, &mut observed_reports, 1.0 / 60.0);
    drive_shared_frame(&mut plain_sibling, &plain_obs, &mut plain_reports, 1.0 / 60.0);

    let p_stages = primary_stages.lock().unwrap().clone();
    let p_enc_log = primary_encoded.lock().unwrap().clone();
    let s_stages = sibling_stages.lock().unwrap().clone();
    let s_enc_log = sibling_encoded.lock().unwrap().clone();

    assert_eq!(
        p_stages.len(),
        primary_after_frame0,
        "App::on_frame_stage must remain primary-only when sibling islands render"
    );
    assert!(!p_stages.is_empty());
    assert!(p_stages.iter().all(|w| w.as_deref() == Some("island")));
    assert_eq!(p_enc_log, vec![Some("island".to_owned())]);

    assert!(!s_stages.is_empty());
    assert!(s_stages.iter().all(|w| w.as_deref() == Some("second")));
    assert_eq!(s_enc_log, vec![Some("second".to_owned()), Some("second".to_owned())]);
}
