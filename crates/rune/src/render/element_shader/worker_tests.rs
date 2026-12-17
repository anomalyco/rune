use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::time::Duration;

use super::super::pipelines::cache::{self as pipeline_cache, ElementShaderPipelineKey};
use super::worker::{DEFAULT_IDLE_TIMEOUT, EnqueueStatus, Priority, WaitOutcome, WorkerCore};
use crate::color::srgb_decode;
use crate::live::Wake;
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{Color, Cx, El, ElementShader, Env, Runtime, ShaderSpec, el};

const INVERT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

const TINT_RED_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0, 0.0, 0.0, c.a));
}
"#;

fn srgb_color(r: f32, g: f32, b: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn assert_rgba_near(actual: [u8; 4], expected: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        let diff = actual[ch].abs_diff(expected[ch]);
        assert!(
            diff <= tol,
            "{label}: channel {ch} actual={actual:?} expected={expected:?} (diff {diff} > {tol})",
        );
    }
}

fn key(hash: u64) -> ElementShaderPipelineKey {
    ElementShaderPipelineKey { content_hash: hash, format: OFFSCREEN_FORMAT }
}

fn counting_wake() -> (Arc<Wake>, Arc<AtomicUsize>, mpsc::Receiver<()>) {
    let count = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();
    let c = Arc::clone(&count);
    let tx = Mutex::new(tx);
    let wake = Wake::new(Arc::new(move || {
        c.fetch_add(1, Ordering::AcqRel);
        if let Ok(guard) = tx.lock() {
            guard.send(()).ok();
        }
    }));
    (wake, count, rx)
}

#[test]
fn worker_deduplicates_in_flight_and_queued_keys() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Arc::new(Mutex::new(entered_tx));
    let release = Arc::new(AtomicBool::new(false));
    let compiled = Arc::new(AtomicUsize::new(0));

    let rel_w = Arc::clone(&release);
    let comp_w = Arc::clone(&compiled);
    let tx_w = Arc::clone(&entered_tx);
    let compile = move |k: ElementShaderPipelineKey, _payload: &u64, cancel: &AtomicBool| {
        comp_w.fetch_add(1, Ordering::AcqRel);
        if k.content_hash == 1 {
            tx_w.lock().unwrap_or_else(|e| e.into_inner()).send(()).ok();
            while !rel_w.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        }
        Ok(k.content_hash)
    };

    let (wake, wakes, wake_rx) = counting_wake();
    let mut worker: WorkerCore<u64, u64> = WorkerCore::default();

    // First demand compile enters in-flight and pauses on the barrier.
    assert_eq!(
        worker.enqueue(key(1), Priority::Demand, Some(Arc::clone(&wake)), 1, compile.clone()),
        EnqueueStatus::Pending,
    );
    entered_rx.recv().expect("worker entered key 1");

    // Repeated rapid-frame requests for the in-flight key deduplicate cleanly.
    for _ in 0..5 {
        assert_eq!(
            worker.enqueue(key(1), Priority::Demand, Some(Arc::clone(&wake)), 1, compile.clone()),
            EnqueueStatus::Pending,
        );
    }

    // Repeated requests for a queued key also deduplicate cleanly.
    for _ in 0..4 {
        assert_eq!(
            worker.enqueue(key(2), Priority::Demand, Some(Arc::clone(&wake)), 2, compile.clone()),
            EnqueueStatus::Pending,
        );
    }

    release.store(true, Ordering::Release);
    worker.wait_all();
    wake_rx.recv().expect("demand completion must notify wake");

    let done = worker.drain_completed();
    assert_eq!(compiled.load(Ordering::Acquire), 2, "each unique key must compile exactly once");
    assert_eq!(done.len(), 2);
    assert_eq!(done[0].key, key(1));
    assert_eq!(done[0].outcome.as_ref().ok(), Some(&1));
    assert_eq!(done[1].key, key(2));
    assert_eq!(done[1].outcome.as_ref().ok(), Some(&2));
    assert!(wakes.load(Ordering::Acquire) >= 1, "demand completion must notify wake");
}

