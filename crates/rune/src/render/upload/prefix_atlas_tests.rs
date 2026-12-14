//! Tests for desktop GPU glyph atlas page-0 pre-sizing (`ATLAS_PAGE0_START_ROWS`) and append-safe
//! `UploadPrefixProof` validation (`atlas_content_gen` vs `atlas_structural_gen`).

use crate::{Color, Cx, El, Env, Icon, LiveText, Runtime, TextStyle, col, row, text};

use super::*;

const ICON: Icon = Icon {
    name: "box",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

struct AppendScene {
    tail: LiveText,
}

fn append_view(s: &AppendScene, _: &mut Cx<AppendScene>) -> El {
    let font = TextStyle::new(13.0, 400.0);
    let rows = col()
        .key("static_rows")
        .w_full()
        .children((0..10).map(|i| {
            row()
                .key(format!("r{i}"))
                .w_full()
                .h(18.0)
                .fill(if i % 2 == 0 {
                    rgb(0.10, 0.12, 0.16)
                } else {
                    rgb(0.12, 0.14, 0.19)
                })
                .child(
                    text(format!("Row {i} static line"))
                        .key(format!("t{i}"))
                        .font(font)
                        .color(Color::WHITE),
                )
        }));
    let tail = row()
        .key("tail_card")
        .w_full()
        .h(24.0)
        .fill(rgb(0.18, 0.15, 0.24))
        .child(
            text("v0")
                .key("tail_live")
                .size(220.0, 20.0)
                .font(font)
                .color(Color::WHITE)
                .live_text(&s.tail),
        );
    col()
        .key("root")
        .w_full()
        .h_full()
        .fill(rgb(0.06, 0.07, 0.10))
        .child(rows)
        .child(tail)
}

#[test]
fn desktop_gpu_page0_starts_at_1024_rows_and_secondary_page_starts_at_256_rows() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(
        renderer.atlas.height(),
        1024,
        "desktop GPU page 0 must pre-size to 1024 rows (2 MiB R8Unorm)",
    );
    #[cfg(any(target_os = "ios", target_os = "android"))]
    assert_eq!(
        renderer.atlas.height(),
        256,
        "mobile GPU page 0 must keep 256 rows (512 KiB)",
    );

    let mut text_sys = crate::text::TextSystem::default();
    text_sys.begin_frame();
    assert!(text_sys.icon_quad(&ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text_sys.icon_quad(&ICON, 160, [0.0, 0.0]).is_some());
    assert_eq!(text_sys.atlas.page_count(), 2);
    renderer.prepare(device, queue, &mut text_sys.atlas, &[], (64, 32));
    assert_eq!(
        renderer.atlas_pages[0].0.height(),
        ATLAS_START_ROWS,
        "secondary glyph atlas pages must still start at ATLAS_START_ROWS (256)",
    );
}

#[test]
fn append_only_glyph_upload_keeps_prefix_proof_while_resize_reset_and_eviction_reject() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (320u32, 240u32);
    let vp = (320.0, 240.0);
    let dt = 1.0 / 60.0;

    let mut rt_fast = Runtime::new(
        AppendScene { tail: LiveText::new("v0") },
        append_view,
        vp,
        Env::new(true, 1.0),
    );
    let mut rt_ref = Runtime::new(
        AppendScene { tail: LiveText::new("v0") },
        append_view,
        vp,
        Env::new(true, 1.0),
    );
    rt_fast.set_paint_keep_strict(true);
    rt_ref.set_paint_keep_strict(true);

    let mut fast = Renderer::new(device, OFFSCREEN_FORMAT);
    fast.attach_gpu(&gpu);
    let mut ref_r = Renderer::new(device, OFFSCREEN_FORMAT);
    ref_r.attach_gpu(&gpu);
    let fast_target = Offscreen::new(device, size.0, size.1);
    let ref_target = Offscreen::new(device, size.0, size.1);

    let render_fast = |rt: &mut Runtime<AppendScene>, renderer: &mut Renderer| -> UploadPrefixStats {
        renderer.set_strict_upload_prefix_check(true);
        renderer.reset_upload_prefix_stats();
        renderer.set_fade_stops(rt.fade_stops());
        let proof = rt.upload_prefix_proof();
        let inst = rt.instances.clone();
        renderer.next_instances_with_prefix(rt.paint_count(), None, proof, &inst);
        renderer.prepare_ui(device, queue, &mut rt.text.atlas, &inst, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &fast_target.view, [0.0, 0.0, 0.0, 1.0]);
        fast_target.copy(&mut enc);
        renderer.submit(queue, enc);
        renderer.upload_prefix_stats()
    };

    let render_ref = |rt: &mut Runtime<AppendScene>, renderer: &mut Renderer| {
        renderer.set_fade_stops(rt.fade_stops());
        renderer.uploads.forget_instances();
        let inst = rt.instances.clone();
        renderer.prepare_ui(device, queue, &mut rt.text.atlas, &inst, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &ref_target.view, [0.0, 0.0, 0.0, 1.0]);
        ref_target.copy(&mut enc);
        renderer.submit(queue, enc);
    };

    // Seed frame 0 and warm frame 1.
    rt_fast.frame(0.0);
    rt_ref.frame(0.0);
    let _ = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);

    rt_fast.state.tail.set("v1");
    rt_ref.state.tail.set("v1");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    let warm = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert_eq!(warm.prefix_hits, 1);

    // 1. Append-only glyph upload (unseen glyphs landing inside existing page 0):
    //    `atlas_content_gen` advances, `atlas_structural_gen` stays unchanged, prefix proof PASSES.
    let content_before = fast.layers.atlas_content_gen;
    let structural_before = fast.layers.atlas_structural_gen;
    rt_fast.state.tail.set("v2 QXZJ");
    rt_ref.state.tail.set("v2 QXZJ");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    let append_stats = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert!(
        fast.layers.atlas_content_gen > content_before,
        "append-only glyph upload must advance atlas_content_gen",
    );
    assert_eq!(
        fast.layers.atlas_structural_gen, structural_before,
        "append-only glyph upload must preserve atlas_structural_gen",
    );
    assert_eq!(
        (
            append_stats.prefix_hits,
            append_stats.prefix_fallbacks,
            append_stats.reject_reasons.atlas_epoch_changed,
        ),
        (1, 0, 0),
        "append-only glyph upload must not trip RejectReason::AtlasEpochChanged",
    );
    assert_eq!(
        fast_target.read(device),
        ref_target.read(device),
        "append-only prefix hit must match full reference render bit-for-bit",
    );

    // 2. Genuine page-0 resize (ATLAS_PAGE0_START_ROWS -> *2) bumps `atlas_structural_gen` and
    //    rejects the stale prefix with `RejectReason::AtlasEpochChanged`.
    let grow_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1030 } else { 300 };
    let struct_before_grow = fast.layers.atlas_structural_gen;
    rt_fast.state.tail.set("v3");
    rt_fast.frame(dt);
    assert!(rt_fast.text.icon_quad(&ICON, grow_icon, [0.0, 0.0]).is_some());
    assert!(rt_fast.text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    let grow_stats = render_fast(&mut rt_fast, &mut fast);
    assert_eq!(fast.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);
    assert!(
        fast.layers.atlas_structural_gen > struct_before_grow,
        "page-0 resize must advance atlas_structural_gen",
    );
    assert_eq!(
        (
            grow_stats.prefix_hits,
            grow_stats.prefix_fallbacks,
            grow_stats.reject_reasons.atlas_epoch_changed,
        ),
        (0, 1, 1),
        "page-0 resize must reject stale prefix with AtlasEpochChanged",
    );

    // Recover warm prefix hit after resize.
    rt_fast.state.tail.set("v4");
    rt_ref.state.tail.set("v4");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    assert_eq!(render_fast(&mut rt_fast, &mut fast).prefix_hits, 1);
    render_ref(&mut rt_ref, &mut ref_r);

    // 2b. Appending a brand-new secondary overflow glyph atlas page (`atlas_pages.len()` 0 -> 1)
    //     without resizing/resetting page 0 preserves `atlas_structural_gen` and ADMITS the prefix.
    if fast.atlas.height() < ATLAS_SIZE {
        rt_fast.state.tail.set("v4a");
        rt_ref.state.tail.set("v4a");
        rt_fast.frame(dt);
        rt_ref.frame(dt);
        assert!(rt_fast.text.icon_quad(&ICON, 1100, [0.0, 0.0]).is_some());
        let _ = render_fast(&mut rt_fast, &mut fast);
        render_ref(&mut rt_ref, &mut ref_r);
        rt_fast.state.tail.set("v4b");
        rt_ref.state.tail.set("v4b");
        rt_fast.frame(dt);
        rt_ref.frame(dt);
        assert_eq!(render_fast(&mut rt_fast, &mut fast).prefix_hits, 1);
        render_ref(&mut rt_ref, &mut ref_r);
    }
    assert_eq!(fast.atlas.height(), ATLAS_SIZE);
    assert_eq!(fast.atlas_pages.len(), 0);
    let struct_before_overflow = fast.layers.atlas_structural_gen;
    rt_fast.state.tail.set("v4c");
    rt_ref.state.tail.set("v4c");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    assert!(rt_fast.text.icon_quad(&ICON, 1050, [0.0, 0.0]).is_some());
    assert_eq!(rt_fast.text.atlas.page_count(), 2, "must overflow onto secondary page 1");
    let overflow_stats = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert_eq!(fast.atlas_pages.len(), 1, "renderer must append secondary page 1");
    assert_eq!(
        fast.layers.atlas_structural_gen, struct_before_overflow,
        "pure overflow page append must preserve atlas_structural_gen",
    );
    assert_eq!(
        (
            overflow_stats.prefix_hits,
            overflow_stats.prefix_fallbacks,
            overflow_stats.reject_reasons.atlas_epoch_changed,
        ),
        (1, 0, 0),
        "pure secondary overflow page append must admit prefix proof",
    );
    assert_eq!(
        fast_target.read(device),
        ref_target.read(device),
        "overflow-page prefix hit must match full reference render bit-for-bit",
    );

    // 3. Atlas reset / eviction (`release_masks_keeping_backing`) bumps `atlas_structural_gen`
    //    and rejects with `RejectReason::AtlasEpochChanged`.
    let struct_before_reset = fast.layers.atlas_structural_gen;
    rt_fast.state.tail.set("v5");
    rt_fast.frame(dt);
    rt_fast.text.release_masks_keeping_backing();
    let reset_stats = render_fast(&mut rt_fast, &mut fast);
    assert!(
        fast.layers.atlas_structural_gen > struct_before_reset,
        "atlas reset/eviction must advance atlas_structural_gen",
    );
    assert_eq!(
        (
            reset_stats.prefix_hits,
            reset_stats.prefix_fallbacks,
            reset_stats.reject_reasons.atlas_epoch_changed,
        ),
        (0, 1, 1),
        "atlas reset/eviction must reject stale prefix with AtlasEpochChanged",
    );

    // Recover warm prefix hit after reset.
    rt_fast.state.tail.set("v6");
    rt_fast.frame(dt);
    let _ = render_fast(&mut rt_fast, &mut fast);
    rt_fast.state.tail.set("v7");
    rt_fast.frame(dt);
    assert_eq!(render_fast(&mut rt_fast, &mut fast).prefix_hits, 1);

    // 4. External dirty-row overwrite (without bumping `atlas.clock()`) must still bump
    //    `atlas_structural_gen` and fail closed with `RejectReason::AtlasEpochChanged`.
    let clock_before_ext = rt_fast.text.atlas.clock();
    let struct_before_ext = fast.layers.atlas_structural_gen;
    rt_fast.state.tail.set("v8");
    rt_fast.frame(dt);
    rt_fast.text.atlas.data.resize((ATLAS_SIZE * 64) as usize, 0);
    rt_fast.text.atlas.data[50 * ATLAS_SIZE as usize + 500] = 231;
    rt_fast.text.atlas.dirty = Some((50, 51));
    assert_eq!(rt_fast.text.atlas.clock(), clock_before_ext);
    let ext_stats = render_fast(&mut rt_fast, &mut fast);
    assert!(
        fast.layers.atlas_structural_gen > struct_before_ext,
        "external dirty-row overwrite must advance atlas_structural_gen",
    );
    assert_eq!(
        (
            ext_stats.prefix_hits,
            ext_stats.prefix_fallbacks,
            ext_stats.reject_reasons.atlas_epoch_changed,
        ),
        (0, 1, 1),
        "external dirty-row overwrite must reject stale prefix with AtlasEpochChanged",
    );
}

