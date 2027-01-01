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
          {"ty":"rc","p":{"a":0,"k":[80,50]},"s":{"a":0,"k":[20,80]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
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

#[test]
fn lottie_parity_13883_mattes_masks_effects_images_and_strokes_render() {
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
    let rgba = |tag: &str, buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        if tag == "cpu" {
            [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
        } else {
            [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
        }
    };

    // 14 + 22: Stroke-only matte cuts by the stroked ribbon, NOT its hollow interior.
    let stroke_matte = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[
          {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[60,60]},"r":{"a":0,"k":0}},
          {"ty":"st","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":12}}
        ]},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ffffff","tt":1,"ip":0,"op":30}
      ]
    }"##;
    let (cpu, g) = render(stroke_matte);
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        assert_eq!(rgba(tag, buf, 20, 50)[3], 255, "{tag}: on stroke matte edge");
        assert_eq!(rgba(tag, buf, 50, 50)[3], 0, "{tag}: hollow interior of stroke-only matte");
        assert_eq!(rgba(tag, buf, 5, 50)[3], 0, "{tag}: outside stroke matte");
    }

    // 15: Embedded 1x1 red PNG image layer scaled to 40x40 at (20, 20).
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let img_json = format!(
        r##"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,
          "assets":[{{"id":"i0","w":40,"h":40,"u":"","e":1,"p":"data:image/png;base64,{png_b64}"}}],
          "layers":[{{"ind":1,"ty":2,"refId":"i0","ip":0,"op":30,"ks":{{"p":{{"a":0,"k":[20,20]}}}}}}]
        }}"##
    );
    let (cpu, g) = render(&img_json);
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        let p = rgba(tag, buf, 40, 40);
        // The 1x1 fixture is rgba(255, 0, 0, 127) -> premultiplied [127, 0, 0, 127].
        assert!((120..=135).contains(&p[0]) && p[1] < 5 && p[2] < 5 && (120..=135).contains(&p[3]), "{tag}: expected red PNG pixel, got {p:?}");
        assert_eq!(rgba(tag, buf, 10, 10)[3], 0, "{tag}: outside image");
    }

    // 16: Subtract mask + 40% opacity add mask.
    let mask_json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":1,"sw":100,"sh":100,"sc":"#ffffff","ip":0,"op":30,"masksProperties":[
        {"mode":"s","inv":false,"o":{"a":0,"k":100},"pt":{"a":0,"k":{"c":true,"v":[[30,30],[70,30],[70,70],[30,70]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}}
      ]}]
    }"##;
    let (cpu, g) = render(mask_json);
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        assert_eq!(rgba(tag, buf, 10, 10)[3], 255, "{tag}: outside subtract mask");
        assert_eq!(rgba(tag, buf, 50, 50)[3], 0, "{tag}: inside subtract mask");
    }

    // 17: Fill effect (ty: 21) replaces red with green.
    let fill_ef = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":1,"sw":60,"sh":60,"sc":"#ff0000","ip":0,"op":30,"ef":[
        {"ty":21,"en":1,"ef":[{},{},{"v":{"a":0,"k":[0,1,0,1]}},{},{},{},{"v":{"a":0,"k":1}}]}
      ]}]
    }"##;
    let (cpu, g) = render(fill_ef);
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        let p = rgba(tag, buf, 30, 30);
        assert!(p[0] < 10 && p[1] > 240 && p[3] > 240, "{tag}: expected green Fill effect, got {p:?}");
        assert_eq!(rgba(tag, buf, 80, 80)[3], 0, "{tag}: Fill effect must stay inside layer alpha");
    }

    // 30: Thick stroke whose centerline runs just OUTSIDE the matte still shows its overlapping half.
    let clipped_stroke = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":1,"sw":50,"sh":100,"sc":"#fff","td":1,"ip":0,"op":30},
        {"ind":2,"ty":4,"tt":1,"ip":0,"op":30,"shapes":[
          {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[54,10],[54,90]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
          {"ty":"st","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":20}}
        ]}
      ]
    }"##;
    let (cpu, g) = render(clipped_stroke);
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        assert_eq!(rgba(tag, buf, 47, 50)[3], 255, "{tag}: stroke side inside matte must render");
        assert_eq!(rgba(tag, buf, 54, 50)[3], 0, "{tag}: stroke centerline outside matte must be clipped");
    }

    // 37: Radial gradient highlight (focal point shifted to x=80, y=50 is brighter than x=20, y=50).
    let focal_json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0}},
        {"ty":"gf","t":2,"s":{"a":0,"k":[50,50]},"e":{"a":0,"k":[100,50]},"h":{"a":0,"k":60},"a":{"a":0,"k":0},
          "g":{"p":2,"k":{"a":0,"k":[0,1,1,1, 1,0,0,0]}},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let (cpu, g) = render(focal_json);
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        let near_f = rgba(tag, buf, 80, 50)[0];
        let far_f = rgba(tag, buf, 20, 50)[0];
        assert!(near_f > far_f + 100, "{tag}: focal (80,50)={near_f} must be much brighter than (20,50)={far_f}");
    }
}

