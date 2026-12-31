//! Windows DX12 WARP regression test for spatially tagged passes (`anomalyco/rune#11521`).
//!
//! Covers:
//! 1. Frame 1 non-LCD chunk mode (`prepare_chunks`, automatic pinned preparation).
//! 2. Chunk mode with `Lcd::Built` (`lcd_frame == true`), asserting a real Windfoil
//!    `LcdOutlineGlyph`'s (`border[3] = OUTLINE_MODE_RGB`) own rendered pixels.
//! 3. Chunk mode with `lcd.atlas() == None` (`PINNED_SLOT_GLYPH` fallback).
//! 4. Flat mode (`prepare_ui`) with `Lcd::Built`, plus same-format non-additive offscreen layer
//!    containing a tagged `LcdGlyph` when window `lcd_atlas` is ready and `PINNED_SLOT_GLYPH` is
//!    unavailable (pass-level LCD readiness).
//! 5. Identity-only spatial table (`set_spatial_nodes(&[])` with `spatial_id = 1` instances).
//! 6. Compiler-free CPU-flatten fallback on `Gradient`/`Inset` (`RunKind::Other`), subsequent
//!    `set_spatial_nodes()` offset update without re-preparing (verifying shifted pixels and exact
//!    48 B dirty staging), and non-sticky Classic compilation once the WGSL compiler is available.
//! 7a. Standalone extra-format (`add_format`) flattening — both before `prepare` and after
//!     `prepare` (`prepare_ui` and `prepare_chunks` -> `add_format` -> `draw_range`).
//! 7b. Standalone additive `Blend::PlusLighter` layer flattening (no extra formats registered).
//! 8. Genuine DXBC-disabled runtime WGSL (`dxbc::with_dxbc_enabled(false)` verifying
//!    `rune_gpu::lookup_builtin_dxbc` returns `None`, plus `compile_subpixel_now`):
//!    8a. Classic-compatible (`Rect` + `AtlasGlyph` + `Gradient`) uses compiled Classic without
//!        flattening.
//!    8b. Tagged `Gradient` + **untagged** real `LcdOutlineGlyph` (without `PINNED_SLOT_GLYPH`)
//!        CPU-flattens so the untagged outline glyph retains its rendered pixels (chunk & flat).
//!    8c. Tagged `LcdOutlineGlyph` + `LcdGlyph` rows CPU-flatten and render cleanly under
//!        `compile_subpixel_now`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;
use rune_paint::{
    Blend, Instance, KIND_GLYPH, KIND_GRADIENT, KIND_INSET, KIND_RECT, LayerSpec, NO_CLIP,
    SpatialNode, shader_consts,
};

use super::draw::RunKind;
use super::pipelines::cache::UberKey;
use super::{DrawChunkRef, Gpu, Offscreen, Renderer, dxbc, variant};
use crate::text::{FontSmoothing, TextSystem, outline};
use crate::{Icon, TextStyle};

const SOLID_ICON: Icon = Icon {
    name: "warp_spatial_lcd_solid",
    view: 16.0,
    body: r#"<rect x="0" y="0" width="16" height="16" fill="currentColor"/>"#,
};

const CLEAR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const WIDTH: u32 = 340;
const HEIGHT: u32 = 460;
const HEADER_H: f32 = 36.0;
const ROW_COUNT: usize = 12;

