use std::sync::{Arc, Mutex};

use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};

use super::abi::UniformBlock;
use super::scratch::clamp_viewport;
use super::{
    ElementShaderDraw, ElementShaderTexture, MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_FLOATS,
    ShaderSpec, ShaderTexUniform, report_compile_error,
};

#[test]
fn report_compile_error_emits_shader_element_failed_diagnostic() {
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            rune_core::sync::lock_unpoisoned(&sink).push(diag.clone());
        }
    });

    report_compile_error("invalid wgsl syntax");

    let list = rune_core::sync::lock_unpoisoned(&seen);
    assert_eq!(
        (list.len(), list[0].subsystem(), list[0].severity(), list[0].code(), list[0].window()),
        (1, DiagnosticSubsystem::Shader, DiagnosticSeverity::Error, DiagnosticCode::ShaderElementFailed, None),
    );
    assert!(list[0].message().contains("invalid wgsl syntax"));
}

#[test]
fn clamp_viewport_rejects_non_finite_or_empty_and_clamps_to_destination() {
    assert_eq!(clamp_viewport([40.0, 30.0], 64, 64), Some([40.0, 30.0]));
    assert_eq!(clamp_viewport([120.0, 30.0], 64, 64), Some([64.0, 30.0]));
    assert_eq!(clamp_viewport([40.0, 99.0], 64, 16), Some([40.0, 16.0]));
    assert_eq!(clamp_viewport([f32::NAN, 30.0], 64, 64), None);
    assert_eq!(clamp_viewport([40.0, f32::INFINITY], 64, 64), None);
    assert_eq!(clamp_viewport([f32::NEG_INFINITY, 30.0], 64, 64), None);
    assert_eq!(clamp_viewport([0.0, 30.0], 64, 64), None);
    assert_eq!(clamp_viewport([40.0, -1.0], 64, 64), None);
    assert_eq!(clamp_viewport([40.0, 30.0], 0, 64), None);
    assert_eq!(clamp_viewport([40.0, 30.0], 64, 0), None);
}

