//! Unit, Naga WGSL validation, springs/fades/mixed-list, damage hazard, CPU fallback,
//! and headless `Offscreen` GPU tests for alpha-cast drop shadows (`El::drop_shadow`).

use std::sync::atomic::Ordering;

use super::drop_shadow::{
    ALPHA_BLUR_WGSL, DropShadowBlurUniforms, DropShadowCompositeUniforms, DropShadowEntry,
    LAYER_DROP_SHADOW_PARAM, LayerDropShadowDraw, MAX_DROP_SHADOWS, blur_dimensions,
    composite_source,
};
use crate::present::{RetainedLayerId, RetainedLayerSpec};
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene as CpuScene, Target as CpuTarget};
use crate::render::{
    Gpu, Instance, LayerSpec, OFFSCREEN_FORMAT, Offscreen, Renderer, RendererFxAccessExt as _,
    pack_u64_f32,
};
use crate::runtime::{Node, same_visual};
use crate::{Color, Cx, El, Env, Live, Pixels, Runtime, Shadow, Tx, el};
use rune_motion::Vec2;
use rune_paint::Kind;
use rune_render_core::damaged::{LayerHazards, hazards::check_patched_slots};

fn pixel_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

/// Builds a `size x size` straight-alpha RGBA image of an opaque black disc (`radius` centred)
/// on a transparent background.
fn make_disc_pixels(size: u32, radius: f32) -> (Pixels, Vec<f32>) {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let mut alpha = vec![0.0f32; (size * size) as usize];
    let c = size as f32 * 0.5;
    let r2 = radius * radius;
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - c;
            let dy = (y as f32 + 0.5) - c;
            if dx * dx + dy * dy <= r2 {
                let i = (y * size + x) as usize;
                alpha[i] = 1.0;
                rgba[i * 4 + 3] = 255;
            }
        }
    }
    let px = Pixels::new();
    px.set(size, size, rgba);
    (px, alpha)
}

/// Reference CPU 2D separable Gaussian convolution of `src_alpha` (`src_w x src_h`) placed at
/// `(ox, oy)` inside a `canvas_w x canvas_h` frame, shifted by `(dx, dy)` with std dev `sigma`.
fn cpu_gaussian_ref(
    src_alpha: &[f32],
    src_w: usize,
    src_h: usize,
    canvas_w: usize,
    canvas_h: usize,
    origin: (isize, isize),
    offset: (isize, isize),
    sigma: f32,
) -> Vec<f32> {
    let rad = (3.0 * sigma).ceil() as isize;
    let mut k = vec![0.0f32; (2 * rad + 1) as usize];
    let mut sum = 0.0f32;
    for i in -rad..=rad {
        let w = (-0.5 * (i as f32 / sigma).powi(2)).exp();
        k[(i + rad) as usize] = w;
        sum += w;
    }
    for v in &mut k {
        *v /= sum;
    }
    // Convolve horizontally into a padded buffer spanning `[0..canvas_w, 0..canvas_h]`.
    let mut tmp = vec![0.0f32; canvas_w * canvas_h];
    for y in 0..canvas_h {
        let sy = y as isize - origin.1 - offset.1;
        if sy < 0 || sy >= src_h as isize {
            continue;
        }
        let row = sy as usize * src_w;
        for x in 0..canvas_w {
            let mut acc = 0.0f32;
            for i in -rad..=rad {
                let sx = x as isize - origin.0 - offset.0 + i;
                if sx >= 0 && sx < src_w as isize {
                    acc += src_alpha[row + sx as usize] * k[(i + rad) as usize];
                }
            }
            tmp[y * canvas_w + x] = acc;
        }
    }
    let mut out = vec![0.0f32; canvas_w * canvas_h];
    for y in 0..canvas_h {
        for x in 0..canvas_w {
            let mut acc = 0.0f32;
            for i in -rad..=rad {
                let ty = y as isize + i;
                if ty >= 0 && ty < canvas_h as isize {
                    acc += tmp[ty as usize * canvas_w + x] * k[(i + rad) as usize];
                }
            }
            out[y * canvas_w + x] = acc;
        }
    }
    out
}

#[test]
fn size_invariants_and_uniform_abi_preserved() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    assert_eq!(std::mem::size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
    assert_eq!(std::mem::size_of::<LayerSpec>(), 16, "LayerSpec must remain 16 bytes");
    assert_eq!(std::mem::size_of::<DropShadowBlurUniforms>(), 2096);
    assert_eq!(std::mem::size_of::<DropShadowCompositeUniforms>(), 672);
    // Exhaustive public `Shadow` struct literal still compiles unchanged.
    let sh = Shadow { x: 1.0, y: 2.0, blur: 4.0, spread: 0.0, color: Color::BLACK, inset: false };
    assert_eq!(sh.x, 1.0);
}

#[test]
fn drop_shadow_wgsl_validates_in_naga() {
    rune_wgsl::parse_and_validate_with_caps(
        ALPHA_BLUR_WGSL,
        rune_wgsl::WgslCapabilities::empty(),
    )
    .expect("validate ALPHA_BLUR_WGSL");

    let comp_src = composite_source();
    rune_wgsl::parse_and_validate_with_caps(
        &comp_src,
        rune_wgsl::WgslCapabilities::empty(),
    )
    .expect("validate drop shadow composite WGSL");
}

