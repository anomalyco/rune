use std::borrow::Cow;

use bytemuck::Zeroable;

use super::{
    Prev, ScrollBlit, ScrollScratch, UploadPlan, blit_for, cols_alike, key_x, moved_by, plan,
    rows_alike,
};
use rune_image::pixels::ImageAtlas;
use crate::{
    CpuPainter, Scene, Target, bin::Bins, image_stamps::ImageStamps, paint, raster::Spawn,
};
use rune_paint::{
    Instance, KIND_BACKDROP_BLUR, KIND_GLYPH, KIND_IMAGE, KIND_LAYER, KIND_RECT, KIND_SEGMENT,
    KIND_TRIANGLE, NO_CLIP,
};
use rune_text::Atlas;

const CLEAR_2D: [f32; 4] = [0.07, 0.08, 0.11, 1.0];

fn box_inst(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance { rect, fill, params: [0.0, KIND_RECT, 0.0, 1.0], clip, ..Instance::zeroed() }
}

fn blur_inst(rect: [f32; 4], sigma: f32, alpha: f32) -> Instance {
    Instance {
        rect,
        radii: [6.0; 4],
        fill: [0.0, 0.0, 0.0, alpha],
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn area_of(rects: &[[u32; 4]]) -> u64 {
    rects.iter().map(|r| u64::from(r[2].saturating_sub(r[0])) * u64::from(r[3].saturating_sub(r[1]))).sum()
}

fn rect_covered_by_any(target: [u32; 4], cover: &[[u32; 4]]) -> bool {
    cover.iter().any(|c| c[0] <= target[0] && c[1] <= target[1] && c[2] >= target[2] && c[3] >= target[3])
}

fn apply_scroll_plan(
    surface: &mut [u8],
    cpu_buf: &[u8],
    size: (u32, u32),
    stride: usize,
    plan: &UploadPlan<'_>,
) -> u64 {
    for &r in plan.present_rects {
        assert!(r[0] <= r[2] && r[2] <= size.0 && r[1] <= r[3] && r[3] <= size.1, "present rect OOB: {r:?}");
    }
    if let Some(b) = plan.blit {
        assert!(b.is_valid_for(size), "invalid scroll blit {b:?} for {size:?}");
        assert!(
            rect_covered_by_any(b.dst_rect(), plan.present_rects),
            "present_rects {:?} must cover blit dst {:?}",
            plan.present_rects,
            b.dst_rect(),
        );
        let snap = surface.to_vec();
        let row_bytes = b.width as usize * 4;
        for row in 0..b.height as usize {
            let src = (b.src_y as usize + row) * stride + b.src_x as usize * 4;
            let dst = (b.dst_y as usize + row) * stride + b.dst_x as usize * 4;
            surface[dst..dst + row_bytes].copy_from_slice(&snap[src..src + row_bytes]);
        }
    }
    let mut uploaded = 0u64;
    for &r in plan.uploads {
        assert!(r[0] <= r[2] && r[2] <= size.0 && r[1] <= r[3] && r[3] <= size.1, "upload rect OOB: {r:?}");
        assert!(rect_covered_by_any(r, plan.present_rects), "present_rects must cover upload {r:?}");
        let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
        if rw == 0 || rh == 0 { continue; }
        let row_bytes = rw as usize * 4;
        for y in r[1]..r[3] {
            let at = y as usize * stride + r[0] as usize * 4;
            surface[at..at + row_bytes].copy_from_slice(&cpu_buf[at..at + row_bytes]);
        }
        uploaded += u64::from(rw) * u64::from(rh);
    }
    uploaded
}

fn apply_present_rects(surface: &mut [u8], cpu_buf: &[u8], stride: usize, rects: &[[u32; 4]]) {
    for &r in rects {
        let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
        if rw == 0 || rh == 0 { continue; }
        let row_bytes = rw as usize * 4;
        for y in r[1]..r[3] {
            let at = y as usize * stride + r[0] as usize * 4;
            surface[at..at + row_bytes].copy_from_slice(&cpu_buf[at..at + row_bytes]);
        }
    }
}

fn reference_frame(instances: &[Instance], size: (u32, u32), stride: usize) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, CLEAR_2D).srgb_blend(true);
    let mut out = vec![0u8; stride * size.1 as usize];
    paint(&scene, &mut Target::with_stride(&mut out, size.0, size.1, stride), 1)
        .expect("reference CPU paint");
    out
}

