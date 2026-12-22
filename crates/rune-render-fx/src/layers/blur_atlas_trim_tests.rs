//! Regression tests for `BlurAtlas` `capture_cmds_full` tracking, projection confirmation across
//! `trim_unused` / `give_back(false)`, Gate B disjoint-loop stability, and defense-in-depth in
//! `sync_kept_layer_reuse` (`anomalyco/rune#11474`).

#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;
use std::sync::atomic::Ordering;

use bytemuck::Zeroable;

use super::plan::LayersBlurAtlasPlanFxExt as _;
use super::rebind::LayersBlurAtlasRebindSuperFxExt as _;
use super::super::LayersFxSlotExt as _;
use super::super::fx_ext::LayersScanReuseFxExt as _;
use super::{BlurCohortSlot, BlurTier, PageCaptureMode};
use crate::RendererFxAccessExt as _;
use crate::{Instance, KIND_RECT, KeptDraw, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer};

struct LiveHostHooks;

impl crate::HostDeviceHooks for LiveHostHooks {
    fn is_lost(&self) -> bool {
        false
    }
    fn error_gen(&self) -> u64 {
        0
    }
    fn is_lost_or_terminal_failed(&self) -> bool {
        false
    }
    fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
}

struct TestCtx {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    can_readback: bool,
}

fn test_ctx(label: &str) -> Option<TestCtx> {
    crate::install_fx_bootstrap();
    let opts = rune_gpu::RequestAdapterOptions::default();
    let desc = rune_gpu::DeviceDescriptor::default();
    let inst = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let pair = rune_core::task::block_on(inst.request_adapter(&opts))
        .ok()
        .and_then(|a| rune_core::task::block_on(a.request_device(&desc)).ok())
        .or_else(|| {
            #[cfg(feature = "test-gpu-noop")]
            {
                let mut id = rune_gpu::InstanceDescriptor::new_without_display_handle();
                id.backends = rune_gpu::Backends::NOOP;
                id.backend_options.noop.enable = true;
                let a = rune_core::task::block_on(
                    rune_gpu::Instance::new(id).request_adapter(&opts),
                )
                .ok()?;
                rune_core::task::block_on(a.request_device(&desc)).ok()
            }
            #[cfg(not(feature = "test-gpu-noop"))]
            {
                None
            }
        })?;
    let info = pair.0.adapter_info();
    let is_warp = rune_gpu::present_policy::is_dx12_warp(&info);
    let is_noop = info.backend == rune_gpu::Backend::Noop;
    eprintln!(
        "[{label}] adapter={} backend={:?} type={:?} warp={is_warp} readback={}",
        info.name,
        info.backend,
        info.device_type,
        !is_warp && !is_noop,
    );
    if is_warp {
        return None;
    }
    crate::layers::register_layer_effects();
    Some(TestCtx { device: pair.0, queue: pair.1, can_readback: !is_noop })
}

fn new_renderer(device: &rune_gpu::Device) -> Renderer {
    let mut r = Renderer::new(device, OFFSCREEN_FORMAT);
    r.set_host_hooks(Some(Arc::new(LiveHostHooks)));
    r
}

fn assert_blur_atlas_active(r: &Renderer, context: &str) {
    let ba = &r.layers_fx().blur_atlas;
    assert!(
        ba.has_active(),
        "expected active blur atlas for {context} (working={}, pipelines={}, active_pages={})",
        r.breakers.blur_atlas.working(),
        ba.pipelines.is_some(),
        ba.active_pages,
    );
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect, fill, params: [0.0, KIND_RECT, 0.0, 0.0], clip: NO_CLIP, ..Instance::zeroed() }
}

fn push_blurred(out: &mut Vec<Instance>, rect: [f32; 4], sigma: f32, fill: [f32; 4]) {
    out.push(Instance::begin_layer(rect, NO_CLIP, LayerSpec { blur: sigma, ..Default::default() }));
    out.push(rect_inst(rect, fill));
    out.push(Instance::end_layer());
}

