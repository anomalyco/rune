use super::{PassRenderState, clamp_scissor};

#[test]
fn pass_render_state_deduplicates_bindings_and_clears_style_block_on_pipeline_change() {
    let mut state = PassRenderState::default();
    let r1 = 1u64;

    // Scissor deduplication.
    assert!(state.set_scissor([0, 0, 800, 600]));
    assert!(!state.set_scissor([0, 0, 800, 600]));
    assert!(state.set_scissor([16, 16, 400, 300]));
    assert_eq!(state.applied_scissor, Some([16, 16, 400, 300]));

    // Group 0 deduplication.
    assert!(state.set_group0(r1, 0x1000));
    assert!(!state.set_group0(r1, 0x1000));
    assert!(state.set_group0(r1, 0x2000));
    assert!(!state.set_group0(r1, 0x2000));

    // Vertex buffer deduplication (distinct addresses for wide vs compact buffers).
    assert!(state.set_vertex(r1, 0x3000));
    assert!(!state.set_vertex(r1, 0x3000));
    assert!(state.set_vertex(r1, 0x4000));
    assert!(!state.set_vertex(r1, 0x4000));

    // Pipeline & compact style-block deduplication: switching pipeline clears style block
    // because dynamic bind group 1 is tied to the bound pipeline layout.
    assert!(state.set_pipeline(r1, 0xA000));
    assert!(!state.set_pipeline(r1, 0xA000));
    assert!(state.set_style_block(r1, 0x5000, 3));
    assert!(!state.set_style_block(r1, 0x5000, 3));
    assert!(state.set_style_block(r1, 0x5000, 4));
    assert!(!state.set_style_block(r1, 0x5000, 4));

    // Switching pipeline clears bound_style_block, forcing rebind even for the same block index.
    assert!(state.set_pipeline(r1, 0xB000));
    assert_eq!(state.bound_style_block, None);
    assert!(state.set_style_block(r1, 0x5000, 4));
    assert!(!state.set_style_block(r1, 0x5000, 4));

    // Scissor changes never invalidate pipeline, bind group, vertex buffer, or style block.
    assert!(state.set_scissor([0, 0, 800, 600]));
    assert!(!state.set_pipeline(r1, 0xB000));
    assert!(!state.set_group0(r1, 0x2000));
    assert!(!state.set_vertex(r1, 0x4000));
    assert!(!state.set_style_block(r1, 0x5000, 4));

    // Explicit reset clears every tracked field so external pass mutations can never drift.
    state.reset();
    assert_eq!(state, PassRenderState::default());
    assert!(state.set_scissor([0, 0, 800, 600]));
    assert!(state.set_pipeline(r1, 0xB000));
    assert!(state.set_group0(r1, 0x2000));
    assert!(state.set_vertex(r1, 0x4000));
    assert!(state.set_style_block(r1, 0x5000, 4));
}

#[test]
fn pass_render_state_rebinds_across_alternating_renderers_on_one_pass() {
    let mut state = PassRenderState::default();
    let (r1, r2) = (10u64, 20u64);

    // Renderer 1 binds pipeline, group 0, wide/compact vertex buffer, and compact style block 0.
    assert!(state.set_pipeline(r1, 0x1000));
    assert!(state.set_group0(r1, 0x2000));
    assert!(state.set_vertex(r1, 0x3000));
    assert!(state.set_style_block(r1, 0x4000, 0));

    // Renderer 2 drawing on the same ActivePass MUST rebind every slot even when addresses or
    // compact style-block indices coincide (e.g. same style_block == 0 or reused allocation).
    assert!(state.set_pipeline(r2, 0x1000));
    assert!(state.set_group0(r2, 0x2000));
    assert!(state.set_vertex(r2, 0x3000));
    assert!(state.set_style_block(r2, 0x4000, 0));

    // Steady draws within Renderer 2 stay deduplicated.
    assert!(!state.set_pipeline(r2, 0x1000));
    assert!(!state.set_group0(r2, 0x2000));
    assert!(!state.set_vertex(r2, 0x3000));
    assert!(!state.set_style_block(r2, 0x4000, 0));

    // Alternating back to Renderer 1 rebinds cleanly again.
    assert!(state.set_pipeline(r1, 0x1000));
    assert!(state.set_group0(r1, 0x2000));
    assert!(state.set_vertex(r1, 0x3000));
    assert!(state.set_style_block(r1, 0x4000, 0));

    // Distinct style bind group on the same renderer with the same block index also rebinds.
    assert!(state.set_style_block(r1, 0x4100, 0));
    assert!(!state.set_style_block(r1, 0x4100, 0));
}

