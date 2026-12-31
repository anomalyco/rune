use super::super::super::{Image, Scene, Target, blend, paint};
use super::super::Clip;
use super::{PreparedImage, is_span_opaque, swizzle_opaque_rgba_to_bgra};
use rune_image::pixels::{ImageAtlas, Pixels};
use rune_paint::shader_consts as sc;
use rune_paint::{Instance, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP, pack_fade};
use rune_text::Atlas;

/// Scalar reference oracle mirroring pre-C2.1 `Painter::image`: evaluates `shade::image`,
/// `Clip::alpha`, and `blend::over_rgba` pixel-by-pixel with zero span specialization or hoisting.
fn oracle_paint_images(
    instances: &[Instance],
    images: &ImageAtlas,
    size: (u32, u32),
    clear: [f32; 4],
) -> Vec<u8> {
    let (w, h) = size;
    let clear_f = clear.map(|c| c.clamp(0.0, 1.0) * 255.0);
    let clear_px = [
        blend::q(clear_f[2]),
        blend::q(clear_f[1]),
        blend::q(clear_f[0]),
        blend::q(clear_f[3]),
    ];
    let mut out = vec![0u8; (w * h * 4) as usize];
    for px in out.as_chunks_mut::<4>().0 {
        *px = clear_px;
    }
    for inst in instances {
        let Some(page_src) = images.pages.get(inst.params[0] as usize) else {
            continue;
        };
        let page = Image::untracked(
            page_src.width,
            std::borrow::Cow::Borrowed(page_src.data()),
        );
        let clip = Clip::of(inst);
        let b = inst.pixel_bounds(w as i32, h as i32);
        for y in b[1]..b[3] {
            for x in b[0]..b[2] {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let c = super::super::image(inst, &page, p);
                if c == [0.0; 4] {
                    continue;
                }
                let a = clip.alpha(p);
                let ca = c.map(|v| v * a);
                if ca[0].max(ca[1]).max(ca[2]).max(ca[3]) * 255.0 <= 0.5 {
                    continue;
                }
                let at = (y as usize * w as usize + x as usize) * 4;
                blend::over_rgba(&mut out[at..at + 4], ca);
            }
        }
    }
    out
}

fn make_rgba_pattern(w: u32, h: u32, alpha: impl Fn(u32, u32) -> u8) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let a = alpha(x, y);
            let r = ((x.wrapping_mul(37).wrapping_add(y.wrapping_mul(13))) & 0xff) as u8;
            let g = ((x.wrapping_mul(17).wrapping_add(y.wrapping_mul(53))) & 0xff) as u8;
            let b = ((x.wrapping_mul(71).wrapping_add(y.wrapping_mul(29))) & 0xff) as u8;
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    out
}

fn place_pixels(images: &mut ImageAtlas, w: u32, h: u32, rgba: Vec<u8>) -> rune_image::pixels::Placed {
    let px = Pixels::new();
    px.set(w, h, rgba);
    images
        .place(&px, [w as f32, h as f32])
        .expect("places test image in atlas")
}

fn image_inst(
    rect: [f32; 4],
    placed: rune_image::pixels::Placed,
    flags: u32,
    wrap: u32,
) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [placed.page as f32, KIND_IMAGE, flags as f32, wrap as f32],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn assert_matches_oracle(
    label: &str,
    instances: &[Instance],
    images: &ImageAtlas,
    size: (u32, u32),
    clear: [f32; 4],
) -> super::super::super::Report {
    let atlas = Atlas::new();
    let scene = Scene::new(instances, &atlas, images, size, clear).srgb_blend(true);
    let mut actual_1 = vec![0u8; (size.0 * size.1 * 4) as usize];
    let report = paint(&scene, &mut Target::new(&mut actual_1, size.0, size.1), 1)
        .expect("CPU paint succeeds");
    let expected = oracle_paint_images(instances, images, size, clear);
    assert_eq!(actual_1, expected, "{label}: single-threaded output differs from scalar oracle");

    let mut actual_2 = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&scene, &mut Target::new(&mut actual_2, size.0, size.1), 2)
        .expect("multi-threaded CPU paint succeeds");
    assert_eq!(actual_2, expected, "{label}: multi-threaded output differs from scalar oracle");
    report
}

