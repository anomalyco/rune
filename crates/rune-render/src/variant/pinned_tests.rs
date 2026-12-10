use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

use super::{PinnedState, compile_slots};

#[test]
fn compile_slots_aborts_before_first_slot_when_pre_cancelled() {
    let cancel = AtomicBool::new(true);
    let built = AtomicUsize::new(0);
    let result: Option<Vec<Option<usize>>> = compile_slots(7, &cancel, |index| {
        built.fetch_add(1, Ordering::Relaxed);
        Some(index)
    });
    assert!(result.is_none(), "pre-cancelled compile_slots must return None");
    assert_eq!(built.load(Ordering::Relaxed), 0, "no slot may compile when pre-cancelled");
}

#[test]
fn compile_slots_short_circuits_remaining_slots_on_cancel() {
    let cancel = AtomicBool::new(false);
    let mut visited = Vec::new();
    let result = compile_slots(7, &cancel, |index| {
        visited.push(index);
        if index == 1 {
            cancel.store(true, Ordering::Release);
        }
        Some(index)
    });
    assert!(result.is_none(), "mid-loop cancellation must discard partial result");
    assert_eq!(visited, vec![0, 1], "slots 2..7 must not run once cancelled");
}

#[test]
fn compile_slots_discards_result_when_cancelled_during_final_slot() {
    let cancel = AtomicBool::new(false);
    let mut visited = Vec::new();
    let result = compile_slots(3, &cancel, |index| {
        visited.push(index);
        if index == 2 {
            cancel.store(true, Ordering::Release);
        }
        Some(index)
    });
    assert!(result.is_none(), "cancel during final slot must suppress cache publish/flush");
    assert_eq!(visited, vec![0, 1, 2]);
}

#[test]
fn compile_slots_completes_all_slots_when_uncancelled() {
    let cancel = AtomicBool::new(false);
    let result = compile_slots(7, &cancel, |index| (index != 3).then_some(index));
    assert_eq!(
        result,
        Some(vec![Some(0), Some(1), Some(2), None, Some(4), Some(5), Some(6)]),
    );
}

#[test]
fn drop_cancels_in_flight_worker_and_joins_before_returning() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let built_slots = Arc::new(AtomicUsize::new(0));
    let flush_called = Arc::new(AtomicBool::new(false));
    let worker_exited = Arc::new(AtomicBool::new(false));

    let slots_w = Arc::clone(&built_slots);
    let flush_w = Arc::clone(&flush_called);
    let exited_w = Arc::clone(&worker_exited);

    let mut state = PinnedState::default();
    assert!(state.spawn(wgpu::TextureFormat::Bgra8Unorm, move |cancel, sent| {
        let _mark = ExitMark(exited_w);
        let built = compile_slots(7, &cancel, |index| {
            slots_w.fetch_add(1, Ordering::AcqRel);
            if index == 0 {
                started_tx.send(()).ok();
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
            Some(index)
        });
        if built.is_some() && !cancel.load(Ordering::Acquire) {
            flush_w.store(true, Ordering::Release);
            sent.send(Vec::new()).ok();
        }
    }));
    assert!(state.is_building());
    started_rx.recv().expect("worker entered slot 0");

    drop(state);

    assert!(
        worker_exited.load(Ordering::Acquire),
        "PinnedState::drop must join the worker thread before returning",
    );
    assert_eq!(
        built_slots.load(Ordering::Acquire),
        1,
        "cancellation must abort before compiling slots 1..7",
    );
    assert!(
        !flush_called.load(Ordering::Acquire),
        "cancelled worker must not invoke cache flush or publish results",
    );
}

