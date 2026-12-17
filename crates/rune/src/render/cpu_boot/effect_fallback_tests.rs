//! Deterministic unit tests for `El::effect_fallback` and `El::effect_fallback_border` (#3665).

use bytemuck::Zeroable;

use super::{CpuPainter, NeedsGpu, Scene, Target, paint, subtree};
use crate::platform::web_math::cpu_canvas::{
    WebCpuNeedsGpuAction, classify_cpu_needs_gpu, should_count_handover_drift,
};
use crate::render::{Instance, KIND_EFFECT, NO_CLIP};
use crate::{Color, El, Env, RendererKind, Runtime, Tx, col, effect, el, row};

fn srgb(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        r: rune_motion::srgb_decode(f32::from(r) / 255.0),
        g: rune_motion::srgb_decode(f32::from(g) / 255.0),
        b: rune_motion::srgb_decode(f32::from(b) / 255.0),
        a: f32::from(a) / 255.0,
    }
}

fn srgb_clear(r: u8, g: u8, b: u8, a: u8) -> [f32; 4] {
    let af = f32::from(a) / 255.0;
    [
        f32::from(r) / 255.0 * af,
        f32::from(g) / 255.0 * af,
        f32::from(b) / 255.0 * af,
        af,
    ]
}

fn px_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(&x, &y)| x.abs_diff(y)).max().unwrap_or(0)
}

fn render_cpu_el<F: Fn() -> El + 'static>(build: F, size: (u32, u32), scale: f32, clear: [f32; 4]) -> Vec<u8> {
    let mut rt = Runtime::new(
        build,
        |f: &F, _| el().w_full().h_full().child(f()),
        (size.0 as f32 / scale, size.1 as f32 / scale),
        Env::new(true, scale),
    );
    rt.frame(0.0);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, clear).srgb_blend(true);
    paint(&scene, &mut Target::new(&mut buf, size.0, size.1), 1).expect("CPU paint succeeds");
    buf
}

#[test]
fn layout_sizes_and_abi_packing_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    assert_eq!(std::mem::size_of::<Instance>(), 128);

    // Invisible fallback packs to exact zeros (byte-identical to plain KIND_EFFECT).
    let (rgb, bw) = Instance::pack_effect_fallback(Color::TRANSPARENT, 0.0, Color::TRANSPARENT);
    assert_eq!(rgb, [0.0; 3]);
    assert_eq!(bw, 0.0);

    let (rgb_zero_bw, bw_zero) = Instance::pack_effect_fallback(Color::TRANSPARENT, 0.0, Color::WHITE);
    assert_eq!(rgb_zero_bw, [0.0; 3]);
    assert_eq!(bw_zero, 0.0);

    let (rgb_zero_ba, bw_zero_a) = Instance::pack_effect_fallback(Color::TRANSPARENT, 2.0, Color::TRANSPARENT);
    assert_eq!(rgb_zero_ba, [0.0; 3]);
    assert_eq!(bw_zero_a, 0.0);

    // Visible fallback packs into exact non-negative 24-bit integer floats (never NaN/Inf/denormal).
    let fill = srgb(37, 99, 235, 255);
    let border = srgb(255, 255, 255, 128);
    let (packed, pbw) = Instance::pack_effect_fallback(fill, 2.0, border);
    assert_eq!(pbw, 2.0);
    for v in packed {
        assert!(v.is_finite() && v >= 0.0 && v.fract() == 0.0 && v <= 16_777_215.0, "bad float {v}");
    }

    // Synthetic KIND_EFFECT with normalized 0..=1 fill floats (as in abi_tests) is NOT a fallback.
    let synthetic = Instance {
        rect: [10.0, 10.0, 40.0, 30.0],
        fill: [1.0, 0.4, 0.2, 1.0],
        border: [0.2, 0.8, 1.0, 1.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    assert!(synthetic.effect_fallback_rect().is_none());

    // Out-of-range huge float or NaN in fill[2] is rejected cleanly.
    let huge = Instance { fill: [0.0, 0.0, 1e20, 1.0], ..synthetic };
    assert!(huge.effect_fallback_rect().is_none());
    let nan = Instance { fill: [0.0, 0.0, f32::NAN, 1.0], ..synthetic };
    assert!(nan.effect_fallback_rect().is_none());
}

#[test]
fn plain_effect_slot_stays_byte_identical_and_blank_on_cpu() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| effect(7).size(40.0, 24.0),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let slot = rt.effect_slot(7).expect("slot 7 emitted");
    assert_eq!(slot.instance.fill, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(slot.instance.border[3], 0.0);
    assert!(slot.instance.effect_fallback_rect().is_none());

    let mut buf = vec![0u8; 64 * 64 * 4];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [1.0; 4]).srgb_blend(true);
    paint(&scene, &mut Target::new(&mut buf, 64, 64), 1).expect("paint");
    assert_eq!(px_at(&buf, 64, 16, 12), [255, 255, 255, 255]);
}