#[test]
fn worker_promotes_prewarm_to_demand_ahead_of_other_prewarms_and_attaches_wake() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Arc::new(Mutex::new(entered_tx));
    let release = Arc::new(AtomicBool::new(false));
    let order = Arc::new(Mutex::new(Vec::new()));

    let rel_w = Arc::clone(&release);
    let order_w = Arc::clone(&order);
    let tx_w = Arc::clone(&entered_tx);
    let compile = move |k: ElementShaderPipelineKey, _: &u64, cancel: &AtomicBool| {
        if k.content_hash == 10 {
            tx_w.lock().unwrap_or_else(|e| e.into_inner()).send(()).ok();
            while !rel_w.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        }
        order_w.lock().unwrap_or_else(|e| e.into_inner()).push(k.content_hash);
        Ok(k.content_hash)
    };

    let (wake_in_flight, wakes_in_flight, wake_in_flight_rx) = counting_wake();
    let (wake_promoted, wakes_promoted, wake_promoted_rx) = counting_wake();
    let mut worker: WorkerCore<u64, u64> = WorkerCore::default();

    // Job 10 starts as speculative Prewarm with no wake.
    assert_eq!(
        worker.enqueue(key(10), Priority::Prewarm, None, 10, compile.clone()),
        EnqueueStatus::Pending,
    );
    entered_rx.recv().expect("job 10 in flight");

    // Queue Prewarm 11, then Prewarm 12.
    assert_eq!(worker.enqueue(key(11), Priority::Prewarm, None, 11, compile.clone()), EnqueueStatus::Pending);
    assert_eq!(worker.enqueue(key(12), Priority::Prewarm, None, 12, compile.clone()), EnqueueStatus::Pending);

    // Upgrade in-flight Prewarm 10 to Demand with wake, and promote queued Prewarm 12 to Demand.
    assert_eq!(
        worker.enqueue(key(10), Priority::Demand, Some(wake_in_flight), 10, compile.clone()),
        EnqueueStatus::Pending,
    );
    assert_eq!(
        worker.enqueue(key(12), Priority::Demand, Some(wake_promoted), 12, compile.clone()),
        EnqueueStatus::Pending,
    );

    release.store(true, Ordering::Release);
    wake_in_flight_rx.recv().expect("upgraded in-flight prewarm must wake");
    wake_promoted_rx.recv().expect("promoted queued prewarm must wake");
    worker.wait_all();

    let seen = order.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(seen, vec![10, 12, 11], "promoted Demand key 12 must jump ahead of Prewarm key 11");
    assert_eq!(wakes_in_flight.load(Ordering::Acquire), 1);
    assert_eq!(wakes_promoted.load(Ordering::Acquire), 1);
}

#[test]
fn worker_wait_for_pops_pending_and_waits_for_in_flight_without_duplicating() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Arc::new(Mutex::new(entered_tx));
    let release = Arc::new(AtomicBool::new(false));
    let compiled = Arc::new(Mutex::new(Vec::new()));

    let rel_w = Arc::clone(&release);
    let comp_w = Arc::clone(&compiled);
    let tx_w = Arc::clone(&entered_tx);
    let compile = move |k: ElementShaderPipelineKey, _: &u64, cancel: &AtomicBool| {
        comp_w.lock().unwrap_or_else(|e| e.into_inner()).push(k.content_hash);
        if k.content_hash == 1 {
            tx_w.lock().unwrap_or_else(|e| e.into_inner()).send(()).ok();
            while !rel_w.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        }
        Ok(k.content_hash)
    };

    let mut worker: WorkerCore<u64, u64> = WorkerCore::default();
    assert_eq!(worker.enqueue(key(1), Priority::Demand, None, 1, compile.clone()), EnqueueStatus::Pending);
    entered_rx.recv().expect("key 1 in flight");
    assert_eq!(worker.enqueue(key(2), Priority::Demand, None, 2, compile.clone()), EnqueueStatus::Pending);

    // Waiting for a still-queued item pops it out so the caller compiles locally without waiting.
    assert_eq!(worker.wait_for(key(2)), WaitOutcome::CompileLocally);

    // Waiting for the in-flight item blocks until the worker finishes it once.
    let rel_helper = Arc::clone(&release);
    let releaser = std::thread::spawn(move || {
        rel_helper.store(true, Ordering::Release);
    });
    assert_eq!(worker.wait_for(key(1)), WaitOutcome::Settled);
    releaser.join().ok();

    let done = worker.drain_completed();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].key, key(1));
    assert_eq!(*compiled.lock().unwrap_or_else(|e| e.into_inner()), vec![1]);
}