fn draw_and_read(
    ctx: &TestCtx,
    r: &mut Renderer,
    target: &Offscreen,
    clear: [f32; 4],
) -> Option<Vec<u8>> {
    let mut enc = ctx.device.create_command_encoder(&Default::default());
    r.draw(&mut enc, &target.view, clear);
    if ctx.can_readback {
        target.copy(&mut enc);
    }
    let _sub = r.submit(&ctx.queue, enc);
    rune_gpu::health::poll(&ctx.device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    ctx.can_readback.then(|| target.read(&ctx.device))
}

#[allow(clippy::too_many_arguments)]
fn run_ui_frame(
    ctx: &TestCtx,
    r: &mut Renderer,
    atlas: &mut rune_text::Atlas,
    target: &Offscreen,
    vp: (u32, u32),
    clear: [f32; 4],
    scene_id: u64,
    insts: &[Instance],
) -> Option<Vec<u8>> {
    r.next_instances(scene_id, None, insts);
    r.prepare_ui(&ctx.device, &ctx.queue, atlas, insts, vp);
    draw_and_read(ctx, r, target, clear)
}

fn px_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * width + x) * 4) as usize;
    [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
}

#[test]
fn gate_a_skip_and_incremental_survive_trim_unused_and_give_back_across_tiers() {
    let Some(ctx) = test_ctx("gate_a_tiers") else { return };
    let clear = [0.0, 0.0, 0.0, 0.0];
    let images = rune_image::pixels::ImageAtlas::default();
    let mut resident = rune_core::HashMap::default();

    // Part 1: Skip mode across Small (1.0), Direct (2.0), and Reduced (5.0) tiers.
    {
        let vp = (448u32, 128u32);
        let target = Offscreen::new(&ctx.device, vp.0, vp.1);
        let mut r = new_renderer(&ctx.device);
        let mut atlas = rune_text::Atlas::new();
        r.set_presence_blur_cohort(&[
            BlurCohortSlot { node_id: 1, rect: [0, 0, 128, 128], needs_direct_scratch: true },
            BlurCohortSlot { node_id: 2, rect: [128, 0, 128, 128], needs_direct_scratch: true },
            BlurCohortSlot { node_id: 3, rect: [256, 0, 128, 128], needs_direct_scratch: true },
        ]);
        let build = |extra_layer: bool| {
            let mut out = Vec::new();
            push_blurred(&mut out, [24.0, 24.0, 48.0, 48.0], 1.0, [1.0, 0.1, 0.1, 1.0]);
            push_blurred(&mut out, [152.0, 24.0, 48.0, 48.0], 2.0, [0.1, 1.0, 0.1, 1.0]);
            push_blurred(&mut out, [280.0, 24.0, 48.0, 48.0], 5.0, [0.1, 0.2, 1.0, 1.0]);
            if extra_layer {
                out.push(Instance::begin_layer([400.0, 88.0, 16.0, 16.0], NO_CLIP, LayerSpec::default()));
                out.push(rect_inst([400.0, 88.0, 16.0, 16.0], [0.5, 0.5, 0.5, 1.0]));
                out.push(Instance::end_layer());
            }
            out
        };

        let s1 = build(false);
        let base_px = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 1, &s1);
        assert_blur_atlas_active(&r, "Small/Direct/Reduced baseline");
        {
            let ba = &r.layers_fx().blur_atlas;
            assert_eq!(ba.active_pages().len(), 1);
            let p = &ba.active_pages()[0];
            assert_eq!(p.capture_mode, PageCaptureMode::Full);
            assert!(p.capture_cmds_full);
            let tiers: Vec<BlurTier> = p.tiles.iter().map(|t| t.tier).collect();
            assert!(tiers.contains(&BlurTier::Small), "expected Small tier in {tiers:?}");
            assert!(tiers.contains(&BlurTier::Direct), "expected Direct tier in {tiers:?}");
            assert!(tiers.contains(&BlurTier::Reduced), "expected Reduced tier in {tiers:?}");
        }
        if let Some(ref px) = base_px {
            let c0 = px_at(px, vp.0, 48, 48);
            let c1 = px_at(px, vp.0, 176, 48);
            let c2 = px_at(px, vp.0, 304, 48);
            assert!(c0[3] > 200 && c0[0] > 180, "Small baseline pixel: {c0:?}");
            assert!(c1[3] > 200 && c1[1] > 180, "Direct baseline pixel: {c1:?}");
            assert!(c2[3] > 200 && c2[2] > 180, "Reduced baseline pixel: {c2:?}");
        }

        // Add an unblurred sibling layer so the plan rebuilds with `PageCaptureMode::Skip`.
        let s2 = build(true);
        let _skip_px = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 2, &s2);
        {
            let p = &r.layers_fx().blur_atlas.active_pages()[0];
            assert_eq!(p.capture_mode, PageCaptureMode::Skip);
            assert!(p.capture_cmds.is_empty());
            assert!(!p.capture_cmds_full);
        }

        // `trim_unused` invalidates descriptor confirmations; Gate A must reject and re-plan Full.
        r.trim_unused(&mut resident, &images);
        let staging = r.uploads.staging(&ctx.device, &ctx.queue);
        assert!(!r.can_keep_unchanged_layers(s2.len(), vp, &staging));
        let prep_before = r.layers_fx().prepares;
        let after_trim_px = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 3, &s2);
        assert_eq!(r.layers_fx().prepares, prep_before + 1);
        assert!(r.layers_fx().blur_atlas.active_pages()[0].capture_cmds_full);
        if let (Some(base), Some(after)) = (&base_px, &after_trim_px) {
            for (x, y, name) in [(48, 48, "Small"), (176, 48, "Direct"), (304, 48, "Reduced")] {
                assert_eq!(px_at(after, vp.0, x, y), px_at(base, vp.0, x, y), "{name} after trim_unused");
            }
        }

        // Re-enter `Skip` and exercise `give_back(false)`.
        let _skip2_px = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 4, &s1);
        {
            let p = &r.layers_fx().blur_atlas.active_pages()[0];
            assert_eq!(p.capture_mode, PageCaptureMode::Skip);
            assert!(!p.capture_cmds_full);
        }
        let _reclaimed = r.give_back(false, &mut resident, &images);
        let prep_before_gb = r.layers_fx().prepares;
        let after_gb_px = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 5, &s1);
        assert_eq!(r.layers_fx().prepares, prep_before_gb + 1);
        if let (Some(base), Some(after)) = (&base_px, &after_gb_px) {
            for (x, y, name) in [(48, 48, "Small"), (176, 48, "Direct"), (304, 48, "Reduced")] {
                assert_eq!(px_at(after, vp.0, x, y), px_at(base, vp.0, x, y), "{name} after give_back(false)");
            }
        }
    }

    // Part 2: 2-tile `Incremental` page surviving `trim_unused`.
    {
        let vp = (256u32, 128u32);
        let target = Offscreen::new(&ctx.device, vp.0, vp.1);
        let mut r = new_renderer(&ctx.device);
        let mut atlas = rune_text::Atlas::new();
        r.set_presence_blur_cohort(&[
            BlurCohortSlot { node_id: 1, rect: [0, 0, 128, 128], needs_direct_scratch: true },
            BlurCohortSlot { node_id: 2, rect: [128, 0, 128, 128], needs_direct_scratch: true },
        ]);
        let mut s1 = Vec::new();
        push_blurred(&mut s1, [24.0, 24.0, 48.0, 48.0], 2.0, [1.0, 0.1, 0.1, 1.0]);
        let _f1 = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 1, &s1);
        assert_blur_atlas_active(&r, "Incremental tile 0 baseline");
        assert!(r.layers_fx().blur_atlas.active_pages()[0].capture_cmds_full);

        let mut s2 = s1.clone();
        push_blurred(&mut s2, [152.0, 24.0, 48.0, 48.0], 2.0, [0.1, 1.0, 0.2, 1.0]);
        let base_inc = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 2, &s2);
        {
            let p = &r.layers_fx().blur_atlas.active_pages()[0];
            assert_eq!(p.capture_mode, PageCaptureMode::Incremental);
            assert!(!p.capture_cmds_full);
        }
        if let Some(ref px) = base_inc {
            let c0 = px_at(px, vp.0, 48, 48);
            let c1 = px_at(px, vp.0, 176, 48);
            assert!(c0[3] > 200 && c0[0] > 180, "Incremental tile 0 baseline: {c0:?}");
            assert!(c1[3] > 200 && c1[1] > 180, "Incremental tile 1 baseline: {c1:?}");
        }

        r.trim_unused(&mut resident, &images);
        let prep_before = r.layers_fx().prepares;
        let after_inc = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 3, &s2);
        assert_eq!(r.layers_fx().prepares, prep_before + 1);
        assert!(r.layers_fx().blur_atlas.active_pages()[0].capture_cmds_full);
        if let (Some(base), Some(after)) = (&base_inc, &after_inc) {
            assert_eq!(px_at(after, vp.0, 48, 48), px_at(base, vp.0, 48, 48), "tile 0 after incremental trim");
            assert_eq!(px_at(after, vp.0, 176, 48), px_at(base, vp.0, 176, 48), "tile 1 after incremental trim");
        }
    }
}