#[test]
fn draw_record_reach_dedup_translate_and_visual_diff() {
    let e0 = DropShadowEntry { offset_px: [-4.0, 8.0], sigma_px: 8.0, color: [0.0, 0.0, 0.0, 0.5] };
    let e1 = DropShadowEntry { offset_px: [6.0, -2.0], sigma_px: 8.0, color: [0.2, 0.0, 0.0, 0.4] };
    let e2 = DropShadowEntry { offset_px: [0.0, 4.0], sigma_px: 0.0, color: [0.0, 0.0, 0.0, 0.3] };
    let mut draw = LayerDropShadowDraw::new(3, [10.0, 20.0, 100.0, 80.0], &[e0, e1, e2])
        .expect("visible entries build draw");
    // pad = ceil(3 * 8) = 24; left = 4 + 24 = 28, top = 2 + 24 = 26, right = 6 + 24 = 30, bottom = 8 + 24 = 32.
    assert_eq!(draw.reach_px, [28.0, 26.0, 30.0, 32.0]);
    let (sigmas, distinct, map) = draw.resolve_sigma_slots();
    assert_eq!(distinct, 1, "equal non-zero sigmas share one blur slot");
    assert!(approx(sigmas[0], 8.0, 1e-6));
    assert_eq!(map[0], 0);
    assert_eq!(map[1], 0);
    assert_eq!(map[2], -1, "sigma == 0 samples sharp alpha directly");

    let hash_before = draw.state_hash;
    draw.translate(-10.0, -20.0);
    assert_eq!(draw.box_rect, [0.0, 0.0, 100.0, 80.0]);
    assert_eq!(draw.state_hash, hash_before, "state_hash must stay invariant under uniform translate");
    let resized = LayerDropShadowDraw::new(3, [0.0, 0.0, 101.0, 80.0], &[e0, e1, e2]).unwrap();
    assert_ne!(resized.state_hash, hash_before);
    let mut e0_shifted = e0;
    e0_shifted.offset_px[0] += 1.0;
    let shifted_off = LayerDropShadowDraw::new(3, [0.0, 0.0, 100.0, 80.0], &[e0_shifted, e1, e2]).unwrap();
    assert_ne!(shifted_off.state_hash, hash_before);

    // Zero-alpha entries emit None.
    assert!(LayerDropShadowDraw::new(0, [0.0, 0.0, 50.0, 50.0], &[DropShadowEntry::default()]).is_none());

    // `same_visual` distinguishes box_shadow vs drop_shadow with identical Shadow fields.
    let box_el = el().box_shadow(Shadow { x: 0.0, y: 8.0, blur: 16.0, spread: 0.0, color: Color::BLACK, inset: false });
    let drop_el = el().drop_shadow(0.0, 8.0, 16.0, Color::BLACK);
    assert!(!same_visual(&box_el.vis, &drop_el.vis));

    // >4 distinct non-zero sigmas each receive their own exact slot without cap-aliasing.
    let six: Vec<DropShadowEntry> = [1.0, 2.0, 3.0, 4.0, 5.0, 20.0]
        .into_iter()
        .map(|sigma_px| DropShadowEntry { offset_px: [0.0, 4.0], sigma_px, color: [0.0, 0.0, 0.0, 0.4] })
        .collect();
    let draw6 = LayerDropShadowDraw::new(1, [0.0, 0.0, 100.0, 100.0], &six).expect("6 sigmas");
    let (sig6, distinct6, map6) = draw6.resolve_sigma_slots();
    assert_eq!(distinct6, 6, "all 6 distinct non-zero sigmas must stay distinct");
    for (i, want) in [1.0, 2.0, 3.0, 4.0, 5.0, 20.0].into_iter().enumerate() {
        assert!(approx(sig6[i], want, 1e-6));
        assert_eq!(map6[i], i as i8);
    }

    // Blur dimensions match `layer_blur`'s reduced-resolution formula.
    let (pad, padded, reduced) = blur_dimensions([200, 200], 8.0);
    assert_eq!(pad, 24.0);
    assert_eq!(padded, [248.0, 248.0]);
    assert_eq!(reduced, [93.0, 93.0]);
    assert!(MAX_DROP_SHADOWS == 16);
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_opacity_fallback_shifts_and_truncates_drop_shadow_indices() {
    let mut rt = Runtime::new(
        0.5f32,
        |op: &f32, _: &mut Cx<f32>| {
            let spec = RetainedLayerSpec::new(RetainedLayerId(77))
                .with_opacity(*op)
                .with_translation(Vec2::new(10.0, 6.0));
            el().size(200.0, 200.0).child(
                el().key("ret")
                    .absolute(0.0, 0.0)
                    .size(160.0, 160.0)
                    .retained_layer(spec)
                    .child(
                        el().key("card")
                            .absolute(20.0, 20.0)
                            .size(80.0, 60.0)
                            .fill(Color::BLACK)
                            .drop_shadow(0.0, 6.0, 12.0, Color::BLACK.alpha(0.5)),
                    ),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().layer_drop_shadows().len(), 1, "drop shadow survives retained opacity fallback");
    let ds = &rt.core().layer_drop_shadows()[0];
    let marker = rt.instances[ds.layer_instance as usize];
    assert_eq!(marker.kind(), Some(Kind::Layer), "shifted layer_instance points to opening Kind::Layer");
    assert_eq!(marker.params[3], LAYER_DROP_SHADOW_PARAM);
    assert_eq!(marker.uv, pack_u64_f32(ds.state_hash));
    assert!(approx(ds.box_rect[0], 30.0, 1e-3) && approx(ds.box_rect[1], 26.0, 1e-3));

    // Zero opacity truncates drop shadows inside the retained fallback subtree.
    rt.update(|op, _| *op = 0.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().layer_drop_shadows().is_empty(), "opacity=0 retained fallback truncates drop shadows");
}

#[test]
fn mixed_box_and_drop_shadow_list_springs_fades_and_slot_swap() {
    #[derive(Clone, Copy)]
    struct S {
        box_y: f32,
        drop_y: f32,
        show_drop: bool,
        swap_to_box: bool,
    }
    let build = |s: &S, _: &mut Cx<S>| {
        let mut card = el()
            .key("card")
            .absolute(40.0, 40.0)
            .size(100.0, 80.0)
            .fill(Color::WHITE)
            .box_shadow(Shadow { x: 0.0, y: s.box_y, blur: 8.0, spread: 0.0, color: Color::BLACK.alpha(0.4), inset: false });
        if s.show_drop {
            if s.swap_to_box {
                card = card.box_shadow(Shadow { x: 0.0, y: s.drop_y, blur: 16.0, spread: 0.0, color: Color::BLACK.alpha(0.5), inset: false });
            } else {
                card = card.drop_shadow(0.0, s.drop_y, 16.0, Color::BLACK.alpha(0.5));
            }
        }
        el().size(240.0, 200.0).child(card)
    };

    // Parallel pure box-shadow runtime to verify drop_shadow springs identically frame-by-frame.
    let mut rt_box_ref = Runtime::new(
        8.0f32,
        |y, _: &mut Cx<f32>| {
            el().size(240.0, 200.0).child(
                el().key("card")
                    .absolute(40.0, 40.0)
                    .size(100.0, 80.0)
                    .fill(Color::WHITE)
                    .box_shadow(Shadow { x: 0.0, y: *y, blur: 16.0, spread: 0.0, color: Color::BLACK.alpha(0.5), inset: false }),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    let mut rt_drop_only = Runtime::new(
        8.0f32,
        |y, _: &mut Cx<f32>| {
            el().size(240.0, 200.0).child(
                el().key("card")
                    .absolute(40.0, 40.0)
                    .size(100.0, 80.0)
                    .fill(Color::WHITE)
                    .drop_shadow(0.0, *y, 16.0, Color::BLACK.alpha(0.5)),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_box_ref.frame(0.0);
    rt_drop_only.frame(0.0);
    rt_box_ref.update(|y, tx| { *y = 16.0; tx.animated(); });
    rt_drop_only.update(|y, tx| { *y = 16.0; tx.animated(); });
    for step in 0..8 {
        let dt = 1.0 / 60.0;
        rt_box_ref.frame(dt);
        rt_drop_only.frame(dt);
        let by = rt_box_ref.presented_pose("card").unwrap().shadows()[0].y;
        let dy = rt_drop_only.presented_pose("card").unwrap().shadows()[0].y;
        assert!(approx(by, dy, 1e-5), "frame {step}: box y={by} != drop y={dy}");
        assert_eq!(rt_drop_only.core().layer_drop_shadows().len(), 1);
        assert!(approx(rt_drop_only.core().layer_drop_shadows()[0].shadows[0].offset_px[1], dy, 1e-4));
        // Pure drop_shadow emits zero KIND_SHADOW box quads.
        assert_eq!(rt_drop_only.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Shadow)).count(), 0);
    }

    // Mixed list: slot 0 box_shadow + slot 1 drop_shadow both emit & spring on their own slots.
    let mut rt = Runtime::new(
        S { box_y: 4.0, drop_y: 8.0, show_drop: true, swap_to_box: false },
        build,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Shadow)), "slot 0 box_shadow emits KIND_SHADOW");
    assert_eq!(rt.core().layer_drop_shadows().len(), 1, "slot 1 drop_shadow emits LayerDropShadowDraw");
    assert_eq!(rt.core().layer_drop_shadows()[0].count, 1);

    // Removing drop_shadow fades it out while keeping alpha_cast = true (retreating_shadows).
    rt.update(|s, tx| { s.show_drop = false; tx.animated(); });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().layer_drop_shadows().len(), 1, "retreating drop_shadow stays alpha-cast");
    let ret_a = rt.core().layer_drop_shadows()[0].shadows[0].color[3];
    assert!(ret_a > 0.0 && ret_a < 0.5, "retreating drop_shadow fades alpha={ret_a}");
    let mut settle = 0;
    while settle < 360 && rt.frame(1.0 / 60.0) { settle += 1; }
    assert!(settle < 360, "retreating drop_shadow must settle");
    assert!(rt.core().layer_drop_shadows().is_empty(), "settled removal drops layer");
    assert!(rt.retreating_shadows_empty());

    // Re-adding drop_shadow fades it in from alpha 0.
    rt.update(|s, tx| { s.show_drop = true; tx.animated(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().layer_drop_shadows().len(), 1);
    let enter_a = rt.core().layer_drop_shadows()[0].shadows[0].color[3];
    assert!(enter_a > 0.0 && enter_a < 0.5, "added drop_shadow fades in alpha={enter_a}");
    let mut enter_settle = 0;
    while enter_settle < 360 && rt.frame(1.0 / 60.0) { enter_settle += 1; }
    assert!(enter_settle < 360);

    // Swapping slot 1 from drop_shadow to box_shadow lands immediately (no spring morph).
    rt.update(|s, tx| { s.swap_to_box = true; s.drop_y = 20.0; tx.animated(); });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().layer_drop_shadows().is_empty(), "swapped slot is no longer alpha-cast");
    assert_eq!(rt.presented_pose("card").unwrap().shadows()[1].y, 20.0, "slot swap lands at once");
}

#[test]
fn cpu_needs_gpu_classification_damage_hazards_and_captures() {
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(160.0, 120.0).child(
                el().key("item")
                    .absolute(30.0, 20.0)
                    .size(60.0, 50.0)
                    .fill(Color::BLACK)
                    .drop_shadow(4.0, 8.0, 12.0, Color::BLACK.alpha(0.5)),
            )
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // CPU boot classifies LayerDropShadow as degradable + cosmetic modifier.
    assert!(NeedsGpu::LayerDropShadow.is_degradable());
    assert!(NeedsGpu::LayerDropShadow.is_cosmetic_modifier());
    assert_eq!(NeedsGpu::LayerDropShadow.name(), "LayerDropShadow");
    let mut painter = CpuPainter::new(1);
    let mut pixels = vec![0u8; 160 * 120 * 4];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (160, 120), [1.0; 4]).spatial_nodes(rt.spatial_nodes());
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::LayerDropShadow));
    assert_eq!(
        painter.paint(&scene, &mut CpuTarget::new(&mut pixels, 160, 120)).unwrap_err(),
        NeedsGpu::LayerDropShadow,
    );
    painter
        .paint(&scene.degraded(true), &mut CpuTarget::new(&mut pixels, 160, 120))
        .expect("degraded CpuPainter paints drop-shadow element sharp");

    // Damage hazard rejects patching a LAYER_DROP_SHADOW_PARAM slot.
    let mut marker = Instance::begin_layer([30.0, 20.0, 60.0, 50.0], [0.0, 0.0, 160.0, 120.0], LayerSpec::default());
    marker.params[3] = LAYER_DROP_SHADOW_PARAM;
    let insts = [marker, Instance::end_layer()];
    assert_eq!(check_patched_slots(&[0], &insts, Some(&insts), &LayerHazards::default()), Err("layer"));

    // ScaledPaint at 2x doubles offset and sigma.
    let scaled = rt.paint_at_scale(2.0).expect("scaled paint 2x");
    assert_eq!(scaled.layer_drop_shadows.len(), 1);
    assert!(approx(scaled.layer_drop_shadows[0].shadows[0].offset_px[0], 8.0, 1e-4));
    assert!(approx(scaled.layer_drop_shadows[0].shadows[0].offset_px[1], 16.0, 1e-4));
    assert!(approx(scaled.layer_drop_shadows[0].shadows[0].sigma_px, 12.0, 1e-4));

    // SubtreeCapture translates box_rect to origin without disturbing live state.
    let live_before = rt.layer_drop_shadows().to_vec();
    let cap = rt.core_mut().prepare_subtree_capture("item").expect("subtree capture");
    assert_eq!(cap.layer_drop_shadows.len(), 1);
    let cd = &cap.layer_drop_shadows[0];
    assert!(approx(cd.box_rect[0], 0.0, 1e-3) && approx(cd.box_rect[1], 0.0, 1e-3));
    assert_eq!(cap.instances[cd.layer_instance as usize].uv, pack_u64_f32(cd.state_hash));
    assert_eq!(rt.layer_drop_shadows(), live_before.as_slice());
}

#[test]
fn gpu_disc_silhouette_matches_gaussian_reference_and_scale_settles() {
    let Some(gpu) = Gpu::test_headless() else { return };

    // 1. Shape check: 200x200 opaque black disc (radius 80, centred) on transparent ground,
    //    over a white 320x320 ground, with drop_shadow(0, 8, 16, black@50%).
    struct DiscState {
        px: Pixels,
        w: f32,
        h: f32,
        ox: f32,
        oy: f32,
    }
    let (disc_px, disc_alpha) = make_disc_pixels(200, 80.0);
    let (w, h) = (320u32, 320u32);
    let (ox, oy) = (60.0f32, 50.0f32);
    let mut rt = Runtime::new(
        DiscState { px: disc_px.clone(), w: w as f32, h: h as f32, ox, oy },
        |s: &DiscState, _: &mut Cx<DiscState>| {
            el().size(s.w, s.h).fill(Color::WHITE).child(
                el().absolute(s.ox, s.oy)
                    .size(200.0, 200.0)
                    .pixels(&s.px)
                    .drop_shadow(0.0, 8.0, 16.0, Color::BLACK.alpha(0.5)),
            )
        },
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, w, h);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let rgba = target.read(&gpu.device);

    // At (4, 4) inside the 200x200 image corner, where box_shadow() would draw, ground is untouched (255).
    let corner = pixel_at(&rgba, w, ox as u32 + 4, oy as u32 + 4);
    assert_eq!(corner[0], 255, "image corner must be untouched white: {corner:?}");
    assert_eq!(corner[1], 255);
    assert_eq!(corner[2], 255);

    // Compare every pixel > 1 pt outside the disc edge against exact CPU Gaussian (sigma=8, offset=(0,8), 50% black on white).
    let ref_blur = cpu_gaussian_ref(&disc_alpha, 200, 200, w as usize, h as usize, (ox as isize, oy as isize), (0, 8), 8.0);
    let cx = ox + 100.0;
    let cy = oy + 100.0;
    let mut max_diff = 0i32;
    let mut shadow_pixels_seen = 0usize;
    for y in 0..h {
        for x in 0..w {
            let dist = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy);
            if dist <= 81.0 {
                continue;
            }
            let expected_a = ref_blur[(y as usize) * (w as usize) + (x as usize)] * 0.5;
            let expected_rgb = ((1.0 - expected_a) * 255.0).round() as i32;
            let got = pixel_at(&rgba, w, x, y);
            if expected_a > 0.1 {
                shadow_pixels_seen += 1;
            }
            for ch in 0..3 {
                let d = (got[ch] as i32 - expected_rgb).abs();
                if d > max_diff {
                    max_diff = d;
                }
            }
        }
    }
    assert!(shadow_pixels_seen > 500, "expected substantial visible drop shadow below disc");
    assert!(max_diff <= 3, "drop shadow must match Gaussian reference within 3/255, max_diff={max_diff}");

    // 2. Live scale 2.0 doubles offset and sigma and settles after 0.5 s within 2/255.
    struct ZoomState {
        px: Pixels,
        zoom: Live<f32>,
    }
    let zoom = Live::new(1.0f32);
    let mut rt_z = Runtime::new(
        ZoomState { px: disc_px, zoom: zoom.clone() },
        |s, _: &mut Cx<ZoomState>| {
            el().size(480.0, 480.0).fill(Color::WHITE).child(
                el().absolute(40.0, 20.0)
                    .size(200.0, 200.0)
                    .origin(0.0, 0.0)
                    .live_scale(&s.zoom)
                    .pixels(&s.px)
                    .drop_shadow(0.0, 8.0, 16.0, Color::BLACK.alpha(0.5)),
            )
        },
        (480.0, 480.0),
        Env::new(true, 1.0),
    );
    rt_z.frame(0.0);
    zoom.set(2.0);
    rt_z.frame(1.0 / 60.0);
    let ds_z = &rt_z.core().layer_drop_shadows()[0].shadows[0];
    assert!(approx(ds_z.offset_px[1], 16.0, 1e-3), "offset doubled under live_scale(2.0)");
    assert!(approx(ds_z.sigma_px, 16.0, 1e-3), "sigma doubled under live_scale(2.0)");

    let target_z = Offscreen::new(&gpu.device, 480, 480);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_z, &mut rt_z);
    let frame_at_2x = target_z.read(&gpu.device);

    // Advance 0.5 s after zoom stops: frame must match within 2/255 (no pop on settle).
    for _ in 0..30 {
        rt_z.frame(1.0 / 60.0);
    }
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_z, &mut rt_z);
    let frame_settled = target_z.read(&gpu.device);
    let max_settle_diff = frame_at_2x
        .iter()
        .zip(&frame_settled)
        .map(|(&a, &b)| (a as i32 - b as i32).abs())
        .max()
        .unwrap_or(0);
    assert!(max_settle_diff <= 2, "live zoom settle diff={max_settle_diff} > 2/255");
}

