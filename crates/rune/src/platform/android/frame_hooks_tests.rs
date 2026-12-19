//! Host-side tests for Android frame observability hook retention and delivery
//! (`on_frame_encoded`, `on_frame_drawn`, `on_frame_stage`, `on_frame_observation_when`,
//! `on_window_focus`, Choreographer `frame_target`, `target_refresh_hz`, `top_wants_gpu_timing`,
//! and `AndroidGpuTelemetry` `GpuMeta` / `CompletedGpuTime` correlation).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::frame::encoded::FrameReports;
use crate::frame::stage::{
    ObservationRegistration, ObservationSlot, WindowObservability, new_host_observability,
};
use crate::platform::android::page::{PageEntry, StackEnv};
use crate::platform::android::stack::PageStack;
use crate::platform::android::surface::telemetry::{
    AndroidGpuTelemetry, backend_str, can_record_android_presented, can_time_android_gpu,
    compositor_blocks_unchanged_skip, compute_report_started, present_mode_str,
    should_arm_gpu_timing, use_encoder_gpu_timer,
};
use crate::app::shared_runtime::SharedWindowDefaults;
use crate::runtime::{SharedState, Waker};
use crate::window::WindowHandle;
use crate::{
    App, AppSpec, CompletedGpuTime, FrameGate, FrameObservation, FrameOutcome, FrameStage,
    GpuMeta, SharedWindowSpec, StageBoundary, TouchPhase, WindowSpec, el,
};

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn make_stack() -> PageStack {
    let mut stack = PageStack::new(noop_waker());
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack
}

#[test]
fn page_from_spec_delivers_encoded_stages_drawn_focus_and_gated_observations() {
    let timeline = Rc::new(RefCell::new(Vec::<String>::new()));
    let encoded_meta = Rc::new(RefCell::new(Vec::<(u64, FrameOutcome, Option<String>, Option<f64>, bool, bool, bool)>::new()));
    let obs_events = Rc::new(RefCell::new(Vec::<String>::new()));
    let focus_events = Rc::new(RefCell::new(Vec::<bool>::new()));
    let drawn_states = Rc::new(RefCell::new(Vec::<u32>::new()));

    let gate = FrameGate::new(false);

    let t_stage = Rc::clone(&timeline);
    let t_enc = Rc::clone(&timeline);
    let t_drawn = Rc::clone(&timeline);
    let enc_meta = Rc::clone(&encoded_meta);
    let obs_sink = Rc::clone(&obs_events);
    let focus_sink = Rc::clone(&focus_events);
    let drawn_sink = Rc::clone(&drawn_states);

    let app = App::new(AppSpec::new("Main", (360.0, 800.0), || 42u32, |_, _| el()))
        .on_frame_stage(move |ev| {
            if matches!(ev.stage(), FrameStage::Redraw | FrameStage::Runtime) {
                t_stage.borrow_mut().push(format!(
                    "stage:{:?}:{:?}:{:?}:{}",
                    ev.stage(),
                    ev.boundary(),
                    ev.seq(),
                    ev.window().unwrap_or("")
                ));
            }
        })
        .on_frame_encoded(move |f| {
            t_enc.borrow_mut().push(format!("encoded:{}", f.seq()));
            enc_meta.borrow_mut().push((
                f.seq(),
                f.outcome(),
                f.window().map(str::to_owned),
                f.refresh_hz(),
                f.presents_at().is_some(),
                f.present_returned().is_some(),
                f.cache_counts().is_some(),
            ));
        })
        .on_frame_drawn(move |rt| {
            t_drawn.borrow_mut().push("drawn".to_owned());
            drawn_sink.borrow_mut().push(rt.state);
        })
        .on_frame_observation_when(gate.clone(), move |obs| match obs {
            FrameObservation::Stage(ev) if ev.stage() == FrameStage::Redraw => {
                obs_sink
                    .borrow_mut()
                    .push(format!("obs_stage:{:?}:{:?}", ev.boundary(), ev.seq()));
            }
            FrameObservation::Encoded(f) => {
                obs_sink.borrow_mut().push(format!("obs_encoded:{}", f.seq()));
            }
            _ => {}
        })
        .on_window_focus(move |ev| {
            focus_sink.borrow_mut().push(ev.focused());
        });

    let mut stack = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    let _ = stack.pump();

    assert!(
        !stack.top_wants_gpu_timing(),
        "disabled FrameGate must not arm Android GPU timing"
    );

    // Invalid refresh rates are ignored; valid refresh rate propagates to FrameEncoded.
    stack.set_refresh_hz(f32::NAN);
    stack.set_refresh_hz(0.0);
    stack.set_refresh_hz(-60.0);
    stack.set_refresh_hz(120.0);

    let target0 = crate::time::now() + Duration::from_millis(8);
    stack.step_top_frame_at(1.0 / 120.0, Some(target0));

    // Frame 0: gate was disabled -> zero observation callbacks, full legacy hooks.
    assert!(obs_events.borrow().is_empty(), "disabled observation gate must stay silent");
    assert_eq!(*drawn_states.borrow(), vec![42]);
    assert_eq!(
        *encoded_meta.borrow(),
        vec![(0, FrameOutcome::Drawn, Some("main".to_owned()), Some(120.0), true, true, true)]
    );

    // Ordering: Redraw::Begin -> Runtime::Begin -> Runtime::End -> Redraw::End -> encoded:0 -> drawn.
    {
        let tl = timeline.borrow();
        let redraw_begin = tl.iter().position(|s| s == "stage:Redraw:Begin:Some(0):main").unwrap();
        let rt_begin = tl.iter().position(|s| s == "stage:Runtime:Begin:Some(0):main").unwrap();
        let rt_end = tl.iter().position(|s| s == "stage:Runtime:End:Some(0):main").unwrap();
        let redraw_end = tl.iter().position(|s| s == "stage:Redraw:End:Some(0):main").unwrap();
        let enc_idx = tl.iter().position(|s| s == "encoded:0").unwrap();
        let drawn_idx = tl.iter().position(|s| s == "drawn").unwrap();
        assert!(redraw_begin < rt_begin && rt_begin < rt_end && rt_end < redraw_end);
        assert!(redraw_end < enc_idx && enc_idx < drawn_idx);
    }

    // Enabling the gate arms `top_wants_gpu_timing` and delivers observations on frame 1.
    gate.set_enabled(true);
    assert!(
        stack.top_wants_gpu_timing(),
        "enabled FrameGate must arm Android GPU timing"
    );

    let target1 = crate::time::now() + Duration::from_millis(8);
    stack.step_top_frame_at(1.0 / 120.0, Some(target1));
    assert_eq!(
        *obs_events.borrow(),
        vec![
            "obs_stage:Begin:Some(1)".to_owned(),
            "obs_stage:End:Some(1)".to_owned(),
            "obs_encoded:1".to_owned(),
        ]
    );

    // Focus toggle reports to on_window_focus.
    stack.set_host_focused(false);
    stack.set_host_focused(true);
    assert!(focus_events.borrow().contains(&false));
    assert!(focus_events.borrow().contains(&true));

    gate.set_enabled(false);
    assert!(!stack.top_wants_gpu_timing());
}

