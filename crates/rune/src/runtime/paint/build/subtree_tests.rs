//! Tests for isolated element-subtree pixel capture (`Tx::capture_subtree`,
//! `Runtime::capture_subtree_pixels`, `CpuPainter::capture_subtree`, and
//! `Renderer::capture_subtree_pixels`).

use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::{Color, Cx, El, Env, Pixels, Runtime, el};

fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn isolated_scene_view(_: &(), _: &mut Cx<()>) -> El {
    // Bright-red root + bright-red sibling behind + positioned blue rounded card with white
    // child badge + bright-green overlapping overlay on top of the card.
    el().w_full()
        .h_full()
        .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
        .child(
            el().absolute(0.0, 0.0)
                .size(200.0, 120.0)
                .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
        )
        .child(
            el().key("card")
                .absolute(50.0, 30.0)
                .size(60.0, 40.0)
                .radius(12.0)
                .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
                .child(
                    el().absolute(20.0, 15.0)
                        .size(20.0, 10.0)
                        .fill(Color::WHITE),
                ),
        )
        .child(
            el().key("occluder")
                .absolute(45.0, 25.0)
                .size(70.0, 50.0)
                .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
        )
}

fn assert_isolated_card_pixels(pixels: &Pixels, scale: u32) {
    let expected_w = 60 * scale;
    let expected_h = 40 * scale;
    assert_eq!(pixels.size(), (expected_w, expected_h));

    let checked = pixels.with_rgba(|w, h, rgba| {
        assert_eq!((w, h), (expected_w, expected_h));
        assert_eq!(rgba.len(), (expected_w * expected_h * 4) as usize);

        // Outer corner outside the 12pt rounded radius must be fully transparent:
        // neither the bright-red background nor the bright-green occluder may leak in.
        assert_eq!(pixel_at(rgba, w, 0, 0), [0, 0, 0, 0], "top-left corner must be transparent");
        assert_eq!(pixel_at(rgba, w, w - 1, 0), [0, 0, 0, 0], "top-right corner must be transparent");
        assert_eq!(pixel_at(rgba, w, 0, h - 1), [0, 0, 0, 0], "bottom-left corner must be transparent");
        assert_eq!(pixel_at(rgba, w, w - 1, h - 1), [0, 0, 0, 0], "bottom-right corner must be transparent");

        // Card interior outside the white child badge must be pure blue (no green occluder!).
        let blue_px = pixel_at(rgba, w, 10 * scale, 20 * scale);
        assert_eq!(blue_px, [0, 0, 255, 255], "card interior should be pure blue");

        // Inner child badge at local (20..40, 15..25) must be pure white.
        let white_px = pixel_at(rgba, w, 30 * scale, 20 * scale);
        assert_eq!(white_px, [255, 255, 255, 255], "child badge should be pure white");

        // No pixel anywhere in the isolated capture may contain red-only background or green-only occluder.
        for p in rgba.as_chunks::<4>().0 {
            if p[3] > 0 {
                let red_only = p[0] > 16 && p[1] < 8 && p[2] < 8;
                let green_only = p[1] > 16 && p[0] < 8 && p[2] < 8;
                assert!(!red_only, "red background leaked into isolated capture: {p:?}");
                assert!(!green_only, "green sibling overlay leaked into isolated capture: {p:?}");
            }
        }
    });
    assert!(checked.is_some(), "captured Pixels must contain RGBA data");
}

#[test]
fn subtree_capture_isolates_keyed_element_at_1x_and_2x() {
    for scale in [1.0f32, 2.0f32] {
        let mut rt = Runtime::new((), isolated_scene_view, (200.0, 120.0), Env::new(true, scale));
        rt.frame(0.0);
        let before_instances = rt.instances.clone();

        let pixels = rt.capture_subtree_pixels("card").expect("card capture must succeed");
        assert_isolated_card_pixels(&pixels, scale as u32);

        // Live frame instances must remain byte-for-byte intact.
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&rt.instances),
            bytemuck::cast_slice::<_, u8>(&before_instances),
            "subtree capture must not disturb live frame instances"
        );
    }
}

#[test]
fn cpu_painter_capture_subtree_preserves_retained_window_cache() {
    let mut rt = Runtime::new((), isolated_scene_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut painter = CpuPainter::new(2);
    let mut window_buf = vec![0u8; 200 * 120 * 4];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (200, 120), rt.clear_color());
    let first = painter.paint(&scene, &mut Target::new(&mut window_buf, 200, 120)).unwrap();
    assert!(first.dirty_tiles > 0);

    // Capturing a subtree must work AND leave the retained window tile cache clean.
    let pixels = painter.capture_subtree(&mut rt, "card").expect("CpuPainter subtree capture");
    assert_isolated_card_pixels(&pixels, 1);

    let scene2 = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (200, 120), rt.clear_color());
    let second = painter.paint(&scene2, &mut Target::new(&mut window_buf, 200, 120)).unwrap();
    assert_eq!(second.dirty_tiles, 0, "subtree capture must not invalidate CpuPainter tile cache");
}

