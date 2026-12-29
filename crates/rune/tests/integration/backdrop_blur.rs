//! `El::backdrop_blur`: an element blurs what is drawn behind it in the same window, inside its
//! rounded rect and clip, under its fill.
use rune::render::{Gpu, Kind, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
use rune::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el, row};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn pixels<S: 'static>(gpu: &Gpu, rt: &mut Runtime<S>, size: (u32, u32)) -> Vec<u8> {
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT_LINEAR);
    renderer.set_spatial_nodes(rt.spatial_nodes());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn at(px: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

/// Largest minus smallest red value along row `y` from `x0` to `x1`.
fn spread(px: &[u8], width: u32, y: u32, x0: u32, x1: u32) -> i32 {
    let reds: Vec<i32> = (x0..x1).map(|x| at(px, width, x, y)[0] as i32).collect();
    reds.iter().max().unwrap() - reds.iter().min().unwrap()
}

#[derive(Clone, Copy)]
struct Bar {
    rect: [f32; 4],
    blur: f32,
    fill: Color,
    opacity: f32,
}

const BAR: Bar = Bar { rect: [40.0, 30.0, 120.0, 60.0], blur: 8.0, fill: Color::TRANSPARENT, opacity: 1.0 };

#[derive(Clone)]
struct Scene {
    bars: Vec<Bar>,
    /// Calls `backdrop_blur` with each bar's sigma; false leaves it unset.
    blur: bool,
}

/// 4 pt black and white stripes under each bar.
fn stripes(s: &Scene, _: &mut Cx<Scene>) -> El {
    let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0)
        .children((0..50).map(|i| el().size(4.0, 120.0).fill(if i % 2 == 0 { Color::BLACK } else { Color::WHITE })));
    el().size(200.0, 120.0).child(stripes).children(s.bars.iter().map(|b| {
        let bar = el().absolute(b.rect[0], b.rect[1]).size(b.rect[2], b.rect[3]).radius(16.0).fill(b.fill).opacity(b.opacity)
            .child(el().size(10.0, 10.0).fill(Color::WHITE));
        if s.blur { bar.backdrop_blur(b.blur) } else { bar }
    }))
}

fn render(scene: Scene, scale: f32) -> Option<(Runtime<Scene>, Vec<u8>)> {
    let gpu = Gpu::test_headless()?;
    let mut rt = Runtime::new(scene, stripes, (200.0, 120.0), Env::new(false, scale));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let size = ((200.0 * scale) as u32, (120.0 * scale) as u32);
    let px = pixels(&gpu, &mut rt, size);
    Some((rt, px))
}

fn records<S>(rt: &Runtime<S>) -> usize {
    rt.instances.iter().filter(|i| i.kind() == Some(Kind::BackdropBlur)).count()
}

#[test]
fn stripes_blur_inside_the_rounded_rect_and_nowhere_else() {
    let Some((rt, blurred)) = render(Scene { bars: vec![BAR], blur: true }, 1.0) else { return };
    let Some((_, plain)) = render(Scene { bars: vec![BAR], blur: false }, 1.0) else { return };
    assert_eq!(records(&rt), 1);
    let w = 200;
    assert!(spread(&plain, w, 60, 60, 140) > 200, "stripes under a plain bar");
    assert!(spread(&blurred, w, 60, 60, 140) <= 3, "blurred flat inside: {}", spread(&blurred, w, 60, 60, 140));
    // Half black, half white, averaged in linear light and encoded back to sRGB.
    let mid = at(&blurred, w, 100, 60)[0] as i32;
    assert!((mid - 188).abs() <= 8, "linear mid grey, got {mid}");
    for y in 0..120 {
        for x in 0..200 {
            let inside = (39..=160).contains(&x) && (29..=90).contains(&y);
            if !inside { assert_eq!(at(&blurred, w, x, y), at(&plain, w, x, y), "untouched at {x},{y}"); }
        }
    }
    // Past the rounded corner, inside the rect's bounds.
    assert_eq!(at(&blurred, w, 41, 31), at(&plain, w, 41, 31));
    assert_eq!(at(&blurred, w, 158, 88), at(&plain, w, 158, 88));
}

