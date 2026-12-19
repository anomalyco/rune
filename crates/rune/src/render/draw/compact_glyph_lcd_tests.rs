//! GPU pixel-parity and fallback tests for Wave 2B:
//! - Scroll-faded (`pack_fade` smoothstep, linear, `ScrollFade::stops`) and rounded-clipped
//!   (`ClipCurve::Circular`, `ClipCurve::Continuous`) gray glyphs on the `24 B` compact stream
//!   matching the `128 B` wide path 0-LSB.
//! - ClearType / LCD atlas glyphs on both `24 B` compact LCD (`glyph_compact_lcd.wgsl`) and
//!   outline-free wide `glyph_lcd_atlas.wgsl` matching monolithic `uber.fs-dual`.
//! - Safe fallbacks when `lcd_frame == false` and on `prepare(lcd) -> set_format / add_format -> draw`.

#[cfg(not(target_arch = "wasm32"))]
use bytemuck::Zeroable as _;

#[cfg(not(target_arch = "wasm32"))]
use crate::render::{
    ClipCurve, Gpu, Instance, KIND_GLYPH, KIND_RECT, NO_CLIP, OFFSCREEN_FORMAT,
    OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, STOP_FADE_BIAS, pack_fade,
};

#[cfg(not(target_arch = "wasm32"))]
const TRI_ICON: crate::Icon = crate::Icon {
    name: "wave2b_tri_mask",
    view: 16.0,
    body: r#"<path d="M1 15 L8 1 L15 15 Z" fill="currentColor"/>"#,
};

#[cfg(not(target_arch = "wasm32"))]
fn seed_mask(text: &mut crate::text::TextSystem) -> (f32, f32, f32) {
    text.begin_frame();
    let q = text.icon_quad(&TRI_ICON, 16, [0.0, 0.0]).expect("page 0 mask icon");
    let [u, v] = q.atlas_uv();
    (u, v, q.atlas_page() as f32)
}

