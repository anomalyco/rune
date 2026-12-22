//! Windows DX12 WARP regression test for spatially tagged passes (`anomalyco/rune#11521`).
//!
//! Verifies that mixed `[14x14 Rect, 4..5 LcdGlyph]` rows (plus `LcdOutlineGlyph`, `Gradient`, and
//! `Inset`) carrying `spatial_id = 1` paint non-blank pixels on Windows DX12 WARP (`Microsoft Basic
//! Render Driver`, `Dx12` + `Cpu`) across:
//! - precompiled DXBC Windfoil chunk mode on Frame 1 (`lcd_frame == false`, auto-built pinned),
//! - precompiled DXBC Windfoil chunk mode with `Lcd::Built` (`lcd_frame == true`),
//! - precompiled DXBC Windfoil chunk mode with `lcd.atlas() == None` (`PINNED_SLOT_GLYPH` fallback),
//! - precompiled DXBC Windfoil flat mode (`prepare_ui`),
//! - precompiled DXBC Windfoil chunk mode with `RunKind::Other` (`Gradient` and `Inset`), and
//! - runtime-compiled WGSL Windfoil (`dxbc::with_dxbc_enabled(false)`, including `compile_subpixel_now`).

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;
use rune_paint::{
    Instance, KIND_GLYPH, KIND_GRADIENT, KIND_INSET, KIND_RECT, NO_CLIP, SpatialNode,
};

use super::{DrawChunkRef, Gpu, Offscreen, Renderer, dxbc, variant};
use crate::Icon;
use crate::text::TextSystem;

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

fn lcd_outline_glyph(x: f32, y: f32, uv: [f32; 2], page: f32) -> Instance {
    Instance {
        radii: [1.0, 0.0, 0.0, 1.0],
        ..lcd_glyph(x, y, uv, page)
    }
}