#[test]
fn worker_drop_cancels_queued_jobs_and_joins_in_flight_before_returning() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Arc::new(Mutex::new(entered_tx));
    let compiled = Arc::new(AtomicUsize::new(0));
    let exited = Arc::new(AtomicBool::new(false));
    let (wake, wakes, _wake_rx) = counting_wake();

    let comp_w = Arc::clone(&compiled);
    let exited_w = Arc::clone(&exited);
    let tx_w = Arc::clone(&entered_tx);
    let compile = move |k: ElementShaderPipelineKey, _: &u64, cancel: &AtomicBool| {
        struct MarkExit(Arc<AtomicBool>);
        impl Drop for MarkExit {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _mark = MarkExit(Arc::clone(&exited_w));
        comp_w.fetch_add(1, Ordering::AcqRel);
        if k.content_hash == 1 {
            tx_w.lock().unwrap_or_else(|e| e.into_inner()).send(()).ok();
            while !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        }
        Ok(k.content_hash)
    };

    let mut worker: WorkerCore<u64, u64> = WorkerCore::default();
    assert_eq!(
        worker.enqueue(key(1), Priority::Demand, Some(Arc::clone(&wake)), 1, compile.clone()),
        EnqueueStatus::Pending,
    );
    entered_rx.recv().expect("key 1 in flight");
    for h in 2..=5 {
        assert_eq!(
            worker.enqueue(key(h), Priority::Demand, Some(Arc::clone(&wake)), h, compile.clone()),
            EnqueueStatus::Pending,
        );
    }

    drop(worker);

    assert!(exited.load(Ordering::Acquire), "Drop must join the worker before returning");
    assert_eq!(compiled.load(Ordering::Acquire), 1, "queued shaders 2..=5 must not start after cancel");
    assert_eq!(wakes.load(Ordering::Acquire), 0, "cancelled worker must suppress post-shutdown wakes");
}

#[test]
fn worker_panic_settles_in_flight_wakes_and_recovers_for_next_job() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (wake, wakes, wake_rx) = counting_wake();
    let mut worker: WorkerCore<bool, u64> = WorkerCore::default();

    assert_eq!(
        worker.enqueue(key(7), Priority::Demand, Some(Arc::clone(&wake)), true, move |k, &should_panic, _| {
            entered_tx.send(()).ok();
            if should_panic {
                panic!("simulated shader compile panic");
            }
            Ok(k.content_hash)
        }),
        EnqueueStatus::Pending,
    );
    entered_rx.recv().expect("key 7 in flight");

    // Synchronous wait must wake cleanly on worker panic without deadlocking.
    assert_eq!(worker.wait_for(key(7)), WaitOutcome::Settled);
    wake_rx.recv().expect("panicked demand job must still wake host");
    let done = worker.drain_completed();
    assert_eq!(done.len(), 1);
    assert!(done[0].outcome.is_err(), "panicked compile must settle as Err");
    assert_eq!(wakes.load(Ordering::Acquire), 1);

    // Enqueuing a new job after panic respawns the worker cleanly.
    let (entered8_tx, entered8_rx) = mpsc::channel();
    assert_eq!(
        worker.enqueue(key(8), Priority::Demand, None, false, move |k, _, _| {
            entered8_tx.send(()).ok();
            Ok(k.content_hash)
        }),
        EnqueueStatus::Pending,
    );
    entered8_rx.recv().expect("key 8 in flight");
    assert_eq!(worker.wait_for(key(8)), WaitOutcome::Settled);
    let done2 = worker.drain_completed();
    assert_eq!(done2.len(), 1);
    assert_eq!(done2[0].outcome.as_ref().ok(), Some(&8));
    drop(worker);
}