#[test]
fn page_from_shared_spec_retains_and_delivers_all_frame_hooks() {
    let encoded_keys = Arc::new(Mutex::new(Vec::<(u64, Option<String>, Option<f64>)>::new()));
    let stages = Arc::new(Mutex::new(Vec::<(FrameStage, StageBoundary, Option<u64>)>::new()));
    let drawn_values = Arc::new(Mutex::new(Vec::<(Option<String>, u32)>::new()));
    let obs_seqs = Arc::new(Mutex::new(Vec::<u64>::new()));

    let gate = FrameGate::new(true);

    let enc_sink = Arc::clone(&encoded_keys);
    let stage_sink = Arc::clone(&stages);
    let drawn_sink = Arc::clone(&drawn_values);
    let obs_sink = Arc::clone(&obs_seqs);

    let shared_state = SharedState::new(77u32);
    let primary_app = App::new(AppSpec::new("Primary", (360.0, 800.0), || 0u32, |_, _| el()));
    shared_state.set_defaults_any(Box::new(SharedWindowDefaults::from_app(&primary_app)));

    let spec = SharedWindowSpec::new("inspector", "Inspector", (360.0, 800.0), |_: &u32, _| el())
        .on_frame_encoded(move |f| {
            enc_sink.lock().unwrap().push((
                f.seq(),
                f.window().map(str::to_owned),
                f.refresh_hz(),
            ));
        })
        .on_frame_stage(move |ev| {
            if ev.stage() == FrameStage::Redraw {
                stage_sink
                    .lock()
                    .unwrap()
                    .push((ev.stage(), ev.boundary(), ev.seq()));
            }
        })
        .on_frame_drawn(move |rt| {
            drawn_sink
                .lock()
                .unwrap()
                .push((rt.window_key().map(str::to_owned), rt.state));
        })
        .on_frame_observation_when(gate.clone(), move |obs| {
            if let FrameObservation::Encoded(f) = obs {
                obs_sink.lock().unwrap().push(f.seq());
            }
        });

    let mut entry = PageEntry::from_shared_spec(
        spec,
        Rc::clone(&shared_state),
        WindowHandle::new("inspector"),
    );

    assert!(entry.0.wants_gpu_timing(), "enabled shared-page gate must request GPU timing");

    let wake = noop_waker();
    let target = crate::time::now() + Duration::from_millis(11);
    entry
        .0
        .step_headless_frame(1.0 / 90.0, StackEnv::default(), &wake, Some(target), Some(90.0));

    assert_eq!(
        *encoded_keys.lock().unwrap(),
        vec![(0, Some("inspector".to_owned()), Some(90.0))]
    );
    assert_eq!(
        *stages.lock().unwrap(),
        vec![
            (FrameStage::Redraw, StageBoundary::Begin, Some(0)),
            (FrameStage::Redraw, StageBoundary::End, Some(0)),
        ]
    );
    assert_eq!(*drawn_values.lock().unwrap(), vec![(Some("inspector".to_owned()), 77)]);
    assert_eq!(*obs_seqs.lock().unwrap(), vec![0]);

    gate.set_enabled(false);
    assert!(!entry.0.wants_gpu_timing());
}

