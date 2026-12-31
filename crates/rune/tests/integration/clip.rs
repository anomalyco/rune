use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el, text};

fn pixels<S: 'static>(gpu: &Gpu, rt: &mut Runtime<S>, size: (u32, u32)) -> Vec<u8> {
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    renderer.set_spatial_nodes(rt.spatial_nodes());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn alpha(px: &[u8], width: u32, x: u32, y: u32) -> u8 {
    px[((y * width + x) * 4 + 3) as usize]
}

#[derive(Default)]
struct S {
    pressed: bool,
    stick: bool,
    soft: bool,
}

/// A 100×100 viewport at y 40 whose 140 pt of content overflows it by 40 pt.
fn view(s: &S, _: &mut Cx<S>) -> El {
    let mut scroll = col().key("scroll").size(100.0, 100.0).scroll(ScrollSpec { stick_bottom: s.stick })
        .child(el().size(100.0, 60.0).fill(Color::WHITE))
        .child(el().key("under").size(100.0, 80.0).fill(Color::WHITE).on_press(|s: &mut S| s.pressed = true));
    if s.soft {
        scroll = scroll.clip_fade(0.0, 0.0, 0.0, 16.0);
    }
    col().size(100.0, 200.0).child(el().h(40.0)).child(scroll)
}