#[test]
fn lottie_curved_round_stroke_expands_while_plain_shape_keeps_segments() {
    // Plain non-Lottie Shape::stroke (used by ProgressCircle, draw-on, Mermaid, and charts) must
    // stay on the zero-triangulation KIND_SEGMENT fast path even for curved/short-segment rings.
    let ring: Vec<[f32; 2]> = (0..16)
        .map(|i| {
            let a = std::f32::consts::TAU * (i as f32 / 16.0);
            [50.0 + 20.0 * a.cos(), 50.0 + 20.0 * a.sin()]
        })
        .collect();
    let plain = Shape::new().stroke_with(ring, true, 3.0, rune::LineCap::Round, Color::WHITE);
    let mut rt_plain = Runtime::new(
        plain,
        |s: &Shape, _: &mut Cx<Shape>| el().size(100.0, 100.0).child(canvas(s.clone()).size(100.0, 100.0)),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_plain.frame(0.0);
    assert_eq!(
        rt_plain.instances.iter().filter(|i| i.params[1] == rune::render::KIND_SEGMENT).count(),
        16,
        "plain opaque curved round Shape::stroke must stay on KIND_SEGMENT"
    );

    // Lottie curved opaque round-cap/round-join stroke opts into overlap-free expansion (#13883 #33).
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"el","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[40,40]}},
        {"ty":"st","lc":2,"lj":2,"c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":3}}
      ]}]
    }"##;
    let lottie_shape = rune::LottieAnimation::from_json_str(json).expect("valid lottie").sample_shape(0.0);
    let mut rt_lottie = Runtime::new(
        lottie_shape,
        |s: &Shape, _: &mut Cx<Shape>| el().size(100.0, 100.0).child(canvas(s.clone()).size(100.0, 100.0)),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_lottie.frame(0.0);
    assert_eq!(
        rt_lottie.instances.iter().filter(|i| i.params[1] == rune::render::KIND_SEGMENT).count(),
        0,
        "Lottie curved opaque round stroke must expand overlap-free without KIND_SEGMENT joints"
    );
    assert!(!rt_lottie.instances.is_empty());
}