#[test]
fn gpu_async_compile_draws_unshaded_deduplicates_wakes_and_shades_next_frame() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(64.0, 64.0).padding(8.0).child(
            el().size(32.0, 32.0)
                .fill(srgb_color(0.2, 0.4, 0.8))
                .shader(ElementShader::new(INVERT_WGSL)),
        )
    }

    let hash = ShaderSpec::new(INVERT_WGSL).content_hash();
    let mut rt = Runtime::new((), view, (64.0, 64.0), Env::new(true, 1.0));
    rt.transparent = true;
    rt.frame(0.0);

    let (wake, wakes, wake_rx) = counting_wake();
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Mutex::new(entered_tx);
    let release = Arc::new(AtomicBool::new(false));
    let starts = Arc::new(AtomicUsize::new(0));

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(&wake);
    let rel_w = Arc::clone(&release);
    let starts_w = Arc::clone(&starts);
    renderer.element_shader_worker.set_on_compile_start(Some(Arc::new(move |_key, cancel| {
        starts_w.fetch_add(1, Ordering::AcqRel);
        if let Ok(guard) = entered_tx.lock() {
            guard.send(()).ok();
        }
        while !rel_w.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    })));

    let target = Offscreen::new(&gpu.device, 64, 64);

    // Helper that renders a live-style frame (prepare_ui + draw) without forcing sync compile.
    let render_live_frame = |renderer: &mut Renderer, rt: &mut Runtime<()>| -> Vec<u8> {
        let core = rt.core_mut();
        renderer.set_fade_stops(core.fade_stops());
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, core.clear_color());
        target.copy(&mut encoder);
        let _ = renderer.submit(&gpu.queue, encoder);
        target.read(&gpu.device)
    };

    // Frame 1: returns without blocking on the paused worker, drawing the element unshaded.
    let rgba1 = render_live_frame(&mut renderer, &mut rt);
    entered_rx.recv().expect("worker started compiling off the UI thread");
    assert!(renderer.element_shaders_pending(), "pending compile must report element_shaders_pending");
    assert!(renderer.async_pipelines_pending(), "async_pipelines_pending must prevent Presented from resting");
    assert!(renderer.checking_gpu(), "checking_gpu must reflect pending element shader");
    assert!(renderer.layers_fx().element_shaders.as_ref().is_some_and(|c| c.is_checking_hash(hash)));
    assert_eq!(renderer.layer_stats().extra_passes, 0, "pending shader must fall back inline unshaded");
    assert_rgba_near(
        pixel_at(&rgba1, 64, 24, 24),
        [51, 102, 204, 255],
        3,
        "frame 1 must draw unshaded source fill while compiling",
    );

    // Frame 1b while still compiling: deduplicates without starting a second compile.
    let rgba1b = render_live_frame(&mut renderer, &mut rt);
    assert_eq!(starts.load(Ordering::Acquire), 1, "rapid frames must deduplicate in-flight shader compiles");
    assert_rgba_near(pixel_at(&rgba1b, 64, 24, 24), [51, 102, 204, 255], 3, "frame 1b still unshaded");

    // Release the worker: it finishes compiling, publishes to DevicePipelineCache, and wakes the host.
    release.store(true, Ordering::Release);
    wake_rx.recv().expect("finishing async compile must wake the window");
    renderer.element_shader_worker.wait_all();
    assert_eq!(wakes.load(Ordering::Acquire), 1);
    assert_eq!(
        pipeline_cache::for_device(&gpu.device)
            .expect("device cache")
            .element_shader_pipeline_count(),
        1,
    );

    // Frame 2: settles Checking -> Working and draws the shaded element.
    let rgba2 = render_live_frame(&mut renderer, &mut rt);
    assert!(!renderer.element_shaders_pending(), "settled shader must clear element_shaders_pending");
    assert!(!renderer.async_pipelines_pending());
    assert_eq!(renderer.layer_stats().extra_passes, 2, "frame 2 runs isolated subtree + shader pass");
    assert_rgba_near(
        pixel_at(&rgba2, 64, 24, 24),
        [204, 153, 51, 255],
        3,
        "frame 2 must render inverted shaded pixels after wake",
    );
    assert_eq!(starts.load(Ordering::Acquire), 1, "shader must have compiled only once");
}