fn rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn gray_glyph(x: f32, y: f32, uv: [f32; 2], page: f32) -> Instance {
    Instance {
        rect: [x, y, 16.0, 16.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_GLYPH, page, 1.0],
        uv: [uv[0], uv[1], 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn lcd_glyph(x: f32, y: f32, uv: [f32; 2], page: f32) -> Instance {
    Instance {
        rect: [x, y, 5.0, 16.0],
        radii: [1.0, 0.0, 0.0, 0.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_GLYPH, page, 1.0],
        uv: [uv[0], uv[1], 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn seed_text_with_outline(lcd: bool) -> (TextSystem, [f32; 2], f32, Instance) {
    let mut text = TextSystem::default();
    text.set_respect_user_font_smoothing(false);
    text.atlas.outlines.set_support(outline::Support::Drawn);
    text.set_font_smoothing(FontSmoothing::WindfoilRgb);
    text.set_emit(outline::Emit::Outline);
    text.begin_frame();
    let q = text.icon_quad(&SOLID_ICON, 16, [0.0, 0.0]).expect("solid icon mask");
    let mut quads = Vec::new();
    let y_out = HEADER_H + 8.0 + ROW_COUNT as f32 * 30.0;
    text.glyphs("M", TextStyle::new(18.0, 700.0), 1.0, [68.0, y_out + 14.0], &mut quads);
    let oq = quads.into_iter().find(|gq| gq.outline.is_some()).expect("real Windfoil outline glyph");
    let o = oq.outline.expect("outline payload");
    let outline_inst = Instance {
        rect: oq.rect,
        radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [
            o.record as f32,
            o.hint as f32,
            o.radius,
            shader_consts::OUTLINE_MODE_RGB as f32,
        ],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    assert!(outline_inst.radii[3] > 0.0, "outline glyph must set radii[3] > 0");
    assert!(outline_inst.is_lcd_glyph(), "outline glyph with OUTLINE_MODE_RGB must be LCD");
    assert_eq!(RunKind::of(&outline_inst), RunKind::LcdOutlineGlyph);
    text.atlas.lcd = lcd;
    text.atlas.lcd_wanted = lcd;
    (text, q.atlas_uv(), q.atlas_page() as f32, outline_inst)
}

fn draw_once(gpu: &Gpu, renderer: &Renderer, target: &Offscreen) -> Vec<u8> {
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, CLEAR);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

fn draw_range_once(
    gpu: &Gpu,
    renderer: &Renderer,
    target: &Offscreen,
    format: rune_gpu::TextureFormat,
    count: u32,
) -> Vec<u8> {
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc);
    {
        let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    }),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        renderer.draw_range(&mut pass, format, 0..count);
    }
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

fn pixel(buf: &[u8], x: usize, y: usize) -> &[u8] {
    let off = (y * WIDTH as usize + x) * 4;
    &buf[off..off + 4]
}

fn dark_count(buf: &[u8], x0: usize, y0: usize, x1: usize, y1: usize) -> usize {
    let mut n = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let px = pixel(buf, x, y);
            if px[0] < 220 || px[1] < 220 || px[2] < 220 {
                n += 1;
            }
        }
    }
    n
}

fn outline_dark_count(pixels: &[u8], outline_rect: [f32; 4]) -> usize {
    let ox0 = (outline_rect[0].floor().max(0.0) as usize).min(WIDTH as usize - 1);
    let oy0 = (outline_rect[1].floor().max(0.0) as usize).min(HEIGHT as usize - 1);
    let ox1 = ((outline_rect[0] + outline_rect[2]).ceil().max(1.0) as usize).min(WIDTH as usize);
    let oy1 = ((outline_rect[1] + outline_rect[3]).ceil().max(1.0) as usize).min(HEIGHT as usize);
    dark_count(pixels, ox0, oy0, ox1, oy1)
}

fn assert_base_rows_painted(label: &str, pixels: &[u8], reference: &[u8]) {
    assert_eq!(pixel(pixels, 10, 10), pixel(reference, 10, 10), "{label}: header mismatch");
    for row in 0..ROW_COUNT {
        let y0 = (HEADER_H as usize) + 8 + row * 30;
        let mut magenta_px = 0usize;
        for y in y0 + 2..y0 + 12 {
            for x in 14..24usize {
                let px = pixel(pixels, x, y);
                assert_eq!(
                    px,
                    pixel(reference, x, y),
                    "{label}: row {row} swatch ({x},{y}) diverged from Classic reference",
                );
                if px[0] > 200 && px[1] < 40 && px[2] > 200 {
                    magenta_px += 1;
                }
            }
        }
        assert!(magenta_px >= 80, "{label}: row {row} magenta swatch blank ({magenta_px} px)");
        let glyph_px = dark_count(pixels, 34, y0 + 2, 80, y0 + 14);
        assert!(glyph_px >= 20, "{label}: row {row} LCD glyph text blank ({glyph_px} px)");
    }
}

fn assert_outline_row_painted(label: &str, pixels: &[u8], outline_rect: [f32; 4]) {
    let y0 = (HEADER_H as usize) + 8 + ROW_COUNT * 30;
    let mut swatch_px = 0usize;
    for y in y0 + 2..y0 + 12 {
        for x in 14..24usize {
            let px = pixel(pixels, x, y);
            if px[0] > 200 && px[1] < 40 && px[2] > 200 {
                swatch_px += 1;
            }
        }
    }
    let left_px = dark_count(pixels, 34, y0 + 2, 64, y0 + 14);
    let outline_px = outline_dark_count(pixels, outline_rect);
    let right_px = dark_count(pixels, 92, y0 + 2, 122, y0 + 14);
    assert!(swatch_px >= 80, "{label}: outline row swatch blank ({swatch_px} px)");
    assert!(left_px >= 10, "{label}: outline row left LCD glyphs blank ({left_px} px)");
    assert!(outline_px >= 10, "{label}: real LcdOutlineGlyph pixels blank ({outline_px} px)");
    assert!(right_px >= 10, "{label}: outline row right LCD glyphs blank ({right_px} px)");
}

fn open_warp() -> Gpu {
    let (gpu, (), ()) = Gpu::try_software_setup_on(
        Gpu::instance(),
        (),
        rune_gpu::Features::DUAL_SOURCE_BLENDING,
        |_| None,
        |_, _| Ok(()),
    )
    .expect("Windows DX12 must expose WARP for software fallback");
    let info = gpu.device.adapter_info();
    assert!(rune_gpu::present_policy::is_dx12_warp(&info), "expected DX12 WARP, got {info:?}");
    assert_eq!(rune_gpu::present_policy::whole_frames_reason(&info), Some("dx12 warp"));
    assert!(
        gpu.device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING),
        "Windows DX12 WARP must expose DUAL_SOURCE_BLENDING",
    );
    gpu
}

#[test]
fn warp_spatial_lcd_mixed_rows_paint_non_blank() {
    rune_render_fx::layers::register_layer_effects();
    let gpu = open_warp();

    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let extra_fmt = rune_gpu::TextureFormat::Bgra8UnormSrgb;
    let size = (WIDTH, HEIGHT);
    let target = Offscreen::with_format(&gpu.device, WIDTH, HEIGHT, format);
    let target_extra = Offscreen::with_format(&gpu.device, WIDTH, HEIGHT, extra_fmt);

    let (mut text_ref, uv, page, outline_inst) = seed_text_with_outline(false);
    let (mut text_f1, _, _, _) = seed_text_with_outline(false);
    let (mut text_lcd, _, _, _) = seed_text_with_outline(true);
    let (mut text_flat, _, _, _) = seed_text_with_outline(true);
    let (mut text_id, _, _, _) = seed_text_with_outline(false);
    let outline_rect = outline_inst.rect;

    let header = vec![
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
        rect(0.0, 0.0, WIDTH as f32, HEADER_H, [0.8, 0.867, 1.0, 1.0]),
    ];
    let mut base_rows = Vec::new();
    for i in 0..ROW_COUNT {
        let y = HEADER_H + 8.0 + i as f32 * 30.0;
        base_rows.push(rect(12.0, y, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1));
        let count = if i % 2 == 0 { 4 } else { 5 };
        for g in 0..count {
            base_rows.push(lcd_glyph(34.0 + g as f32 * 8.0, y, uv, page).with_spatial_id(1));
        }
    }
    let mut rows = base_rows.clone();
    let y_out = HEADER_H + 8.0 + ROW_COUNT as f32 * 30.0;
    rows.push(rect(12.0, y_out, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1));
    for g in 0..4 {
        rows.push(lcd_glyph(34.0 + g as f32 * 7.0, y_out, uv, page).with_spatial_id(1));
    }
    rows.push(outline_inst.with_spatial_id(1));
    for g in 0..4 {
        rows.push(lcd_glyph(92.0 + g as f32 * 7.0, y_out, uv, page).with_spatial_id(1));
    }

    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [0.0, 0.0],
            opacity: 1.0,
            meta: 0,
            clip: [0.0, HEADER_H, WIDTH as f32, HEIGHT as f32],
            fade: [0; 4],
        },
    ];
    let refs = [
        DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 0, instances: &header },
        DrawChunkRef { chunk_id: 2, revision: 1, spatial_id: 1, instances: &rows },
    ];
    let base_refs = [
        DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 0, instances: &header },
        DrawChunkRef { chunk_id: 2, revision: 1, spatial_id: 1, instances: &base_rows },
    ];

    let mut r_ref = Renderer::try_new_classic(&gpu.device, format).expect("classic renderer");
    r_ref.set_srgb_blend(true);
    r_ref.set_compact_glyphs_enabled(false);
    r_ref.prepare_chunks(&gpu.device, &gpu.queue, &mut text_ref.atlas, &nodes, &base_refs, size);
    let px_ref = draw_once(&gpu, &r_ref, &target);

    let make_windfoil = |dev: &rune_gpu::Device| {
        let mut r = Renderer::try_create(dev, format, false).expect("windfoil renderer");
        r.set_srgb_blend(true);
        r.set_compact_glyphs_enabled(false);
        assert!(r.is_software_adapter());
        r
    };

    // 1. Frame 1 non-LCD chunk mode: no manual `start_pinned` / `wait_pinned`.
    let mut r_f1 = make_windfoil(&gpu.device);
    r_f1.prepare_chunks(&gpu.device, &gpu.queue, &mut text_f1.atlas, &nodes, &refs, size);
    assert!(r_f1.pinned.is_some());
    assert_eq!(r_f1.warp_spatial_flatten_count(), 0);
    let px_f1 = draw_once(&gpu, &r_f1, &target);
    assert_base_rows_painted("chunk_frame1_non_lcd", &px_f1, &px_ref);
    assert_outline_row_painted("chunk_frame1_non_lcd", &px_f1, outline_rect);

    // 2. Chunk mode with `Lcd::Built` (`lcd_frame == true`) including real `LcdOutlineGlyph`.
    let mut r_lcd = make_windfoil(&gpu.device);
    r_lcd.prepare_chunks(&gpu.device, &gpu.queue, &mut text_lcd.atlas, &nodes, &refs, size);
    r_lcd.wait_lcd();
    r_lcd.prepare_chunks(&gpu.device, &gpu.queue, &mut text_lcd.atlas, &nodes, &refs, size);
    assert!(r_lcd.lcd_frame);
    assert!(!r_lcd.async_pipelines_pending());
    assert!(r_lcd.lcd.atlas().is_some());
    assert!(matches!(r_lcd.lcd, variant::Lcd::Built { warp_avoid_spatial_uber: true, .. }));
    let px_lcd = draw_once(&gpu, &r_lcd, &target);
    assert_base_rows_painted("chunk_lcd_built", &px_lcd, &px_ref);
    assert_outline_row_painted("chunk_lcd_built", &px_lcd, outline_rect);

    // 3. Chunk mode with `lcd.atlas() == None` (`PINNED_SLOT_GLYPH` fallback).
    if let Some(uber) = r_lcd.lcd.uber().cloned() {
        r_lcd.lcd = variant::Lcd::Built { uber, atlas: None, warp_avoid_spatial_uber: true };
        let px_na = draw_once(&gpu, &r_lcd, &target);
        assert_base_rows_painted("chunk_lcd_no_atlas", &px_na, &px_ref);
        assert_outline_row_painted("chunk_lcd_no_atlas", &px_na, outline_rect);
    }

    // 4a. Flat mode (`prepare_ui`) with `Lcd::Built`.
    let mut all = Vec::with_capacity(header.len() + rows.len());
    all.extend_from_slice(&header);
    all.extend_from_slice(&rows);
    let mut r_flat = make_windfoil(&gpu.device);
    r_flat.set_spatial_nodes(&nodes);
    r_flat.prepare_ui(&gpu.device, &gpu.queue, &mut text_flat.atlas, &all, size);
    r_flat.wait_lcd();
    r_flat.set_spatial_nodes(&nodes);
    r_flat.prepare_ui(&gpu.device, &gpu.queue, &mut text_flat.atlas, &all, size);
    assert!(r_flat.lcd_frame);
    assert!(r_flat.lcd.atlas().is_some());
    let px_flat = draw_once(&gpu, &r_flat, &target);
    assert_base_rows_painted("flat_lcd_built", &px_flat, &px_ref);
    assert_outline_row_painted("flat_lcd_built", &px_flat, outline_rect);

    // 4b. Pass-level LCD readiness: same-format non-additive offscreen layer containing a tagged
    //     `LcdGlyph` when window `lcd_atlas` is ready and `PINNED_SLOT_GLYPH` is unavailable.
    let mut layer_untagged = vec![
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
        Instance::begin_layer(
            [0.0, HEADER_H, WIDTH as f32, 80.0],
            NO_CLIP,
            LayerSpec { opacity: 0.9, ..LayerSpec::default() },
        ),
    ];
    let mut layer_tagged = layer_untagged.clone();
    for g in 0..4 {
        let inst = lcd_glyph(34.0 + g as f32 * 8.0, HEADER_H + 16.0, uv, page);
        layer_untagged.push(inst);
        layer_tagged.push(inst.with_spatial_id(1));
    }
    layer_untagged.push(Instance::end_layer());
    layer_tagged.push(Instance::end_layer());
    let mut r_layer_ref = make_windfoil(&gpu.device);
    let mut text_lref = seed_text_with_outline(true).0;
    r_layer_ref.set_spatial_nodes(&[]);
    r_layer_ref.prepare_ui(&gpu.device, &gpu.queue, &mut text_lref.atlas, &layer_untagged, size);
    let px_layer_ref = draw_once(&gpu, &r_layer_ref, &target);
    let mut r_layer = make_windfoil(&gpu.device);
    let mut text_layer = seed_text_with_outline(true).0;
    r_layer.set_spatial_nodes(&nodes);
    r_layer.prepare_ui(&gpu.device, &gpu.queue, &mut text_layer.atlas, &layer_tagged, size);
    r_layer.wait_lcd();
    r_layer.set_spatial_nodes(&nodes);
    r_layer.prepare_ui(&gpu.device, &gpu.queue, &mut text_layer.atlas, &layer_tagged, size);
    assert!(r_layer.lcd_frame && r_layer.lcd.atlas().is_some());
    if let Some(p) = &mut r_layer.pinned {
        p[variant::PINNED_SLOT_GLYPH] = None;
    }
    let flat_before_layer = r_layer.warp_spatial_flatten_count();
    r_layer.set_spatial_nodes(&nodes);
    r_layer.prepare_ui(&gpu.device, &gpu.queue, &mut text_layer.atlas, &layer_tagged, size);
    assert_eq!(
        r_layer.warp_spatial_flatten_count(),
        flat_before_layer + 1,
        "offscreen layer LcdGlyph without PINNED_SLOT_GLYPH must not rely on window lcd_atlas",
    );
    let px_layer = draw_once(&gpu, &r_layer, &target);
    let l_dark = dark_count(&px_layer, 34, HEADER_H as usize + 18, 66, HEADER_H as usize + 30);
    assert!(l_dark >= 20, "offscreen layer LcdGlyph blank ({l_dark} px)");
    assert_eq!(px_layer, px_layer_ref, "offscreen layer LcdGlyph diverged from untagged reference");

    // 5. Identity-only spatial table (`set_spatial_nodes(&[])` with `spatial_id = 1` instances).
    let mut r_id = make_windfoil(&gpu.device);
    r_id.set_spatial_nodes(&[]);
    assert!(!r_id.has_active_spatial_nodes());
    r_id.prepare_ui(&gpu.device, &gpu.queue, &mut text_id.atlas, &all, size);
    assert!(!r_id.has_active_spatial_nodes());
    let px_id = draw_once(&gpu, &r_id, &target);
    assert_base_rows_painted("flat_identity_only_spatial", &px_id, &px_ref);
    assert_outline_row_painted("flat_identity_only_spatial", &px_id, outline_rect);

    // 6. Compiler-free CPU-flatten fallback on `Gradient`/`Inset` + `set_spatial_nodes()` without
    //    `prepare` + non-sticky Classic compilation once the WGSL compiler is available.
    let nodes_off = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [10.0, 6.0],
            opacity: 1.0,
            meta: 0,
            clip: [0.0, HEADER_H, WIDTH as f32, HEIGHT as f32],
            fade: [0; 4],
        },
    ];
    let grad_inst = Instance {
        rect: [20.0, 60.0, 24.0, 24.0],
        fill: [1.0, 0.0, 0.0, 1.0],
        border: [0.0, 0.0, 1.0, 1.0],
        params: [0.0, KIND_GRADIENT, 0.0, 1.0],
        uv: [1.0, 0.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
    .with_spatial_id(1);
    let other_row = vec![
        grad_inst,
        Instance {
            rect: [60.0, 60.0, 24.0, 24.0],
            fill: [0.0, 0.0, 0.0, 0.9],
            params: [0.0, KIND_INSET, 4.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1),
    ];
    let refs_other = [
        DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 0, instances: &header },
        DrawChunkRef { chunk_id: 3, revision: 1, spatial_id: 1, instances: &other_row },
    ];
    r_ref.prepare_chunks(&gpu.device, &gpu.queue, &mut text_ref.atlas, &nodes_off, &refs_other, size);
    let px_other_ref = draw_once(&gpu, &r_ref, &target);

    r_f1.set_warp_force_no_wgsl_compiler(true);
    r_f1.prepare_chunks(&gpu.device, &gpu.queue, &mut text_f1.atlas, &nodes_off, &refs_other, size);
    assert_eq!(r_f1.warp_spatial_flatten_count(), 1, "compiler-free Other must CPU-flatten");
    assert!(!r_f1.has_warp_classic_general(), "must not cache Classic when compiler absent");
    let px_other_flat = draw_once(&gpu, &r_f1, &target);
    assert_eq!(pixel(&px_other_flat, 42, 78), pixel(&px_other_ref, 42, 78), "flat gradient mismatch");
    assert_ne!(pixel(&px_other_flat, 42, 78), &[255, 255, 255, 255], "flat gradient blank");
    assert_eq!(pixel(&px_other_flat, 72, 68), pixel(&px_other_ref, 72, 68), "flat inset mismatch");

    // 6b. Updating `set_spatial_nodes()` without another `prepare` must re-flatten and shift pixels.
    let mut nodes_moved = nodes_off;
    nodes_moved[1].offset = [40.0, 26.0];
    let sp_bytes_before = r_f1.uploads.spatial_write_bytes;
    r_f1.set_spatial_nodes(&nodes_moved);
    assert_eq!(r_f1.uploads.spatial_write_bytes - sp_bytes_before, 48, "single-slot dirty staging");
    assert_eq!(r_f1.warp_spatial_flatten_count(), 2, "set_spatial_nodes must re-flatten");
    let px_moved = draw_once(&gpu, &r_f1, &target);
    assert_eq!(pixel(&px_moved, 42, 78), &[255, 255, 255, 255], "old gradient spot must clear");
    assert_eq!(pixel(&px_moved, 72, 98), pixel(&px_other_ref, 42, 78), "moved gradient mismatch");
    // Unchanged `set_spatial_nodes` is a no-op.
    r_f1.set_spatial_nodes(&nodes_moved);
    assert_eq!(r_f1.warp_spatial_flatten_count(), 2, "unchanged spatial table must not re-flatten");

    // 6c. Re-enabling WGSL compiler compiles Classic (proving absence was not cached).
    crate::gpu::register_wgsl_compiler();
    r_f1.set_warp_force_no_wgsl_compiler(false);
    r_f1.prepare_chunks(&gpu.device, &gpu.queue, &mut text_f1.atlas, &nodes_off, &refs_other, size);
    assert!(r_f1.has_warp_classic_general(), "Classic must compile once WGSL compiler is available");
    assert_eq!(r_f1.warp_spatial_flatten_count(), 2, "must not re-flatten once Classic is built");
    let px_other_cls = draw_once(&gpu, &r_f1, &target);
    assert_eq!(pixel(&px_other_cls, 42, 78), pixel(&px_other_ref, 42, 78), "classic gradient mismatch");

    // 7a. Standalone extra format (`add_format`) — before AND after `prepare` (flat & chunked),
    //     with NO additive layer.
    let rect_only = vec![
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
        rect(12.0, 44.0, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1),
    ];
    let mut r_pre_extra = make_windfoil(&gpu.device);
    r_pre_extra.add_format(&gpu.device, extra_fmt);
    let mut text_pe = seed_text_with_outline(false).0;
    r_pre_extra.set_spatial_nodes(&nodes);
    r_pre_extra.prepare_ui(&gpu.device, &gpu.queue, &mut text_pe.atlas, &rect_only, size);
    assert_eq!(r_pre_extra.warp_spatial_flatten_count(), 1, "pre-prepare add_format must flatten");
    let px_pe = draw_range_once(&gpu, &r_pre_extra, &target_extra, extra_fmt, rect_only.len() as u32);
    assert_eq!(pixel(&px_pe, 18, 50), &[255, 0, 255, 255], "pre-prepare extra format blank");

    // Post-prepare `add_format` on flat `prepare_ui`.
    let mut r_post_flat = make_windfoil(&gpu.device);
    let mut text_pf = seed_text_with_outline(false).0;
    r_post_flat.set_spatial_nodes(&nodes_off);
    r_post_flat.prepare_ui(&gpu.device, &gpu.queue, &mut text_pf.atlas, &rect_only, size);
    assert_eq!(r_post_flat.warp_spatial_flatten_count(), 0);
    r_post_flat.add_format(&gpu.device, extra_fmt);
    assert_eq!(r_post_flat.warp_spatial_flatten_count(), 1, "post-prepare flat add_format must flatten");
    let px_pf = draw_range_once(&gpu, &r_post_flat, &target_extra, extra_fmt, rect_only.len() as u32);
    assert_eq!(pixel(&px_pf, 28, 56), &[255, 0, 255, 255], "post-prepare flat extra format blank");

    // Post-prepare `add_format` on chunked `prepare_chunks`.
    let mut r_post_chunk = make_windfoil(&gpu.device);
    let mut text_pc = seed_text_with_outline(false).0;
    let rect_chunk = [rect(12.0, 44.0, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1)];
    let rect_refs = [
        DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 0, instances: &header },
        DrawChunkRef { chunk_id: 2, revision: 1, spatial_id: 1, instances: &rect_chunk },
    ];
    r_post_chunk.prepare_chunks(&gpu.device, &gpu.queue, &mut text_pc.atlas, &nodes_off, &rect_refs, size);
    assert_eq!(r_post_chunk.warp_spatial_flatten_count(), 0);
    r_post_chunk.add_format(&gpu.device, extra_fmt);
    assert_eq!(r_post_chunk.warp_spatial_flatten_count(), 1, "post-prepare chunk add_format must flatten");
    let px_pc = draw_range_once(
        &gpu,
        &r_post_chunk,
        &target_extra,
        extra_fmt,
        (header.len() + rect_chunk.len()) as u32,
    );
    assert_eq!(pixel(&px_pc, 28, 56), &[255, 0, 255, 255], "post-prepare chunk extra format blank");

    // 7b. Standalone additive `Blend::PlusLighter` layer (NO `add_format` registered).
    let mut r_add = make_windfoil(&gpu.device);
    assert!(r_add.extra.is_empty());
    let mut text_add = seed_text_with_outline(false).0;
    let add_scene = vec![
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, [0.0, 0.0, 0.0, 1.0]),
        Instance::begin_layer(
            [10.0, 40.0, 80.0, 80.0],
            NO_CLIP,
            LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
        ),
        rect(12.0, 44.0, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1),
        Instance::end_layer(),
    ];
    r_add.set_spatial_nodes(&nodes);
    r_add.prepare_ui(&gpu.device, &gpu.queue, &mut text_add.atlas, &add_scene, size);
    assert_eq!(r_add.warp_spatial_flatten_count(), 1, "additive layer alone must flatten");
    let px_add = draw_once(&gpu, &r_add, &target);
    assert_eq!(pixel(&px_add, 18, 50), &[255, 0, 255, 255], "additive layer blank");

    // 7c. Cached Classic must not leak into a later frame that does not need it (Frame 1 compiles
    //     Classic via tagged Gradient; Frame 2 draws pinned tagged Rect + uncovered untagged
    //     LcdOutlineGlyph without PINNED_SLOT_GLYPH -> outline glyph pixels stay intact).
    let mut r_leak = make_windfoil(&gpu.device);
    let mut text_leak = seed_text_with_outline(false).0;
    r_leak.prepare_chunks(&gpu.device, &gpu.queue, &mut text_leak.atlas, &nodes_off, &refs_other, size);
    assert!(r_leak.has_warp_classic_general());
    assert!(r_leak.uses_warp_classic_current_frame());
    if let Some(p) = &mut r_leak.pinned {
        p[variant::PINNED_SLOT_GLYPH] = None;
    }
    let leak_hdr = vec![rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR), outline_inst];
    let leak_refs = [
        DrawChunkRef { chunk_id: 10, revision: 1, spatial_id: 0, instances: &leak_hdr },
        DrawChunkRef { chunk_id: 11, revision: 1, spatial_id: 1, instances: &rect_chunk },
    ];
    let flat_before_leak = r_leak.warp_spatial_flatten_count();
    r_leak.prepare_chunks(&gpu.device, &gpu.queue, &mut text_leak.atlas, &nodes_off, &leak_refs, size);
    assert!(r_leak.has_warp_classic_general(), "Classic stays cached");
    assert!(!r_leak.uses_warp_classic_current_frame(), "Classic must not be active on frame 2");
    assert_eq!(r_leak.warp_spatial_flatten_count(), flat_before_leak, "frame 2 needs no flatten");
    let px_leak = draw_once(&gpu, &r_leak, &target);
    assert_eq!(pixel(&px_leak, 28, 56), &[255, 0, 255, 255], "frame 2 tagged rect blank");
    assert!(outline_dark_count(&px_leak, outline_rect) >= 10, "cached Classic dropped untagged outline");

    // 7d. Delayed submission: holding a flat-frame TrackedEncoder unsubmitted while calling
    //     prepare_chunks (which clears unsubmitted_flush) + add_format must rotate self.instances
    //     using outstanding_encoders so frame 1 is not overwritten by frame 2's re-flatten.
    let mut r_enc = make_windfoil(&gpu.device);
    let mut text_enc = seed_text_with_outline(false).0;
    let target_enc1 = Offscreen::with_format(&gpu.device, WIDTH, HEIGHT, format);
    let target_enc2 = Offscreen::with_format(&gpu.device, WIDTH, HEIGHT, extra_fmt);
    let green_flat = vec![
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
        rect(12.0, 44.0, 14.0, 14.0, [0.0, 1.0, 0.0, 1.0]),
    ];
    r_enc.set_spatial_nodes(&[]);
    r_enc.prepare_ui(&gpu.device, &gpu.queue, &mut text_enc.atlas, &green_flat, size);
    let mut enc1 = r_enc.create_command_encoder(&gpu.device, &Default::default());
    r_enc.flush_uploads(enc1.encoder_mut());
    r_enc.draw(enc1.encoder_mut(), &target_enc1.view, CLEAR);
    target_enc1.copy(enc1.encoder_mut());
    let buf_f1 = r_enc.instances.buffer().clone();
    assert!(
        r_enc.uploads.outstanding_encoders.load(std::sync::atomic::Ordering::Acquire) > 0,
        "held TrackedEncoder must keep outstanding_encoders > 0",
    );
    r_enc.prepare_chunks(&gpu.device, &gpu.queue, &mut text_enc.atlas, &nodes_off, &rect_refs, size);
    r_enc.add_format(&gpu.device, extra_fmt);
    assert_ne!(
        r_enc.instances.buffer(),
        &buf_f1,
        "reflatten with outstanding_encoders > 0 must rotate self.instances",
    );
    let mut enc2 = r_enc.create_command_encoder(&gpu.device, &Default::default());
    r_enc.encode_layers(enc2.encoder_mut());
    {
        let mut pass = enc2.encoder_mut().begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target_enc2.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        r_enc.draw_range(&mut pass, extra_fmt, 0..(header.len() + rect_chunk.len()) as u32);
    }
    target_enc2.copy(enc2.encoder_mut());
    r_enc.submit_tracked(&gpu.queue, enc1);
    r_enc.submit_tracked(&gpu.queue, enc2);
    let px_e1 = target_enc1.read(&gpu.device);
    let px_e2 = target_enc2.read(&gpu.device);
    assert_eq!(pixel(&px_e1, 18, 50), &[0, 255, 0, 255], "held frame 1 overwritten by reflatten");
    assert_eq!(pixel(&px_e2, 28, 56), &[255, 0, 255, 255], "frame 2 post-add_format blank");

    // 7e. set_spatial_nodes() adding opacity < 1.0 invalidates PINNED_SLOT_RECT_FAST coverage on
    //     an unflattened frame when PINNED_SLOT_RECT and Classic are unavailable -> re-flattens.
    let mut r_inv = make_windfoil(&gpu.device);
    r_inv.set_warp_force_no_wgsl_compiler(true);
    let mut text_inv = seed_text_with_outline(false).0;
    let rounded = vec![
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
        Instance { radii: [2.0; 4], ..rect(12.0, 44.0, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]) }
            .with_spatial_id(1),
    ];
    r_inv.set_spatial_nodes(&nodes);
    r_inv.prepare_ui(&gpu.device, &gpu.queue, &mut text_inv.atlas, &rounded, size);
    if let Some(p) = &mut r_inv.pinned {
        p[variant::PINNED_SLOT_RECT] = None;
        p[variant::PINNED_SLOT_RECT_OPAQUE] = None;
    }
    r_inv.set_spatial_nodes(&nodes);
    r_inv.prepare_ui(&gpu.device, &gpu.queue, &mut text_inv.atlas, &rounded, size);
    assert_eq!(r_inv.warp_spatial_flatten_count(), 0, "RECT_FAST covers opaque rounded rect");
    assert!(!r_inv.has_warp_classic_general());
    let mut nodes_half = nodes;
    nodes_half[1].opacity = 0.5;
    r_inv.set_spatial_nodes(&nodes_half);
    assert_eq!(r_inv.warp_spatial_flatten_count(), 1, "opacity < 1 must invalidate RECT_FAST and flatten");
    let px_inv = draw_once(&gpu, &r_inv, &target);
    let p_inv = pixel(&px_inv, 18, 50);
    assert!(
        p_inv[0] == 255 && (125..=131).contains(&p_inv[1]) && p_inv[2] == 255,
        "invalidated RECT_FAST expected half-magenta over white, got {p_inv:?}",
    );

    // 8. Genuine DXBC-disabled runtime WGSL bypassing `rune_gpu::builtin_dxbc` archive lookup.
    let gpu_wgsl = open_warp();
    let target_wgsl = Offscreen::with_format(&gpu_wgsl.device, WIDTH, HEIGHT, format);
    dxbc::with_dxbc_enabled(false, || {
        assert!(
            rune_gpu::lookup_builtin_dxbc(variant::windfoil_wgsl(), "fs").is_none(),
            "with_dxbc_enabled(false) must bypass rune_gpu::builtin_dxbc archive lookup",
        );
        let mut text_wgsl = seed_text_with_outline(true).0;
        let mut r_wgsl = make_windfoil(&gpu_wgsl.device);
        assert_eq!(r_wgsl.uber_key, UberKey::Windfoil { precompiled: false });
        r_wgsl.compile_subpixel_now(&gpu_wgsl.device).expect("compile_subpixel_now");
        assert!(matches!(
            r_wgsl.lcd,
            variant::Lcd::Built { atlas: None, warp_avoid_spatial_uber: true, .. }
        ));

        // 8a. Classic-compatible frame (`Rect` + `AtlasGlyph` + `Gradient`) compiles Classic
        //     without flattening.
        let classic_rows = vec![
            rect(12.0, 44.0, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1),
            gray_glyph(34.0, 44.0, uv, page).with_spatial_id(1),
            grad_inst,
        ];
        let classic_refs = [
            DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 0, instances: &header },
            DrawChunkRef { chunk_id: 4, revision: 1, spatial_id: 1, instances: &classic_rows },
        ];
        r_wgsl.prepare_chunks(&gpu_wgsl.device, &gpu_wgsl.queue, &mut text_wgsl.atlas, &nodes_off, &classic_refs, size);
        assert!(r_wgsl.has_warp_classic_general(), "Classic-compatible frame must build Classic");
        assert_eq!(r_wgsl.warp_spatial_flatten_count(), 0);
        let px_cls = draw_once(&gpu_wgsl, &r_wgsl, &target_wgsl);
        assert_eq!(pixel(&px_cls, 28, 56), &[255, 0, 255, 255], "wgsl classic rect blank");
        assert_eq!(pixel(&px_cls, 42, 78), pixel(&px_other_ref, 42, 78), "wgsl classic grad mismatch");

        // 8b. Tagged `Gradient` + **untagged** real `LcdOutlineGlyph` (without `PINNED_SLOT_GLYPH`)
        //     must CPU-flatten so the untagged outline glyph retains its curves (chunk & flat).
        let mixed_hdr = vec![
            rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
            outline_inst,
        ];
        let mixed_refs = [
            DrawChunkRef { chunk_id: 5, revision: 1, spatial_id: 0, instances: &mixed_hdr },
            DrawChunkRef { chunk_id: 6, revision: 1, spatial_id: 1, instances: &other_row },
        ];
        r_wgsl.prepare_chunks(&gpu_wgsl.device, &gpu_wgsl.queue, &mut text_wgsl.atlas, &nodes_off, &mixed_refs, size);
        assert_eq!(r_wgsl.warp_spatial_flatten_count(), 1, "untagged outline + tagged grad (chunk) must flatten");
        let px_mix_c = draw_once(&gpu_wgsl, &r_wgsl, &target_wgsl);
        assert_eq!(pixel(&px_mix_c, 42, 78), pixel(&px_other_ref, 42, 78), "mixed chunk grad mismatch");
        assert!(outline_dark_count(&px_mix_c, outline_rect) >= 10, "untagged outline lost in chunk mode");

        let mut mixed_flat = mixed_hdr.clone();
        mixed_flat.extend_from_slice(&other_row);
        r_wgsl.set_spatial_nodes(&nodes_off);
        r_wgsl.prepare_ui(&gpu_wgsl.device, &gpu_wgsl.queue, &mut text_wgsl.atlas, &mixed_flat, size);
        assert_eq!(r_wgsl.warp_spatial_flatten_count(), 2, "untagged outline + tagged grad (flat) must flatten");
        let px_mix_f = draw_once(&gpu_wgsl, &r_wgsl, &target_wgsl);
        assert_eq!(pixel(&px_mix_f, 42, 78), pixel(&px_other_ref, 42, 78), "mixed flat grad mismatch");
        assert!(outline_dark_count(&px_mix_f, outline_rect) >= 10, "untagged outline lost in flat mode");

        // 8c. Tagged `LcdOutlineGlyph` + `LcdGlyph` rows under `compile_subpixel_now`.
        r_wgsl.prepare_chunks(&gpu_wgsl.device, &gpu_wgsl.queue, &mut text_wgsl.atlas, &nodes, &refs, size);
        assert_eq!(r_wgsl.warp_spatial_flatten_count(), 3);
        let px_wgsl_out = draw_once(&gpu_wgsl, &r_wgsl, &target_wgsl);
        assert_base_rows_painted("chunk_wgsl_outline_flat", &px_wgsl_out, &px_ref);
        assert_outline_row_painted("chunk_wgsl_outline_flat", &px_wgsl_out, outline_rect);
    });
}

