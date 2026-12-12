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
        .children((0..72).map(|i| {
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
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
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
    rt_fast.frame(dt);
    assert_eq!(render_fast(&mut rt_fast, &mut fast).prefix_hits, 1);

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