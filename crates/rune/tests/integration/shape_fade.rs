//! A fading canvas whose pieces overlap takes its opacity once, through a layer: where two
//! strokes cross or a polyline turns it is no darker than one stroke alone. At rest, and for a
//! shape of one piece, it paints straight to the window as before.

use rune::render::{Gpu, Instance, KIND_LAYER, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::{Color, Cx, El, Env, Runtime, Shape, canvas, el};

const SIZE: (u32, u32) = (80, 80);

type State = (Shape, f32);

/// The shape on a 40 pt canvas at an opacity, in a window of the same size, at 2x.
fn view(s: &State, _: &mut Cx<State>) -> El {
    el().size(40.0, 40.0).child(canvas(s.0.clone()).size(40.0, 40.0).opacity(s.1))
}

fn frame(shape: Shape, opacity: f32) -> Runtime<State> {
    let mut rt = Runtime::new((shape, opacity), view, (40.0, 40.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

fn layered(instances: &[Instance]) -> bool {
    instances.iter().any(|i| i.params[1] == KIND_LAYER)
}

fn pixels(gpu: &Gpu, rt: &mut Runtime<State>) -> Vec<u8> {
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, SIZE.0, SIZE.1);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, SIZE);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn px(out: &[u8], x: usize, y: usize) -> [u8; 4] {
    out[(y * SIZE.0 as usize + x) * 4..][..4].try_into().unwrap()
}

fn cross() -> Shape {
    Shape::new().stroke(vec![[0.0, 20.0], [40.0, 20.0]], 8.0, Color::WHITE).stroke(vec![[20.0, 0.0], [20.0, 40.0]], 8.0, Color::WHITE)
}

fn corner() -> Shape {
    Shape::new().stroke(vec![[4.0, 20.0], [20.0, 20.0], [20.0, 36.0]], 8.0, Color::WHITE)
}

#[test]
fn only_a_fading_shape_of_several_pieces_paints_through_a_layer() {
    for shape in [cross(), corner()] {
        assert!(!layered(&frame(shape.clone(), 1.0).instances), "at rest it paints straight to the window");
        assert!(layered(&frame(shape.clone(), 0.5).instances), "mid-fade it takes its opacity once");
        assert!(!layered(&frame(shape, 0.0).instances), "faded out");
    }
    let line = Shape::new().line([0.0, 20.0], [40.0, 20.0], 8.0, rune::LineCap::Round, Color::WHITE);
    assert!(!layered(&frame(line, 0.5).instances), "one segment can't overlap itself");
}

#[test]
fn where_faded_pieces_meet_is_no_darker_than_one() {
    let Some(gpu) = Gpu::test_headless() else { return };
    // (40, 40) px is where the cross's strokes and the corner's segments meet; (8, 40) and
    // (16, 40) are on one stroke alone.
    for (shape, alone) in [(cross(), (8, 40)), (corner(), (16, 40))] {
        let half = pixels(&gpu, &mut frame(shape.clone(), 0.5));
        assert_eq!(px(&half, 40, 40), px(&half, alone.0, alone.1), "the joint at 50%");
        assert!((120..=136).contains(&px(&half, 40, 40)[3]), "half covered: {:?}", px(&half, 40, 40));
        let full = pixels(&gpu, &mut frame(shape, 1.0));
        assert_eq!(px(&full, 40, 40), px(&full, alone.0, alone.1), "the joint at rest");
    }
}

fn render_cpu_buf<S>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    use rune::render::cpu_boot;
    let scene = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut buf, w, h), 1).expect("cpu_boot paint");
    buf
}

fn render_gpu_buf<S>(gpu: &Gpu, rt: &mut Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, w, h);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

#[test]
fn lottie_translucent_layer_overlap_matches_single_square() {
    let json = r##"{
      "w":40,"h":40,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"ks":{"o":{"a":0,"k":40}},"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[14,20]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
        ]},
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[26,20]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
        ]}
      ]}]
    }"##;
    let anim = std::sync::Arc::new(rune::LottieAnimation::from_json_str(json).expect("valid lottie"));
    let shape = anim.sample_shape(0.0);
    let mut rt = frame(shape, 1.0);
    assert!(layered(&rt.instances), "translucent multi-shape Lottie layer must open a KIND_LAYER");

    let check = |buf: &[u8], tag: &str| {
        let alone = px(buf, 16, 40)[3]; // x=8pt (left square only)
        let overlap = px(buf, 40, 40)[3]; // x=20pt (both squares overlap)
        assert!((94..=110).contains(&alone), "{tag}: expected ~40% alpha, got {alone}");
        assert!(
            alone.abs_diff(overlap) <= 1,
            "{tag}: overlap alpha {overlap} must match single-square alpha {alone}"
        );
    };
    check(&render_cpu_buf(&rt, SIZE.0, SIZE.1), "cpu");
    if let Some(gpu) = Gpu::test_headless() {
        check(&render_gpu_buf(&gpu, &mut rt, SIZE.0, SIZE.1), "gpu");
    }
}