#[test]
fn srgb_round_trip_matches_opaque_byte_swizzle_for_all_256_values() {
    let (_, round_trip) = super::super::image::srgb_tables();
    for b in 0u8..=255 {
        assert_eq!(
            blend::q(round_trip[b as usize] * 255.0),
            b,
            "sRGB decode->encode->quantize must preserve opaque byte {b} bit-exactly"
        );
    }
    let src = [[10u8, 20, 30, 255], [200, 100, 50, 255], [0, 255, 128, 255]];
    assert!(is_span_opaque(&src));
    let mut dst = [[0u8; 4]; 3];
    swizzle_opaque_rgba_to_bgra(&mut dst, &src);
    assert_eq!(
        dst,
        [[30, 20, 10, 255], [50, 100, 200, 255], [128, 255, 0, 255]]
    );
    assert!(!is_span_opaque(&[[10, 20, 30, 255], [10, 20, 30, 254]]));
}

#[test]
fn opaque_1to1_srgb_unrounded_uses_zero_scalar_calls_and_matches_oracle() {
    let (w, h) = (160u32, 96u32);
    let clear = [0.08, 0.12, 0.18, 1.0];
    let mut images = ImageAtlas::default();
    // Guard slot first so our target images land at non-zero atlas offsets beside bright magenta.
    let _guard = place_pixels(&mut images, 16, 16, [255, 0, 255, 255].repeat(256));
    let p_straight = place_pixels(&mut images, 137, 71, make_rgba_pattern(137, 71, |_, _| 255));
    let p_premul = place_pixels(&mut images, 65, 37, make_rgba_pattern(65, 37, |_, _| 255));

    // Straight opaque 1:1 sRGB crossing multiple 64x32 tile boundaries.
    let inst_straight = image_inst([11.0, 9.0, 137.0, 71.0], p_straight, 0, 1);
    let r1 = assert_matches_oracle("opaque 1:1 straight sRGB", &[inst_straight], &images, (w, h), clear);
    assert_eq!(r1.shaded_px, 0, "opaque 1:1 sRGB interior must do 0 scalar shader calls");
    assert_eq!(r1.span_px, 137 * 71);

    // Premultiplied opaque 1:1 sRGB (same fast swizzle because alpha == 255 is exact for both).
    let inst_premul = image_inst(
        [23.0, 19.0, 65.0, 37.0],
        p_premul,
        sc::IMAGE_FLAG_PREMULTIPLIED,
        1,
    );
    let r2 = assert_matches_oracle("opaque 1:1 premul sRGB", &[inst_premul], &images, (w, h), clear);
    assert_eq!(r2.shaded_px, 0, "opaque 1:1 premul sRGB interior must do 0 scalar shader calls");
    assert_eq!(r2.span_px, 65 * 37);

    // Scrolled partially offscreen (negative rect origin) opaque 1:1 sRGB.
    let inst_neg = image_inst([-7.0, -5.0, 65.0, 37.0], p_premul, sc::IMAGE_FLAG_NEAREST, 1);
    let r3 = assert_matches_oracle("scrolled negative origin opaque 1:1", &[inst_neg], &images, (w, h), clear);
    assert_eq!(r3.shaded_px, 0, "scrolled opaque 1:1 interior must do 0 scalar shader calls");
    assert_eq!(r3.span_px, (65 - 7) * (37 - 5));
}