fn horizontal_pane_scene(size: (u32, u32), clip: [f32; 4], shift_x: f32) -> Vec<Instance> {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let mut out = vec![box_inst([0.0, 0.0, w, h], CLEAR_2D, NO_CLIP)];
    // Stationary top header and left rail outside the shifting pane clip.
    if clip[1] > 0.0 {
        out.push(box_inst([0.0, 0.0, w, clip[1]], [0.11, 0.13, 0.17, 1.0], NO_CLIP));
        out.push(box_inst([12.0, 8.0, 72.0, (clip[1] - 16.0).max(4.0)], [0.24, 0.56, 0.88, 1.0], NO_CLIP));
    }
    if clip[0] > 0.0 {
        out.push(box_inst([0.0, clip[1], clip[0], h - clip[1]], [0.09, 0.10, 0.14, 1.0], NO_CLIP));
    }
    for col in 0..24u32 {
        let x = clip[0] + 6.0 + col as f32 * 40.0 + shift_x;
        let fill = [
            0.16 + ((col * 29) % 60) as f32 / 100.0,
            0.20 + ((col * 43) % 55) as f32 / 100.0,
            0.24 + ((col * 61) % 55) as f32 / 100.0,
            1.0,
        ];
        out.push(box_inst([x, clip[1] + 8.0, 32.0, (clip[3] - clip[1] - 16.0).max(32.0)], fill, clip));
        for row in 0..5u32 {
            let accent = [1.0 - fill[0], 0.25 + row as f32 * 0.14, fill[1], 1.0];
            out.push(box_inst([x + 6.0, clip[1] + 18.0 + row as f32 * 48.0, 18.0, 20.0], accent, clip));
        }
    }
    out
}