#[test]
fn drop_joins_previously_cancelled_draining_workers() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let (s1_tx, s1_rx) = mpsc::channel();
    let (s2_tx, s2_rx) = mpsc::channel();
    let exited1 = Arc::new(AtomicBool::new(false));
    let exited2 = Arc::new(AtomicBool::new(false));

    let e1 = Arc::clone(&exited1);
    let e2 = Arc::clone(&exited2);

    let mut state = PinnedState::default();
    assert!(state.spawn(wgpu::TextureFormat::Bgra8Unorm, move |cancel, _sent| {
        let _mark = ExitMark(e1);
        s1_tx.send(()).ok();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }));
    s1_rx.recv().expect("worker 1 started");

    // Replacing the active worker cancels worker 1 into `draining` without blocking.
    assert!(state.spawn(wgpu::TextureFormat::Rgba16Float, move |cancel, _sent| {
        let _mark = ExitMark(e2);
        s2_tx.send(()).ok();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }));
    s2_rx.recv().expect("worker 2 started");

    drop(state);

    assert!(exited1.load(Ordering::Acquire), "Drop must join draining worker 1");
    assert!(exited2.load(Ordering::Acquire), "Drop must join active worker 2");
}

#[test]
fn drop_ignores_worker_panic_without_propagating() {
    let (started_tx, started_rx) = mpsc::channel();
    let mut state = PinnedState::default();
    assert!(state.spawn(wgpu::TextureFormat::Bgra8Unorm, move |_cancel, _sent| {
        started_tx.send(()).ok();
        panic!("simulated pinned-pipeline compile panic");
    }));
    started_rx.recv().expect("worker started");
    // Must join cleanly without re-panicking on drop.
    drop(state);
}

