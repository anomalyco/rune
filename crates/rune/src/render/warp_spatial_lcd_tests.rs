//! Windows DX12 WARP regression test for spatially tagged passes (`anomalyco/rune#11521`).
//!
//! Verifies that mixed `[14x14 Rect, 4..5 LcdGlyph]` rows—plus a real Windfoil `LcdOutlineGlyph`
//! (`border[3] = OUTLINE_MODE_RGB`), `Gradient`, `Inset`, identity-only spatial tables, additive
//! `Blend::PlusLighter` layers, and extra registered formats—paint non-blank pixels on real
//! Windows DX12 WARP (`Microsoft Basic Render Driver`, `Dx12` + `Cpu`) across:
//! 1. Frame 1 non-LCD chunk mode (`prepare_chunks`, automatic pinned preparation).
//! 2. Chunk mode with `Lcd::Built` (`lcd_frame == true`), asserting the real `LcdOutlineGlyph`'s
//!    own rendered pixels as well as every swatch and `LcdGlyph` run.
//! 3. Chunk mode with `lcd.atlas() == None` (`PINNED_SLOT_GLYPH` fallback).
//! 4. Flat mode (`prepare_ui`) with `Lcd::Built`.
//! 5. Identity-only spatial frame (`set_spatial_nodes(&[])` while instances carry `spatial_id = 1`,
//!    matching `flat_fallback_spatial_nodes` returning `&[]`).
//! 6. Compiler-free CPU-flatten fallback (`set_warp_force_no_wgsl_compiler(true)`) on
//!    `Gradient`/`Inset` (`RunKind::Other`) and non-sticky recovery once the compiler is enabled.
//! 7. Extra registered format (`add_format`) and additive `Blend::PlusLighter` layer triggering
//!    CPU-flattening to `spatial_id = 0`.
//! 8. Real DXBC-disabled runtime WGSL (`dxbc::with_dxbc_enabled(false)` + `register_wgsl_compiler`,
//!    asserting `rune_gpu::lookup_builtin_dxbc` returns `None` and `compile_subpixel_now` sets
//!    `warp_avoid_spatial_uber = true`), covering both outline-free Classic fallback and
//!    outline-glyph CPU-flatten preservation.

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
    let ox0 = (outline_rect[0].floor().max(0.0) as usize).min(WIDTH as usize - 1);
    let oy0 = (outline_rect[1].floor().max(0.0) as usize).min(HEIGHT as usize - 1);
    let ox1 = ((outline_rect[0] + outline_rect[2]).ceil().max(1.0) as usize).min(WIDTH as usize);
    let oy1 = ((outline_rect[1] + outline_rect[3]).ceil().max(1.0) as usize).min(HEIGHT as usize);
    let outline_px = dark_count(pixels, ox0, oy0, ox1, oy1);
    let right_px = dark_count(pixels, 92, y0 + 2, 122, y0 + 14);
    assert!(swatch_px >= 80, "{label}: outline row swatch blank ({swatch_px} px)");
    assert!(left_px >= 10, "{label}: outline row left LCD glyphs blank ({left_px} px)");
    assert!(
        outline_px >= 10,
        "{label}: real LcdOutlineGlyph pixels blank ({outline_px} px in {ox0}..{ox1}x{oy0}..{oy1})",
    );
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
    gpu
}