#[test]
fn the_fill_tints_over_the_blur() {
    let tinted = Bar { fill: RED.alpha(0.5), ..BAR };
    let Some((_, px)) = render(Scene { bars: vec![tinted], blur: true }, 1.0) else { return };
    let [r, g, b, _] = at(&px, 200, 100, 60);
    // Linear: grey 0.5 under red at 0.5 gives (0.75, 0.25, 0.25).
    assert!((r as i32 - 225).abs() <= 8 && (g as i32 - 137).abs() <= 8 && (b as i32 - 137).abs() <= 8, "{r} {g} {b}");
}

#[test]
fn without_backdrop_blur_the_frame_is_unchanged() {
    let off = Bar { blur: 0.0, ..BAR };
    let Some((rt, zero)) = render(Scene { bars: vec![off], blur: true }, 1.0) else { return };
    let Some((plain_rt, plain)) = render(Scene { bars: vec![off], blur: false }, 1.0) else { return };
    assert_eq!(records(&rt), 0);
    assert_eq!(bytemuck::cast_slice::<_, u8>(&rt.instances), bytemuck::cast_slice::<_, u8>(&plain_rt.instances));
    assert_eq!(zero, plain);
}

#[test]
fn two_bars_each_blur_their_own_backdrop() {
    let left = Bar { rect: [10.0, 30.0, 70.0, 60.0], ..BAR };
    let right = Bar { rect: [120.0, 30.0, 70.0, 60.0], fill: RED.alpha(0.5), ..BAR };
    let Some((rt, px)) = render(Scene { bars: vec![left, right], blur: true }, 1.0) else { return };
    assert_eq!(records(&rt), 2);
    assert!(spread(&px, 200, 60, 25, 65) <= 3);
    assert!(spread(&px, 200, 60, 135, 175) <= 3);
    assert!(spread(&px, 200, 60, 85, 115) > 200, "stripes between the bars");
    let [r, g, _, _] = at(&px, 200, 155, 60);
    assert!(r > g + 60, "the right bar is tinted over its own blur");
}

