//! Full active layer-cache eviction (out-of-sight `give_back(true)`), `release_hidden()`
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
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out = Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.set_srgb_blend(true);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    let before_hide = out.read(&gpu.device);

    assert!(
        renderer.layers_fx().targets.iter().any(Option::is_some),
        "monolithic El::cache target must be active before hide",
    );
    assert!(
        !renderer.layers_fx().tiled.active.is_empty(),
        "tiled El::cache layer must be active before hide",
    );
    assert!(
        rt.core().text.atlas.resident_caches.len() >= 2,
        "both monolithic and tiled cache nodes must be tracked as resident",
    );
    assert!(renderer.layer_stats().targets >= 5);
    assert!(renderer.layer_stats().bytes > 0);
    assert_ne!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));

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
    assert!(renderer.layers_fx().targets.is_empty());
    assert!(renderer.layers_fx().retained.is_empty());
    assert!(renderer.layers_fx().tiled.active.is_empty());
    assert!(renderer.layers_fx().tiled.retained.is_empty());
    assert!(renderer.layers_fx().tiled.by_layer.is_empty());
    assert!(renderer.layers_fx().plan.is_empty());
    assert!(renderer.layers_fx().plan_guard.is_none());
    assert!(!renderer.layers_fx().has_any_targets());
    assert_eq!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));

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
    assert!(renderer.layers_fx().targets.iter().any(Option::is_some));
    assert!(!renderer.layers_fx().tiled.active.is_empty());
    assert!(rt.core().text.atlas.resident_caches.len() >= 2);
    let after_resume = out.read(&gpu.device);
    for (i, (&before, &after)) in before_hide.iter().zip(&after_resume).enumerate() {
        assert!(
            before.abs_diff(after) <= 2,
            "post-eviction rebuild pixel mismatch at byte {i}: before={before} after={after}",
        );
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn unseen_retire_give_back_evicts_elided_cached_layers_and_redraws_cleanly() {
    use std::sync::Arc;

    use crate::render::residency::ResidencyDetail;
    use crate::window::retire::Retire;

    const W: u32 = 640;
    const H: u32 = 640;

    fn view(&(): &(), _: &mut Cx<()>) -> El {
        let tiled = el()
            .key("tiled-backdrop")
            .absolute(0.0, 0.0)
            .size(640.0, 6000.0)
            .motion(Spring::NONE)
            .opacity(0.75)
            .fill(Color { r: 0.15, g: 0.25, b: 0.45, a: 1.0 })
            .child(el().absolute(480.0, 480.0).size(80.0, 80.0).fill(Color {
                r: 0.9,
                g: 0.3,
                b: 0.1,
                a: 1.0,
            }))
            .cache();
        let mono = el()
            .key("mono-backdrop")
            .absolute(24.0, 24.0)
            .size(160.0, 96.0)
            .motion(Spring::NONE)
            .opacity(0.85)
            .fill(Color { r: 0.2, g: 0.7, b: 0.4, a: 1.0 })
            .child(el().absolute(12.0, 12.0).size(48.0, 48.0).fill(Color {
                r: 0.95,
                g: 0.85,
                b: 0.2,
                a: 1.0,
            }))
            .cache();
        el().size(W as f32, H as f32)
            .fill(Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .child(tiled)
            .child(mono)
    }

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let gpu = Arc::new(gpu);
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out = Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    renderer.set_cache_budget(96 * 1024 * 1024);
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    let mut retire = Retire::default();

    // Frame 1 seeds both caches; frame 2 settles with resident caches elided.
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    let before_hide = out.read(&gpu.device);
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    let _ = out.read(&gpu.device);
    assert!(!rt.core().commit.dirty);
    assert!(rt.core().text.atlas.resident_caches.len() >= 2);
    assert!(!rt.core().text.atlas.resident_cache_tiles.is_empty());
    let live_bytes = renderer.layer_stats().bytes;
    assert!(live_bytes > 0);

    // Visible idle rest (`all = false`) keeps active monolithic and tiled `El::cache` targets warm.
    rt.core_mut().rest();
    retire.give_back(
        &gpu,
        &mut renderer,
        rt.core_mut(),
        false,
        crate::time::now(),
        ResidencyDetail::Owners,
    );
    assert_eq!(renderer.layer_stats().bytes, live_bytes);
    assert!(rt.core().text.atlas.resident_caches.len() >= 2);
    assert!(!rt.core().text.atlas.resident_cache_tiles.is_empty());
    assert!(!rt.core().commit.dirty);

    // Out-of-sight rest (`all = true`) evicts every active `El::cache` target, clears residency
    // maps (including tiled entries), frees layer slabs, and marks the runtime to repaint.
    rt.core_mut().drop_images();
    rt.core_mut().rest();
    retire.give_back(
        &gpu,
        &mut renderer,
        rt.core_mut(),
        true,
        crate::time::now(),
        ResidencyDetail::Owners,
    );
    assert_eq!(renderer.layer_stats().targets, 0);
    assert_eq!(renderer.layer_stats().bytes, 0);
    assert!(renderer.layers_fx().targets.is_empty());
    assert!(renderer.layers_fx().retained.is_empty());
    assert!(renderer.layers_fx().tiled.active.is_empty());
    assert!(renderer.layers_fx().tiled.retained.is_empty());
    assert_eq!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));
    assert!(rt.core().text.atlas.resident_caches.is_empty());
    assert!(rt.core().text.atlas.resident_cache_tiles.is_empty());
    assert!(rt.core().commit.dirty, "evicting active caches must schedule a fresh paint on reveal");

    // First frame on return rebuilds both caches cleanly without a manual `rt.invalidate()`.
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    assert!(renderer.layers_fx().targets.iter().any(Option::is_some));
    assert!(!renderer.layers_fx().tiled.active.is_empty());
    assert!(rt.core().text.atlas.resident_caches.len() >= 2);
    let after_return = out.read(&gpu.device);
    for (i, (&before, &after)) in before_hide.iter().zip(&after_return).enumerate() {
        assert!(
            before.abs_diff(after) <= 2,
            "post-reveal rebuild pixel mismatch at byte {i}: before={before} after={after}",
        );
    }

    // Re-elide on the next frame, then verify direct `Renderer::give_back(true)` (without calling
    // `rt.invalidate()`) also clears the idle paint stamp for non-image elided caches on wake.
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    let _ = out.read(&gpu.device);
    {
        let core = rt.core_mut();
        let _ = renderer.give_back(true, &mut core.text.atlas.resident_caches, &core.images);
        let resident = &core.text.atlas.resident_caches;
        core.text.atlas.resident_cache_tiles.retain(|node, _| resident.contains_key(node));
    }
    assert_eq!(renderer.layer_stats().bytes, 0);
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    let after_direct = out.read(&gpu.device);
    for (i, (&before, &after)) in before_hide.iter().zip(&after_direct).enumerate() {
        assert!(
            before.abs_diff(after) <= 2,
            "direct give_back(true) rebuild pixel mismatch at byte {i}: before={before} after={after}",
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
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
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
        && !renderer.core.uses_cpu_atlas_fills()
        && renderer.core.allows_atlas_t2t_copy()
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

/// A rectangle-only isolated opacity layer immediately following an overflow-page glyph (`page >= 1`)
/// must reset its batch binding instead of inheriting `BatchBind::Glyph(page)` (which the layer has
/// no glyph bind group for), rendering the rectangle cleanly with zero panic and zero missing rects.
#[test]
fn rect_only_isolated_layer_after_overflow_glyph_renders_without_missing_page_panic() {
    static BIG_ICON: crate::text::Icon = crate::text::Icon {
        name: "overflow-layer-boundary-icon",
        view: 24.0,
        body: r#"<rect x="2" y="2" width="20" height="20" fill="currentColor"/>"#,
    };

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let size = (64, 64);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let out = Offscreen::new(&gpu.device, size.0, size.1);
    let mut text = crate::text::TextSystem::default();
    assert!(text.icon_quad(&BIG_ICON, 1030, [0.0, 0.0]).is_some());
    let overflow = text.icon_quad(&BIG_ICON, 1031, [0.0, 0.0]).expect("overflow icon");
    assert_eq!(overflow.atlas_page(), 1, "expected overflow glyph on atlas page 1");
    let [ux, uy] = overflow.atlas_uv();

    let overflow_glyph = Instance {
        rect: [2.0, 2.0, 8.0, 8.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 1.0, 1.0],
        uv: [ux, uy, 8.0, 8.0],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let layer_open = Instance::begin_layer(
        [16.0, 16.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec {
            opacity: 0.8,
            ..LayerSpec::default()
        },
    );
    let rect_in_layer = Instance {
        rect: [16.0, 16.0, 32.0, 32.0],
        radii: [0.0; 4],
        fill: [1.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let instances = [overflow_glyph, layer_open, rect_in_layer, Instance::end_layer()];

    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.layer_stats().targets, 1, "expected isolated layer target");
    // Entering `Kind::Layer` after an overflow glyph must break `BatchBind::Glyph(0)` back to base.
    assert!(
        renderer
            .image_batches
            .iter()
            .any(|(r, b)| r.contains(&2) && *b == rune_render_core::BatchBind::Image(0)),
        "rect-only isolated layer must not inherit BatchBind::Glyph(0): {:?}",
        renderer.image_batches,
    );

    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut encoder);
    renderer.draw(&mut encoder, &out.view, [0.0, 0.0, 0.0, 1.0]);
    out.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);

    if gpu.backend() != rune_gpu::Backend::Noop {
        let px = out.read(&gpu.device);
        let center = ((32 * size.0 + 32) * 4) as usize;
        // OFFSCREEN_FORMAT is Rgba8Unorm: [R, G, B, A]; red rect at 0.8 opacity over black has R > 150.
        assert!(
            px[center] > 150 && px[center + 2] < 20,
            "rect-only isolated layer after overflow glyph must render visible red pixels, got RGBA={:?}",
            &px[center..center + 4],
        );
    }
}
