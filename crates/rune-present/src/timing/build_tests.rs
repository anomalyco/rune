use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use crate::timing::build::{
    FrameAcquireTiming, LayerTargetAllocEvent, ObservationSpan, ObserverSession,
    PipelineBuildEvent, PresentWorkerTiming, active_observer_session,
    clear_background_pipeline_builds, clear_background_present_workers,
    has_pending_background_pipeline_builds, has_pending_background_present_workers,
    is_observer_session_active, push_background_pipeline_build, push_background_present_worker,
};
use crate::timing::encoded::FrameReports;
use crate::timing::stage::{
    FrameGate, FrameObservation, HostObservability, ObservationRegistration, WindowObservability,
    any_gate_enabled, emit_layer_target_allocated, emit_pipeline_built, obs_active,
};

pub(super) static GATE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn disabled_gate_skips_ui_pipeline_and_layer_events() {
    let gate = FrameGate::new(false);
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let sink = Rc::clone(&seen);
    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| match ev {
                    FrameObservation::PipelineBuilt(p) => {
                        sink.borrow_mut().push(format!("pipe:{}", p.key));
                    }
                    FrameObservation::LayerTargetAllocated(l) => {
                        sink.borrow_mut().push(format!("layer:{}", l.format));
                    }
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let mut reports = FrameReports::with_observability(
        None,
        obs.wants_stages(),
        obs.observation_slot(),
        Some("main"),
    );

    {
        let mut scope = obs.enter_frame(&mut reports);
        assert!(!obs_active(), "disabled FrameGate must keep obs_active false");
        emit_pipeline_built(PipelineBuildEvent {
            key: "uber",
            completed_at: rune_core::time::now(),
            duration: Duration::from_micros(250),
            warm_thread: false,
            precompiled: true,
            seq: None,
        });
        emit_layer_target_allocated(LayerTargetAllocEvent {
            size: (256, 128),
            format: "Bgra8UnormSrgb",
            bytes: 256 * 128 * 4,
            reused_pool: false,
            seq: None,
        });
        scope.end();
        reports.end_attempt(scope.saved_attempt());
    }

    assert!(seen.borrow().is_empty(), "disabled gate must emit zero build events");
}

#[test]
fn enabled_gate_delivers_ui_events_with_seq_and_drains_warm_thread_builds() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_background_pipeline_builds();

    let gate = FrameGate::new(true);
    assert!(any_gate_enabled());

    let pipes = Rc::new(RefCell::new(Vec::<PipelineBuildEvent>::new()));
    let layers = Rc::new(RefCell::new(Vec::<LayerTargetAllocEvent>::new()));
    let p_sink = Rc::clone(&pipes);
    let l_sink = Rc::clone(&layers);

    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| match ev {
                    FrameObservation::PipelineBuilt(p) => p_sink.borrow_mut().push(*p),
                    FrameObservation::LayerTargetAllocated(l) => l_sink.borrow_mut().push(*l),
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let mut reports = FrameReports::with_observability(
        None,
        obs.wants_stages(),
        obs.observation_slot(),
        Some("main"),
    );

    assert_eq!(active_observer_session(None), None, "untagged build must never attach to sole observer");
    assert_eq!(active_observer_session(Some(0)), None, "zero observer id must never match");
    let session = active_observer_session(obs.observer_id()).expect("active session");
    let warm_done = rune_core::time::now();
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(move || {
        push_background_pipeline_build(
            session,
            PipelineBuildEvent {
                key: "layer gaussian",
                completed_at: warm_done,
                duration: Duration::from_millis(4),
                warm_thread: true,
                precompiled: false,
                seq: None,
            },
        );
    })
    .join()
    .expect("warm thread join");
    #[cfg(target_arch = "wasm32")]
    push_background_pipeline_build(
        session,
        PipelineBuildEvent {
            key: "layer gaussian",
            completed_at: warm_done,
            duration: Duration::from_millis(4),
            warm_thread: true,
            precompiled: false,
            seq: None,
        },
    );
    assert!(has_pending_background_pipeline_builds());

    {
        let mut scope = obs.enter_frame(&mut reports);
        assert!(obs_active());
        emit_pipeline_built(PipelineBuildEvent {
            key: "uber",
            completed_at: rune_core::time::now(),
            duration: Duration::from_micros(900),
            warm_thread: false,
            precompiled: true,
            seq: None,
        });
        emit_layer_target_allocated(LayerTargetAllocEvent {
            size: (512, 256),
            format: "Bgra8UnormSrgb",
            bytes: 512 * 256 * 4,
            reused_pool: false,
            seq: None,
        });
        emit_layer_target_allocated(LayerTargetAllocEvent {
            size: (512, 256),
            format: "Bgra8UnormSrgb",
            bytes: 512 * 256 * 4,
            reused_pool: true,
            seq: None,
        });
        scope.end();
        reports.end_attempt(scope.saved_attempt());
    }

    assert!(!has_pending_background_pipeline_builds());
    let pipes = pipes.borrow();
    assert_eq!(pipes.len(), 2);
    assert_eq!(pipes[0].key, "uber");
    assert!(!pipes[0].warm_thread);
    assert!(pipes[0].precompiled);
    assert_eq!(pipes[0].seq, Some(0));
    assert_eq!(pipes[1].key, "layer gaussian");
    assert_eq!(pipes[1].completed_at, warm_done);
    assert!(pipes[1].warm_thread);
    assert!(!pipes[1].precompiled);
    assert_eq!(pipes[1].seq, None);

    let layers = layers.borrow();
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].size, (512, 256));
    assert_eq!(layers[0].format, "Bgra8UnormSrgb");
    assert_eq!(layers[0].bytes, 512 * 256 * 4);
    assert!(!layers[0].reused_pool);
    assert_eq!(layers[0].seq, Some(0));
    assert!(layers[1].reused_pool);
    assert_eq!(layers[1].seq, Some(0));

    // Disabling the last gate clears any unconsumed warm builds and drops any_gate_enabled.
    push_background_pipeline_build(
        session,
        PipelineBuildEvent {
            key: "stale",
            completed_at: rune_core::time::now(),
            duration: Duration::from_micros(10),
            warm_thread: true,
            precompiled: false,
            seq: None,
        },
    );
    gate.set_enabled(false);
    drop(obs);
    drop(reports);
    assert!(!any_gate_enabled());
    assert!(!has_pending_background_pipeline_builds());
}