#[test]
fn rounded_corners_opaque_1to1_splits_interior_fast_and_aa_edges_bit_exact() {
    let (w, h) = (160u32, 96u32);
    let clear = [0.05, 0.09, 0.14, 1.0];
    let mut images = ImageAtlas::default();
    let p_sq = place_pixels(&mut images, 48, 48, make_rgba_pattern(48, 48, |_, _| 255));
    let p_odd = place_pixels(&mut images, 31, 17, make_rgba_pattern(31, 17, |_, _| 255));

    // Uniform circular corners.
    let mut uniform = image_inst([8.0, 8.0, 48.0, 48.0], p_sq, 0, 1);
    uniform.radii = [10.0; 4];
    let r_u = assert_matches_oracle("rounded uniform circular", &[uniform], &images, (w, h), clear);
    assert!(r_u.span_px > 0, "rounded interior must hit fast swizzle span path");
    assert!(r_u.shaded_px > 0, "rounded AA corners must hit exact scalar edge path");

    // Asymmetric mixed circular corners.
    let mut mixed = image_inst([64.0, 12.0, 48.0, 48.0], p_sq, sc::IMAGE_FLAG_PREMULTIPLIED, 1);
    mixed.radii = [0.0, 12.0, 4.0, 18.0];
    let r_m = assert_matches_oracle("rounded asymmetric circular", &[mixed], &images, (w, h), clear);
    assert!(r_m.span_px > 0 && r_m.shaded_px > 0);

    // Continuous (negative) corners + odd-height asymmetric continuous corner midpoint row.
    let mut cont = image_inst([12.0, 20.0, 48.0, 48.0], p_sq, 0, 1);
    cont.radii = [-10.0; 4];
    let mut odd_cont = image_inst([80.0, 15.0, 31.0, 17.0], p_odd, 0, 1);
    odd_cont.radii = [-9.0, 0.0, 0.0, 0.0];
    let r_c = assert_matches_oracle(
        "rounded continuous + odd asymmetric",
        &[cont, odd_cont],
        &images,
        (w, h),
        clear,
    );
    assert!(r_c.span_px > 0 && r_c.shaded_px > 0);
}

#[test]
fn mixed_alpha_and_translucent_1to1_straight_and_premul_match_oracle() {
    let (w, h) = (128u32, 64u32);
    let clear = [0.22, 0.34, 0.56, 1.0];
    let mut images = ImageAtlas::default();
    let p_mix = place_pixels(
        &mut images,
        40,
        40,
        make_rgba_pattern(40, 40, |x, y| match (x + y) % 5 {
            0 => 0,
            1 => 255,
            2 => 64,
            3 => 173,
            _ => 254,
        }),
    );
    let p_opaque = place_pixels(&mut images, 32, 32, make_rgba_pattern(32, 32, |_, _| 255));

    let straight_mix = image_inst([4.0, 6.0, 40.0, 40.0], p_mix, 0, 1);
    let premul_mix = image_inst([48.0, 6.0, 40.0, 40.0], p_mix, sc::IMAGE_FLAG_PREMULTIPLIED, 1);
    let mut translucent_inst = image_inst([92.0, 8.0, 32.0, 32.0], p_opaque, 0, 1);
    translucent_inst.fill[3] = 0.65;
    let mut zero_opacity = image_inst([4.0, 4.0, 32.0, 32.0], p_opaque, 0, 1);
    zero_opacity.fill[3] = 0.0;

    assert_matches_oracle(
        "mixed alpha straight + premul + translucent opacity",
        &[straight_mix, premul_mix, translucent_inst, zero_opacity],
        &images,
        (w, h),
        clear,
    );
}

