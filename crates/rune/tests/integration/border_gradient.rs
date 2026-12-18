use rune::render::{Gpu, Instance, KIND_GRADIENT, KIND_RECT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
use rune::{Color, Cx, El, Env, Runtime, el};

const TOP: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BOTTOM: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const RIM: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.15 };
const DARK: Color = Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 };

/// A 60×14 capsule at (4, 4); the window is 68×22 points.
#[derive(Clone, Copy)]
enum Mode {
    Gradient,
    BorderThenGradient,
    GradientThenBorder,
    RimGradient,
    RimBorder,
    SolidBottom,
}

fn view(mode: &Mode, _: &mut Cx<Mode>) -> El {
    let capsule = el().absolute(4.0, 4.0).size(60.0, 14.0).radius(7.0);
    let capsule = match mode {
        Mode::Gradient => capsule.border_gradient(0.5, TOP, BOTTOM),
        Mode::BorderThenGradient => capsule.border(1.0, RIM).border_gradient(0.5, TOP, BOTTOM),
        Mode::GradientThenBorder => capsule.border_gradient(0.5, TOP, BOTTOM).border(1.0, RIM),
        Mode::RimGradient => capsule.fill(DARK).border_gradient(0.5, RIM, RIM),
        Mode::RimBorder => capsule.fill(DARK).border(0.5, RIM),
        Mode::SolidBottom => capsule.border(0.5, BOTTOM),
    };
    el().size(68.0, 22.0).child(capsule)
}

fn frame(mode: Mode) -> Runtime<Mode> {
    let mut rt = Runtime::new(mode, view, (68.0, 22.0), Env::new(true, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt
}

fn ring(rt: &Runtime<Mode>) -> Instance {
    *rt.instances.iter().find(|i| i.params[0] > 0.0).expect("a border instance")
}

fn pixels(gpu: &Gpu, rt: &mut Runtime<Mode>) -> Vec<u8> {
    let size = (136, 44);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT_LINEAR);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

#[test]
fn border_gradient_is_a_gradient_ring_instance() {
    let i = ring(&frame(Mode::Gradient));
    assert_eq!(i.params[1], KIND_GRADIENT);
    assert_eq!(i.params[0], 1.0, "0.5 pt at 2x");
    assert_eq!(i.rect, [8.0, 8.0, 120.0, 28.0]);
    assert_eq!(i.radii, [14.0; 4]);
    assert_eq!(i.fill, [0.0; 4]);
    assert_eq!(i.border, TOP.premul(1.0), "top colour");
    assert_eq!(i.uv, BOTTOM.premul(1.0), "bottom colour");
}

#[test]
fn border_and_border_gradient_replace_each_other() {
    let i = ring(&frame(Mode::BorderThenGradient));
    assert_eq!((i.params[1], i.params[0], i.border, i.uv), (KIND_GRADIENT, 1.0, TOP.premul(1.0), BOTTOM.premul(1.0)));
    let i = ring(&frame(Mode::GradientThenBorder));
    assert_eq!((i.params[1], i.params[0], i.border, i.uv), (KIND_RECT, 2.0, RIM.premul(1.0), [0.0; 4]));
}

#[test]
fn border_gradient_springs_from_a_solid_border() {
    let mut rt = frame(Mode::RimBorder);
    rt.update(|s, _| *s = Mode::Gradient);
    rt.frame(0.03);
    let i = ring(&rt);
    assert_eq!(i.params[1], KIND_GRADIENT);
    let (rim, bottom) = (RIM.premul(1.0), BOTTOM.premul(1.0));
    assert!(i.uv[3] > rim[3] && i.uv[3] < bottom[3] && i.uv[2] < bottom[2], "bottom mid-spring: {:?}", i.uv);
    rt.frame(5.0);
    assert_eq!(ring(&rt).uv, bottom);
}

#[test]
fn solid_border_springs_from_a_gradient_without_moving_a_settled_bottom() {
    // The new solid colour equals the old bottom stop, so only the top edge has anywhere to go.
    let mut rt = frame(Mode::Gradient);
    rt.update(|s, _| *s = Mode::SolidBottom);
    let bottom = BOTTOM.premul(1.0);
    let mut kinds = Vec::new();
    for step in 1..=120 {
        rt.frame(1.0 / 60.0);
        let i = ring(&rt);
        let edge = if i.params[1] == KIND_GRADIENT { i.uv } else { i.border };
        assert_eq!(edge, bottom, "frame {step}: the bottom edge left `bottom` ({:?})", i);
        kinds.push(i.params[1]);
    }
    assert_eq!(kinds[0], KIND_GRADIENT, "the top edge springs rather than jumping");
    rt.frame(5.0);
    let i = ring(&rt);
    assert_eq!((i.params[1], i.border, i.uv), (KIND_RECT, bottom, [0.0; 4]));
}

#[test]
fn border_gradient_pixels_run_top_to_bottom_with_border_coverage() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let px = |out: &[u8], x: usize, y: usize| -> [u8; 4] { out[(y * 136 + x) * 4..][..4].try_into().unwrap() };
    let out = pixels(&gpu, &mut frame(Mode::Gradient));
    // The 1 px ring's top row is y = 8 and its bottom row y = 35, at the capsule's centre column.
    let top = px(&out, 68, 8);
    let bottom = px(&out, 68, 35);
    assert!(top[0] > 240 && top[2] < 70 && top[3] > 250, "top edge is `top`: {top:?}");
    assert!(bottom[2] > 240 && bottom[0] < 70 && bottom[3] > 250, "bottom edge is `bottom`: {bottom:?}");
    assert_eq!(px(&out, 68, 20)[3], 0, "the ring leaves the inside clear");

    // A gradient with equal stops antialiases exactly like `border`, at 0.5 pt on 2x.
    let a = pixels(&gpu, &mut frame(Mode::RimGradient));
    let b = pixels(&gpu, &mut frame(Mode::RimBorder));
    assert!(a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()).all(|(a, b)| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1)));
    assert_ne!(px(&a, 68, 8), px(&a, 68, 20), "the rim shows over the fill");
}