#[test]
fn uniform_block_sanitizes_nan_inf_geometry_textures_and_clamps_param_count() {
    let mut textures = [ElementShaderTexture::default(); MAX_SHADER_TEXTURES];
    // Slot 0: valid bound texture with negative placement offset and zero source size.
    textures[0] = ElementShaderTexture {
        page: Some(0),
        atlas_uv: [2.0, 4.0, 16.0, 8.0],
        place_rect: [-3.0, 5.0, 32.0, 16.0],
        size: [0.0, 8.0],
        flags: 5,
        content_tag: (1, 1),
    };
    // Slot 1: non-finite atlas_uv rejected to default.
    textures[1] = ElementShaderTexture {
        page: Some(1),
        atlas_uv: [0.0, f32::NAN, 16.0, 8.0],
        place_rect: [0.0, 0.0, 16.0, 8.0],
        size: [16.0, 8.0],
        flags: 1,
        content_tag: (2, 1),
    };
    // Slot 2: non-positive place_rect extent rejected to default.
    textures[2] = ElementShaderTexture {
        page: Some(2),
        atlas_uv: [0.0, 0.0, 16.0, 8.0],
        place_rect: [0.0, 0.0, 0.0, 8.0],
        size: [16.0, 8.0],
        flags: 1,
        content_tag: (3, 1),
    };
    // Slot 3: negative size rejected to default.
    textures[3] = ElementShaderTexture {
        page: Some(3),
        atlas_uv: [0.0, 0.0, 16.0, 8.0],
        place_rect: [0.0, 0.0, 16.0, 8.0],
        size: [-1.0, 8.0],
        flags: 1,
        content_tag: (4, 1),
    };

    let mut draw = ElementShaderDraw::new(
        0,
        ShaderSpec::new("@fragment fn fs_main(_in: RuneShaderIn) -> @location(0) vec4<f32> { return vec4<f32>(1.0); }"),
        [f32::NAN, f32::INFINITY],
        [10.0, f32::MAX, f32::NAN, -4.0],
        f32::NAN,
        f32::NEG_INFINITY,
        [[0.0; 4]; 16],
        (MAX_SHADER_UNIFORM_FLOATS as u32) + 25,
    )
    .with_textures(textures);

    let block = UniformBlock::from_draw(&draw, [f32::INFINITY, -f32::MAX, f32::INFINITY, 0.25], true);
    assert_eq!(block.size, [0.0, 0.0]);
    assert_eq!(block.pixel_size, [1.0, 1.0]);
    assert_eq!(block.layer_offset, [0.0, 0.0]);
    assert_eq!(block.layer_size, [1.0, 1.0]);
    assert_eq!(block.scale, 1.0);
    assert_eq!(block.time, 0.0);
    assert_eq!(block.param_count, MAX_SHADER_UNIFORM_FLOATS as u32);
    assert_eq!(block.srgb_blend, 1);
    assert_eq!(
        block.tex[0],
        ShaderTexUniform {
            atlas_uv: [2.0, 4.0, 16.0, 8.0],
            place_rect: [-3.0, 5.0, 32.0, 16.0],
            size: [0.0, 8.0],
            flags: 5,
            _pad: 0,
        },
    );
    assert_eq!(block.tex[1], ShaderTexUniform::default());
    assert_eq!(block.tex[2], ShaderTexUniform::default());
    assert_eq!(block.tex[3], ShaderTexUniform::default());

    // Zero atlas_uv extent also collapses to default.
    draw.textures[0].atlas_uv[2] = 0.0;
    assert_eq!(UniformBlock::from_draw(&draw, [10.0, 20.0, 30.0, 40.0], false).tex[0], ShaderTexUniform::default());

    // `translate` skips non-finite deltas (and overflow) while applying finite axes.
    draw.element_rect = [10.0, 20.0, 30.0, 40.0];
    let hash_before = draw.state_hash;
    draw.translate(f32::NAN, f32::INFINITY);
    assert_eq!(draw.element_rect, [10.0, 20.0, 30.0, 40.0]);
    assert_eq!(draw.state_hash, hash_before);

    draw.translate(f32::NAN, -5.0);
    assert_eq!(draw.element_rect, [10.0, 15.0, 30.0, 40.0]);
    assert_ne!(draw.state_hash, hash_before);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wait_for_taking_wake_preserves_demand_wake_when_queued_job_stolen_for_local_compile() {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };

    use rune_core::live::Wake;

    use super::worker::{EnqueueStatus, Priority, WaitOutcome, WorkerCore};
    use crate::pipelines::cache::ElementShaderPipelineKey;

    let key = |content_hash| ElementShaderPipelineKey {
        content_hash,
        format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
    };
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Arc::new(Mutex::new(entered_tx));
    let release = Arc::new(AtomicBool::new(false));
    let compiled = Arc::new(Mutex::new(Vec::new()));

    let rel_w = Arc::clone(&release);
    let comp_w = Arc::clone(&compiled);
    let tx_w = Arc::clone(&entered_tx);
    let compile = move |k: ElementShaderPipelineKey, _: &u64, cancel: &AtomicBool| {
        rune_core::sync::lock_unpoisoned(&comp_w).push(k.content_hash);
        if k.content_hash == 1 {
            rune_core::sync::lock_unpoisoned(&tx_w).send(()).ok();
            while !rel_w.load(Ordering::Acquire) && !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        }
        Ok(k.content_hash)
    };

    let mut worker: WorkerCore<u64, u64> = WorkerCore::default();
    assert_eq!(worker.enqueue(key(1), Priority::Demand, None, 1, compile.clone()), EnqueueStatus::Pending);
    entered_rx.recv().expect("key 1 in flight");

    let wakes_stolen = Arc::new(AtomicUsize::new(0));
    let wakes_stolen_c = Arc::clone(&wakes_stolen);
    let wake_stolen = Wake::new(Arc::new(move || {
        wakes_stolen_c.fetch_add(1, Ordering::AcqRel);
    }));
    assert_eq!(
        worker.enqueue(key(2), Priority::Demand, Some(Arc::clone(&wake_stolen)), 2, compile.clone()),
        EnqueueStatus::Pending,
    );

    let (outcome, taken) = worker.wait_for_taking_wake(key(2));
    assert_eq!(outcome, WaitOutcome::CompileLocally);
    let taken = taken.expect("queued demand wake must be returned to the local compiler");
    assert!(Arc::ptr_eq(&taken, &wake_stolen));
    assert_eq!(wakes_stolen.load(Ordering::Acquire), 0, "wake stays silent until local compile stores result");
    taken.notify();
    assert_eq!(wakes_stolen.load(Ordering::Acquire), 1);

    // `wait_for` forwards through `wait_for_taking_wake` and notifies the wake automatically.
    let wakes_legacy = Arc::new(AtomicUsize::new(0));
    let wakes_legacy_c = Arc::clone(&wakes_legacy);
    let wake_legacy = Wake::new(Arc::new(move || {
        wakes_legacy_c.fetch_add(1, Ordering::AcqRel);
    }));
    assert_eq!(
        worker.enqueue(key(3), Priority::Demand, Some(wake_legacy), 3, compile.clone()),
        EnqueueStatus::Pending,
    );
    assert_eq!(worker.wait_for(key(3)), WaitOutcome::CompileLocally);
    assert_eq!(wakes_legacy.load(Ordering::Acquire), 1);

    // Queue a Prewarm and a Prewarm promoted to Demand to check completed priority tracking.
    assert_eq!(worker.enqueue(key(4), Priority::Prewarm, None, 4, compile.clone()), EnqueueStatus::Pending);
    assert_eq!(worker.enqueue(key(5), Priority::Prewarm, None, 5, compile.clone()), EnqueueStatus::Pending);
    assert_eq!(worker.enqueue(key(5), Priority::Demand, None, 5, compile), EnqueueStatus::Pending);

    let (missing_outcome, missing_wake) = worker.wait_for_taking_wake(key(99));
    assert_eq!(missing_outcome, WaitOutcome::NotTracked);
    assert!(missing_wake.is_none());

    release.store(true, Ordering::Release);
    let (settled_outcome, settled_wake) = worker.wait_for_taking_wake(key(1));
    assert_eq!(settled_outcome, WaitOutcome::Settled);
    assert!(settled_wake.is_none());
    worker.wait_all();

    let mut done: Vec<(u64, Priority)> =
        worker.drain_completed().into_iter().map(|j| (j.key.content_hash, j.priority)).collect();
    done.sort_by_key(|(h, _)| *h);
    assert_eq!(done, vec![(1, Priority::Demand), (4, Priority::Prewarm), (5, Priority::Demand)]);
    assert_eq!(*rune_core::sync::lock_unpoisoned(&compiled), vec![1, 5, 4]);
}