#[test]
fn subtree_capture_errors_on_unbuilt_unmounted_and_zero_sized() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .child(el().key("zero").size(0.0, 0.0).fill(Color::WHITE))
                .child(el().key("flat").size(0.0, 24.0).fill(Color::WHITE))
                .child(el().key("ok").size(16.0, 16.0).fill(Color::WHITE))
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );

    assert!(rt.capture_subtree_pixels("ok").is_err(), "capture before first frame must Err");

    rt.frame(0.0);
    assert!(rt.capture_subtree_pixels("missing").is_err(), "unmounted key must Err");
    assert!(rt.capture_subtree_pixels("").is_err(), "empty key must Err");
    assert!(rt.capture_subtree_pixels("zero").is_err(), "0x0 element must Err");
    assert!(rt.capture_subtree_pixels("flat").is_err(), "0x24 element must Err");
    assert_eq!(rt.capture_subtree_pixels("ok").unwrap().size(), (16, 16));
}

#[test]
fn tx_capture_subtree_delivers_isolated_pixels_and_errors_next_frame() {
    #[derive(Default)]
    struct App {
        ok_result: Option<Result<Pixels, String>>,
        err_result: Option<Result<Pixels, String>>,
    }

    let mut rt = Runtime::new(
        App::default(),
        |_: &App, _| {
            el().w_full()
                .h_full()
                .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
                .child(
                    el().key("card")
                        .absolute(50.0, 30.0)
                        .size(60.0, 40.0)
                        .radius(12.0)
                        .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
                        .child(el().absolute(20.0, 15.0).size(20.0, 10.0).fill(Color::WHITE)),
                )
                .child(
                    el().absolute(45.0, 25.0)
                        .size(70.0, 50.0)
                        .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
                )
        },
        (200.0, 120.0),
        Env::new(true, 2.0),
    );

    rt.frame(0.0);

    // Queue both a valid capture and a missing-key capture via Tx::capture_subtree.
    rt.update(|_, tx| {
        tx.capture_subtree("card", |s: &mut App, res, _| {
            s.ok_result = Some(res);
        });
        tx.capture_subtree("nonexistent", |s: &mut App, res, _| {
            s.err_result = Some(res);
        });
    });

    // Frame 1 builds and fulfills the captures; Frame 2 delivers the callbacks.
    rt.frame(0.0);
    assert!(rt.state.ok_result.is_none());
    rt.frame(0.0);

    let ok = rt.state.ok_result.as_ref().expect("ok callback must run");
    let pixels = ok.as_ref().expect("card capture must succeed");
    assert_isolated_card_pixels(pixels, 2);

    let err = rt.state.err_result.as_ref().expect("err callback must run");
    assert!(err.is_err(), "missing key must deliver Err");
}

#[test]
fn subtree_capture_ignores_ancestor_clip_and_ancestor_opacity() {
    // Parent clips to 10x10 and fades to 0.25, yet capturing the 40x30 child yields its full,
    // unfaded, unclipped 40x30 isolated pixels.
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full().h_full().fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }).child(
                el().absolute(20.0, 20.0)
                    .size(10.0, 10.0)
                    .clip_soft(0.0)
                    .opacity(0.25)
                    .child(
                        el().key("item")
                            .size(40.0, 30.0)
                            .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }),
                    ),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let pixels = rt.capture_subtree_pixels("item").expect("clipped child capture");
    assert_eq!(pixels.size(), (40, 30));
    pixels.with_rgba(|w, _h, rgba| {
        // Pixel at (35, 25) is well outside the parent's 10x10 clip, yet fully blue and opaque!
        assert_eq!(pixel_at(rgba, w, 35, 25), [0, 0, 255, 255]);
        assert_eq!(pixel_at(rgba, w, 0, 0), [0, 0, 255, 255]);
    });
}

