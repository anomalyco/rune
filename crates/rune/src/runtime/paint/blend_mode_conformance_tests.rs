//! Skia/W3C premultiplied conformance tests for all 29 [`BlendMode`] variants across opaque,
//! translucent, and zero-alpha source/destination pairs, on both `cpu_boot` and the GPU renderer:
//! - inside isolated layers (root and nested),
//! - on non-layer single draws ([`push_blended_draw`] and [`push_blended_draw_in_clip`]),
//! - on specialized GPU layers (rotated, affine, filtered, masked, blurred, motion-blurred, and
//!   drop-shadowed) carrying [`BlendMode::reads_backdrop`] modes, and
//! - verifying the zero-copy fixed-function `Multiply` fast path over an opaque root ground rect.

use std::f32::consts::FRAC_PI_2;

use bytemuck::Zeroable;

use crate::color::srgb_decode;
use crate::render::cpu_boot::{self, Scene as CpuScene, Target as CpuTarget};
use crate::render::{
    BlendMode, Gpu, Instance, KIND_RECT, LayerFilter, LayerSpec, LayerTransform, NO_CLIP,
    OFFSCREEN_FORMAT, Offscreen, Renderer, push_blended_draw, push_blended_draw_in_clip,
};
use crate::{Color, Cx, El, Env, MotionBlur, Runtime, el};

