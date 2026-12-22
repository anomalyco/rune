use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::frame::stage::{FrameStage, StageBoundary, StageGuard, new_host_observability};
use crate::render::{Gpu, OFFSCREEN_FORMAT};
use crate::{App, AppSpec, Env, Runtime, el, text};

#[test]
fn draw_default_ui_brackets_prepare_ui_under_upload_stage() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("paint-upload-stage-test"),
        size: rune_gpu::Extent3d { width: 64, height: 32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut rt = Runtime::new(
        (),
        |_, _| el().child(text("upload stage")),
        (64.0, 32.0),
        Env::default(),
    );
    rt.frame(0.0);

    let events = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
    let sink = events.clone();
    let mut app = App::new(AppSpec::new("paint-stage", (64.0, 32.0), || (), |_, _| el()))
        .on_frame_stage(move |e| sink.borrow_mut().push((e.stage(), e.boundary())));
    let obs = new_host_observability(app.observability.take(), Some("main"));

    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let _scope = obs.scope_stages(Some(1));
        let _redraw = StageGuard::enter(FrameStage::Redraw);
        let _encode = StageGuard::enter(FrameStage::Encode);
        draw_default_ui(
            &mut renderer,
            &gpu.device,
            &gpu.queue,
            &mut encoder,
            &view,
            rt.core_mut(),
            (64, 32),
            [0.0; 4],
        );
    }
    renderer.submit(&gpu.queue, encoder);

    let recorded = events.borrow();
    let mut stack = Vec::new();
    let mut upload_inside_encode = 0usize;
    for &(stage, boundary) in recorded.iter() {
        match boundary {
            StageBoundary::Begin => {
                if stage == FrameStage::Upload && stack.last() == Some(&FrameStage::Encode) {
                    upload_inside_encode += 1;
                }
                if stage == FrameStage::GlyphAtlas {
                    assert_eq!(
                        stack.last(),
                        Some(&FrameStage::Upload),
                        "GlyphAtlas inside prepare_ui must nest under Upload, not Encode: {recorded:?}",
                    );
                }
                stack.push(stage);
            }
            StageBoundary::End => {
                assert_eq!(stack.pop(), Some(stage), "unbalanced stage close: {recorded:?}");
            }
        }
    }
    assert!(stack.is_empty(), "unclosed stages: {stack:?}");
    assert_eq!(upload_inside_encode, 1, "draw_default_ui must bracket prepare_ui in Upload: {recorded:?}");
}

fn test_target(device: &rune_gpu::Device, size: (u32, u32)) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("paint-handover-test"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    (target, view)
}

fn quad_has_ink(atlas: &crate::text::Atlas, q: &crate::text::GlyphQuad) -> bool {
    let w = q.rect[2].round() as u32;
    let h = q.rect[3].round() as u32;
    if w == 0 || h == 0 {
        return true;
    }
    let texel_w = if q.lcd { w * 3 } else { w };
    let [ux, uy] = q.atlas_uv();
    let data = atlas
        .page_data(q.atlas_page())
        .expect("CPU atlas page must stay retained during handover");
    let stride = crate::text::ATLAS_SIZE as usize;
    (0..h).any(|row| {
        let start = (uy as u32 + row) as usize * stride + ux as usize;
        data[start..start + texel_w as usize].iter().any(|&b| b > 0)
    })
}

