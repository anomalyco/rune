use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use crate::timing::build::{
    LayerTargetAllocEvent, PipelineBuildEvent, clear_background_pipeline_builds,
    has_pending_background_pipeline_builds, push_background_pipeline_build,
};
use crate::timing::encoded::FrameReports;
use crate::timing::stage::{
    FrameGate, FrameObservation, HostObservability, ObservationRegistration, WindowObservability,
    any_gate_enabled, emit_layer_target_allocated, emit_pipeline_built, obs_active,
};

static GATE_TEST_LOCK: Mutex<()> = Mutex::new(());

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
    let mut reports =
        FrameReports::with_observability(None, obs.wants_stages(), obs.observation_slot(), Some("main"));

    {
        let mut scope = obs.enter_frame(&mut reports);
        assert!(!obs_active(), "disabled FrameGate must keep obs_active false");
        emit_pipeline_built(PipelineBuildEvent {
            key: "uber",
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
    let mut reports =
        FrameReports::with_observability(None, obs.wants_stages(), obs.observation_slot(), Some("main"));

    // Push a warm-thread pipeline build from another thread (or directly on wasm32) before the frame closes.
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(|| {
        push_background_pipeline_build(PipelineBuildEvent {
            key: "layer gaussian",
            duration: Duration::from_millis(4),
            warm_thread: true,
            precompiled: false,
            seq: None,
        });
    })
    .join()
    .expect("warm thread join");
    #[cfg(target_arch = "wasm32")]
    push_background_pipeline_build(PipelineBuildEvent {
        key: "layer gaussian",
        duration: Duration::from_millis(4),
        warm_thread: true,
        precompiled: false,
        seq: None,
    });
    assert!(has_pending_background_pipeline_builds());

    {
        let mut scope = obs.enter_frame(&mut reports);
        assert!(obs_active());
        emit_pipeline_built(PipelineBuildEvent {
            key: "uber",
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
    push_background_pipeline_build(PipelineBuildEvent {
        key: "stale",
        duration: Duration::from_micros(10),
        warm_thread: true,
        precompiled: false,
        seq: None,
    });
    gate.set_enabled(false);
    drop(obs);
    drop(reports);
    assert!(!any_gate_enabled());
    assert!(!has_pending_background_pipeline_builds());
}