#[test]
fn subtree_capture_preserves_own_opacity_and_straight_alpha() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full().h_full().fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }).child(
                el().key("translucent")
                    .absolute(10.0, 10.0)
                    .size(20.0, 20.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 0.5 }),
            )
        },
        (80.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let pixels = rt.capture_subtree_pixels("translucent").unwrap();
    assert_eq!(pixels.size(), (20, 20));
    pixels.with_rgba(|w, _h, rgba| {
        let p = pixel_at(rgba, w, 10, 10);
        // Straight-alpha RGBA8: RGB stays ~pure blue (255), alpha is ~128, zero red bleed.
        assert_eq!(p[0], 0, "no red bleed");
        assert_eq!(p[1], 0, "no green bleed");
        assert!(p[2] >= 250, "straight-alpha blue channel should stay near 255, got {p:?}");
        assert!(p[3].abs_diff(128) <= 2, "alpha should be ~128, got {p:?}");
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_renderer_capture_subtree_isolates_keyed_element() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new((), isolated_scene_view, (200.0, 120.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    let pixels = renderer
        .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "card")
        .expect("GPU subtree capture must succeed");
    assert_isolated_card_pixels(&pixels, 2);
}

#[test]
fn hosted_prepare_pending_resolves_invalid_and_oversized_same_turn() {
    #[derive(Default)]
    struct App {
        card: Option<Result<Pixels, String>>,
        missing: Option<Result<Pixels, String>>,
        wide: Option<Result<Pixels, String>>,
    }

    let mut rt = Runtime::new(
        App::default(),
        |_: &App, _| {
            el().w_full()
                .h_full()
                .child(el().key("card").size(20.0, 10.0).fill(Color::WHITE))
                .child(el().key("wide").size(80.0, 10.0).fill(Color::WHITE))
        },
        (120.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_subtree_capture_hosted(true);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.capture_subtree("card", |s: &mut App, res, _| s.card = Some(res));
        tx.capture_subtree("missing", |s: &mut App, res, _| s.missing = Some(res));
        tx.capture_subtree("wide", |s: &mut App, res, _| s.wide = Some(res));
    });
    rt.frame(0.0);
    assert!(rt.core().has_pending_subtree_captures());

    let (prepared, resolved_now) = rt.core_mut().prepare_pending_subtree_captures(64);
    assert!(resolved_now, "missing and oversized requests must resolve same-turn");
    assert!(!rt.core().has_pending_subtree_captures());
    assert_eq!(prepared.len(), 1);
    let (card_id, card_capture) = &prepared[0];
    assert_eq!(card_capture.size, (20, 10));

    // Next frame delivers only the two immediate validation failures; `card` waits for backend.
    rt.frame(0.0);
    assert!(rt.state.card.is_none());
    assert!(rt.state.missing.as_ref().is_some_and(Result::is_err));
    let wide_err = rt.state.wide.as_ref().expect("wide error delivered").as_ref().unwrap_err();
    assert!(
        wide_err.contains("exceeds GPU max texture size 64"),
        "expected max texture error, got: {wide_err}"
    );

    let fake_pixels = Pixels::new();
    fake_pixels.set(20, 10, vec![255u8; 20 * 10 * 4]);
    assert!(!rt.core_mut().resolve_subtree_captures(std::iter::empty()));
    assert!(rt.core_mut().resolve_subtree_captures([(*card_id, Ok(fake_pixels))]));
    rt.frame(0.0);
    assert_eq!(rt.state.card.as_ref().unwrap().as_ref().unwrap().size(), (20, 10));
}

#[test]
fn hosted_cancel_pending_and_empty_readback_queue_contract() {
    use crate::render::subtree_readback::SubtreeReadbackQueue;

    let mut queue = SubtreeReadbackQueue::default();
    assert!(queue.is_empty());
    assert!(queue.poll(None, true).is_empty());
    assert!(queue.fail_all("GPU device lost").is_empty());

    let mut rt = Runtime::new(
        Option::<Result<Pixels, String>>::None,
        |_, _| el().key("card").size(16.0, 16.0).fill(Color::WHITE),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_subtree_capture_hosted(true);
    rt.frame(0.0);
    assert!(!rt.core_mut().cancel_pending_subtree_captures("GPU device lost"));

    rt.update(|_, tx| {
        tx.capture_subtree("card", |s: &mut Option<Result<Pixels, String>>, res, _| *s = Some(res));
    });
    rt.frame(0.0);
    assert!(rt.core_mut().cancel_pending_subtree_captures("GPU device lost"));
    rt.frame(0.0);
    assert_eq!(rt.state.as_ref().unwrap().as_ref().unwrap_err().as_str(), "GPU device lost");
}

#[test]
fn prepare_subtree_capture_carries_and_translates_mask_and_shader_records() {
    use std::f32::consts::{FRAC_PI_2, PI};

    use crate::ElementShader;
    use crate::render::{LAYER_MASK_PARAM, LAYER_SHADER_PARAM, pack_u64_f32};

    const DECOY_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    return rune_sample(in.uv);
}
"#;
    const CARD_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let src = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(in.uv.x, in.uv.y, rune_param(0u), src.a));
}
"#;

    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 120.0)
                .child(
                    el().key("decoy")
                        .absolute(0.0, 0.0)
                        .size(20.0, 20.0)
                        .fill(Color::WHITE)
                        .mask_linear(PI, [(0.0, 1.0), (1.0, 0.0)])
                        .shader(ElementShader::new(DECOY_WGSL)),
                )
                .child(
                    el().key("empty_masked")
                        .absolute(10.0, 10.0)
                        .size(16.0, 16.0)
                        .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)]),
                )
                .child(
                    el().key("card")
                        .absolute(40.0, 25.0)
                        .size(60.0, 30.0)
                        .fill(Color::WHITE)
                        .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)])
                        .shader(ElementShader::new(CARD_WGSL).uniform_f32(0.75).with_clock())
                        .child(
                            el().absolute(10.0, 5.0)
                                .size(20.0, 15.0)
                                .fill(Color::WHITE)
                                .mask_fade_y(0.25, 0.25),
                        ),
                )
        },
        (200.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(1.5);

    let before_instances = rt.instances.clone();
    let before_masks = rt.core().layer_masks().to_vec();
    let before_shader_hashes: Vec<(u32, [f32; 4], u64)> = rt
        .core()
        .element_shaders()
        .iter()
        .map(|s| (s.layer_instance, s.element_rect, s.state_hash))
        .collect();

    // Empty masked container must elide cleanly without touching live mask entries.
    let empty = rt.core_mut().prepare_subtree_capture("empty_masked").expect("empty masked capture");
    assert!(empty.layer_masks.is_empty());
    assert!(empty.element_shaders.is_empty());

    let capture = rt.core_mut().prepare_subtree_capture("card").expect("card capture");
    assert_eq!(capture.size, (120, 60));
    assert_eq!(capture.layer_masks.len(), 2);
    assert_eq!(capture.element_shaders.len(), 1);

    let root_mask = &capture.layer_masks[0];
    assert_eq!(root_mask.box_rect, [0.0, 0.0, 120.0, 60.0]);
    let root_mask_inst = &capture.instances[root_mask.layer_instance as usize];
    assert_eq!(root_mask_inst.params[3], LAYER_MASK_PARAM);
    assert_eq!(root_mask_inst.uv, pack_u64_f32(root_mask.state_hash));

    let child_mask = &capture.layer_masks[1];
    assert_eq!(child_mask.box_rect, [20.0, 10.0, 40.0, 30.0]);
    let child_mask_inst = &capture.instances[child_mask.layer_instance as usize];
    assert_eq!(child_mask_inst.params[3], LAYER_MASK_PARAM);
    assert_eq!(child_mask_inst.uv, pack_u64_f32(child_mask.state_hash));

    let shader = &capture.element_shaders[0];
    assert_eq!(shader.element_rect, [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(shader.logical_size, [60.0, 30.0]);
    assert_eq!(shader.scale, 2.0);
    assert_eq!(shader.param_count, 1);
    assert_eq!(shader.params[0][0], 0.75);
    assert_eq!(shader.uniform_block([0.0, 0.0, 120.0, 60.0], true).layer_offset, [0.0, 0.0]);
    let shader_inst = &capture.instances[shader.layer_instance as usize];
    assert_eq!(shader_inst.params[3], LAYER_SHADER_PARAM);
    assert_eq!(shader_inst.uv, pack_u64_f32(shader.state_hash));

    // Scaled subtree capture also translates `element_rect` and refreshes its marker `uv`.
    let scaled = rt.paint_subtree_at_scale("card", 2.0).expect("scaled card paint");
    assert_eq!(scaled.element_shaders.len(), 1);
    let ss = &scaled.element_shaders[0];
    assert_eq!(ss.element_rect, [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(scaled.instances[ss.layer_instance as usize].uv, pack_u64_f32(ss.state_hash));

    // Live frame instances, masks, and shaders stay untouched.
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rt.instances),
        bytemuck::cast_slice::<_, u8>(&before_instances),
    );
    assert_eq!(rt.core().layer_masks(), before_masks.as_slice());
    let after_shader_hashes: Vec<(u32, [f32; 4], u64)> = rt
        .core()
        .element_shaders()
        .iter()
        .map(|s| (s.layer_instance, s.element_rect, s.state_hash))
        .collect();
    assert_eq!(after_shader_hashes, before_shader_hashes);
}

#[cfg(not(target_arch = "wasm32"))]
fn crop_straight_rgba(
    full_premul: &[u8],
    full_w: u32,
    origin: (u32, u32),
    size: (u32, u32),
    srgb_target: bool,
) -> Vec<u8> {
    let (ox, oy) = origin;
    let (w, h) = size;
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let src = (((oy + y) * full_w + ox) * 4) as usize;
        let dst = (y * w * 4) as usize;
        let len = (w * 4) as usize;
        out[dst..dst + len].copy_from_slice(&full_premul[src..src + len]);
    }
    crate::render::surface_alpha::premul_to_straight_rgba(&mut out, false, srgb_target);
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn assert_capture_matches_crop(pixels: &Pixels, expected: &[u8], size: (u32, u32), label: &str) {
    assert_eq!(pixels.size(), size, "{label}: size mismatch");
    let checked = pixels.with_rgba(|w, h, actual| {
        assert_eq!((w, h), size, "{label}: RGBA dimensions mismatch");
        assert_eq!(actual.len(), expected.len(), "{label}: byte length mismatch");
        for y in 0..h {
            for x in 0..w {
                let a = pixel_at(actual, w, x, y);
                let e = pixel_at(expected, w, x, y);
                assert!(
                    a[3].abs_diff(e[3]) <= 1,
                    "{label}: alpha mismatch at ({x}, {y}): actual={a:?} expected={e:?}",
                );
                if e[3] == 0 && a[3] == 0 {
                    assert_eq!(a, [0, 0, 0, 0], "{label}: transparent RGB leak at ({x}, {y})");
                } else if e[3] >= 8 {
                    for ch in 0..3 {
                        assert!(
                            a[ch].abs_diff(e[ch]) <= 2,
                            "{label}: channel {ch} mismatch at ({x}, {y}): actual={a:?} expected={e:?}",
                        );
                    }
                }
            }
        }
    });
    assert!(checked.is_some(), "{label}: captured Pixels must contain RGBA data");
}

#[cfg(not(target_arch = "wasm32"))]
fn redraw_live_without_resetting_layers<S: 'static>(
    gpu: &crate::render::Gpu,
    renderer: &mut crate::render::Renderer,
    target: &crate::render::Offscreen,
    rt: &mut Runtime<S>,
) -> Vec<u8> {
    let core = rt.core_mut();
    renderer.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut core.text.atlas,
        &core.instances,
        (target.width, target.height),
    );
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, core.clear_color());
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_subtree_capture_matches_full_frame_for_mask_linear_and_linear_blend() {
    use std::f32::consts::{FRAC_PI_2, PI};

    use crate::color::srgb_decode;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};

    fn srgb_color(r: f32, g: f32, b: f32) -> Color {
        Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
    }

    let Some(gpu) = Gpu::test_headless() else { return };

    for (srgb_blend, format, label) in [
        (true, OFFSCREEN_FORMAT, "srgb_blend"),
        (false, OFFSCREEN_FORMAT_LINEAR, "linear_blend"),
    ] {
        let scale = 2u32;
        let mut rt = Runtime::new(
            (),
            |_, _| {
                el().size(200.0, 120.0)
                    // Decoy live masked layer at instance index 0 with opposite vertical ramp.
                    .child(
                        el().absolute(0.0, 0.0)
                            .size(30.0, 30.0)
                            .fill(srgb_color(0.0, 0.0, 1.0))
                            .mask_linear(PI, [(0.0, 1.0), (1.0, 0.0)]),
                    )
                    .child(
                        el().key("masked")
                            .absolute(60.0, 30.0)
                            .size(80.0, 40.0)
                            .mask_linear(FRAC_PI_2, [(0.0, 0.0), (1.0, 1.0)])
                            // Overlapping opaque children verify isolated masking (no green bleed).
                            .child(el().absolute(0.0, 0.0).size(80.0, 40.0).fill(srgb_color(0.0, 1.0, 0.0)))
                            .child(el().absolute(0.0, 0.0).size(80.0, 40.0).fill(srgb_color(1.0, 0.0, 0.0)))
                            .child(
                                el().absolute(20.0, 4.0)
                                    .size(40.0, 32.0)
                                    .fill(Color::WHITE)
                                    .mask_fade_y(0.25, 0.25),
                            ),
                    )
            },
            (200.0, 120.0),
            Env::new(true, scale as f32),
        );
        rt.transparent = true;
        rt.set_srgb_blend(srgb_blend);
        rt.frame(0.0);

        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_srgb_blend(srgb_blend);
        let target = Offscreen::with_format(&gpu.device, 200 * scale, 120 * scale, format);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let full_rgba = target.read(&gpu.device);
        let expected = crop_straight_rgba(
            &full_rgba,
            200 * scale,
            (60 * scale, 30 * scale),
            (80 * scale, 40 * scale),
            format.is_srgb(),
        );

        let captured = renderer
            .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "masked")
            .expect("GPU masked subtree capture must succeed");
        assert_capture_matches_crop(&captured, &expected, (80 * scale, 40 * scale), label);

        // Sanity-check ramp direction (left near transparent, mid ~50%, right opaque, no green).
        captured.with_rgba(|w, _h, rgba| {
            let left = pixel_at(rgba, w, 0, 2);
            let mid = pixel_at(rgba, w, w / 2, 2);
            let right = pixel_at(rgba, w, w - 1, 2);
            assert!(left[3] < 8, "{label}: left edge should be transparent, got {left:?}");
            assert!(mid[3].abs_diff(128) <= 4, "{label}: mid alpha should be ~128, got {mid:?}");
            assert!(right[3] > 248, "{label}: right edge should be opaque, got {right:?}");
            assert_eq!(mid[1], 0, "{label}: lower green child must not bleed through masked red");
        });

        // Live frame's pending masks must be restored without re-uploading via `set_layer_masks`.
        let after_live = redraw_live_without_resetting_layers(&gpu, &mut renderer, &target, &mut rt);
        assert_eq!(after_live, full_rgba, "{label}: live frame pending masks must be restored");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_subtree_capture_matches_full_frame_for_element_shader_and_combined_mask() {
    use crate::ElementShader;
    use crate::render::subtree_readback::SubtreeReadbackQueue;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    const DECOY_CYAN_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let src = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(0.0, 1.0, 1.0, src.a));
}
"#;
    const UV_GRADIENT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let src = rune_sample_srgb(in.uv);
    let b = clamp(rune_param(0u), 0.0, 1.0);
    let rgb = vec3<f32>(clamp(in.uv.x, 0.0, 1.0), clamp(in.uv.y, 0.0, 1.0), b);
    return rune_from_srgb(vec4<f32>(rgb, src.a));
}
"#;

    let Some(gpu) = Gpu::test_headless() else { return };
    let scale = 2u32;
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 100.0)
                // Decoy live shader layer at instance index 0 (solid cyan).
                .child(
                    el().absolute(0.0, 0.0)
                        .size(24.0, 24.0)
                        .fill(Color::WHITE)
                        .shader(ElementShader::new(DECOY_CYAN_WGSL)),
                )
                // Combined `El::shader` (UV + uniform) and `El::mask_fade_x` on an offset subtree.
                .child(
                    el().key("shaded")
                        .absolute(55.0, 25.0)
                        .size(64.0, 48.0)
                        .fill(Color::WHITE)
                        .mask_fade_x(0.25, 0.25)
                        .shader(ElementShader::new(UV_GRADIENT_WGSL).uniform_f32(0.5)),
                )
                // Partially clipped shaded child exercises nonzero `layer_offset`.
                .child(
                    el().key("clipped_host")
                        .absolute(130.0, 20.0)
                        .size(40.0, 40.0)
                        .clip_soft(0.0)
                        .child(
                            el().absolute(-10.0, 8.0)
                                .size(36.0, 24.0)
                                .fill(Color::WHITE)
                                .shader(ElementShader::new(UV_GRADIENT_WGSL).uniform_f32(0.75)),
                        ),
                )
        },
        (200.0, 100.0),
        Env::new(true, scale as f32),
    );
    rt.transparent = true;
    rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 200 * scale, 100 * scale);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let full_rgba = target.read(&gpu.device);

    let expected_shaded = crop_straight_rgba(
        &full_rgba,
        200 * scale,
        (55 * scale, 25 * scale),
        (64 * scale, 48 * scale),
        false,
    );
    let sync_shaded = renderer
        .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "shaded")
        .expect("GPU shaded subtree capture must succeed");
    assert_capture_matches_crop(&sync_shaded, &expected_shaded, (64 * scale, 48 * scale), "shaded sync");

    // Verify UV gradient actually spans [0..1] (catches untranslated `element_rect`) and uniform applied.
    sync_shaded.with_rgba(|w, h, rgba| {
        let mid = pixel_at(rgba, w, w / 2, h / 2);
        assert!(mid[0].abs_diff(128) <= 6, "mid red should track uv.x ~0.5, got {mid:?}");
        assert!(mid[1].abs_diff(128) <= 6, "mid green should track uv.y ~0.5, got {mid:?}");
        assert!(mid[2].abs_diff(128) <= 4, "mid blue should track uniform 0.5, got {mid:?}");
        assert_eq!(mid[3], 255, "center inside mask_fade_x(0.25, 0.25) must be opaque");
        assert!(pixel_at(rgba, w, 0, h / 2)[3] < 16, "left edge must be masked by mask_fade_x");
        assert!(pixel_at(rgba, w, w - 1, h / 2)[3] < 16, "right edge must be masked by mask_fade_x");
    });

    // Partially clipped child keeps exact `layer_offset` relative to translated `element_rect`.
    let expected_clipped = crop_straight_rgba(
        &full_rgba,
        200 * scale,
        (130 * scale, 20 * scale),
        (40 * scale, 40 * scale),
        false,
    );
    let clipped = renderer
        .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "clipped_host")
        .expect("GPU clipped shaded subtree capture must succeed");
    assert_capture_matches_crop(&clipped, &expected_clipped, (40 * scale, 40 * scale), "clipped_host");

    // Async `SubtreeReadbackQueue` path produces identical pixels.
    let prepared = rt
        .core_mut()
        .prepare_subtree_capture_bounded("shaded", renderer.max_texture_dim())
        .expect("prepare async shaded capture");
    let mut queue = SubtreeReadbackQueue::default();
    let core = rt.core_mut();
    let immediate = queue.submit(
        &gpu,
        &mut renderer,
        &mut core.images,
        &mut core.text.atlas,
        &[(7, prepared)],
        || {},
    );
    assert!(immediate.is_empty(), "async submit must not fail immediately");
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).expect("poll readback");
    let done = queue.poll(Some(&gpu.device), false);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, 7);
    let async_shaded = done[0].1.as_ref().expect("async shaded capture result");
    assert_capture_matches_crop(async_shaded, &expected_shaded, (64 * scale, 48 * scale), "shaded async");

    // Live frame's pending shaders and masks must be restored after sync + async captures.
    let after_live = redraw_live_without_resetting_layers(&gpu, &mut renderer, &target, &mut rt);
    assert_eq!(after_live, full_rgba, "live frame pending shaders/masks must be restored");
}