#[test]
fn handover_compositor_draw_ui_retains_cpu_outlines_and_releases_after_commit() {
    use crate::FontSmoothing;
    use crate::render::cpu_boot;
    use crate::text::{AtlasBacking, OutlineBacking, outline::Support};

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let size = (400, 120);
    let (_target, view) = test_target(&gpu.device, size);
    let mut rt = Runtime::new(
        (),
        |_, _| el().child(text("General Worktree Tab position Default worktree")),
        (320.0, 96.0),
        Env::new(true, 1.25),
    );
    rt.core_mut().text.set_respect_user_font_smoothing(false);
    rt.core_mut().text.set_font_smoothing(FontSmoothing::WindfoilChromium);
    cpu_boot::attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);
    let rep0 = cpu_boot::fill_masks(&mut rt.core_mut().text.atlas, 1);
    assert!(rep0.masks > 0);
    assert!(rt.core().text.atlas.outlines.has_records());
    assert!(rt.core().text.atlas.outlines.has_full_cpu_texels());

    // Entering handover keeps Support::MasksOnly across attach_text and retains full CPU
    // outlines & atlas pages across BOTH Frame::draw_ui() and Frame::prepare_ui().
    renderer.set_retain_cpu_for_handover(true);
    renderer.attach_text(&mut rt.core_mut().text.atlas);
    assert_eq!(rt.core().text.atlas.outlines.support(), Support::MasksOnly);

    for use_draw_ui in [true, false] {
        let mut guard = renderer.retain_cpu_for_handover_guard();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut frame = Frame {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut encoder,
                target: &view,
                format: OFFSCREEN_FORMAT,
                size,
                dt: 0.0,
                update_ms: 0.0,
                rt: &mut rt,
                ui: &mut guard,
            };
            if use_draw_ui {
                frame.draw_ui();
            } else {
                frame.prepare_ui();
                frame.ui.draw(frame.encoder, frame.target, [0.0; 4]);
            }
        }
        guard.submit(&gpu.queue, encoder);
        assert!(rt.core().text.atlas.outlines.has_full_cpu_texels());
        assert_eq!(rt.core().text.atlas.outlines.backing(), OutlineBacking::Cpu);
        assert_eq!(rt.core().text.atlas.outlines.support(), Support::MasksOnly);
        assert_eq!(rt.core().text.atlas.backing(), AtlasBacking::Cpu);
    }

    // After handover commits, attach_text promotes Support::Drawn and the first GPU frame
    // releases CPU atlas pages and drops CPU outline texels to 0 B on non-Apple backends.
    renderer.set_retain_cpu_for_handover(false);
    renderer.attach_text(&mut rt.core_mut().text.atlas);
    assert_eq!(rt.core().text.atlas.outlines.support(), Support::Drawn);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut frame = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &view,
            format: OFFSCREEN_FORMAT,
            size,
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut renderer,
        };
        frame.draw_ui();
    }
    renderer.submit(&gpu.queue, encoder);
    assert_eq!(rt.core().text.atlas.outlines.support(), Support::Drawn);
    assert_eq!(rt.core().text.atlas.backing(), AtlasBacking::Gpu);
    let retains_cpu_outlines =
        renderer.core.uses_cpu_atlas_fills() || !renderer.core.allows_atlas_t2t_copy();
    if !cfg!(target_vendor = "apple") && !retains_cpu_outlines {
        assert_eq!(rt.core().text.atlas.outlines.backing(), OutlineBacking::Gpu);
        assert_eq!(rt.core().text.atlas.outlines.cpu_texel_bytes(), 0);
    } else if retains_cpu_outlines {
        assert_eq!(rt.core().text.atlas.outlines.backing(), OutlineBacking::Cpu);
    }
}

#[test]
fn handover_compositor_125_scale_new_subpx_bins_have_zero_dropped_letters() {
    use crate::FontSmoothing;
    use crate::render::cpu_boot;
    use crate::text::outline::Support;
    use crate::tok::TextStyle;

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let size = (480, 120);
    let (_target, view) = test_target(&gpu.device, size);
    let mut rt = Runtime::new(
        (),
        |_, _| el().child(text("General Worktree Tab position Default worktree")),
        (384.0, 96.0),
        Env::new(true, 1.25),
    );
    rt.core_mut().text.set_respect_user_font_smoothing(false);
    rt.core_mut().text.set_font_smoothing(FontSmoothing::WindfoilChromium);
    cpu_boot::attach_text(&mut rt.core_mut().text.atlas);

    // Frame 0 on CPU populates outline records for 'e', 'r', 'a', 't', etc. at 1.25x scale.
    let labels = ["General", "Worktree", "Tab position", "Default worktree"];
    let style = TextStyle::new(14.0, 400.0);
    rt.frame(0.0);
    {
        let ts = &mut rt.core_mut().text;
        let mut f0_quads = Vec::new();
        for (li, label) in labels.iter().enumerate() {
            let layout = ts.layout_rich(label, &[], style, 1.25, None);
            ts.glyphs_for_layout(&layout, 1.25, [0.0, 12.0 + li as f32 * 22.0], true, &mut f0_quads);
        }
        assert!(!f0_quads.is_empty());
    }
    assert!(cpu_boot::fill_masks(&mut rt.core_mut().text.atlas, 1).masks > 0);

    // Handover frame drawn through Compositor Frame::draw_ui() with retain_cpu guard.
    renderer.set_retain_cpu_for_handover(true);
    renderer.attach_text(&mut rt.core_mut().text.atlas);
    {
        let mut guard = renderer.retain_cpu_for_handover_guard();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut frame = Frame {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut encoder,
                target: &view,
                format: OFFSCREEN_FORMAT,
                size,
                dt: 0.0,
                update_ms: 0.0,
                rt: &mut rt,
                ui: &mut guard,
            };
            frame.draw_ui();
        }
        guard.submit(&gpu.queue, encoder);
    }
    assert!(rt.core().text.atlas.outlines.has_full_cpu_texels());
    assert_eq!(rt.core().text.atlas.outlines.support(), Support::MasksOnly);

    // Subsequent paused-handover CPU redraw lays out the same Frame-0 letters at new
    // fractional x positions (new subpx bins) reusing Frame-0 outline records at 1.25x scale.
    let mut all_quads = Vec::new();
    {
        let ts = &mut rt.core_mut().text;
        ts.begin_frame();
        for (li, label) in labels.iter().enumerate() {
            let layout = ts.layout_rich(label, &[], style, 1.25, None);
            for phase in 1..8u32 {
                let x = phase as f32 * 0.2;
                ts.glyphs_for_layout(&layout, 1.25, [x, 12.0 + li as f32 * 22.0], true, &mut all_quads);
            }
        }
    }
    assert!(!all_quads.is_empty());
    assert!(
        rt.core().text.atlas.has_pending_fills(),
        "new subpx bins at 1.25x scale must queue fresh CPU fills reusing Frame-0 outlines",
    );
    let rep = cpu_boot::fill_masks(&mut rt.core_mut().text.atlas, 1);
    assert!(rep.masks > 0);
    assert!(!rt.core().text.atlas.has_pending_fills());

    let dropped = all_quads
        .iter()
        .filter(|q| !quad_has_ink(&rt.core().text.atlas, q))
        .count();
    assert_eq!(dropped, 0, "every new subpx glyph bin during paused handover must have ink");
}