#[test]
fn tinted_images_straight_and_premul_match_oracle() {
    let (w, h) = (128u32, 64u32);
    let clear = [0.1, 0.15, 0.2, 1.0];
    let mut images = ImageAtlas::default();
    let p_mask = place_pixels(
        &mut images,
        24,
        24,
        make_rgba_pattern(24, 24, |x, y| ((x * 11 + y * 7) % 256) as u8),
    );
    let page = Image::untracked(
        images.pages[p_mask.page].width,
        std::borrow::Cow::Borrowed(images.pages[p_mask.page].data()),
    );

    // Even a WHITE tint ([1,1,1,1]) on a 1:1 image must NOT take direct RGBA->BGRA swizzle.
    let mut white_tint = image_inst([4.0, 4.0, 24.0, 24.0], p_mask, sc::IMAGE_FLAG_TINT, 1);
    white_tint.fill = [1.0, 1.0, 1.0, 1.0];
    assert!(
        PreparedImage::new(&white_tint, &page)
            .expect("valid tinted image")
            .direct_1to1()
            .is_none(),
        "tinted images must stay on the scalar tint path"
    );

    let mut color_tint = image_inst(
        [36.0, 8.0, 24.0, 24.0],
        p_mask,
        sc::IMAGE_FLAG_TINT | sc::IMAGE_FLAG_PREMULTIPLIED,
        1,
    );
    color_tint.fill = [0.18, 0.52, 0.85, 0.9];
    color_tint.radii = [5.0; 4];

    let mut clear_tint = image_inst([68.0, 8.0, 24.0, 24.0], p_mask, sc::IMAGE_FLAG_TINT, 1);
    clear_tint.fill = [0.0; 4];
    assert!(
        PreparedImage::new(&clear_tint, &page).is_none(),
        "fully transparent tint short-circuits cleanly"
    );

    assert_matches_oracle(
        "tinted straight + premul + clear",
        &[white_tint, color_tint, clear_tint],
        &images,
        (w, h),
        clear,
    );
}

#[test]
fn scaled_and_filtered_images_nearest_and_bilinear_match_oracle() {
    let (w, h) = (160u32, 96u32);
    let clear = [0.07, 0.11, 0.16, 1.0];
    let mut images = ImageAtlas::default();
    let _guard = place_pixels(&mut images, 8, 8, [255, 0, 255, 255].repeat(64));
    let p_src = place_pixels(
        &mut images,
        16,
        16,
        make_rgba_pattern(16, 16, |x, y| if (x + y) % 3 == 0 { 160 } else { 255 }),
    );

    let mut upscaled_bilinear = image_inst([4.25, 6.75, 37.5, 29.25], p_src, 0, 1);
    upscaled_bilinear.radii = [4.0; 4];

    let upscaled_nearest = image_inst([48.0, 6.0, 33.0, 27.0], p_src, sc::IMAGE_FLAG_NEAREST, 1);
    let downscaled_premul = image_inst(
        [88.0, 10.0, 11.0, 9.0],
        p_src,
        sc::IMAGE_FLAG_PREMULTIPLIED,
        1,
    );

    // Sub-texel crop (0 < uv < 1) must clamp cleanly to lo.
    let mut sub_texel = image_inst([108.0, 10.0, 16.0, 16.0], p_src, sc::IMAGE_FLAG_NEAREST, 1);
    sub_texel.uv = [p_src.rect[0] as f32 + 2.0, p_src.rect[1] as f32 + 3.0, 0.5, 0.5];

    // UNIT_SPAN_EPS mismatch (uv[2] slightly below rect[2]) must stay off direct_1to1 and match oracle.
    let mut eps_mismatch = image_inst([10.0, 48.0, 16.0, 16.0], p_src, 0, 1);
    eps_mismatch.uv[2] = 15.999_9;
    let page = Image::untracked(
        images.pages[p_src.page].width,
        std::borrow::Cow::Borrowed(images.pages[p_src.page].data()),
    );
    assert!(
        PreparedImage::new(&eps_mismatch, &page)
            .expect("valid eps mismatch")
            .direct_1to1()
            .is_none(),
        "sub-integer uv/rect mismatch must not take direct_1to1"
    );

    assert_matches_oracle(
        "scaled/filtered nearest + bilinear + sub-texel + eps mismatch",
        &[
            upscaled_bilinear,
            upscaled_nearest,
            downscaled_premul,
            sub_texel,
            eps_mismatch,
        ],
        &images,
        (w, h),
        clear,
    );
}