#[test]
fn more_than_four_bars_all_blur() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 200, 120);
    let draw = |renderer: &mut Renderer, rt: &mut Runtime<Scene>| -> Vec<u8> {
        renderer.set_spatial_nodes(rt.spatial_nodes());
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (200, 120));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        target.read(&gpu.device)
    };
    // Warm the renderer with two blurs first, then grow past MAX_BACKDROP_BLURS on the next frame
    // (for example, a modal opening over four blurred controls).
    let two = (0..2).map(|i| Bar { rect: [2.0 + i as f32 * 33.0, 30.0, 30.0, 60.0], blur: 6.0, ..BAR }).collect();
    let mut rt = Runtime::new(Scene { bars: two, blur: true }, stripes, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let _ = draw(&mut renderer, &mut rt);

    let count = rune::MAX_BACKDROP_BLURS + 2;
    let six = (0..count).map(|i| Bar { rect: [2.0 + i as f32 * 33.0, 30.0, 30.0, 60.0], blur: 6.0, ..BAR }).collect();
    rt.update(|s, tx| { s.bars = six; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(records(&rt), count);
    let px = draw(&mut renderer, &mut rt);
    for i in 0..count {
        let x0 = (2 + i * 33 + 8) as u32;
        let x1 = (2 + i * 33 + 22) as u32;
        assert!(spread(&px, 200, 60, x0, x1) <= 12, "bar {i} blurs: {}", spread(&px, 200, 60, x0, x1));
    }
}

#[test]
fn a_faded_bar_blurs_the_window_not_its_own_layer() {
    let faded = Bar { opacity: 0.5, fill: Color::WHITE.alpha(0.2), ..BAR };
    let Some((rt, px)) = render(Scene { bars: vec![faded], blur: true }, 1.0) else { return };
    let record = rt.instances.iter().position(|i| i.kind() == Some(Kind::BackdropBlur)).expect("a record");
    let layer = rt.instances.iter().position(|i| i.kind() == Some(Kind::Layer)).expect("the faded bar's layer");
    assert!(record < layer, "the record sits ahead of the bar's layer");
    assert_eq!(rt.instances[record].fill[3], 0.5);
    // Half the blur over the stripes: still striped, at half the contrast.
    let s = spread(&px, 200, 60, 60, 140);
    assert!((40..200).contains(&s), "half-faded spread {s}");
}

#[test]
fn hidpi_blurs_in_device_pixels() {
    let Some((rt, px)) = render(Scene { bars: vec![BAR], blur: true }, 2.0) else { return };
    let record = rt.instances.iter().find(|i| i.kind() == Some(Kind::BackdropBlur)).unwrap();
    assert_eq!(record.params[0], 16.0);
    assert_eq!(record.rect, [80.0, 60.0, 240.0, 120.0]);
    assert!(spread(&px, 400, 120, 120, 280) <= 3);
    let Some((_, plain)) = render(Scene { bars: vec![BAR], blur: false }, 2.0) else { return };
    assert_eq!(at(&px, 400, 20, 120), at(&plain, 400, 20, 120));
}

#[derive(Default)]
struct Edge;

fn white_corners(_: &Edge, _: &mut Cx<Edge>) -> El {
    el().size(100.0, 100.0).fill(Color::WHITE)
        .child(el().absolute(0.0, 0.0).size(60.0, 40.0).backdrop_blur(10.0))
        .child(el().absolute(55.0, 70.0).size(45.0, 30.0).backdrop_blur(10.0))
}

#[test]
fn window_edges_do_not_darken() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(Edge, white_corners, (100.0, 100.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let px = pixels(&gpu, &mut rt, (100, 100));
    for (x, y) in [(0, 0), (1, 1), (30, 0), (0, 20), (59, 39), (99, 99), (56, 71), (99, 70), (70, 99)] {
        assert!(at(&px, 100, x, y)[..3].iter().all(|&c| c >= 254), "white at {x},{y}: {:?}", at(&px, 100, x, y));
    }
}

#[derive(Default)]
struct Scroll;

/// 30 pt red and blue rows scrolling under a frosted bar over the bottom 30 pt.
fn scrolling(_: &Scroll, _: &mut Cx<Scroll>) -> El {
    let rows = (0..12).map(|i| el().size(100.0, 30.0).fill(if i % 2 == 0 { RED } else { BLUE }));
    el().size(100.0, 120.0)
        .child(col().key("list").size(100.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows)))
        .child(el().absolute(0.0, 90.0).size(100.0, 30.0).backdrop_blur(4.0))
}

#[test]
fn scrolled_content_changes_the_blur_and_a_still_frame_stays_idle() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(Scroll, scrolling, (100.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    assert!(!rt.frame(1.0 / 60.0), "a still frame with a backdrop blur asks for no redraw");
    let before = at(&pixels(&gpu, &mut rt, (100, 120)), 100, 50, 105);
    assert!(before[2] as i32 > before[0] as i32 + 100, "blue row under the bar: {before:?}");
    rt.wheel(50.0, 60.0, -30.0);
    rt.frame(1.0 / 120.0);
    let px = pixels(&gpu, &mut rt, (100, 120));
    let after = at(&px, 100, 50, 105);
    assert!(after[0] as i32 > after[2] as i32 + 100, "red row under the bar after scrolling: {after:?}");
}

#[derive(Default)]
struct Clipped;

/// A bar half outside a clipping box: the blur stops at the clip.
fn clipped(_: &Clipped, _: &mut Cx<Clipped>) -> El {
    let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0)
        .children((0..50).map(|i| el().size(4.0, 120.0).fill(if i % 2 == 0 { Color::BLACK } else { Color::WHITE })));
    el().size(200.0, 120.0).child(stripes)
        .child(el().absolute(0.0, 0.0).size(200.0, 60.0).clip_rounded(0.0)
            .child(el().absolute(40.0, 30.0).size(120.0, 60.0).backdrop_blur(8.0)))
}

#[test]
fn the_blur_stops_at_an_ancestor_clip() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(Clipped, clipped, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let px = pixels(&gpu, &mut rt, (200, 120));
    assert!(spread(&px, 200, 50, 60, 140) <= 3, "blurred inside the clip");
    assert!(spread(&px, 200, 70, 60, 140) > 200, "stripes below the clip");
}

#[derive(Default)]
struct Grouped;

/// The bar inside a half-faded group: the group draws as one layer, which the bar blurs.
fn grouped(_: &Grouped, _: &mut Cx<Grouped>) -> El {
    let stripes = row().size(200.0, 120.0)
        .children((0..50).map(|i| el().size(4.0, 120.0).fill(if i % 2 == 0 { Color::BLACK } else { Color::WHITE })));
    el().size(200.0, 120.0).fill(Color::WHITE)
        .child(el().absolute(0.0, 0.0).size(200.0, 120.0).group_opacity(0.5, 0.5)
            .child(stripes)
            .child(el().absolute(40.0, 30.0).size(120.0, 60.0).backdrop_blur(8.0).child(el().size(10.0, 10.0).fill(Color::WHITE))))
}

#[test]
fn inside_a_layer_the_blur_reads_the_layer() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new(Grouped, grouped, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    assert_eq!(records(&rt), 1);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(Kind::Layer)), "the group is a layer");
    let px = pixels(&gpu, &mut rt, (200, 120));
    assert!(spread(&px, 200, 60, 60, 140) <= 3, "blurred inside: {}", spread(&px, 200, 60, 60, 140));
    assert!(spread(&px, 200, 10, 60, 140) > 60, "faded stripes outside");
}