#[test]
fn subtree_capture_applies_own_brightness_and_color_matrix_without_ancestor_leak() {
    use crate::color_matrix::ColorMatrix;

    fn make_card() -> El {
        el().key("card")
            .absolute(20.0, 20.0)
            .size(60.0, 40.0)
            .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
            .brightness(0.5)
            .color_matrix(ColorMatrix::grayscale(1.0))
            .child(
                el().absolute(30.0, 10.0)
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .brightness(0.8),
            )
    }

    for srgb_blend in [true, false] {
        let mut rt = Runtime::new(
            (),
            |_, _| {
                el().w_full()
                    .h_full()
                    .child(
                        el().absolute(0.0, 0.0)
                            .size(120.0, 80.0)
                            .brightness(0.4)
                            .color_matrix(ColorMatrix::invert(1.0))
                            .child(make_card()),
                    )
            },
            (120.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(srgb_blend);
        rt.frame(0.0);
        let live_before = rt.instances.clone();

        let mut rt_ref = Runtime::new(
            (),
            |_, _| el().w_full().h_full().child(make_card()),
            (120.0, 80.0),
            Env::new(true, 1.0),
        );
        rt_ref.set_srgb_blend(srgb_blend);
        rt_ref.frame(0.0);

        let prepared = rt.core_mut().prepare_subtree_capture("card").expect("filtered prepare_subtree_capture");
        let prepared_ref = rt_ref.core_mut().prepare_subtree_capture("card").expect("reference prepare_subtree_capture");
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&prepared.instances),
            bytemuck::cast_slice::<_, u8>(&prepared_ref.instances),
            "srgb_blend={srgb_blend}: ancestor brightness/color_matrix must not leak into prepared capture"
        );
        let exp_card = if srgb_blend { 0.2126 * 0.5 } else { crate::color::srgb_decode(0.2126 * 0.5) };
        let exp_badge = if srgb_blend { 0.4 } else { crate::color::srgb_decode(0.4) };
        let rects: Vec<_> = prepared.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).collect();
        assert_eq!(rects.len(), 2, "srgb_blend={srgb_blend}: expected card and badge rects");
        for ch in 0..3 {
            assert!(
                (rects[0].fill[ch] - exp_card).abs() <= 2e-3,
                "srgb_blend={srgb_blend}: card ch {ch} expected {exp_card}, got {:?}",
                rects[0].fill
            );
            assert!(
                (rects[1].fill[ch] - exp_badge).abs() <= 2e-3,
                "srgb_blend={srgb_blend}: badge ch {ch} expected {exp_badge}, got {:?}",
                rects[1].fill
            );
        }

        if srgb_blend {
            let captured = rt.capture_subtree_pixels("card").expect("filtered subtree capture");
            let expected = rt_ref.capture_subtree_pixels("card").expect("reference subtree capture");
            assert_eq!(captured.size(), (60, 40));
            assert_eq!(expected.size(), (60, 40));

            let checked = captured.with_rgba(|w, h, actual| {
                let ref_checked = expected.with_rgba(|ew, eh, exp| {
                    assert_eq!((w, h), (ew, eh));
                    assert_eq!(actual, exp, "ancestor brightness/color_matrix must not leak");
                });
                assert!(ref_checked.is_some());
                // Pure red * brightness(0.5) -> sRGB (0.5, 0, 0) -> grayscale(1.0) luma ~0.1063 (~27/255).
                let card_px = pixel_at(actual, w, 10, 20);
                assert_eq!(card_px[3], 255);
                assert!(
                    card_px[0].abs_diff(27) <= 2 && card_px[0].abs_diff(card_px[1]) <= 1 && card_px[1].abs_diff(card_px[2]) <= 1,
                    "card pixel must reflect own brightness(0.5)+grayscale(1.0), got {card_px:?}"
                );
                // Child white * inherited brightness(0.5) * own brightness(0.8) = 0.4 (~102/255).
                let badge_px = pixel_at(actual, w, 40, 20);
                assert_eq!(badge_px[3], 255);
                assert!(
                    badge_px[0].abs_diff(102) <= 2 && badge_px[0].abs_diff(badge_px[1]) <= 1 && badge_px[1].abs_diff(badge_px[2]) <= 1,
                    "child badge must inherit root brightness & color_matrix, got {badge_px:?}"
                );
            });
            assert!(checked.is_some());
        }

        // Scaled isolated subtree capture must also drop outside ancestor brightness/color_matrix.
        let scaled = rt.paint_subtree_at_scale("card", 2.0).expect("scaled subtree under filtered ancestor");
        let scaled_ref = rt_ref.paint_subtree_at_scale("card", 2.0).expect("scaled reference subtree");
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&scaled.instances),
            bytemuck::cast_slice::<_, u8>(&scaled_ref.instances),
            "srgb_blend={srgb_blend}: paint_subtree_at_scale must ignore outside ancestor filters"
        );
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&rt.instances),
            bytemuck::cast_slice::<_, u8>(&live_before),
            "srgb_blend={srgb_blend}: live instances must remain untouched"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_subtree_capture_matches_full_frame_for_brightness_and_color_matrix() {
    use crate::color_matrix::ColorMatrix;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};

    fn make_card() -> El {
        el().key("card")
            .absolute(40.0, 20.0)
            .size(60.0, 40.0)
            .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
            .brightness(0.5)
            .color_matrix(ColorMatrix::sepia(1.0))
            .child(
                el().absolute(30.0, 10.0)
                    .size(20.0, 20.0)
                    .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 })
                    .brightness(1.2),
            )
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let scale = 2u32;

    for (srgb_blend, format, label) in [
        (true, OFFSCREEN_FORMAT, "srgb_blend"),
        (false, OFFSCREEN_FORMAT_LINEAR, "linear_blend"),
    ] {
        let mut rt = Runtime::new(
            (),
            |_, _| el().size(140.0, 80.0).child(make_card()),
            (140.0, 80.0),
            Env::new(true, scale as f32),
        );
        rt.transparent = true;
        rt.set_srgb_blend(srgb_blend);
        rt.frame(0.0);

        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_srgb_blend(srgb_blend);
        let target = Offscreen::with_format(&gpu.device, 140 * scale, 80 * scale, format);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let full_rgba = target.read(&gpu.device);
        let expected = crop_straight_rgba(
            &full_rgba,
            140 * scale,
            (40 * scale, 20 * scale),
            (60 * scale, 40 * scale),
            format.is_srgb(),
        );

        let captured = renderer
            .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "card")
            .expect("GPU brightness+color_matrix subtree capture must succeed");
        assert_capture_matches_crop(&captured, &expected, (60 * scale, 40 * scale), label);

        // Sanity-check sepia + brightness(0.5) actually transformed red and green fills.
        let checked = captured.with_rgba(|w, _h, rgba| {
            let bg = pixel_at(rgba, w, 10 * scale, 20 * scale);
            assert!(
                bg[0] > bg[1] && bg[1] > bg[2] && bg[2] > 20 && bg[0] < 70 && bg[3] == 255,
                "{label}: card fill should be dimmed sepia (~[50,44,35,255]), got {bg:?}"
            );
            let child = pixel_at(rgba, w, 40 * scale, 20 * scale);
            assert!(
                child[0] > child[1] && child[1] > child[2] && child[2] > 65 && child[3] == 255,
                "{label}: child fill should inherit sepia and composed brightness, got {child:?}"
            );
        });
        assert!(checked.is_some());

        // Under a dimmed/inverted ancestor, isolated GPU capture still matches unfiltered crop.
        let mut rt_anc = Runtime::new(
            (),
            |_, _| {
                el().size(140.0, 80.0).child(
                    el().absolute(0.0, 0.0)
                        .size(140.0, 80.0)
                        .brightness(0.3)
                        .color_matrix(ColorMatrix::invert(1.0))
                        .child(make_card()),
                )
            },
            (140.0, 80.0),
            Env::new(true, scale as f32),
        );
        rt_anc.transparent = true;
        rt_anc.set_srgb_blend(srgb_blend);
        rt_anc.frame(0.0);

        let isolated = renderer
            .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt_anc, "card")
            .expect("GPU subtree capture under filtered ancestor must succeed");
        assert_capture_matches_crop(&isolated, &expected, (60 * scale, 40 * scale), &format!("{label} ancestor"));

        let after_live = redraw_live_without_resetting_layers(&gpu, &mut renderer, &target, &mut rt);
        assert_eq!(after_live, full_rgba, "{label}: live frame must remain untouched");
    }
}