#[test]
fn fallback_fill_and_border_match_plain_rect_and_builder_order() {
    let blue = srgb(37, 99, 235, 255);
    let edge = srgb(240, 248, 255, 200);
    let bg = srgb_clear(255, 255, 255, 255);

    // Fill only matches El::fill byte-for-byte.
    let expected_fill = render_cpu_el(move || el().absolute(8.0, 6.0).size(48.0, 32.0).fill(blue), (64, 48), 1.0, bg);
    let actual_fill = render_cpu_el(move || effect(1).absolute(8.0, 6.0).size(48.0, 32.0).effect_fallback(blue), (64, 48), 1.0, bg);
    assert_eq!(actual_fill, expected_fill);
    // BGRA order: B=235, G=99, R=37, A=255.
    assert_eq!(px_at(&actual_fill, 64, 24, 20), [235, 99, 37, 255]);
    assert_eq!(px_at(&actual_fill, 64, 2, 2), [255, 255, 255, 255]);

    // Fill + border matches El::fill + El::border at scale 1.0 and 2.0 (including pixel snapping).
    for scale in [1.0f32, 2.0f32] {
        let sz = ((64.0 * scale) as u32, (48.0 * scale) as u32);
        let expected = render_cpu_el(
            move || el().absolute(6.0, 6.0).size(44.0, 28.0).radius(8.0).fill(blue).border(1.5, edge),
            sz,
            scale,
            bg,
        );
        let order_a = render_cpu_el(
            move || effect(2).absolute(6.0, 6.0).size(44.0, 28.0).radius(8.0).effect_fallback(blue).effect_fallback_border(1.5, edge),
            sz,
            scale,
            bg,
        );
        let order_b = render_cpu_el(
            move || effect(2).absolute(6.0, 6.0).size(44.0, 28.0).radius(8.0).effect_fallback_border(1.5, edge).effect_fallback(blue),
            sz,
            scale,
            bg,
        );
        assert_eq!(order_a, order_b, "builder order must not change pixels at scale {scale}");
        assert!(max_channel_diff(&order_a, &expected) <= 1, "scale {scale} diff exceeded 1 LSB");
    }

    // Border-only fallback (transparent fill) leaves center showing page background.
    let border_only = render_cpu_el(
        move || effect(3).absolute(8.0, 8.0).size(32.0, 24.0).effect_fallback_border(3.0, blue),
        (48, 40),
        1.0,
        bg,
    );
    assert_eq!(px_at(&border_only, 48, 24, 20), [255, 255, 255, 255]);
    assert_eq!(px_at(&border_only, 48, 9, 20), [235, 99, 37, 255]);
}