#[test]
fn border_linear_gradient_renders_angled_multi_stop_ring_and_clears_invalid() {
    use rune::{
        KeyboardDismissMode, LargeContentSpec, ScrollSnapAlign, ScrollSnapStop, ScrollSnapType,
    };
    use std::cell::Cell;
    use std::f32::consts::FRAC_PI_2;
    use std::rc::Rc;

    const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

    // Angled (left-to-right) 3-stop gradient border rasterized on CPU.
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().key("ring")
                .size(80.0, 80.0)
                .border_linear_gradient(8.0, FRAC_PI_2, [(0.0, TOP), (0.5, GREEN), (1.0, BOTTOM)])
        },
        (80.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.instances.is_empty(), "border_linear_gradient must emit instances");
    #[cfg(feature = "cpu-boot")]
    {
        use rune::render::cpu_boot::{CpuPainter, Scene, Target};
        let mut buf = vec![0u8; 80 * 80 * 4];
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (80, 80), [0.0; 4]);
        CpuPainter::new(1).paint(&scene, &mut Target::new(&mut buf, 80, 80)).unwrap();
        let rgba = |x: usize, y: usize| {
            let o = (y * 80 + x) * 4;
            [buf[o + 2], buf[o + 1], buf[o], buf[o + 3]]
        };
        let left = rgba(2, 40);
        let mid = rgba(40, 2);
        let right = rgba(77, 40);
        let center = rgba(40, 40);
        assert!(left[0] > 200 && left[1] < 100 && left[3] > 240, "left={left:?}");
        assert!(mid[1] > 200 && mid[0] < 100 && mid[2] < 100 && mid[3] > 240, "mid={mid:?}");
        assert!(right[2] > 200 && right[1] < 100 && right[3] > 240, "right={right:?}");
        assert_eq!(center[3], 0, "interior must stay hollow: {center:?}");
    }

    // Invalid inputs clear the border cleanly without emitting instances.
    let mut invalid = Runtime::new(
        (),
        |_, _| {
            el().size(40.0, 40.0)
                .border_linear_gradient(4.0, FRAC_PI_2, [(0.0, TOP), (1.0, BOTTOM)])
                .border_linear_gradient(0.0, FRAC_PI_2, [(0.0, TOP), (1.0, BOTTOM)])
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    invalid.frame(0.0);
    assert!(invalid.instances.is_empty());

    // El::large_content_spec forwards static spec without cloning and clears on empty.
    let static_spec = LargeContentSpec::from_static("Home", None);
    let tab = el().large_content_spec(static_spec);
    assert_eq!(tab.large_content_ref().and_then(|s| s.title()), Some("Home"));
    assert!(tab.large_content_spec(LargeContentSpec::from_static("", None)).large_content_ref().is_none());

    // Unmounted El getters and mounted ElementInfo fields + ambient has_native_menubar().
    let probe = el()
        .key("probe")
        .size(40.0, 40.0)
        .border_gradient(2.0, TOP, BOTTOM)
        .keyboard_dismiss_mode(KeyboardDismissMode::Interactive)
        .ignores_invert_colors(true)
        .scroll_snap_type(ScrollSnapType::y_mandatory())
        .scroll_snap_align_xy(ScrollSnapAlign::Start, ScrollSnapAlign::Center)
        .scroll_snap_stop(ScrollSnapStop::Always)
        .scroll_snap_margin_sides([1.0, 2.0, 3.0, 4.0])
        .scroll_padding_sides([5.0, 6.0, 7.0, 8.0]);
    assert_eq!(probe.border_bottom_color(), Some(BOTTOM));
    assert_eq!(probe.keyboard_dismiss_mode_value(), KeyboardDismissMode::Interactive);
    assert_eq!(probe.ignores_invert_colors_value(), Some(true));
    assert_eq!(probe.scroll_snap_type_value(), ScrollSnapType::y_mandatory());
    assert_eq!(probe.scroll_snap_align_value(), [ScrollSnapAlign::Start, ScrollSnapAlign::Center]);
    assert_eq!(probe.scroll_snap_stop_value(), ScrollSnapStop::Always);
    assert_eq!(probe.scroll_snap_margin_value(), [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(probe.scroll_padding_value(), Some([5.0, 6.0, 7.0, 8.0]));

    assert!(!rune::runtime::has_native_menubar());
    let seen = Rc::new(Cell::new(false));
    let mut g_rt = Runtime::new(
        seen.clone(),
        |s: &Rc<Cell<bool>>, _: &mut Cx<Rc<Cell<bool>>>| {
            s.set(rune::runtime::has_native_menubar());
            el().key("probe")
                .size(40.0, 40.0)
                .border_gradient(2.0, TOP, BOTTOM)
                .keyboard_dismiss_mode(KeyboardDismissMode::OnDrag)
                .ignores_invert_colors(false)
                .scroll_snap_type(ScrollSnapType::y_mandatory())
                .scroll_snap_align(ScrollSnapAlign::Center)
                .scroll_snap_stop(ScrollSnapStop::Always)
                .scroll_snap_margin(4.0)
                .scroll_padding(8.0)
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    g_rt.frame(0.0);
    assert!(!seen.get());
    let info = g_rt.elements().into_iter().find(|e| e.key.as_deref() == Some("probe")).unwrap();
    assert_eq!(info.border_color, Some(TOP));
    let details = g_rt.element_details("probe").unwrap();
    assert_eq!(details.border_bottom(), Some(BOTTOM));
    assert_eq!(details.keyboard_dismiss_mode(), KeyboardDismissMode::OnDrag);
    assert_eq!(details.ignores_invert_colors(), Some(false));
    assert_eq!(details.scroll_snap_type(), ScrollSnapType::y_mandatory());
    assert_eq!(details.scroll_snap_align(), [ScrollSnapAlign::Center; 2]);
    assert_eq!(details.scroll_snap_stop(), ScrollSnapStop::Always);
    assert_eq!(details.scroll_snap_margin(), [4.0; 4]);
    assert_eq!(details.scroll_padding(), Some([8.0; 4]));

    g_rt.set_has_native_menubar(true);
    g_rt.frame(0.1);
    assert!(seen.get());
    assert!(!rune::runtime::has_native_menubar());
}