#[test]
fn gpu_async_invalid_wgsl_wakes_caches_broken_and_never_recompiles() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let bad = ShaderSpec::new("this is not valid wgsl !!!");
    let hash = bad.content_hash();

    let mut rt = Runtime::new(
        bad,
        |spec: &ShaderSpec, _: &mut Cx<ShaderSpec>| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(0.0, 0.0, 1.0))
                    .shader(ElementShader::new(spec)),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let (wake, wakes, wake_rx) = counting_wake();
    let starts = Arc::new(AtomicUsize::new(0));
    let starts_w = Arc::clone(&starts);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(&wake);
    renderer.element_shader_worker.set_on_compile_start(Some(Arc::new(move |_, _| {
        starts_w.fetch_add(1, Ordering::AcqRel);
    })));
    let target = Offscreen::new(&gpu.device, 64, 64);

    // Frame 1 dispatches off-thread compilation and falls back unshaded.
    {
        let core = rt.core_mut();
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
    }
    wake_rx.recv().expect("failed compile must still wake host to settle Broken");
    renderer.element_shader_worker.wait_all();
    assert_eq!(wakes.load(Ordering::Acquire), 1);

    // Frame 2 settles to Broken and draws unshaded blue.
    {
        let core = rt.core_mut();
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, core.clear_color());
        target.copy(&mut encoder);
        let _ = renderer.submit(&gpu.queue, encoder);
    }
    let rgba = target.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba, 64, 24, 24), [0, 0, 255, 255], 2, "broken shader falls back to unshaded blue");
    assert!(!renderer.element_shaders_pending());
    assert!(renderer.layers_fx().element_shaders.as_ref().is_some_and(|c| c.is_broken(hash)));

    // Frame 3 hits Broken locally and never recompiles.
    {
        let core = rt.core_mut();
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
    }
    assert_eq!(starts.load(Ordering::Acquire), 1, "broken shader must not recompile on later frames");
}

#[test]
fn gpu_offscreen_snapshot_stays_synchronous_even_with_frame_wake_registered() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(0.2, 0.4, 0.8))
                    .shader(ElementShader::new(INVERT_WGSL)),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let (wake, _wakes, _wake_rx) = counting_wake();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(&wake);
    let target = Offscreen::new(&gpu.device, 64, 64);

    // Offscreen snapshot render must deterministically shade on frame 1 even with frame_wake set.
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba = target.read(&gpu.device);
    assert_rgba_near(
        pixel_at(&rgba, 64, 24, 24),
        [204, 153, 51, 255],
        3,
        "offscreen snapshot must render shaded deterministically on frame 1",
    );
    assert!(!renderer.layers_fx().sync_element_shaders, "sync_element_shaders must be restored after offscreen render");
    assert!(!renderer.element_shaders_pending());
}