#[test]
fn wrapped_images_extend_repeat_mirror_nearest_and_bilinear_match_oracle() {
    let (w, h) = (176u32, 96u32);
    let clear = [0.04, 0.06, 0.1, 1.0];
    let mut images = ImageAtlas::default();
    let p_tile = place_pixels(&mut images, 7, 5, make_rgba_pattern(7, 5, |_, _| 255));
    let page = Image::untracked(
        images.pages[p_tile.page].width,
        std::borrow::Cow::Borrowed(images.pages[p_tile.page].data()),
    );

    let mut repeat_1to1 = image_inst([4.0, 4.0, 48.0, 40.0], p_tile, 0, sc::IMAGE_WRAP_REPEAT);
    repeat_1to1.border = [11.0, 9.0, 7.0, 5.0];
    assert!(
        PreparedImage::new(&repeat_1to1, &page)
            .expect("valid wrapped repeat")
            .direct_1to1()
            .is_none(),
        "wrapped images must never take unwrapped direct_1to1"
    );

    let mut mirror_near = image_inst(
        [58.0, 4.0, 48.0, 40.0],
        p_tile,
        sc::IMAGE_FLAG_NEAREST,
        sc::IMAGE_WRAP_MIRROR,
    );
    mirror_near.border = [65.0, 12.0, 14.0, 10.0];

    let mut extend_bilin = image_inst([112.0, 4.0, 56.0, 40.0], p_tile, 0, sc::IMAGE_WRAP_EXTEND);
    extend_bilin.border = [120.5, 10.25, 18.0, 14.0];
    extend_bilin.radii = [6.0; 4];

    let mut repeat_bilin = image_inst([8.0, 50.0, 72.0, 40.0], p_tile, 0, sc::IMAGE_WRAP_REPEAT);
    repeat_bilin.border = [-6.0, 46.0, 21.0, 15.0];

    let mut mirror_bilin = image_inst([88.0, 50.0, 72.0, 40.0], p_tile, 0, sc::IMAGE_WRAP_MIRROR);
    mirror_bilin.border = [96.0, 56.0, 16.0, 12.0];

    let mut bad_border = image_inst([4.0, 4.0, 16.0, 16.0], p_tile, 0, sc::IMAGE_WRAP_REPEAT);
    bad_border.border = [0.0, 0.0, 0.0, 16.0];
    assert!(PreparedImage::new(&bad_border, &page).is_none());

    assert_matches_oracle(
        "wrapped extend/repeat/mirror nearest+bilinear",
        &[
            repeat_1to1,
            mirror_near,
            extend_bilin,
            repeat_bilin,
            mirror_bilin,
            bad_border,
        ],
        &images,
        (w, h),
        clear,
    );
}

#[test]
fn display_p3_opaque_and_translucent_match_oracle() {
    let (w, h) = (128u32, 64u32);
    let clear = [0.1, 0.12, 0.14, 1.0];
    let mut images = ImageAtlas::default();
    let p_p3 = place_pixels(
        &mut images,
        24,
        24,
        make_rgba_pattern(24, 24, |x, _| if x < 12 { 255 } else { 150 }),
    );
    let page = Image::untracked(
        images.pages[p_p3.page].width,
        std::borrow::Cow::Borrowed(images.pages[p_p3.page].data()),
    );

    let p3_straight = image_inst([6.0, 6.0, 24.0, 24.0], p_p3, sc::IMAGE_FLAG_DISPLAY_P3, 1);
    assert!(
        PreparedImage::new(&p3_straight, &page)
            .expect("valid P3 image")
            .direct_1to1()
            .is_none(),
        "Display P3 images must never skip P3-to-sRGB gamut conversion"
    );
    let p3_premul = image_inst(
        [36.0, 6.0, 24.0, 24.0],
        p_p3,
        sc::IMAGE_FLAG_DISPLAY_P3 | sc::IMAGE_FLAG_PREMULTIPLIED,
        1,
    );
    let p3_scaled = image_inst(
        [66.0, 8.0, 41.0, 35.0],
        p_p3,
        sc::IMAGE_FLAG_DISPLAY_P3 | sc::IMAGE_FLAG_PREMULTIPLIED,
        1,
    );

    assert_matches_oracle(
        "Display P3 opaque + translucent + scaled",
        &[p3_straight, p3_premul, p3_scaled],
        &images,
        (w, h),
        clear,
    );
}