#[test]
fn horizontal_and_2d_key_and_moved_by_cover_all_point_bearing_kinds() {
    let base = |kind: f32| Instance {
        rect: [40.0, 48.0, 30.0, 12.0],
        fill: [1.0; 4],
        params: [0.0, kind, 0.0, 0.0],
        clip: [16.0, 16.0, 280.0, 260.0],
        ..Instance::zeroed()
    };
    let samples = [
        ("rect", Instance { radii: [3.0; 4], ..base(KIND_RECT) }),
        ("segment", Instance { radii: [42.0, 50.0, 68.0, 56.0], params: [1.5, KIND_SEGMENT, 1.0, 0.0], ..base(KIND_SEGMENT) }),
        ("triangle", Instance { radii: [42.0, 50.0, 68.0, 56.0], uv: [52.0, 60.0, 0.0, 0.0], ..base(KIND_TRIANGLE) }),
        ("wrapped image", Instance { border: [36.0, 42.0, 16.0, 16.0], uv: [0.0, 0.0, 8.0, 8.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..base(KIND_IMAGE) }),
        ("outline glyph", Instance { radii: [41.5, 58.25, 0.75, 1.5], border: [3.0, 17.0, 0.5, 0.0], ..base(KIND_GLYPH) }),
        ("cutout layer", Instance { radii: [52.0, 54.0, 3.0, 5.0], ..base(KIND_LAYER) }),
    ];
    for (name, old) in samples {
        let mut hx = old;
        hx.translate(-24.0, 0.0);
        assert_eq!(key_x(&hx), key_x(&old), "{name} should hash alike under horizontal shift");
        assert!(moved_by(&hx, &old, -24, 0), "{name} horizontal moved_by");

        let mut vy = old;
        vy.translate(0.0, 1.0);
        assert_ne!(key_x(&vy), key_x(&old), "{name} key_x must distinguish y moves");

        let mut diag = old;
        diag.translate(32.0, -16.0);
        assert!(moved_by(&diag, &old, 32, -16), "{name} 2D moved_by");
        assert!(!moved_by(&diag, &old, 31, -16), "{name} wrong dx must fail");

        if name != "rect" {
            let mut stale_x = old;
            stale_x.rect[0] += 24.0;
            stale_x.clip[0] += 24.0;
            stale_x.clip[2] += 24.0;
            assert!(!moved_by(&stale_x, &old, 24, 0), "{name} stale x point must fail");
        }
    }
}

#[test]
fn scroll_blit_and_blit_for_validate_horizontal_and_2d_shifts() {
    let size = (384u32, 320u32);
    let h_left = ScrollBlit { src_x: 48, src_y: 0, dst_x: 32, dst_y: 0, width: 256, height: 320 };
    assert!(h_left.is_valid_for(size));
    assert_eq!(h_left.src_rect(), [48, 0, 304, 320]);
    assert_eq!(h_left.dst_rect(), [32, 0, 288, 320]);

    let h_right = ScrollBlit { src_x: 16, src_y: 32, dst_x: 48, dst_y: 32, width: 256, height: 256 };
    assert!(h_right.is_valid_for(size));

    let diag = ScrollBlit { src_x: 48, src_y: 64, dst_x: 32, dst_y: 32, width: 256, height: 224 };
    assert!(diag.is_valid_for(size));

    assert!(!ScrollBlit { src_x: 32, src_y: 32, dst_x: 32, dst_y: 32, width: 64, height: 64 }.is_valid_for(size));
    assert!(!ScrollBlit { src_x: u32::MAX, width: 2, ..h_left }.is_valid_for(size));
    assert!(!ScrollBlit { dst_x: 129, width: 256, ..h_left }.is_valid_for(size));

    assert_eq!(blit_for(Some(([32, 0, 288, 320], (-16, 0))), size), Some(h_left));
    assert_eq!(blit_for(Some(([48, 32, 304, 288], (32, 0))), size), Some(h_right));
    assert_eq!(blit_for(Some(([32, 32, 288, 256], (-16, -32))), size), Some(diag));
    assert_eq!(blit_for(Some(([16, 0, 384, 320], (32, 0))), size), None);
    assert_eq!(blit_for(Some(([0, 0, 384, 320], (-16, 0))), size), None);
}

#[test]
fn horizontal_pane_slide_reuses_shifted_pixels_with_byte_exact_parity() {
    let size = (448u32, 320u32);
    let stride = 480usize * 4;
    let clip = [32.0, 32.0, 448.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    let mut shift_x = -240.0f32;
    let first = horizontal_pane_scene(size, clip, shift_x);
    let p0 = painter
        .paint(&Scene::new(&first, &atlas, &images, size, CLEAR_2D).srgb_blend(true), &mut Target::with_stride(&mut cpu_buf, size.0, size.1, stride))
        .expect("initial paint");
    let plan0 = painter.upload_plan_for(&p0, size, stride);
    assert!(plan0.blit.is_none());
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan0);
    apply_present_rects(&mut present_surface, &cpu_buf, stride, plan0.present_rects);
    assert_eq!(cpu_buf, reference_frame(&first, size, stride));

    // Alternating left (dx < 0) and right (dx > 0) whole-pixel slides across tile boundaries.
    for step in 0..16u32 {
        let dx: i32 = if (step / 4) % 2 == 0 { 16 } else { -16 };
        shift_x += dx as f32;
        let insts = horizontal_pane_scene(size, clip, shift_x);
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, CLEAR_2D).srgb_blend(true), &mut Target::with_stride(&mut cpu_buf, size.0, size.1, stride))
            .expect("horizontal slide paint");
        assert!(p.scrolled.is_some_and(|(_, d)| d == (dx, 0)), "step {step}: expected ({dx}, 0), got {:?}", p.scrolled);
        let plan = painter.upload_plan_for(&p, size, stride);
        let blit = plan.blit.expect("step must emit horizontal ScrollBlit");
        assert_eq!(blit.src_y, blit.dst_y);
        assert_eq!(blit.dst_x as i32 - blit.src_x as i32, dx);
        let uploaded = apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, stride, plan.present_rects);
        let present_area = area_of(plan.present_rects);
        assert!(
            uploaded * 2 < present_area,
            "step {step}: exposed strip upload ({uploaded}) should stay much smaller than full footprint ({present_area})",
        );
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "step {step}: cpu_buf mismatch");
        assert_eq!(blit_surface, expected, "step {step}: blit_surface mismatch");
        assert_eq!(present_surface, expected, "step {step}: present_surface mismatch");
    }
}