#[test]
fn touch_input_dispatch_populates_input_to_frame_on_next_frame_only() {
    let latencies = Rc::new(RefCell::new(Vec::<Option<Duration>>::new()));
    let lat_sink = Rc::clone(&latencies);

    let app = App::new(AppSpec::new("Touch", (360.0, 800.0), || (), |_, _| el()))
        .on_frame_encoded(move |f| {
            lat_sink.borrow_mut().push(f.input_to_frame());
        });

    let mut stack = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    let _ = stack.pump();

    stack.touch(1, TouchPhase::Started, 40.0, 40.0, 0.0);
    stack.step_top_frame(1.0 / 60.0);
    stack.step_top_frame(1.0 / 60.0);

    let recorded = latencies.borrow();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[0].is_some(), "frame following touch must report input_to_frame");
    assert!(recorded[1].is_none(), "idle frame without new input must report None");
}

#[test]
fn android_gpu_telemetry_correlates_gpu_times_and_deduplicates_gpu_meta() {
    assert!(!should_arm_gpu_timing(false, false));
    assert!(should_arm_gpu_timing(true, false));
    assert!(should_arm_gpu_timing(false, true));
    assert!(should_arm_gpu_timing(true, true));

    assert_eq!(backend_str(rune_gpu::Backend::Vulkan), "vulkan");
    assert_eq!(backend_str(rune_gpu::Backend::Gl), "gl");
    assert_eq!(present_mode_str(rune_gpu::PresentMode::Fifo), "Fifo");
    assert_eq!(present_mode_str(rune_gpu::PresentMode::Mailbox), "Mailbox");

    let t0 = crate::time::now();
    let enc = t0 + Duration::from_millis(10);
    assert_eq!(
        compute_report_started(t0, Duration::from_millis(3), Some(enc)),
        t0 + Duration::from_millis(3)
    );
    assert_eq!(
        compute_report_started(t0, Duration::from_millis(25), Some(enc)),
        enc,
        "shifted start must clamp at encoded timestamp"
    );

    let gate = FrameGate::new(true);
    let metas = Rc::new(RefCell::new(Vec::<String>::new()));
    let gpu_times = Rc::new(RefCell::new(Vec::<CompletedGpuTime>::new()));
    let frame_gpu_stats = Rc::new(RefCell::new(Vec::<(u64, Option<u32>, u16, u8)>::new()));

    let m_sink = Rc::clone(&metas);
    let gt_sink = Rc::clone(&gpu_times);
    let gs_sink = Rc::clone(&frame_gpu_stats);

    let obs = new_host_observability(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| match ev {
                    FrameObservation::GpuMeta(meta) => {
                        m_sink.borrow_mut().push(meta.adapter_name.to_string());
                    }
                    FrameObservation::GpuTime(gt) => {
                        gt_sink.borrow_mut().push(gt);
                    }
                    FrameObservation::Encoded(enc) => {
                        if let Some(stats) = enc.gpu_stats() {
                            gs_sink.borrow_mut().push((
                                enc.seq(),
                                stats.gpu_us,
                                stats.draw_calls,
                                stats.render_passes,
                            ));
                        }
                    }
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let slot: Option<ObservationSlot> = obs.observation_slot();
    let mut reports = FrameReports::with_observability(None, obs.wants_stages(), slot, Some("main"));
    let mut telemetry = AndroidGpuTelemetry::new();

    let key_a = (1u64, rune_gpu::TextureFormat::Rgba8UnormSrgb, rune_gpu::PresentMode::Fifo, 2u32, false);
    let mk_meta = |name: &str| GpuMeta {
        adapter_name: Arc::from(name),
        backend: "vulkan",
        present_mode: "Fifo",
        ..GpuMeta::default()
    };

    // Frame 0: arm timer_seq 100 -> obs_seq 0; stage GpuMeta; no GPU completion yet.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        let (epoch, seq) = reports.obs_fast_path_target().unwrap();
        assert_eq!(seq, 0);
        telemetry.record_armed(100, seq);
        telemetry.record_frame_stats(12, 2, 100, Some("whole"));
        telemetry.stage_gpu_meta_if_changed(epoch, key_a, || mk_meta("Adreno 750"));
        scope.end();
        telemetry.deliver_post_frame(&mut reports, seq, true);
        let now = crate::time::now();
        reports.drawn(Some(now), None, now, 1.0);
        reports.end_attempt(saved);
    }

    // Frame 1: same gate_epoch + key -> GpuMeta deduplicated; timer_seq 100 completes (backfill
    // for seq 0), timer_seq 101 completes same-frame (attaches inline to seq 1), unknown timer_seq
    // 999 is ignored.
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        let (epoch, seq) = reports.obs_fast_path_target().unwrap();
        assert_eq!(seq, 1);
        telemetry.record_armed(101, seq);
        telemetry.on_completed_timer_sample(100, 1_450);
        telemetry.on_completed_timer_sample(999, 8_888);
        telemetry.on_completed_timer_sample(101, 920);
        telemetry.record_frame_stats(8, 1, 100, Some("whole"));
        telemetry.stage_gpu_meta_if_changed(epoch, key_a, || mk_meta("should-not-emit"));
        scope.end();
        telemetry.deliver_post_frame(&mut reports, seq, true);
        let now = crate::time::now();
        reports.drawn(Some(now), None, now, 1.0);
        reports.end_attempt(saved);
    }

    assert_eq!(*metas.borrow(), vec!["Adreno 750".to_owned()]);
    assert_eq!(*gpu_times.borrow(), vec![CompletedGpuTime { seq: 0, gpu_us: 1_450 }]);
    assert_eq!(
        *frame_gpu_stats.borrow(),
        vec![(0, None, 12, 2), (1, Some(920), 8, 1)]
    );

    // Invalidating GPU meta (e.g. surface reattach) forces re-emission on frame 2.
    telemetry.invalidate_gpu_meta();
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        let (epoch, seq) = reports.obs_fast_path_target().unwrap();
        telemetry.record_frame_stats(4, 1, 100, Some("whole"));
        telemetry.stage_gpu_meta_if_changed(epoch, key_a, || mk_meta("Adreno 750 (reattached)"));
        scope.end();
        telemetry.deliver_post_frame(&mut reports, seq, true);
        let now = crate::time::now();
        reports.drawn(Some(now), None, now, 0.5);
        reports.end_attempt(saved);
    }
    assert_eq!(
        *metas.borrow(),
        vec!["Adreno 750".to_owned(), "Adreno 750 (reattached)".to_owned()]
    );
    assert_eq!(telemetry.damage_snapshot().whole_frames, 3);

    // Clearing pending telemetry drops staged GPU times cleanly when observation turns off.
    telemetry.record_armed(102, 3);
    telemetry.on_completed_timer_sample(102, 777);
    telemetry.clear_pending();
    {
        let mut scope = obs.enter_frame(&mut reports);
        let saved = scope.saved_attempt();
        let (_epoch, seq) = reports.obs_fast_path_target().unwrap();
        scope.end();
        telemetry.deliver_post_frame(&mut reports, seq, true);
        let now = crate::time::now();
        reports.drawn(Some(now), None, now, 0.2);
        reports.end_attempt(saved);
    }
    assert_eq!(
        *gpu_times.borrow(),
        vec![CompletedGpuTime { seq: 0, gpu_us: 1_450 }],
        "cleared pending GPU times must not be delivered"
    );
}

