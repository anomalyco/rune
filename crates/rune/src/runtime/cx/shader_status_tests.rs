use std::cell::Cell;
use std::mem::size_of;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::{Cx, El, Env, Runtime, ShaderSpec, ShaderStatus, col, el, memo, region};

const VALID_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    return rune_sample(in.uv);
}
"#;

const OTHER_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

#[test]
fn default_and_unknown_shader_status_is_pending_without_panic() {
    assert_eq!(size_of::<ShaderStatus>(), 1);
    assert_eq!(ShaderStatus::default(), ShaderStatus::Pending);
    assert!(ShaderStatus::Pending.is_pending());
    assert!(!ShaderStatus::Pending.is_ready());
    assert!(!ShaderStatus::Pending.is_failed());
    assert!(!ShaderStatus::Ready.is_pending());
    assert!(ShaderStatus::Ready.is_ready());
    assert!(!ShaderStatus::Ready.is_failed());
    assert!(!ShaderStatus::Failed.is_pending());
    assert!(!ShaderStatus::Failed.is_ready());
    assert!(ShaderStatus::Failed.is_failed());

    let unknown = ShaderSpec::new(VALID_WGSL);
    let same_content = ShaderSpec::new(VALID_WGSL);
    let different_entry = ShaderSpec::with_entry_point(VALID_WGSL, "fs_alt");

    struct S {
        spec: ShaderSpec,
        seen_status: Cell<ShaderStatus>,
        seen_ready: Cell<bool>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.seen_status.set(cx.shader_status(&s.spec));
        s.seen_ready.set(cx.is_shader_ready(&s.spec));
        el().key("root").size(20.0, 20.0)
    }

    let mut rt = Runtime::new(
        S {
            spec: unknown.clone(),
            seen_status: Cell::new(ShaderStatus::Ready),
            seen_ready: Cell::new(true),
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );

    assert_eq!(rt.shader_status(&unknown), ShaderStatus::Pending);
    assert!(!rt.is_shader_ready(&unknown));
    assert_eq!(rt.shader_status(&different_entry), ShaderStatus::Pending);

    rt.frame(0.0);
    assert_eq!(rt.state.seen_status.get(), ShaderStatus::Pending);
    assert!(!rt.state.seen_ready.get());

    // Distinct `ShaderSpec` values with identical source + entry point share one content hash.
    rt.set_shader_status(&same_content, ShaderStatus::Ready);
    assert_eq!(rt.shader_status(&unknown), ShaderStatus::Ready);
    assert!(rt.is_shader_ready(&unknown));
    assert_eq!(rt.shader_status(&different_entry), ShaderStatus::Pending);
}

#[test]
fn pending_to_ready_transition_rebuilds_view_and_notifies_live_wake() {
    struct S {
        spec: ShaderSpec,
        views: Cell<u32>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        let key = if cx.is_shader_ready(&s.spec) { "shaded" } else { "fallback" };
        el().key(key).size(40.0, 40.0)
    }

    let spec = ShaderSpec::new(VALID_WGSL);
    let mut rt = Runtime::new(
        S { spec: spec.clone(), views: Cell::new(0) },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    rt.set_live_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::AcqRel);
    }));

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(rt.find("fallback").is_some());
    assert!(rt.find("shaded").is_none());
    assert_eq!(wakes.load(Ordering::Acquire), 0);
    assert!(!rt.live_pending());

    // Setting `Pending` while already `Pending` is a no-op.
    rt.set_shader_status(&spec, ShaderStatus::Pending);
    assert_eq!(wakes.load(Ordering::Acquire), 0);
    assert!(!rt.live_pending());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1);

    // Transitioning `Pending -> Ready` notifies the live waker and marks the view dirty.
    rt.set_shader_status(&spec, ShaderStatus::Ready);
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert!(rt.live_pending());
    assert_eq!(rt.shader_status(&spec), ShaderStatus::Ready);
    assert!(rt.is_shader_ready(&spec));

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert!(rt.find("shaded").is_some());
    assert!(rt.find("fallback").is_none());
    assert!(!rt.live_pending());

    // Re-reporting `Ready` is idempotent: no extra wake and no extra view rebuild.
    rt.set_shader_status(&spec, ShaderStatus::Ready);
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert!(!rt.live_pending());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
}