#[test]
fn issue_3665_button_repro_paints_contrast_under_white_foreground() {
    let blue = srgb(37, 99, 235, 255);
    let px = render_cpu_el(
        move || {
            row()
                .absolute(8.0, 8.0)
                .size(80.0, 32.0)
                .radius(12.0)
                .child(
                    el().effect(99)
                        .radius(12.0)
                        .effect_fallback(blue)
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full(),
                )
                .child(el().absolute(28.0, 10.0).size(24.0, 12.0).fill(Color::WHITE))
        },
        (96, 48),
        1.0,
        srgb_clear(255, 255, 255, 255),
    );
    assert_eq!(px_at(&px, 96, 2, 2), [255, 255, 255, 255]);
    assert_eq!(px_at(&px, 96, 8, 8), [255, 255, 255, 255]);
    assert_eq!(px_at(&px, 96, 18, 24), [235, 99, 37, 255]);
    assert_eq!(px_at(&px, 96, 44, 24), [255, 255, 255, 255]);
}

#[test]
fn fallback_honors_corners_continuous_clip_and_slant() {
    let fill = srgb(20, 160, 110, 255);
    let border = srgb(10, 50, 40, 255);
    let bg = srgb_clear(250, 250, 250, 255);

    // Mixed per-corner radii + continuous corners.
    let exp_corners = render_cpu_el(
        move || el().absolute(6.0, 6.0).size(52.0, 36.0).corners([4.0, 14.0, 8.0, 0.0]).continuous_corners().fill(fill).border(2.0, border),
        (64, 48),
        1.0,
        bg,
    );
    let act_corners = render_cpu_el(
        move || effect(10).absolute(6.0, 6.0).size(52.0, 36.0).corners([4.0, 14.0, 8.0, 0.0]).continuous_corners().effect_fallback(fill).effect_fallback_border(2.0, border),
        (64, 48),
        1.0,
        bg,
    );
    assert!(max_channel_diff(&act_corners, &exp_corners) <= 1);

    // Clipped by ancestor hard clip & rounded clip.
    let exp_clip = render_cpu_el(
        move || {
            el().absolute(10.0, 10.0)
                .size(32.0, 24.0)
                .clip_rounded(10.0)
                .child(el().absolute(-8.0, -8.0).size(60.0, 48.0).fill(fill))
        },
        (64, 48),
        1.0,
        bg,
    );
    let act_clip = render_cpu_el(
        move || {
            el().absolute(10.0, 10.0)
                .size(32.0, 24.0)
                .clip_rounded(10.0)
                .child(effect(11).absolute(-8.0, -8.0).size(60.0, 48.0).effect_fallback(fill))
        },
        (64, 48),
        1.0,
        bg,
    );
    assert!(max_channel_diff(&act_clip, &exp_clip) <= 1);
    assert_eq!(px_at(&act_clip, 64, 4, 20), [250, 250, 250, 255], "clipped outside left edge");
    assert_eq!(px_at(&act_clip, 64, 10, 10), [250, 250, 250, 255], "clipped by rounded corner");
    assert_eq!(px_at(&act_clip, 64, 26, 22), [110, 160, 20, 255], "visible inside clip");

    // Horizontal slant.
    let angle = 0.25f32;
    let exp_slant = render_cpu_el(
        move || el().absolute(10.0, 8.0).size(44.0, 28.0).radius(4.0).slant(angle).fill(fill),
        (64, 48),
        1.0,
        bg,
    );
    let act_slant = render_cpu_el(
        move || effect(12).absolute(10.0, 8.0).size(44.0, 28.0).radius(4.0).slant(angle).effect_fallback(fill),
        (64, 48),
        1.0,
        bg,
    );
    assert!(max_channel_diff(&act_slant, &exp_slant) <= 1);
}