/// Independent `f64` reference implementing Skia's `SkBlendMode` / W3C Compositing & Blending
/// Level 1 premultiplied equations over normalized `[0, 1]` RGBA inputs.
fn skia_ref_premul(mode: BlendMode, src: [f64; 4], dst: [f64; 4]) -> [f64; 4] {
    let [sr, sg, sb, sa] = src;
    let [dr, dg, db, da] = dst;
    let isa = 1.0 - sa;
    let ida = 1.0 - da;
    let oa = sa + da * isa;
    let sep = |f: fn(f64, f64, f64, f64) -> f64| -> [f64; 4] {
        [f(sr, sa, dr, da), f(sg, sa, dg, da), f(sb, sa, db, da), oa]
    };
    let out = match mode {
        BlendMode::Clear => [0.0; 4],
        BlendMode::Src => src,
        BlendMode::Dst => dst,
        BlendMode::Normal => [sr + dr * isa, sg + dg * isa, sb + db * isa, oa],
        BlendMode::DstOver => [dr + sr * ida, dg + sg * ida, db + sb * ida, da + sa * ida],
        BlendMode::SrcIn => [sr * da, sg * da, sb * da, sa * da],
        BlendMode::DstIn => [dr * sa, dg * sa, db * sa, da * sa],
        BlendMode::SrcOut => [sr * ida, sg * ida, sb * ida, sa * ida],
        BlendMode::DstOut => [dr * isa, dg * isa, db * isa, da * isa],
        BlendMode::SrcAtop => [sr * da + dr * isa, sg * da + dg * isa, sb * da + db * isa, da],
        BlendMode::DstAtop => [dr * sa + sr * ida, dg * sa + sg * ida, db * sa + sb * ida, sa],
        BlendMode::Xor => [sr * ida + dr * isa, sg * ida + dg * isa, sb * ida + db * isa, sa * ida + da * isa],
        BlendMode::PlusLighter => [sr + dr, sg + dg, sb + db, sa + da],
        BlendMode::Modulate => [sr * dr, sg * dg, sb * db, sa * da],
        BlendMode::Screen => [sr + dr - sr * dr, sg + dg - sg * dg, sb + db - sb * db, oa],
        BlendMode::Multiply => sep(|s, sa, d, da| s * d + s * (1.0 - da) + d * (1.0 - sa)),
        BlendMode::Darken => sep(|s, sa, d, da| s + d - (s * da).max(d * sa)),
        BlendMode::Lighten => sep(|s, sa, d, da| s + d - (s * da).min(d * sa)),
        BlendMode::Difference => sep(|s, sa, d, da| s + d - 2.0 * (s * da).min(d * sa)),
        BlendMode::Exclusion => sep(|s, _sa, d, _da| s + d - 2.0 * s * d),
        BlendMode::Overlay => sep(|s, sa, d, da| {
            let b = if 2.0 * d <= da { 2.0 * s * d } else { sa * da - 2.0 * (da - d) * (sa - s) };
            b + s * (1.0 - da) + d * (1.0 - sa)
        }),
        BlendMode::HardLight => sep(|s, sa, d, da| {
            let b = if 2.0 * s <= sa { 2.0 * s * d } else { sa * da - 2.0 * (da - d) * (sa - s) };
            b + s * (1.0 - da) + d * (1.0 - sa)
        }),
        BlendMode::ColorDodge => sep(|s, sa, d, da| {
            if d == 0.0 {
                s * (1.0 - da)
            } else if s >= sa {
                sa * da + s * (1.0 - da) + d * (1.0 - sa)
            } else {
                let b = sa * da.min(d * sa / (sa - s));
                b + s * (1.0 - da) + d * (1.0 - sa)
            }
        }),
        BlendMode::ColorBurn => sep(|s, sa, d, da| {
            if d >= da {
                sa * da + s * (1.0 - da) + d * (1.0 - sa)
            } else if s == 0.0 {
                d * (1.0 - sa)
            } else {
                let b = sa * (da - da.min((da - d) * sa / s));
                b + s * (1.0 - da) + d * (1.0 - sa)
            }
        }),
        BlendMode::SoftLight => sep(|s, sa, d, da| {
            if da == 0.0 {
                return s;
            }
            let m = d / da;
            let b = if 2.0 * s <= sa {
                d * (sa + (2.0 * s - sa) * (1.0 - m))
            } else if 4.0 * d <= da {
                let g = ((16.0 * m - 12.0) * m + 4.0) * m;
                sa * d + da * (2.0 * s - sa) * (g - m)
            } else {
                sa * d + da * (2.0 * s - sa) * (m.sqrt() - m)
            };
            b + s * (1.0 - da) + d * (1.0 - sa)
        }),
        BlendMode::Hue | BlendMode::Saturation | BlendMode::Color | BlendMode::Luminosity => {
            // Unpremultiplied W3C/Skia HSL definition, then `Sa*Da*B(Cs, Cd) + S*(1-Da) + D*(1-Sa)`.
            if sa == 0.0 || da == 0.0 {
                [sr * ida + dr * isa, sg * ida + dg * isa, sb * ida + db * isa, oa]
            } else {
                let cs = [sr / sa, sg / sa, sb / sa];
                let cd = [dr / da, dg / da, db / da];
                let lum = |c: [f64; 3]| 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
                let sat = |c: [f64; 3]| c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]);
                let set_sat = |c: [f64; 3], s: f64| -> [f64; 3] {
                    let mn = c[0].min(c[1]).min(c[2]);
                    let mx = c[0].max(c[1]).max(c[2]);
                    if mx > mn {
                        c.map(|v| (v - mn) * s / (mx - mn))
                    } else {
                        [0.0; 3]
                    }
                };
                let set_lum = |c: [f64; 3], l_target: f64| -> [f64; 3] {
                    let shift = l_target - lum(c);
                    let mut r = c.map(|v| v + shift);
                    let l = lum(r);
                    let mn = r[0].min(r[1]).min(r[2]);
                    let mx = r[0].max(r[1]).max(r[2]);
                    if mn < 0.0 && l > mn {
                        r = r.map(|v| l + (v - l) * l / (l - mn));
                    }
                    if mx > 1.0 && mx > l {
                        r = r.map(|v| l + (v - l) * (1.0 - l) / (mx - l));
                    }
                    r
                };
                let b = match mode {
                    BlendMode::Hue => set_lum(set_sat(cs, sat(cd)), lum(cd)),
                    BlendMode::Saturation => set_lum(set_sat(cd, sat(cs)), lum(cd)),
                    BlendMode::Color => set_lum(cs, lum(cd)),
                    BlendMode::Luminosity => set_lum(cd, lum(cs)),
                    _ => unreachable!(),
                };
                [
                    sa * da * b[0] + sr * ida + dr * isa,
                    sa * da * b[1] + sg * ida + dg * isa,
                    sa * da * b[2] + sb * ida + db * isa,
                    oa,
                ]
            }
        }
    };
    out.map(|v| v.clamp(0.0, 1.0))
}

fn skia_ref_u8(mode: BlendMode, src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let s = src.map(|v| f64::from(v) / 255.0);
    let d = dst.map(|v| f64::from(v) / 255.0);
    skia_ref_premul(mode, s, d).map(|v| (v * 255.0).round() as u8)
}

