use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
use crate::{Color, Env, Runtime, Shape, canvas, el, text};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const WHITE: Color = Color::WHITE;
const BLACK: Color = Color::BLACK;

fn cpu_scene<'a, S: 'static>(rt: &'a Runtime<S>, w: f32, h: f32, scale: f32) -> (Scene<'a>, u32, u32) {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color());
    (scene, dw, dh)
}

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (scene, dw, dh) = cpu_scene(rt, w, h, scale);
    assert_eq!(scene.needs_gpu(), None, "expected CPU-paintable scene without NeedsGpu");
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]]
}

fn has_turned_layer<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer) && i.border[1].abs() > 1e-6)
}

fn rot_pt(pivot: [f32; 2], local: [f32; 2], angle: f32) -> (u32, u32) {
    let (s, c) = angle.sin_cos();
    let x = pivot[0] + c * local[0] - s * local[1];
    let y = pivot[1] + s * local[0] + c * local[1];
    (x.round() as u32, y.round() as u32)
}

#[test]
fn turned_pill_bar_issue_4540_paints_on_cpu_without_layer() {
    // Exact geometry from anomalyco/rune#4540 scaled into a compact viewport.
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 })
                .child(
                    el().key("bar")
                        .absolute(60.0, 108.0)
                        .size(200.0, 24.0)
                        .radius(12.0)
                        .fill(WHITE)
                        .rotate(0.7),
                )
        },
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(!rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)), "turned pill must emit zero KIND_LAYER");
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 1, "pill uses one analytical KIND_SEGMENT");

    let px = cpu_render(&rt, 320.0, 240.0, 1.0);
    let bg = rgba_at(&px, 320, 4, 4);
    let pivot = [160.0, 120.0];
    let (ax, ay) = rot_pt(pivot, [80.0, 0.0], 0.7);
    let (bx, by) = rot_pt(pivot, [-80.0, 0.0], 0.7);
    assert_eq!(rgba_at(&px, 320, 160, 120), [255, 255, 255, 255], "bar centre lit");
    assert_eq!(rgba_at(&px, 320, ax, ay), [255, 255, 255, 255], "rotated +arm lit");
    assert_eq!(rgba_at(&px, 320, bx, by), [255, 255, 255, 255], "rotated -arm lit");
    assert_eq!(rgba_at(&px, 320, 240, 120), bg, "old upright arm stays background");

    let has_aa = (ax.saturating_sub(25)..=(ax + 25).min(319))
        .any(|x| { let r = rgba_at(&px, 320, x, ay)[0]; r > bg[0] && r < 255 });
    assert!(has_aa, "rotated bar edge must be anti-aliased");
}

#[test]
fn turned_chevron_bars_paint_on_cpu_across_scales() {
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut rt = Runtime::new(
            (),
            |_, _| {
                el().size(48.0, 48.0)
                    .fill(BLACK)
                    .child(el().absolute(11.0, 16.0).size(26.0, 4.0).radius(2.0).fill(WHITE).rotate(FRAC_PI_4))
                    .child(el().absolute(11.0, 28.0).size(26.0, 4.0).radius(2.0).fill(WHITE).rotate(-FRAC_PI_4))
            },
            (48.0, 48.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        assert!(!has_turned_layer(&rt), "scale {scale}: chevron bars must not open turned layers");
        assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 2);
        let px = cpu_render(&rt, 48.0, 48.0, scale);
        let lit = px.chunks_exact(4).filter(|p| p[2] > 200 && p[1] > 200 && p[0] > 200).count();
        let aa = px.chunks_exact(4).filter(|p| p[2] > 0 && p[2] < 255).count();
        assert!(lit > 0 && aa > 0, "scale {scale}: expected lit ({lit}) and AA ({aa}) pixels");
    }
}