#[test]
fn fallback_honors_opacity_isolated_applies_opacity_and_backdrop_slot() {
    let red = srgb(220, 40, 40, 255);
    let white = srgb(255, 255, 255, 255);
    let bg = srgb_clear(20, 20, 20, 255);

    // 1. Default self opacity (isolated layer wrapping KIND_EFFECT).
    let iso_px = render_cpu_el(
        move || effect(20).absolute(8.0, 8.0).size(32.0, 24.0).opacity(0.5).effect_fallback(red),
        (48, 40),
        1.0,
        bg,
    );
    let exp_iso = render_cpu_el(
        move || el().absolute(8.0, 8.0).size(32.0, 24.0).opacity(0.5).fill(red),
        (48, 40),
        1.0,
        bg,
    );
    assert!(max_channel_diff(&iso_px, &exp_iso) <= 1);

    // 2. Self opacity with effect_applies_opacity(true) (no layer wrapper; opacity in fill[3]).
    let direct_px = render_cpu_el(
        move || {
            effect(21)
                .absolute(8.0, 8.0)
                .size(32.0, 24.0)
                .opacity(0.5)
                .effect_applies_opacity(true)
                .effect_fallback(red)
                .effect_fallback_border(2.0, white)
        },
        (48, 40),
        1.0,
        bg,
    );
    let exp_direct = render_cpu_el(
        move || el().absolute(8.0, 8.0).size(32.0, 24.0).opacity(0.5).fill(red).border(2.0, white),
        (48, 40),
        1.0,
        bg,
    );
    assert!(max_channel_diff(&direct_px, &exp_direct) <= 2);

    // 3. Backdrop effect slot with effect_applies_opacity(true) (emitted via push_backdrop_effect).
    let backdrop_px = render_cpu_el(
        move || {
            effect(22)
                .absolute(8.0, 8.0)
                .size(32.0, 24.0)
                .radius(6.0)
                .opacity(0.6)
                .effect_backdrop(true)
                .effect_applies_opacity(true)
                .effect_fallback(red)
                .effect_fallback_border(1.0, white)
        },
        (48, 40),
        1.0,
        bg,
    );
    let c = px_at(&backdrop_px, 48, 24, 20);
    // 0.6 * 220 + 0.4 * 20 = 140 on R channel; B/G = 0.6 * 40 + 0.4 * 20 = 32.
    assert!(c[2].abs_diff(140) <= 2 && c[0].abs_diff(32) <= 2, "unexpected backdrop fallback pixel {c:?}");
}