/// Mounting and unmounting a frosted card directly (default enter/exit fade) blurs the window
/// while its own layer fades in and out, matching Chrome's backdrop-filter + opacity rule.
#[test]
fn entering_and_exiting_element_blurs_while_fading() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let view = |open: &bool, _: &mut Cx<bool>| -> El {
        let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0)
            .children((0..50).map(|i| el().size(4.0, 120.0).fill(if i % 2 == 0 { Color::BLACK } else { Color::WHITE })));
        let mut root = el().size(200.0, 120.0).child(stripes);
        if *open {
            root = root.child(
                col().key("card").absolute(40.0, 30.0).size(120.0, 60.0).radius(12.0)
                    .backdrop_blur(8.0)
                    .fill(Color::WHITE.alpha(0.2))
                    .child(el().size(10.0, 10.0).fill(Color::WHITE)),
            );
        }
        root
    };
    let mut rt = Runtime::new(false, view, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // Mount with default enter transition (Transition::opacity).
    rt.update(|s, _| *s = true);
    rt.frame(1.0 / 60.0);
    // Advance into the middle of the enter fade where 0.1 < opacity < 0.9.
    let mut saw_enter = false;
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
        if let Some(alpha) = rt.instances.iter().find(|i| i.kind() == Some(Kind::BackdropBlur)).map(|i| i.fill[3])
            && (0.25..0.75).contains(&alpha)
        {
            let record = rt.instances.iter().position(|i| i.kind() == Some(Kind::BackdropBlur)).unwrap();
            let layer = rt.instances.iter().position(|i| i.kind() == Some(Kind::Layer)).expect("fading card opens a layer");
            assert!(record < layer, "backdrop blur sits ahead of the card's own fading layer");
            let px = pixels(&gpu, &mut rt, (200, 120));
            let s = spread(&px, 200, 60, 60, 140);
            assert!(s < 210, "entering fade blurs the stripes behind the card, got spread {s} at alpha {alpha}");
            saw_enter = true;
            break;
        }
    }
    assert!(saw_enter, "should sample a mid-enter frame");

    // Settle, then unmount and check mid-exit fade.
    for _ in 0..120 { rt.frame(1.0 / 60.0); }
    rt.update(|s, _| *s = false);
    rt.frame(1.0 / 60.0);
    let mut saw_exit = false;
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
        if let Some(alpha) = rt.instances.iter().find(|i| i.kind() == Some(Kind::BackdropBlur)).map(|i| i.fill[3])
            && (0.25..0.75).contains(&alpha)
        {
            let px = pixels(&gpu, &mut rt, (200, 120));
            let s = spread(&px, 200, 60, 60, 140);
            assert!(s < 210, "exiting fade blurs the stripes behind the card, got spread {s} at alpha {alpha}");
            saw_exit = true;
            break;
        }
    }
    assert!(saw_exit, "should sample a mid-exit frame");
}