#[test]
fn sidebar_toggle_with_moving_clip_and_stationary_pane_keeps_pixel_parity() {
    let size = (512u32, 320u32);
    let stride = size.0 as usize * 4;
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // Simulate a left sidebar widening from 64 -> 224 -> 96 in whole-pixel spring steps, pushing
    // the main pane right/left with its left clip edge tracking `sidebar_w` and right edge clamped
    // to the viewport width (`512`).
    let build = |sidebar_w: f32| -> Vec<Instance> {
        let mut out = vec![box_inst([0.0, 0.0, 512.0, 320.0], CLEAR_2D, NO_CLIP)];
        // Stationary top bar.
        out.push(box_inst([0.0, 0.0, 512.0, 32.0], [0.10, 0.12, 0.16, 1.0], NO_CLIP));
        // Sidebar panel on the left (grows/shrinks in width).
        out.push(box_inst([0.0, 32.0, sidebar_w, 288.0], [0.12, 0.14, 0.19, 1.0], [0.0, 32.0, sidebar_w, 320.0]));
        // Main pane pushed horizontally by `sidebar_w`, clip left edge moving with pane.
        let pane_clip = [sidebar_w, 32.0, 512.0, 320.0];
        for row in 0..8u32 {
            let y = 44.0 + row as f32 * 34.0;
            let fill = [0.18 + row as f32 * 0.06, 0.28 + (row % 3) as f32 * 0.14, 0.48, 1.0];
            out.push(box_inst([sidebar_w + 16.0, y, 280.0, 24.0], fill, pane_clip));
            out.push(box_inst([sidebar_w + 308.0, y + 4.0, 64.0, 16.0], [0.90, 0.65, 0.20, 1.0], pane_clip));
        }
        out
    };

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    for (idx, sw) in [64.0f32, 80.0, 112.0, 144.0, 128.0, 96.0].into_iter().enumerate() {
        let insts = build(sw);
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, CLEAR_2D).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
            .expect("sidebar toggle paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        if idx > 0 {
            let blit = plan.blit.expect("sliding main pane with moving clip must emit horizontal ScrollBlit");
            assert_ne!(blit.src_x, blit.dst_x);
            assert_eq!(blit.src_y, blit.dst_y);
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, stride, plan.present_rects);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "frame {idx} (sw={sw}): cpu_buf mismatch");
        assert_eq!(blit_surface, expected, "frame {idx} (sw={sw}): blit_surface mismatch");
        assert_eq!(present_surface, expected, "frame {idx} (sw={sw}): present_surface mismatch");
    }
}

#[test]
fn horizontal_slide_under_stationary_chrome_and_floating_overlay_has_no_smearing() {
    let size = (448u32, 320u32);
    let stride = size.0 as usize * 4;
    let clip = [64.0, 32.0, 448.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    let build = |shift_x: f32| -> Vec<Instance> {
        let mut out = horizontal_pane_scene(size, clip, shift_x);
        // Full-height sticky left column pinned inside the sliding pane clip.
        out.push(box_inst([64.0, 32.0, 40.0, 288.0], [0.14, 0.16, 0.22, 1.0], clip));
        out.push(box_inst([74.0, 60.0, 20.0, 80.0], [0.92, 0.72, 0.20, 1.0], clip));
        // Stationary floating overlay badge right in the middle of the shifting pane.
        out.push(box_inst([220.0, 140.0, 88.0, 36.0], [0.85, 0.20, 0.42, 1.0], NO_CLIP));
        out
    };

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    for (idx, sx) in [-200.0f32, -184.0, -160.0, -176.0, -200.0].into_iter().enumerate() {
        let insts = build(sx);
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, CLEAR_2D).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
            .expect("sticky overlay horizontal paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        if idx > 0 {
            let blit = plan.blit.expect("clean columns right of sticky column should still ScrollBlit");
            assert!(blit.dst_rect()[0] >= 104, "blit dst must stay clear of full-height sticky column: {blit:?}");
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, stride, plan.present_rects);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "frame {idx}: cpu_buf smeared");
        assert_eq!(blit_surface, expected, "frame {idx}: blit_surface smeared");
        assert_eq!(present_surface, expected, "frame {idx}: present_surface smeared");
    }
}