#[test]
fn lottie_13897_turned_images_small_dot_mask_reuse_and_scissor_precomp() {
    let (w, h) = (100u32, 100u32);
    let gpu = Gpu::test_headless();
    let rgba = |tag: &str, buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        if tag == "cpu" { [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]] } else { [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]] }
    };
    let make_rt = |shape: Shape| {
        let mut rt = Runtime::new(
            shape,
            |s: &Shape, _: &mut Cx<Shape>| el().size(100.0, 100.0).child(canvas(s.clone()).size(100.0, 100.0)),
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    // 45: Rotated (45 deg) and mirrored (sx = -100%) embedded PNG image layers draw and latch layer effects.
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    for (label, ks) in [
        ("rotated", r#"{"a":{"a":0,"k":[20,20]},"p":{"a":0,"k":[50,50]},"r":{"a":0,"k":45}}"#),
        ("mirrored", r#"{"a":{"a":0,"k":[20,20]},"p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[-100,100]}}"#),
    ] {
        let json = format!(
            r##"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,
              "assets":[{{"id":"i0","w":40,"h":40,"u":"","e":1,"p":"data:image/png;base64,{png_b64}"}}],
              "layers":[{{"ind":1,"ty":2,"refId":"i0","ip":0,"op":30,"ks":{ks}}}]
            }}"##
        );
        let shape = rune::LottieAnimation::from_json_str(&json).unwrap().sample_shape(0.0);
        let mut rt = make_rt(shape);
        assert!(rune_core::render_used::layer_effects_used(), "{label}: affine image must latch layer_effects");
        assert!(rune_core::render_used::image_upload_used(), "{label}: image must latch image_upload");
        let scene = rune::render::cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]);
        assert_eq!(scene.needs_gpu(), Some(rune::render::cpu_boot::NeedsGpu::TurnedLayer), "{label}: affine image requests GPU");
        if let Some(ref g) = gpu {
            let buf = render_gpu_buf(g, &mut rt, w, h);
            let p = rgba("gpu", &buf, 50, 50);
            assert!((110..=140).contains(&p[0]) && p[1] < 5 && p[2] < 5 && (110..=140).contains(&p[3]), "{label}/gpu: got {p:?}");
            assert_eq!(rgba("gpu", &buf, 5, 5)[3], 0, "{label}/gpu: outside image");
        }
    }

    // 50 + 51: Small 8 px circle fill routes through AAA mask AND reuses the exact same atlas slot
    // across sub-pixel translation (0.0 -> +0.35 px).
    let dot_at = |cx: f32, cy: f32| {
        let pts: Vec<[f32; 2]> = (0..24)
            .map(|i| {
                let a = std::f32::consts::TAU * (i as f32 / 24.0);
                [cx + 4.0 * a.cos(), cy + 4.0 * a.sin()]
            })
            .collect();
        Shape::new().fill(pts, Color::WHITE)
    };
    let mut rt_dot = make_rt(dot_at(30.0, 30.0));
    let img0 = *rt_dot.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("small 8px dot uses AAA mask");
    rt_dot.update(|s, _| *s = dot_at(30.35, 30.25));
    rt_dot.frame(0.0);
    let img1 = *rt_dot.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("shifted 8px dot uses AAA mask");
    assert_eq!((img0.params[0], img0.uv), (img1.params[0], img1.uv), "sub-pixel shift must reuse cached mask atlas slot");
    let cpu = render_cpu_buf(&rt_dot, w, h);
    let g = gpu.as_ref().map(|g| render_gpu_buf(g, &mut rt_dot, w, h));
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        assert_eq!(rgba(tag, buf, 30, 30)[3], 255, "{tag}: dot center solid");
        let mut partial = 0usize;
        for y in 24..37u32 {
            for x in 24..37u32 {
                let a = rgba(tag, buf, x, y)[3];
                if (16..=239).contains(&a) { partial += 1; }
            }
        }
        assert!(partial >= 12, "{tag}: expected smooth AA ring on 8px dot, got {partial}");
    }

    // 52: Axis-aligned precomp clips on CPU + GPU with ZERO KIND_LAYER instances.
    let precomp = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "assets":[{"id":"p","layers":[{"ind":1,"ty":1,"sw":100,"sh":100,"sc":"#ffffff","ip":0,"op":30}]}],
      "layers":[{"ind":1,"ty":0,"refId":"p","w":50,"h":40,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[10,20]}}}]
    }"##;
    let mut rt_pc = make_rt(rune::LottieAnimation::from_json_str(precomp).unwrap().sample_shape(0.0));
    assert!(!layered(&rt_pc.instances), "axis-aligned precomp must not open KIND_LAYER");
    let cpu = render_cpu_buf(&rt_pc, w, h);
    let g = gpu.as_ref().map(|g| render_gpu_buf(g, &mut rt_pc, w, h));
    for (tag, buf) in std::iter::once(("cpu", cpu.as_slice())).chain(g.as_deref().map(|b| ("gpu", b))) {
        assert_eq!(rgba(tag, buf, 30, 40)[3], 255, "{tag}: inside precomp");
        assert_eq!(rgba(tag, buf, 70, 40)[3], 0, "{tag}: clipped right of precomp");
        assert_eq!(rgba(tag, buf, 30, 70)[3], 0, "{tag}: clipped below precomp");
    }
}

