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
    assert!(state.spawn(rune_gpu::TextureFormat::Bgra8Unorm, move |cancel, sent| {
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
    assert!(state.spawn(rune_gpu::TextureFormat::Bgra8Unorm, move |cancel, _sent| {
        let _mark = ExitMark(e1);
        s1_tx.send(()).ok();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }));
    s1_rx.recv().expect("worker 1 started");

    // Replacing the active worker cancels worker 1 into `draining` without blocking.
    assert!(state.spawn(rune_gpu::TextureFormat::Rgba16Float, move |cancel, _sent| {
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
    assert!(state.spawn(rune_gpu::TextureFormat::Bgra8Unorm, move |_cancel, _sent| {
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
        PINNED_SLOT_LAYER, PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST, PINNED_SLOT_RECT_OPAQUE,
        PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE, PINNED_SLOTS,
    };

    let full = super::scatter_dxbc_slots(vec![
        Some("rect"),
        Some("shadow"),
        Some("glyph"),
        Some("tri"),
        Some("glyph_atlas"),
        Some("image"),
        Some("layer"),
    ]);
    assert_eq!(full.len(), PINNED_SLOTS);
    assert_eq!(full[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(full[PINNED_SLOT_SHADOW], Some("shadow"));
    assert_eq!(full[PINNED_SLOT_GLYPH], Some("glyph"));
    assert_eq!(full[PINNED_SLOT_IMAGE], Some("image"));
    assert_eq!(full[PINNED_SLOT_GLYPH_ATLAS], Some("glyph_atlas"));
    assert_eq!(full[PINNED_SLOT_LAYER], Some("layer"));
    assert_eq!(full[PINNED_SLOT_TRIANGLE], Some("tri"));
    // Vulkan-only `image_fast` remains `None` on DX12.
    assert_eq!(full[PINNED_SLOT_IMAGE_FAST], None);
    assert_eq!(full[PINNED_SLOT_RECT_OPAQUE], None);
    assert_eq!(full[PINNED_SLOT_RECT_FAST], None);

    // Cold/stale triangle, glyph-atlas, image, and layer slots leave their slots `None` while
    // preserving core slots.
    let stale = super::scatter_dxbc_slots(vec![
        Some("rect"),
        Some("shadow"),
        Some("glyph"),
        None,
        None,
        None,
        None,
    ]);
    assert_eq!(stale[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(stale[PINNED_SLOT_SHADOW], Some("shadow"));
    assert_eq!(stale[PINNED_SLOT_GLYPH], Some("glyph"));
    assert_eq!(stale[PINNED_SLOT_IMAGE], None);
    assert_eq!(stale[PINNED_SLOT_GLYPH_ATLAS], None);
    assert_eq!(stale[PINNED_SLOT_LAYER], None);
    assert_eq!(stale[PINNED_SLOT_TRIANGLE], None);
}

#[test]
fn dxbc_pinned_specs_select_dedicated_layer_and_image_slots() {
    use super::super::{
        DXBC_PINNED, DXBC_PINNED_KINDS, PINNED_SLOT_IMAGE, PINNED_SLOT_IMAGE_FAST,
        PINNED_SLOT_LAYER, PINNED_SLOT_TRIANGLE, pinned_classic_wgsl, pinned_spec_wgsl_blake3,
        pinned_wgsl,
    };
    use crate::Kind;

    assert_eq!(DXBC_PINNED.len(), 7);
    assert_eq!(DXBC_PINNED_KINDS, [0, 1, 2, 6, 2, 7, 8]);

    let image_idx = crate::dxbc::pinned_spec_index(PINNED_SLOT_IMAGE)
        .expect("PINNED_SLOT_IMAGE must map to a dedicated DXBC_PINNED spec");
    let layer_idx = crate::dxbc::pinned_spec_index(PINNED_SLOT_LAYER)
        .expect("PINNED_SLOT_LAYER must map to a dedicated DXBC_PINNED spec");
    let tri_idx = crate::dxbc::pinned_spec_index(PINNED_SLOT_TRIANGLE)
        .expect("PINNED_SLOT_TRIANGLE must map to a dedicated DXBC_PINNED spec");
    assert_eq!(crate::dxbc::pinned_spec_index(PINNED_SLOT_IMAGE_FAST), None);

    assert_eq!(image_idx, 5);
    assert_eq!(layer_idx, 6);
    assert_ne!(layer_idx, tri_idx, "slot 6 Layer must not collide with Kind::Triangle (6)");

    let image_spec = DXBC_PINNED[image_idx];
    assert_eq!(image_spec.slot, PINNED_SLOT_IMAGE);
    assert_eq!(image_spec.kind, Kind::Image.as_u32());
    assert!(image_spec.classic, "DXBC image fragment should compile from outline-free Classic WGSL");
    assert_eq!(image_spec.tag, "k7");

    let layer_spec = DXBC_PINNED[layer_idx];
    assert_eq!(layer_spec.slot, PINNED_SLOT_LAYER);
    assert_eq!(layer_spec.kind, Kind::Layer.as_u32());
    assert!(layer_spec.classic, "DXBC layer fragment should compile from outline-free Classic WGSL");
    assert_eq!(layer_spec.tag, "k8");

    // Verify each spec hashes its outline-free Classic WGSL rather than Windfoil WGSL.
    let hash_lf = |src: String| {
        let lf = if src.contains('\r') { src.replace("\r\n", "\n") } else { src };
        rune_core::blake3::hash(lf.as_bytes()).to_hex().to_string()
    };
    let image_hash = pinned_spec_wgsl_blake3(image_spec).expect("image spec WGSL hash");
    let layer_hash = pinned_spec_wgsl_blake3(layer_spec).expect("layer spec WGSL hash");
    assert_ne!(image_hash, layer_hash);
    assert_eq!(image_hash, hash_lf(pinned_classic_wgsl(Kind::Image.as_u32()).expect("classic image wgsl")));
    assert_eq!(layer_hash, hash_lf(pinned_classic_wgsl(Kind::Layer.as_u32()).expect("classic layer wgsl")));
    assert_ne!(image_hash, hash_lf(pinned_wgsl(Kind::Image.as_u32()).expect("windfoil image wgsl")));
    assert_ne!(layer_hash, hash_lf(pinned_wgsl(Kind::Layer.as_u32()).expect("windfoil layer wgsl")));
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

    let coord = Arc::new(PinnedCoordinator::<Vec<Option<rune_gpu::RenderPipeline>>>::new());
    let key = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false };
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

const MINIMAL_TEST_WGSL: &str = r#"
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4<f32>(p[i], 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 1.0);
}
"#;

#[test]
fn cloned_shader_handle_keeps_ir_guard_live_after_original_wrapper_drops() {
    use crate::dxbc::{ShaderIrGuard, Shaders, TrackedShader};

    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())) else {
        return;
    };
    let Ok((device, _queue)) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())) else {
        return;
    };

    let live_ir = Arc::new(AtomicUsize::new(1));
    let releases = Arc::new(AtomicUsize::new(0));
    let live_w = Arc::clone(&live_ir);
    let rel_w = Arc::clone(&releases);
    let guard = ShaderIrGuard::new(Some(Box::new(move || {
        live_w.fetch_sub(1, Ordering::AcqRel);
        rel_w.fetch_add(1, Ordering::AcqRel);
        1
    })))
    .expect("releaser creates guard");

    let raw = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("tracked shader share test"),
        source: rune_gpu::ShaderSource::Wgsl(MINIMAL_TEST_WGSL.into()),
    });
    let tracked = TrackedShader::with_test_guard(raw, Some(guard));
    let shaders = Shaders { vertex: tracked.clone(), fragment: tracked };

    // Cloning either `Shaders` or its `TrackedShader` stage handles must carry the shared
    // `Arc<ShaderIrGuard>` so dropping the original wrapper never releases IR early.
    let cloned_vertex = shaders.vertex.clone();
    let cloned_shaders = shaders.clone();
    assert_eq!(cloned_vertex, cloned_shaders.vertex);
    drop(shaders);
    assert_eq!(live_ir.load(Ordering::Acquire), 1, "IR must stay live after original Shaders drops");
    assert_eq!(releases.load(Ordering::Acquire), 0);

    drop(cloned_shaders);
    assert_eq!(live_ir.load(Ordering::Acquire), 1, "cloned TrackedShader handle must keep IR live");
    assert_eq!(releases.load(Ordering::Acquire), 0);

    drop(cloned_vertex);
    assert_eq!(live_ir.load(Ordering::Acquire), 0, "dropping the final cloned handle must release IR");
    assert_eq!(releases.load(Ordering::Acquire), 1);
}

#[cfg(any(target_os = "android", target_os = "linux"))]
#[test]
fn vulkan_capture_shader_ir_releases_intermediate_ir_and_lazy_rebuild_succeeds() {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::VULKAN;
    let instance = rune_gpu::Instance::new(desc);
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())) else {
        return;
    };
    if adapter.get_info().backend != rune_gpu::Backend::Vulkan {
        return;
    }
    let Ok((device, _queue)) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())) else {
        return;
    };

    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("ir test"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let make_shaders_pipeline = |shaders: &crate::dxbc::Shaders, format: rune_gpu::TextureFormat| {
        let targets = [Some(rune_gpu::ColorTargetState {
            format,
            blend: None,
            write_mask: rune_gpu::ColorWrites::ALL,
        })];
        shaders.create_render_pipeline(
            &device,
            &crate::dxbc::RenderPipelineSpec {
                label: Some("ir test"),
                layout: Some(&layout),
                vertex_entry: Some("vs"),
                vertex_buffers: &[],
                primitive: rune_gpu::PrimitiveState::default(),
                fragment_entry: Some("fs"),
                fragment_constants: &[],
                targets: &targets,
                cache: None,
            },
        )
    };
    let make_tracked_pipeline = |shader: &crate::dxbc::TrackedShader, format: rune_gpu::TextureFormat| {
        let targets = [Some(rune_gpu::ColorTargetState {
            format,
            blend: None,
            write_mask: rune_gpu::ColorWrites::ALL,
        })];
        shader.create_render_pipeline(
            &device,
            &crate::dxbc::RenderPipelineSpec {
                label: Some("ir test"),
                layout: Some(&layout),
                vertex_entry: Some("vs"),
                vertex_buffers: &[],
                primitive: rune_gpu::PrimitiveState::default(),
                fragment_entry: Some("fs"),
                fragment_constants: &[],
                targets: &targets,
                cache: None,
            },
        )
    };

    // 1. Direct capture check: while `pipeline1` still retains `Arc<ShaderModule>` inside
    // wgpu-core, invoking the captured releaser must free the 1 live NagaShader IR payload.
    let (module, releaser) = crate::dxbc::capture_vulkan_ir(|| {
        device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("ir test"),
            source: rune_gpu::ShaderSource::Wgsl(MINIMAL_TEST_WGSL.into()),
        })
    });
    let raw = crate::dxbc::TrackedShader::untracked(module);
    let pipeline1 = make_tracked_pipeline(&raw, rune_gpu::TextureFormat::Rgba8Unorm);
    drop(raw);
    let freed = releaser.expect("Vulkan Intermediate shader must be captured")();
    assert_eq!(freed, 1, "pinned pipeline ShaderModule Naga IR must be freed while pipeline stays alive");

    // 2. `Shaders::from_wgsl` binds the IR guard to its `TrackedShader` stages and lazily rebuilds
    // cleanly for a second unpinned/uncached format after the first `Shaders` dropped.
    let shaders = crate::dxbc::Shaders::from_wgsl(&device, Some("ir test lazy"), MINIMAL_TEST_WGSL);
    assert!(shaders.has_ir_guard(), "Vulkan Shaders::from_wgsl must attach IR release guard");
    let pipeline2 = make_shaders_pipeline(&shaders, rune_gpu::TextureFormat::Bgra8Unorm);
    drop(shaders);

    let lazy_shaders = crate::dxbc::Shaders::from_wgsl(&device, Some("ir test unpinned"), MINIMAL_TEST_WGSL);
    let pipeline3 = make_shaders_pipeline(&lazy_shaders, rune_gpu::TextureFormat::Rgba16Float);
    drop(lazy_shaders);

    // 3. Cloned `TrackedShader` stage handles must keep Vulkan Naga IR live after the original
    // `Shaders` wrapper drops so later pipeline builds never fail with an IR-released linkage error.
    let shared = crate::dxbc::Shaders::from_wgsl(&device, Some("ir test shared"), MINIMAL_TEST_WGSL);
    assert!(shared.has_ir_guard());
    let cloned_vertex = shared.vertex.clone();
    let cloned_shaders = shared.clone();
    drop(shared);
    assert!(cloned_vertex.has_ir_guard(), "cloned TrackedShader must retain IR guard");
    assert!(cloned_shaders.has_ir_guard(), "cloned Shaders must retain IR guard");

    let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(rune_gpu::ErrorFilter::Internal);
    let pipeline4 = make_shaders_pipeline(&cloned_shaders, rune_gpu::TextureFormat::Bgra8Unorm);
    drop(cloned_shaders);
    let pipeline5 = make_tracked_pipeline(&cloned_vertex, rune_gpu::TextureFormat::Rgba8Unorm);
    assert!(
        rune_core::task::block_on(internal.pop()).is_none(),
        "cloned shader handle must keep Vulkan Naga IR live after original wrapper drops",
    );
    assert!(
        rune_core::task::block_on(validation.pop()).is_none(),
        "pipeline built from surviving cloned shader handle must pass validation",
    );
    drop(cloned_vertex);
    drop((pipeline1, pipeline2, pipeline3, pipeline4, pipeline5));
}