#[test]
fn turned_uniform_non_pill_and_per_corner_and_oversized_radii_match_sd_rounded() {
    // 1. Uniform non-pill radius (r = 8 on 80x40 box) rotated 0.7 rad.
    let mut rt_uni = Runtime::new(
        (),
        |_, _| {
            el().size(140.0, 140.0)
                .fill(BLACK)
                .child(el().absolute(30.0, 50.0).size(80.0, 40.0).radius(8.0).fill(WHITE).rotate(0.7))
        },
        (140.0, 140.0),
        Env::new(true, 1.0),
    );
    rt_uni.frame(0.0);
    assert!(!rt_uni.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)));
    assert!(rt_uni.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)));
    let px_uni = cpu_render(&rt_uni, 140.0, 140.0, 1.0);
    assert_eq!(rgba_at(&px_uni, 140, 70, 70), [255, 255, 255, 255]);
    let (ox, oy) = rot_pt([70.0, 70.0], [39.0, -19.0], 0.7);
    assert_eq!(rgba_at(&px_uni, 140, ox, oy)[0], 0, "rounded corner tip stays outside");

    // 2. Per-corner radii: TL=20 (rounded), TR=0 (sharp), BR=12, BL=0.
    let mut rt_pc = Runtime::new(
        (),
        |_, _| {
            el().size(140.0, 140.0)
                .fill(BLACK)
                .child(
                    el().absolute(30.0, 50.0)
                        .size(80.0, 40.0)
                        .corners([20.0, 0.0, 12.0, 0.0])
                        .fill(WHITE)
                        .rotate(0.7),
                )
        },
        (140.0, 140.0),
        Env::new(true, 1.0),
    );
    rt_pc.frame(0.0);
    assert!(!rt_pc.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)));
    let px_pc = cpu_render(&rt_pc, 140.0, 140.0, 1.0);
    let (tlx, tly) = rot_pt([70.0, 70.0], [-37.0, -17.0], 0.7);
    let (trx, try_) = rot_pt([70.0, 70.0], [37.0, -17.0], 0.7);
    assert_eq!(rgba_at(&px_pc, 140, tlx, tly)[0], 0, "rounded TL corner excludes (-37, -17)");
    assert!(rgba_at(&px_pc, 140, trx, try_)[0] > 240, "sharp TR corner includes (+37, -17)");

    // 3. Oversized single corner clamps to min(w, h) * 0.5 = 10, matching shader `sd_rounded`.
    let mut rt_clamp = Runtime::new(
        (),
        |_, _| {
            el().size(100.0, 100.0)
                .fill(BLACK)
                .child(
                    el().absolute(30.0, 40.0)
                        .size(40.0, 20.0)
                        .corners([100.0, 0.0, 0.0, 0.0])
                        .fill(WHITE)
                        .rotate(0.7),
                )
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_clamp.frame(0.0);
    let px_clamp = cpu_render(&rt_clamp, 100.0, 100.0, 1.0);
    let (ix, iy) = rot_pt([50.0, 50.0], [-10.0, -8.0], 0.7);
    assert!(rgba_at(&px_clamp, 100, ix, iy)[0] > 240, "clamped r_tl=10 must include (-10, -8)");
}

#[test]
fn turned_bordered_boxes_keep_parity_and_isolate_faded_overlap() {
    // 1. Opaque fill + opaque border at full opacity: zero layers, pure white centre, pure red ring.
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().size(140.0, 140.0)
                .fill(BLACK)
                .child(
                    el().absolute(30.0, 50.0)
                        .size(80.0, 40.0)
                        .radius(10.0)
                        .fill(WHITE)
                        .border(6.0, RED)
                        .rotate(0.7),
                )
        },
        (140.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)));
    let px = cpu_render(&rt, 140.0, 140.0, 1.0);
    assert_eq!(rgba_at(&px, 140, 70, 70), [255, 255, 255, 255], "interior white");
    let (rx, ry) = rot_pt([70.0, 70.0], [0.0, -17.0], 0.7);
    let ring_px = rgba_at(&px, 140, rx, ry);
    assert_eq!(ring_px, [255, 0, 0, 255], "border ring pure red: {ring_px:?}");
    let (ex, ey) = rot_pt([70.0, 70.0], [0.0, -20.0], 0.7);
    let edge_px = rgba_at(&px, 140, ex, ey);
    assert!(edge_px[1] <= 2 && edge_px[2] <= 2, "no white fill bleed at outer border AA edge: {edge_px:?}");

    // 2. Border-only rotated rounded box: hollow centre, red ring, zero layers.
    let mut rt_ring = Runtime::new(
        (),
        |_, _| {
            el().size(140.0, 140.0)
                .fill(BLACK)
                .child(el().absolute(30.0, 50.0).size(80.0, 40.0).radius(10.0).border(6.0, RED).rotate(0.7))
        },
        (140.0, 140.0),
        Env::new(true, 1.0),
    );
    rt_ring.frame(0.0);
    assert!(!rt_ring.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)));
    let px_ring = cpu_render(&rt_ring, 140.0, 140.0, 1.0);
    assert_eq!(rgba_at(&px_ring, 140, 70, 70), [0, 0, 0, 255], "border-only centre stays background");
    assert_eq!(rgba_at(&px_ring, 140, rx, ry), [255, 0, 0, 255], "border-only ring is red");

    // 3. Faded box with BOTH opaque fill and opaque border isolates in an UNTURNED opacity layer
    //    so white fill does not bleed through the faded red border, and still avoids NeedsGpu.
    let mut rt_fade = Runtime::new(
        (),
        |_, _| {
            el().size(140.0, 140.0)
                .fill(BLACK)
                .child(
                    el().absolute(30.0, 50.0)
                        .size(80.0, 40.0)
                        .radius(10.0)
                        .fill(WHITE)
                        .border(6.0, RED)
                        .opacity(0.5)
                        .rotate(0.7),
                )
        },
        (140.0, 140.0),
        Env::new(true, 1.0),
    );
    rt_fade.frame(0.0);
    assert!(!has_turned_layer(&rt_fade), "faded bordered box must not open a turned layer");
    let px_fade = cpu_render(&rt_fade, 140.0, 140.0, 1.0);
    let mid = rgba_at(&px_fade, 140, 70, 70);
    assert!(mid[0] > 110 && mid[0] < 145 && mid[1] == mid[0] && mid[2] == mid[0], "faded white centre: {mid:?}");
    let faded_ring = rgba_at(&px_fade, 140, rx, ry);
    assert!(
        faded_ring[0] > 110 && faded_ring[0] < 145 && faded_ring[1] <= 2 && faded_ring[2] <= 2,
        "faded opaque red border must hide white fill underneath: {faded_ring:?}"
    );
}