fn to_f32(c: [u8; 4]) -> [f32; 4] {
    c.map(|v| f32::from(v) / 255.0)
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        clip: NO_CLIP,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

fn rgba_from_bgra(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

fn assert_near(actual: [u8; 4], expected: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        assert!(
            actual[ch].abs_diff(expected[ch]) <= tol,
            "{label}: ch={ch} got {actual:?}, expected {expected:?} (tol {tol})",
        );
    }
}

fn srgb_rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a }
}

const PAIRS: &[([u8; 4], [u8; 4], &str)] = &[
    ([153, 51, 204, 255], [128, 179, 77, 255], "opaque/opaque"),
    ([102, 51, 26, 128], [51, 102, 153, 204], "translucent/translucent"),
    ([138, 107, 46, 153], [102, 51, 204, 255], "translucent/opaque"),
    ([204, 77, 128, 255], [38, 89, 115, 128], "opaque/translucent"),
    ([0, 0, 0, 0], [51, 102, 153, 204], "zero-src/translucent"),
    ([138, 77, 31, 153], [0, 0, 0, 0], "translucent/zero-dst"),
    ([0, 0, 0, 0], [0, 0, 0, 0], "zero-src/zero-dst"),
];

fn render_instances_cpu(
    insts: &[Instance],
    atlas: &crate::text::Atlas,
    images: &crate::pixels::ImageAtlas,
    w: u32,
    h: u32,
    clear: [f32; 4],
) -> Vec<u8> {
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(insts, atlas, images, (w, h), clear);
    assert_eq!(scene.needs_gpu(), None, "scene must render natively on cpu_boot");
    cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, w, h), 1).expect("cpu_boot paint");
    bgra
}

fn render_instances_gpu(
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    atlas: &mut crate::text::Atlas,
    insts: &[Instance],
    clear: [f32; 4],
) -> Vec<u8> {
    renderer.prepare(&gpu.device, &gpu.queue, atlas, insts, (target.width, target.height));
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, clear);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