/// An ancestor with opacity < 1 creates a Backdrop Root (as in CSS Filter Effects 2 / Chrome):
/// a descendant backdrop blur sees only what that ancestor's layer has drawn, not the window behind it.
#[test]
fn fading_ancestor_scopes_blur_to_its_layer() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let view = |_: &(), _: &mut Cx<()>| -> El {
        let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0)
            .children((0..50).map(|i| el().size(4.0, 120.0).fill(if i % 2 == 0 { Color::BLACK } else { Color::WHITE })));
        el().size(200.0, 120.0).child(stripes)
            .child(el().absolute(0.0, 0.0).size(200.0, 120.0).opacity(0.5)
                .child(el().absolute(40.0, 30.0).size(120.0, 60.0).backdrop_blur(8.0)))
    };
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let px = pixels(&gpu, &mut rt, (200, 120));
    // Empty fading ancestor has nothing in its layer to blur, so the background stripes stay crisp.
    assert!(spread(&px, 200, 60, 60, 140) > 200, "fading ancestor isolates backdrop from behind it");
}

/// While `Cx::system_reduced_transparency` is true, the view and its memos re-run, `backdrop_blur`
/// emits no `KIND_BACKDROP_BLUR` record (so both GPU and CPU paths draw only the fill without
/// blurring), and turning it back off restores the blur.
#[test]
fn reduced_transparency_skips_backdrop_blur_rebuilds_view_and_keeps_fill() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        views: Rc<Cell<u32>>,
        memo_builds: Rc<Cell<u32>>,
        seen: Rc<Cell<bool>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let reduced = cx.system_reduced_transparency();
        s.seen.set(reduced);
        let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0)
            .children((0..50).map(|i| el().size(4.0, 120.0).fill(if i % 2 == 0 { Color::BLACK } else { Color::WHITE })));
        let badge = rune::memo("rt-badge", 0u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            el().size(10.0, 10.0).fill(if reduced { RED } else { BLUE })
        });
        el().size(200.0, 120.0)
            .child(stripes)
            .child(
                el().absolute(40.0, 30.0).size(120.0, 60.0)
                    .radius(16.0)
                    .backdrop_blur(8.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 })
                    .child(badge),
            )
    }

    let views = Rc::new(Cell::new(0));
    let memo_builds = Rc::new(Cell::new(0));
    let seen = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        State { views: views.clone(), memo_builds: memo_builds.clone(), seen: seen.clone() },
        view,
        (200.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.system_reduced_transparency());
    assert!(!seen.get());
    assert_eq!(views.get(), 1);
    assert_eq!(memo_builds.get(), 1);
    assert!(
        rt.instances.iter().any(|i| i.kind() == Some(Kind::BackdropBlur)),
        "backdrop_blur emits a blur record when Reduce Transparency is off",
    );
    if let Some(gpu) = Gpu::test_headless() {
        let px = pixels(&gpu, &mut rt, (200, 120));
        assert!(spread(&px, 200, 60, 60, 140) < 120, "stripes are blurred when Reduce Transparency is off");
    }

    // Turning Reduce Transparency on re-runs the view and its memos, and omits the blur record.
    rt.set_system_reduced_transparency(true);
    rt.frame(0.0);
    assert!(rt.system_reduced_transparency());
    assert!(seen.get());
    assert_eq!(views.get(), 2, "toggling reduced transparency must re-run the view");
    assert_eq!(memo_builds.get(), 2, "toggling reduced transparency must rebuild memos");
    assert!(
        !rt.instances.iter().any(|i| i.kind() == Some(Kind::BackdropBlur)),
        "backdrop_blur must emit no blur record while Reduce Transparency is on",
    );
    if let Some(gpu) = Gpu::test_headless() {
        let px = pixels(&gpu, &mut rt, (200, 120));
        assert!(spread(&px, 200, 60, 60, 140) > 200, "stripes stay crisp without blur when Reduce Transparency is on");
    }

    // No-op write does not re-run the view.
    rt.set_system_reduced_transparency(true);
    rt.frame(0.0);
    assert_eq!(views.get(), 2);

    // Turning Reduce Transparency back off restores the blur.
    rt.set_system_reduced_transparency(false);
    rt.frame(0.0);
    assert!(!rt.system_reduced_transparency());
    assert!(!seen.get());
    assert_eq!(views.get(), 3);
    assert!(
        rt.instances.iter().any(|i| i.kind() == Some(Kind::BackdropBlur)),
        "backdrop_blur resumes blurring once Reduce Transparency turns off",
    );
}