#[test]
fn cross_window_warm_builds_drain_only_into_originating_observer_and_ignore_non_frame_scopes() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_background_pipeline_builds();

    let gate_a = FrameGate::new(true);
    let gate_b = FrameGate::new(true);
    let pipes_a = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let pipes_b = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let sink_a = Rc::clone(&pipes_a);
    let sink_b = Rc::clone(&pipes_b);

    let obs_a = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate_a.clone(),
                hook: Box::new(move |ev| {
                    if let FrameObservation::PipelineBuilt(p) = ev {
                        sink_a.borrow_mut().push(p.key);
                    }
                }),
            }),
            ..Default::default()
        },
        Some("win-a"),
    );
    let obs_b = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate_b.clone(),
                hook: Box::new(move |ev| {
                    if let FrameObservation::PipelineBuilt(p) = ev {
                        sink_b.borrow_mut().push(p.key);
                    }
                }),
            }),
            ..Default::default()
        },
        Some("win-b"),
    );
    let mut reports_a = FrameReports::with_observability(
        None,
        obs_a.wants_stages(),
        obs_a.observation_slot(),
        Some("win-a"),
    );
    let mut reports_b = FrameReports::with_observability(
        None,
        obs_b.wants_stages(),
        obs_b.observation_slot(),
        Some("win-b"),
    );

    // Ambiguous None lookup with 2 active observers refuses to guess.
    assert_eq!(active_observer_session(None), None);
    let session_a = active_observer_session(obs_a.observer_id()).expect("session A");
    let session_b = active_observer_session(obs_b.observer_id()).expect("session B");
    assert_ne!(session_a.observer_id, session_b.observer_id);

    push_background_pipeline_build(
        session_a,
        PipelineBuildEvent {
            key: "win_a_blur",
            completed_at: rune_core::time::now(),
            duration: Duration::from_millis(2),
            warm_thread: true,
            precompiled: false,
            seq: None,
        },
    );

    // Out-of-frame scope on window A must NOT drain background builds.
    {
        let _non_frame = obs_a.scope_stages(None);
    }
    assert!(pipes_a.borrow().is_empty(), "non-frame scope must not drain warm builds");
    assert!(has_pending_background_pipeline_builds());

    // Frame on window B must NOT steal window A's warm build.
    {
        let mut scope_b = obs_b.enter_frame(&mut reports_b);
        scope_b.end();
        reports_b.end_attempt(scope_b.saved_attempt());
    }
    assert!(pipes_b.borrow().is_empty(), "window B must not steal window A's warm build");
    assert!(has_pending_background_pipeline_builds());

    // Frame on window A drains strictly its own warm build.
    {
        let mut scope_a = obs_a.enter_frame(&mut reports_a);
        scope_a.end();
        reports_a.end_attempt(scope_a.saved_attempt());
    }
    assert_eq!(*pipes_a.borrow(), vec!["win_a_blur"]);
    assert!(!has_pending_background_pipeline_builds());
}