#[test]
fn horizontal_slide_respects_backdrop_blur_and_fractional_step_guards() {
    let size = (448u32, 320u32);
    let stride = size.0 as usize * 4;
    let clip = [0.0, 32.0, 448.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // 1. Overlapping BackdropBlur preserves horizontal ScrollBlit while present, across large
    // shifts (> blur reach), and across removal while remaining bit-exact with full repaint.
    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    for (idx, (sx, has_blur)) in [(-200.0f32, true), (-184.0, true), (-136.0, true), (-120.0, false), (-104.0, false)].into_iter().enumerate() {
        let mut insts = horizontal_pane_scene(size, clip, sx);
        if has_blur {
            insts.push(blur_inst([160.0, 100.0, 128.0, 96.0], 6.0, 0.9));
            insts.push(box_inst([160.0, 100.0, 128.0, 96.0], [0.25, 0.12, 0.18, 0.35], NO_CLIP));
        }
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, CLEAR_2D).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
            .expect("blur horizontal paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        if idx == 0 {
            assert!(plan.blit.is_none(), "initial horizontal frame must not emit ScrollBlit");
        } else {
            assert!(plan.blit.is_some(), "frame {idx} (has_blur={has_blur}) should preserve horizontal ScrollBlit");
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "blur frame {idx}: cpu_buf mismatch");
        assert_eq!(blit_surface, expected, "blur frame {idx}: blit_surface mismatch");
    }

    // 2. Fractional horizontal steps fall back cleanly and resume on integer deltas.
    let mut f_painter = CpuPainter::new(1);
    let mut f_cpu = vec![0u8; stride * size.1 as usize];
    let mut f_surf = vec![0u8; stride * size.1 as usize];
    for (idx, (sx, expect_blit)) in [(-200.0f32, false), (-199.5, false), (-187.0, false), (-171.0, true), (-170.25, false), (-154.25, true)].into_iter().enumerate() {
        let insts = horizontal_pane_scene(size, clip, sx);
        let p = f_painter
            .paint(&Scene::new(&insts, &atlas, &images, size, CLEAR_2D).srgb_blend(true), &mut Target::new(&mut f_cpu, size.0, size.1))
            .expect("fractional horizontal paint");
        let plan = f_painter.upload_plan_for(&p, size, stride);
        assert_eq!(plan.blit.is_some(), expect_blit, "frame {idx} (sx={sx}) blit mismatch");
        apply_scroll_plan(&mut f_surf, &f_cpu, size, stride, &plan);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(f_cpu, expected, "fractional frame {idx}: cpu mismatch");
        assert_eq!(f_surf, expected, "fractional frame {idx}: surf mismatch");
    }
}

#[test]
fn localized_patch_yields_horizontal_pane_slide_to_scroll_blit_and_2d_pan_matches_reference() {
    let size = (512u32, 320u32); // 8x10 = 80 tiles (<= LOCALIZED_MAX_TILES = 128)
    let stride = size.0 as usize * 4;
    let clip = [32.0, 32.0, 480.0, 288.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // 35 moving rects inside clip (<= LOCALIZED_MAX, touching ~56 tiles >= MIN_SCROLL_TILES):
    // must yield from `localized_patch` so horizontal and 2D diagonal `ScrollBlit` run.
    let build = |ox: f32, oy: f32| -> Vec<Instance> {
        let mut out = vec![box_inst([0.0, 0.0, 512.0, 320.0], CLEAR_2D, NO_CLIP)];
        for i in 0..35u32 {
            let col = i % 7;
            let row = i / 7;
            let x = 48.0 + col as f32 * 58.0 + ox;
            let y = 44.0 + row as f32 * 48.0 + oy;
            let fill = [0.18 + col as f32 * 0.10, 0.22 + row as f32 * 0.14, 0.78 - col as f32 * 0.06, 1.0];
            out.push(box_inst([x, y, 44.0, 36.0], fill, clip));
        }
        // Stationary badge inside clip to verify 2D overlap damage as well.
        out.push(box_inst([216.0, 136.0, 64.0, 24.0], [0.92, 0.25, 0.35, 1.0], NO_CLIP));
        out
    };

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];

    for (idx, (ox, oy, expected_delta)) in [
        (0.0f32, 0.0f32, None),
        (16.0, 0.0, Some((16, 0))),
        (0.0, 0.0, Some((-16, 0))),
        (-16.0, -16.0, Some((-16, -16))),
        (8.0, 0.0, Some((24, 16))),
    ]
    .into_iter()
    .enumerate()
    {
        let insts = build(ox, oy);
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, CLEAR_2D).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
            .expect("2d slide paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        if let Some(want) = expected_delta {
            assert!(p.scrolled.is_some_and(|(_, d)| d == want), "step {idx}: expected {want:?}, got {:?}", p.scrolled);
            assert!(plan.blit.is_some(), "step {idx}: expected ScrollBlit for delta {want:?}");
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "step {idx}: cpu_buf mismatch");
        assert_eq!(blit_surface, expected, "step {idx}: blit_surface mismatch");
    }
}