#[test]
fn gpu_prewarm_shaders_warms_off_thread_and_renders_shaded_on_first_frame() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let spec = ShaderSpec::new(TINT_RED_WGSL);
    let (wake, wakes, _wake_rx) = counting_wake();

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_frame_wake(&wake);
    renderer.set_prewarm_shaders([spec.clone(), spec.clone()]);
    assert_eq!(renderer.prewarm_shaders().len(), 1, "set_prewarm_shaders must deduplicate by content hash");
    assert!(!renderer.element_shaders_pending(), "registering prewarm shaders must not mark visible Checking");

    // Post-first-frame warm_effects dispatches registered custom shaders in the background.
    renderer.warm_effects(&gpu.device);
    assert!(!renderer.element_shaders_pending(), "background prewarm must not set element_shaders_pending");
    renderer.wait_element_shaders();
    assert_eq!(wakes.load(Ordering::Acquire), 0, "prewarm completion must not spuriously wake an idle window");

    // First live frame displaying that shader hits the prewarmed pipeline immediately on frame 1.
    let mut rt = Runtime::new(
        spec,
        |spec: &ShaderSpec, _: &mut Cx<ShaderSpec>| {
            el().size(64.0, 64.0).padding(8.0).child(
                el().size(32.0, 32.0)
                    .fill(srgb_color(0.0, 0.0, 1.0))
                    .shader(ElementShader::new(spec)),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let target = Offscreen::new(&gpu.device, 64, 64);
    {
        let core = rt.core_mut();
        renderer.set_element_shaders(core.element_shaders());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (64, 64));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, core.clear_color());
        target.copy(&mut encoder);
        let _ = renderer.submit(&gpu.queue, encoder);
    }
    let rgba = target.read(&gpu.device);

    assert!(!renderer.element_shaders_pending());
    assert_eq!(renderer.layer_stats().extra_passes, 2, "prewarmed shader must shade immediately on frame 1");
    assert_rgba_near(pixel_at(&rgba, 64, 24, 24), [255, 0, 0, 255], 2, "prewarmed tint red on frame 1");
}