#[test]
fn disjoint_fade_fold_matches_isolated_layer_render_parity() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (160u32, 64u32);
    let scope_clip = [8.0, 8.0, 152.0, 56.0];
    let mut scope = Instance::begin_layer(
        [0.0, 0.0, 160.0, 64.0],
        scope_clip,
        LayerSpec::default(),
    );
    scope.fade = pack_fade([20.0, 0.0, 20.0, 0.0], scope_clip, scope_clip);

    let bg = Instance {
        rect: [0.0, 0.0, 160.0, 64.0],
        fill: [0.08, 0.10, 0.14, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    };
    let children = [
        Instance {
            rect: [14.0, 16.0, 24.0, 32.0],
            radii: [6.0; 4],
            fill: [0.90, 0.25, 0.20, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..bytemuck::Zeroable::zeroed()
        },
        Instance {
            rect: [52.0, 18.0, 36.0, 28.0],
            fill: [0.20, 0.78, 0.45, 0.85],
            border: [0.85, 0.92, 0.98, 0.85],
            params: [2.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..bytemuck::Zeroable::zeroed()
        },
        Instance {
            rect: [108.0, 16.0, 34.0, 32.0],
            radii: [16.0; 4],
            fill: [0.22, 0.46, 0.94, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..bytemuck::Zeroable::zeroed()
        },
    ];

    // Folded stream through `end_layer`.
    let mut folded = vec![bg, scope];
    folded.extend_from_slice(&children);
    let mut marks = Vec::new();
    end_layer(&mut folded, &mut [], &mut marks, 1, 0);
    assert_eq!(folded.len(), 1 + children.len(), "disjoint faded row must fold inline");
    assert!(folded.iter().all(|i| i.params[1] != KIND_LAYER));

    // Explicit isolated reference stream (exact same scope + children + LayerEnd).
    let mut isolated = vec![bg, scope];
    isolated.extend_from_slice(&children);
    isolated.push(Instance::end_layer());

    let mut atlas = Atlas::new();
    let mut render_stream = |stream: &[Instance]| -> Vec<u8> {
        let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let target = Offscreen::new(device, size.0, size.1);
        renderer.prepare(device, queue, &mut atlas, stream, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        target.read(device)
    };

    let px_folded = render_stream(&folded);
    let px_isolated = render_stream(&isolated);
    let rrect_sdf = |px: f32, py: f32, rect: [f32; 4], r: f32| -> f32 {
        let (cx, cy) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        let (qx, qy) = ((px - cx).abs() - (rect[2] * 0.5 - r), (py - cy).abs() - (rect[3] * 0.5 - r));
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
    };
    let mut max_lsb = 0u8;
    let mut interior_max_lsb = 0u8;
    let mut opaque_interior_max_lsb = 0u8;
    let mut opaque_interior_pixels = 0usize;
    for y in 0..size.1 as usize {
        for x in 0..size.0 as usize {
            let base = (y * size.0 as usize + x) * 4;
            let px_max = (0..4).fold(0u8, |m, c| m.max(px_folded[base + c].abs_diff(px_isolated[base + c])));
            max_lsb = max_lsb.max(px_max);
            // Strictly inside the non-fade interior ([8 + 20 .. 152 - 20]), clip_alpha == 1.0.
            if (29..131).contains(&x) && (9..55).contains(&y) {
                interior_max_lsb = interior_max_lsb.max(px_max);
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let in_translucent = (51..89).contains(&x) && (17..47).contains(&y);
                let on_aa_edge = rrect_sdf(px, py, children[0].rect, 6.0).abs() <= 1.5
                    || rrect_sdf(px, py, children[2].rect, 16.0).abs() <= 1.5;
                if !in_translucent && !on_aa_edge {
                    opaque_interior_max_lsb = opaque_interior_max_lsb.max(px_max);
                    opaque_interior_pixels += 1;
                }
            }
        }
    }
    assert!(opaque_interior_pixels > 0);
    assert_eq!(
        opaque_interior_max_lsb, 0,
        "all opaque non-fade interior pixels (children[0], children[2], bg) must match at exact 0 LSB",
    );
    assert!(
        interior_max_lsb <= 1,
        "translucent child and 1 px AA edges must stay within <= 1 LSB on Rgba8Unorm, got {interior_max_lsb}",
    );
    // Soft-fade ramp edges match single-primitive fade folding: eliminating the intermediate
    // `Rgba8Unorm` offscreen texture removes the extra `round(ch * 255) / 255` step (<= 1 LSB on `Rgba8Unorm`).
    assert!(
        max_lsb <= 1,
        "folded pairwise-disjoint scroll-faded row must stay within <= 1 LSB on Rgba8Unorm, got {max_lsb}",
    );

    // On unquantized Rgba16Float targets, verify algebraic parity across the entire fade ramp.
    let render_f16 = |stream: &[Instance]| -> Vec<u8> {
        let mut r = Renderer::new(device, wgpu::TextureFormat::Rgba16Float);
        r.attach_gpu(&gpu);
        let target = Offscreen::with_format(device, size.0, size.1, wgpu::TextureFormat::Rgba16Float);
        let mut local_atlas = Atlas::new();
        r.prepare(device, queue, &mut local_atlas, stream, size);
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        r.submit(queue, enc);
        target.read(device)
    };
    let f16_folded = render_f16(&folded);
    let f16_isolated = render_f16(&isolated);
    let max_f16_diff = f16_folded
        .chunks_exact(2)
        .zip(f16_isolated.chunks_exact(2))
        .map(|(a, b)| {
            let fa = f16_bits_to_f32(u16::from_le_bytes([a[0], a[1]]));
            let fb = f16_bits_to_f32(u16::from_le_bytes([b[0], b[1]]));
            (fa - fb).abs()
        })
        .fold(0.0f32, f32::max);
    assert!(
        max_f16_diff <= 1e-3,
        "Rgba16Float folded scroll-fade row must match isolated layer algebraically, got max diff {max_f16_diff}",
    );
}

#[test]
fn between_custom_layer_draws_certifies_and_admits_depth_zero_clean_span() {
    use crate::el;
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (320u32, 360u32);
    let vp = (320.0, 360.0);
    let dt = 1.0 / 60.0;

    fn view(s: &AppendScene, _: &mut Cx<AppendScene>) -> El {
        let font = TextStyle::new(11.0, 400.0);
        let top_custom = el()
            .key("top_custom")
            .w_full()
            .h(20.0)
            .fill(rgb(0.20, 0.24, 0.34))
            .mask_fade_x(8.0, 8.0);
        let ticker = row()
            .key("ticker_card")
            .w_full()
            .h(20.0)
            .fill(rgb(0.18, 0.15, 0.24))
            .child(
                text("v0")
                    .key("ticker_live")
                    .size(220.0, 18.0)
                    .font(font)
                    .color(Color::WHITE)
                    .live_text(&s.tail),
            );
        let middle = col().key("mid_rows").w_full().children((0..24).map(|i| {
            row()
                .key(format!("m{i}"))
                .w_full()
                .h(12.0)
                .fill(if i % 2 == 0 {
                    rgb(0.10, 0.12, 0.16)
                } else {
                    rgb(0.12, 0.14, 0.19)
                })
                .child(
                    text(format!("Mid {i} static line"))
                        .key(format!("mt{i}"))
                        .font(font)
                        .color(Color::WHITE),
                )
        }));
        let bot_custom = el()
            .key("bot_custom")
            .w_full()
            .h(20.0)
            .fill(rgb(0.22, 0.20, 0.32))
            .mask_fade_x(8.0, 8.0);
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(rgb(0.06, 0.07, 0.10))
            .child(top_custom)
            .child(ticker)
            .child(middle)
            .child(bot_custom)
    }

    let mut rt_fast = Runtime::new(AppendScene { tail: LiveText::new("v0") }, view, vp, Env::new(true, 1.0));
    let mut rt_ref = Runtime::new(AppendScene { tail: LiveText::new("v0") }, view, vp, Env::new(true, 1.0));
    rt_fast.set_paint_keep_strict(true);
    rt_ref.set_paint_keep_strict(true);

    let mut fast = Renderer::new(device, OFFSCREEN_FORMAT);
    fast.attach_gpu(&gpu);
    let mut ref_r = Renderer::new(device, OFFSCREEN_FORMAT);
    ref_r.attach_gpu(&gpu);
    let fast_target = Offscreen::new(device, size.0, size.1);
    let ref_target = Offscreen::new(device, size.0, size.1);

    let render_pair = |rt_f: &mut Runtime<AppendScene>,
                       rt_r: &mut Runtime<AppendScene>,
                       r_f: &mut Renderer,
                       r_r: &mut Renderer|
     -> (Option<UploadPrefixProof>, UploadPrefixStats) {
        r_f.set_strict_upload_prefix_check(true);
        r_f.reset_upload_prefix_stats();
        r_f.set_fade_stops(rt_f.fade_stops());
        r_f.set_layer_masks(rt_f.layer_masks());
        let proof = rt_f.upload_prefix_proof();
        let inst_f = rt_f.instances.clone();
        r_f.next_instances_with_prefix(rt_f.paint_count(), None, proof, &inst_f);
        r_f.prepare_ui(device, queue, &mut rt_f.text.atlas, &inst_f, size);
        let mut enc_f = device.create_command_encoder(&Default::default());
        r_f.draw(&mut enc_f, &fast_target.view, [0.0, 0.0, 0.0, 1.0]);
        fast_target.copy(&mut enc_f);
        r_f.submit(queue, enc_f);

        r_r.set_fade_stops(rt_r.fade_stops());
        r_r.set_layer_masks(rt_r.layer_masks());
        r_r.uploads.forget_instances();
        let inst_r = rt_r.instances.clone();
        r_r.prepare_ui(device, queue, &mut rt_r.text.atlas, &inst_r, size);
        let mut enc_r = device.create_command_encoder(&Default::default());
        r_r.draw(&mut enc_r, &ref_target.view, [0.0, 0.0, 0.0, 1.0]);
        ref_target.copy(&mut enc_r);
        r_r.submit(queue, enc_r);

        (proof, r_f.upload_prefix_stats())
    };

    rt_fast.frame(0.0);
    rt_ref.frame(0.0);
    let _ = render_pair(&mut rt_fast, &mut rt_ref, &mut fast, &mut ref_r);
    assert_eq!(
        fast.layers.plan.iter().filter(|l| l.mask.is_some()).count(),
        2,
        "scene must contain both top and bottom custom mask draws",
    );

    rt_fast.state.tail.set("v1");
    rt_ref.state.tail.set("v1");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    let _ = render_pair(&mut rt_fast, &mut rt_ref, &mut fast, &mut ref_r);

    rt_fast.state.tail.set("v2");
    rt_ref.state.tail.set("v2");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    let (proof, stats) = render_pair(&mut rt_fast, &mut rt_ref, &mut fast, &mut ref_r);
    let proof = proof.expect("between-custom-draws frame must certify an UploadPrefixProof");
    assert!(proof.span_count >= 1, "must emit >= 1 interior clean span between custom draws");
    assert_eq!(
        (
            stats.prefix_hits,
            stats.prefix_fallbacks,
            stats.reject_reasons.surface_or_env_changed,
        ),
        (1, 0, 0),
        "renderer must admit depth-0 interior clean span between disjoint custom draws",
    );
    assert!(
        stats.skipped_prefix_instances >= 64,
        "expected >= 64 skipped instances between custom draws, got {}",
        stats.skipped_prefix_instances,
    );
    assert_eq!(
        fast_target.read(device),
        ref_target.read(device),
        "between-custom-draw clean-span admission must match full render bit-for-bit",
    );
}

fn visible_tail_layout(tail_live: &LiveText, badge: Option<&crate::pixels::Pixels>) -> El {
    let font = TextStyle::new(13.0, 400.0);
    // 10 x 18 px = 180 px plus 24 px tail_card = 204 px, keeping all rows, badge, and tail inside 240 px.
    let rows = col().key("static_rows").w_full().children((0..10).map(|i| {
        row()
            .key(format!("r{i}"))
            .w_full()
            .h(18.0)
            .fill(if i % 2 == 0 { rgb(0.10, 0.12, 0.16) } else { rgb(0.12, 0.14, 0.19) })
            .child(text(format!("Row {i} static line")).key(format!("t{i}")).font(font).color(Color::WHITE))
    }));
    let mut tail = row().key("tail_card").w_full().h(24.0).fill(rgb(0.18, 0.15, 0.24));
    if let Some(px) = badge {
        tail = tail.child(crate::el().key("badge").size(16.0, 16.0).pixels(px));
    }
    tail = tail.child(text("v0").key("tail_live").size(200.0, 20.0).font(font).color(Color::WHITE).live_text(tail_live));
    col().key("root").w_full().h_full().fill(rgb(0.06, 0.07, 0.10)).child(rows).child(tail)
}

fn visible_append_view(s: &AppendScene, _: &mut Cx<AppendScene>) -> El {
    visible_tail_layout(&s.tail, None)
}

#[test]
fn unchanged_build_between_drawn_frames_preserves_upload_prefix_without_stream_mismatch() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (320u32, 240u32);
    let vp = (320.0, 240.0);
    let dt = 1.0 / 60.0;

    let mut rt_fast = Runtime::new(
        AppendScene { tail: LiveText::new("v0") },
        visible_append_view,
        vp,
        Env::new(true, 1.0),
    );
    let mut rt_ref = Runtime::new(
        AppendScene { tail: LiveText::new("v0") },
        visible_append_view,
        vp,
        Env::new(true, 1.0),
    );
    rt_fast.set_paint_keep_strict(true);
    rt_ref.set_paint_keep_strict(true);

    let mut fast = Renderer::new(device, OFFSCREEN_FORMAT);
    fast.attach_gpu(&gpu);
    let mut ref_r = Renderer::new(device, OFFSCREEN_FORMAT);
    ref_r.attach_gpu(&gpu);
    let fast_target = Offscreen::new(device, size.0, size.1);
    let ref_target = Offscreen::new(device, size.0, size.1);

    let render_fast = |rt: &mut Runtime<AppendScene>, renderer: &mut Renderer| -> UploadPrefixStats {
        renderer.set_strict_upload_prefix_check(true);
        renderer.reset_upload_prefix_stats();
        renderer.set_fade_stops(rt.fade_stops());
        let proof = rt.upload_prefix_proof();
        let paint = rt.paint_count();
        let len = rt.instances.len();
        rt.core_mut().note_upload_prefix_submitted(paint, proof, len);
        let inst = rt.instances.clone();
        renderer.next_instances_with_prefix(paint, None, proof, &inst);
        renderer.prepare_ui(device, queue, &mut rt.text.atlas, &inst, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &fast_target.view, [0.0, 0.0, 0.0, 1.0]);
        fast_target.copy(&mut enc);
        renderer.submit(queue, enc);
        renderer.upload_prefix_stats()
    };

    let render_ref = |rt: &mut Runtime<AppendScene>, renderer: &mut Renderer| {
        renderer.set_fade_stops(rt.fade_stops());
        renderer.uploads.forget_instances();
        let inst = rt.instances.clone();
        renderer.prepare_ui(device, queue, &mut rt.text.atlas, &inst, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &ref_target.view, [0.0, 0.0, 0.0, 1.0]);
        ref_target.copy(&mut enc);
        renderer.submit(queue, enc);
    };

    // Frame 0 (seed) and Frame 1 (warm): drawn and submitted to Renderer.
    rt_fast.frame(0.0);
    rt_ref.frame(0.0);
    let _ = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);

    rt_fast.state.tail.set("v1");
    rt_ref.state.tail.set("v1");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    let warm = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert_eq!(warm.prefix_hits, 1);

    // Two consecutive Unchanged builds (advancing paint_count and rebuilding instances identically,
    // then skipping Renderer::prepare_ui just like WindowFrame::handle_unchanged).
    let uploaded_snapshot = rt_fast.instances.clone();
    for step in 0..2 {
        let paints_before = rt_fast.paint_count();
        rt_fast.core_mut().clear_idle_stamp_for_test();
        rt_fast.frame(dt);
        assert!(
            rt_fast.paint_count() > paints_before,
            "unchanged step {step}: must exercise full build()"
        );
        assert!(
            same(&rt_fast.instances, &uploaded_snapshot),
            "unchanged step {step}: rebuilt instances must match uploaded frame"
        );
        rt_fast.core_mut().restore_unchanged_upload_prefix();
    }

    // Next drawn frame must hit UploadPrefixProof with 0 StreamOrPaintMismatch rejections.
    rt_fast.state.tail.set("v2");
    rt_ref.state.tail.set("v2");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    let after = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert_eq!(
        (
            after.prefix_hits,
            after.prefix_fallbacks,
            after.reject_reasons.stream_or_paint_mismatch,
        ),
        (1, 0, 0),
        "drawn frame after Unchanged builds must not trip StreamOrPaintMismatch"
    );
    assert_eq!(
        fast_target.read(device),
        ref_target.read(device),
        "drawn frame after Unchanged builds must match reference render bit-for-bit"
    );
}

#[test]
fn append_only_image_shelf_write_hits_prefix_while_resize_and_eviction_reject() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (320u32, 240u32);
    let vp = (320.0, 240.0);
    let dt = 1.0 / 60.0;

    struct ImageScene {
        badge: crate::pixels::Pixels,
        tail: LiveText,
    }

    fn image_view(s: &ImageScene, _: &mut Cx<ImageScene>) -> El {
        visible_tail_layout(&s.tail, Some(&s.badge))
    }

    let badge_rgba = [40u8, 180, 240, 255].repeat(16 * 16);
    let badge_fast = crate::pixels::Pixels::from_rgba(16, 16, badge_rgba.clone());
    let badge_ref = crate::pixels::Pixels::from_rgba(16, 16, badge_rgba);
    let mut rt_fast = Runtime::new(
        ImageScene { badge: badge_fast, tail: LiveText::new("v0") },
        image_view,
        vp,
        Env::new(true, 1.0),
    );
    let mut rt_ref = Runtime::new(
        ImageScene { badge: badge_ref, tail: LiveText::new("v0") },
        image_view,
        vp,
        Env::new(true, 1.0),
    );
    rt_fast.set_paint_keep_strict(true);
    rt_ref.set_paint_keep_strict(true);

    let mut fast = Renderer::new(device, OFFSCREEN_FORMAT);
    fast.attach_gpu(&gpu);
    let mut ref_r = Renderer::new(device, OFFSCREEN_FORMAT);
    ref_r.attach_gpu(&gpu);
    let fast_target = Offscreen::new(device, size.0, size.1);
    let ref_target = Offscreen::new(device, size.0, size.1);

    let render_fast = |rt: &mut Runtime<ImageScene>, renderer: &mut Renderer| -> UploadPrefixStats {
        renderer.set_strict_upload_prefix_check(true);
        renderer.reset_upload_prefix_stats();
        renderer.set_fade_stops(rt.fade_stops());
        renderer.upload_images(device, queue, &mut rt.images);
        let proof = rt.upload_prefix_proof();
        let inst = rt.instances.clone();
        renderer.next_instances_with_prefix(rt.paint_count(), None, proof, &inst);
        renderer.prepare_ui(device, queue, &mut rt.text.atlas, &inst, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &fast_target.view, [0.0, 0.0, 0.0, 1.0]);
        fast_target.copy(&mut enc);
        renderer.submit(queue, enc);
        renderer.upload_prefix_stats()
    };

    let render_ref = |rt: &mut Runtime<ImageScene>, renderer: &mut Renderer| {
        renderer.set_fade_stops(rt.fade_stops());
        renderer.uploads.forget_instances();
        renderer.upload_images(device, queue, &mut rt.images);
        let inst = rt.instances.clone();
        renderer.prepare_ui(device, queue, &mut rt.text.atlas, &inst, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &ref_target.view, [0.0, 0.0, 0.0, 1.0]);
        ref_target.copy(&mut enc);
        renderer.submit(queue, enc);
    };

    // Seed frame 0 and warm frame 1.
    rt_fast.frame(0.0);
    rt_ref.frame(0.0);
    let _ = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert_eq!(rt_fast.images.pages.len(), 1);
    let page0_height = rt_fast.images.pages[0].height;

    rt_fast.state.tail.set("v1");
    rt_ref.state.tail.set("v1");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    assert_eq!(render_fast(&mut rt_fast, &mut fast).prefix_hits, 1);
    render_ref(&mut rt_ref, &mut ref_r);

    // 1. Append-only fresh shelf sprite write on existing page 0 advances `image_content_gen`
    //    without bumping `image_structural_gen`, so UploadPrefixProof HITS cleanly.
    let content_before = fast.layers.image_content_gen;
    let struct_before = fast.layers.image_structural_gen;
    let sprite2 = crate::pixels::Pixels::from_rgba(32, 32, [90u8, 220, 110, 255].repeat(32 * 32));
    rt_fast.state.tail.set("v2");
    rt_ref.state.tail.set("v2");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    assert!(rt_fast.images.place(&sprite2, [32.0, 32.0]).is_some());
    assert_eq!(rt_fast.images.pages.len(), 1);
    assert_eq!(rt_fast.images.pages[0].height, page0_height);
    let append_stats = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert!(
        fast.layers.image_content_gen > content_before,
        "append-only shelf write must advance image_content_gen for cached layers"
    );
    assert_eq!(
        fast.layers.image_structural_gen, struct_before,
        "append-only shelf write must preserve image_structural_gen"
    );
    assert_eq!(
        (
            append_stats.prefix_hits,
            append_stats.prefix_fallbacks,
            append_stats.reject_reasons.image_epoch_changed,
        ),
        (1, 0, 0),
        "append-only shelf write must not trip RejectReason::ImageEpochChanged"
    );
    assert_eq!(
        fast_target.read(device),
        ref_target.read(device),
        "append-only image shelf hit must match reference render bit-for-bit"
    );

    // 2. Append-only shelf page-0 height growth (> page0_height rows) preserves existing `0..old_h`
    //    texel UVs: `image_structural_gen` stays unchanged, `UploadPrefix` hits, and output matches
    //    the reference render bit-for-bit.
    let struct_before_grow = fast.layers.image_structural_gen;
    let tall_h = page0_height + 40;
    let big_sprite =
        crate::pixels::Pixels::from_rgba(64, tall_h, [200u8, 80, 220, 255].repeat((64 * tall_h) as usize));
    rt_fast.state.tail.set("v3");
    rt_ref.state.tail.set("v3");
    rt_fast.frame(dt);
    rt_ref.frame(dt);
    assert!(rt_fast.images.place(&big_sprite, [64.0, tall_h as f32]).is_some());
    assert!(
        rt_fast.images.pages[0].height > page0_height,
        "placing taller sprite must grow shelf page 0"
    );
    let grow_stats = render_fast(&mut rt_fast, &mut fast);
    render_ref(&mut rt_ref, &mut ref_r);
    assert_eq!(
        fast.layers.image_structural_gen, struct_before_grow,
        "append-only shelf page height growth must preserve image_structural_gen"
    );
    assert_eq!(
        (
            grow_stats.prefix_hits,
            grow_stats.prefix_fallbacks,
            grow_stats.reject_reasons.image_epoch_changed,
        ),
        (1, 0, 0),
        "append-only shelf page height growth must hit UploadPrefix without ImageEpochChanged"
    );
    assert_eq!(
        fast_target.read(device),
        ref_target.read(device),
        "append-only shelf page height growth hit must match reference render bit-for-bit"
    );

    // 3. Page eviction / shrink prune (`rest()` + `prune_images()`) MUST bump
    //    `image_structural_gen` and fail closed with `RejectReason::ImageEpochChanged`.
    rt_fast.state.tail.set("v4");
    rt_fast.frame(dt);
    assert_eq!(render_fast(&mut rt_fast, &mut fast).prefix_hits, 1);
    rt_fast.state.tail.set("v41");
    rt_fast.frame(dt);
    assert_eq!(render_fast(&mut rt_fast, &mut fast).prefix_hits, 1);
    let struct_before_prune = fast.layers.image_structural_gen;
    rt_fast.images.rest();
    assert_eq!(
        rt_fast.images.pages[0].height, page0_height,
        "at-rest eviction of unshown big_sprite must shrink shelf page 0 back to start rows"
    );
    assert!(fast.prune_images(&rt_fast.images));
    assert!(
        fast.layers.image_structural_gen > struct_before_prune,
        "prune_images eviction must advance image_structural_gen"
    );
    rt_fast.state.tail.set("v5");
    rt_fast.frame(dt);
    let prune_stats = render_fast(&mut rt_fast, &mut fast);
    assert_eq!(
        (
            prune_stats.prefix_hits,
            prune_stats.prefix_fallbacks,
            prune_stats.reject_reasons.image_epoch_changed,
        ),
        (0, 1, 1),
        "pruning resized/evicted image pages must fail closed with RejectReason::ImageEpochChanged"
    );
}