#[test]
fn odd_dimensions_and_clipped_rects_match_oracle() {
    let (w, h) = (145u32, 83u32);
    let clear = [0.12, 0.08, 0.16, 1.0];
    let mut images = ImageAtlas::default();
    let p1 = place_pixels(&mut images, 1, 1, vec![210, 95, 45, 255]);
    let p3 = place_pixels(&mut images, 3, 5, make_rgba_pattern(3, 5, |_, _| 255));
    let p_big = place_pixels(&mut images, 65, 33, make_rgba_pattern(65, 33, |_, _| 255));

    let inst_1x1 = image_inst([1.0, 1.0, 1.0, 1.0], p1, 0, 1);
    let inst_3x5 = image_inst([5.0, 3.0, 3.0, 5.0], p3, 0, 1);

    // Hard rect clip crossing tile boundary (x = 64, y = 32).
    let mut hard_clipped = image_inst([17.0, 11.0, 65.0, 33.0], p_big, 0, 1);
    hard_clipped.clip = [25.0, 16.0, 73.0, 41.0];

    // Fractional + soft fade clip on a 1:1 image.
    let mut fade_clipped = image_inst([77.0, 9.0, 65.0, 33.0], p_big, 0, 1);
    let fclip = [83.25, 13.5, 136.75, 38.25];
    fade_clipped.clip = fclip;
    fade_clipped.fade = pack_fade([6.0, 4.0, 6.0, 4.0], fclip, fclip);

    // Rounded clip on a 1:1 image.
    let mut round_clipped = image_inst([19.0, 47.0, 65.0, 33.0], p_big, 0, 1);
    round_clipped.clip = [23.0, 49.0, 79.0, 77.0];
    round_clipped.round_clip_corners([8.0; 4]);

    assert_matches_oracle(
        "odd dimensions + hard/fade/rounded clips",
        &[inst_1x1, inst_3x5, hard_clipped, fade_clipped, round_clipped],
        &images,
        (w, h),
        clear,
    );
}