fn seed_text(lcd: bool) -> (TextSystem, [f32; 2], f32) {
    let mut text = TextSystem::new(&[], ("Inter", "Inter"));
    text.begin_frame();
    let q = text.icon_quad(&SOLID_ICON, 16, [0.0, 0.0]).expect("solid icon mask");
    text.atlas.lcd = lcd;
    text.atlas.lcd_wanted = lcd;
    (text, q.atlas_uv(), q.atlas_page() as f32)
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

fn assert_rows_painted(label: &str, pixels: &[u8], reference: &[u8]) {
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

        let mut glyph_px = 0usize;
        for y in y0 + 2..y0 + 14 {
            for x in 34..80usize {
                let px = pixel(pixels, x, y);
                if px[0] < 200 || px[1] < 200 || px[2] < 200 {
                    glyph_px += 1;
                }
            }
        }
        assert!(glyph_px >= 20, "{label}: row {row} LCD glyph text blank ({glyph_px} px)");
    }

    let y0 = (HEADER_H as usize) + 8 + ROW_COUNT * 30;
    let mut left_glyph_px = 0usize;
    let mut right_glyph_px = 0usize;
    let mut swatch_px = 0usize;
    for y in y0 + 2..y0 + 12 {
        for x in 14..24usize {
            let px = pixel(pixels, x, y);
            if px[0] > 200 && px[1] < 40 && px[2] > 200 {
                swatch_px += 1;
            }
        }
        for x in 34..64usize {
            let px = pixel(pixels, x, y);
            if px[0] < 200 || px[1] < 200 || px[2] < 200 {
                left_glyph_px += 1;
            }
        }
        for x in 74..104usize {
            let px = pixel(pixels, x, y);
            if px[0] < 200 || px[1] < 200 || px[2] < 200 {
                right_glyph_px += 1;
            }
        }
    }
    assert!(swatch_px >= 80, "{label}: outline row swatch blank ({swatch_px} px)");
    assert!(left_glyph_px >= 10, "{label}: outline row left LCD glyphs blank ({left_glyph_px} px)");
    assert!(right_glyph_px >= 10, "{label}: outline row right LCD glyphs blank ({right_glyph_px} px)");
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

    let (mut text_ref, uv, page) = seed_text(false);
    let (mut text_f1, _, _) = seed_text(false);
    let (mut text_lcd, _, _) = seed_text(true);
    let (mut text_flat, _, _) = seed_text(true);

    let header = vec![
        rect(0.0, 0.0, WIDTH as f32, HEIGHT as f32, CLEAR),
        rect(0.0, 0.0, WIDTH as f32, HEADER_H, [0.8, 0.867, 1.0, 1.0]),
    ];
    let mut rows = Vec::new();
    for i in 0..ROW_COUNT {
        let y = HEADER_H + 8.0 + i as f32 * 30.0;
        rows.push(rect(12.0, y, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1));
        let count = if i % 2 == 0 { 4 } else { 5 };
        for g in 0..count {
            rows.push(lcd_glyph(34.0 + g as f32 * 8.0, y, uv, page).with_spatial_id(1));
        }
    }
    let y_out = HEADER_H + 8.0 + ROW_COUNT as f32 * 30.0;
    rows.push(rect(12.0, y_out, 14.0, 14.0, [1.0, 0.0, 1.0, 1.0]).with_spatial_id(1));
    for g in 0..4 {
        rows.push(lcd_glyph(34.0 + g as f32 * 7.0, y_out, uv, page).with_spatial_id(1));
    }
    rows.push(lcd_outline_glyph(64.0, y_out, uv, page).with_spatial_id(1));
    for g in 0..4 {
        rows.push(lcd_glyph(74.0 + g as f32 * 7.0, y_out, uv, page).with_spatial_id(1));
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

    // Outline-free Classic reference (unaffected by monolithic Windfoil WARP JIT miscompile).
    let mut r_ref = Renderer::try_new_classic(&gpu.device, format).expect("classic renderer");
    r_ref.set_srgb_blend(true);
    r_ref.set_compact_glyphs_enabled(false);
    r_ref.prepare_chunks(&gpu.device, &gpu.queue, &mut text_ref.atlas, &nodes, &refs, size);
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
    assert_rows_painted("chunk_frame1_non_lcd", &draw_once(&gpu, &r_f1, &target), &px_ref);

    // 2. Chunk mode with `Lcd::Built` (`lcd_frame == true`).
    let mut r_lcd = make_windfoil(&gpu.device);
    r_lcd.prepare_chunks(&gpu.device, &gpu.queue, &mut text_lcd.atlas, &nodes, &refs, size);
    r_lcd.wait_lcd();
    r_lcd.prepare_chunks(&gpu.device, &gpu.queue, &mut text_lcd.atlas, &nodes, &refs, size);
    assert!(r_lcd.lcd_frame);
    assert!(!r_lcd.async_pipelines_pending());
    assert!(matches!(
        r_lcd.lcd,
        variant::Lcd::Built { warp_avoid_spatial_uber: true, .. }
    ));
    assert_rows_painted("chunk_lcd_built", &draw_once(&gpu, &r_lcd, &target), &px_ref);

    // 3. Chunk mode with `lcd.atlas() == None` (`PINNED_SLOT_GLYPH` fallback).
    if let Some(uber) = r_lcd.lcd.uber().cloned() {
        r_lcd.lcd = variant::Lcd::Built { uber, atlas: None, warp_avoid_spatial_uber: true };
        assert_rows_painted("chunk_lcd_no_atlas", &draw_once(&gpu, &r_lcd, &target), &px_ref);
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
    assert_rows_painted("flat_lcd_built", &draw_once(&gpu, &r_flat, &target), &px_ref);

    // 5. `RunKind::Other` (`Gradient` and `Inset`) under precompiled DXBC uses Classic fallback.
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
    r_ref.prepare_chunks(&gpu.device, &gpu.queue, &mut text_ref.atlas, &nodes, &refs_other, size);
    let px_other_ref = draw_once(&gpu, &r_ref, &target);
    r_f1.prepare_chunks(&gpu.device, &gpu.queue, &mut text_f1.atlas, &nodes, &refs_other, size);
    let px_other = draw_once(&gpu, &r_f1, &target);
    assert_eq!(pixel(&px_other, 32, 72), pixel(&px_other_ref, 32, 72), "gradient mismatch");
    assert_ne!(pixel(&px_other, 32, 72), &[255, 255, 255, 255], "gradient blank");
    assert_eq!(pixel(&px_other, 62, 62), pixel(&px_other_ref, 62, 62), "inset mismatch");
    assert_ne!(pixel(&px_other, 62, 62), &[255, 255, 255, 255], "inset blank");

    // 6. Runtime-compiled WGSL (`RUNE_DISABLE_DXBC=1` equivalent) + `compile_subpixel_now`.
    let gpu_wgsl = open_warp();
    let target_wgsl = Offscreen::with_format(&gpu_wgsl.device, WIDTH, HEIGHT, format);
    dxbc::with_dxbc_enabled(false, || {
        let mut text_wgsl = seed_text(true).0;
        let mut r_wgsl = make_windfoil(&gpu_wgsl.device);
        r_wgsl.compile_subpixel_now(&gpu_wgsl.device).expect("compile_subpixel_now");
        assert!(matches!(
            r_wgsl.lcd,
            variant::Lcd::Built { atlas: None, warp_avoid_spatial_uber: true, .. }
        ));
        r_wgsl.prepare_chunks(
            &gpu_wgsl.device,
            &gpu_wgsl.queue,
            &mut text_wgsl.atlas,
            &nodes,
            &refs,
            size,
        );
        assert!(r_wgsl.lcd_frame);
        assert_rows_painted(
            "chunk_wgsl_compile_subpixel_now",
            &draw_once(&gpu_wgsl, &r_wgsl, &target_wgsl),
            &px_ref,
        );
    });
}