fn pixels_with<S: 'static>(
    gpu: &Gpu,
    rt: &mut Runtime<S>,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    clear: [f32; 4],
) -> Vec<u8> {
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(!format.is_srgb());
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    renderer.set_spatial_nodes(rt.spatial_nodes());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, clear);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn srgb_to_linear(u: u8) -> f32 {
    let c = u as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Regression for #4101: on translucent windows (`dst.a < 1`, e.g. `SystemMaterial::Glass` with
/// surface alpha ~0.82), `backdrop_blur` must replace destination pixels by coverage `cov`
/// (`col * cov + dst * (1 - cov)`) instead of `SourceOver` (`col * cov + dst * (1 - col.a * cov)`),
/// eliminating sharp stripe leakage and alpha inflation in both linear-sRGB and unorm targets.
#[test]
fn translucent_window_replaces_backdrop_without_sharp_leakage() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const ALPHA: f32 = 0.82;
    let expected_a = (ALPHA * 255.0).round() as i32;
    let view = |blur: &bool, _: &mut Cx<bool>| -> El {
        let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0).children((0..50).map(|i| {
            let c = if i % 2 == 0 { Color::BLACK.alpha(ALPHA) } else { Color::WHITE.alpha(ALPHA) };
            el().size(4.0, 120.0).fill(c)
        }));
        let card = el().absolute(40.0, 30.0).size(120.0, 60.0).radius(16.0).fill(Color::TRANSPARENT);
        el().size(200.0, 120.0).child(stripes).child(if *blur { card.backdrop_blur(8.0) } else { card })
    };
    for format in [OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT] {
        let srgb_blend = !format.is_srgb();
        let mut rt_blur = Runtime::new(true, view, (200.0, 120.0), Env::new(false, 1.0));
        rt_blur.set_srgb_blend(srgb_blend);
        rt_blur.frame(0.0);
        let mut rt_plain = Runtime::new(false, view, (200.0, 120.0), Env::new(false, 1.0));
        rt_plain.set_srgb_blend(srgb_blend);
        rt_plain.frame(0.0);

        let blurred = pixels_with(&gpu, &mut rt_blur, (200, 120), format, [0.0; 4]);
        let plain = pixels_with(&gpu, &mut rt_plain, (200, 120), format, [0.0; 4]);

        // Unblurred translucent stripes have high contrast; blurred interior must be flat.
        assert!(spread(&plain, 200, 60, 60, 140) > 180, "{format:?}: plain stripes");
        let inner_spread = spread(&blurred, 200, 60, 60, 140);
        assert!(inner_spread <= 3, "{format:?}: sharp stripes leaked into translucent blur (spread {inner_spread})");

        // Interior alpha must stay at 0.82 (209), not inflate toward 0.82 + 0.18 * 0.82 = 0.97 (247).
        for x in 56..144 {
            let px = at(&blurred, 200, x, 60);
            assert!(
                (px[3] as i32 - expected_a).abs() <= 2,
                "{format:?}: interior alpha drifted at {x},60: got {}, want ~{expected_a}",
                px[3],
            );
        }

        // Pixels outside the card bounds and past rounded corners stay bit-identical to plain.
        for y in 0..120 {
            for x in 0..200 {
                let px = at(&blurred, 200, x, y);
                let inside = (39..=160).contains(&x) && (29..=90).contains(&y);
                if !inside {
                    assert_eq!(px, at(&plain, 200, x, y), "{format:?}: untouched outside at {x},{y}");
                } else {
                    // Anti-aliased rounded corners and interior alike keep alpha ~0.82 without halos.
                    assert!(
                        (px[3] as i32 - expected_a).abs() <= 3,
                        "{format:?}: edge alpha halo at {x},{y}: got {}, want ~{expected_a}",
                        px[3],
                    );
                }
                // Premultiplied alpha invariant holds for every pixel.
                if format.is_srgb() {
                    let a = px[3] as f32 / 255.0 + 0.01;
                    for ch in 0..3 {
                        assert!(srgb_to_linear(px[ch]) <= a, "{format:?}: non-premul at {x},{y}: {px:?}");
                    }
                } else {
                    for ch in 0..3 {
                        assert!(px[ch] <= px[3].saturating_add(1), "{format:?}: non-premul at {x},{y}: {px:?}");
                    }
                }
            }
        }
        assert_eq!(at(&blurred, 200, 41, 31), at(&plain, 200, 41, 31), "{format:?}: outside TL corner");
        assert_eq!(at(&blurred, 200, 158, 88), at(&plain, 200, 158, 88), "{format:?}: outside BR corner");
    }
}