fn cached_box_view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
    el().size(64.0, 64.0).child(
        el().key("cached-box")
            .size(64.0, 64.0)
            .cache()
            .fill(crate::Color {
                r: 1.0,
                g: 0.25,
                b: 0.25,
                a: 1.0,
            }),
    )
}

fn cached_prefix_retained_view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
    use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};

    let rows = (0..20).map(|i| {
        el().key(format!("row-{i}"))
            .size(200.0, 36.0)
            .fill(crate::Color {
                r: 0.25,
                g: 0.5,
                b: 0.8,
                a: 1.0,
            })
    });
    let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 800.0),
        0.0,
    ));
    el().w_full()
        .h_full()
        .fill(crate::Color {
            r: 0.08,
            g: 0.1,
            b: 0.14,
            a: 1.0,
        })
        .child(
            el().key("cached-prefix")
                .absolute(0.0, 0.0)
                .size(120.0, 24.0)
                .fill(crate::Color {
                    r: 0.2,
                    g: 0.3,
                    b: 0.4,
                    a: 1.0,
                })
                .cache(),
        )
        .child(
            crate::col()
                .key("scroller")
                .absolute(20.0, 40.0)
                .size(200.0, 160.0)
                .scroll(crate::ScrollSpec::default())
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
}

fn prepare_and_draw_frame(
    gpu: &Gpu,
    renderer: &mut Renderer,
    view: &rune_gpu::TextureView,
    rt: &mut Runtime<()>,
    size: (u32, u32),
    use_paint_frame: bool,
    use_lists: bool,
) {
    let instances = use_lists.then(|| rt.core().instances().to_vec());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut frame = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: view,
            format: OFFSCREEN_FORMAT,
            size,
            dt: 0.0,
            update_ms: 0.0,
            rt,
            ui: renderer,
        };
        match (use_paint_frame, instances.as_deref()) {
            (true, Some(insts)) => {
                let mut pf = frame.paint_frame();
                let ranges = pf.prepare_ui_lists(&[insts]);
                assert_eq!(ranges.len(), 1);
                pf.ui.draw(pf.encoder, pf.target, [0.0; 4]);
            }
            (true, None) => {
                let mut pf = frame.paint_frame();
                pf.prepare_ui();
                pf.ui.draw(pf.encoder, pf.target, [0.0; 4]);
            }
            (false, Some(insts)) => {
                let ranges = frame.prepare_ui_lists(&[insts]);
                assert_eq!(ranges.len(), 1);
                frame.ui.draw(frame.encoder, frame.target, [0.0; 4]);
            }
            (false, None) => {
                frame.prepare_ui();
                frame.ui.draw(frame.encoder, frame.target, [0.0; 4]);
            }
        }
    }
    renderer.submit(&gpu.queue, encoder);
}