#[test]
fn overflowing_scroll_content_stays_inside_the_box_as_it_scrolls() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (100, 200);
    let mut rt = Runtime::new(S::default(), view, (100.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let px = pixels(&gpu, &mut rt, size);
    assert_eq!(alpha(&px, 100, 50, 130), 255, "inside the box");
    assert_eq!(alpha(&px, 100, 50, 160), 0, "overflow below the box isn't drawn");
    assert!(rt.instances.iter().all(|i| i.fade[3] == 0), "clip-radius lane stays reserved");

    // Scrolled to the end, the content moves under a clip that stays put.
    rt.wheel(50.0, 90.0, -40.0);
    rt.frame(1.0 / 120.0);
    let px = pixels(&gpu, &mut rt, size);
    assert_eq!(alpha(&px, 100, 50, 45), 255, "top of the box");
    assert_eq!(alpha(&px, 100, 50, 135), 255, "bottom of the box");
    assert_eq!(alpha(&px, 100, 50, 20), 0, "content scrolled above the box isn't drawn");

    // Opened at the bottom, the top of the content is clipped too.
    let mut rt = Runtime::new(S { stick: true, ..S::default() }, view, (100.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let px = pixels(&gpu, &mut rt, size);
    assert_eq!(alpha(&px, 100, 50, 45), 255);
    assert_eq!(alpha(&px, 100, 50, 20), 0, "stick_bottom content above the box isn't drawn");
}

#[test]
fn a_press_outside_the_box_misses_clipped_content() {
    let mut rt = Runtime::new(S::default(), view, (100.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(50.0, 160.0);
    rt.pointer_up(50.0, 160.0);
    rt.frame(1.0 / 120.0);
    assert!(!rt.state.pressed, "the overflowing part of the child isn't hit");
    rt.pointer_down(50.0, 130.0);
    rt.pointer_up(50.0, 130.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.state.pressed, "the visible part still is");
}

#[test]
fn an_explicit_soft_clip_still_wins() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(S { soft: true, ..S::default() }, view, (100.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let px = pixels(&gpu, &mut rt, (100, 200));
    let edge = alpha(&px, 100, 50, 136);
    assert!(edge > 0 && edge < 128, "16 pt fade at the bottom edge: {edge}");
    assert_eq!(alpha(&px, 100, 50, 160), 0);
    assert!(rt.instances.iter().all(|i| i.fade[3] == 0));
}

#[test]
fn packed_fades_survive_group_layer_projection_without_double_application() {
    fn layered(state: &(f32, bool), _: &mut Cx<(f32, bool)>) -> El {
        let mut group = col().size(80.0, 64.0).opacity(state.0)
            .child(el().size(80.0, 32.0).fill(Color::WHITE))
            .child(el().size(80.0, 32.0).fill(Color::WHITE));
        if state.1 { group = group.clip_rounded(16.0); }
        el().size(128.0, 128.0).child(col().absolute(16.0, 16.0).size(80.0, 80.0)
            .clip_fade(0.0, 16.0, 0.0, 0.0)
            // Intersect before isolation: the composite must decode a nonzero origin offset.
            .child(col().absolute(0.0, 8.0).size(80.0, 64.0).clip_soft(0.0).child(group)))
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    for (scale, rounded) in [(1.0, false), (2.0, false), (1.0, true), (2.0, true)] {
        let size = ((128.0 * scale) as u32, (128.0 * scale) as u32);
        let env = Env::new(true, scale);
        let mut plain = Runtime::new((1.0, rounded), layered, (128.0, 128.0), env);
        let mut isolated = Runtime::new((0.5, rounded), layered, (128.0, 128.0), env);
        plain.frame(0.0); isolated.frame(0.0);
        assert!(isolated.instances.iter().any(|i| i.params[1] == rune::render::KIND_LAYER));
        assert!(isolated.instances.iter().any(|i| i.fade[2] != 0), "exercise inherited origin offsets");
        assert_eq!(isolated.instances.iter().any(|i| i.fade[3] != 0), rounded);
        let a = pixels(&gpu, &mut plain, size);
        let b = pixels(&gpu, &mut isolated, size);
        assert!(a.as_chunks::<4>().0.iter().any(|p| p[3] > 0 && p[3] < 255));
        for (direct, group) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
            let expected = (f32::from(direct[3]) * 0.5).round() as u8;
            assert!(group[3].abs_diff(expected) <= 1, "layer changed fade coverage: {direct:?} / {group:?}");
        }
    }
}

#[test]
fn narrower_nested_edge_and_streaming_mask_survive_outer_fades() {
    use rune::render::unpack_fade;
    let Some(gpu) = Gpu::test_headless() else { return };
    for scale in [1.0, 2.0] {
        fn nested(outer: &bool, _: &mut Cx<bool>) -> El {
            col().size(80.0, 200.0).clip_fade(0.0, if *outer { 24.0 } else { 0.0 }, 0.0, 0.0)
                .child(el().h(40.0))
                .child(col().size(80.0, 80.0).clip_fade(0.0, 8.0, 0.0, 0.0)
                    .child(el().size(80.0, 80.0).fill(Color::WHITE)))
        }
        let size = ((80.0 * scale) as u32, (200.0 * scale) as u32);
        let env = Env::new(true, scale);
        let mut plain = Runtime::new(false, nested, (80.0, 200.0), env);
        let mut outer = Runtime::new(true, nested, (80.0, 200.0), env);
        plain.frame(0.0); outer.frame(0.0);
        let a = pixels(&gpu, &mut plain, size);
        let b = pixels(&gpu, &mut outer, size);
        assert_eq!(a, b, "8px inner edge remains inside the finished 24px ancestor ramp");
        assert!(b[(((40.0 * scale) as u32 * size.0 + 20) * 4 + 3) as usize] < 30);

        fn streaming(s: &(bool, f32), _: &mut Cx<(bool, f32)>) -> El {
            col().size(80.0, 200.0).clip_fade(0.0, 0.0, 0.0, if s.0 { 24.0 } else { 0.0 })
                .child(col().w_full().growth(rune::el::GrowthSpec { edge: rune::growth::edge::FAST_FEATHER, ..Default::default() })
                    .child(col().key("row").w_full().streaming(true)
                        .child(el().size(80.0, s.1).fill(Color::WHITE))))
        }
        let render = |faded| {
            let mut rt = Runtime::new((faded, 20.0), streaming, (80.0, 200.0), env);
            rt.frame(0.0);
            rt.update(|s, _| s.1 = 80.0);
            rt.frame(1.0 / 60.0);
            let instance = rt.instances.iter().find(|i| i.fill[3] == 1.0).unwrap();
            let (width, offset) = unpack_fade(instance.fade);
            assert!(width[3] > 0.0 && width[3] < 24.0 * scale);
            assert_eq!(offset[3], 0.0, "row_mask belongs to the growing row's bottom");
            pixels(&gpu, &mut rt, size)
        };
        assert_eq!(render(false), render(true), "streaming row mask survives a transcript's larger bottom fade");
    }
}

fn faded_rows(faded: &bool, _: &mut Cx<bool>) -> El {
    let row = || col().size(120.0, 20.0).clip_fade(0.0, 0.0, 8.0, 0.0)
        .child(text("MMMMMMMMMMMMMM").color(Color::WHITE));
    col().size(120.0, 100.0).clip_fade(0.0, if *faded { 16.0 } else { 0.0 }, 0.0, if *faded { 16.0 } else { 0.0 })
        .child(row()).child(el().h(20.0)).child(row()).child(el().h(20.0)).child(row())
}

#[test]
fn nested_row_text_keeps_full_alpha_in_the_middle_of_a_faded_list() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for scale in [1.0, 2.0] {
        let (w, h) = ((120.0 * scale) as u32, (100.0 * scale) as u32);
        let target = Offscreen::new(&gpu.device, w, h);
        let mut render = |faded, old_bug| {
            let mut rt = Runtime::new(faded, faded_rows, (120.0, 100.0), Env::new(true, scale));
            rt.frame(0.0);
            if old_bug {
                for instance in &mut rt.instances { instance.fade[2] = 0; }
            }
            renderer.set_spatial_nodes(rt.spatial_nodes());
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut encoder, &target.view, [0.0; 4]);
            target.copy(&mut encoder);
            renderer.submit(&gpu.queue, encoder);
            target.read(&gpu.device)
        };
        let plain = render(false, false);
        let faded = render(true, false);
        let broken = render(true, true);
        let middle = ((40.0 * scale) as usize * w as usize * 4)..((60.0 * scale) as usize * w as usize * 4);
        assert_eq!(plain[middle.clone()], faded[middle.clone()], "the row's own right fade must not restart top/bottom fades");
        let alpha = |pixels: &[u8]| pixels.as_chunks::<4>().0.iter().map(|p| u64::from(p[3])).sum::<u64>();
        assert!(alpha(&faded[middle.clone()]) > 0);
        assert!(alpha(&broken[middle.clone()]) < alpha(&faded[middle]) / 2, "fixture must catch the old washout");
        let top = 0..(20.0 * scale) as usize * w as usize * 4;
        assert!(alpha(&faded[top.clone()]) < alpha(&plain[top]), "the ancestor fade still acts at the list edge");
    }
}

#[test]
fn a_linear_fade_falls_in_proportion_to_distance_from_the_edge() {
    fn faded(linear: &bool, _: &mut Cx<bool>) -> El {
        let content = el().size(100.0, 100.0).fill(Color::WHITE);
        let clip = col().size(100.0, 100.0);
        if *linear { clip.clip_fade_linear(0.0, 0.0, 0.0, 40.0) } else { clip.clip_fade(0.0, 0.0, 0.0, 40.0) }.child(content)
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut linear = Runtime::new(true, faded, (100.0, 100.0), Env::new(true, 1.0));
    let mut smooth = Runtime::new(false, faded, (100.0, 100.0), Env::new(true, 1.0));
    linear.frame(0.0); smooth.frame(0.0);
    let bottom = |rt: &Runtime<bool>| rt.instances.iter().map(|i| rune::render::unpack_fade(i.fade).0[3]).find(|&w| w != 0.0);
    assert_eq!((bottom(&linear), bottom(&smooth)), (Some(-40.0), Some(40.0)), "a linear width packs negative");
    let (lin, eased) = (pixels(&gpu, &mut linear, (100, 100)), pixels(&gpu, &mut smooth, (100, 100)));
    // Row `y` has its centre 99.5 - y in from the bottom edge.
    for (y, x) in [(89, 0.2625), (79, 0.5125), (69, 0.7625)] {
        let a = alpha(&lin, 100, 50, y);
        assert!((f32::from(a) - x * 255.0).abs() <= 2.0, "row {y}: {a}, want {}", x * 255.0);
    }
    assert!(alpha(&eased, 100, 50, 89) < alpha(&lin, 100, 50, 89) - 20, "smoothstep stays lower near the edge");
    assert_eq!(alpha(&lin, 100, 50, 50), 255, "whole above the ramp");
}

#[test]
fn scaled_world_hits_sibling_overlap_unless_unscaled_parent_viewport_clips() {
    #[derive(Clone, Copy)]
    enum ClipAt { None, ScaledWorld, ParentViewport }
    #[derive(Clone, Copy)]
    enum ScaleVia { Live, Static }
    struct State {
        clip: ClipAt,
        via: ScaleVia,
        zoom: rune::Live<f32>,
        hit: Option<&'static str>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let panel = el().key("panel").size(100.0, 200.0)
            .on_press(|s: &mut State| s.hit = Some("panel"));
        let item = el().key("item").size(200.0, 200.0)
            .on_press(|s: &mut State| s.hit = Some("world"));
        let mut world = el().key("world").size(200.0, 200.0).child(item);
        world = match s.via {
            ScaleVia::Live => world.live_scale(&s.zoom),
            ScaleVia::Static => world.scale(2.0),
        };
        if matches!(s.clip, ClipAt::ScaledWorld) {
            world = world.clip_soft(0.0);
        }
        let mut viewport = el().key("viewport").size(200.0, 200.0).child(world);
        if matches!(s.clip, ClipAt::ParentViewport) {
            viewport = viewport.clip_soft(0.0);
        }
        rune::row().size(400.0, 200.0).child(panel).child(viewport)
    }
    let click = |clip, via, x, y| {
        let mut rt = Runtime::new(
            State { clip, via, zoom: rune::Live::new(2.0), hit: None },
            view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 120.0);
        rt.state.hit
    };
    for via in [ScaleVia::Live, ScaleVia::Static] {
        // At 2x scale about its centre (200, 100), the 200x200 world spans x = [0, 400],
        // covering the earlier left sibling panel at x = [0, 100].
        assert_eq!(click(ClipAt::None, via, 50.0, 100.0), Some("world"),
            "unclipped scaled world intercepts presses over an earlier sibling");
        assert_eq!(click(ClipAt::ScaledWorld, via, 50.0, 100.0), Some("world"),
            "a clip on the scaled world itself scales with its drawn rect and still covers the sibling");
        assert_eq!(click(ClipAt::ParentViewport, via, 50.0, 100.0), Some("panel"),
            "an unscaled .clip_soft(0.0) parent viewport keeps presses on the earlier sibling");
        assert_eq!(click(ClipAt::ParentViewport, via, 150.0, 100.0), Some("world"),
            "presses inside the clipped parent viewport still reach the scaled world");
    }
}

#[test]
fn inner_digit_wheel_fade_does_not_clobber_growing_row_feather() {
    use rune::render::{KIND_GLYPH, KIND_LAYER, KIND_LAYER_END, unpack_fade};
    let Some(gpu) = Gpu::test_headless() else { return };
    #[derive(Clone, Copy)]
    struct S {
        mounted: bool,
        wheel_fade: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let font = rune::TextStyle::new(14.0, 500.0);
        let mut digit = el().key("wheel").h(20.0).child(text("1").key("digit").font(font).color(Color::WHITE));
        if s.wheel_fade {
            digit = digit.clip_fade_linear(0.0, 1.5, 0.0, 1.5);
        }
        let cmd = rune::row()
            .key("cmd")
            .w_full()
            .h(30.0)
            .pt(5.0)
            .gap(4.0)
            .fold_glide(rune::Spring::new(0.26, 0.0))
            .fold_feather(10.0)
            .child(text("Ran").font(font).color(Color::WHITE))
            .child(digit)
            .child(text("command").font(font).color(Color::WHITE));
        let stack = col()
            .key("rows")
            .w_full()
            .growth(rune::el::GrowthSpec::default())
            .virtualize(30.0)
            .child(el().key("head").w_full().h(200.0))
            .children(s.mounted.then_some(cmd))
            .child(el().key("status").w_full().h(24.0));
        col().size(200.0, 160.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
    }
    for scale in [1.0, 2.0] {
        let size = ((200.0 * scale) as u32, (160.0 * scale) as u32);
        let env = Env::new(true, scale);
        let mut wheeled = Runtime::new(S { mounted: false, wheel_fade: true }, view, (200.0, 160.0), env);
        let mut plain = Runtime::new(S { mounted: false, wheel_fade: false }, view, (200.0, 160.0), env);
        wheeled.frame(0.0);
        plain.frame(0.0);
        for rt in [&mut wheeled, &mut plain] {
            rt.update(|s, tx| {
                s.mounted = true;
                tx.grow_visible_tail("rows");
            });
        }
        let mut checked_overlap = false;
        for _ in 0..24 {
            wheeled.frame(1.0 / 120.0);
            plain.frame(1.0 / 120.0);
            let cmd_id = wheeled.elements().into_iter().find(|e| e.key.as_deref() == Some("cmd")).map(|e| e.rect[3]).unwrap_or(0.0);
            // Once the row's bottom passes the 25 pt wheel bottom (5 pt top pad + 20 pt wheel)
            // while its 10 pt growth feather still covers the digit (`25.0 < h < 27.0`),
            // the 1.5 pt wheel fade must not overwrite the row's smoothstep growth feather.
            if (25.1..27.0).contains(&cmd_id) {
                checked_overlap = true;
                let mut layer_bottoms = Vec::new();
                for inst in &wheeled.instances {
                    if inst.params[1] == KIND_LAYER {
                        layer_bottoms.push(unpack_fade(inst.fade).0[3]);
                    } else if inst.params[1] == KIND_LAYER_END {
                        layer_bottoms.pop();
                    } else if inst.params[1] == KIND_GLYPH {
                        let own_b = unpack_fade(inst.fade).0[3];
                        let outer_smooth = layer_bottoms.iter().copied().fold(own_b, f32::max);
                        assert!(
                            outer_smooth > 3.0 * scale,
                            "scale {scale} h {cmd_id}: glyph bottom fade must keep outer smoothstep growth feather, got own={own_b} layers={layer_bottoms:?}"
                        );
                    }
                }
                let a = pixels(&gpu, &mut wheeled, size);
                let b = pixels(&gpu, &mut plain, size);
                let diff = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y) as u32).max().unwrap_or(0);
                assert!(diff <= 2, "scale {scale} h {cmd_id}: inner 1.5 pt wheel fade popped digit alpha (max channel diff {diff})");
            }
        }
        assert!(checked_overlap, "scale {scale}: row growth should cross the inner wheel bottom while feathered");
        for _ in 0..60 {
            wheeled.frame(1.0 / 120.0);
        }
        // At rest (`row_mask` off), the digit's own 1.5 pt linear wheel fade takes over cleanly.
        let settled_linear = wheeled
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_GLYPH)
            .map(|i| unpack_fade(i.fade).0[3])
            .any(|w| (w + 1.5 * scale).abs() < 0.25);
        assert!(settled_linear, "scale {scale}: settled digit keeps its own -1.5 pt linear wheel fade");
    }
}

#[test]
fn empty_raised_elements_under_rounded_clip_fold_without_opening_layers() {
    use rune::render::{KIND_LAYER, KIND_LAYER_END, cpu_boot};
    use rune::row;

    fn view(&(handles, draw_raised): &(u32, bool), _: &mut Cx<(u32, bool)>) -> El {
        let columns = (0..7).map(move |i| {
            let handle = el().absolute(0.0, 0.0).w(8.0).h(28.0).raise();
            row().w(24.0).h(28.0).children((i < handles).then_some(handle))
        });
        let painted_raised = draw_raised.then(|| {
            el().absolute(0.0, 0.0).size(20.0, 20.0).fill(Color::srgb(0x4080ff)).raise()
        });
        col().size(200.0, 120.0).padding(10.0).fill(Color::BLACK).child(
            col()
                .w_full()
                .h_full()
                .clip_rounded(16.0)
                .fill(Color::srgb(0x202020))
                .child(row().w_full().h(28.0).children(columns))
                .children(painted_raised)
                .child(el().size(60.0, 20.0).fill(Color::WHITE)),
        )
    }

    let size = (200u32, 120u32);
    let paint_cpu = |rt: &Runtime<(u32, bool)>| -> Vec<u8> {
        let scene = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, [0.0; 4]);
        let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
        cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut out, size.0, size.1), 1)
            .expect("cpu_boot paints");
        out
    };

    let mut rt_none = Runtime::new((0, false), view, (200.0, 120.0), Env::new(true, 1.0));
    rt_none.frame(0.0);
    let mut rt_seven = Runtime::new((7, false), view, (200.0, 120.0), Env::new(true, 1.0));
    rt_seven.frame(0.0);

    for (label, rt) in [("0 handles", &rt_none), ("7 empty handles", &rt_seven)] {
        let layers = rt
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_LAYER || i.params[1] == KIND_LAYER_END)
            .count();
        assert_eq!(layers, 0, "{label}: empty raised scopes under clip_rounded should fold");
    }
    assert_eq!(
        paint_cpu(&rt_none),
        paint_cpu(&rt_seven),
        "empty raised elements must not change rendered pixels"
    );

    // A raised element that actually draws under clip_rounded still keeps its rounded-clip layer.
    let mut rt_drawn = Runtime::new((7, true), view, (200.0, 120.0), Env::new(true, 1.0));
    rt_drawn.frame(0.0);
    let open_layers: Vec<_> = rt_drawn
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_LAYER)
        .collect();
    assert_eq!(open_layers.len(), 1, "only the drawn raised element keeps a rounded-clip layer");
    assert_ne!(open_layers[0].fade[3], 0, "kept layer carries the rounded clip radii");
}