/// An opaque shape adjacent to fully transparent glass (`a = 0`) must soften its own interior edge
/// alpha instead of leaking sharp opaque pixels back through.
#[test]
fn translucent_window_opaque_shape_over_clear_glass_blurs_cleanly() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let view = |_: &(), _: &mut Cx<()>| -> El {
        el().size(200.0, 120.0)
            .child(el().absolute(0.0, 0.0).size(100.0, 120.0).fill(RED))
            .child(el().absolute(40.0, 30.0).size(120.0, 60.0).radius(12.0).backdrop_blur(12.0))
    };
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(false, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let px = pixels_with(&gpu, &mut rt, (200, 120), OFFSCREEN_FORMAT_LINEAR, [0.0; 4]);
    // Just inside the red rect at the seam (x=99): with SourceOver leakage this stayed ~190-255;
    // with coverage replace it blurs cleanly to ~0.5 alpha (~128).
    let left_of_seam = at(&px, 200, 99, 60);
    let right_of_seam = at(&px, 200, 100, 60);
    assert!(
        (left_of_seam[3] as i32 - 128).abs() <= 20,
        "red edge inside card should blur to ~50% alpha, got {left_of_seam:?}",
    );
    assert!(
        (left_of_seam[3] as i32 - right_of_seam[3] as i32).abs() <= 20,
        "alpha should transition smoothly across seam: left={left_of_seam:?} right={right_of_seam:?}",
    );
}

/// A fading `backdrop_blur` card (`opacity = 0.5`) over a translucent window interpolates sharp
/// and blurred backdrops without inflating destination alpha.
#[test]
fn translucent_window_fading_card_preserves_alpha() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const ALPHA: f32 = 0.82;
    let expected_a = (ALPHA * 255.0).round() as i32;
    let view = |_: &(), _: &mut Cx<()>| -> El {
        let stripes = row().size(200.0, 120.0).absolute(0.0, 0.0).children((0..50).map(|i| {
            let c = if i % 2 == 0 { Color::BLACK.alpha(ALPHA) } else { Color::WHITE.alpha(ALPHA) };
            el().size(4.0, 120.0).fill(c)
        }));
        el().size(200.0, 120.0)
            .child(stripes)
            .child(el().absolute(40.0, 30.0).size(120.0, 60.0).radius(12.0).opacity(0.5).backdrop_blur(8.0))
    };
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(false, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let px = pixels_with(&gpu, &mut rt, (200, 120), OFFSCREEN_FORMAT_LINEAR, [0.0; 4]);
    let s = spread(&px, 200, 60, 60, 140);
    assert!((40..190).contains(&s), "half-faded translucent card spread {s}");
    for x in 56..144 {
        let a = at(&px, 200, x, 60)[3] as i32;
        assert!((a - expected_a).abs() <= 3, "faded card alpha drifted at {x},60: got {a}, want ~{expected_a}");
    }
}