#[test]
fn pending_to_failed_transition_rebuilds_view_and_notifies_live_wake() {
    struct S {
        spec: ShaderSpec,
        views: Cell<u32>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        let key = match cx.shader_status(&s.spec) {
            ShaderStatus::Pending => "pending",
            ShaderStatus::Ready => "ready",
            ShaderStatus::Failed => "plain-fade",
        };
        el().key(key).size(40.0, 40.0)
    }

    let spec = ShaderSpec::new("not valid wgsl !!!");
    let mut rt = Runtime::new(
        S { spec: spec.clone(), views: Cell::new(0) },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    rt.set_live_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::AcqRel);
    }));

    rt.frame(0.0);
    assert!(rt.find("pending").is_some());
    assert_eq!(wakes.load(Ordering::Acquire), 0);

    rt.set_shader_status(&spec, ShaderStatus::Failed);
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert!(rt.live_pending());
    assert_eq!(rt.shader_status(&spec), ShaderStatus::Failed);
    assert!(!rt.is_shader_ready(&spec));

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert!(rt.find("plain-fade").is_some());
    assert!(!rt.live_pending());
}

#[test]
fn unwatched_shader_status_updates_never_rebuild_or_wake() {
    struct S {
        watched: ShaderSpec,
        unwatched: ShaderSpec,
        show_unwatched: bool,
        views: Cell<u32>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        let a = if cx.is_shader_ready(&s.watched) { "a-ready" } else { "a-pending" };
        let b = if s.show_unwatched {
            if cx.is_shader_ready(&s.unwatched) { "b-ready" } else { "b-pending" }
        } else {
            "b-hidden"
        };
        col()
            .child(el().key(a).size(10.0, 10.0))
            .child(el().key(b).size(10.0, 10.0))
    }

    let watched = ShaderSpec::new(VALID_WGSL);
    let unwatched = ShaderSpec::new(OTHER_WGSL);
    let mut rt = Runtime::new(
        S {
            watched: watched.clone(),
            unwatched: unwatched.clone(),
            show_unwatched: false,
            views: Cell::new(0),
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    rt.set_live_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::AcqRel);
    }));

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);

    // Settling an unwatched shader records status silently without waking or rebuilding.
    rt.set_shader_status(&unwatched, ShaderStatus::Ready);
    assert_eq!(wakes.load(Ordering::Acquire), 0);
    assert!(!rt.live_pending());
    assert_eq!(rt.shader_status(&unwatched), ShaderStatus::Ready);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1);

    // When the view later starts querying `unwatched`, it immediately observes `Ready`.
    rt.update(|s, _| s.show_unwatched = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert!(rt.find("b-ready").is_some());
    assert!(rt.find("a-pending").is_some());
}