#[test]
fn warp_skips_precompiled_uber_and_keeps_other_dxbc_enabled() {
    assert!(dxbc::should_skip_precompiled_uber(true, true));
    assert!(!dxbc::should_skip_precompiled_uber(true, false));
    assert!(!dxbc::should_skip_precompiled_uber(false, true));
    assert!(!dxbc::should_skip_precompiled_uber(false, false));

    let gpu = open_warp();
    assert!(dxbc::skips_precompiled_uber(&gpu.device), "WARP must skip precompiled uber");
    assert!(dxbc::uber(&gpu.device, |_| ()).is_none(), "dxbc::uber must return None on WARP");
    assert!(dxbc::uber_dual(&gpu.device, |_| ()).is_none(), "dxbc::uber_dual must return None on WARP");
    assert!(
        dxbc::uber_pinned_slot(&gpu.device, variant::DXBC_PINNED[0].slot, |_| ()).is_some(),
        "pinned DXBC fragments must stay enabled on WARP",
    );
    assert!(
        dxbc::surface_alpha(&gpu.device, rune_render_core::surface_alpha::WGSL, |_| ()).is_some(),
        "built-in pass DXBC shaders must stay enabled on WARP",
    );

    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let extra_fmt = rune_gpu::TextureFormat::Bgra8UnormSrgb;
    let mut r = Renderer::try_create(&gpu.device, format, false).expect("windfoil renderer on WARP");
    assert_eq!(r.uber_shader(), "windfoil (compiled)");
    assert_eq!(r.uber_key, UberKey::Windfoil { precompiled: true });
    assert!(
        r.shader.as_ref().is_some_and(|s| s.bypass_dxbc_archive && !s.precompiled),
        "WARP Windfoil uber module must bypass builtin_dxbc archive lookups",
    );
    assert!(
        rune_gpu::lookup_builtin_dxbc(variant::windfoil_wgsl(), "fs").is_some(),
        "builtin_dxbc bypass must stay scoped to uber pipeline creation",
    );

    // Draw directly through the runtime-compiled uber pipeline (before pinned pipelines attach).
    let target = Offscreen::with_format(&gpu.device, WIDTH, HEIGHT, format);
    let mut text = seed_text_with_outline(false).0;
    let frame = [
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
        rect(12.0, 16.0, 24.0, 24.0, [1.0, 0.0, 1.0, 1.0]),
    ];
    r.set_srgb_blend(true);
    r.pinned = Some(Vec::new());
    r.prepare_ui(&gpu.device, &gpu.queue, &mut text.atlas, &frame, (WIDTH, HEIGHT));
    let px = draw_once(&gpu, &r, &target);
    assert_eq!(pixel(&px, 20, 24), &[255, 0, 255, 255], "runtime-compiled uber rect must paint");

    // Dropping and lazily rebuilding the uber shader for a second format must keep the bypass.
    r.shader = None;
    let (rebuilt, ()) = rune_render_core::Renderer::compile_uber_for_key(&gpu.device, r.uber_key, |_| ());
    assert!(rebuilt.bypass_dxbc_archive && !rebuilt.precompiled);
    r.add_format(&gpu.device, extra_fmt);
    assert!(
        rune_gpu::lookup_builtin_dxbc(variant::windfoil_wgsl(), "fs").is_some(),
        "builtin_dxbc bypass must remain restored after extra-format rebuild",
    );

    // Pinned DXBC pipelines must still populate on WARP when DXBC is enabled.
    r.start_pinned(&gpu.device);
    r.wait_pinned();
    let pinned = r.pinned.as_ref().expect("pinned slots populated on WARP");
    assert!(
        pinned.get(variant::PINNED_SLOT_IMAGE_FAST).and_then(Option::as_ref).is_some(),
        "WARP must keep precompiled pinned DXBC pipelines enabled",
    );
}