#[test]
fn near_collinear_sliver_edge_stays_antialiased() {
    // Sloped lower edge from (4, 30) to (56, 36) with a corner 0.01 px off its line (both sides).
    // At y = 33.01, ear-clipping emits a ~0.01 px thick boundary sliver triangle whose hard
    // interior diagonal would otherwise cut away the AA ramp; the AAA mask fallback keeps it smooth.
    let (w, h) = (60u32, 48u32);
    let gpu = Gpu::test_headless();
    for mid_y in [32.99_f32, 33.01_f32] {
        let pts = [[30.0, mid_y], [4.0, 30.0], [4.0, 8.0], [56.0, 8.0], [56.0, 36.0]];
        let area = rune::Area::new(&rune::Path::new().polygon(pts), rune::FillRule::NonZero);
        let shape = Shape::new().fill_area(&area, Color::WHITE);
        let mut rt = Runtime::new(
            shape,
            |s: &Shape, _: &mut Cx<Shape>| el().size(60.0, 48.0).child(canvas(s.clone()).size(60.0, 48.0)),
            (60.0, 48.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        if mid_y > 33.0 {
            assert!(
                rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_IMAGE),
                "expected sub-pixel AA sliver fill to route through cached AAA mask"
            );
        }
        let check = |buf: &[u8], tag: &str| {
            let mut partial = 0usize;
            for x in 8..52u32 {
                for y in 29..38u32 {
                    let a = buf[((y * w + x) * 4 + 3) as usize];
                    if (16..=239).contains(&a) {
                        partial += 1;
                    }
                }
            }
            assert!(
                partial >= 20,
                "{tag} mid_y={mid_y}: expected smooth AA pixels along sloped edge, got {partial}"
            );
        };
        check(&render_cpu_buf(&rt, w, h), "cpu");
        if let Some(ref g) = gpu {
            check(&render_gpu_buf(g, &mut rt, w, h), "gpu");
        }
    }
}

#[test]
fn lottie_concave_two_bar_and_inverted_mattes_render_without_seams() {
    let (w, h) = (100u32, 100u32);
    let gpu = Gpu::test_headless();
    let render = |json: &str| {
        let anim = rune::LottieAnimation::from_json_str(json).expect("valid lottie");
        let shape = anim.sample_shape(0.0);
        let mut rt = Runtime::new(
            shape,
            |s: &Shape, _: &mut Cx<Shape>| {
                el().size(100.0, 100.0).child(canvas(s.clone()).size(100.0, 100.0))
            },
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let cpu = render_cpu_buf(&rt, w, h);
        let g = gpu.as_ref().map(|g| render_gpu_buf(g, &mut rt, w, h));
        (cpu, g)
    };
    let a = |buf: &[u8], x: u32, y: u32| buf[((y * w + x) * 4 + 3) as usize];

    // Two-bar matte: (20, 50) and (80, 50) lie directly on each bar's triangulation diagonal.
    let two_bar = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[
          {"ty":"rc","p":{"a":0,"k":[20,50]},"s":{"a":0,"k":[20,80]},"r":{"a":0,"k":0}},
          {"ty":"rc","p":{"a":0,"k":[80,50]},"s":{"a":0,"k":[20,80]},"r":{"a":0,"k":0}}
        ]},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ffffff","tt":1,"ip":0,"op":30}
      ]
    }"##;
    let (cpu, g) = render(two_bar);
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        assert_eq!(a(buf, 20, 50), 255, "{tag}: left bar center (on diagonal) must be solid");
        assert_eq!(a(buf, 80, 50), 255, "{tag}: right bar center (on diagonal) must be solid");
        assert_eq!(a(buf, 50, 50), 0, "{tag}: gap between bars must be empty");
    }
}