#[test]
fn embed_damage_report_preserves_partial_scroll_blit_and_whole_reasons() {
    use crate::platform::embed_frame::{EmbedDamageReport, resolve_embed_damage_report};
    use crate::render::KeptDraw;

    assert_eq!(
        resolve_embed_damage_report(true, 18, None, Ok(KeptDraw::Partial)),
        EmbedDamageReport { damage_pct: 18, whole_why: None }
    );
    assert_eq!(
        resolve_embed_damage_report(true, 18, None, Ok(KeptDraw::PartialWholePresent)),
        EmbedDamageReport {
            damage_pct: 100,
            whole_why: Some("whole present")
        }
    );
    assert_eq!(
        resolve_embed_damage_report(true, 18, None, Ok(KeptDraw::Whole)),
        EmbedDamageReport { damage_pct: 100, whole_why: Some("kept behind") }
    );
    assert_eq!(
        resolve_embed_damage_report(true, 18, None, Err("backdrop blur")),
        EmbedDamageReport { damage_pct: 100, whole_why: Some("backdrop blur") }
    );
    assert_eq!(
        resolve_embed_damage_report(false, 100, Some("first frame"), Ok(KeptDraw::Whole)),
        EmbedDamageReport { damage_pct: 100, whole_why: Some("first frame") }
    );
    assert_eq!(
        resolve_embed_damage_report(false, 100, Some("scroll blit"), Ok(KeptDraw::Whole)),
        EmbedDamageReport { damage_pct: 100, whole_why: Some("scroll blit") }
    );
}