#[test]
fn scatter_dxbc_slots_places_triangle_by_slot_not_raw_kind() {
    use super::super::{
        PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_IMAGE, PINNED_SLOT_IMAGE_FAST,
        PINNED_SLOT_LAYER, PINNED_SLOT_RECT, PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE, PINNED_SLOTS,
    };

    let full = super::scatter_dxbc_slots(vec![Some("rect"), Some("shadow"), Some("glyph"), Some("tri")]);
    assert_eq!(full.len(), PINNED_SLOTS);
    assert_eq!(full[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(full[PINNED_SLOT_SHADOW], Some("shadow"));
    assert_eq!(full[PINNED_SLOT_GLYPH], Some("glyph"));
    assert_eq!(full[PINNED_SLOT_TRIANGLE], Some("tri"));
    // Non-DX12 slots (including slot 6 = Layer != kind 6 = Triangle) remain `None`.
    assert_eq!(full[PINNED_SLOT_IMAGE], None);
    assert_eq!(full[PINNED_SLOT_IMAGE_FAST], None);
    assert_eq!(full[PINNED_SLOT_GLYPH_ATLAS], None);
    assert_eq!(full[PINNED_SLOT_LAYER], None);

    // Cold/stale triangle slot leaves slot 7 `None` while preserving core slots.
    let stale_tri = super::scatter_dxbc_slots(vec![Some("rect"), Some("shadow"), Some("glyph"), None]);
    assert_eq!(stale_tri[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(stale_tri[PINNED_SLOT_TRIANGLE], None);
}

#[test]
fn pinned_state_shared_drop_joins_when_last_and_skips_when_sibling_active() {
    use super::super::coord::{PinnedCoordinator, PinnedKey, PinnedWork, PublishOutcome, SubmitOutcome};

    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let coord = Arc::new(PinnedCoordinator::<Vec<Option<wgpu::RenderPipeline>>>::new());
    let key = PinnedKey { format: wgpu::TextureFormat::Bgra8UnormSrgb, precompiled: false };
    let (started_tx, started_rx) = mpsc::channel();
    let exited = Arc::new(AtomicBool::new(false));
    let exited_w = Arc::clone(&exited);

    let SubmitOutcome::InFlight(j1) = coord.submit(
        key,
        || None,
        move || PinnedWork {
            build: Box::new(move |cancel| {
                let _mark = ExitMark(exited_w);
                started_tx.send(()).ok();
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                None
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight");
    };
    started_rx.recv().expect("worker started");

    let SubmitOutcome::InFlight(j2) = coord.submit(
        key,
        || None,
        || panic!("second PinnedState must attach to existing build"),
    ) else {
        panic!("expected shared InFlight");
    };

    let mut s1 = PinnedState::default();
    let mut s2 = PinnedState::default();
    s1.attach_shared(key.format, Arc::clone(&coord), j1);
    s2.attach_shared(key.format, Arc::clone(&coord), j2);
    assert!(s1.is_building());
    assert!(s2.is_building());

    // Dropping the first renderer's PinnedState detaches without cancelling or stalling.
    drop(s1);
    assert!(!exited.load(Ordering::Acquire), "shared worker must keep running for s2");

    // Dropping the final renderer's PinnedState cancels and joins the shared worker.
    drop(s2);
    assert!(exited.load(Ordering::Acquire), "last PinnedState::drop must join shared worker");
    assert!(coord.is_idle());
}

#[test]
fn pinned_slot_compile_drops_shader_ir_immediately_per_slot() {
    use crate::dxbc::ShaderIrGuard;

    let live_ir = Arc::new(AtomicUsize::new(0));
    let peak_ir = Arc::new(AtomicUsize::new(0));
    let released_ir = Arc::new(AtomicUsize::new(0));

    let make_guard = |live: &Arc<AtomicUsize>, peak: &Arc<AtomicUsize>, released: &Arc<AtomicUsize>| {
        let now = live.fetch_add(1, Ordering::AcqRel) + 1;
        peak.fetch_max(now, Ordering::AcqRel);
        let live_w = Arc::clone(live);
        let rel_w = Arc::clone(released);
        ShaderIrGuard::new(Some(Box::new(move || {
            live_w.fetch_sub(1, Ordering::AcqRel);
            rel_w.fetch_add(1, Ordering::AcqRel);
            1
        })))
        .expect("releaser creates guard")
    };

    // Compiling 7 pinned slots must release each slot's Naga IR as soon as its pipeline finishes,
    // keeping peak live IR at 1 slot instead of retaining all 7 for the life of the process.
    let cancel = AtomicBool::new(false);
    let built = compile_slots(7, &cancel, |slot| {
        let ir_guard = make_guard(&live_ir, &peak_ir, &released_ir);
        assert_eq!(live_ir.load(Ordering::Acquire), 1, "only current slot IR should be live");
        let pipeline_token = slot + 100;
        drop(ir_guard);
        Some(pipeline_token)
    });
    assert_eq!(built.as_ref().map(Vec::len), Some(7));
    assert_eq!(peak_ir.load(Ordering::Acquire), 1, "peak live IR must stay bounded to 1 slot");
    assert_eq!(live_ir.load(Ordering::Acquire), 0, "all pinned slot IR must be released on completion");
    assert_eq!(released_ir.load(Ordering::Acquire), 7, "every compiled slot must release its IR once");

    // Cancelling mid-compilation must also leave zero live IR.
    let cancel_mid = AtomicBool::new(false);
    let aborted = compile_slots(7, &cancel_mid, |slot| {
        let ir_guard = make_guard(&live_ir, &peak_ir, &released_ir);
        if slot == 2 {
            cancel_mid.store(true, Ordering::Release);
        }
        drop(ir_guard);
        Some(slot)
    });
    assert!(aborted.is_none());
    assert_eq!(live_ir.load(Ordering::Acquire), 0);
    assert_eq!(released_ir.load(Ordering::Acquire), 10);
}

#[test]
fn shared_shader_ir_guard_survives_clones_and_recreates_lazily_after_drop() {
    use crate::dxbc::ShaderIrGuard;

    let live_ir = Arc::new(AtomicUsize::new(0));
    let releases = Arc::new(AtomicUsize::new(0));

    let spawn_ir = |live: &Arc<AtomicUsize>, rel: &Arc<AtomicUsize>| {
        live.fetch_add(1, Ordering::AcqRel);
        let live_w = Arc::clone(live);
        let rel_w = Arc::clone(rel);
        ShaderIrGuard::new(Some(Box::new(move || {
            live_w.fetch_sub(1, Ordering::AcqRel);
            rel_w.fetch_add(1, Ordering::AcqRel);
            1
        })))
        .expect("releaser creates guard")
    };

    // Simulate multi-window sharing: cache + window 1 + window 2 share the same shader IR guard.
    let cache_slot = Some(spawn_ir(&live_ir, &releases));
    let win1_slot = cache_slot.clone();
    let win2_slot = cache_slot.clone();
    assert_eq!(live_ir.load(Ordering::Acquire), 1);

    // Window 1 and device cache drop their shader handles while Window 2 still holds its clone:
    // IR must stay live so Window 2 can still compile uncached pipelines without error.
    drop(win1_slot);
    drop(cache_slot);
    assert_eq!(live_ir.load(Ordering::Acquire), 1, "IR must remain live while any clone exists");
    assert_eq!(releases.load(Ordering::Acquire), 0);

    // Once Window 2 drops its handle, the final Arc drops and frees the Naga IR immediately.
    drop(win2_slot);
    assert_eq!(live_ir.load(Ordering::Acquire), 0, "final handle drop must release Naga IR");
    assert_eq!(releases.load(Ordering::Acquire), 1);

    // Requesting an unpinned / uncached variant later lazily creates a fresh shader IR guard that
    // lives independently and releases cleanly when dropped.
    let lazy_variant = spawn_ir(&live_ir, &releases);
    assert_eq!(live_ir.load(Ordering::Acquire), 1);
    assert_eq!(releases.load(Ordering::Acquire), 1);
    drop(lazy_variant);
    assert_eq!(live_ir.load(Ordering::Acquire), 0);
    assert_eq!(releases.load(Ordering::Acquire), 2);
}

#[cfg(any(target_os = "android", target_os = "linux"))]
#[test]
fn vulkan_capture_shader_ir_releases_intermediate_ir_and_lazy_rebuild_succeeds() {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(desc);
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::None,
        compatible_surface: None,
        force_fallback_adapter: false,
    })) else {
        return;
    };
    if adapter.get_info().backend != wgpu::Backend::Vulkan {
        return;
    }
    let Ok((device, _queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
        return;
    };

    const MINIMAL_WGSL: &str = r#"
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4<f32>(p[i], 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 1.0);
}
"#;
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("ir test"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let make_pipeline = |vs: &wgpu::ShaderModule, fs: &wgpu::ShaderModule, format: wgpu::TextureFormat| {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ir test"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: vs,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: fs,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    };

    // 1. Direct capture check: while `pipeline1` still retains `Arc<ShaderModule>` inside
    // wgpu-core, invoking the captured releaser must free the 1 live NagaShader IR payload.
    let (module, releaser) = crate::dxbc::capture_vulkan_ir(|| {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ir test"),
            source: wgpu::ShaderSource::Wgsl(MINIMAL_WGSL.into()),
        })
    });
    let pipeline1 = make_pipeline(&module, &module, wgpu::TextureFormat::Rgba8Unorm);
    drop(module);
    let freed = releaser.expect("Vulkan Intermediate shader must be captured")();
    assert_eq!(freed, 1, "pinned pipeline ShaderModule Naga IR must be freed while pipeline stays alive");

    // 2. `Shaders::from_wgsl` binds the IR guard to `Shaders` and lazily rebuilds cleanly for a
    // second unpinned/uncached format after the first `Shaders` dropped.
    let shaders = crate::dxbc::Shaders::from_wgsl(&device, Some("ir test lazy"), MINIMAL_WGSL);
    assert!(shaders.has_ir_guard(), "Vulkan Shaders::from_wgsl must attach IR release guard");
    let pipeline2 = make_pipeline(&shaders.vertex, &shaders.fragment, wgpu::TextureFormat::Bgra8Unorm);
    drop(shaders);

    let lazy_shaders = crate::dxbc::Shaders::from_wgsl(&device, Some("ir test unpinned"), MINIMAL_WGSL);
    let pipeline3 = make_pipeline(
        &lazy_shaders.vertex,
        &lazy_shaders.fragment,
        wgpu::TextureFormat::Rgba16Float,
    );
    drop(lazy_shaders);
    drop((pipeline1, pipeline2, pipeline3));
}