#[test]
fn fallback_edge_cases_zero_size_nonfinite_border_and_implicit_slot() {
    let green = srgb(16, 185, 129, 255);
    let bg = srgb_clear(0, 0, 0, 255);

    // Zero-size element paints nothing.
    let zero_px = render_cpu_el(
        move || effect(30).absolute(8.0, 8.0).size(0.0, 20.0).effect_fallback(green),
        (32, 32),
        1.0,
        bg,
    );
    assert_eq!(px_at(&zero_px, 32, 8, 12), [0, 0, 0, 255]);

    // Non-finite / negative border widths clamp to 0 without affecting fill.
    for bad in [-3.0f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0] {
        let px = render_cpu_el(
            move || effect(31).absolute(4.0, 4.0).size(24.0, 24.0).effect_fallback(green).effect_fallback_border(bad, Color::WHITE),
            (32, 32),
            1.0,
            bg,
        );
        assert_eq!(px_at(&px, 32, 4, 16), [129, 185, 16, 255], "bad width {bad} drew a border");
    }

    // Calling effect_fallback without prior El::effect implicitly creates a tag-0 slot.
    let mut rt = Runtime::new(
        green,
        |&c: &Color, _| el().size(20.0, 20.0).effect_fallback(c),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let slot = rt.effect_slot(0).expect("implicit slot tag 0");
    assert!(slot.instance.effect_fallback_rect().is_some());

    // Calling effect_fallback_border(0.0, ...) clears a prior border while preserving fill.
    let cleared = render_cpu_el(
        move || {
            effect(32)
                .absolute(4.0, 4.0)
                .size(24.0, 24.0)
                .effect_fallback(green)
                .effect_fallback_border(4.0, Color::WHITE)
                .effect_fallback_border(0.0, Color::WHITE)
        },
        (32, 32),
        1.0,
        bg,
    );
    assert_eq!(px_at(&cleared, 32, 5, 16), [129, 185, 16, 255]);
}

#[test]
fn fallback_rotates_inside_quarter_turn_layer() {
    let orange = srgb(245, 130, 32, 255);
    let bg = srgb_clear(0, 0, 0, 255);
    // Horizontal bar 40x12 rotated 90 degrees about its center (32, 32) becomes vertical 12x40.
    let px = render_cpu_el(
        move || {
            el().absolute(12.0, 26.0)
                .size(40.0, 12.0)
                .rotate(std::f32::consts::FRAC_PI_2)
                .child(effect(40).w_full().h_full().effect_fallback(orange))
        },
        (64, 64),
        1.0,
        bg,
    );
    assert_eq!(px_at(&px, 64, 32, 16), [32, 130, 245, 255], "rotated top should be orange");
    assert_eq!(px_at(&px, 64, 16, 32), [0, 0, 0, 255], "old horizontal tip should be clear");
}

#[test]
fn retained_painter_dirties_and_updates_on_fallback_change() {
    let mut rt = Runtime::new(
        srgb(220, 38, 38, 255),
        |&c: &Color, _| el().w_full().h_full().child(effect(50).absolute(4.0, 4.0).size(32.0, 24.0).effect_fallback(c)),
        (128.0, 64.0),
        Env::new(true, 1.0),
    );
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 128 * 64 * 4];
    let clear = srgb_clear(0, 0, 0, 255);

    rt.frame(0.0);
    let s1 = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 64), clear).srgb_blend(true);
    let p1 = painter.paint(&s1, &mut Target::new(&mut buf, 128, 64)).expect("frame 1");
    assert!(p1.dirty_tiles > 0);
    assert_eq!(px_at(&buf, 128, 16, 16), [38, 38, 220, 255]);

    // Identical frame paints 0 dirty tiles.
    let p_same = painter.paint(&s1, &mut Target::new(&mut buf, 128, 64)).expect("frame same");
    assert_eq!(p_same.dirty_tiles, 0);

    // Changing fallback colour dirties only the slot's tile and repaints it blue.
    rt.state = srgb(37, 99, 235, 255);
    rt.invalidate();
    rt.frame(0.016);
    let s2 = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (128, 64), clear).srgb_blend(true);
    let p2 = painter.paint(&s2, &mut Target::new(&mut buf, 128, 64)).expect("frame 2");
    assert_eq!(p2.dirty_tiles, 1, "only tile (0,0) contains the slot");
    assert_eq!(px_at(&buf, 128, 16, 16), [235, 99, 37, 255]);
}