#[test]
fn android_compositor_quiet_skip_and_gpu_timing_gating() {
    use crate::compose::{Compositor, Frame};
    use crate::{Env, Runtime};
    use rune_gpu::Features;

    struct StubCompositor {
        draws_own: bool,
        animating: bool,
    }
    impl Compositor<bool> for StubCompositor {
        fn render(&mut self, _f: &mut Frame<'_, bool>) {}
        fn draws_own(&self) -> bool { self.draws_own }
        fn animating(&self) -> bool { self.animating }
    }

    let mut rt = Runtime::new(
        false,
        |with_effect: &bool, _| {
            if *with_effect { el().size(40.0, 40.0).effect(1) } else { el().size(40.0, 40.0) }
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let idle: Box<dyn Compositor<bool>> = Box::new(StubCompositor { draws_own: false, animating: false });
    let active_own: Box<dyn Compositor<bool>> = Box::new(StubCompositor { draws_own: true, animating: false });
    let active_anim: Box<dyn Compositor<bool>> = Box::new(StubCompositor { draws_own: false, animating: true });

    assert!(!compositor_blocks_unchanged_skip::<bool>(None, rt.core()));
    assert!(!compositor_blocks_unchanged_skip(Some(idle.as_ref()), rt.core()));
    assert!(compositor_blocks_unchanged_skip(Some(active_own.as_ref()), rt.core()));
    assert!(compositor_blocks_unchanged_skip(Some(active_anim.as_ref()), rt.core()));

    rt.core_mut().frame.request_compositor_redraw();
    assert!(compositor_blocks_unchanged_skip(Some(idle.as_ref()), rt.core()));
    assert!(rt.core_mut().frame.take_compositor_redraw());
    assert!(!compositor_blocks_unchanged_skip(Some(idle.as_ref()), rt.core()));

    rt.update(|with_effect, _| *with_effect = true);
    rt.frame(0.0);
    assert!(rt.core().paint.has_compositor_markers());
    assert!(compositor_blocks_unchanged_skip(Some(idle.as_ref()), rt.core()));
    assert!(!compositor_blocks_unchanged_skip::<bool>(None, rt.core()));

    assert!(can_record_android_presented(true, false, false, false));
    assert!(!can_record_android_presented(false, false, false, false));
    assert!(!can_record_android_presented(true, true, false, false));
    assert!(!can_record_android_presented(true, false, true, false));
    assert!(!can_record_android_presented(true, false, false, true));

    let none = Features::empty();
    let ts = Features::TIMESTAMP_QUERY;
    let ts_enc = Features::TIMESTAMP_QUERY | Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
    assert!(!can_time_android_gpu(false, false, ts_enc));
    assert!(!can_time_android_gpu(true, true, ts_enc));
    assert!(!can_time_android_gpu(true, false, none));
    assert!(can_time_android_gpu(true, false, ts));
    assert!(can_time_android_gpu(true, false, ts_enc));

    assert!(!use_encoder_gpu_timer(false, ts_enc));
    assert!(!use_encoder_gpu_timer(true, none));
    assert!(!use_encoder_gpu_timer(true, ts));
    assert!(!use_encoder_gpu_timer(true, Features::TIMESTAMP_QUERY_INSIDE_ENCODERS));
    assert!(use_encoder_gpu_timer(true, ts_enc));
}
#[test]
fn android_display_timing_correlates_present_ids_and_rejects_invalid_samples() {
    use crate::frame::present_time::DisplayTimingTracker;
    use crate::frame::stage::CompletedPresentTime;
    use rune_gpu::PastPresentationTiming;

    let sample = |id: u32, actual: u64| PastPresentationTiming {
        present_id: id,
        desired_present_time_ns: 0,
        actual_present_time_ns: actual,
        earliest_present_time_ns: actual,
        present_margin_ns: 0,
    };

    let now = crate::time::now();
    let now_ns = 1_000_000_000_000u64;
    let mut tracker = DisplayTimingTracker::new();
    tracker.set_refresh_duration_ns(Some(0));
    assert_eq!(tracker.refresh_duration_ns(), None);
    tracker.set_refresh_duration_ns(Some(8_333_333));
    assert_eq!(tracker.refresh_duration_ns(), Some(8_333_333));

    let (id1, _) = tracker.alloc_and_record(1, 0, 10, Some(now + Duration::from_millis(8)), now, now_ns);
    let (id2, _) = tracker.alloc_and_record(1, 0, 11, Some(now + Duration::from_millis(16)), now, now_ns);
    let (id3, _) = tracker.alloc_and_record(1, 0, 12, Some(now + Duration::from_millis(24)), now, now_ns);
    let (id4, _) = tracker.alloc_and_record(1, 0, 13, Some(now + Duration::from_millis(32)), now, now_ns);
    assert_ne!(id1, 0);
    assert_eq!(id2, id1 + 1);

    let mut out = Vec::new();
    tracker.ingest(
        &[
            sample(0, now_ns + 5_000_000),
            sample(999, now_ns + 6_000_000),
            sample(id1, now_ns + 9_500_000),
            sample(id2, now_ns + 15_500_000),
            sample(id3, 0),
            sample(id4, now_ns + 33_000_000),
        ],
        now_ns + 34_000_000,
        |_, _, pt| out.push(pt),
        |_, _| {},
    );
    assert_eq!(
        out,
        vec![
            CompletedPresentTime { seq: 10, present_dt_us: None, target_lag_us: Some(1_500) },
            CompletedPresentTime { seq: 11, present_dt_us: Some(6_000), target_lag_us: Some(-500) },
            CompletedPresentTime { seq: 13, present_dt_us: None, target_lag_us: Some(1_000) },
        ]
    );

    // Skewed timestamp (> 60 s from submitted_ns) is discarded before updating cadence history so
    // it neither emits a bogus sample nor poisons subsequent valid frame cadence.
    let (id5, _) = tracker.alloc_and_record(1, 0, 14, Some(now), now, now_ns);
    let (id5a, _) = tracker.alloc_and_record(1, 0, 140, Some(now + Duration::from_millis(41)), now, now_ns);
    let (id5b, _) = tracker.alloc_and_record(1, 0, 141, Some(now + Duration::from_millis(49)), now, now_ns);
    out.clear();
    tracker.ingest(
        &[
            sample(id5, now_ns + 120_000_000_000),
            sample(id5a, now_ns + 41_000_000),
            sample(id5b, now_ns + 49_000_000),
        ],
        now_ns + 50_000_000,
        |_, _, pt| out.push(pt),
        |_, _| {},
    );
    assert_eq!(
        out,
        vec![
            CompletedPresentTime { seq: 140, present_dt_us: None, target_lag_us: Some(0) },
            CompletedPresentTime { seq: 141, present_dt_us: Some(8_000), target_lag_us: Some(0) },
        ]
    );

    // Clear drops pending entries and cadence while advancing next_id so old tags cannot alias.
    let (id6, _) = tracker.alloc_and_record(1, 0, 15, None, now, now_ns);
    tracker.clear();
    assert_eq!(tracker.refresh_duration_ns(), None);
    let (id7, _) = tracker.alloc_and_record(1, 0, 16, None, now, now_ns);
    assert_ne!(id6, id7);
    assert_ne!(id7, 0);
    out.clear();
    tracker.ingest(&[sample(id6, now_ns + 1_000_000)], now_ns + 1_000_000, |_, _, pt| out.push(pt), |_, _| {});
    assert!(out.is_empty());

    // AndroidGpuTelemetry clears stale correlations on swapchain generation change and delivers
    // FrameObservation::PresentedTime through FrameReports.
    let gate = FrameGate::new(true);
    let seen = Rc::new(RefCell::new(Vec::<CompletedPresentTime>::new()));
    let seen_cb = Rc::clone(&seen);
    let obs = new_host_observability(
        WindowObservability {
            on_frame_observation: Some(ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| {
                    if let FrameObservation::PresentedTime(pt) = ev {
                        seen_cb.borrow_mut().push(pt);
                    }
                }),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    use crate::platform::android::surface::telemetry::SharedDisplayTiming;
    let slot: Option<ObservationSlot> = obs.observation_slot();
    let owner = slot.as_ref().unwrap().observer_id();
    let ep = gate.state().1;
    let mut reports = FrameReports::with_observability(None, obs.wants_stages(), slot, Some("main"));
    let shared = SharedDisplayTiming::new_handle();
    let stale_id = shared.borrow_mut().record_present_submitted(1, owner, ep, || reports.observation_slot(), 20, None, now, now_ns).unwrap();
    let live_id = shared.borrow_mut().record_present_submitted(2, owner, ep, || reports.observation_slot(), 21, Some(now + Duration::from_millis(4)), now, now_ns).unwrap();
    shared.borrow_mut().ingest(
        &[sample(stale_id, now_ns + 1_000_000), sample(live_id, now_ns + 5_000_000)],
        now_ns + 5_000_000,
    );
    let mut scope = obs.enter_frame(&mut reports);
    let saved = scope.saved_attempt();
    scope.end();
    let _ = SharedDisplayTiming::deliver_all(&shared, None);
    reports.end_attempt(saved);
    assert_eq!(
        *seen.borrow(),
        vec![CompletedPresentTime { seq: 21, present_dt_us: None, target_lag_us: Some(1_000) }]
    );

    // Draining a full 16-frame burst (exceeding the 8-entry GPU timer ring) retains all 16 samples.
    seen.borrow_mut().clear();
    let mut batch = Vec::with_capacity(16);
    for i in 0u64..16 {
        let target = now + Duration::from_millis((i + 1) * 8);
        let id = shared.borrow_mut().record_present_submitted(2, owner, ep, || reports.observation_slot(), 100 + i, Some(target), now, now_ns).unwrap();
        batch.push(sample(id, now_ns + (i + 1) * 8_000_000));
    }
    shared.borrow_mut().ingest(&batch, now_ns + 16 * 8_000_000);
    let mut scope2 = obs.enter_frame(&mut reports);
    let saved2 = scope2.saved_attempt();
    scope2.end();
    let _ = SharedDisplayTiming::deliver_all(&shared, None);
    reports.end_attempt(saved2);
    let delivered = seen.borrow();
    assert_eq!(delivered.len(), 16, "all 16 completed present-time samples must be retained");
    assert_eq!(delivered[0].seq, 100);
    assert_eq!(delivered[15].seq, 115);
    assert_eq!(delivered[15].present_dt_us, Some(8_000));
}

#[test]
fn android_acquire_and_present_worker_attribution_checks_session_and_preserves_none() {
    use super::surface::telemetry::{
        PresentWaitRecord, PresentWorkerOrigin, build_frame_acquire_timing, deliver_acquire_timing,
        resolve_waited_on_seq,
    };
    use crate::frame::stage::ObserverSession;
    use crate::{FrameAcquireTiming, FrameGate, FrameObservation, ObservationSpan};

    let session_a0 = ObserverSession {
        observer_id: 1,
        epoch: 0,
    };
    let session_a1 = ObserverSession {
        observer_id: 1,
        epoch: 1,
    };
    let session_b0 = ObserverSession {
        observer_id: 2,
        epoch: 0,
    };
    let origin = PresentWorkerOrigin {
        session: session_a0,
        seq: 4,
    };

    assert_eq!(resolve_waited_on_seq(Some(origin), session_a0), Some(4));
    assert_eq!(resolve_waited_on_seq(Some(origin), session_a1), None);
    assert_eq!(resolve_waited_on_seq(Some(origin), session_b0), None);
    assert_eq!(resolve_waited_on_seq(None, session_a0), None);

    let now = crate::time::now();
    let w_span = ObservationSpan {
        completed_at: now,
        duration: Duration::from_millis(3),
    };
    let i_span = ObservationSpan {
        completed_at: now + Duration::from_millis(1),
        duration: Duration::from_millis(1),
    };

    assert_eq!(build_frame_acquire_timing(session_a0, 5, None, None), None);
    assert_eq!(
        build_frame_acquire_timing(
            session_a0,
            5,
            Some(PresentWaitRecord {
                span: w_span,
                origin: Some(origin),
            }),
            Some(i_span),
        ),
        Some(FrameAcquireTiming {
            seq: 5,
            waited_on_seq: Some(4),
            prev_worker_wait: Some(w_span),
            image_wait: Some(i_span),
        })
    );
    // Cross-page wait preserves measured prev_worker_wait while clearing waited_on_seq.
    assert_eq!(
        build_frame_acquire_timing(
            session_b0,
            0,
            Some(PresentWaitRecord {
                span: w_span,
                origin: Some(origin),
            }),
            None,
        ),
        Some(FrameAcquireTiming {
            seq: 0,
            waited_on_seq: None,
            prev_worker_wait: Some(w_span),
            image_wait: None,
        })
    );

    // Disabled gate skips acquire delivery; enabled gate delivers while scope is open.
    let gate = FrameGate::new(false);
    let acqs = Rc::new(RefCell::new(Vec::<FrameAcquireTiming>::new()));
    let workers = Rc::new(RefCell::new(Vec::<crate::PresentWorkerTiming>::new()));
    let (asink, wsink) = (Rc::clone(&acqs), Rc::clone(&workers));
    let obs = crate::frame::stage::HostObservability::new(
        crate::frame::stage::WindowObservability {
            on_frame_observation: Some(crate::frame::stage::ObservationRegistration {
                gate: gate.clone(),
                hook: Box::new(move |ev| match ev {
                    FrameObservation::Acquire(a) => asink.borrow_mut().push(*a),
                    FrameObservation::PresentWorker(w) => wsink.borrow_mut().push(*w),
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some("main"),
    );
    let mut reports = crate::frame::encoded::FrameReports::with_observability(
        None,
        true,
        obs.observation_slot(),
        Some("main"),
    );
    {
        let mut scope = obs.enter_frame(&mut reports);
        assert_eq!(reports.obs_session(), None);
        deliver_acquire_timing(&reports, None, Some(i_span));
        scope.end();
        reports.end_attempt(scope.saved_attempt());
    }
    assert!(acqs.borrow().is_empty());

    gate.set_enabled(true);
    let _session = {
        let mut scope = obs.enter_frame(&mut reports);
        let (session, seq) = reports.obs_session().expect("enabled session");
        assert_eq!(seq, 0);
        deliver_acquire_timing(&reports, None, Some(i_span));
        #[cfg(not(target_arch = "wasm32"))]
        {
            use super::surface::telemetry::{
                capture_worker_origin, record_offloaded_present_timing,
            };
            assert_eq!(capture_worker_origin(true, &reports), None);
            let (origin, ui_tid) = capture_worker_origin(false, &reports).expect("worker origin");
            assert_eq!(origin, PresentWorkerOrigin { session, seq });
            // Same-thread (inline fallback) call must NOT emit a PresentWorkerTiming event.
            record_offloaded_present_timing(Some((origin, ui_tid)), now, now);
            let t0 = crate::time::now();
            let mut worker = crate::frame::present_worker::PresentWorker::spawn().expect("worker");
            assert!(!worker.is_busy() && !worker.is_inline());
            worker.run(move || {
                let t1 = crate::time::now();
                record_offloaded_present_timing(Some((origin, ui_tid)), t0, t1);
            });
            assert!(worker.is_busy());
            worker.wait();
            assert!(!worker.is_busy());
        }
        scope.end();
        reports.end_attempt(scope.saved_attempt());
        session
    };
    assert_eq!(acqs.borrow().len(), 1);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let w = workers.borrow();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].seq, 0);
        assert!(w[0].submit.is_some() && w[0].present.is_some());
    }

    // Inner GPU-loss guard skipping get_texture must keep image_wait as None.
    let mut skipped_timer = super::surface::telemetry::ImageAcquireTimer::new(true, None);
    let skipped = super::surface::acquire_guarded(
        || true,
        true,
        || skipped_timer.record(|| super::surface::AcquireOutcome::Ready(())),
        || Ok(()),
    );
    assert!(matches!(
        skipped,
        crate::frame::host_step::Acquire::Missed(crate::window::Missed::Unconfigured)
    ));
    assert_eq!(skipped_timer.finish(), None);

    // When get_texture actually runs, image_wait is recorded when measuring and None when disabled.
    let mut ok_timer = super::surface::telemetry::ImageAcquireTimer::new(true, None);
    let ok = super::surface::acquire_guarded(
        || false,
        true,
        || ok_timer.record(|| super::surface::AcquireOutcome::Ready(42u32)),
        || Ok(()),
    );
    assert!(matches!(ok, crate::frame::host_step::Acquire::Ready(42)));
    assert!(ok_timer.finish().is_some());

    let mut off_timer = super::surface::telemetry::ImageAcquireTimer::new(false, None);
    let off = super::surface::acquire_guarded(
        || false,
        true,
        || off_timer.record(|| super::surface::AcquireOutcome::Ready(())),
        || Ok(()),
    );
    assert!(matches!(off, crate::frame::host_step::Acquire::Ready(())));
    assert_eq!(off_timer.finish(), None);
}