/// Even inside an opaque window, an isolated layer (`Rgba16Float`, cleared transparent) with
/// translucent content must blur without leaking sharp underlying stripes.
#[test]
fn translucent_layer_replaces_backdrop_without_sharp_leakage() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let view = |_: &(), _: &mut Cx<()>| -> El {
        let stripes = row().size(200.0, 120.0).children((0..50).map(|i| {
            let c = if i % 2 == 0 { Color::BLACK.alpha(0.5) } else { Color::WHITE.alpha(0.5) };
            el().size(4.0, 120.0).fill(c)
        }));
        el().size(200.0, 120.0).fill(Color::BLACK)
            .child(
                el().absolute(0.0, 0.0).size(200.0, 120.0).group_opacity(0.8, 0.8)
                    .child(stripes)
                    .child(el().absolute(40.0, 30.0).size(120.0, 60.0).radius(12.0).backdrop_blur(8.0)),
            )
    };
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(false, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let px = pixels_with(&gpu, &mut rt, (200, 120), OFFSCREEN_FORMAT_LINEAR, [0.0, 0.0, 0.0, 1.0]);
    let s = spread(&px, 200, 60, 60, 140);
    assert!(s <= 3, "sharp translucent stripes leaked inside isolated layer (spread {s})");
}

/// Translucent windows whose dimensions are not multiples of `BACKDROP_STEP` (64 px) must not
/// bleed transparent padding texels from the pooled backdrop copy into blurred window edges.
#[test]
fn translucent_window_edges_do_not_darken() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const ALPHA: f32 = 0.82;
    let expected_a = (ALPHA * 255.0).round() as i32;
    let view = |_: &(), _: &mut Cx<()>| -> El {
        el().size(100.0, 100.0).fill(Color::WHITE.alpha(ALPHA))
            .child(el().absolute(0.0, 0.0).size(60.0, 40.0).backdrop_blur(10.0))
            .child(el().absolute(55.0, 70.0).size(45.0, 30.0).backdrop_blur(10.0))
    };
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(false, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let px = pixels_with(&gpu, &mut rt, (100, 100), OFFSCREEN_FORMAT_LINEAR, [0.0; 4]);
    let ref_px = at(&px, 100, 10, 80);
    for (x, y) in [(0, 0), (1, 1), (30, 0), (0, 20), (59, 39), (99, 99), (56, 71), (99, 70), (70, 99)] {
        let got = at(&px, 100, x, y);
        assert!(
            (got[3] as i32 - expected_a).abs() <= 2
                && (0..3).all(|c| (got[c] as i32 - ref_px[c] as i32).abs() <= 2),
            "edge darkened at {x},{y}: got {got:?}, want ~{ref_px:?}",
        );
    }
}

/// Opaque windows take the single-pass `SourceOver` path and keep alpha 255 on every pixel,
/// including anti-aliased rounded corners and fading cards.
#[test]
fn opaque_window_alpha_stays_255_everywhere() {
    let faded = Bar { opacity: 0.5, ..BAR };
    let Some((_, px)) = render(Scene { bars: vec![faded], blur: true }, 1.0) else { return };
    for y in 0..120 {
        for x in 0..200 {
            assert_eq!(at(&px, 200, x, y)[3], 255, "opaque alpha dropped at {x},{y}");
        }
    }
}