#[test]
fn gpu_board_idle_zero_frames_and_pan_reuses_blur_cache() {
    let Some(gpu) = Gpu::test_headless() else { return };

    struct BoardState {
        px: Pixels,
        pan: Live<[f32; 2]>,
    }
    let (disc_px, _) = make_disc_pixels(64, 24.0);
    let pan = Live::new([0.0f32, 0.0]);
    // 20 x 300x300 cards (with nested isolated Kind::Layer + Kind::LayerEnd children on half)
    // kept unclipped inside a 960x720 board across integer and fractional live_offset pans.
    let mut rt = Runtime::new(
        BoardState { px: disc_px, pan: pan.clone() },
        |s, _: &mut Cx<BoardState>| {
            let mut board = el().size(960.0, 720.0).live_offset(&s.pan);
            for i in 0..20usize {
                let col = (i % 5) as f32;
                let row = (i / 5) as f32;
                let mut card = el()
                    .absolute(20.0 + col * 120.0, 20.0 + row * 100.0)
                    .size(300.0, 300.0)
                    .pixels(&s.px)
                    .drop_shadow(0.0, 6.0, 12.0, Color::BLACK.alpha(0.45));
                if i % 2 == 0 {
                    // Two children inside opacity(0.6) guarantee a non-folded nested Layer + LayerEnd.
                    card = card.child(
                        el().absolute(40.0, 40.0)
                            .size(120.0, 120.0)
                            .opacity(0.6)
                            .child(el().absolute(0.0, 0.0).size(60.0, 60.0).fill(Color::BLACK.alpha(0.5)))
                            .child(el().absolute(40.0, 40.0).size(60.0, 60.0).fill(Color::BLACK.alpha(0.5))),
                    );
                }
                board = board.child(card);
            }
            el().size(960.0, 720.0).fill(Color::WHITE).child(board)
        },
        (960.0, 720.0),
        Env::new(true, 1.0),
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 960, 720);

    rt.frame(0.0);
    assert!(!rt.animating(), "still board with drop shadows must request 0 frames");
    assert!(
        rt.instances.iter().filter(|i| i.kind() == Some(Kind::LayerEnd)).count() >= 30,
        "expected nested LayerEnd markers inside drop-shadow cards",
    );

    // 1. Encode without submitting (dropped encoder): blur cache entries MUST NOT become reusable!
    {
        let core = rt.core_mut();
        renderer.upload_images(&gpu.device, &gpu.queue, &mut core.images);
        renderer.set_fade_stops(core.fade_stops());
        renderer.set_layer_drop_shadows(core.layer_drop_shadows());
        renderer.core.prepare_offscreen_instances(
            &gpu.device,
            &gpu.queue,
            &mut core.text.atlas,
            &core.instances,
            (target.width, target.height),
        );
        let mut dropped_enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut dropped_enc, &target.view, core.clear_color());
    }
    let misses_after_drop = renderer.core.layers_fx().drop_shadow.cache_misses;
    let hits_after_drop = renderer.core.layers_fx().drop_shadow.cache_hits;
    assert_eq!(hits_after_drop, 0, "unsubmitted dropped encoder must not yield hits");

    // 2. Real submitted frame: must re-blur (0 cache hits from the dropped encoder!).
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(
        renderer.core.layers_fx().drop_shadow.cache_hits, hits_after_drop,
        "submitted frame must NOT reuse blur textures from an unsubmitted dropped encoder",
    );
    assert!(
        renderer.core.layers_fx().drop_shadow.cache_misses > misses_after_drop,
        "submitted frame must encode fresh blurs after dropped encoder",
    );

    // 3. Pan via live_offset (both integer and fractional) with nested layers: must re-blur 0 times!
    for &(dx, dy) in &[(12.0, 8.0), (19.5, 14.25), (31.0, 22.0)] {
        let misses_before = renderer.core.layers_fx().drop_shadow.cache_misses;
        let hits_before = renderer.core.layers_fx().drop_shadow.cache_hits;
        let passes_before = renderer.core.layers_fx().drop_shadow.blur_passes_encoded.load(Ordering::Relaxed);
        pan.set([dx, dy]);
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let misses_after = renderer.core.layers_fx().drop_shadow.cache_misses;
        let hits_after = renderer.core.layers_fx().drop_shadow.cache_hits;
        let passes_after = renderer.core.layers_fx().drop_shadow.blur_passes_encoded.load(Ordering::Relaxed);
        assert_eq!(misses_after, misses_before, "pan ({dx}, {dy}) must have 0 blur cache misses");
        assert_eq!(passes_after, passes_before, "pan ({dx}, {dy}) must encode 0 blur passes");
        assert_eq!(hits_after - hits_before, 20, "pan ({dx}, {dy}) must reuse all 20 cached 300x300 blurs");
    }

    // 4. >4 distinct non-zero sigmas on one element: 6th wide sigma blurs cleanly without aliasing.
    let (big_disc, _) = make_disc_pixels(200, 80.0);
    let mut rt6 = Runtime::new(
        big_disc,
        |px: &Pixels, _: &mut Cx<Pixels>| {
            el().size(320.0, 320.0).fill(Color::WHITE).child(
                el().absolute(60.0, 60.0)
                    .size(200.0, 200.0)
                    .pixels(px)
                    .opacity(0.8)
                    .drop_shadow(0.0, 0.0, 2.0, Color::BLACK.alpha(0.05))
                    .drop_shadow(0.0, 0.0, 4.0, Color::BLACK.alpha(0.05))
                    .drop_shadow(0.0, 0.0, 6.0, Color::BLACK.alpha(0.05))
                    .drop_shadow(0.0, 0.0, 8.0, Color::BLACK.alpha(0.05))
                    .drop_shadow(0.0, 0.0, 10.0, Color::BLACK.alpha(0.05))
                    .drop_shadow(0.0, 10.0, 40.0, Color::BLACK.alpha(0.8)),
            )
        },
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt6.frame(0.0);
    let mut r6 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let t6 = Offscreen::new(&gpu.device, 320, 320);
    r6.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t6, &mut rt6);
    assert_eq!(r6.core.layers_fx().drop_shadow.cache_misses, 6, "all 6 distinct sigmas blurred separately");
    let rgba6 = t6.read(&gpu.device);
    let far = pixel_at(&rgba6, 320, 160, 275);
    assert!(far[0] < 245, "6th shadow (sigma=20) must visibly extend past 5th shadow reach, got {far:?}");
    // Second frame reuses all 6 cached blurs with 0 extra misses.
    r6.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t6, &mut rt6);
    assert_eq!(r6.core.layers_fx().drop_shadow.cache_misses, 6);
    assert_eq!(r6.core.layers_fx().drop_shadow.cache_hits, 6);
}