#[test]
fn disable_and_reenable_drops_stale_warm_builds_without_leaking_into_new_epoch() {
    let _lock = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_background_pipeline_builds();

    // Keep an unrelated window enabled so global ACTIVE_GATES never drops to 0.
    let _other_gate = FrameGate::new(true);

    let gate = FrameGate::new(true);
    let pipes = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let sink = Rc::clone(&pipes);
    let obs = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| {
                    if let FrameObservation::PipelineBuilt(p) = ev {
                        sink.borrow_mut().push(p.key);
                    }
                }),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let mut reports = FrameReports::with_observability(
        None,
        obs.wants_stages(),
        obs.observation_slot(),
        Some("main"),
    );

    let old_session: ObserverSession = active_observer_session(obs.observer_id()).expect("epoch 1");
    assert!(is_observer_session_active(old_session));

    // One build queued before disabling.
    push_background_pipeline_build(
        old_session,
        PipelineBuildEvent {
            key: "queued_before_disable",
            completed_at: rune_core::time::now(),
            duration: Duration::from_millis(1),
            warm_thread: true,
            precompiled: false,
            seq: None,
        },
    );

    // Disable and re-enable the window's gate -> advances toggle epoch.
    gate.set_enabled(false);
    assert!(!is_observer_session_active(old_session));
    gate.set_enabled(true);
    let new_session = active_observer_session(obs.observer_id()).expect("epoch 3");
    assert_ne!(new_session.epoch, old_session.epoch);
    assert!(
        !is_observer_session_active(old_session),
        "old epoch must stay inactive after re-enable"
    );

    // A build started before disabling finishes after re-enable -> must be dropped on push.
    push_background_pipeline_build(
        old_session,
        PipelineBuildEvent {
            key: "finished_after_reenable",
            completed_at: rune_core::time::now(),
            duration: Duration::from_millis(2),
            warm_thread: true,
            precompiled: false,
            seq: None,
        },
    );

    // A fresh build under the new epoch succeeds.
    push_background_pipeline_build(
        new_session,
        PipelineBuildEvent {
            key: "fresh_new_epoch",
            completed_at: rune_core::time::now(),
            duration: Duration::from_millis(1),
            warm_thread: true,
            precompiled: true,
            seq: None,
        },
    );

    // Next frame drains ONLY the fresh epoch build and prunes all stale builds.
    {
        let mut scope = obs.enter_frame(&mut reports);
        scope.end();
        reports.end_attempt(scope.saved_attempt());
    }
    assert_eq!(*pipes.borrow(), vec!["fresh_new_epoch"]);
    assert!(!has_pending_background_pipeline_builds());
}