#[test]
fn memo_and_region_invalidate_only_for_queried_shader_and_replay_reads() {
    struct S {
        spec: ShaderSpec,
        tick: u32,
        views: Cell<u32>,
        memo_builds: Cell<u32>,
        region_builds: Cell<u32>,
        static_builds: Cell<u32>,
    }
    fn count_real_build(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        let m = memo("shader-memo", 0u32, || {
            count_real_build(&s.memo_builds);
            let k = match cx.shader_status(&s.spec) {
                ShaderStatus::Pending => "m-pending",
                ShaderStatus::Ready => "m-ready",
                ShaderStatus::Failed => "m-failed",
            };
            col().child(el().key(k).size(10.0, 10.0))
        });
        let r = region("shader-region", || {
            count_real_build(&s.region_builds);
            let k = if cx.is_shader_ready(&s.spec) { "r-ready" } else { "r-pending" };
            col().child(el().key(k).size(10.0, 10.0))
        });
        let untouched = region("shader-static", || {
            count_real_build(&s.static_builds);
            col().child(el().key("static-leaf").size(10.0, 10.0))
        });
        col()
            .key(format!("tick-{}", s.tick))
            .child(m)
            .child(r)
            .child(untouched)
    }

    let spec = ShaderSpec::new(VALID_WGSL);
    let mut rt = Runtime::new(
        S {
            spec: spec.clone(),
            tick: 0,
            views: Cell::new(0),
            memo_builds: Cell::new(0),
            region_builds: Cell::new(0),
            static_builds: Cell::new(0),
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    rt.set_live_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::AcqRel);
    }));

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.memo_builds.get(), 1);
    assert_eq!(rt.state.region_builds.get(), 1);
    assert_eq!(rt.state.static_builds.get(), 1);
    assert!(rt.find("m-pending").is_some());
    assert!(rt.find("r-pending").is_some());

    // Unrelated root rebuild reuses all three scopes and replays the shader read.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);
    assert_eq!(rt.state.memo_builds.get(), 1);
    assert_eq!(rt.state.region_builds.get(), 1);
    assert_eq!(rt.state.static_builds.get(), 1);

    // Settling the replayed shader wakes and rebuilds ONLY the memo & region that read it.
    rt.set_shader_status(&spec, ShaderStatus::Ready);
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.state.memo_builds.get(), 2);
    assert_eq!(rt.state.region_builds.get(), 2);
    assert_eq!(rt.state.static_builds.get(), 1, "unrelated region must stay cached");
    assert!(rt.find("m-ready").is_some());
    assert!(rt.find("r-ready").is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn clear_shader_statuses_resets_settled_entries_to_pending() {
    let spec = ShaderSpec::new(VALID_WGSL);
    let mut rt = Runtime::new((), |_: &(), _| el(), (100.0, 100.0), Env::default());
    rt.set_shader_status(&spec, ShaderStatus::Ready);
    assert_eq!(rt.shader_status(&spec), ShaderStatus::Ready);
    rt.core().clear_shader_statuses();
    assert_eq!(rt.shader_status(&spec), ShaderStatus::Pending);
    assert!(!rt.is_shader_ready(&spec));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn worker_core_attach_wake_wakes_in_flight_prewarm_and_detects_already_completed() {
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::live::Wake;
    use crate::render::element_shader::worker::{EnqueueStatus, Priority, WorkerCore};
    use crate::render::pipelines::cache::ElementShaderPipelineKey;

    let mut worker: WorkerCore<u32, u32> = WorkerCore::default();
    let key_inflight = ElementShaderPipelineKey {
        content_hash: 0xAA,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
    };
    let key_done = ElementShaderPipelineKey {
        content_hash: 0xBB,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
    };

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let started_tx = Arc::new(std::sync::Mutex::new(started_tx));

    let stx = Arc::clone(&started_tx);
    let rrx = Arc::clone(&release_rx);
    assert_eq!(
        worker.enqueue(key_inflight, Priority::Prewarm, None, 1u32, move |_k, v, _cancel| {
            if let Ok(tx) = stx.lock() {
                tx.send(()).ok();
            }
            if let Ok(rx) = rrx.lock() {
                rx.recv_timeout(Duration::from_secs(2)).ok();
            }
            Ok(*v)
        }),
        EnqueueStatus::Pending,
    );
    assert!(
        started_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "prewarm job must start compiling on worker thread",
    );

    let (wake_tx, wake_rx) = mpsc::channel();
    let wake_count = Arc::new(AtomicUsize::new(0));
    let wc = Arc::clone(&wake_count);
    let wtx = std::sync::Mutex::new(wake_tx);
    let wake = Wake::new(Arc::new(move || {
        wc.fetch_add(1, Ordering::AcqRel);
        if let Ok(tx) = wtx.lock() {
            tx.send(()).ok();
        }
    }));

    // Attaching a wake while the Prewarm job is in-flight returns false and wakes on finish.
    assert!(!worker.attach_wake(key_inflight, &wake));
    release_tx.send(()).ok();
    assert!(
        wake_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "attached wake must fire when in-flight prewarm job settles",
    );
    assert_eq!(wake_count.load(Ordering::Acquire), 1);

    // Calling attach_wake after the job is already in `completed` returns true so caller drains.
    assert!(worker.attach_wake(key_inflight, &wake));
    let drained = worker.drain_completed();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].key, key_inflight);

    // Unwatched prewarm job completes with no wake attached, then attach_wake reports completed.
    assert_eq!(
        worker.enqueue(key_done, Priority::Prewarm, None, 2u32, |_k, v, _cancel| Ok(*v)),
        EnqueueStatus::Pending,
    );
    worker.wait_all();
    assert_eq!(wake_count.load(Ordering::Acquire), 1, "unwatched prewarm must not wake");
    assert!(worker.attach_wake(key_done, &wake));
    assert_eq!(worker.drain_completed().len(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_watched_prewarm_wakes_and_transitions_ready_and_failed() {
    use std::sync::mpsc;
    use std::time::Duration;

    use crate::frame::host_step::{flush_element_shader_statuses, watch_element_shaders};
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };

    let good = ShaderSpec::new(format!("// readiness-good\n{VALID_WGSL}"));
    let bad = ShaderSpec::new("// readiness-bad\nthis is not valid wgsl !!!");
    let unwatched = ShaderSpec::new(format!("// readiness-unwatched\n{OTHER_WGSL}"));

    struct S {
        good: ShaderSpec,
        bad: ShaderSpec,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let g = match cx.shader_status(&s.good) {
            ShaderStatus::Pending => "g-pending",
            ShaderStatus::Ready => "g-ready",
            ShaderStatus::Failed => "g-failed",
        };
        let b = match cx.shader_status(&s.bad) {
            ShaderStatus::Pending => "b-pending",
            ShaderStatus::Ready => "b-ready",
            ShaderStatus::Failed => "b-failed",
        };
        col()
            .child(el().key(g).size(20.0, 20.0))
            .child(el().key(b).size(20.0, 20.0))
    }

    let mut rt = Runtime::new(
        S { good: good.clone(), bad: bad.clone() },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    let (wake_tx, wake_rx) = mpsc::channel();
    let wake_count = Arc::new(AtomicUsize::new(0));
    let wc = Arc::clone(&wake_count);
    let wtx = std::sync::Mutex::new(wake_tx);
    rt.set_live_waker(Arc::new(move || {
        wc.fetch_add(1, Ordering::AcqRel);
        if let Ok(tx) = wtx.lock() {
            tx.send(()).ok();
        }
    }));

    rt.frame(0.0);
    assert!(rt.find("g-pending").is_some());
    assert!(rt.find("b-pending").is_some());

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(rt.live_wake());
    assert_eq!(renderer.shader_status(&gpu.device, &good), ShaderStatus::Pending);
    assert_eq!(renderer.shader_status(&gpu.device, &bad), ShaderStatus::Pending);

    // Unwatched prewarm must not wake the runtime.
    renderer.prewarm_shader(&gpu.device, &unwatched);
    renderer.wait_element_shaders();
    assert_eq!(wake_count.load(Ordering::Acquire), 0);
    assert_eq!(renderer.shader_status(&gpu.device, &unwatched), ShaderStatus::Ready);

    // Register watched hashes, then prewarm valid + invalid shaders and wait for wake.
    watch_element_shaders(&mut renderer, &gpu, rt.core_mut());
    renderer.prewarm_shader(&gpu.device, &good);
    renderer.prewarm_shader(&gpu.device, &bad);
    assert!(
        wake_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "watched prewarmed shader must wake runtime live_wake on settlement",
    );
    renderer.wait_element_shaders();
    assert_eq!(renderer.shader_status(&gpu.device, &good), ShaderStatus::Ready);
    assert_eq!(renderer.shader_status(&gpu.device, &bad), ShaderStatus::Failed);

    assert!(flush_element_shader_statuses(&mut renderer, &gpu, rt.core_mut()));
    assert_eq!(rt.shader_status(&good), ShaderStatus::Ready);
    assert!(rt.is_shader_ready(&good));
    assert_eq!(rt.shader_status(&bad), ShaderStatus::Failed);
    assert!(!rt.is_shader_ready(&bad));
    assert_eq!(rt.shader_status(&unwatched), ShaderStatus::Ready);

    rt.frame(1.0 / 60.0);
    assert!(rt.find("g-ready").is_some());
    assert!(rt.find("b-failed").is_some());
}


#[test]
fn reset_shader_statuses_clears_ready_and_failed_and_dirties_only_when_watched() {
    struct S { watched: ShaderSpec, views: Cell<u32>, memo_builds: Cell<u32> }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        memo("reset-memo", 0u32, || {
            if !crate::memo::is_verifying() {
                s.memo_builds.set(s.memo_builds.get() + 1);
            }
            let key = match cx.shader_status(&s.watched) {
                ShaderStatus::Pending => "m-pending",
                ShaderStatus::Ready => "m-ready",
                ShaderStatus::Failed => "m-failed",
            };
            col().child(el().key(key).size(20.0, 20.0))
        })
    }

    let watched = ShaderSpec::new(VALID_WGSL);
    let unwatched = ShaderSpec::new(OTHER_WGSL);
    let mut rt = Runtime::new(
        S { watched: watched.clone(), views: Cell::new(0), memo_builds: Cell::new(0) },
        view, (100.0, 100.0), Env::default(),
    );
    rt.frame(0.0);
    assert!(rt.find("m-pending").is_some());

    // Clearing only unwatched statuses resets them silently without dirtying the view.
    rt.set_shader_status(&unwatched, ShaderStatus::Ready);
    assert!(!rt.core_mut().reset_shader_statuses());
    assert_eq!(rt.shader_status(&unwatched), ShaderStatus::Pending);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1);

    // Clearing watched `Ready` (e.g. Web GPU-to-CPU fallback) marks dirty and invalidates memos.
    rt.set_shader_status(&watched, ShaderStatus::Ready);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("m-ready").is_some());
    assert!(rt.core_mut().reset_shader_statuses());
    assert_eq!(rt.shader_status(&watched), ShaderStatus::Pending);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 3);
    assert_eq!(rt.state.memo_builds.get(), 3);
    assert!(rt.find("m-pending").is_some());

    // Clearing watched `Failed` also resets cleanly to `Pending`.
    rt.set_shader_status(&watched, ShaderStatus::Failed);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("m-failed").is_some());
    assert!(rt.core_mut().reset_shader_statuses());
    assert_eq!(rt.shader_status(&watched), ShaderStatus::Pending);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("m-pending").is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn worker_core_detach_unwatched_prewarm_wakes_stops_prewarm_but_keeps_demand() {
    use std::sync::mpsc;
    use std::time::Duration;
    use crate::live::Wake;
    use crate::render::element_shader::worker::{EnqueueStatus, Priority, WorkerCore};
    use crate::render::pipelines::cache::ElementShaderPipelineKey;

    let mut worker: WorkerCore<u32, u32> = WorkerCore::default();
    let fmt = rune_gpu::TextureFormat::Rgba8Unorm;
    let key_active = ElementShaderPipelineKey { content_hash: 0x101, format: fmt };
    let key_queued = ElementShaderPipelineKey { content_hash: 0x102, format: fmt };
    let key_demand = ElementShaderPipelineKey { content_hash: 0x103, format: fmt };

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let started_tx = Arc::new(std::sync::Mutex::new(started_tx));
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));

    let prewarm_wakes = Arc::new(AtomicUsize::new(0));
    let pw = Arc::clone(&prewarm_wakes);
    let prewarm_wake = Wake::new(Arc::new(move || { pw.fetch_add(1, Ordering::AcqRel); }));
    let demand_wakes = Arc::new(AtomicUsize::new(0));
    let dw = Arc::clone(&demand_wakes);
    let demand_wake = Wake::new(Arc::new(move || { dw.fetch_add(1, Ordering::AcqRel); }));

    let stx = Arc::clone(&started_tx);
    let rrx = Arc::clone(&release_rx);
    assert_eq!(
        worker.enqueue(key_active, Priority::Prewarm, Some(Arc::clone(&prewarm_wake)), 1, move |_, v, _| {
            if let Ok(tx) = stx.lock() { tx.send(()).ok(); }
            if let Ok(rx) = rrx.lock() { rx.recv_timeout(Duration::from_secs(2)).ok(); }
            Ok(*v)
        }),
        EnqueueStatus::Pending,
    );
    assert!(started_rx.recv_timeout(Duration::from_secs(2)).is_ok());
    assert_eq!(worker.enqueue(key_queued, Priority::Prewarm, Some(Arc::clone(&prewarm_wake)), 2, |_, v, _| Ok(*v)), EnqueueStatus::Pending);
    assert_eq!(worker.enqueue(key_demand, Priority::Demand, Some(Arc::clone(&demand_wake)), 3, |_, v, _| Ok(*v)), EnqueueStatus::Pending);

    // Last reader unsubscribes: in-flight and queued `Prewarm` wakes detach while `Demand` stays.
    worker.detach_unwatched_prewarm_wakes(&[]);
    release_tx.send(()).ok();
    worker.wait_all();

    assert_eq!(prewarm_wakes.load(Ordering::Acquire), 0, "detached prewarm jobs must not wake");
    assert_eq!(demand_wakes.load(Ordering::Acquire), 1, "visible Demand job must still wake");
    assert_eq!(worker.drain_completed().len(), 3);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_sibling_window_shared_cache_wakes_and_reports_ready_and_failed() {
    use std::sync::mpsc;
    use std::time::Duration;
    use crate::frame::host_step::{flush_element_shader_statuses, watch_element_shaders};
    use crate::render::pipelines::cache::{self as pipeline_cache, ElementShaderPipelineKey};
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let device_cache = pipeline_cache::for_device(&gpu.device).expect("registered device cache");
    let good = ShaderSpec::new(format!("// sibling-good\n{VALID_WGSL}"));
    let bad = ShaderSpec::new("// sibling-bad\nnot valid wgsl @@@");

    struct S { good: ShaderSpec, bad: ShaderSpec }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let g = match cx.shader_status(&s.good) {
            ShaderStatus::Pending => "g-pending",
            ShaderStatus::Ready => "g-ready",
            ShaderStatus::Failed => "g-failed",
        };
        let b = match cx.shader_status(&s.bad) {
            ShaderStatus::Pending => "b-pending",
            ShaderStatus::Ready => "b-ready",
            ShaderStatus::Failed => "b-failed",
        };
        col().child(el().key(g).size(20.0, 20.0)).child(el().key(b).size(20.0, 20.0))
    }

    let mut rt_b = Runtime::new(S { good: good.clone(), bad: bad.clone() }, view, (200.0, 100.0), Env::default());
    let (wake_tx, wake_rx) = mpsc::channel();
    let wtx = std::sync::Mutex::new(wake_tx);
    rt_b.set_live_waker(Arc::new(move || { if let Ok(tx) = wtx.lock() { tx.send(()).ok(); } }));
    rt_b.frame(0.0);

    let mut r_a = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut r_b = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_b.set_frame_wake(rt_b.live_wake());
    watch_element_shaders(&mut r_b, &gpu, rt_b.core_mut());
    let fmt = r_b.layer_format();
    assert_eq!(device_cache.element_shader_watcher_count(ElementShaderPipelineKey { content_hash: good.content_hash(), format: fmt }), 1);
    assert_eq!(device_cache.element_shader_watcher_count(ElementShaderPipelineKey { content_hash: bad.content_hash(), format: fmt }), 1);

    // Window A compiles `good` -> shared cache broadcasts wake to sibling Window B.
    r_a.prewarm_shader(&gpu.device, &good);
    assert!(wake_rx.recv_timeout(Duration::from_secs(5)).is_ok(), "sibling must wake on Ready");
    r_a.wait_element_shaders();
    assert!(flush_element_shader_statuses(&mut r_b, &gpu, rt_b.core_mut()));
    assert_eq!(rt_b.shader_status(&good), ShaderStatus::Ready);
    rt_b.frame(1.0 / 60.0);
    assert!(rt_b.find("g-ready").is_some() && rt_b.find("b-pending").is_some());

    // Window A compiles `bad` -> shared cache stores Failed and wakes sibling Window B.
    r_a.prewarm_shader(&gpu.device, &bad);
    assert!(wake_rx.recv_timeout(Duration::from_secs(5)).is_ok(), "sibling must wake on Failed");
    r_a.wait_element_shaders();
    assert!(flush_element_shader_statuses(&mut r_b, &gpu, rt_b.core_mut()));
    assert_eq!(rt_b.shader_status(&bad), ShaderStatus::Failed);
    rt_b.frame(1.0 / 60.0);
    assert!(rt_b.find("g-ready").is_some() && rt_b.find("b-failed").is_some());

    // A fresh sibling renderer sees both Ready and Failed directly from DevicePipelineCache.
    let r_c = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    assert_eq!(r_c.shader_status(&gpu.device, &good), ShaderStatus::Ready);
    assert_eq!(r_c.shader_status(&gpu.device, &bad), ShaderStatus::Failed);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_last_reader_unsubscribe_and_renderer_drop_detach_shared_wakes() {
    use crate::frame::host_step::watch_element_shaders;
    use crate::render::pipelines::cache::{self as pipeline_cache, ElementShaderPipelineKey};
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let device_cache = pipeline_cache::for_device(&gpu.device).expect("registered device cache");
    let spec_unsub = ShaderSpec::new(format!("// detach-unsub\n{VALID_WGSL}"));
    let spec_drop = ShaderSpec::new(format!("// detach-drop\n{OTHER_WGSL}"));

    struct S { spec: ShaderSpec, watching: bool }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let key = if s.watching && cx.is_shader_ready(&s.spec) { "ready" } else { "idle" };
        el().key(key).size(20.0, 20.0)
    }

    let mut rt_b = Runtime::new(S { spec: spec_unsub.clone(), watching: true }, view, (100.0, 100.0), Env::default());
    let wakes_b = Arc::new(AtomicUsize::new(0));
    let wb = Arc::clone(&wakes_b);
    rt_b.set_live_waker(Arc::new(move || { wb.fetch_add(1, Ordering::AcqRel); }));
    rt_b.frame(0.0);

    let mut r_a = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut r_b = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_b.set_frame_wake(rt_b.live_wake());
    watch_element_shaders(&mut r_b, &gpu, rt_b.core_mut());
    let key_unsub = ElementShaderPipelineKey { content_hash: spec_unsub.content_hash(), format: r_b.layer_format() };
    assert_eq!(device_cache.element_shader_watcher_count(key_unsub), 1);

    // Last reader stops querying `cx.is_shader_ready`: next watch sync detaches its shared wake.
    rt_b.update(|s, _| s.watching = false);
    rt_b.frame(1.0 / 60.0);
    watch_element_shaders(&mut r_b, &gpu, rt_b.core_mut());
    assert_eq!(device_cache.element_shader_watcher_count(key_unsub), 0);

    r_a.prewarm_shader(&gpu.device, &spec_unsub);
    r_a.wait_element_shaders();
    assert_eq!(wakes_b.load(Ordering::Acquire), 0, "unsubscribed window must not wake");

    // Dropping a renderer while its runtime stays alive also detaches its shared watcher.
    let mut rt_c = Runtime::new(S { spec: spec_drop.clone(), watching: true }, view, (100.0, 100.0), Env::default());
    let wakes_c = Arc::new(AtomicUsize::new(0));
    let wc = Arc::clone(&wakes_c);
    rt_c.set_live_waker(Arc::new(move || { wc.fetch_add(1, Ordering::AcqRel); }));
    rt_c.frame(0.0);

    let mut r_c = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let key_drop = ElementShaderPipelineKey { content_hash: spec_drop.content_hash(), format: r_c.layer_format() };
    r_c.set_frame_wake(rt_c.live_wake());
    watch_element_shaders(&mut r_c, &gpu, rt_c.core_mut());
    assert_eq!(device_cache.element_shader_watcher_count(key_drop), 1);

    drop(r_c);
    assert_eq!(device_cache.element_shader_watcher_count(key_drop), 0);
    r_a.prewarm_shader(&gpu.device, &spec_drop);
    r_a.wait_element_shaders();
    assert_eq!(wakes_c.load(Ordering::Acquire), 0, "dropped renderer must not wake runtime");
}
