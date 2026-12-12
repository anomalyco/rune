//! Full active layer-cache eviction (`wasm32` tab-hide `give_back(true)`), `release_hidden()`
//! outline/atlas shrink, and clean post-resume rebuild tests.

use super::*;
use crate::render::residency::OwnerResidency;
use crate::{Color, Cx, El, Env, Icon, Runtime, Spring, TextStyle, col, el, text};

const SAMPLE_GLYPHS: &str =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()-_=+[]{}|;:',.<>?/";

const BOX_ICON: Icon = Icon {
    name: "box",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

#[test]
fn give_back_evicting_active_clears_monolithic_and_tiled_caches_and_rebuilds_cleanly() {
    const W: u32 = 640;
    const H: u32 = 640;

    fn view(&(): &(), _: &mut Cx<()>) -> El {
        let tiled = el()
            .key("tiled-cache")
            .absolute(0.0, 0.0)
            .size(640.0, 6000.0)
            .motion(Spring::NONE)
            .opacity(0.75)
            .fill(Color {
                r: 0.15,
                g: 0.25,
                b: 0.45,
                a: 1.0,
            })
            .child(el().absolute(480.0, 480.0).size(80.0, 80.0).fill(Color {
                r: 0.9,
                g: 0.3,
                b: 0.1,
                a: 1.0,
            }))
            .cache();
        let mono = el()
            .key("mono-cache")
            .absolute(24.0, 24.0)
            .size(160.0, 96.0)
            .motion(Spring::NONE)
            .opacity(0.85)
            .fill(Color {
                r: 0.2,
                g: 0.7,
                b: 0.4,
                a: 1.0,
            })
            .child(el().absolute(12.0, 12.0).size(48.0, 48.0).fill(Color {
                r: 0.95,
                g: 0.85,
                b: 0.2,
                a: 1.0,
            }))
            .cache();
        el().size(W as f32, H as f32)
            .fill(Color {
                r: 0.08,
                g: 0.09,
                b: 0.12,
                a: 1.0,
            })
            .child(tiled)
            .child(mono)
    }

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out = Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.set_srgb_blend(true);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    let before_hide = out.read(&gpu.device);

    assert!(
        renderer.layers.targets.iter().any(Option::is_some),
        "monolithic El::cache target must be active before hide",
    );
    assert!(
        !renderer.layers.tiled.active.is_empty(),
        "tiled El::cache layer must be active before hide",
    );
    assert!(
        rt.core().text.atlas.resident_caches.len() >= 2,
        "both monolithic and tiled cache nodes must be tracked as resident",
    );
    assert!(renderer.layer_stats().targets >= 5);
    assert!(renderer.layer_stats().bytes > 0);
    assert_ne!(renderer.layers.slabs.buffer_bytes(), (0, 0));

    // Full active eviction (wasm32 tab hide path) drops every monolithic + tiled target,
    // removes their resident entries, clears plan_guard, and releases layer slabs.
    {
        let core = rt.core_mut();
        let _ = renderer
            .core
            .give_back_evicting_active(&mut core.text.atlas.resident_caches, &core.images);
        let resident = &core.text.atlas.resident_caches;
        core.text
            .atlas
            .resident_cache_tiles
            .retain(|node, _| resident.contains_key(node));
    }
    renderer.trim_uploads();

    assert!(
        rt.core().text.atlas.resident_caches.is_empty(),
        "full active eviction must clear resident_caches",
    );
    assert!(
        rt.core().text.atlas.resident_cache_tiles.is_empty(),
        "full active eviction must clear resident_cache_tiles",
    );
    assert!(renderer.layers.targets.is_empty());
    assert!(renderer.layers.retained.is_empty());
    assert!(renderer.layers.tiled.active.is_empty());
    assert!(renderer.layers.tiled.retained.is_empty());
    assert!(renderer.layers.tiled.by_layer.is_empty());
    assert!(renderer.layers.plan.is_empty());
    assert!(renderer.layers.plan_guard.is_none());
    assert!(!renderer.layers.has_any_targets());
    assert_eq!(renderer.layers.slabs.buffer_bytes(), (0, 0));

    let stats = renderer.layer_stats();
    assert_eq!(stats.targets, 0);
    assert_eq!(stats.bytes, 0);
    assert_eq!(stats.extra_passes, 0);

    let mut layers_res = OwnerResidency::default();
    let mut blur_res = OwnerResidency::default();
    renderer.collect_layer_and_blur_residency(&mut layers_res, &mut blur_res);
    assert_eq!(layers_res.allocated_bytes, 0);
    assert_eq!(layers_res.used_bytes, 0);
    assert_eq!(layers_res.pinned_bytes, 0);
    assert_eq!(layers_res.evictable_bytes, 0);
    assert_eq!(layers_res.allocations, 0);
    assert_eq!(blur_res.allocated_bytes, 0);
    assert_eq!(blur_res.allocations, 0);

    // Repeating eviction while empty must be idempotent with zero underflow.
    {
        let core = rt.core_mut();
        let _ = renderer
            .core
            .give_back_evicting_active(&mut core.text.atlas.resident_caches, &core.images);
    }
    assert_eq!(renderer.layer_stats().bytes, 0);

    // Next frame after resume cleanly rebuilds both monolithic and tiled caches with pixel parity.
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    assert!(renderer.layers.targets.iter().any(Option::is_some));
    assert!(!renderer.layers.tiled.active.is_empty());
    assert!(rt.core().text.atlas.resident_caches.len() >= 2);
    let after_resume = out.read(&gpu.device);
    for (i, (&before, &after)) in before_hide.iter().zip(&after_resume).enumerate() {
        assert!(
            before.abs_diff(after) <= 2,
            "post-eviction rebuild pixel mismatch at byte {i}: before={before} after={after}",
        );
    }
}

#[test]
fn release_hidden_then_gpu_give_back_shrinks_outlines_and_atlas_and_rebuilds_cleanly() {
    const W: u32 = 480;
    const H: u32 = 240;

    fn view(&(): &(), _: &mut Cx<()>) -> El {
        col()
            .size(W as f32, H as f32)
            .fill(Color {
                r: 0.08,
                g: 0.09,
                b: 0.12,
                a: 1.0,
            })
            .child(
                text(SAMPLE_GLYPHS)
                    .key("t16")
                    .font(TextStyle::new(16.0, 400.0))
                    .color(Color {
                        r: 0.95,
                        g: 0.95,
                        b: 0.98,
                        a: 1.0,
                    }),
            )
            .child(
                text(SAMPLE_GLYPHS)
                    .key("t24")
                    .font(TextStyle::new(24.0, 600.0))
                    .color(Color {
                        r: 0.8,
                        g: 0.9,
                        b: 1.0,
                        a: 1.0,
                    }),
            )
            .child(
                text(SAMPLE_GLYPHS)
                    .key("t32")
                    .font(TextStyle::new(32.0, 700.0))
                    .color(Color {
                        r: 1.0,
                        g: 0.85,
                        b: 0.4,
                        a: 1.0,
                    }),
            )
    }

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let fmt = wgpu::TextureFormat::Bgra8Unorm;
    let out = Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    renderer.attach_text(&mut rt.core_mut().text.atlas);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    let before_hide = out.read(&gpu.device);
    let resets_before = rt.core().text.atlas.resets();
    let outline_gen_before = rt.core().text.atlas.outlines.generation();
    let atlas_content_gen_before = renderer.layers.atlas_content_gen;

    // Exact web commit_hidden() sequence: rest + release_hidden before sync_outline_used_rows
    // and full GPU give_back + empty glyph atlas shrink.
    {
        let core = rt.core_mut();
        core.drop_images();
        core.rest();
        core.release_hidden();
        renderer
            .core
            .sync_outline_used_rows(core.text.atlas.outlines.rows());
        let _ = renderer
            .core
            .give_back_evicting_active(&mut core.text.atlas.resident_caches, &core.images);
        let _ = renderer.core.shrink_empty_glyph_atlas(&core.text.atlas);
        renderer.trim_uploads();
    }

    assert_eq!(rt.core().text.atlas.outlines.rows(), 0);
    assert!(rt.core().text.atlas.resets() > resets_before);
    assert!(rt.core().text.atlas.outlines.generation() > outline_gen_before);
    assert_eq!(rt.core().text.atlas.data.capacity(), 0);
    assert!(rt.core().text.atlas.pages.is_empty());
    assert!(rt.core().instances.is_empty());
    assert!(rt.core().commit.dirty);
    if let Some(outlines) = renderer.uber.outlines() {
        assert_eq!(
            outlines.height(),
            crate::render::outlines::MIN_ROWS,
            "GPU outline texture must shrink back to MIN_ROWS after release_hidden + give_back",
        );
    }
    assert_eq!(renderer.atlas.height(), ATLAS_START_ROWS);
    assert!(renderer.atlas_pages.is_empty());
    let atlas_content_gen_after_hide = renderer.layers.atlas_content_gen;

    // Resume matches VisibilityAction::Show -> rt.frame(dt) with no manual build_for_show().
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().instances.is_empty());
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    assert!(
        renderer.layers.atlas_content_gen > atlas_content_gen_before
            && renderer.layers.atlas_content_gen > atlas_content_gen_after_hide,
        "resumed GPU upload must advance atlas_content_gen",
    );
    assert_eq!(
        rt.core().text.atlas.backing(),
        crate::text::AtlasBacking::Gpu
    );
    if !cfg!(target_vendor = "apple")
        && !renderer.core.is_software_adapter()
        && rt.core().text.atlas.outlines.has_records()
    {
        assert_eq!(
            rt.core().text.atlas.outlines.backing(),
            crate::text::OutlineBacking::Gpu
        );
    }
    let after_resume = out.read(&gpu.device);
    for (i, (&before, &after)) in before_hide.iter().zip(&after_resume).enumerate() {
        assert!(
            before.abs_diff(after) <= 2,
            "post-release_hidden text mismatch at byte {i}: before={before} after={after}",
        );
    }

    // One more steady frame confirms resumed text/atlas handles remain valid.
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
}