#[test]
fn clamp_scissor_intersects_bounds_and_handles_disjoint_or_saturated_rects() {
    // No bound passes rect through unchanged.
    assert_eq!(clamp_scissor([10, 20, 100, 50], None), [10, 20, 100, 50]);

    // Overlapping bound clamps to exact intersection.
    assert_eq!(
        clamp_scissor([10, 20, 100, 50], Some([50, 30, 80, 100])),
        [50, 30, 60, 40],
    );

    // Identical clamped result across different outer/inner clips enables scissor dedup.
    let bound = Some([40, 40, 20, 20]);
    let full = clamp_scissor([0, 0, 800, 600], bound);
    let inner = clamp_scissor([20, 20, 200, 200], bound);
    assert_eq!(full, [40, 40, 20, 20]);
    assert_eq!(inner, full);

    let mut state = PassRenderState::default();
    assert!(state.set_scissor(full));
    assert!(!state.set_scissor(inner));

    // Disjoint bound collapses to zero width/height without underflow.
    assert_eq!(clamp_scissor([0, 0, 10, 10], Some([50, 50, 20, 20])), [50, 50, 0, 0]);

    // Extreme u32 coordinates saturate safely without wrap-around.
    assert_eq!(
        clamp_scissor([u32::MAX - 10, 0, 100, 50], Some([u32::MAX - 20, 0, 15, 50])),
        [u32::MAX - 10, 0, 5, 50],
    );
}