#[test]
fn gate_b_disjoint_loop_replans_once_after_trim_and_recovers_pixels() {
    let Some(ctx) = test_ctx("gate_b_loop") else { return };
    let vp = (320u32, 128u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let target = Offscreen::new(&ctx.device, vp.0, vp.1);
    let mut r = new_renderer(&ctx.device);
    let mut atlas = rune_text::Atlas::new();
    let images = rune_image::pixels::ImageAtlas::default();
    let mut resident = rune_core::HashMap::default();
    r.set_presence_blur_cohort(&[
        BlurCohortSlot { node_id: 1, rect: [0, 0, 128, 128], needs_direct_scratch: true },
    ]);

    let build = |extra_layer: bool| {
        let mut out = Vec::new();
        push_blurred(&mut out, [24.0, 24.0, 48.0, 48.0], 2.0, [1.0, 0.1, 0.1, 1.0]);
        if extra_layer {
            out.push(Instance::begin_layer([140.0, 100.0, 8.0, 8.0], NO_CLIP, LayerSpec::default()));
            out.push(rect_inst([140.0, 100.0, 8.0, 8.0], [0.2, 0.2, 0.2, 1.0]));
            out.push(Instance::end_layer());
        }
        for _ in 0..20 {
            out.push(rect_inst([160.0, 100.0, 4.0, 4.0], [0.25, 0.25, 0.25, 1.0]));
        }
        let indicator_idx = out.len() as u32;
        out.push(rect_inst([260.0, 80.0, 20.0, 20.0], [0.1, 0.8, 0.2, 1.0]));
        (out, indicator_idx)
    };

    // Frame 1: Full capture without extra layer.
    let (s_init, _) = build(false);
    let _f1 = run_ui_frame(&ctx, &mut r, &mut atlas, &target, vp, clear, 10, &s_init);
    assert_blur_atlas_active(&r, "Gate B initial frame");

    // Frame 2 + retained-damage priming with extra layer -> `Skip` with `capture_cmds_full == false`.
    let (mut scene, indicator_idx) = build(true);
    let mut base_px = None;
    for _ in 0..2 {
        r.next_instances(1, None, &scene);
        r.prepare_ui(&ctx.device, &ctx.queue, &mut atlas, &scene, vp);
        r.arm_damage_culled(
            &ctx.device,
            &ctx.queue,
            &scene,
            &[[258, 78, 24, 24]],
            clear,
            vp,
            OFFSCREEN_FORMAT,
            false,
        );
        let mut enc = ctx.device.create_command_encoder(&Default::default());
        assert!(r.draw_armed(&mut enc, &target.view));
        assert_eq!(r.damage_drawn(), Ok(KeptDraw::Whole));
        if ctx.can_readback {
            target.copy(&mut enc);
        }
        let _sub = r.submit(&ctx.queue, enc);
        rune_gpu::health::poll(&ctx.device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
        if ctx.can_readback {
            base_px = Some(target.read(&ctx.device));
        }
    }
    {
        let p = &r.layers_fx().blur_atlas.active_pages()[0];
        assert_eq!(p.capture_mode, PageCaptureMode::Skip);
        assert!(!p.capture_cmds_full);
    }
    if let Some(ref px) = base_px {
        let c = px_at(px, vp.0, 48, 48);
        assert!(c[0] > 180 && c[3] == 255, "expected red blurred center before trim, got {c:?}");
    }

    // Trim invalidates projections; 5 consecutive disjoint `arm_loop` frames must re-plan once.
    r.trim_unused(&mut resident, &images);
    let prepares_before = r.layers_fx().prepares;
    let captures_before = r.layers_fx().blur_atlas.capture_passes_encoded.load(Ordering::Relaxed);
    for k in 0..5u32 {
        scene[indicator_idx as usize].fill = [0.1 * (k as f32 + 1.0), 0.85, 0.2, 1.0];
        let armed = r.arm_loop(
            &ctx.device,
            &ctx.queue,
            1,
            &scene,
            &[indicator_idx],
            clear,
            vp,
            OFFSCREEN_FORMAT,
            true,
        );
        assert!(armed.is_ok(), "frame {k}: arm_loop failed: {armed:?}");
        assert!(r.cycle_leaves_layers(), "frame {k}: expected cycle_leaves_layers");
        r.next_instances(1, Some(vec![indicator_idx]), &scene);
        r.prepare_ui(&ctx.device, &ctx.queue, &mut atlas, &scene, vp);
        let mut enc = ctx.device.create_command_encoder(&Default::default());
        assert!(r.draw_armed(&mut enc, &target.view));
        let drawn = r.damage_drawn();
        assert!(
            matches!(drawn, Ok(KeptDraw::Partial | KeptDraw::PartialWholePresent)),
            "frame {k}: unexpected damage_drawn {drawn:?}",
        );
        let _sub = r.submit(&ctx.queue, enc);
        rune_gpu::health::poll(&ctx.device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
        let fx = r.layers_fx();
        assert_eq!(
            fx.prepares,
            prepares_before + 1,
            "frame {k}: expected exactly one re-plan after trim_unused",
        );
        assert_eq!(
            fx.blur_atlas.capture_passes_encoded.load(Ordering::Relaxed),
            captures_before,
            "frame {k}: disjoint loop frame must not encode a blur-atlas capture pass",
        );
        let page = &fx.blur_atlas.active_pages()[0];
        assert!(page.capture_cmds_full, "frame {k}: expected complete capture_cmds");
        assert!(
            !page.encode_sync.is_confirmed(),
            "frame {k}: encode_sync must remain unconfirmed across disjoint loop frames",
        );
    }

    // Whole-frame draw replays the armed `Full` capture directly and keeps the blur intact.
    let recovered_px = draw_and_read(&ctx, &mut r, &target, clear);
    assert_eq!(
        r.layers_fx().blur_atlas.capture_passes_encoded.load(Ordering::Relaxed),
        captures_before + 1,
        "recovery draw must encode exactly one blur-atlas capture pass",
    );
    if let (Some(base), Some(rec)) = (&base_px, &recovered_px) {
        assert_eq!(px_at(rec, vp.0, 48, 48), px_at(base, vp.0, 48, 48), "blur vanished on recovery");
    }

    // Next unchanged frame resumes `can_keep_unchanged_layers` with zero capture/blur passes.
    let staging = r.uploads.staging(&ctx.device, &ctx.queue);
    assert!(r.can_keep_unchanged_layers(scene.len(), vp, &staging));
    r.next_instances(1, None, &scene);
    r.prepare_ui(&ctx.device, &ctx.queue, &mut atlas, &scene, vp);
    assert_eq!(r.layers_fx().prepares, prepares_before + 1);
    assert_eq!(r.layer_stats().extra_passes, 0);
    let p = &r.layers_fx().blur_atlas.active_pages()[0];
    assert_eq!(p.capture_mode, PageCaptureMode::Skip);
    assert!(p.skip_blur);
}

#[test]
fn tile_slot_unconfirmed_rejects_can_keep_blur_atlas_layer() {
    let Some(g) = test_ctx("tile_slot_confirm") else { return };
    let vp = (256u32, 128u32);
    let target = Offscreen::new(&g.device, vp.0, vp.1);
    let mut r = new_renderer(&g.device);
    let mut atlas = rune_text::Atlas::new();
    let mut scene = Vec::new();
    push_blurred(&mut scene, [24.0, 24.0, 48.0, 48.0], 2.0, [0.9, 0.3, 0.2, 1.0]);
    let _f1 = run_ui_frame(&g, &mut r, &mut atlas, &target, vp, [0.0, 0.0, 0.0, 1.0], 1, &scene);
    assert_blur_atlas_active(&r, "tile-slot confirmation baseline");

    // Attach a confirmed `TileCaptureSlot` to tile 0 alongside the confirmed page capture slot.
    let ts = r.make_tile_capture_slot(&g.device);
    let ts_slot = ts.slab_slot.index();
    let staging = r.uploads.staging(&g.device, &g.queue);
    let dctx = r.descriptor_ctx(&staging);
    let (cap_slot, page_idx) = {
        let core = &mut r.layers;
        let fx = core.fx.layers_mut().expect("fx layers");
        let (pidx, _) = fx.blur_atlas.lookup(0).expect("blur layer lookup");
        let page = &mut fx.blur_atlas.pages[pidx];
        let [w, h] = page.active_size;
        let cap = page.capture.slab_slot.index();
        page.tile_slots.resize_with(1, || None);
        page.tile_slots[0] = Some(ts);
        fx.slabs.write_projection_cached(ts_slot, [0.0, 0.0, w as f32, h as f32], dctx, &mut core.descriptor_commit);
        fx.slabs.flush_cached(&staging, dctx, &mut core.descriptor_commit);
        (cap, pidx)
    };
    let mut enc = g.device.create_command_encoder(&Default::default());
    r.flush_uploads(&mut enc);
    let _sub = r.submit(&g.queue, enc);
    rune_gpu::health::poll(&g.device, rune_gpu::PollType::wait_indefinitely()).expect("poll");

    let dctx = r.descriptor_ctx(&staging);
    assert!(r.layers_fx().slabs.projection_is_confirmed(cap_slot, dctx));
    assert!(r.layers_fx().slabs.projection_is_confirmed(ts_slot, dctx));
    let mut checked = 0u64;
    assert!(r.can_keep_blur_atlas_layer(0, dctx, false, &mut checked));
    assert_eq!(checked, 1u64 << page_idx);
    assert!(r.can_keep_unchanged_layers(scene.len(), vp, &staging));

    // Invalidate only the tile-slot projection; Gate A must reject while `capture` stays confirmed.
    r.layers_fx_mut().slabs.invalidate_slot(ts_slot);
    assert!(r.layers_fx().slabs.projection_is_confirmed(cap_slot, dctx));
    assert!(!r.layers_fx().slabs.projection_is_confirmed(ts_slot, dctx));
    let mut fresh_checked = 0u64;
    assert!(!r.can_keep_blur_atlas_layer(0, dctx, false, &mut fresh_checked));
    assert!(!r.can_keep_unchanged_layers(scene.len(), vp, &staging));
}

#[test]
fn sync_kept_layer_reuse_leaves_unconfirmed_incomplete_page_skipped() {
    let Some(g) = test_ctx("sync_defense_in_depth") else { return };
    let vp = (256u32, 128u32);
    let clear = [0.0, 0.0, 0.0, 0.0];
    let target = Offscreen::new(&g.device, vp.0, vp.1);
    let mut r = new_renderer(&g.device);
    let mut atlas = rune_text::Atlas::new();
    let images = rune_image::pixels::ImageAtlas::default();
    let mut resident = rune_core::HashMap::default();
    r.set_presence_blur_cohort(&[
        BlurCohortSlot { node_id: 1, rect: [0, 0, 128, 128], needs_direct_scratch: true },
    ]);

    let mut s1 = Vec::new();
    push_blurred(&mut s1, [24.0, 24.0, 48.0, 48.0], 2.0, [0.95, 0.2, 0.2, 1.0]);
    let base_px = run_ui_frame(&g, &mut r, &mut atlas, &target, vp, clear, 1, &s1);
    assert_blur_atlas_active(&r, "sync_kept_layer_reuse defense-in-depth baseline");

    let mut s2 = s1.clone();
    s2.push(Instance::begin_layer([180.0, 80.0, 16.0, 16.0], NO_CLIP, LayerSpec::default()));
    s2.push(rect_inst([180.0, 80.0, 16.0, 16.0], [0.4, 0.4, 0.4, 1.0]));
    s2.push(Instance::end_layer());
    let _f2 = run_ui_frame(&g, &mut r, &mut atlas, &target, vp, clear, 2, &s2);
    assert!(!r.layers_fx().blur_atlas.active_pages()[0].capture_cmds_full);

    r.trim_unused(&mut resident, &images);
    let staging = r.uploads.staging(&g.device, &g.queue);
    r.sync_kept_layer_reuse(&s2, &staging);
    {
        let p = &r.layers_fx().blur_atlas.active_pages()[0];
        assert!(!p.capture_valid);
        assert!(!p.capture_cmds_full);
        assert_eq!(p.capture_mode, PageCaptureMode::Skip);
        assert_ne!(p.capture_mode, PageCaptureMode::Full);
        assert!(p.skip_blur);
    }

    // Same-frame encode must not clear the existing page texture to transparent.
    let same_frame_px = draw_and_read(&g, &mut r, &target, clear);
    if let (Some(base), Some(same)) = (&base_px, &same_frame_px) {
        assert_eq!(px_at(same, vp.0, 48, 48), px_at(base, vp.0, 48, 48));
    }

    // Next frame re-plans `Full` because `capture_valid` is now `false`.
    let prep_before = r.layers_fx().prepares;
    let _f3 = run_ui_frame(&g, &mut r, &mut atlas, &target, vp, clear, 3, &s2);
    assert_eq!(r.layers_fx().prepares, prep_before + 1);
    let p = &r.layers_fx().blur_atlas.active_pages()[0];
    assert!(p.capture_valid && p.capture_cmds_full);
}