#[test]
fn gpu_renderer_drop_cancels_and_joins_element_shader_worker_before_gpu_drop() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Mutex::new(entered_tx);
    let starts = Arc::new(AtomicUsize::new(0));
    let exited = Arc::new(AtomicBool::new(false));

    let starts_w = Arc::clone(&starts);
    let exited_w = Arc::clone(&exited);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.element_shader_worker.set_on_compile_start(Some(Arc::new(move |_key, cancel| {
        struct MarkExit(Arc<AtomicBool>);
        impl Drop for MarkExit {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _mark = MarkExit(Arc::clone(&exited_w));
        starts_w.fetch_add(1, Ordering::AcqRel);
        if let Ok(guard) = entered_tx.lock() {
            guard.send(()).ok();
        }
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    })));

    let s1 = ShaderSpec::new(INVERT_WGSL);
    let s2 = ShaderSpec::new(TINT_RED_WGSL);
    renderer.prewarm_shader(&gpu.device, &s1);
    renderer.prewarm_shader(&gpu.device, &s2);
    entered_rx.recv().expect("worker started compiling s1");
    assert!(renderer.element_shader_worker.has_live_thread());

    drop(renderer);

    assert!(exited.load(Ordering::Acquire), "Renderer::drop must join element_shader_worker before returning");
    assert_eq!(starts.load(Ordering::Acquire), 1, "queued s2 must be cancelled and never start compiling");
    drop(gpu);
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = crate::time::now() + timeout;
    while !pred() {
        if crate::time::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn worker_exits_after_idle_and_respawns_on_subsequent_compile_request() {
    assert!(DEFAULT_IDLE_TIMEOUT > Duration::ZERO);
    let (wake, wakes, wake_rx) = counting_wake();
    let mut worker: WorkerCore<u64, std::thread::ThreadId> =
        WorkerCore::with_idle_timeout(Duration::from_millis(25));
    assert!(!worker.has_live_thread());

    let tid_of = |_: ElementShaderPipelineKey, _: &u64, _: &AtomicBool| Ok(std::thread::current().id());
    assert_eq!(worker.enqueue(key(1), Priority::Demand, Some(Arc::clone(&wake)), 1, tid_of), EnqueueStatus::Pending);
    wake_rx.recv_timeout(Duration::from_secs(2)).expect("first compile wakes");
    assert!(wake.take_visible());
    worker.wait_all();
    let tid1 = worker.drain_completed()[0].outcome.as_ref().copied().expect("first compile ok");
    assert!(wait_until(Duration::from_secs(2), || !worker.has_live_thread()), "idle worker must exit");

    assert_eq!(worker.enqueue(key(2), Priority::Demand, Some(Arc::clone(&wake)), 2, tid_of), EnqueueStatus::Pending);
    wake_rx.recv_timeout(Duration::from_secs(2)).expect("respawned compile wakes");
    worker.wait_all();
    let tid2 = worker.drain_completed()[0].outcome.as_ref().copied().expect("respawned compile ok");
    assert_ne!(tid1, tid2, "subsequent request after idle exit must spawn a fresh worker thread");
    assert_eq!(wakes.load(Ordering::Acquire), 2);
    assert!(wait_until(Duration::from_secs(2), || !worker.has_live_thread()), "respawned worker must exit");
}

struct ExitGate {
    entered: Mutex<Option<mpsc::Sender<()>>>,
    release: Mutex<mpsc::Receiver<()>>,
    finished: Arc<AtomicBool>,
}

impl ExitGate {
    fn new() -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>, Arc<AtomicBool>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let gate = Self {
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(release_rx),
            finished: Arc::clone(&finished),
        };
        (gate, entered_rx, release_tx, finished)
    }
    fn touch(&self) {}
}

impl Drop for ExitGate {
    fn drop(&mut self) {
        if let Some(tx) = self.entered.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tx.send(()).ok();
        }
        self.release.lock().unwrap_or_else(|e| e.into_inner()).recv().ok();
        self.finished.store(true, Ordering::Release);
    }
}

#[test]
fn worker_concurrent_submission_race_during_idle_exit_never_drops_job() {
    let (gate, exiting_rx, release_tx, _finished) = ExitGate::new();
    let mut worker: WorkerCore<u64, u64> = WorkerCore::with_idle_timeout(Duration::ZERO);
    assert_eq!(
        worker.enqueue(key(1), Priority::Demand, None, 1, move |k, _, _| {
            gate.touch();
            Ok(k.content_hash)
        }),
        EnqueueStatus::Pending,
    );
    // Worker 1 cleared live_worker_id under state and paused in compile's drop before
    // WorkerExitGuard decrements active_workers.
    exiting_rx.recv_timeout(Duration::from_secs(2)).expect("worker 1 entered idle exit");

    let (job2_entered_tx, job2_entered_rx) = mpsc::channel();
    let job2_entered_tx = Mutex::new(job2_entered_tx);
    let (job2_release_tx, job2_release_rx) = mpsc::channel();
    let job2_release_rx = Mutex::new(job2_release_rx);
    assert_eq!(
        worker.enqueue(key(2), Priority::Demand, None, 2, move |k, _, _| {
            job2_entered_tx.lock().unwrap_or_else(|e| e.into_inner()).send(()).ok();
            job2_release_rx.lock().unwrap_or_else(|e| e.into_inner()).recv().ok();
            Ok(k.content_hash)
        }),
        EnqueueStatus::Pending,
    );
    job2_entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker 2 started key 2");

    // Let worker 1 finish WorkerExitGuard::drop while worker 2 still owns in_flight key 2.
    release_tx.send(()).expect("release worker 1");
    assert!(wait_until(Duration::from_secs(2), || {
        worker.shared.state.lock().unwrap_or_else(|e| e.into_inner()).active_workers == 1
    }));
    job2_release_tx.send(()).expect("release worker 2");
    worker.wait_all();

    let mut done: Vec<(u64, Result<u64, String>)> =
        worker.drain_completed().into_iter().map(|j| (j.key.content_hash, j.outcome)).collect();
    done.sort_by_key(|(h, _)| *h);
    assert_eq!(done, vec![(1, Ok(1)), (2, Ok(2))]);
    assert!(wait_until(Duration::from_secs(2), || !worker.has_live_thread()));

    // Stress repeated submissions across the idle-timeout expiry boundary.
    let mut boundary: WorkerCore<u64, u64> = WorkerCore::with_idle_timeout(Duration::from_millis(1));
    for h in 100..130u64 {
        assert_eq!(
            boundary.enqueue(key(h), Priority::Demand, None, h, |k, _, _| Ok(k.content_hash)),
            EnqueueStatus::Pending,
        );
        boundary.wait_all();
        let batch = boundary.drain_completed();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].outcome.as_ref().ok(), Some(&h));
        if h % 2 == 0 { std::thread::sleep(Duration::from_millis(1)); } else { std::thread::yield_now(); }
    }
    assert!(wait_until(Duration::from_secs(2), || !boundary.has_live_thread()));
}