#[test]
fn opaque_fallback_occludes_tile_and_translucent_fallback_blends() {
    let red = srgb(200, 0, 0, 255);
    let green_opaque = srgb(0, 180, 0, 255);
    let green_half = srgb(0, 200, 0, 128);

    // Full-tile 64x32 opaque fallback completely covers underlying red box and skips tile clear.
    let mut rt = Runtime::new(
        (red, green_opaque),
        |&(bg_c, fb_c): &(Color, Color), _| {
            col()
                .size(64.0, 32.0)
                .fill(bg_c)
                .child(effect(60).absolute(0.0, 0.0).w_full().h_full().effect_fallback(fb_c))
        },
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut buf = vec![0u8; 64 * 32 * 4];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 32), [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
    let report = paint(&scene, &mut Target::new(&mut buf, 64, 32), 1).expect("paint");
    assert_eq!(report.cleared, 0, "opaque fallback covering tile should skip tile clear");
    assert_eq!(px_at(&buf, 64, 32, 16), [0, 180, 0, 255]);

    // Translucent fallback blends over red box rather than occluding it.
    let blended = render_cpu_el(
        move || {
            col()
                .size(64.0, 32.0)
                .fill(red)
                .child(effect(61).absolute(0.0, 0.0).w_full().h_full().effect_fallback(green_half))
        },
        (64, 32),
        1.0,
        srgb_clear(0, 0, 0, 255),
    );
    let c = px_at(&blended, 64, 32, 16);
    assert!(c[2] > 80 && c[1] > 80, "expected blended red+green, got {c:?}");
}

#[test]
fn subtree_capture_paints_fallback_even_while_window_is_on_gpu() {
    let mut rt = Runtime::new(
        srgb(124, 58, 237, 255),
        |&purple: &Color, _| {
            el().w_full().h_full().child(
                el().key("card")
                    .size(40.0, 24.0)
                    .child(effect(70).w_full().h_full().effect_fallback(purple)),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.set_renderer_kind(RendererKind::Gpu);
    rt.frame(0.0);

    let core = rt.core_mut();
    let capture = core.prepare_subtree_capture("card").expect("prepare subtree capture");
    let captured = subtree::paint_prepared_subtree_pixels(&capture, "card", &mut core.text.atlas, &core.images, None)
        .expect("subtree capture");
    let (w, h, data) = captured.to_rgba().expect("snapshot pixels");
    assert_eq!((w, h), (40, 24));
    // Subtree capture returns straight RGBA bytes.
    let i = ((12 * 40 + 20) * 4) as usize;
    assert_eq!(&data[i..i + 4], &[124, 58, 237, 255]);
}

#[test]
fn effect_slot_partial_eq_tracks_fallback_and_preserves_nan_payload() {
    use crate::el::effect::{EffectFallback, EffectSlot};

    let base = EffectSlot {
        bleed: 4.0,
        backdrop: true,
        applies_opacity: false,
        data: [1.0, f32::from_bits(0x7fc0_1234), -0.5, 0.0],
        fallback: Some(EffectFallback {
            fill: srgb(10, 20, 30, 255),
            border_width: 1.0,
            border_color: Color::WHITE,
        }),
        ..EffectSlot::default()
    };
    assert_eq!(base, base, "NaN-packed effect_data with same fallback stays equal");

    let diff_fill = EffectSlot {
        fallback: Some(EffectFallback { fill: srgb(99, 20, 30, 255), ..base.fallback.unwrap() }),
        ..base
    };
    assert_ne!(base, diff_fill);

    let diff_border = EffectSlot {
        fallback: Some(EffectFallback { border_width: 2.0, ..base.fallback.unwrap() }),
        ..base
    };
    assert_ne!(base, diff_border);

    let no_fb = EffectSlot { fallback: None, ..base };
    assert_ne!(base, no_fb);
}

#[test]
fn gpu_metadata_bounds_and_opacity_scale_stay_intact() {
    struct Spec {
        mark: u32,
        slant_rad: f32,
        payload: [f32; 4],
        fill: Color,
    }
    let spec = Spec {
        mark: 70_123, // Exercises both low & high 16-bit mark floats.
        slant_rad: 0.2,
        payload: [1.25, f32::from_bits(0x7fc0_abcd), -3.5, 42.0],
        fill: srgb(37, 99, 235, 255),
    };
    let expected_payload = spec.payload;
    let mark = spec.mark;
    let slant_rad = spec.slant_rad;
    let mut rt = Runtime::new(
        spec,
        |s: &Spec, _| {
            effect(s.mark)
                .absolute(10.0, 12.0)
                .size(44.0, 26.0)
                .radius(6.0)
                .slant(s.slant_rad)
                .opacity(0.75)
                .effect_bleed(8.0)
                .effect_backdrop(true)
                .effect_applies_opacity(true)
                .effect_data(s.payload)
                .effect_fallback(s.fill)
                .effect_fallback_border(2.0, Color::WHITE)
        },
        (80.0, 60.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let slot = rt.effect_slot(mark).expect("high mark preserved");
    assert_eq!(slot.mark, mark);
    assert_eq!(slot.data.map(f32::to_bits), expected_payload.map(f32::to_bits));
    assert!((slot.scale - 2.0).abs() < 1e-5);
    assert!((slot.opacity - 0.75).abs() < 1e-5);
    assert!((slot.slant - slant_rad.tan()).abs() < 1e-5);
    assert!((slot.bleed - 16.0).abs() < 1e-5);
    assert!(slot.backdrop);

    // GPU uber shader draws no quad for Kind::Effect even when a fallback is packed.
    assert_eq!(slot.instance.quad_bounds(), None);
    assert_eq!(slot.instance.pixel_bounds(160, 120), [0; 4]);
    assert_eq!(super::bin::pixel_bounds(slot.instance, 160, 120), [0; 4]);

    // scale_opacity leaves packed fallback bits untouched.
    let mut scaled = *slot.instance;
    scaled.scale_opacity(0.5);
    assert_eq!(scaled.fill.map(f32::to_bits), slot.instance.fill.map(f32::to_bits));
    assert_eq!(scaled.border.map(f32::to_bits), slot.instance.border.map(f32::to_bits));
}

#[test]
fn cpu_first_to_gpu_handover_keeps_needs_gpu_and_paints_fallback_while_degraded() {
    struct HandoverState {
        step: u8,
        blue: Color,
        red: Color,
    }
    let mut rt = Runtime::new(
        HandoverState {
            step: 0,
            blue: srgb(37, 99, 235, 255),
            red: srgb(220, 38, 38, 255),
        },
        |st: &HandoverState, _| {
            let fb = if st.step == 0 { st.blue } else { st.red };
            effect(88)
                .absolute(8.0, 8.0)
                .size(48.0, 32.0)
                .radius(8.0)
                .effect_data([st.step as f32, 0.0, 0.0, 1.0])
                .effect_fallback(fb)
                .effect_fallback_border(1.0, Color::WHITE)
        },
        (64.0, 48.0),
        Env::new(true, 1.0),
    );
    let clear = srgb_clear(255, 255, 255, 255);
    rt.set_renderer_kind(RendererKind::Cpu);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 64 * 48 * 4];

    // Step 1: With a compositor registered, NeedsGpu::Effect is still reported so GPU handover starts.
    rt.frame(0.0);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 48), clear)
        .srgb_blend(true)
        .compositor(true);
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::Effect));
    let err = painter.paint(&scene, &mut Target::new(&mut buf, 64, 48)).unwrap_err();
    assert_eq!(classify_cpu_needs_gpu(err), WebCpuNeedsGpuAction::PaintDegraded(NeedsGpu::Effect));

    // Step 2: Degraded CPU-first frame paints the blue fallback live and suppresses handover drift.
    let painted = painter
        .paint(&scene.degraded(true), &mut Target::new(&mut buf, 64, 48))
        .expect("degraded CPU paint succeeds");
    assert!(!painted.rects.is_empty());
    assert_eq!(px_at(&buf, 64, 32, 24), [235, 99, 37, 255]);
    assert!(!should_count_handover_drift(true, true));

    // Step 3: Subsequent frame while still on CPU updates fallback live (never frozen).
    rt.state.step = 1;
    rt.invalidate();
    rt.frame(0.016);
    let scene2 = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 48), clear)
        .srgb_blend(true)
        .compositor(true);
    assert_eq!(scene2.needs_gpu(), Some(NeedsGpu::Effect));
    let painted2 = painter
        .paint(&scene2.degraded(true), &mut Target::new(&mut buf, 64, 48))
        .expect("degraded CPU paint 2 succeeds");
    assert!(!painted2.rects.is_empty());
    assert_eq!(px_at(&buf, 64, 32, 24), [38, 38, 220, 255]);

    // Step 4: GPU takes over — RendererKind flips to Gpu, slot keeps its mark and payload intact.
    rt.set_renderer_kind(RendererKind::Gpu);
    rt.frame(0.032);
    let slot = rt.effect_slot(88).expect("slot 88 intact after handover");
    assert_eq!(slot.mark, 88);
    assert_eq!(slot.data, [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(slot.instance.quad_bounds(), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_renderer_ignores_fallback_and_renders_compositor_shader_cleanly() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(
        srgb(37, 99, 235, 255),
        |&blue: &Color, _| {
            el().w_full().h_full().child(
                effect(123)
                    .absolute(8.0, 8.0)
                    .size(48.0, 32.0)
                    .effect_data([3.0, 5.0, 7.0, 11.0])
                    .effect_fallback(blue)
                    .effect_fallback_border(2.0, Color::WHITE),
            )
        },
        (64.0, 48.0),
        Env::new(true, 1.0),
    );
    let clear = srgb_clear(10, 20, 30, 255);
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.frame(0.0);

    // CPU-first degraded frame paints the blue fallback.
    let mut cpu_buf = vec![0u8; 64 * 48 * 4];
    let cpu_scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 48), clear)
        .srgb_blend(true)
        .compositor(true)
        .degraded(true);
    paint(&cpu_scene, &mut Target::new(&mut cpu_buf, 64, 48), 1).expect("CPU fallback");
    assert_eq!(px_at(&cpu_buf, 64, 32, 24), [235, 99, 37, 255]);

    // GPU handover: Renderer::draw leaves clear colour (fallback completely ignored).
    rt.set_renderer_kind(RendererKind::Gpu);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 64, 48);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (64, 48));
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let rgba_draw = target.read(&gpu.device);
    let center = ((24 * 64 + 32) * 4) as usize;
    assert_eq!(&rgba_draw[center..center + 4], &[10, 20, 30, 255], "GPU draw must ignore CPU fallback");

    // GPU compositor hook: render a 50% translucent green full-slot triangle; verify shader output
    // blends over the dark clear colour [10, 20, 30] with ZERO blue fallback showing through!
    crate::gpu::register_wgsl_compiler();
    let shader = gpu.device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("test_effect_green"),
        source: rune_gpu::ShaderSource::Wgsl(
            "@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {\n\
             let p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));\n\
             return vec4<f32>(p[i], 0.0, 1.0);\n\
             }\n\
             @fragment fn fs() -> @location(0) vec4<f32> {\n\
             return vec4<f32>(0.0, 0.5, 0.0, 0.5);\n\
             }"
            .into(),
        ),
    });
    let layout = gpu.device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("test_effect_green_pipe"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let pipeline = gpu.device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some("test_effect_green_pipe"),
        layout: Some(&layout),
        vertex: rune_gpu::VertexState { module: &shader, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
        fragment: Some(rune_gpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            targets: &[Some(rune_gpu::ColorTargetState {
                format: OFFSCREEN_FORMAT,
                blend: Some(rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let mut seen: Option<(u32, [f32; 4], f32)> = None;
    let mut enc2 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw_with(&mut enc2, &target.view, clear, &mut |pass, site| {
        seen = Some((site.mark, site.data, site.opacity));
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    });
    target.copy(&mut enc2);
    renderer.submit(&gpu.queue, enc2);
    assert_eq!(seen, Some((123, [3.0, 5.0, 7.0, 11.0], 1.0)));
    let rgba_hook = target.read(&gpu.device);
    let px = &rgba_hook[center..center + 4];
    // Premul over [10, 20, 30, 255]: R = 5, G = 128 + 10 = 138, B = 15 (if blue fallback bled, B would be ~118!).
    assert!(
        px[0].abs_diff(5) <= 2 && px[1].abs_diff(138) <= 2 && px[2].abs_diff(15) <= 2 && px[3] == 255,
        "expected translucent green over dark clear (no blue fallback bleed), got {px:?}",
    );
}