#[test]
fn turned_plain_box_hit_testing_origin_scale_clips_and_paint_keep() {
    // 1. Non-multiple-of-90° hit testing (contains + pointer press).
    let mut rt = Runtime::new(
        0u32,
        |_, _| {
            el().size(240.0, 240.0).child(
                el().key("bar")
                    .absolute(40.0, 110.0)
                    .size(160.0, 20.0)
                    .radius(10.0)
                    .fill(WHITE)
                    .rotate(0.7)
                    .on_press(|hits: &mut u32| *hits += 1),
            )
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!has_turned_layer(&rt));
    let (hx, hy) = rot_pt([120.0, 120.0], [60.0, 0.0], 0.7);
    assert!(rt.contains("bar", hx as f32, hy as f32), "rotated arm hits");
    assert!(!rt.contains("bar", 180.0, 120.0), "old upright arm misses");
    rt.pointer_move(180.0, 120.0);
    rt.pointer_down(180.0, 120.0);
    rt.pointer_up(180.0, 120.0);
    rt.frame(0.0);
    assert_eq!(rt.state, 0);
    rt.pointer_move(hx as f32, hy as f32);
    rt.pointer_down(hx as f32, hy as f32);
    rt.pointer_up(hx as f32, hy as f32);
    rt.frame(0.0);
    assert_eq!(rt.state, 1);

    // 2. Non-default origin(0.0, 0.0) + scale(1.5).
    let mut rt_org = Runtime::new(
        (),
        |_, _| {
            el().size(200.0, 200.0).fill(BLACK).child(
                el().key("piv")
                    .absolute(100.0, 100.0)
                    .size(40.0, 10.0)
                    .fill(WHITE)
                    .origin(0.0, 0.0)
                    .scale(1.5)
                    .rotate(FRAC_PI_2),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_org.frame(0.0);
    assert!(!has_turned_layer(&rt_org));
    let px_org = cpu_render(&rt_org, 200.0, 200.0, 1.0);
    // Scaled to 60x15 at (100, 100), rotated +90° CW about (100, 100) -> [85..100, 100..160].
    assert_eq!(rgba_at(&px_org, 200, 92, 150), [255, 255, 255, 255], "scaled rotated bar hits (92, 150)");
    assert_eq!(rgba_at(&px_org, 200, 150, 107), [0, 0, 0, 255], "old upright arm unlit");
    assert!(rt_org.contains("piv", 92.0, 150.0));
    assert!(!rt_org.contains("piv", 150.0, 107.0));

    // 3. Parent rectangular & rounded clips both stay on CPU and clip pixels outside.
    let mut rt_clip = Runtime::new(
        (),
        |_, _| {
            el().size(120.0, 120.0).fill(BLACK).child(
                el().absolute(20.0, 20.0)
                    .size(80.0, 80.0)
                    .clip_rounded(40.0)
                    .child(el().absolute(-10.0, 32.0).size(100.0, 16.0).fill(RED).rotate(0.7)),
            )
        },
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_clip.frame(0.0);
    assert!(!has_turned_layer(&rt_clip));
    let px_clip = cpu_render(&rt_clip, 120.0, 120.0, 1.0);
    assert_eq!(rgba_at(&px_clip, 120, 60, 60), [255, 0, 0, 255], "inside circular clip paints");
    let (out_x, out_y) = rot_pt([60.0, 60.0], [44.0, 0.0], 0.7);
    assert_eq!(rgba_at(&px_clip, 120, out_x, out_y), [0, 0, 0, 255], "outside circular clip masked");

    // 4. Strict PaintKeep stability across angle transitions and sibling ticks.
    struct St { angle: f32, tick: u32 }
    let mut rt_keep = Runtime::new(
        St { angle: 0.0, tick: 0 },
        |s, _| {
            el().size(160.0, 120.0)
                .fill(BLACK)
                .child(el().key("bar").absolute(30.0, 50.0).size(80.0, 16.0).radius(8.0).fill(WHITE).rotate(s.angle))
                .child(el().key("tick").absolute(4.0, 4.0).size(8.0, 8.0).fill(if s.tick % 2 == 0 { RED } else { BLUE }))
        },
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    #[cfg(debug_assertions)]
    rt_keep.set_paint_keep_strict(true);
    rt_keep.frame(0.0);
    for (step, angle) in [0.7f32, 0.7, 1.1, 0.0, 0.0].into_iter().enumerate() {
        rt_keep.update(|s, tx| { s.angle = angle; s.tick = step as u32 + 1; tx.instant(); });
        rt_keep.frame(1.0 / 60.0);
        assert_eq!(cpu_scene(&rt_keep, 160.0, 120.0, 1.0).0.needs_gpu(), None, "step {step}");
    }
}

#[test]
fn turned_boxes_with_unsupported_features_keep_turned_layer() {
    let cases: [(&str, fn() -> crate::El); 10] = [
        ("subtree", || el().size(40.0, 20.0).fill(WHITE).rotate(0.7).child(el().size(8.0, 8.0).fill(RED))),
        ("text", || text("hi").size(40.0, 20.0).fill(WHITE).rotate(0.7)),
        ("gradient", || el().size(40.0, 20.0).gradient(RED, BLUE).rotate(0.7)),
        ("backdrop_blur", || el().size(40.0, 20.0).fill(WHITE.alpha(0.5)).backdrop_blur(6.0).rotate(0.7)),
        ("blur", || el().size(40.0, 20.0).fill(WHITE).blur(4.0).rotate(0.7)),
        ("continuous_corners", || el().size(40.0, 20.0).radius(8.0).continuous_corners().fill(WHITE).rotate(0.7)),
        ("slant", || el().size(40.0, 20.0).fill(WHITE).slant(0.3).rotate(0.7)),
        ("border_dash", || el().size(40.0, 20.0).border(2.0, RED).border_dash(4.0, 2.0).rotate(0.7)),
        ("border_sides", || el().size(40.0, 20.0).border_sides([2.0, 0.0, 2.0, 0.0], RED).rotate(0.7)),
        ("shape_and_fill", || canvas(Shape::new().rect([0.0, 0.0, 20.0, 10.0], RED)).size(40.0, 20.0).fill(BLUE).rotate(0.7)),
    ];
    for (name, build) in cases {
        let mut rt = Runtime::new(build, |f, _| el().size(100.0, 100.0).child(f()), (100.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(has_turned_layer(&rt), "{name}: must keep turned KIND_LAYER");
        let (scene, _, _) = cpu_scene(&rt, 100.0, 100.0, 1.0);
        assert_eq!(scene.needs_gpu(), Some(NeedsGpu::TurnedLayer), "{name}: expected NeedsGpu::TurnedLayer");
    }
}