#[test]
fn warp_frame_one_faded_clip_uses_pinned_rect_and_splits_short_spans() {
    let gpu = open_warp();
    let size = (100u32, 100u32);
    let clip = [0.0, 0.0, 100.0, 100.0];
    let faded_rect = |bounds: [f32; 4], bottom_fade: f32| Instance {
        rect: bounds,
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        fade: rune_paint::pack_fade([0.0, 0.0, 0.0, bottom_fade], clip, clip),
        ..Instance::zeroed()
    };
    let draw_clear = |renderer: &Renderer, target: &Offscreen| {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };
    let alpha_at = |px: &[u8], x: u32, y: u32| px[((y * size.0 + x) * 4 + 3) as usize];

    // 1. Flat Frame 1 with no spatial nodes and no manual start_pinned/wait_pinned:
    //    WARP must finish building pinned DXBC PSOs before drawing a faded clip.
    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let mut text = TextSystem::default();
    let mut r = Renderer::new(&gpu.device, format);
    r.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &[faded_rect(clip, -40.0)], size);
    assert!(!r.pinned_building.is_building(), "WARP must settle pinned PSOs before Frame 1 draw");
    assert!(
        r.pinned
            .as_deref()
            .and_then(|p| p.get(variant::PINNED_SLOT_RECT))
            .and_then(Option::as_ref)
            .is_some(),
        "WARP Frame 1 must populate PINNED_SLOT_RECT for non-spatial faded clips",
    );
    let lin = draw_clear(&r, &target);
    for (y, want) in [(89, 0.2625f32), (79, 0.5125), (69, 0.7625)] {
        let a = alpha_at(&lin, 50, y);
        assert!((f32::from(a) - want * 255.0).abs() <= 2.0, "row {y}: {a}, want {}", want * 255.0);
    }
    assert_eq!(alpha_at(&lin, 50, 50), 255, "whole above the ramp");

    r.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &[faded_rect(clip, 40.0)], size);
    let eased = draw_clear(&r, &target);
    assert!(
        alpha_at(&eased, 50, 89) < alpha_at(&lin, 50, 89) - 20,
        "smoothstep fade stays lower near the edge",
    );

    // 2. Short alternating non-spatial span below MIN_RUN must still split onto pinned PSOs
    //    instead of collapsing onto the monolithic Windfoil uber pipeline.
    let shadow = Instance {
        rect: [20.0, 20.0, 40.0, 40.0],
        fill: [0.0, 0.0, 0.0, 0.5],
        params: [6.0, rune_paint::KIND_SHADOW, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    };
    let mixed = [
        faded_rect([10.0, 10.0, 80.0, 80.0], -40.0),
        shadow,
        faded_rect([15.0, 15.0, 70.0, 70.0], 40.0),
    ];
    r.set_hoist_disjoint_runs(false);
    r.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &mixed, size);
    r.reset_frame_draw_stats();
    let _ = draw_clear(&r, &target);
    assert_eq!(
        r.take_frame_draw_stats().draw_calls,
        3,
        "WARP must split short alternating spans onto per-kind pinned pipelines",
    );

    // 3. Chunk-mode Frame 1 on a cold format (Bgra8Unorm) with no spatial nodes also settles
    //    PINNED_SLOT_RECT before drawing.
    let chunk_fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let chunk_target = Offscreen::with_format(&gpu.device, size.0, size.1, chunk_fmt);
    let mut r_chunk = Renderer::new(&gpu.device, chunk_fmt);
    let chunk_items = [faded_rect(clip, -40.0)];
    let chunks = [DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 0, instances: &chunk_items }];
    r_chunk.prepare_chunks(&gpu.device, &gpu.queue, &mut text.atlas, &[], &chunks, size);
    assert!(!r_chunk.pinned_building.is_building());
    assert!(
        r_chunk
            .pinned
            .as_deref()
            .and_then(|p| p.get(variant::PINNED_SLOT_RECT))
            .and_then(Option::as_ref)
            .is_some(),
        "WARP chunk-mode Frame 1 must populate PINNED_SLOT_RECT on a cold format",
    );
    let chunk_px = draw_clear(&r_chunk, &chunk_target);
    for (y, want) in [(89, 0.2625f32), (79, 0.5125), (69, 0.7625)] {
        let a = alpha_at(&chunk_px, 50, y);
        assert!((f32::from(a) - want * 255.0).abs() <= 2.0, "chunk row {y}: {a}");
    }
}
