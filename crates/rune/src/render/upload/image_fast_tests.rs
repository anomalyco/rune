use super::image_fast::{
    MAX_CLAMPED_ORIGIN, MAX_UNIT_SPAN, MAX_WRAPPED_COORD, UNIT_SPAN_EPS,
    is_promotable_unit_image, is_unit_aligned_image, prepare_promoted_subslice, write_promoted_with,
};
use super::*;

fn unit_image(x: f32, y: f32, w: f32, h: f32, flags: u32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, flags as f32, 1.0],
        uv: [12.0, 24.0, w, h],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn wrapped_unit_image(rect: [f32; 4], border: [f32; 4], wrap: u32, flags: u32) -> Instance {
    Instance {
        rect,
        border,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, flags as f32, wrap as f32],
        uv: [4.0, 8.0, border[2], border[3]],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn rect_inst(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.4, 0.6, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn promotes_exact_unit_clamped_images_and_preserves_other_flags() {
    let combinations = [
        0u32,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED,
        shader_consts::IMAGE_FLAG_TINT,
        shader_consts::IMAGE_FLAG_DISPLAY_P3,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_TINT,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_DISPLAY_P3,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED
            | shader_consts::IMAGE_FLAG_TINT
            | shader_consts::IMAGE_FLAG_DISPLAY_P3,
    ];
    let mut scratch = Vec::new();
    for flags in combinations {
        let inst = unit_image(10.0, 20.0, 640.0, 480.0, flags);
        assert!(is_unit_aligned_image(&inst));
        assert!(is_promotable_unit_image(&inst));
        let input = [inst];
        let (first, out, end) = prepare_promoted_subslice(&input, &mut scratch).expect("single unit image");
        assert_eq!((first, end), (0, 1));
        assert_eq!(
            out[0].params[2] as u32,
            flags | shader_consts::IMAGE_FLAG_NEAREST,
            "flags={flags:#x} must gain only IMAGE_FLAG_NEAREST",
        );
        // Caller slice stays unmodified so Damage / held baselines stay exact.
        assert_eq!(input[0].params[2] as u32, flags);
    }

    // Wrap param 0 is also clamped in shader.wgsl (`wrap <= 1u`).
    let mut wrap0 = unit_image(0.0, 0.0, 128.0, 128.0, 0);
    wrap0.params[3] = 0.0;
    assert!(is_promotable_unit_image(&wrap0));

    // Partially scrolled off-screen with negative integer origin promotes cleanly.
    let scrolled = unit_image(-320.0, -960.0, 640.0, 640.0, 0);
    assert!(is_promotable_unit_image(&scrolled));

    // Rounded corners still sample at exact integer pixel centres and promote.
    let mut rounded = unit_image(16.0, 32.0, 580.0, 720.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    rounded.radii = [24.0; 4];
    assert!(is_promotable_unit_image(&rounded));

    // 1x1 image and negative-zero coordinates promote cleanly.
    let tiny = unit_image(-0.0, -0.0, 1.0, 1.0, 0);
    assert!(is_promotable_unit_image(&tiny));
}

#[test]
fn skips_copy_when_no_instance_is_promotable() {
    let already_nearest = unit_image(0.0, 0.0, 64.0, 64.0, shader_consts::IMAGE_FLAG_NEAREST);
    assert!(is_unit_aligned_image(&already_nearest));
    assert!(!is_promotable_unit_image(&already_nearest));

    let mut scaled = unit_image(0.0, 0.0, 64.0, 64.0, 0);
    scaled.uv[2] = 128.0;
    let slice = [rect_inst(0.0, 0.0, 100.0, 50.0), already_nearest, scaled];
    let mut scratch = Vec::new();
    assert!(prepare_promoted_subslice(&slice, &mut scratch).is_none());
    let mut emitted = Vec::new();
    write_promoted_with(&mut scratch, 3, &slice, |offset, bytes| emitted.push((offset, bytes.len())));
    assert_eq!(emitted, vec![(3 * size_of::<Instance>() as u64, std::mem::size_of_val(&slice))]);
    assert_eq!(scratch.capacity(), 0, "scratch must not allocate when nothing promotes");
}

#[test]
fn rejects_scaled_fractional_non_finite_and_out_of_range_images() {
    let base = unit_image(10.0, 20.0, 64.0, 64.0, 0);
    let cases: [(&str, Instance); 18] = [
        ("non-image rect", rect_inst(10.0, 20.0, 64.0, 64.0)),
        ("scaled width", Instance { uv: [12.0, 24.0, 65.0, 64.0], ..base }),
        ("scaled height", Instance { uv: [12.0, 24.0, 64.0, 63.0], ..base }),
        ("slightly scaled past eps", Instance { uv: [12.0, 24.0, 64.0 + UNIT_SPAN_EPS * 2.0, 64.0], ..base }),
        ("fractional rect.x", Instance { rect: [10.25, 20.0, 64.0, 64.0], ..base }),
        ("fractional rect.y", Instance { rect: [10.0, 20.5, 64.0, 64.0], ..base }),
        ("fractional rect.w", Instance { rect: [10.0, 20.0, 64.5, 64.0], uv: [12.0, 24.0, 64.5, 64.0], ..base }),
        ("fractional uv.x", Instance { uv: [12.5, 24.0, 64.0, 64.0], ..base }),
        ("negative uv.y", Instance { uv: [12.0, -1.0, 64.0, 64.0], ..base }),
        ("sub-texel crop", Instance { rect: [10.0, 20.0, 0.5, 64.0], uv: [12.0, 24.0, 0.5, 64.0], ..base }),
        ("zero width", Instance { rect: [10.0, 20.0, 0.0, 64.0], uv: [12.0, 24.0, 0.0, 64.0], ..base }),
        ("oversized span", Instance { rect: [0.0, 0.0, MAX_UNIT_SPAN + 1.0, 64.0], uv: [0.0, 0.0, MAX_UNIT_SPAN + 1.0, 64.0], ..base }),
        ("origin beyond precision bound", Instance { rect: [MAX_CLAMPED_ORIGIN + 1.0, 0.0, 64.0, 64.0], ..base }),
        ("uv origin beyond bound", Instance { uv: [MAX_CLAMPED_ORIGIN + 1.0, 0.0, 64.0, 64.0], ..base }),
        ("nan rect", Instance { rect: [f32::NAN, 0.0, 64.0, 64.0], ..base }),
        ("inf uv", Instance { uv: [0.0, 0.0, f32::INFINITY, 64.0], ..base }),
        ("negative flags", Instance { params: [0.0, KIND_IMAGE, -1.0, 1.0], ..base }),
        ("huge flags", Instance { params: [0.0, KIND_IMAGE, 1024.0, 1.0], ..base }),
    ];
    for (label, inst) in cases {
        assert!(!is_promotable_unit_image(&inst), "{label} must stay bilinear");
    }
}

#[test]
fn absorbs_exact_unit_crop_float_residual_within_epsilon() {
    // Reproduces `(x1 - x0) * iw` rounding for exact 1:1 `SurfaceFit::Fill` / `unscaled` crops
    // (e.g. 400 px crop from a 600 px source texture).
    let sx = 400.0_f32 / 600.0_f32;
    let x0 = (1.0_f32 - sx) * 0.5_f32;
    let x1 = (1.0_f32 + sx) * 0.5_f32;
    let uv_h = (x1 - x0) * 600.0_f32;
    let mut inst = unit_image(0.0, 0.0, 580.0, 400.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    inst.uv = [0.0, 100.0, 580.0, uv_h];
    assert!(
        (uv_h - 400.0).abs() <= UNIT_SPAN_EPS,
        "test fixture residual {} should be within UNIT_SPAN_EPS",
        (uv_h - 400.0).abs(),
    );
    assert!(is_promotable_unit_image(&inst));
}

#[test]
fn wrapped_unit_images_promote_only_when_exact_and_bounded() {
    for wrap in [
        shader_consts::IMAGE_WRAP_EXTEND,
        shader_consts::IMAGE_WRAP_REPEAT,
        shader_consts::IMAGE_WRAP_MIRROR,
    ] {
        let ok = wrapped_unit_image([0.0, 0.0, 320.0, 240.0], [16.0, 32.0, 64.0, 64.0], wrap, 0);
        assert!(is_promotable_unit_image(&ok), "wrap={wrap} exact 1:1 should promote");

        let frac_border = wrapped_unit_image([0.0, 0.0, 320.0, 240.0], [16.5, 32.0, 64.0, 64.0], wrap, 0);
        assert!(!is_promotable_unit_image(&frac_border), "wrap={wrap} fractional border must stay bilinear");

        let mut eps_uv = ok;
        eps_uv.uv[2] = 64.0 - UNIT_SPAN_EPS * 0.5;
        assert!(!is_promotable_unit_image(&eps_uv), "wrap={wrap} non-exact uv.zw must stay bilinear");

        let far = wrapped_unit_image(
            [MAX_WRAPPED_COORD + 1.0, 0.0, 64.0, 64.0],
            [0.0, 0.0, 64.0, 64.0],
            wrap,
            0,
        );
        assert!(!is_promotable_unit_image(&far), "wrap={wrap} far rect must stay bilinear");

        let zero_border = wrapped_unit_image([0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 0.0, 64.0], wrap, 0);
        assert!(!is_promotable_unit_image(&zero_border), "wrap={wrap} zero border must stay bilinear");
    }
}

#[test]
fn mixed_span_promotes_only_eligible_entries_and_matches_bilinear_cpu_paint() {
    let r = rect_inst(0.0, 0.0, 16.0, 16.0);
    let mut scaled = unit_image(0.0, 0.0, 16.0, 16.0, 0);
    scaled.uv = [0.0, 0.0, 8.0, 8.0];
    let exact = unit_image(4.0, 6.0, 8.0, 8.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    let near = unit_image(12.0, 6.0, 8.0, 8.0, shader_consts::IMAGE_FLAG_NEAREST);
    let input = [r, scaled, exact, near];

    let mut scratch = Vec::new();
    let start = 17usize;
    let stride = size_of::<Instance>();
    let mut gpu_buf = vec![Instance::zeroed(); start + input.len()];
    let mut spans = Vec::new();
    write_promoted_with(&mut scratch, start, &input, |offset, bytes| {
        spans.push((offset, bytes.len()));
        let off = offset as usize;
        let dst: &mut [u8] = bytemuck::cast_slice_mut(&mut gpu_buf);
        dst[off..off + bytes.len()].copy_from_slice(bytes);
    });
    assert_eq!(
        spans,
        vec![
            ((start * stride) as u64, 2 * stride),
            (((start + 2) * stride) as u64, stride),
            (((start + 3) * stride) as u64, stride),
        ],
        "must emit prefix, promoted middle, and suffix at exact non-zero start offsets",
    );
    let uploaded = &gpu_buf[start..];
    assert_eq!(uploaded[0].params, r.params);
    assert_eq!(uploaded[1].params[2] as u32, 0);
    assert_eq!(
        uploaded[2].params[2] as u32,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_NEAREST,
    );
    assert_eq!(uploaded[3].params[2] as u32, shader_consts::IMAGE_FLAG_NEAREST);
    assert_eq!(input[2].params[2] as u32, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    assert!(scratch.is_empty() && scratch.capacity() < 8);

    // Deterministic CPU paint parity: asymmetric 4x4 RGBA tile drawn 1:1 with Linear vs Nearest
    // produces byte-identical BGRA output for clamped, cropped, and wrapped draws.
    let mut images = ImageAtlas::default();
    let tile = crate::pixels::Pixels::new();
    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u8 {
        for x in 0..4u8 {
            rgba.extend_from_slice(&[x * 75 + 10, y * 70 + 15, (x ^ y) * 60 + 20, if x == 3 && y == 3 { 160 } else { 255 }]);
        }
    }
    tile.set(4, 4, rgba);
    let (placed, _) = images.place_at(&tile, [4.0, 4.0], None).expect("atlas slot");
    let uv = [placed.rect[0] as f32, placed.rect[1] as f32, 4.0, 4.0];
    let base_flags = if placed.premultiplied { shader_consts::IMAGE_FLAG_PREMULTIPLIED } else { 0 };
    let build = |extra: u32| -> Vec<Instance> {
        vec![
            Instance {
                rect: [2.0, 2.0, 4.0, 4.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [placed.page as f32, KIND_IMAGE, (base_flags | extra) as f32, 1.0],
                uv,
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            Instance {
                rect: [8.0, 2.0, 12.0, 12.0],
                border: [8.0, 2.0, 4.0, 4.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [placed.page as f32, KIND_IMAGE, (base_flags | extra) as f32, shader_consts::IMAGE_WRAP_REPEAT as f32],
                uv,
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            Instance {
                rect: [22.0, 2.0, 12.0, 12.0],
                border: [22.0, 2.0, 4.0, 4.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                params: [placed.page as f32, KIND_IMAGE, (base_flags | extra) as f32, shader_consts::IMAGE_WRAP_MIRROR as f32],
                uv,
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
        ]
    };
    let (w, h) = (36u32, 16u32);
    let clear = [0.1, 0.1, 0.12, 1.0];
    let atlas = Atlas::new();
    let lin_insts = build(0);
    let near_insts = build(shader_consts::IMAGE_FLAG_NEAREST);
    for inst in &lin_insts {
        assert!(is_promotable_unit_image(inst));
    }
    let mut lin_px = vec![0u8; (w * h * 4) as usize];
    let mut near_px = vec![0u8; (w * h * 4) as usize];
    let lin_scene = cpu_boot::Scene::new(&lin_insts, &atlas, &images, (w, h), clear).srgb_blend(true);
    let near_scene = cpu_boot::Scene::new(&near_insts, &atlas, &images, (w, h), clear).srgb_blend(true);
    cpu_boot::paint(&lin_scene, &mut cpu_boot::Target::new(&mut lin_px, w, h), 1).expect("paint linear");
    cpu_boot::paint(&near_scene, &mut cpu_boot::Target::new(&mut near_px, w, h), 1).expect("paint nearest");
    assert_eq!(lin_px, near_px, "1:1 single-tap promotion must be byte-identical to bilinear");
}

#[test]
fn single_tap_matches_explicit_four_tap_bilinear_weights_across_unit_and_cropped_spans() {
    // Directly evaluate shader.wgsl's nearest vs 4-tap bilinear weights on a 1D span across
    // standard sizes, negative scrolled origins, and exact 1:1 crop float residuals.
    let eval_max_weight_err = |origin: f32, dw: u32, uv_w: f32| -> f32 {
        let hi = (uv_w as i32).saturating_sub(1).max(0);
        let mut worst = 0.0_f32;
        for k in -1..=(dw as i32) {
            let screen = origin + k as f32 + 0.5;
            let uv_pos = (screen - origin) * uv_w / dw as f32;
            let near_t = (uv_pos.floor() as i32).clamp(0, hi);
            let local = uv_pos - 0.5;
            let base = local.floor();
            let f = local - base;
            let t0 = (base as i32).clamp(0, hi);
            let t1 = (base as i32 + 1).clamp(0, hi);
            let mut w_near = 0.0_f32;
            if t0 == near_t {
                w_near += 1.0 - f;
            }
            if t1 == near_t {
                w_near += f;
            }
            worst = worst.max((1.0 - w_near).abs());
        }
        worst
    };

    for &dw in &[1u32, 2, 7, 16, 49, 100, 360, 480, 580, 640, 1220, 2048, 4095] {
        for &origin in &[0.0_f32, 17.0, -320.0, -4096.0] {
            let err = eval_max_weight_err(origin, dw, dw as f32);
            assert!(err * 255.0 < 0.25, "exact 1:1 dw={dw} origin={origin}: err={err}");
        }
    }
    for &iw in &[100u32, 480, 600, 640, 1080] {
        for &dw in &[1u32, 33, 99, iw / 2, iw - 1, iw] {
            let sx = dw as f32 / iw as f32;
            let x0 = (1.0 - sx) * 0.5;
            let x1 = (1.0 + sx) * 0.5;
            let uv_w = (x1 - x0) * iw as f32;
            let err = eval_max_weight_err(0.0, dw, uv_w);
            assert!(err * 255.0 < 0.25, "cropped 1:1 iw={iw} dw={dw} uv_w={uv_w}: err={err}");
        }
    }
}

#[test]
fn prepare_promoted_subslice_bounds_scratch_to_first_through_last_promotable_image() {
    let mut input = vec![rect_inst(0.0, 0.0, 16.0, 16.0); 1000];
    let mut scratch = Vec::new();
    assert!(prepare_promoted_subslice(&input, &mut scratch).is_none());
    assert_eq!(scratch.capacity(), 0, "no promotable images must allocate zero scratch");

    input[500] = unit_image(4.0, 6.0, 16.0, 16.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    let (first, promoted, end) = prepare_promoted_subslice(&input, &mut scratch).expect("single image");
    assert_eq!((first, end, promoted.len()), (500, 501, 1));
    assert_eq!(
        promoted[0].params[2] as u32,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_NEAREST,
    );
    assert_eq!(input[500].params[2] as u32, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    assert!(scratch.capacity() < 32, "scratch must not copy the 999 surrounding rects: cap={}", scratch.capacity());

    input[505] = unit_image(24.0, 6.0, 16.0, 16.0, 0);
    let (first, promoted, end) = prepare_promoted_subslice(&input, &mut scratch).expect("two images");
    assert_eq!((first, end, promoted.len()), (500, 506, 6));
    assert_eq!(
        promoted[0].params[2] as u32,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_NEAREST,
    );
    assert_eq!(promoted[2].params, input[502].params);
    assert_eq!(promoted[5].params[2] as u32, shader_consts::IMAGE_FLAG_NEAREST);
    assert!(scratch.capacity() < 32);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_dx12_pinned_populates_image_fast_slot_with_zero_validation_errors() {
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    if gpu.backend() != rune_gpu::Backend::Dx12 {
        return;
    }
    let scope = gpu.device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let mut renderer = crate::render::Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
    renderer.start_pinned(&gpu.device);
    renderer.wait_pinned();
    let pinned = renderer.pinned.as_ref().expect("pinned slots populated");
    assert!(
        pinned
            .get(crate::render::variant::PINNED_SLOT_IMAGE_FAST)
            .and_then(Option::as_ref)
            .is_some(),
        "Windows DX12 start_pinned must populate PINNED_SLOT_IMAGE_FAST from image_fast.dxbc",
    );
    assert!(
        rune_core::task::block_on(scope.pop()).is_none(),
        "PINNED_SLOT_IMAGE_FAST creation must emit zero DX12 validation errors",
    );
}