fn glyph_scene<'a>(
    insts: &'a [Instance],
    atlas: &'a Atlas,
    images: &'a ImageAtlas,
    page: &'a [u8],
    size: (u32, u32),
    resets: u64,
) -> Scene<'a> {
    let mut scene = Scene::new(insts, atlas, images, size, CLEAR_2D).srgb_blend(true);
    scene.glyph_pages = std::iter::once(Cow::Borrowed(page)).collect();
    scene.atlas_resets = resets;
    scene
}

#[test]
fn continuous_corner_stationary_header_over_horizontal_slide_never_smears() {
    let size = (448u32, 320u32);
    let stride = size.0 as usize * 4;
    let clip = [0.0, 0.0, 448.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // Stationary continuous-corner (negative radii) rounded header overlapping the sliding pane:
    // `r = -40` extends to `CONTINUOUS_K * 40 ≈ 61.15 px` from the left/right edges (`x = 18..79.15`
    // and `x = 368.85..430`), well past `|r| = 40` (`x = 18..58`).
    let header = Instance {
        rect: [18.0, 0.0, 412.0, 80.0],
        radii: [-40.0; 4],
        fill: [0.92, 0.36, 0.20, 0.88],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    // Shoulder band `[64, 144)` starts at `x = 64.5` (`q_x = 46.5 < CONTINUOUS_K * 40`), so it MUST
    // NOT pass `cols_alike`, while the straight middle `[128, 208)` (`q_x >= 110.5`) still passes.
    assert!(!cols_alike(&header, [64.0, 0.0, 144.0, 32.0]));
    assert!(cols_alike(&header, [128.0, 0.0, 208.0, 32.0]));

    // Symmetric check on a vertical stationary continuous-corner rail for `rows_alike`.
    let rail = Instance { rect: [0.0, 18.0, 80.0, 412.0], ..header };
    assert!(!rows_alike(&rail, [0.0, 64.0, 64.0, 112.0], false));
    assert!(rows_alike(&rail, [0.0, 128.0, 64.0, 192.0], false));

    let build = |shift_x: f32| -> Vec<Instance> {
        let mut out = horizontal_pane_scene(size, clip, shift_x);
        out.push(header);
        out
    };

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    for (idx, sx) in [-200.0f32, -216.0, -200.0, -184.0, -200.0].into_iter().enumerate() {
        let insts = build(sx);
        let p = painter
            .paint(
                &Scene::new(&insts, &atlas, &images, size, CLEAR_2D).srgb_blend(true),
                &mut Target::new(&mut cpu_buf, size.0, size.1),
            )
            .expect("continuous-corner horizontal paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        if idx > 0 {
            assert!(plan.blit.is_some(), "frame {idx}: straight middle should still emit horizontal ScrollBlit");
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, stride, plan.present_rects);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "frame {idx}: continuous-corner header smeared in cpu_buf");
        assert_eq!(blit_surface, expected, "frame {idx}: continuous-corner header smeared in blit_surface");
        assert_eq!(present_surface, expected, "frame {idx}: continuous-corner header smeared in present_surface");
    }
}

#[test]
fn glyph_atlas_reset_invalidates_scroll_blit_and_repaints_new_glyph_masks() {
    let size = (448u32, 320u32);
    let stride = size.0 as usize * 4;
    let clip = [32.0, 32.0, 448.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // Two distinct bitmap glyph masks occupying the exact same UV `(4, 4)` on page 0, simulating an
    // atlas eviction/reset that reassigns UV `(4, 4)` from a left-half bar to a right-half bar.
    let side = rune_text::ATLAS_SIZE as usize;
    let mut page_gen0 = vec![0u8; side * 32];
    let mut page_gen1 = vec![0u8; side * 32];
    for y in 4..16usize {
        for x in 4..10usize {
            page_gen0[y * side + x] = 255;
        }
        for x in 10..16usize {
            page_gen1[y * side + x] = 255;
        }
    }

    let build = |shift_x: f32| -> Vec<Instance> {
        let mut out = vec![box_inst([0.0, 0.0, size.0 as f32, size.1 as f32], CLEAR_2D, NO_CLIP)];
        for col in 0..20u32 {
            let x = clip[0] + 6.0 + col as f32 * 40.0 + shift_x;
            for row in 0..5u32 {
                let fill = [
                    0.20 + ((col * 29) % 70) as f32 / 100.0,
                    0.25 + ((row * 43 + col * 17) % 65) as f32 / 100.0,
                    0.30 + ((col * 61) % 60) as f32 / 100.0,
                    1.0,
                ];
                out.push(Instance {
                    rect: [x + 4.0, clip[1] + 12.0 + row as f32 * 48.0, 12.0, 12.0],
                    radii: [0.0; 4],
                    fill,
                    params: [0.0, KIND_GLYPH, 0.0, 1.0],
                    uv: [4.0, 4.0, 0.0, 0.0],
                    clip,
                    ..Instance::zeroed()
                });
            }
        }
        out
    };

    let ref_paint = |insts: &[Instance], page: &[u8], resets: u64| -> Vec<u8> {
        let scene = glyph_scene(insts, &atlas, &images, page, size, resets);
        let mut out = vec![0u8; stride * size.1 as usize];
        paint(&scene, &mut Target::new(&mut out, size.0, size.1), 1).expect("glyph reference paint");
        out
    };

    // Direct `scroll::plan` check: a shifted `Kind::Glyph` tile MUST NOT be marked clean when
    // `prev.atlas_resets != scene.atlas_resets`.
    let old_insts = build(-200.0);
    let old_scene = glyph_scene(&old_insts, &atlas, &images, &page_gen0, size, 0);
    let (old_bins, old_flags) = (Bins::of(&old_scene), old_scene.flags());
    let prev = Prev {
        bins: old_bins,
        instances: old_insts,
        spatial_nodes: Vec::new(),
        image_hashes: Vec::new(),
        atlas_resets: 0,
        flags: old_flags,
    };
    let next_insts = build(-184.0);
    let reset_scene = glyph_scene(&next_insts, &atlas, &images, &page_gen1, size, 1);
    let reset_bins = Bins::of(&reset_scene);
    let mut scratch = ScrollScratch::default();
    if let Some(shift) = plan(&prev, &reset_scene, &reset_bins, &ImageStamps::default(), &Spawn(1), &mut scratch) {
        for (t, &is_clean) in shift.clean.iter().enumerate() {
            let has_glyph = reset_bins
                .tile(t)
                .iter()
                .any(|&idx| next_insts[idx as usize].params[1] == KIND_GLYPH);
            assert!(!(is_clean && has_glyph), "tile {t} with shifted glyph must not be clean across atlas reset");
        }
    }

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];

    let frames = [
        (-200.0f32, page_gen0.as_slice(), 0u64, false), // initial frame
        (-184.0, page_gen0.as_slice(), 0, true),        // same atlas gen -> horizontal ScrollBlit fires
        (-168.0, page_gen1.as_slice(), 1, false),       // atlas reset + reassigned UV -> ScrollBlit MUST be disabled
        (-152.0, page_gen1.as_slice(), 1, true),        // steady gen 1 -> horizontal ScrollBlit resumes
    ];
    for (idx, &(sx, page, resets, expect_blit)) in frames.iter().enumerate() {
        let insts = build(sx);
        let scene = glyph_scene(&insts, &atlas, &images, page, size, resets);
        let p = painter
            .paint(&scene, &mut Target::new(&mut cpu_buf, size.0, size.1))
            .expect("glyph scroll paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        assert_eq!(plan.blit.is_some(), expect_blit, "frame {idx} (resets={resets}) blit mismatch");
        if !expect_blit && idx == 2 {
            assert!(p.scrolled.is_none(), "frame 2 atlas reset must not report a scroll shift");
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        let expected = ref_paint(&insts, page, resets);
        assert_eq!(cpu_buf, expected, "frame {idx}: cpu_buf kept stale glyph pixels across atlas reset");
        assert_eq!(blit_surface, expected, "frame {idx}: blit_surface kept stale glyph pixels across atlas reset");
    }
    assert_ne!(ref_paint(&build(-168.0), &page_gen0, 0), ref_paint(&build(-168.0), &page_gen1, 1));
}