#[test]
fn present_worker_events_isolate_sessions_prune_stale_epochs_and_deliver_acquire() {
    let _guard = GATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_background_present_workers();

    let gate_a = FrameGate::new(true);
    let gate_b = FrameGate::new(true);
    let seen_a_worker = Rc::new(RefCell::new(Vec::<PresentWorkerTiming>::new()));
    let seen_a_acq = Rc::new(RefCell::new(Vec::<FrameAcquireTiming>::new()));
    let seen_b_worker = Rc::new(RefCell::new(Vec::<PresentWorkerTiming>::new()));

    let (aw, aa, bw) = (
        Rc::clone(&seen_a_worker),
        Rc::clone(&seen_a_acq),
        Rc::clone(&seen_b_worker),
    );
    let obs_a = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate_a.clone(),
                hook: Box::new(move |ev| match ev {
                    FrameObservation::PresentWorker(w) => aw.borrow_mut().push(*w),
                    FrameObservation::Acquire(a) => aa.borrow_mut().push(*a),
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some("page-a"),
    );
    let obs_b = HostObservability::new(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate_b.clone(),
                hook: Box::new(move |ev| {
                    if let FrameObservation::PresentWorker(w) = ev {
                        bw.borrow_mut().push(*w);
                    }
                }),
            }),
            ..Default::default()
        },
        Some("page-b"),
    );
    let mut reports_a =
        FrameReports::with_observability(None, true, obs_a.observation_slot(), Some("page-a"));
    let mut reports_b =
        FrameReports::with_observability(None, true, obs_b.observation_slot(), Some("page-b"));

    let now = rune_core::time::now();
    let span = ObservationSpan {
        completed_at: now,
        duration: Duration::from_millis(2),
    };
    let session_a = {
        let mut scope = obs_a.enter_frame(&mut reports_a);
        let (session, seq) = reports_a.obs_session().expect("active session");
        assert_eq!(seq, 0);
        reports_a.deliver_frame_acquire(&FrameAcquireTiming {
            seq,
            waited_on_seq: None,
            prev_worker_wait: None,
            image_wait: Some(span),
        });
        scope.end();
        reports_a.end_attempt(scope.saved_attempt());
        session
    };
    assert_eq!(seen_a_acq.borrow().len(), 1);
    assert_eq!(seen_a_acq.borrow()[0].seq, 0);
    assert_eq!(seen_a_acq.borrow()[0].image_wait, Some(span));

    // Queue page A's worker completion; page B's frame must NOT steal it.
    let ev_a = PresentWorkerTiming {
        seq: 0,
        submit: Some(span),
        present: Some(span),
    };
    push_background_present_worker(session_a, ev_a);
    assert!(has_pending_background_present_workers());
    {
        let mut scope = obs_b.enter_frame(&mut reports_b);
        scope.end();
        reports_b.end_attempt(scope.saved_attempt());
    }
    assert!(seen_b_worker.borrow().is_empty());
    assert!(has_pending_background_present_workers());

    // Page A drains its own completion on its next frame.
    {
        let mut scope = obs_a.enter_frame(&mut reports_a);
        scope.end();
        reports_a.end_attempt(scope.saved_attempt());
    }
    assert_eq!(*seen_a_worker.borrow(), vec![ev_a]);
    assert!(!has_pending_background_present_workers());

    // Toggling page A's gate off and back on invalidates stale epoch completions.
    let stale_ev = PresentWorkerTiming {
        seq: 7,
        submit: Some(span),
        present: None,
    };
    push_background_present_worker(session_a, stale_ev);
    gate_a.set_enabled(false);
    gate_a.set_enabled(true);
    push_background_present_worker(session_a, stale_ev);
    {
        let mut scope = obs_a.enter_frame(&mut reports_a);
        scope.end();
        reports_a.end_attempt(scope.saved_attempt());
    }
    assert_eq!(*seen_a_worker.borrow(), vec![ev_a]);
    assert!(!has_pending_background_present_workers());

    // Dropping an observer unregisters it and prunes queued PresentWorkerTiming entries.
    let (session_b, _) = {
        let mut scope = obs_b.enter_frame(&mut reports_b);
        let pair = reports_b.obs_session().expect("page b session");
        scope.end();
        reports_b.end_attempt(scope.saved_attempt());
        pair
    };
    push_background_present_worker(session_b, stale_ev);
    assert!(has_pending_background_present_workers());
    drop(obs_b);
    drop(reports_b);
    drop(obs_a);
    drop(reports_a);
    gate_a.set_enabled(false);
    gate_b.set_enabled(false);
    assert!(!has_pending_background_present_workers());

    #[cfg(not(target_arch = "wasm32"))]
    {
        for _ in 0..32 {
            let gate = FrameGate::new(true);
            let obs = HostObservability::new(
                WindowObservability {
                    on_frame_observation: Some(ObservationRegistration {
                        gate: gate.clone(),
                        hook: Box::new(|_| {}),
                    }),
                    ..Default::default()
                },
                Some("race"),
            );
            let mut reports =
                FrameReports::with_observability(None, true, obs.observation_slot(), Some("race"));
            let session = {
                let mut scope = obs.enter_frame(&mut reports);
                let (s, _) = reports.obs_session().expect("session");
                scope.end();
                reports.end_attempt(scope.saved_attempt());
                s
            };
            let ev = PresentWorkerTiming {
                seq: 1,
                submit: Some(span),
                present: None,
            };
            std::thread::scope(|s| {
                s.spawn(move || push_background_present_worker(session, ev));
                gate.set_enabled(false);
            });
            if !any_gate_enabled() {
                assert!(!has_pending_background_present_workers());
            }
            drop(obs);
            assert!(!has_pending_background_present_workers());
        }
    }
}