#[test]
fn gpu_nested_drop_shadow_pan_reuses_blur_cache_and_bounds_preserve_halo() {
    let Some(gpu) = Gpu::test_headless() else { return };

    // 1. Panning a parent El::drop_shadow containing a nested child El::drop_shadow reuses both
    //    cached blurs (0 misses, 0 blur passes) under integer & fractional pans, while relative
    //    child movement or child shadow parameter edits still invalidate the parent blur key.
    struct NestedPanState {
        pan: Live<[f32; 2]>,
        child_dx: f32,
        child_blur: f32,
    }
    let pan = Live::new([0.0f32, 0.0]);
    let mut rt = Runtime::new(
        NestedPanState { pan: pan.clone(), child_dx: 0.0, child_blur: 12.0 },
        |s: &NestedPanState, _: &mut Cx<NestedPanState>| {
            el().size(480.0, 480.0).fill(Color::WHITE).child(
                el().size(480.0, 480.0).live_offset(&s.pan).child(
                    el().key("parent")
                        .absolute(60.0, 60.0)
                        .size(160.0, 160.0)
                        .drop_shadow(0.0, 8.0, 12.0, Color::BLACK.alpha(0.45))
                        .child(
                            el().key("child")
                                .absolute(20.0 + s.child_dx, 20.0)
                                .size(80.0, 80.0)
                                .fill(Color::BLACK)
                                .drop_shadow(12.0, 16.0, s.child_blur, Color::BLACK.alpha(0.5)),
                        ),
                ),
            )
        },
        (480.0, 480.0),
        Env::new(true, 1.0),
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 480, 480);

    rt.frame(0.0);
    assert_eq!(rt.core().layer_drop_shadows().len(), 2);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(renderer.core.layers_fx().drop_shadow.cache_misses, 2);
    assert_eq!(renderer.core.layers_fx().drop_shadow.cache_hits, 0);

    for &(dx, dy) in &[(14.0, 10.0), (23.5, 17.25), (36.0, 28.0)] {
        let misses = renderer.core.layers_fx().drop_shadow.cache_misses;
        let hits = renderer.core.layers_fx().drop_shadow.cache_hits;
        let passes = renderer.core.layers_fx().drop_shadow.blur_passes_encoded.load(Ordering::Relaxed);
        pan.set([dx, dy]);
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        assert_eq!(renderer.core.layers_fx().drop_shadow.cache_misses, misses, "nested pan ({dx}, {dy}): 0 misses");
        assert_eq!(
            renderer.core.layers_fx().drop_shadow.blur_passes_encoded.load(Ordering::Relaxed),
            passes,
            "nested pan ({dx}, {dy}): 0 blur passes",
        );
        assert_eq!(renderer.core.layers_fx().drop_shadow.cache_hits - hits, 2, "parent + child reuse cached blurs");
    }

    // Relative child move invalidates parent blur while child still reuses its own cached blur.
    let misses_before_move = renderer.core.layers_fx().drop_shadow.cache_misses;
    let hits_before_move = renderer.core.layers_fx().drop_shadow.cache_hits;
    rt.update(|s, _| s.child_dx = 12.0);
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(renderer.core.layers_fx().drop_shadow.cache_misses - misses_before_move, 1);
    assert_eq!(renderer.core.layers_fx().drop_shadow.cache_hits - hits_before_move, 1);

    // Changing child blur radius invalidates both child and parent blurs.
    let misses_before_blur = renderer.core.layers_fx().drop_shadow.cache_misses;
    rt.update(|s, _| s.child_blur = 24.0);
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(renderer.core.layers_fx().drop_shadow.cache_misses - misses_before_blur, 2);

    // 2. Recursive nested drop-shadow halo expansion (grandparent -> parent -> child): child's red
    //    shadow extends +110 px right of primitive bounds, parent casts a blue shadow of that halo
    //    +60 px down, and grandparent casts a green shadow of parent's halo another +70 px down.
    let mut rt_halo = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
            const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
            const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
            el().size(360.0, 360.0).fill(Color::WHITE).child(
                el().key("grand")
                    .absolute(40.0, 40.0)
                    .size(80.0, 80.0)
                    .drop_shadow(0.0, 70.0, 8.0, GREEN)
                    .child(
                        el().key("parent")
                            .absolute(0.0, 0.0)
                            .size(80.0, 80.0)
                            .drop_shadow(0.0, 60.0, 8.0, BLUE)
                            .child(
                                el().key("child")
                                    .absolute(10.0, 10.0)
                                    .size(60.0, 60.0)
                                    .fill(Color::BLACK)
                                    .drop_shadow(110.0, 0.0, 8.0, RED),
                            ),
                    ),
            )
        },
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    rt_halo.frame(0.0);
    assert_eq!(rt_halo.core().layer_drop_shadows().len(), 3);
    let mut r_halo = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let t_halo = Offscreen::new(&gpu.device, 360, 360);
    r_halo.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t_halo, &mut rt_halo);
    let rgba = t_halo.read(&gpu.device);
    let child_halo = pixel_at(&rgba, 360, 190, 80);
    assert!(child_halo[0] > 240 && child_halo[1] < 15 && child_halo[2] < 15, "child red halo uncropped: {child_halo:?}");
    let parent_halo = pixel_at(&rgba, 360, 190, 140);
    assert!(parent_halo[0] < 15 && parent_halo[1] < 15 && parent_halo[2] > 240, "parent blue shadow of child halo uncropped: {parent_halo:?}");
    let grand_halo = pixel_at(&rgba, 360, 190, 210);
    assert!(grand_halo[0] < 15 && grand_halo[1] > 240 && grand_halo[2] < 15, "grandparent green shadow of nested halo uncropped: {grand_halo:?}");
}