#[test]
fn warp_spatial_lcd_mixed_rows_paint_non_blank() {
    rune_render_fx::layers::register_layer_effects();
    let gpu = open_warp();
    if !gpu.device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
        return;
    }

    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let size = (WIDTH, HEIGHT);
    let target = Offscreen::with_format(&gpu.device, WIDTH, HEIGHT, format);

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

    // Outline-free Classic reference (unaffected by monolithic Windfoil WARP JIT miscompile).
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

    // 4. Flat mode (`prepare_ui`) with `Lcd::Built`.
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
    let px_flat = draw_once(&gpu, &r_flat, &target);
    assert_base_rows_painted("flat_lcd_built", &px_flat, &px_ref);
    assert_outline_row_painted("flat_lcd_built", &px_flat, outline_rect);

    // 5. Identity-only spatial table (`set_spatial_nodes(&[])` matching `flat_fallback_spatial_nodes`
    //    returning `&[]`) while instances still carry `spatial_id = 1`.
    let mut r_id = make_windfoil(&gpu.device);
    r_id.set_spatial_nodes(&[]);
    assert!(!r_id.has_active_spatial_nodes());
    r_id.prepare_ui(&gpu.device, &gpu.queue, &mut text_id.atlas, &all, size);
    assert!(!r_id.has_active_spatial_nodes());
    let px_id = draw_once(&gpu, &r_id, &target);
    assert_base_rows_painted("flat_identity_only_spatial", &px_id, &px_ref);
    assert_outline_row_painted("flat_identity_only_spatial", &px_id, outline_rect);

    // 6. Compiler-free CPU-flatten fallback on `Gradient`/`Inset` (`RunKind::Other`) with nonzero
    //    offset + clip, followed by non-sticky Classic compilation once the compiler is available.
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
    let other_row = vec![
        Instance {
            rect: [20.0, 60.0, 24.0, 24.0],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0, 0.0, 1.0, 1.0],
            params: [0.0, KIND_GRADIENT, 0.0, 1.0],
            uv: [1.0, 0.0, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1),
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
    assert_ne!(pixel(&px_other_flat, 72, 68), &[255, 255, 255, 255], "flat inset blank");

    // Re-enabling WGSL compiler compiles Classic (proving `NoWgslCompiler` was not cached as None).
    crate::gpu::register_wgsl_compiler();
    r_f1.set_warp_force_no_wgsl_compiler(false);
    r_f1.prepare_chunks(&gpu.device, &gpu.queue, &mut text_f1.atlas, &nodes_off, &refs_other, size);
    assert!(r_f1.has_warp_classic_general(), "Classic must compile once WGSL compiler is available");
    assert_eq!(r_f1.warp_spatial_flatten_count(), 1, "must not re-flatten once Classic is built");
    let px_other_cls = draw_once(&gpu, &r_f1, &target);
    assert_eq!(pixel(&px_other_cls, 42, 78), pixel(&px_other_ref, 42, 78), "classic gradient mismatch");
    assert_eq!(pixel(&px_other_cls, 72, 68), pixel(&px_other_ref, 72, 68), "classic inset mismatch");

    // 7. Extra registered format (`add_format`) and additive `Blend::PlusLighter` layer force
    //    CPU-flattening to `spatial_id = 0` so `!can_use_pinned` passes never hit WARP `uber.fs`.
    let mut r_extra = make_windfoil(&gpu.device);
    r_extra.add_format(&gpu.device, rune_gpu::TextureFormat::Bgra8UnormSrgb);
    let mut text_extra = seed_text_with_outline(false).0;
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
    r_extra.set_spatial_nodes(&nodes);
    r_extra.prepare_ui(&gpu.device, &gpu.queue, &mut text_extra.atlas, &add_scene, size);
    assert_eq!(r_extra.warp_spatial_flatten_count(), 1, "extra format / additive layer must flatten");
    let px_add = draw_once(&gpu, &r_extra, &target);
    assert_eq!(pixel(&px_add, 18, 50), &[255, 0, 255, 255], "additive layer + extra format blank");

    // 8. Genuine DXBC-disabled runtime WGSL (`RUNE_DISABLE_DXBC=1` equivalent) bypassing
    //    `rune_gpu::builtin_dxbc` archive lookup on this thread, plus `compile_subpixel_now`.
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
        // 8a. Outline-free spatial frame compiles and uses Classic `shader.wgsl` without flattening.
        r_wgsl.prepare_chunks(
            &gpu_wgsl.device,
            &gpu_wgsl.queue,
            &mut text_wgsl.atlas,
            &nodes,
            &base_refs,
            size,
        );
        assert!(r_wgsl.lcd_frame);
        assert!(r_wgsl.has_warp_classic_general());
        assert_eq!(r_wgsl.warp_spatial_flatten_count(), 0);
        assert_base_rows_painted(
            "chunk_wgsl_classic",
            &draw_once(&gpu_wgsl, &r_wgsl, &target_wgsl),
            &px_ref,
        );
        // 8b. Frame with real `LcdOutlineGlyph` (and no `PINNED_SLOT_GLYPH`) CPU-flattens so
        //     Windfoil outline curves still render with `spatial_id = 0`.
        r_wgsl.prepare_chunks(
            &gpu_wgsl.device,
            &gpu_wgsl.queue,
            &mut text_wgsl.atlas,
            &nodes,
            &refs,
            size,
        );
        assert_eq!(r_wgsl.warp_spatial_flatten_count(), 1);
        let px_wgsl_out = draw_once(&gpu_wgsl, &r_wgsl, &target_wgsl);
        assert_base_rows_painted("chunk_wgsl_outline_flat", &px_wgsl_out, &px_ref);
        assert_outline_row_painted("chunk_wgsl_outline_flat", &px_wgsl_out, outline_rect);
    });
}
