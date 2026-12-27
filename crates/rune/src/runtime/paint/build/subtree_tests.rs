//! Tests for isolated element-subtree pixel capture (`Tx::capture_subtree`,
//! `Runtime::capture_subtree_pixels`, `CpuPainter::capture_subtree`, and
//! `Renderer::capture_subtree_pixels`).

use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::{Color, Cx, El, Env, Pixels, Runtime, el};

pub(super) fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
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
    use crate::render::element_shader::abi::UniformBlock;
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
    assert_eq!(UniformBlock::from_draw(shader, [0.0, 0.0, 120.0, 60.0], true).layer_offset, [0.0, 0.0]);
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
pub(super) fn crop_straight_rgba(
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
pub(super) fn assert_capture_matches_crop(pixels: &Pixels, expected: &[u8], size: (u32, u32), label: &str) {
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
pub(super) fn redraw_live_without_resetting_layers<S: 'static>(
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
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).expect("poll readback");
    let done = queue.poll(Some(&gpu.device), false);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, 7);
    let async_shaded = done[0].1.as_ref().expect("async shaded capture result");
    assert_capture_matches_crop(async_shaded, &expected_shaded, (64 * scale, 48 * scale), "shaded async");

    // Live frame's pending shaders and masks must be restored after sync + async captures.
    let after_live = redraw_live_without_resetting_layers(&gpu, &mut renderer, &target, &mut rt);
    assert_eq!(after_live, full_rgba, "live frame pending shaders/masks must be restored");
}
#[cfg(feature = "native-surface")]
fn blue_test_surface() -> crate::native_surface::NativeSurface {
    use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface};
    let surface = NativeSurface::new();
    let planes = [[255u8, 0, 0, 255].repeat(16 * 16), vec![]];
    surface
        .push_bytes(
            ByteFrame { width: 16, height: 16, format: Format::Bgra, color: ColorInfo::default(), planes },
            1,
        )
        .expect("push BGRA test frame");
    surface
}

#[cfg(feature = "native-surface")]
fn surface_capture_view(
    state: &(crate::native_surface::NativeSurface, bool),
    _: &mut Cx<(crate::native_surface::NativeSurface, bool)>,
) -> El {
    let (film, card_first) = state;
    let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    let green = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
    let card = crate::col().key("card").size(64.0, 64.0).child(
        el().size(64.0, 64.0)
            .native_surface(film, crate::SurfaceFit::Fill)
            .child(el().size(8.0, 8.0).fill(red)),
    );
    let row = crate::col()
        .key("row")
        .size(64.0, 32.0)
        .children((0..4).map(|_| el().size(64.0, 8.0).fill(green)));
    let root = crate::col().size(64.0, 96.0).fill(Color::BLACK);
    if *card_first { root.child(card).child(row) } else { root.child(row).child(card) }
}

#[cfg(feature = "native-surface")]
#[test]
fn prepare_subtree_capture_carries_and_translates_native_surfaces() {
    let mut rt = Runtime::new(
        (blue_test_surface(), false),
        surface_capture_view,
        (64.0, 96.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().surfaces.len(), 1);
    let live_rect = rt.core().surfaces[0].rect;
    assert_eq!(live_rect, [0.0, 32.0, 64.0, 64.0]);

    let card = rt.core_mut().prepare_subtree_capture("card").expect("prepare card");
    assert!(card.has_surfaces);
    assert_eq!(card.surfaces.len(), 1);
    assert_eq!(card.surfaces[0].rect, [0.0, 0.0, 64.0, 64.0]);
    assert!(card.surfaces[0].before_instance as usize <= card.instances.len());

    let row = rt.core_mut().prepare_subtree_capture("row").expect("prepare row");
    assert!(!row.has_surfaces);
    assert!(row.surfaces.is_empty());

    let scaled = rt
        .core_mut()
        .prepare_subtree_capture_with("card", crate::SubtreeCaptureOptions::new().scale(2.0))
        .expect("prepare scaled card");
    assert!(scaled.has_surfaces);
    assert_eq!(scaled.surfaces.len(), 1);
    assert_eq!(scaled.surfaces[0].rect, [0.0, 0.0, 128.0, 128.0]);

    assert_eq!(rt.core().surfaces.len(), 1, "live surfaces preserved");
    assert_eq!(rt.core().surfaces[0].rect, live_rect, "live surface rect untouched");
}

#[cfg(all(feature = "native-surface", not(target_arch = "wasm32")))]
#[test]
fn gpu_subtree_capture_includes_own_surface_and_excludes_window_surface() {
    use crate::render::subtree_readback::SubtreeReadbackQueue;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let assert_near = |actual: [u8; 4], expected: [u8; 4], label: &str| {
        assert!(
            actual.iter().zip(expected).all(|(&a, e)| a.abs_diff(e) <= 1),
            "{label}: got {actual:?}, expected {expected:?}"
        );
    };
    let check_card = |pixels: &Pixels, label: &str| {
        let (w, _, rgba) = pixels.to_rgba().expect("card rgba");
        assert_near(pixel_at(&rgba, w, 40, 40), [0, 0, 255, 255], &format!("{label} surface"));
        assert_near(pixel_at(&rgba, w, 4, 4), [255, 0, 0, 255], &format!("{label} overlay"));
    };
    let check_row = |pixels: &Pixels, label: &str| {
        let (w, _, rgba) = pixels.to_rgba().expect("row rgba");
        for y in [4, 12, 20, 28] {
            assert_near(pixel_at(&rgba, w, 40, y), [0, 255, 0, 255], &format!("{label} y={y}"));
        }
    };

    let mut rt = Runtime::new(
        (blue_test_surface(), true),
        surface_capture_view,
        (64.0, 96.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // Fresh renderer before any window draw registers surface hooks and draws in painter order.
    let card = renderer
        .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "card")
        .expect("capture card");
    check_card(&card, "fresh card");

    // After drawing the full window, capturing a surface-free sibling must not leak the surface.
    let target = Offscreen::new(&gpu.device, 64, 96);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let before_window = target.read(&gpu.device);

    let row = renderer
        .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "row")
        .expect("capture row");
    check_row(&row, "sync row");

    // Async live-window readback queue behaves identically for both captures.
    let max_dim = renderer.max_texture_dim();
    let prep_row = rt.core_mut().prepare_subtree_capture_bounded("row", max_dim).unwrap();
    let prep_card = rt.core_mut().prepare_subtree_capture_bounded("card", max_dim).unwrap();
    let mut queue = SubtreeReadbackQueue::default();
    let core = rt.core_mut();
    let immediate = queue.submit(
        &gpu,
        &mut renderer,
        &mut core.images,
        &mut core.text.atlas,
        &[(1, prep_row), (2, prep_card)],
        || {},
    );
    assert!(immediate.is_empty());
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let done = queue.poll(Some(&gpu.device), false);
    assert_eq!(done.len(), 2);
    for (id, res) in &done {
        let pixels = res.as_ref().expect("async capture result");
        if *id == 1 { check_row(pixels, "async row"); } else { check_card(pixels, "async card"); }
    }

    // Subsequent window frame renders identically.
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(target.read(&gpu.device), before_window, "window redraw unchanged after captures");

    // A surface-bearing subtree at a non-zero offset is translated to the capture origin.
    rt.update(|s, tx| {
        s.1 = false;
        tx.instant();
    });
    rt.frame(0.0);
    let offset_card = renderer
        .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "card")
        .expect("capture offset card");
    check_card(&offset_card, "offset card");
}