#[test]
fn gpu_drop_shadow_absorbs_opacity_without_bleed_or_double_fade() {
    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };

    // 1. Single opaque white card with opacity(0.5) + zero-offset red drop_shadow: opacity folds
    //    onto the drop-shadow layer so the card draws opaque inside and composites cleanly at 50%
    //    white over black with zero red bleed-through.
    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(120.0, 120.0).fill(Color::BLACK).child(
                el().key("card")
                    .absolute(20.0, 20.0)
                    .size(80.0, 80.0)
                    .fill(Color::WHITE)
                    .opacity(0.5)
                    .drop_shadow(0.0, 0.0, 0.0, RED),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let layers: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(Kind::Layer)).collect();
    assert_eq!(layers.len(), 1, "opacity folds onto the single drop-shadow layer");
    assert_eq!(layers[0].params[3], LAYER_DROP_SHADOW_PARAM);
    assert!(approx(layers[0].fill[3], 0.5, 1e-4), "drop-shadow layer carries 0.5 opacity");
    let card_rect = rt.instances.iter().find(|i| i.kind() == Some(Kind::Rect) && approx(i.rect[2], 80.0, 1.0)).expect("card rect");
    assert!(approx(card_rect.fill[3], 1.0, 1e-4), "card paints at full alpha inside drop-shadow layer");

    if let Some(gpu) = Gpu::test_headless() {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, 120, 120);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let rgba = target.read(&gpu.device);
        let center = pixel_at(&rgba, 120, 60, 60);
        assert!(
            center[0].abs_diff(128) <= 2 && center[1].abs_diff(128) <= 2 && center[2].abs_diff(128) <= 2
                && center[0].abs_diff(center[1]) <= 1 && center[1].abs_diff(center[2]) <= 1,
            "50% white card with zero-offset red drop_shadow must sample pure 50% white (zero red bleed), got {center:?}",
        );
    }

    // 2. Multi-child fading container with drop_shadow emits a single Kind::Layer (no redundant
    //    nested opacity layer) and paints children at full alpha inside it.
    let mut rt_multi = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(160.0, 120.0).child(
                el().key("group")
                    .absolute(20.0, 20.0)
                    .size(100.0, 80.0)
                    .opacity(0.5)
                    .drop_shadow(0.0, 6.0, 12.0, Color::BLACK.alpha(0.5))
                    .child(el().absolute(0.0, 0.0).size(40.0, 40.0).fill(Color::WHITE))
                    .child(el().absolute(50.0, 0.0).size(40.0, 40.0).fill(Color::WHITE)),
            )
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_multi.frame(0.0);
    let multi_layers: Vec<_> = rt_multi.instances.iter().filter(|i| i.kind() == Some(Kind::Layer)).collect();
    assert_eq!(multi_layers.len(), 1, "fading multi-child drop_shadow uses one Kind::Layer");
    assert_eq!(multi_layers[0].params[3], LAYER_DROP_SHADOW_PARAM);
    assert!(approx(multi_layers[0].fill[3], 0.5, 1e-4));
    let child_rects: Vec<_> = rt_multi.instances.iter().filter(|i| i.kind() == Some(Kind::Rect)).collect();
    assert_eq!(child_rects.len(), 2);
    assert!(child_rects.iter().all(|r| approx(r.fill[3], 1.0, 1e-4)));

    // 3. Presence BlurAtlas turn folding keeps opacity on the outer turned layer and leaves the
    //    inner drop-shadow layer at opacity 1.0 (no double-fade).
    let mut rt_pres = Runtime::new(
        false,
        |show: &bool, _: &mut Cx<bool>| {
            let tr = rune_motion::Transition::scale(0.92)
                .combined(rune_motion::Transition::opacity())
                .combined(rune_motion::Transition::blur(2.0));
            let mut root = el().size(160.0, 160.0);
            if *show {
                root = root.child(
                    el().key("card")
                        .absolute(20.0, 20.0)
                        .size(80.0, 80.0)
                        .fill(Color::WHITE)
                        .drop_shadow(0.0, 6.0, 12.0, Color::BLACK.alpha(0.5))
                        .transition(tr)
                        .child(el().absolute(10.0, 10.0).size(40.0, 40.0).fill(Color::BLACK)),
                );
            }
            root
        },
        (160.0, 160.0),
        Env::new(true, 1.0),
    );
    rt_pres.frame(0.0);
    rt_pres.update(|show, _| *show = true);
    rt_pres.frame(0.0);
    rt_pres.frame(0.05);
    let pres_layers: Vec<_> = rt_pres.instances.iter().filter(|i| i.kind() == Some(Kind::Layer)).collect();
    assert_eq!(pres_layers.len(), 2, "presence turn + drop_shadow emit exactly 2 layers");
    assert!(pres_layers[0].layer_transform().is_some(), "outer layer is hoisted presence turn");
    assert!(pres_layers[0].params[2] > 0.0, "outer presence layer carries folded blur");
    assert!(pres_layers[0].fill[3] > 0.0 && pres_layers[0].fill[3] < 1.0, "outer presence layer carries folded opacity");
    assert_eq!(pres_layers[1].params[3], LAYER_DROP_SHADOW_PARAM);
    assert!(approx(pres_layers[1].fill[3], 1.0, 1e-4), "inner drop_shadow layer stays 1.0 (no double-fade)");
}