#[test]
fn split_reopen_scissor_seeds_explicit_or_full_src_size_and_skips_empty() {
    assert_eq!(
        super::split::reopen_scissor(Some([10, 20, 30, 40]), [100, 80]),
        Some([10, 20, 30, 40]),
    );
    assert_eq!(
        super::split::reopen_scissor(None, [100, 80]),
        Some([0, 0, 100, 80]),
    );
    assert_eq!(super::split::reopen_scissor(None, [0, 80]), None);
    assert_eq!(super::split::reopen_scissor(Some([0, 0, 10, 10]), [100, 0]), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn owned_pass_tracks_render_state_resets_on_deref_mut_and_seeds_on_split() {
    use super::ActivePass;
    use crate::{OFFSCREEN_FORMAT, Renderer};

    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        desc.backends = wgpu::Backends::DX12;
    }
    desc.flags &= !wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = wgpu::Instance::new(desc);
    let pick = match rune_gpu::pick::pick(&instance, None, false) {
        Ok(pick) => pick,
        Err(err) => {
            rune_gpu::skip_test_without_gpu(&err);
            return;
        }
    };
    let limits = wgpu::Limits::downlevel_defaults()
        .using_resolution(pick.adapter.limits())
        .using_alignment(pick.adapter.limits());
    let Ok((device, _queue)) = pollster::block_on(pick.adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rune-render-pass-tests"),
        required_features: rune_gpu::backend::free_features(&pick.adapter),
        required_limits: limits,
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    })) else {
        return;
    };

    let owned_state = |pass: &ActivePass<'_, '_>| -> PassRenderState {
        match pass {
            ActivePass::Owned(owned) => owned.render_state,
            _ => panic!("expected ActivePass::Owned"),
        }
    };

    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.ensure_backdrop(&device, OFFSCREEN_FORMAT, [0, 0], [64, 64]);

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("owned pass render state test target"),
        size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    let pass = enc
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("owned pass render state test"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();

    // Fresh owned_timed pass must not pre-assume a scissor (callers like apply_subrect_viewport
    // may already have narrowed the hardware scissor before wrapping the pass).
    let mut active = ActivePass::owned_timed(pass, &mut enc, &view, None);
    assert_eq!(owned_state(&active), PassRenderState::default());

    // set_scissor updates and deduplicates applied_scissor on Owned passes.
    active.set_scissor(Some([4, 8, 24, 16]), [64, 64]);
    assert_eq!(active.scissor(), Some([4, 8, 24, 16]));
    assert_eq!(owned_state(&active).applied_scissor, Some([4, 8, 24, 16]));

    // pass_and_state returns Owned's internal PassRenderState and persists across calls.
    {
        let (_raw, state) = active.pass_and_state();
        assert!(state.set_pipeline(1, 0x1000));
        assert!(state.set_group0(1, 0x2000));
        assert!(state.set_vertex(1, 0x3000));
        assert!(state.set_style_block(1, 0x4000, 2));
    }
    {
        let (_raw, state) = active.pass_and_state();
        assert!(!state.set_pipeline(1, 0x1000));
        assert!(!state.set_group0(1, 0x2000));
        assert!(!state.set_vertex(1, 0x3000));
        assert!(!state.set_style_block(1, 0x4000, 2));
        assert_eq!(state.applied_scissor, Some([4, 8, 24, 16]));
    }

    // Repeated set_scissor with the same rect keeps all tracked bindings intact.
    active.set_scissor(Some([4, 8, 24, 16]), [64, 64]);
    assert_eq!(owned_state(&active).bound_pipeline, Some((1, 0x1000)));
    assert_eq!(owned_state(&active).applied_scissor, Some([4, 8, 24, 16]));

    // DerefMut automatically clears Owned's tracked render state so direct pass edits never drift.
    active.set_viewport(0.0, 0.0, 64.0, 64.0, 0.0, 1.0);
    assert_eq!(owned_state(&active), PassRenderState::default());

    // Explicit reset_render_state clears Owned's tracked render state as well.
    active.set_scissor(Some([2, 2, 20, 20]), [64, 64]);
    {
        let (_raw, state) = active.pass_and_state();
        assert!(state.set_pipeline(1, 0x2000));
    }
    active.reset_render_state();
    assert_eq!(owned_state(&active), PassRenderState::default());

    // ActivePass::split clears bindings on the new pass and seeds applied_scissor with the exact
    // scissor rect finish_split applied (explicit scope scissor).
    active.set_scissor(Some([6, 10, 30, 20]), [64, 64]);
    {
        let (_raw, state) = active.pass_and_state();
        assert!(state.set_pipeline(1, 0x3000));
        assert!(state.set_group0(1, 0x3100));
        assert!(state.set_vertex(1, 0x3200));
    }
    assert!(
        active
            .split(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [64, 64], false, None, |_, _| {})
            .is_some(),
        "split with pooled backdrop and COPY_SRC|TEXTURE_BINDING must succeed",
    );
    assert_eq!(
        owned_state(&active),
        PassRenderState {
            applied_scissor: Some([6, 10, 30, 20]),
            ..PassRenderState::default()
        },
    );

    // When scissor is None, finish_split seeds [0, 0, src_w, src_h] for both full and sub-rect sizes.
    active.set_scissor(None, [64, 64]);
    assert!(
        active
            .split(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [64, 64], false, None, |_, _| {})
            .is_some(),
    );
    assert_eq!(
        owned_state(&active),
        PassRenderState {
            applied_scissor: Some([0, 0, 64, 64]),
            ..PassRenderState::default()
        },
    );

    assert!(
        active
            .split(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [48, 32], false, None, |_, _| {})
            .is_some(),
    );
    assert_eq!(
        owned_state(&active),
        PassRenderState {
            applied_scissor: Some([0, 0, 48, 32]),
            ..PassRenderState::default()
        },
    );
    drop(active);
}