#[test]
fn all_29_blend_modes_match_skia_reference_in_layers_and_single_draws() {
    let (w, h) = (32u32, 32u32);
    let clear = [0.0; 4];
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = crate::pixels::ImageAtlas::default();
    let gpu = Gpu::test_headless();
    let mut gpu_pair = gpu.as_ref().map(|g| {
        let mut r = Renderer::new(&g.device, OFFSCREEN_FORMAT);
        r.set_srgb_blend(true);
        let t = Offscreen::new(&g.device, w, h);
        (r, t)
    });

    for &(src_u8, dst_u8, pair_label) in PAIRS {
        let src = to_f32(src_u8);
        let dst = to_f32(dst_u8);
        for &mode in &BlendMode::ALL {
            let expected = skia_ref_u8(mode, src_u8, dst_u8);

            // 1. Root isolated layer.
            let layer_insts = vec![
                rect_inst([0.0, 0.0, 32.0, 32.0], dst),
                Instance::begin_layer([8.0, 8.0, 16.0, 16.0], [8.0, 8.0, 24.0, 24.0], LayerSpec::default())
                    .with_blend_mode(mode),
                rect_inst([8.0, 8.0, 16.0, 16.0], src),
                Instance::end_layer(),
            ];

            // 2. Non-layer single draw via `push_blended_draw`.
            let mut single_insts = vec![rect_inst([0.0, 0.0, 32.0, 32.0], dst)];
            let pushed = push_blended_draw(&mut single_insts, rect_inst([8.0, 8.0, 16.0, 16.0], src), mode);
            match mode {
                BlendMode::Normal => assert_eq!(pushed, 1),
                BlendMode::Dst => assert_eq!(pushed, 0),
                _ => assert_eq!(pushed, 3),
            }

            // 3. Nested inside an isolated parent layer (verifies `in_layer` backdrop split + f16/u8).
            let mut nested_insts = vec![
                Instance::begin_layer([0.0, 0.0, 32.0, 32.0], NO_CLIP, LayerSpec::default()).isolated(),
                rect_inst([0.0, 0.0, 32.0, 32.0], dst),
            ];
            rect_inst([8.0, 8.0, 16.0, 16.0], src).push_blended(&mut nested_insts, mode);
            nested_insts.push(Instance::end_layer());

            for (kind, insts) in [
                ("layer", layer_insts.as_slice()),
                ("single", single_insts.as_slice()),
                ("nested", nested_insts.as_slice()),
            ] {
                let cpu = render_instances_cpu(insts, &atlas, &images, w, h, clear);
                assert_near(
                    rgba_from_bgra(&cpu, w, 16, 16),
                    expected,
                    2,
                    &format!("cpu {kind} {mode:?} {pair_label} inside"),
                );
                assert_near(
                    rgba_from_bgra(&cpu, w, 7, 16),
                    dst_u8,
                    1,
                    &format!("cpu {kind} {mode:?} {pair_label} edge-outside"),
                );

                if let (Some(g), Some((renderer, target))) = (gpu.as_ref(), gpu_pair.as_mut()) {
                    let out = render_instances_gpu(g, renderer, target, &mut atlas, insts, clear);
                    assert_near(
                        rgba_at(&out, w, 16, 16),
                        expected,
                        2,
                        &format!("gpu {kind} {mode:?} {pair_label} inside"),
                    );
                    assert_near(
                        rgba_at(&out, w, 7, 16),
                        dst_u8,
                        1,
                        &format!("gpu {kind} {mode:?} {pair_label} edge-outside"),
                    );
                    // Opaque-root Multiply must stay on the zero-copy fixed-function fast path.
                    if mode == BlendMode::Multiply && kind != "nested" {
                        let expect_bd = dst_u8[3] < 255;
                        assert_eq!(
                            renderer.backdrop_used, expect_bd,
                            "Multiply {kind} {pair_label}: unexpected backdrop_used",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn single_draw_in_clip_clears_uncovered_clip_only_for_clearing_modes() {
    let (w, h) = (32u32, 32u32);
    let dst_u8 = [51, 102, 153, 204];
    let src_u8 = [102, 51, 26, 128];
    let clip = [4.0, 4.0, 28.0, 28.0];
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = crate::pixels::ImageAtlas::default();
    let gpu = Gpu::test_headless();
    let mut gpu_pair = gpu.as_ref().map(|g| {
        let mut r = Renderer::new(&g.device, OFFSCREEN_FORMAT);
        r.set_srgb_blend(true);
        let t = Offscreen::new(&g.device, w, h);
        (r, t)
    });

    for &mode in &BlendMode::ALL {
        let mut insts = vec![rect_inst([0.0, 0.0, 32.0, 32.0], to_f32(dst_u8))];
        push_blended_draw_in_clip(&mut insts, rect_inst([10.0, 10.0, 12.0, 12.0], to_f32(src_u8)), mode, clip);
        let want_in = skia_ref_u8(mode, src_u8, dst_u8);
        let want_clip_ring = if mode.preserves_transparent_source() { dst_u8 } else { [0; 4] };

        let cpu = render_instances_cpu(&insts, &atlas, &images, w, h, [0.0; 4]);
        assert_near(rgba_from_bgra(&cpu, w, 16, 16), want_in, 2, &format!("cpu {mode:?} in"));
        assert_near(rgba_from_bgra(&cpu, w, 6, 16), want_clip_ring, 1, &format!("cpu {mode:?} ring"));
        assert_near(rgba_from_bgra(&cpu, w, 2, 16), dst_u8, 1, &format!("cpu {mode:?} outside"));

        if let (Some(g), Some((renderer, target))) = (gpu.as_ref(), gpu_pair.as_mut()) {
            let out = render_instances_gpu(g, renderer, target, &mut atlas, &insts, [0.0; 4]);
            assert_near(rgba_at(&out, w, 16, 16), want_in, 2, &format!("gpu {mode:?} in"));
            assert_near(rgba_at(&out, w, 6, 16), want_clip_ring, 1, &format!("gpu {mode:?} ring"));
            assert_near(rgba_at(&out, w, 2, 16), dst_u8, 1, &format!("gpu {mode:?} outside"));
        }
    }
}

#[test]
fn gpu_specialized_layers_blend_with_exact_skia_backdrop_math() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (64u32, 64u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_srgb_blend(true);
    let target = Offscreen::new(&gpu.device, w, h);

    #[derive(Clone, Copy)]
    enum Spec {
        RotateQuarter,
        RotateAngle,
        FilteredSharp,
        MaskedHalf,
        Blurred,
        MotionBlurred,
        DropShadowed,
    }
    struct St {
        mode: BlendMode,
        spec: Spec,
        bg: Color,
        fg: Color,
    }
    fn view(st: &St, _: &mut Cx<St>) -> El {
        let base = el().absolute(16.0, 16.0).size(32.0, 32.0).fill(st.fg);
        let child = match st.spec {
            Spec::RotateQuarter => base.rotate(FRAC_PI_2),
            Spec::RotateAngle => base.rotate(0.35),
            Spec::FilteredSharp => base.layer_filter(LayerFilter::Sharp),
            Spec::MaskedHalf => base.mask_linear(0.0, [(0.0, 0.5), (1.0, 0.5)]),
            Spec::Blurred => base.blur(2.0),
            Spec::MotionBlurred => base.motion_blur(MotionBlur::shutter(4.0, 0.0)),
            // Offset shadow far below the sampled pixel (32, 18) so the box interior is pure `fg`.
            Spec::DropShadowed => el()
                .absolute(22.0, 10.0)
                .size(20.0, 20.0)
                .fill(st.fg)
                .drop_shadow(0.0, 24.0, 2.0, srgb_rgba(0.0, 0.0, 0.0, 0.5)),
        };
        el().size(64.0, 64.0)
            .child(el().absolute(0.0, 0.0).size(64.0, 64.0).fill(st.bg))
            .child(child.blend_mode(st.mode))
    }

    let bg = srgb_rgba(0.25, 0.5, 0.75, 0.8);
    let fg = srgb_rgba(0.8, 0.4, 0.2, 0.5);
    let dst_u8 = bg.premul_srgb(1.0).map(|v| (v * 255.0).round() as u8);
    let src_u8 = fg.premul_srgb(1.0).map(|v| (v * 255.0).round() as u8);
    let src_half_u8 = fg.premul_srgb(0.5).map(|v| (v * 255.0).round() as u8);

    let specs = [
        (Spec::RotateQuarter, "rotate-90", (32, 32), src_u8),
        (Spec::RotateAngle, "rotate-angle", (32, 32), src_u8),
        (Spec::FilteredSharp, "filter-sharp", (32, 32), src_u8),
        (Spec::MaskedHalf, "mask-half", (32, 32), src_half_u8),
        (Spec::Blurred, "blur", (32, 32), src_u8),
        (Spec::MotionBlurred, "motion-blur", (32, 32), src_u8),
        (Spec::DropShadowed, "drop-shadow", (32, 18), src_u8),
    ];

    for &mode in &BlendMode::ALL {
        if !mode.reads_backdrop() {
            continue;
        }
        for &(spec, label, (sx, sy), eff_src) in &specs {
            let mut rt = Runtime::new(St { mode, spec, bg, fg }, view, (64.0, 64.0), Env::new(true, 1.0));
            rt.transparent = true;
            rt.set_srgb_blend(true);
            rt.frame(0.0);
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            let out = target.read(&gpu.device);
            let expected = skia_ref_u8(mode, eff_src, dst_u8);
            assert_near(rgba_at(&out, w, sx, sy), expected, 3, &format!("gpu {label} {mode:?}"));
            assert_near(rgba_at(&out, w, 2, 2), dst_u8, 1, &format!("gpu {label} {mode:?} outside"));
        }
    }

    // Direct `LayerTransform::Affine` layer (scaled 1.1x about (32, 32)).
    let mut atlas = crate::text::TextSystem::default().atlas;
    let affine = LayerTransform::Affine([1.1, 0.0, 0.0, 1.1, -3.2, -3.2]);
    for &mode in &[BlendMode::Multiply, BlendMode::Darken, BlendMode::Lighten, BlendMode::Difference, BlendMode::Overlay, BlendMode::Hue] {
        let insts = vec![
            rect_inst([0.0, 0.0, 64.0, 64.0], to_f32(dst_u8)),
            Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default())
                .with_layer_transform(affine)
                .with_blend_mode(mode),
            rect_inst([16.0, 16.0, 32.0, 32.0], to_f32(src_u8)),
            Instance::end_layer(),
        ];
        let out = render_instances_gpu(&gpu, &mut renderer, &target, &mut atlas, &insts, [0.0; 4]);
        assert_near(rgba_at(&out, w, 32, 32), skia_ref_u8(mode, src_u8, dst_u8), 2, &format!("gpu affine {mode:?}"));
        assert_near(rgba_at(&out, w, 2, 2), dst_u8, 1, &format!("gpu affine {mode:?} outside"));
    }
}