#[test]
fn image_under_occluder_and_inside_opacity_layer_matches_reference() {
    let (w, h) = (96u32, 64u32);
    let clear = [0.06, 0.1, 0.14, 1.0];
    let mut images = ImageAtlas::default();
    let p_img = place_pixels(&mut images, 48, 48, make_rgba_pattern(48, 48, |_, _| 255));
    let atlas = Atlas::new();

    // 1. Opaque 1:1 image partially occluded by a later opaque rect.
    let img = image_inst([8.0, 8.0, 48.0, 48.0], p_img, 0, 1);
    let occluder = Instance {
        rect: [20.0, 16.0, 24.0, 24.0],
        radii: [0.0; 4],
        fill: [0.9, 0.2, 0.1, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let mut expected_occ = oracle_paint_images(&[img], &images, (w, h), clear);
    let occ_px = [
        blend::q(0.1 * 255.0),
        blend::q(0.2 * 255.0),
        blend::q(0.9 * 255.0),
        255,
    ];
    for y in 16..40u32 {
        for x in 20..44u32 {
            let at = (y as usize * w as usize + x as usize) * 4;
            expected_occ[at..at + 4].copy_from_slice(&occ_px);
        }
    }
    let mut actual_occ = vec![0u8; (w * h * 4) as usize];
    let insts = [img, occluder];
    let scene_occ = Scene::new(&insts, &atlas, &images, (w, h), clear).srgb_blend(true);
    let r_occ = paint(&scene_occ, &mut Target::new(&mut actual_occ, w, h), 1)
        .expect("paints occluded 1:1 image");
    assert_eq!(actual_occ, expected_occ);
    assert_eq!(r_occ.shaded_px, 0, "unrounded opaque image + opaque rect need 0 scalar calls");

    // 2. Opaque 1:1 image inside a 0.5-opacity scratch layer (`depth > 0`) must NOT bypass the
    //    layer buffer via direct BGRA writes.
    let layer_instances = [
        Instance::begin_layer(
            [8.0, 8.0, 48.0, 48.0],
            NO_CLIP,
            LayerSpec {
                opacity: 0.5,
                ..Default::default()
            },
        ),
        img,
        Instance::end_layer(),
    ];
    let mut layered_px = vec![0u8; (w * h * 4) as usize];
    let scene_layer = Scene::new(&layer_instances, &atlas, &images, (w, h), clear).srgb_blend(true);
    paint(&scene_layer, &mut Target::new(&mut layered_px, w, h), 1)
        .expect("paints opaque 1:1 image inside opacity layer");

    // Compare against the same image drawn at 0.5 opacity directly (within 1 LSB of f16 rounding).
    let mut half_img = img;
    half_img.fill[3] = 0.5;
    let half_expected = oracle_paint_images(&[half_img], &images, (w, h), clear);
    for (idx, (got, want)) in layered_px.iter().zip(half_expected.iter()).enumerate() {
        assert!(
            got.abs_diff(*want) <= 1,
            "layer-composited 1:1 image byte {idx} drifted: got={got}, want={want}"
        );
    }
}

#[test]
fn scrolled_image_on_whole_pixels_uses_direct_1to1_and_keeps_fractional_soft() {
    use rune_paint::SpatialNode;

    let (w, h) = (80u32, 80u32);
    let clear = [0.1, 0.12, 0.15, 1.0];
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let placed = place_pixels(&mut images, 64, 64, make_rgba_pattern(64, 64, |_, _| 255));

    // 1. Whole-pixel scroll offset + whole-pixel unfaded spatial clip matches the 1:1 copy path.
    let mut still = image_inst([8.0, 8.0, 64.0, 64.0], placed, 0, 0);
    still.radii = [8.0; 4];
    still.clip = [0.0, 12.0, 80.0, 68.0];
    let mut still_px = vec![0u8; (w * h * 4) as usize];
    let r_still = paint(
        &Scene::new(&[still], &atlas, &images, (w, h), clear).srgb_blend(true),
        &mut Target::new(&mut still_px, w, h),
        1,
    )
    .expect("paints still image");

    let mut scrolled = image_inst([8.0, 108.0, 64.0, 64.0], placed, 0, 0).with_spatial_id(1);
    scrolled.radii = [8.0; 4];
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [0.0, -100.0],
            opacity: 1.0,
            meta: 0,
            clip: [0.0, 12.0, 80.0, 68.0],
            fade: [0; 4],
        },
    ];
    let mut scrolled_px = vec![0u8; (w * h * 4) as usize];
    let r_scrolled = paint(
        &Scene::new(&[scrolled], &atlas, &images, (w, h), clear)
            .srgb_blend(true)
            .spatial_nodes(&nodes),
        &mut Target::new(&mut scrolled_px, w, h),
        1,
    )
    .expect("paints scrolled image");
    assert_eq!(scrolled_px, still_px);
    assert!(r_scrolled.span_px > 0, "whole-pixel scrolled image must take 1:1 span copy");
    assert_eq!((r_scrolled.span_px, r_scrolled.shaded_px), (r_still.span_px, r_still.shaded_px));

    // 2. Half-pixel scroll offset stays on the blended path.
    let mut still_half = image_inst([8.0, 7.5, 64.0, 64.0], placed, 0, 0);
    still_half.radii = [8.0; 4];
    still_half.clip = [0.0, 12.0, 80.0, 68.0];
    let mut still_half_px = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&[still_half], &atlas, &images, (w, h), clear).srgb_blend(true),
        &mut Target::new(&mut still_half_px, w, h),
        1,
    )
    .expect("paints half-pixel still image");
    let half_nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [0.0, -100.5], ..nodes[1] },
    ];
    let mut half_px = vec![0u8; (w * h * 4) as usize];
    let r_half = paint(
        &Scene::new(&[scrolled], &atlas, &images, (w, h), clear)
            .srgb_blend(true)
            .spatial_nodes(&half_nodes),
        &mut Target::new(&mut half_px, w, h),
        1,
    )
    .expect("paints half-pixel scrolled image");
    assert_eq!(half_px, still_half_px);
    assert_eq!(r_half.span_px, 0, "half-pixel offset must not take 1:1 span copy");

    // 3. Fractional spatial clip edge stays soft and keeps its spatial mask.
    let frac_nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { clip: [0.0, 12.5, 80.0, 68.0], ..nodes[1] },
    ];
    let mut shifted = scrolled;
    shifted.translate(0.0, -100.0);
    assert!(Clip::of_spatial(&frac_nodes, 1, &shifted, [0.0; 2]).has_spatial());
    let mut still_frac = still;
    still_frac.clip = [0.0, 12.5, 80.0, 68.0];
    let mut still_frac_px = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&[still_frac], &atlas, &images, (w, h), clear).srgb_blend(true),
        &mut Target::new(&mut still_frac_px, w, h),
        1,
    )
    .expect("paints fractionally clipped still image");
    let mut frac_px = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&[scrolled], &atlas, &images, (w, h), clear)
            .srgb_blend(true)
            .spatial_nodes(&frac_nodes),
        &mut Target::new(&mut frac_px, w, h),
        1,
    )
    .expect("paints fractionally clipped scrolled image");
    assert_eq!(frac_px, still_frac_px);
}