#[test]
fn split_failure_classifies_only_missing_target_copy_usages_for_surfacing() {
    use super::SplitFailure;

    assert!(!SplitFailure::NoPooledBackdrop.is_missing_target_copy_usage());
    assert!(!SplitFailure::BorrowedPass.is_missing_target_copy_usage());
    assert!(!SplitFailure::ParkedPass.is_missing_target_copy_usage());
    assert!(
        SplitFailure::UnsupportedCopyPath {
            src_format: wgpu::TextureFormat::Rgba8Unorm,
            src_usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            prefer_blit: false,
        }
        .is_missing_target_copy_usage()
    );
    assert!(
        SplitFailure::UnsupportedCopyPath {
            src_format: wgpu::TextureFormat::Bgra8Unorm,
            src_usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            prefer_blit: true,
        }
        .is_missing_target_copy_usage()
    );
    assert!(
        SplitFailure::UnpackableBlitOffset {
            src_format: wgpu::TextureFormat::Bgra8Unorm,
            src_usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING,
        }
        .is_missing_target_copy_usage()
    );
}

#[test]
fn report_missing_backdrop_copy_usage_deduplicates_per_tap_and_delivers_to_new_tap() {
    use std::sync::{Arc, Mutex};

    use rune_core::diagnostic::{
        DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics,
    };

    use super::SplitFailure;

    const TAG: &str = "pass_tests::report_missing_backdrop_copy_usage_dedup";
    let missing = SplitFailure::UnsupportedCopyPath {
        src_format: wgpu::TextureFormat::Rgba8Unorm,
        src_usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        prefer_blit: false,
    };

    // First tap: non-missing-usage variants emit nothing; missing COPY_SRC emits once across
    // repeated calls under the same listener epoch.
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let sink_a = Arc::clone(&seen_a);
    let tap_a = tap_diagnostics(move |diag| {
        if diag.message().contains(TAG) {
            sink_a.lock().unwrap().push(diag.clone());
        }
    });
    for ignored in [
        SplitFailure::NoPooledBackdrop,
        SplitFailure::BorrowedPass,
        SplitFailure::ParkedPass,
    ] {
        super::split::report_missing_backdrop_copy_usage(
            TAG,
            ignored,
            wgpu::TextureFormat::Rgba8Unorm,
            false,
            &[],
        );
    }
    super::split::report_missing_backdrop_copy_usage(
        TAG,
        missing,
        wgpu::TextureFormat::Rgba8Unorm,
        false,
        &[],
    );
    super::split::report_missing_backdrop_copy_usage(
        TAG,
        missing,
        wgpu::TextureFormat::Rgba8Unorm,
        false,
        &[],
    );
    drop(tap_a);
    {
        let list = seen_a.lock().unwrap();
        assert_eq!(list.len(), 1, "expected exactly 1 diagnostic on first tap: {list:?}");
        assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Surface);
        assert_eq!(list[0].severity(), DiagnosticSeverity::Degraded);
        assert_eq!(list[0].code(), DiagnosticCode::SurfaceFeatureFallback);
        assert!(list[0].window().is_none());
        assert!(list[0].message().contains("COPY_SRC"), "msg={}", list[0].message());
    }

    // Second tap installed later bumps `listener_epoch()` and must still receive one delivery even
    // though the process-wide console warning was already claimed above.
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let sink_b = Arc::clone(&seen_b);
    let tap_b = tap_diagnostics(move |diag| {
        if diag.message().contains(TAG) {
            sink_b.lock().unwrap().push(diag.clone());
        }
    });
    super::split::report_missing_backdrop_copy_usage(
        TAG,
        missing,
        wgpu::TextureFormat::Rgba8Unorm,
        false,
        &[],
    );
    super::split::report_missing_backdrop_copy_usage(
        TAG,
        missing,
        wgpu::TextureFormat::Rgba8Unorm,
        false,
        &[],
    );
    drop(tap_b);
    let list_b = seen_b.lock().unwrap();
    assert_eq!(list_b.len(), 1, "expected exactly 1 diagnostic on new tap: {list_b:?}");
    assert_eq!(list_b[0].code(), DiagnosticCode::SurfaceFeatureFallback);
}