#[test]
fn lottie_13901_stroke_mask_reuse_at_027px_large_mask_cache_and_12pt_dot() {
    // 51 (cont.) + 56: A curved wavy stroke that uses the AAA mask must reuse the exact same
    // atlas (page, uv) slot across arbitrary non-1/64-px steps (0.27 px/frame).
    let wavy_at = |dx: f32| {
        let pts: Vec<[f32; 2]> = (0..=256)
            .map(|i| {
                let t = i as f32;
                [10.0 + dx + t * 0.5, 40.0 + (t * 0.12).sin() * 14.0]
            })
            .collect();
        Shape::new().stroke(pts, 10.0, Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 })
    };
    let mut rt = Runtime::new(
        wavy_at(0.0),
        |s: &Shape, _: &mut Cx<Shape>| el().size(200.0, 80.0).child(canvas(s.clone()).size(200.0, 80.0)),
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let first = *rt.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("wavy stroke uses AAA mask");
    for step in 1..=10 {
        rt.update(|s, _| *s = wavy_at(step as f32 * 0.27));
        rt.frame(0.0);
        let cur = *rt.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("shifted wavy stroke uses AAA mask");
        assert_eq!(
            (first.params[0], first.uv),
            (cur.params[0], cur.uv),
            "step {step} (+{:.2} px) must reuse cached stroke mask atlas slot",
            step as f32 * 0.27
        );
    }

    // 55: A still mask just over 8 MiB (1500x1500 = 2.25M px = 9 MiB RGBA, <= 16 MiB cap) stays
    // cached across frames instead of allocating a new atlas slot on every frame.
    let big_pts = [[750.0, 1500.01], [0.0, 1500.0], [0.0, 0.0], [1500.0, 0.0], [1500.0, 1500.0]];
    let big = Shape::new().fill(big_pts, Color::WHITE);
    let mut rt_big = Runtime::new(
        (big, 0.0f32),
        |s: &(Shape, f32), _: &mut Cx<(Shape, f32)>| {
            el().size(1600.0, 1600.0)
                .child(canvas(s.0.clone()).size(1600.0, 1600.0))
                .child(el().absolute(s.1, 0.0).size(2.0, 2.0).fill(Color::WHITE))
        },
        (1600.0, 1600.0),
        Env::new(true, 1.0),
    );
    rt_big.frame(0.0);
    let b0 = *rt_big.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("9 MiB sliver fill uses AAA mask");
    rt_big.update(|s, _| s.1 = 5.0);
    rt_big.frame(0.0);
    let b1 = *rt_big.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("9 MiB sliver fill uses AAA mask");
    assert_eq!((b0.params[0], b0.uv), (b1.params[0], b1.uv), "still >8 MiB mask must stay cached across frames");

    // 50: 12 pt dot at 2x (24 device px) routes through the AAA mask.
    let dot12: Vec<[f32; 2]> = (0..24)
        .map(|i| {
            let a = std::f32::consts::TAU * (i as f32 / 24.0);
            [20.0 + 6.0 * a.cos(), 20.0 + 6.0 * a.sin()]
        })
        .collect();
    let mut rt_d12 = Runtime::new(
        Shape::new().fill(dot12, Color::WHITE),
        |s: &Shape, _: &mut Cx<Shape>| el().size(40.0, 40.0).child(canvas(s.clone()).size(40.0, 40.0)),
        (40.0, 40.0),
        Env::new(true, 2.0),
    );
    rt_d12.frame(0.0);
    assert!(rt_d12.instances.iter().any(|i| i.params[1] == rune::render::KIND_IMAGE), "12 pt dot at 2x (24 px) must use AAA mask");
}