#[test]
fn select_eviction_index_prefers_oldest_broken_then_working_then_checking() {
    use super::{MAX_SHADER_PIPELINES, SlotKind, select_eviction_index};

    assert_eq!(select_eviction_index([]), None);
    assert_eq!(
        select_eviction_index([
            (SlotKind::Working, 1),
            (SlotKind::Checking, 0),
            (SlotKind::Broken, 20),
            (SlotKind::Broken, 10),
        ]),
        Some(3),
    );
    assert_eq!(
        select_eviction_index([(SlotKind::Working, 1), (SlotKind::Checking, 0), (SlotKind::Broken, 20)]),
        Some(2),
    );
    assert_eq!(
        select_eviction_index([(SlotKind::Checking, 0), (SlotKind::Working, 50), (SlotKind::Working, 20)]),
        Some(2),
    );
    assert_eq!(
        select_eviction_index([(SlotKind::Checking, 30), (SlotKind::Checking, 5), (SlotKind::Checking, 12)]),
        Some(1),
    );

    let mut full: Vec<(SlotKind, u64)> =
        (0..MAX_SHADER_PIPELINES as u64).map(|s| (SlotKind::Working, s + 1)).collect();
    full[0] = (SlotKind::Checking, 0);
    full[MAX_SHADER_PIPELINES - 1] = (SlotKind::Broken, 999);
    assert_eq!(select_eviction_index(full), Some(MAX_SHADER_PIPELINES - 1));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn should_skip_prewarm_local_insert_respects_cap_broken_hash_and_device_cache() {
    use super::{MAX_SHADER_PIPELINES, SlotKind, should_skip_prewarm_local_insert};

    let mut entries: Vec<(u64, SlotKind)> =
        (1..=MAX_SHADER_PIPELINES as u64).map(|h| (h, SlotKind::Working)).collect();
    entries[0].1 = SlotKind::Checking;

    // Full table of 64 live non-Broken slots skips cached prewarm hits (success or failure).
    assert!(should_skip_prewarm_local_insert(entries.iter().copied(), 999, true));
    // Uncached outcomes still insert locally so compilation results are not lost.
    assert!(!should_skip_prewarm_local_insert(entries.iter().copied(), 999, false));
    // Existing matching hash (Checking or Working) updates in place without evicting.
    assert!(!should_skip_prewarm_local_insert(entries.iter().copied(), 1, true));
    assert!(!should_skip_prewarm_local_insert(entries.iter().copied(), 2, true));
    // Over-cap live tables also skip cached prewarm inserts.
    let mut over = entries.clone();
    over.push((700, SlotKind::Working));
    assert!(should_skip_prewarm_local_insert(over.iter().copied(), 999, true));
    // A Broken slot allows insertion because eviction reclaims it first.
    let mut with_broken = entries.clone();
    with_broken[10].1 = SlotKind::Broken;
    assert!(!should_skip_prewarm_local_insert(with_broken.iter().copied(), 999, true));
    // Below capacity (0 or 63 entries) always inserts.
    assert!(!should_skip_prewarm_local_insert(entries[..MAX_SHADER_PIPELINES - 1].iter().copied(), 999, true));
    assert!(!should_skip_prewarm_local_insert(std::iter::empty(), 999, true));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn settle_worker_job_skips_cached_prewarm_failures_and_reports_fresh_errors_once() {
    use super::worker::{CACHED_DEVICE_FAILURE, CompletedJob, Priority};
    use super::{MAX_SHADER_PIPELINES, ShaderStatus, SlotKind, settle_worker_job};
    use crate::pipelines::cache::ElementShaderPipelineKey;

    let mut full: Vec<(u64, SlotKind)> =
        (1..=MAX_SHADER_PIPELINES as u64).map(|h| (h, SlotKind::Working)).collect();
    full[0].1 = SlotKind::Checking;
    let job = |content_hash, priority, outcome| CompletedJob::<u32> {
        key: ElementShaderPipelineKey { content_hash, format: rune_gpu::TextureFormat::Rgba8UnormSrgb },
        priority,
        outcome,
    };

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&seen);
    let _tap = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            rune_core::sync::lock_unpoisoned(&sink).push(diag.message().to_owned());
        }
    });
    let take_msgs = || std::mem::take(&mut *rune_core::sync::lock_unpoisoned(&seen));

    // Fresh Prewarm failure already stored in device cache: skip local insert, report error once.
    assert_eq!(
        settle_worker_job(job(900, Priority::Prewarm, Err("fresh prewarm fail".into())), full.iter().copied(), |s| {
            assert_eq!(s, ShaderStatus::Failed);
            true
        }),
        None,
    );
    let msgs = take_msgs();
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].contains("fresh prewarm fail"));

    // Cached Prewarm failure already in device cache: skip local insert, suppress duplicate diagnostic.
    assert_eq!(
        settle_worker_job(
            job(901, Priority::Prewarm, Err(CACHED_DEVICE_FAILURE.into())),
            full.iter().copied(),
            |s| {
                assert_eq!(s, ShaderStatus::Failed);
                true
            },
        ),
        None,
    );
    assert!(take_msgs().is_empty());

    // Prewarm failures absent from device cache (or evicted) still insert locally.
    assert_eq!(
        settle_worker_job(job(902, Priority::Prewarm, Err("uncached fail".into())), full.iter().copied(), |s| {
            assert_eq!(s, ShaderStatus::Failed);
            false
        }),
        Some(Err(())),
    );
    assert_eq!(take_msgs().len(), 1);
    assert_eq!(
        settle_worker_job(
            job(903, Priority::Prewarm, Err(CACHED_DEVICE_FAILURE.into())),
            full.iter().copied(),
            |_| false,
        ),
        Some(Err(())),
    );
    assert!(take_msgs().is_empty());

    // Prewarm successes skip only when present as Ready in the device cache.
    assert_eq!(
        settle_worker_job(job(904, Priority::Prewarm, Ok(7)), full.iter().copied(), |s| {
            assert_eq!(s, ShaderStatus::Ready);
            true
        }),
        None,
    );
    assert_eq!(settle_worker_job(job(904, Priority::Prewarm, Ok(7)), full.iter().copied(), |_| false), Some(Ok(7)));

    // Prewarm inserts without querying device cache when under cap, Broken slot exists, or hash matches.
    let no_query = |_: ShaderStatus| -> bool { panic!("device cache should not be queried") };
    assert_eq!(
        settle_worker_job(
            job(905, Priority::Prewarm, Err(CACHED_DEVICE_FAILURE.into())),
            full[..MAX_SHADER_PIPELINES - 1].iter().copied(),
            no_query,
        ),
        Some(Err(())),
    );
    let mut with_broken = full.clone();
    with_broken[5].1 = SlotKind::Broken;
    assert_eq!(
        settle_worker_job(
            job(906, Priority::Prewarm, Err(CACHED_DEVICE_FAILURE.into())),
            with_broken.iter().copied(),
            no_query,
        ),
        Some(Err(())),
    );
    assert_eq!(
        settle_worker_job(
            job(1, Priority::Prewarm, Err(CACHED_DEVICE_FAILURE.into())),
            full.iter().copied(),
            no_query,
        ),
        Some(Err(())),
    );

    // Demand completions always insert locally even when full.
    assert_eq!(settle_worker_job(job(907, Priority::Demand, Ok(9)), full.iter().copied(), no_query), Some(Ok(9)));
    assert_eq!(
        settle_worker_job(job(908, Priority::Demand, Err("demand fail".into())), full.iter().copied(), no_query),
        Some(Err(())),
    );
    assert_eq!(take_msgs().len(), 1);
}