#[cfg(not(target_arch = "wasm32"))]
fn gray_glyph(x: f32, y: f32, w: f32, h: f32, u: f32, v: f32, page: f32, fill: [f32; 4], gamma: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_GLYPH, page, gamma],
        uv: [u, v, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn lcd_glyph(x: f32, y: f32, w: f32, h: f32, u: f32, v: f32, page: f32, fill: [f32; 4], gamma: f32) -> Instance {
    Instance {
        radii: [1.0, 0.0, 0.0, 0.0],
        ..gray_glyph(x, y, w, h, u, v, page, fill, gamma)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn rect_inst(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn render_frame(
    gpu: &Gpu,
    renderer: &mut Renderer,
    atlas: &mut crate::text::Atlas,
    target: &Offscreen,
    instances: &[Instance],
    use_ui_prepare: bool,
) -> Vec<u8> {
    let size = (target.width, target.height);
    if use_ui_prepare {
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
    } else {
        renderer.prepare(&gpu.device, &gpu.queue, atlas, instances, size);
    }
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.08, 0.10, 0.14, 1.0]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

#[cfg(not(target_arch = "wasm32"))]
fn assert_dual_lcd_pixels_match(got: &[u8], want: &[u8], width: u32, instances: &[Instance], label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: buffer length mismatch");
    if !cfg!(target_vendor = "apple") {
        assert_eq!(got, want, "{label}");
        return;
    }
    // On Apple Metal, default fast-math lowers `pow(x, 1.0)` in monolithic `uber.fs-dual` to
    // `exp2(log2(x))`, which can drift by 1-2 ULP from `x` in compact/pinned LCD shaders and flip
    // half-LSB rounding boundaries (e.g. `0.5 * 255 = 127.5`) by 1 LSB inside unit-gamma
    // (`gamma == 1.0`) LCD glyph rects. Non-unit gamma glyphs, background pixels (even on the same
    // rows between glyphs), and separator rects stay strictly 0-LSB even on Apple Metal.
    let stride = (width * 4) as usize;
    for (idx, (&a, &b)) in got.iter().zip(want).enumerate() {
        let d = a.abs_diff(b);
        if d == 0 {
            continue;
        }
        let y = idx / stride;
        let x = (idx % stride) / 4;
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let in_unit_gamma_lcd = instances.iter().any(|inst| {
            inst.kind() == Some(crate::render::Kind::Glyph)
                && inst.radii[0] > 0.5
                && inst.params[3] == 1.0
                && px >= inst.rect[0]
                && px < inst.rect[0] + inst.rect[2]
                && py >= inst.rect[1]
                && py < inst.rect[1] + inst.rect[3]
        });
        let limit = u8::from(in_unit_gamma_lcd);
        assert!(
            d <= limit,
            "{label}: channel delta {d} > {limit} at ({x}, {y}) ch {} (got={a}, want={b})",
            idx % 4,
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pack_explicit_stops(s0: (f32, f32), s1: (f32, f32), s2: (f32, f32)) -> [f32; 2] {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 200.0).round() as u32;
    let lo = q(s0.0) | (q(s0.1) << 8) | (q(s1.0) << 16);
    let hi = q(s1.1) | (q(s2.0) << 8) | (q(s2.1) << 16);
    [lo as f32, hi as f32]
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_scroll_faded_and_rounded_clip_gray_glyphs_match_wide_0_lsb() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (256u32, 160u32);
    let stops = pack_explicit_stops((0.25, 0.16), (0.5, 0.5), (0.75, 0.84));

    for (format, use_ui_prepare) in [(OFFSCREEN_FORMAT, true), (OFFSCREEN_FORMAT_LINEAR, false)] {
        let mut text_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let mut text_c = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let (u0, v0, page) = seed_mask(&mut text_w);
        assert_eq!((u0, v0, page), seed_mask(&mut text_c));

        let mut instances = Vec::new();
        instances.push(rect_inst(0.0, 0.0, w as f32, h as f32, [0.10, 0.12, 0.16, 1.0]));

        // Run A (12 glyphs): smoothstep + linear edge fades, mixing `gamma == 1.0` and `gamma != 1.0`.
        let clip_a = [16.0, 8.0, 224.0, 36.0];
        let fade_a = pack_fade([24.0, -10.0, 24.0, 10.0], clip_a, clip_a);
        for i in 0..12 {
            let gamma = if i % 2 == 0 { 1.0 } else { 1.35 };
            instances.push(Instance {
                clip: clip_a,
                fade: fade_a,
                ..gray_glyph(
                    12.0 + i as f32 * 18.0,
                    12.0,
                    16.0,
                    16.0,
                    u0,
                    v0,
                    page,
                    [0.92, 0.95, 1.0, 0.92],
                    gamma,
                )
            });
        }
        instances.push(rect_inst(4.0, 42.0, 248.0, 2.0, [0.18, 0.20, 0.26, 1.0]));

        // Run B (12 glyphs): explicit `ScrollFade::stops` curve on top/bottom edges (`g.flags.zw`).
        let clip_b = [12.0, 48.0, 240.0, 86.0];
        let fade_b = pack_fade(
            [18.0, STOP_FADE_BIAS + 18.0, 18.0, STOP_FADE_BIAS + 18.0],
            clip_b,
            clip_b,
        );
        for i in 0..12 {
            instances.push(Instance {
                clip: clip_b,
                fade: fade_b,
                ..gray_glyph(
                    10.0 + i as f32 * 18.0,
                    50.0 + (i % 2) as f32 * 14.0,
                    16.0,
                    16.0,
                    u0,
                    v0,
                    page,
                    [0.72, 0.88, 0.98, 0.88],
                    if i % 3 == 0 { 1.0 } else { 0.85 },
                )
            });
        }
        instances.push(rect_inst(4.0, 92.0, 248.0, 2.0, [0.18, 0.20, 0.26, 1.0]));

        // Run C (10 glyphs): circular + continuous rounded clips (`fade[3] != 0`).
        let clip_c = [14.0, 98.0, 238.0, 146.0];
        for i in 0..10 {
            let mut g = gray_glyph(
                12.0 + i as f32 * 22.0,
                104.0 + (i % 2) as f32 * 18.0,
                16.0,
                16.0,
                u0,
                v0,
                page,
                [0.95, 0.78, 0.55, 0.95],
                1.0,
            );
            g.clip = clip_c;
            g.round_clip(12.0, if i < 5 { ClipCurve::Circular } else { ClipCurve::Continuous });
            instances.push(g);
        }

        let target_w = Offscreen::with_format(&gpu.device, w, h, format);
        let target_c = Offscreen::with_format(&gpu.device, w, h, format);
        let mut wide_r = Renderer::new(&gpu.device, format);
        wide_r.set_fade_stops(stops);
        wide_r.set_compact_glyphs_enabled(false);
        let mut compact_r = Renderer::new(&gpu.device, format);
        compact_r.set_fade_stops(stops);
        compact_r.set_glyph_pack_telemetry(true);

        let wide_px = render_frame(&gpu, &mut wide_r, &mut text_w.atlas, &target_w, &instances, use_ui_prepare);
        let mut compact_px = render_frame(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &instances, use_ui_prepare);
        if !compact_r.compact_glyphs.is_active() {
            if !compact_r.compact_glyphs.is_building() {
                let _ = render_frame(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &instances, use_ui_prepare);
            }
            if compact_r.compact_glyphs.is_building() {
                compact_r.wait_compact_glyphs();
            }
            let _ = compact_r.take_glyph_pack_stats();
            compact_px = render_frame(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &instances, use_ui_prepare);
        }
        let stats = compact_r.take_glyph_pack_stats();
        assert_eq!(stats.compact_drawn_runs, 3, "{format:?}: all 3 faded/rounded runs must draw compact");
        assert_eq!(stats.compact_drawn_glyphs, 34, "{format:?}: 12 + 12 + 10 glyphs must draw compact");
        assert_eq!(
            compact_px, wide_px,
            "{format:?} (ui={use_ui_prepare}): scroll-faded & rounded-clip compact glyphs must match wide 0-LSB",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_lcd_and_pinned_lcd_atlas_match_wide_dual_uber_and_fallbacks_stay_clean() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !gpu.device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
        return;
    }
    let (w, h) = (256u32, 144u32);
    let stops = pack_explicit_stops((0.25, 0.16), (0.5, 0.5), (0.75, 0.84));

    let mut text_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut text_c = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let (u0, v0, page) = seed_mask(&mut text_w);
    assert_eq!((u0, v0, page), seed_mask(&mut text_c));
    text_w.atlas.lcd = true;
    text_w.atlas.lcd_wanted = true;
    text_c.atlas.lcd = true;
    text_c.atlas.lcd_wanted = true;

    let clip_fade = [12.0, 10.0, 236.0, 68.0];
    let fade = pack_fade([20.0, -10.0, 20.0, STOP_FADE_BIAS + 14.0], clip_fade, clip_fade);

    // Build scene with:
    // - 14-glyph LCD atlas run (plain, scroll-faded, rounded clip, gamma == 1.0 and 1.25) -> 24 B compact LCD.
    // - separator rect
    // - 4-glyph short LCD atlas run (< MIN_COMPACT_GLYPH_RUN) -> pinned wide `glyph_lcd_atlas`.
    let mut instances = Vec::new();
    instances.push(rect_inst(0.0, 0.0, w as f32, h as f32, [0.12, 0.14, 0.18, 1.0]));
    for i in 0..14 {
        let gamma = if i % 2 == 0 { 1.0 } else { 1.25 };
        let mut g = lcd_glyph(
            10.0 + i as f32 * 16.0,
            16.0 + (i % 2) as f32 * 20.0,
            5.0,
            16.0,
            u0,
            v0,
            page,
            if i == 0 { [0.5, 0.5, 0.5, 1.0] } else { [0.92, 0.94, 0.98, 0.95] },
            gamma,
        );
        if (4..10).contains(&i) {
            g.clip = clip_fade;
            g.fade = fade;
        } else if i >= 10 {
            g.clip = clip_fade;
            g.round_clip(8.0, ClipCurve::Circular);
        }
        instances.push(g);
    }
    instances.push(rect_inst(4.0, 76.0, 248.0, 2.0, [0.22, 0.25, 0.30, 1.0]));
    for i in 0..4 {
        instances.push(lcd_glyph(
            18.0 + i as f32 * 24.0,
            88.0,
            5.0,
            16.0,
            u0,
            v0,
            page,
            [0.85, 0.92, 1.0, 1.0],
            1.0,
        ));
    }

    let target_w = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let target_c = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);

    // Wide reference forced onto monolithic `uber.fs-dual` (`compile_subpixel_now` leaves `atlas: None`).
    let mut wide_r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = wide_r.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    wide_r.set_fade_stops(stops);
    wide_r.set_compact_glyphs_enabled(false);
    wide_r.compile_subpixel_now(&gpu.device).expect("monolithic dual uber compiles");
    assert!(wide_r.lcd.atlas().is_none(), "reference must test monolithic uber.fs-dual");
    let wide_px = render_frame(&gpu, &mut wide_r, &mut text_w.atlas, &target_w, &instances, true);

    // Test renderer: builds `Lcd::Built { uber, atlas: Some(_) }` AND `24 B` compact LCD pipeline.
    let mut compact_r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = compact_r.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    compact_r.set_fade_stops(stops);
    compact_r.set_glyph_pack_telemetry(true);
    let _ = render_frame(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &instances, true);
    compact_r.wait_lcd();
    let _ = render_frame(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &instances, true);
    if compact_r.compact_glyphs.is_building() {
        compact_r.wait_compact_glyphs();
    }
    let _ = compact_r.take_glyph_pack_stats();
    let compact_px = render_frame(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &instances, true);
    let stats = compact_r.take_glyph_pack_stats();

    assert!(compact_r.lcd.atlas().is_some(), "pinned glyph_lcd_atlas pipeline must be built");
    assert!(
        compact_r
            .compact_glyphs
            .active()
            .is_some_and(|cg| cg.can_draw_lcd(OFFSCREEN_FORMAT)),
        "compact LCD pipeline must be active for window format",
    );
    assert_eq!(stats.compact_drawn_runs, 1, "14-glyph LCD run must draw via 24 B compact LCD");
    assert_eq!(stats.compact_drawn_glyphs, 14);
    assert_dual_lcd_pixels_match(
        &compact_px,
        &wide_px,
        w,
        &instances,
        "compact LCD + pinned glyph_lcd_atlas must match monolithic uber.fs-dual",
    );

    // `prepare(lcd) -> set_format(Bgra8Unorm) -> draw` without intervening `prepare` must render
    // cleanly via `fs_glyph_compact_lcd_gray` matching wide grayscale 0-LSB.
    let bgra = rune_gpu::TextureFormat::Bgra8Unorm;
    let target_bgra_c = Offscreen::with_format(&gpu.device, w, h, bgra);
    compact_r.set_format(&gpu.device, bgra);
    {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        compact_r.draw(&mut enc, &target_bgra_c.view, [0.08, 0.10, 0.14, 1.0]);
        target_bgra_c.copy(&mut enc);
        compact_r.submit(&gpu.queue, enc);
    }
    let px_bgra_c = target_bgra_c.read(&gpu.device);
    let mut wide_bgra = Renderer::new(&gpu.device, bgra);
    let _ = wide_bgra.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    wide_bgra.set_fade_stops(stops);
    wide_bgra.set_compact_glyphs_enabled(false);
    let mut text_bgra = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_mask(&mut text_bgra);
    let target_bgra_w = Offscreen::with_format(&gpu.device, w, h, bgra);
    let px_bgra_w = render_frame(&gpu, &mut wide_bgra, &mut text_bgra.atlas, &target_bgra_w, &instances, true);
    assert_eq!(
        px_bgra_c, px_bgra_w,
        "set_format after compact LCD prepare must fall back to grayscale 0-LSB",
    );

    // `prepare(LCD on A) -> set_format(B) -> draw_range(A)`: former primary format A moved into
    // `self.extra` must ALSO have a grayscale LCD fallback so drawing A stays 0-LSB without panic.
    assert!(
        compact_r
            .compact_glyphs
            .active()
            .is_some_and(|cg| cg.lcd_gray_pipeline_for(OFFSCREEN_FORMAT).is_some()),
        "set_format(B) after LCD prepare on A must populate A's grayscale LCD fallback",
    );
    let target_old_c = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        compact_r.encode_layers(&mut enc);
        {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target_old_c.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            compact_r.draw_range(&mut pass, OFFSCREEN_FORMAT, 0..instances.len() as u32);
        }
        target_old_c.copy(&mut enc);
        compact_r.submit(&gpu.queue, enc);
    }
    let px_old_c = target_old_c.read(&gpu.device);
    let mut wide_old = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = wide_old.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    wide_old.set_fade_stops(stops);
    wide_old.set_compact_glyphs_enabled(false);
    let mut text_old_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_mask(&mut text_old_w);
    let target_old_w = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let px_old_w = render_frame(&gpu, &mut wide_old, &mut text_old_w.atlas, &target_old_w, &instances, true);
    assert_eq!(
        px_old_c, px_old_w,
        "prepare(LCD on A) -> set_format(B) -> draw_range(A) must match wide grayscale 0-LSB",
    );

    // `add_format(B) -> prepare(LCD on A) -> draw_range(B)`: registering secondary format B
    // BEFORE preparing an LCD frame on primary format A must pre-build B's grayscale fallback
    // before skipping wide uploads, drawing 0-LSB identical to wide grayscale on B.
    let mut pre_add_r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = pre_add_r.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    pre_add_r.set_srgb_blend(false);
    pre_add_r.set_fade_stops(stops);
    pre_add_r.set_glyph_pack_telemetry(true);
    pre_add_r.add_format(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let mut text_pre = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_mask(&mut text_pre);
    text_pre.atlas.lcd = true;
    text_pre.atlas.lcd_wanted = true;
    let target_pre = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let _ = render_frame(&gpu, &mut pre_add_r, &mut text_pre.atlas, &target_pre, &instances, false);
    pre_add_r.wait_lcd();
    pre_add_r.prepare(&gpu.device, &gpu.queue, &mut text_pre.atlas, &instances, (w, h));
    if pre_add_r.compact_glyphs.is_building() {
        pre_add_r.wait_compact_glyphs();
        pre_add_r.prepare(&gpu.device, &gpu.queue, &mut text_pre.atlas, &instances, (w, h));
    }
    assert!(
        pre_add_r.compact_glyphs.active().is_some_and(|cg| {
            cg.plan.has_lcd_runs() && cg.lcd_gray_pipeline_for(OFFSCREEN_FORMAT_LINEAR).is_some()
        }),
        "add_format(B) -> prepare(LCD on A) must populate B's grayscale LCD fallback before skipping wide",
    );
    let target_lin_c = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT_LINEAR);
    {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        pre_add_r.encode_layers(&mut enc);
        {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target_lin_c.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pre_add_r.draw_range(&mut pass, OFFSCREEN_FORMAT_LINEAR, 0..instances.len() as u32);
        }
        target_lin_c.copy(&mut enc);
        pre_add_r.submit(&gpu.queue, enc);
    }
    let px_lin_c = target_lin_c.read(&gpu.device);
    let mut wide_lin = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let _ = wide_lin.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    wide_lin.set_fade_stops(stops);
    wide_lin.set_compact_glyphs_enabled(false);
    let mut text_lin_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_mask(&mut text_lin_w);
    let target_lin_w = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT_LINEAR);
    let px_lin_w = render_frame(&gpu, &mut wide_lin, &mut text_lin_w.atlas, &target_lin_w, &instances, false);
    assert_eq!(
        px_lin_c, px_lin_w,
        "add_format(B) -> prepare(LCD on A) -> draw_range(B) must match wide grayscale 0-LSB",
    );

    // Unchanged gray-only scene with `lcd_frame == true` must stabilize in `SyncBasis` with
    // zero redundant uploads on subsequent unchanged frames.
    let gray_only: Vec<Instance> = (0..12)
        .map(|i| gray_glyph(8.0 + i as f32 * 16.0, 16.0, 16.0, 16.0, u0, v0, page, [0.9; 4], 1.0))
        .collect();
    let mut steady_r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = steady_r.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    steady_r.set_glyph_pack_telemetry(true);
    let _ = render_frame(&gpu, &mut steady_r, &mut text_pre.atlas, &target_pre, &gray_only, true);
    steady_r.wait_lcd();
    steady_r.prepare_ui(&gpu.device, &gpu.queue, &mut text_pre.atlas, &gray_only, (w, h));
    if steady_r.compact_glyphs.is_building() {
        steady_r.wait_compact_glyphs();
        steady_r.prepare_ui(&gpu.device, &gpu.queue, &mut text_pre.atlas, &gray_only, (w, h));
    }
    assert!(steady_r.lcd_frame, "gray-only scene on LCD atlas must have lcd_frame == true");
    assert!(
        steady_r.compact_glyphs.active().is_some_and(|cg| {
            !cg.can_draw_lcd(OFFSCREEN_FORMAT) && cg.plan.matches_sync_basis(true, false)
        }),
        "gray-only LCD frame must leave lcd_pipeline Unbuilt and record SyncBasis(true, false)",
    );
    let bytes_before = steady_r.uploads.stats().bytes;
    let _ = steady_r.take_glyph_pack_stats();
    steady_r.prepare_ui(&gpu.device, &gpu.queue, &mut text_pre.atlas, &gray_only, (w, h));
    assert_eq!(steady_r.uploads.stats().bytes, bytes_before, "unchanged gray-only LCD frame must upload 0 bytes");
    let steady_stats = steady_r.take_glyph_pack_stats();
    assert_eq!(steady_stats.compact_upload_glyphs, 0);
    assert_eq!(steady_stats.compact_style_upload_bytes, 0);

    // Unchanged short-LCD scene (< MIN_COMPACT_GLYPH_RUN) stays Inactive with SyncBasis(true, false).
    let short_lcd: Vec<Instance> = (0..4)
        .map(|i| lcd_glyph(8.0 + i as f32 * 16.0, 16.0, 5.0, 16.0, u0, v0, page, [0.9; 4], 1.0))
        .collect();
    let mut short_r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = short_r.select(&gpu.device, crate::render::variant::Event::OutlinesWanted);
    short_r.prepare_ui(&gpu.device, &gpu.queue, &mut text_pre.atlas, &short_lcd, (w, h));
    short_r.wait_lcd();
    short_r.prepare_ui(&gpu.device, &gpu.queue, &mut text_pre.atlas, &short_lcd, (w, h));
    assert!(short_r.lcd_frame);
    let short_bytes_before = short_r.uploads.stats().bytes;
    short_r.prepare_ui(&gpu.device, &gpu.queue, &mut text_pre.atlas, &short_lcd, (w, h));
    assert_eq!(short_r.uploads.stats().bytes, short_bytes_before, "unchanged short-LCD frame must upload 0 bytes");

    // `lcd_frame == false` (`atlas.lcd == false`): LCD runs stay wide while gray stays safe.
    text_c.atlas.lcd = false;
    text_c.atlas.lcd_wanted = false;
    let _ = compact_r.take_glyph_pack_stats();
    let _ = render_frame(&gpu, &mut compact_r, &mut text_c.atlas, &target_bgra_c, &instances, true);
    let non_lcd_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(non_lcd_stats.compact_drawn_glyphs, 0, "LCD runs must not pack when lcd_frame == false");
}