#[test]
fn missing_copy_diagnostic_dedup_suppresses_overflow_and_resets_on_new_tap_epoch() {
    use std::sync::{Arc, Mutex};

    use rune_core::diagnostic::{DiagnosticCode, listener_epoch, tap_diagnostics};

    use super::SplitFailure;
    use super::split::{MAX_THREAD_DEDUP_KEYS, should_emit_missing_copy_diagnostic_at};

    const BASE: u64 = 0xDEDE_0000_0000_0000;
    const OVERFLOW_TAG: &str = "pass_tests::missing_copy_dedup_saturation_overflow";

    // Epoch 0 (no active diagnostic listeners) never emits.
    assert!(!should_emit_missing_copy_diagnostic_at(BASE, 0));

    let missing = SplitFailure::UnsupportedCopyPath {
        src_format: wgpu::TextureFormat::Rgba8Unorm,
        src_usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        prefer_blit: false,
    };

    // Install tap 1: fill all `MAX_THREAD_DEDUP_KEYS` (64) slots in its epoch.
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let sink_a = Arc::clone(&seen_a);
    let tap_a = tap_diagnostics(move |diag| {
        if diag.message().contains(OVERFLOW_TAG) {
            sink_a.lock().unwrap().push(diag.clone());
        }
    });
    let ep1 = listener_epoch();
    assert_ne!(ep1, 0, "active tap must yield a non-zero listener epoch");

    for i in 0..MAX_THREAD_DEDUP_KEYS {
        let fp = BASE + i as u64;
        assert!(
            should_emit_missing_copy_diagnostic_at(fp, ep1),
            "slot {i} within cap must emit once",
        );
        assert!(
            !should_emit_missing_copy_diagnostic_at(fp, ep1),
            "repeat of slot {i} in same epoch must be deduplicated",
        );
    }

    // 65th and 66th distinct fingerprints in the same epoch must be suppressed without allocation.
    let fp_overflow_1 = BASE + MAX_THREAD_DEDUP_KEYS as u64;
    let fp_overflow_2 = BASE + MAX_THREAD_DEDUP_KEYS as u64 + 1;
    assert!(!should_emit_missing_copy_diagnostic_at(fp_overflow_1, ep1));
    assert!(!should_emit_missing_copy_diagnostic_at(fp_overflow_2, ep1));

    // While still in `ep1`, end-to-end `report_missing_backdrop_copy_usage` must also suppress.
    if listener_epoch() == ep1 {
        super::split::report_missing_backdrop_copy_usage(
            OVERFLOW_TAG,
            missing,
            wgpu::TextureFormat::Rgba8Unorm,
            false,
            &[],
        );
        assert!(
            seen_a.lock().unwrap().is_empty(),
            "overflowing fingerprint must be suppressed while current epoch is saturated",
        );
    }
    drop(tap_a);

    // Installing a new tap bumps `listener_epoch()`, pruning stale `ep1` entries and delivering.
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let sink_b = Arc::clone(&seen_b);
    let tap_b = tap_diagnostics(move |diag| {
        if diag.message().contains(OVERFLOW_TAG) {
            sink_b.lock().unwrap().push(diag.clone());
        }
    });
    let ep2 = listener_epoch();
    assert!(ep2 > ep1, "fresh tap must advance listener_epoch");
    assert!(
        should_emit_missing_copy_diagnostic_at(fp_overflow_1, ep2),
        "new epoch must prune stale entries and admit previously suppressed fingerprint",
    );
    assert!(!should_emit_missing_copy_diagnostic_at(fp_overflow_1, ep2));

    super::split::report_missing_backdrop_copy_usage(
        OVERFLOW_TAG,
        missing,
        wgpu::TextureFormat::Rgba8Unorm,
        false,
        &[],
    );
    drop(tap_b);
    let list_b = seen_b.lock().unwrap();
    assert_eq!(list_b.len(), 1, "new tap must receive overflow diagnostic after epoch advance");
    assert_eq!(list_b[0].code(), DiagnosticCode::SurfaceFeatureFallback);
}