#[cfg(not(target_arch = "wasm32"))]
fn test_adapter_and_device() -> Option<(rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok((device, queue)) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some((adapter, device, queue));
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        let (device, queue) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()?;
        Some((adapter, device, queue))
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn upsert_local_evicts_broken_entries_before_working_and_suppresses_cached_failure_diagnostic() {
    use super::worker::{CACHED_DEVICE_FAILURE, CompletedJob, Priority};
    use super::{Cache, CompileState, CompileWorker, MAX_SHADER_PIPELINES};
    use crate::pipelines::cache::{self as pipeline_cache, DevicePipelineGuard, ElementShaderPipelineKey};

    let Some((adapter, device, _queue)) = test_adapter_and_device() else {
        return;
    };
    let device_guard = DevicePipelineGuard::register(&adapter, &device);
    let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let mut cache = Cache::new(&device, format);
    let spec = ShaderSpec::new(
        "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv); }",
    );
    let (pipeline, _errors) = rune_gpu::health::with_error_scopes(&device, || {
        super::abi::build_pipeline(&device, &cache.pipeline_layout, format, &spec)
    });

    cache.upsert_local(1, 1, CompileState::Working(pipeline.clone()));
    cache.upsert_local(2, 2, CompileState::Checking);
    cache.upsert_local(10, 10, CompileState::Broken);
    cache.upsert_local(20, 20, CompileState::Broken);
    for h in 100u64..(100 + (MAX_SHADER_PIPELINES - 4) as u64) {
        cache.upsert_local(h, h, CompileState::Working(pipeline.clone()));
    }
    assert_eq!(cache.len(), MAX_SHADER_PIPELINES);

    // Newer Broken entries are evicted (oldest Broken first) before older Working or Checking entries.
    cache.upsert_local(999, 200, CompileState::Working(pipeline.clone()));
    assert_eq!(cache.len(), MAX_SHADER_PIPELINES);
    assert!(cache.entries.iter().all(|e| e.hash != 10));
    assert!(cache.is_broken(20));
    assert!(cache.pipeline(1).is_some());
    assert!(cache.is_checking_hash(2));

    cache.upsert_local(1000, 201, CompileState::Working(pipeline.clone()));
    assert!(cache.entries.iter().all(|e| e.hash != 20));
    assert!(cache.pipeline(1).is_some());
    assert!(cache.is_checking_hash(2));

    // Once no Broken entries remain, oldest Working is evicted before Checking.
    cache.upsert_local(1001, 202, CompileState::Working(pipeline.clone()));
    assert!(cache.pipeline(1).is_none());
    assert!(cache.is_checking_hash(2));

    // Published Prewarm completions skip local insertion when the cache is full without Broken entries.
    let mut worker = CompileWorker::default();
    if let Some(device_cache) = pipeline_cache::for_device(&device) {
        let key_prewarm = ElementShaderPipelineKey { content_hash: 2000, format };
        device_cache.put_element_shader_pipeline(key_prewarm, pipeline.clone());
        rune_core::sync::lock_unpoisoned(&worker.core.shared.state).completed.push(CompletedJob {
            key: key_prewarm,
            priority: Priority::Prewarm,
            outcome: Ok(pipeline.clone()),
        });
        assert!(cache.poll_worker(&mut worker));
        assert!(cache.pipeline(2000).is_none());
        assert!(cache.pipeline(100).is_some());

        // `prewarm_pipeline` device-cache hits (success & failure) also skip eviction when full.
        let cached_ok_spec = ShaderSpec::new(
            "@fragment fn fs_main(_in: RuneShaderIn) -> @location(0) vec4<f32> { return vec4<f32>(0.25); }",
        );
        let cached_fail_spec = ShaderSpec::new(
            "@fragment fn fs_main(_in: RuneShaderIn) -> @location(0) vec4<f32> { return vec4<f32>(0.75); }",
        );
        device_cache.put_element_shader_pipeline(
            ElementShaderPipelineKey { content_hash: cached_ok_spec.content_hash(), format },
            pipeline.clone(),
        );
        device_cache.put_element_shader_failed(ElementShaderPipelineKey {
            content_hash: cached_fail_spec.content_hash(),
            format,
        });
        cache.prewarm_pipeline(&device, &cached_ok_spec, &mut worker, None);
        cache.prewarm_pipeline(&device, &cached_fail_spec, &mut worker, None);
        assert!(cache.pipeline(cached_ok_spec.content_hash()).is_none());
        assert!(!cache.is_broken(cached_fail_spec.content_hash()));
        assert!(cache.pipeline(100).is_some());

        // Published Prewarm failures skip local insertion when full while reporting fresh errors once.
        let key_pw_fail = ElementShaderPipelineKey { content_hash: 2001, format };
        device_cache.put_element_shader_failed(key_pw_fail);
        {
            let tid = std::thread::current().id();
            let pw_seen = Arc::new(Mutex::new(0usize));
            let pw_sink = Arc::clone(&pw_seen);
            let _pw_tap = tap_diagnostics(move |_| {
                if std::thread::current().id() == tid {
                    *rune_core::sync::lock_unpoisoned(&pw_sink) += 1;
                }
            });
            let mut state = rune_core::sync::lock_unpoisoned(&worker.core.shared.state);
            state.completed.push(CompletedJob {
                key: key_pw_fail,
                priority: Priority::Prewarm,
                outcome: Err("prewarm compile error".into()),
            });
            state.completed.push(CompletedJob {
                key: key_pw_fail,
                priority: Priority::Prewarm,
                outcome: Err(CACHED_DEVICE_FAILURE.into()),
            });
            drop(state);
            assert!(cache.poll_worker(&mut worker));
            assert_eq!(*rune_core::sync::lock_unpoisoned(&pw_seen), 1);
        }
        assert!(!cache.is_broken(2001));
        assert!(cache.pipeline(100).is_some());

        // Prewarm completions and cache hits still replace a Broken slot when one is present.
        cache.upsert_local(100, 250, CompileState::Broken);
        rune_core::sync::lock_unpoisoned(&worker.core.shared.state).completed.push(CompletedJob {
            key: key_prewarm,
            priority: Priority::Prewarm,
            outcome: Ok(pipeline.clone()),
        });
        assert!(cache.poll_worker(&mut worker));
        assert!(cache.pipeline(2000).is_some());
        assert!(!cache.is_broken(100));

        cache.upsert_local(101, 251, CompileState::Broken);
        cache.prewarm_pipeline(&device, &cached_ok_spec, &mut worker, None);
        assert!(cache.pipeline(cached_ok_spec.content_hash()).is_some());
        assert!(!cache.is_broken(101));
    }

    // Cached device failures mark the entry Broken without re-emitting a compile diagnostic.
    let mut diag_cache = Cache::new(&device, format);
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _tap = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            rune_core::sync::lock_unpoisoned(&sink).push(diag.clone());
        }
    });
    {
        let mut state = rune_core::sync::lock_unpoisoned(&worker.core.shared.state);
        state.completed.push(CompletedJob {
            key: ElementShaderPipelineKey { content_hash: 3001, format },
            priority: Priority::Demand,
            outcome: Err(CACHED_DEVICE_FAILURE.into()),
        });
        state.completed.push(CompletedJob {
            key: ElementShaderPipelineKey { content_hash: 3002, format },
            priority: Priority::Demand,
            outcome: Err("fresh shader error".into()),
        });
    }
    assert!(diag_cache.poll_worker(&mut worker));
    assert!(diag_cache.is_broken(3001));
    assert!(diag_cache.is_broken(3002));
    let list = rune_core::sync::lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1);
    assert!(list[0].message().contains("fresh shader error"));

    drop(diag_cache);
    drop(cache);
    drop(pipeline);
    drop(worker);
    drop(device_guard);
}