fn assert_prepare_invalidates_on_resident_cache_eviction(
    gpu: &Gpu,
    use_paint_frame: bool,
    use_lists: bool,
) {
    let size = (64, 64);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (_target, view) = test_target(&gpu.device, size);
    let mut rt = Runtime::new((), cached_box_view, (64.0, 64.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Frame 1 populates `resident_caches` without triggering a false invalidation.
    prepare_and_draw_frame(gpu, &mut renderer, &view, &mut rt, size, use_paint_frame, use_lists);
    let caches_before = rt.core().text.atlas.resident_caches.len();
    assert!(
        caches_before >= 1,
        "cached box must populate resident_caches (paint_frame={use_paint_frame}, lists={use_lists})",
    );
    assert!(!rt.core().needs_commit());

    // Re-preparing without eviction keeps `needs_commit` false and `paint_count` steady.
    let paint_steady = rt.core().paint_count();
    renderer.uploads.forget_instances();
    prepare_and_draw_frame(gpu, &mut renderer, &view, &mut rt, size, use_paint_frame, use_lists);
    assert_eq!(rt.core().text.atlas.resident_caches.len(), caches_before);
    assert!(!rt.core().needs_commit());
    assert_eq!(rt.core().paint_count(), paint_steady);

    // Dropping the cache budget to 0 evicts `resident_caches` without changing glyph atlas state.
    let clock_before = rt.core().text.atlas.clock();
    let outlines_before = rt.core().text.atlas.outlines.generation();
    let resets_before = rt.core().text.atlas.resets();
    let paint_before = rt.core().paint_count();
    renderer.set_cache_budget(0);
    renderer.uploads.forget_instances();
    prepare_and_draw_frame(gpu, &mut renderer, &view, &mut rt, size, use_paint_frame, use_lists);

    assert!(
        rt.core().text.atlas.resident_caches.len() < caches_before,
        "zero cache budget must evict resident_caches (paint_frame={use_paint_frame}, lists={use_lists})",
    );
    assert_eq!(rt.core().text.atlas.clock(), clock_before);
    assert_eq!(rt.core().text.atlas.outlines.generation(), outlines_before);
    assert_eq!(rt.core().text.atlas.resets(), resets_before);
    assert!(
        rt.core().needs_commit(),
        "resident_caches eviction must mark runtime dirty (paint_frame={use_paint_frame}, lists={use_lists})",
    );
    assert!(
        rt.core().paint_count() > paint_before,
        "resident_caches eviction must call invalidate_rendered_text (paint_frame={use_paint_frame}, lists={use_lists})",
    );
}

#[test]
fn frame_prepare_ui_and_prepare_ui_lists_invalidate_rendered_text_on_resident_cache_eviction() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    assert_prepare_invalidates_on_resident_cache_eviction(&gpu, false, false);
    assert_prepare_invalidates_on_resident_cache_eviction(&gpu, false, true);
}

#[test]
fn paint_frame_prepare_ui_and_lists_invalidate_rendered_text_on_cache_eviction_and_resets() {
    use crate::FontSmoothing;
    use crate::text::outline::{OutlineStore, WIDTH as OUTLINE_WIDTH};

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    assert_prepare_invalidates_on_resident_cache_eviction(&gpu, true, false);
    assert_prepare_invalidates_on_resident_cache_eviction(&gpu, true, true);

    // Verify isolated `resets` delta invalidates rendered text (and equal snapshot is a no-op)
    // on every backend, including Apple Silicon and software/noop adapters.
    let mut rt = Runtime::new((), |_, _| el(), (32.0, 32.0), Env::default());
    rt.frame(0.0);
    assert!(!rt.core().needs_commit());
    let paint0 = rt.core().paint_count();
    let exact = AtlasPrepareBefore::capture(rt.core());
    exact.invalidate_if_evicted(rt.core_mut());
    assert!(!rt.core().needs_commit());
    assert_eq!(rt.core().paint_count(), paint0);

    let mut stale_resets = AtlasPrepareBefore::capture(rt.core());
    stale_resets.resets = stale_resets.resets.wrapping_add(1);
    stale_resets.invalidate_if_evicted(rt.core_mut());
    assert!(rt.core().needs_commit());
    assert!(rt.core().paint_count() > paint0);

    // Verify end-to-end mid-prepare Windfoil `GpuMask` eviction bumps `resets` and calls
    // `invalidate_rendered_text` (advancing `paint_count`, not just `invalidate`) on both
    // `PaintFrame::prepare_ui` and `PaintFrame::prepare_ui_lists`.
    const SAMPLE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 \
                          The quick brown fox jumps over the lazy dog while glyphs settle cleanly.";
    for use_lists in [false, true] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        if cfg!(target_vendor = "apple")
            || renderer.core.uses_cpu_atlas_fills()
            || !renderer.core.allows_atlas_t2t_copy()
        {
            break;
        }
        let size = (480, 180);
        let (_target, view) = test_target(&gpu.device, size);
        let mut rt = Runtime::new(
            (),
            |_, _| el().size(480.0, 180.0).child(text(SAMPLE)),
            (480.0, 180.0),
            Env::default(),
        );
        rt.core_mut().text.set_respect_user_font_smoothing(false);
        rt.core_mut().text.set_font_smoothing(FontSmoothing::WindfoilChromium);
        rt.core_mut().text.atlas.outlines =
            OutlineStore::from_texels(vec![[0; 4]; (OUTLINE_WIDTH * 5) as usize]);
        renderer.attach_text(&mut rt.core_mut().text.atlas);

        rt.frame(0.0);
        prepare_and_draw_frame(&gpu, &mut renderer, &view, &mut rt, size, true, use_lists);
        assert!(!rt.core().needs_commit());

        let _ = rt.core_mut().text.rest();
        assert!(
            rt.core().text.atlas.has_gpu_masks_on_page(0),
            "expected settled Windfoil glyphs on page 0 to promote to GpuMask (lists={use_lists})",
        );

        let resets_before = rt.core().text.atlas.resets();
        let paint_before = rt.core().paint_count();
        let used_rows = rt.core().text.atlas.page_rows(0).max(1);
        rt.core_mut().text.atlas.ensure_page_rows(0, used_rows);
        rt.core_mut().text.atlas.resend_page(0);

        prepare_and_draw_frame(&gpu, &mut renderer, &view, &mut rt, size, true, use_lists);
        assert!(
            rt.core().text.atlas.resets() > resets_before,
            "mid-prepare GpuMask eviction must advance atlas.resets() (lists={use_lists})",
        );
        assert!(
            rt.core().needs_commit(),
            "PaintFrame prepare must mark runtime dirty on resets (lists={use_lists})",
        );
        assert!(
            rt.core().paint_count() > paint_before,
            "PaintFrame prepare must call invalidate_rendered_text (lists={use_lists})",
        );
    }
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn staged_pose_arm_and_draw_invalidates_rendered_text_on_resident_cache_eviction() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let size = (320, 240);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (_target, view) = test_target(&gpu.device, size);
    let mut rt = Runtime::new(
        (),
        cached_prefix_retained_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Frame 1 registers layer effects and populates `resident_caches` for the cached prefix bar.
    prepare_and_draw_frame(&gpu, &mut renderer, &view, &mut rt, size, false, false);
    let caches_before = rt.core().text.atlas.resident_caches.len();
    assert!(
        caches_before >= 1,
        "cached prefix layer must populate resident_caches before ArmAndDraw",
    );
    assert!(!rt.core().needs_commit());

    let clock_before = rt.core().text.atlas.clock();
    let outlines_before = rt.core().text.atlas.outlines.generation();
    let resets_before = rt.core().text.atlas.resets();
    let paint_before = rt.core().paint_count();
    renderer.set_cache_budget(0);
    renderer.uploads.forget_instances();

    let (a0, b0) = renderer.pose_epochs();
    let (plan, base_stream_rev) = {
        let bridge = rt
            .core()
            .paint
            .present
            .as_deref()
            .expect("retained scrollport must initialize PresentBridge");
        let frame = bridge
            .latest_frame()
            .expect("initial frame must publish PresentedFrame");
        let (_, plan) = bridge
            .plan_arm_single_layer(&frame, [size.0, size.1], a0, b0)
            .expect("disjoint cached prefix + retained scrollport must be armable");
        (plan, bridge.base_stream_rev())
    };
    renderer.stage_pose_op(&gpu.device, StagedPoseOp::ArmAndDraw { plan, base_stream_rev });

    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let consumed = try_consume_staged_pose_ui(
        &mut renderer,
        &gpu.device,
        &gpu.queue,
        &mut encoder,
        &view,
        rt.core_mut(),
        size,
        [0.0; 4],
    );
    renderer.submit(&gpu.queue, encoder);

    assert!(consumed, "ArmAndDraw must consume the staged pose op");
    assert!(
        rt.core().text.atlas.resident_caches.len() < caches_before,
        "zero cache budget must evict resident_caches during ArmAndDraw",
    );
    assert_eq!(rt.core().text.atlas.clock(), clock_before);
    assert_eq!(rt.core().text.atlas.outlines.generation(), outlines_before);
    assert_eq!(rt.core().text.atlas.resets(), resets_before);
    assert!(
        rt.core().needs_commit(),
        "ArmAndDraw resident_caches eviction must mark runtime dirty",
    );
    assert!(
        rt.core().paint_count() > paint_before,
        "ArmAndDraw resident_caches eviction must call invalidate_rendered_text",
    );
}