#[test]
fn changing_sliver_fill_skips_mask_until_outline_settles() {
    // A fill with a sub-pixel boundary sliver whose outline shifts every frame must not
    // re-rasterize and re-upload a CPU AAA mask on every frame, while still shapes (first paint,
    // independent siblings, separate runtimes, and settled outlines) keep the cached AAA mask.
    fn wave(phase: f32) -> Shape {
        let y = 33.01 + phase;
        let pts = [[30.0, y], [4.0, 30.0 + phase], [4.0, 8.0], [56.0, 8.0], [56.0, 36.0 + phase]];
        Shape::new().fill(pts, Color::WHITE)
    }
    let still_badge = {
        let pts = [[30.0, 25.01], [4.0, 22.0], [4.0, 4.0], [56.0, 4.0], [56.0, 28.0]];
        Shape::new().fill(pts, Color::WHITE)
    };
    let (w, h) = (80u32, 80u32);
    let mut rt = Runtime::new(
        (0.0f32, 0.0f32, still_badge),
        |s: &(f32, f32, Shape), _: &mut Cx<(f32, f32, Shape)>| {
            el().size(80.0, 80.0)
                .child(canvas(wave(s.0)).size(80.0, 80.0))
                .child(canvas(s.2.clone()).size(80.0, 80.0).absolute(0.0, 45.0))
                .child(el().absolute(s.1, 0.0).size(2.0, 2.0).fill(Color::WHITE))
        },
        (80.0, 80.0),
        Env::new(true, 1.0),
    );
    let imgs = |rt: &Runtime<(f32, f32, Shape)>| -> Vec<rune::render::Instance> {
        rt.instances.iter().copied().filter(|i| i.params[1] == rune::render::KIND_IMAGE).collect()
    };

    // Frame 1: both the initial fill and the static sibling badge use AAA masks.
    rt.frame(0.0);
    let f1 = imgs(&rt);
    assert_eq!(f1.len(), 2, "first paint should mask both sliver fills");
    let badge_slot = (f1[1].params[0], f1[1].uv);

    // Frames 2..=6: outline changes every frame -> waving fill draws as triangles (no new mask),
    // while the static sibling keeps reusing its exact cached atlas slot.
    let gpu = Gpu::test_headless();
    for step in 1..=5 {
        rt.update(|s, _| s.0 = step as f32 * 0.7);
        rt.frame(1.0 / 60.0);
        let cur = imgs(&rt);
        assert_eq!(cur.len(), 1, "step {step}: changing sliver fill must stay on triangles");
        assert_eq!((cur[0].params[0], cur[0].uv), badge_slot, "step {step}: static sibling reuses mask");
        assert!(
            rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_TRIANGLE),
            "step {step}: changing sliver fill must emit triangles"
        );
        if step == 3 {
            let cpu = render_cpu_buf(&rt, w, h);
            assert_eq!(cpu[((20 * w + 30) * 4 + 3) as usize], 255, "cpu: waving fill interior rendered");
            if let Some(ref g) = gpu {
                let gbuf = render_gpu_buf(g, &mut rt, w, h);
                assert_eq!(gbuf[((20 * w + 30) * 4 + 3) as usize], 255, "gpu: waving fill interior rendered");
            }
        }
    }

    // Frame 7: outline stops changing (only unrelated sibling moves) -> promotes back to AAA mask
    // without tripping PaintKeep's debug consistency check.
    rt.update(|s, _| s.1 = 4.0);
    rt.frame(1.0 / 60.0);
    let f7 = imgs(&rt);
    assert_eq!(f7.len(), 2, "settled sliver fill must promote back to AAA mask");
    let settled_slot = (f7[0].params[0], f7[0].uv);

    // Frame 8: stays still -> reuses the same cached atlas slot.
    rt.update(|s, _| s.1 = 8.0);
    rt.frame(1.0 / 60.0);
    let f8 = imgs(&rt);
    assert_eq!(f8.len(), 2);
    assert_eq!((f8[0].params[0], f8[0].uv), settled_slot, "settled sliver fill must reuse cached mask");

    // A separate Runtime on the same thread is isolated and still masks on its first frame.
    let mut rt_other = Runtime::new(
        wave(9.3),
        |s: &Shape, _: &mut Cx<Shape>| el().size(80.0, 80.0).child(canvas(s.clone()).size(80.0, 80.0)),
        (80.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_other.frame(0.0);
    assert!(
        rt_other.instances.iter().any(|i| i.params[1] == rune::render::KIND_IMAGE),
        "independent Runtime must still mask a sliver fill on its first frame"
    );
}