#[test]
fn scaled_bilinear_row_painting_matches_oracle_across_tiles() {
    let mut images = ImageAtlas::default();
    let opaque = make_rgba_pattern(23, 19, |_, _| 255);
    let mixed = make_rgba_pattern(23, 19, |x, y| match (x + y) % 4 {
        0 => 0,
        1 => 97,
        2 => 203,
        _ => 255,
    });
    let p_opaque = place_pixels(&mut images, 23, 19, opaque);
    let p_mixed = place_pixels(&mut images, 23, 19, mixed);

    let size = (156, 84); // spans multiple 64x32 tiles with partial edge tiles
    let clear = [0.15, 0.22, 0.30, 1.0];
    let clip = [5.0, 3.0, 151.0, 81.0];
    let vfade = pack_fade([12.0, 0.0, 10.0, 0.0], clip, clip);

    for (label, placed, flags, alpha) in [
        ("opaque_straight_full", p_opaque, 0, 1.0),
        ("opaque_premul_full", p_opaque, sc::IMAGE_FLAG_PREMULTIPLIED, 1.0),
        ("opaque_premul_alpha", p_opaque, sc::IMAGE_FLAG_PREMULTIPLIED, 0.62),
        ("mixed_straight_full", p_mixed, 0, 1.0),
        ("mixed_premul_alpha", p_mixed, sc::IMAGE_FLAG_PREMULTIPLIED, 0.78),
    ] {
        let mut inst = image_inst([3.3, 2.7, 149.4, 77.6], placed, flags, 1);
        inst.radii = [9.0, 5.0, 11.0, 0.0];
        inst.fill[3] = alpha;
        inst.clip = clip;
        inst.fade = vfade;
        let rep = assert_matches_oracle(label, &[inst], &images, size, clear);
        assert_eq!(rep.span_px, 0, "{label}: scaled image must not count as 1:1 span copy");
        assert!(rep.shaded_px > 0, "{label}: scaled image must shade interior pixels");
    }

    // Downscaled bilinear + opaque sRGB parity.
    let mut down = image_inst([10.25, 8.5, 11.5, 9.25], p_opaque, sc::IMAGE_FLAG_PREMULTIPLIED, 1);
    down.fill[3] = 0.9;
    assert_matches_oracle("downscaled_opaque_premul", &[down], &images, (40, 32), clear);
}