#[test]
fn worker_drop_clean_after_idle_exit_and_during_idle_exit() {
    let mut idle_worker: WorkerCore<u64, u64> =
        WorkerCore::with_idle_timeout(Duration::from_millis(15));
    assert_eq!(
        idle_worker.enqueue(key(1), Priority::Demand, None, 1, |k, _, _| Ok(k.content_hash)),
        EnqueueStatus::Pending,
    );
    idle_worker.wait_all();
    assert!(wait_until(Duration::from_secs(2), || !idle_worker.has_live_thread()));
    drop(idle_worker);

    let (gate, entered_rx, release_tx, finished) = ExitGate::new();
    let mut worker: WorkerCore<u64, u64> = WorkerCore::with_idle_timeout(Duration::ZERO);
    assert_eq!(
        worker.enqueue(key(2), Priority::Demand, None, 2, move |k, _, _| {
            gate.touch();
            Ok(k.content_hash)
        }),
        EnqueueStatus::Pending,
    );
    entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker entered idle exit");

    let (dropping_tx, dropping_rx) = mpsc::channel();
    let releaser = std::thread::spawn(move || {
        dropping_rx.recv_timeout(Duration::from_secs(2)).ok();
        std::thread::sleep(Duration::from_millis(20));
        release_tx.send(()).ok();
    });
    dropping_tx.send(()).ok();
    drop(worker);

    assert!(finished.load(Ordering::Acquire), "Drop must join idle-exiting worker cleanup");
    releaser.join().ok();
}

#[test]
fn gpu_renderer_worker_idle_exits_respawns_and_drops_cleanly() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.element_shader_worker.set_idle_timeout(Duration::from_millis(25));
    assert!(!renderer.element_shader_worker.has_live_thread());

    let s1 = ShaderSpec::new(format!("// idle-exit-1\n{INVERT_WGSL}"));
    let s2 = ShaderSpec::new(format!("// idle-exit-2\n{TINT_RED_WGSL}"));

    renderer.prewarm_shader(&gpu.device, &s1);
    renderer.wait_element_shaders();
    assert!(wait_until(Duration::from_secs(2), || !renderer.element_shader_worker.has_live_thread()));

    renderer.prewarm_shader(&gpu.device, &s2);
    renderer.wait_element_shaders();
    assert!(wait_until(Duration::from_secs(2), || !renderer.element_shader_worker.has_live_thread()));

    let cache = renderer.layers_fx().element_shaders.as_ref().expect("shader cache initialized");
    assert!(cache.pipeline(s1.content_hash()).is_some(), "first shader must be cached");
    assert!(cache.pipeline(s2.content_hash()).is_some(), "respawned shader must be cached");
    drop(renderer);
    drop(gpu);
}