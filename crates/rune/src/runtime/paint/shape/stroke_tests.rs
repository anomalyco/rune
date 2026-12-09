use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{KIND_LAYER, KIND_SEGMENT, KIND_TRIANGLE};
use crate::{Color, Env, LineCap, LineJoin, Runtime, Shape, StrokeStyle, canvas, el};

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color());
    assert_eq!(scene.needs_gpu(), None, "expanded vector stroke must be CPU-paintable");
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]]
}

fn render_shape(shape: Shape, w: f32, h: f32) -> (Runtime<(Shape, f32, f32)>, Vec<u8>) {
    let mut rt = Runtime::new(
        (shape, w, h),
        |(s, w, h), _| {
            el().w_full()
                .h_full()
                .fill(Color::BLACK)
                .child(canvas(s.clone()).size(*w, *h))
        },
        (w, h),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let px = cpu_render(&rt, w, h, 1.0);
    (rt, px)
}

#[test]
fn translucent_polyline_and_self_crossing_stroke_do_not_double_blend() {
    let half_white = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 };

    // Unstyled Op::Stroke L-corner with translucent stroke color (element opacity = 1.0).
    let corner = Shape::new().stroke([[8.0, 24.0], [24.0, 24.0], [24.0, 40.0]], 10.0, half_white);
    let (rt, px) = render_shape(corner, 48.0, 48.0);
    assert_eq!(rt.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 0);
    assert!(rt.instances.iter().any(|i| i.params[1] == KIND_TRIANGLE));
    let leg = rgba_at(&px, 48, 13, 24);
    let joint = rgba_at(&px, 48, 24, 24);
    assert!(leg[0] > 50 && leg[0] < 220, "expected translucent leg pixel, got {leg:?}");
    assert_eq!(joint, leg, "joint must match straight leg without alpha double-blending");

    // Self-crossing styled bowtie with translucent stroke color.
    let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    let bowtie = Shape::new().stroke_styled(
        [[8.0, 8.0], [40.0, 40.0], [40.0, 8.0], [8.0, 40.0]],
        false,
        8.0,
        style,
        half_white,
    );
    let (_, bpx) = render_shape(bowtie, 48.0, 48.0);
    let arm = rgba_at(&bpx, 48, 14, 14);
    let cross = rgba_at(&bpx, 48, 24, 24);
    assert!(arm[0] > 50 && arm[0] < 220, "expected translucent arm pixel, got {arm:?}");
    assert_eq!(cross, arm, "self-crossing must not double-blend");
}

#[test]
fn opaque_solid_butt_and_round_stay_on_segment_fast_path() {
    let opaque = Shape::new()
        .stroke([[4.0, 12.0], [20.0, 12.0], [20.0, 28.0]], 3.0, Color::WHITE)
        .line([4.0, 32.0], [28.0, 32.0], 2.0, LineCap::Butt, Color::WHITE);
    let (rt, _) = render_shape(opaque, 40.0, 40.0);
    assert_eq!(rt.instances.iter().filter(|i| i.params[1] == KIND_SEGMENT).count(), 3);
    assert_eq!(rt.instances.iter().filter(|i| i.params[1] == KIND_TRIANGLE).count(), 0);
}

#[test]
fn square_cap_miter_bevel_and_dashes_render_expected_pixels() {
    // Square cap extends 5 px past x = 30 to x = 35; Butt stops at x = 30.
    let sq_shape = Shape::new().line([14.0, 20.0], [30.0, 20.0], 10.0, LineCap::Square, Color::WHITE);
    let butt_shape = Shape::new().line([14.0, 20.0], [30.0, 20.0], 10.0, LineCap::Butt, Color::WHITE);
    let (_, sq_px) = render_shape(sq_shape, 48.0, 40.0);
    let (_, butt_px) = render_shape(butt_shape, 48.0, 40.0);
    assert_eq!(rgba_at(&sq_px, 48, 33, 17)[0], 255, "square cap outer corner lit");
    assert_eq!(rgba_at(&butt_px, 48, 33, 17)[0], 0, "butt cap misses past endpoint");

    // Miter vs Bevel corner at (24, 16) turning down (outer tip near (29, 11) for width = 12).
    let pts = [[8.0, 16.0], [24.0, 16.0], [24.0, 36.0]];
    let miter = Shape::new().stroke_styled(
        pts,
        false,
        12.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter),
        Color::WHITE,
    );
    let bevel = Shape::new().stroke_styled(
        pts,
        false,
        12.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel),
        Color::WHITE,
    );
    let (_, m_px) = render_shape(miter, 48.0, 48.0);
    let (_, b_px) = render_shape(bevel, 48.0, 48.0);
    assert_eq!(rgba_at(&m_px, 48, 28, 12)[0], 255, "miter corner lit");
    assert_eq!(rgba_at(&b_px, 48, 28, 12)[0], 0, "bevel cuts off outer corner");

    // Dashed stroke [8, 8] along x = 4..44 leaves a clear gap around x = 16.
    let dashed = Shape::new().stroke_styled(
        [[4.0, 12.0], [44.0, 12.0]],
        false,
        4.0,
        StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([8.0, 8.0]),
        Color::WHITE,
    );
    let (_, d_px) = render_shape(dashed, 48.0, 24.0);
    assert_eq!(rgba_at(&d_px, 48, 8, 12)[0], 255, "first dash lit");
    assert_eq!(rgba_at(&d_px, 48, 16, 12)[0], 0, "first gap empty");
    assert_eq!(rgba_at(&d_px, 48, 24, 12)[0], 255, "second dash lit");
}

#[test]
fn single_fading_styled_stroke_needs_no_layer_and_exports_svg_attrs() {
    let style = StrokeStyle::new()
        .with_cap(LineCap::Square)
        .with_join(LineJoin::Miter)
        .with_miter_limit(6.0)
        .with_dash_array([5.0, 3.0])
        .with_dash_offset(2.0);
    let shape = Shape::new().stroke_styled(
        [[4.0, 4.0], [28.0, 4.0], [28.0, 28.0]],
        false,
        4.0,
        style,
        Color::WHITE,
    );
    let mut rt = Runtime::new(
        shape,
        |s, _| el().size(40.0, 40.0).child(canvas(s.clone()).key("st").size(40.0, 40.0).opacity(0.5)),
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);
    assert!(
        !rt.instances.iter().any(|i| i.params[1] == KIND_LAYER),
        "single styled stroke is non-overlapping and needs no fade layer"
    );
    let nodes = rt.export_nodes();
    let st = nodes.iter().find(|n| n.path.ends_with("st")).expect("st node");
    assert!(st.inner.contains(r#"stroke-linecap="square""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-linejoin="miter""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-miterlimit="6""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-dasharray="5 3""#), "svg: {}", st.inner);
    assert!(st.inner.contains(r#"stroke-dashoffset="2""#), "svg: {}", st.inner);
}