#[test]
fn shrink_empty_glyph_atlas_reclaims_grown_page0_and_overflow_pages_and_reuploads_cleanly() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut text_sys = crate::text::TextSystem::default();

    // Two >1024 px icons grow page 0 past ATLAS_START_ROWS and allocate overflow page 1.
    text_sys.begin_frame();
    assert!(text_sys.icon_quad(&BOX_ICON, 1030, [0.0, 0.0]).is_some());
    assert!(text_sys.icon_quad(&BOX_ICON, 1031, [0.0, 0.0]).is_some());
    renderer.prepare(&gpu.device, &gpu.queue, &mut text_sys.atlas, &[], (64, 32));
    renderer.submit_uploads();
    assert!(renderer.atlas.height() > ATLAS_START_ROWS);
    assert_eq!(renderer.atlas_pages.len(), 1);
    let content_gen_before = renderer.layers.atlas_content_gen;

    // Non-empty atlas is left untouched.
    assert!(!renderer.core.shrink_empty_glyph_atlas(&text_sys.atlas));

    // Externally written GPU rows with no atlas reset must never be erased even when shelf rows
    // report 0 on page 0.
    let external_only = crate::text::TextSystem::default();
    let saved_resets = renderer.uploads.atlas_resets;
    renderer.uploads.atlas_resets = external_only.atlas.resets();
    renderer.uploads.atlas_external_rows = vec![310];
    assert!(
        !renderer.core.shrink_empty_glyph_atlas(&external_only.atlas),
        "live external atlas rows must block shrink when atlas_resets has not changed",
    );
    assert!(renderer.atlas.height() > ATLAS_START_ROWS);
    assert_eq!(renderer.atlas_pages.len(), 1);
    renderer.uploads.atlas_resets = saved_resets;

    // After release_hidden() bumps atlas.resets(), GPU page 0 shrinks to ATLAS_START_ROWS,
    // overflow pages drop, stale external rows clear, and uploads.atlas_resets stays behind so the
    // next prepare still triggers atlas_reset.
    text_sys.release_hidden();
    assert!(renderer.core.shrink_empty_glyph_atlas(&text_sys.atlas));
    assert!(renderer.uploads.atlas_external_rows.is_empty());
    assert_eq!(renderer.atlas.height(), ATLAS_START_ROWS);
    assert!(renderer.atlas_pages.is_empty());
    assert!(renderer.layers.atlas_content_gen > content_gen_before);
    assert_ne!(renderer.uploads.atlas_resets, text_sys.atlas.resets());

    // Subsequent frame re-populates and uploads cleanly.
    text_sys.begin_frame();
    assert!(text_sys.icon_quad(&BOX_ICON, 1030, [0.0, 0.0]).is_some());
    renderer.prepare(&gpu.device, &gpu.queue, &mut text_sys.atlas, &[], (64, 32));
    renderer.submit_uploads();
    assert_eq!(renderer.uploads.atlas_resets, text_sys.atlas.resets());
    assert!(renderer.atlas.height() > ATLAS_START_ROWS);
    assert!(renderer.atlas_pages.is_empty());
}