#[cfg(all(feature = "native-surface", not(target_arch = "wasm32")))]
#[test]
fn gpu_subtree_capture_waits_for_in_flight_surface_pipeline_build() {
    use crate::native_surface::SurfaceDraw;
    use crate::render::subtree_readback::SubtreeReadbackQueue;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let check_card = |pixels: &Pixels, label: &str| {
        let (w, _, rgba) = pixels.to_rgba().expect("card rgba");
        for (x, y, want) in [(40, 40, [0, 0, 255, 255]), (4, 4, [255, 0, 0, 255])] {
            let got = pixel_at(&rgba, w, x, y);
            assert!(got.iter().zip(want).all(|(&a, e)| a.abs_diff(e) <= 1), "{label} ({x},{y}): {got:?} != {want:?}");
        }
    };

    let mut rt = Runtime::new((blue_test_surface(), true), surface_capture_view, (64.0, 96.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let draw = SurfaceDraw::new(blue_test_surface(), [0.0, 0.0, 64.0, 64.0]);

    // Synchronous capture immediately after starting the window's background surface build.
    let mut sync_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (tx, rx) = std::sync::mpsc::channel();
    sync_renderer.build_surfaces(&gpu.device, std::slice::from_ref(&draw), move || { let _ = tx.send(()); });
    let card = sync_renderer.capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "card").expect("sync card");
    check_card(&card, "sync");
    assert!(sync_renderer.surfaces.is_some() && sync_renderer.surfaces_building.is_none());
    rx.recv_timeout(std::time::Duration::from_secs(10)).expect("background build wake");
    let target = Offscreen::new(&gpu.device, 64, 96);
    sync_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let win_px = pixel_at(&target.read(&gpu.device), 64, 40, 40);
    assert!(win_px.iter().zip([0, 0, 255, 255]).all(|(&a, e)| a.abs_diff(e) <= 1), "window: {win_px:?}");

    // Async readback queue capture immediately after starting a fresh background surface build.
    let mut async_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (tx2, rx2) = std::sync::mpsc::channel();
    async_renderer.build_surfaces(&gpu.device, std::slice::from_ref(&draw), move || { let _ = tx2.send(()); });
    let prep = rt.core_mut().prepare_subtree_capture_bounded("card", async_renderer.max_texture_dim()).unwrap();
    let mut queue = SubtreeReadbackQueue::default();
    let core = rt.core_mut();
    assert!(queue.submit(&gpu, &mut async_renderer, &mut core.images, &mut core.text.atlas, &[(1, prep)], || {}).is_empty());
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let done = queue.poll(Some(&gpu.device), false);
    assert_eq!(done.len(), 1);
    check_card(done[0].1.as_ref().expect("async card"), "async");
    rx2.recv_timeout(std::time::Duration::from_secs(10)).expect("async background build wake");
}
