//! Headless Runtime, CPU-boot, GPU offscreen, PaintKeep, cache-budget, and CSS export tests
//! for `El::text_gradient`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::color::{Color, hex};
use crate::el::{col, el, text};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{Env, Gradient, Span, TextStyle};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32, clear: [f32; 4]) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), clear).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn image_instances<S: 'static>(rt: &Runtime<S>) -> Vec<&crate::render::Instance> {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Image)).collect()
}

fn glyph_instances<S: 'static>(rt: &Runtime<S>) -> Vec<&crate::render::Instance> {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect()
}

#[test]
fn text_gradient_builder_keeps_plain_cold_empty_and_clears_cleanly() {
    let plain = text("plain");
    assert!(plain.text.as_ref().unwrap().cold.is_empty());
    assert!(!plain.text.as_ref().unwrap().has_text_gradient());

    // Empty / invalid gradients never allocate cold text state.
    let noop = text("noop")
        .text_gradient(Gradient::linear(0.0, []))
        .text_gradient(Gradient::linear(f32::NAN, [(0.0, RED), (1.0, BLUE)]));
    assert!(noop.text.as_ref().unwrap().cold.is_empty());
    assert!(!noop.text.as_ref().unwrap().has_text_gradient());

    let mut styled = text("Headline").text_gradient(Gradient::horizontal(RED, BLUE));
    assert!(styled.text.as_ref().unwrap().has_text_gradient());
    styled.set_text_gradient(None);
    assert!(!styled.text.as_ref().unwrap().has_text_gradient());

    // Non-text elements ignore text_gradient cleanly.
    let box_el = el().text_gradient(Gradient::horizontal(RED, BLUE));
    assert!(box_el.text.is_none());
}

#[test]
fn horizontal_gradient_cpu_pixels_span_text_with_transparent_background() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(20.0).child(
            text("HHHHHH")
                .key("g")
                .font(TextStyle::new(36.0, 700.0))
                .text_gradient(Gradient::horizontal(RED, BLUE)),
        )
    }
    let (w, h) = (260u32, 90u32);
    let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    let imgs = image_instances(&rt);
    assert_eq!(imgs.len(), 6, "expected 6 gradient glyph KIND_IMAGE instances, got {}", imgs.len());
    assert!(glyph_instances(&rt).is_empty(), "gradient text fills should not emit flat KIND_GLYPH");

    let min_x = imgs.iter().map(|i| i.rect[0]).fold(f32::INFINITY, f32::min);
    let max_x = imgs.iter().map(|i| i.rect[0] + i.rect[2]).fold(f32::NEG_INFINITY, f32::max);
    let mid_x = (min_x + max_x) * 0.5;

    // Render onto a fully transparent surface to verify pixels outside glyphs stay alpha = 0.
    let px = render_cpu(&rt, w, h, [0.0, 0.0, 0.0, 0.0]);
    let (mut left_red, mut right_blue, mut opaque_bg_corner) = (0usize, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            // cpu_boot Target is BGRA8.
            let (b, g, r, a) = (px[idx], px[idx + 1], px[idx + 2], px[idx + 3]);
            if (y < 10 || x < 10) && a > 0 {
                opaque_bg_corner += 1;
            }
            if a > 180 {
                if (x as f32) < min_x + (max_x - min_x) * 0.25 && r > 150 && b < 100 && g < 40 {
                    left_red += 1;
                }
                if (x as f32) > min_x + (max_x - min_x) * 0.75 && b > 150 && r < 100 && g < 40 {
                    right_blue += 1;
                }
            }
        }
    }
    assert_eq!(opaque_bg_corner, 0, "pixels outside glyph contours must remain transparent");
    assert!(left_red > 40, "start of horizontal gradient run must be predominantly red (got {left_red})");
    assert!(right_blue > 40, "end of horizontal gradient run must be predominantly blue (got {right_blue})");
    assert!(mid_x > min_x && mid_x < max_x);
}

#[test]
fn vertical_to_top_three_stop_gradient_changes_within_each_glyph() {
    // Mirrors issue #1127: linear-gradient(to top, #7521F3, #2E66FE, #0BD6FF).
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let stops = [(0.0, hex("#7521F3").unwrap()), (0.5, hex("#2E66FE").unwrap()), (1.0, hex("#0BD6FF").unwrap())];
        col().padding(20.0).child(
            text("HH")
                .key("headline")
                .font(TextStyle::new(64.0, 700.0))
                .text_gradient(Gradient::linear(0.0, stops)),
        )
    }
    let (w, h) = (180u32, 130u32);
    let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    let imgs = image_instances(&rt);
    assert_eq!(imgs.len(), 2);
    let min_y = imgs.iter().map(|i| i.rect[1]).fold(f32::INFINITY, f32::min);
    let max_y = imgs.iter().map(|i| i.rect[1] + i.rect[3]).fold(f32::NEG_INFINITY, f32::max);
    let top_cut = min_y + (max_y - min_y) * 0.30;
    let bot_cut = min_y + (max_y - min_y) * 0.70;

    let px = render_cpu(&rt, w, h, [0.0, 0.0, 0.0, 0.0]);
    let (mut top_r, mut top_g, mut top_n) = (0u64, 0u64, 0u64);
    let (mut bot_r, mut bot_g, mut bot_n) = (0u64, 0u64, 0u64);
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let (_b, g, r, a) = (px[idx], px[idx + 1], px[idx + 2], px[idx + 3]);
            if a < 220 {
                continue;
            }
            if (y as f32) < top_cut {
                top_r += u64::from(r);
                top_g += u64::from(g);
                top_n += 1;
            } else if (y as f32) > bot_cut {
                bot_r += u64::from(r);
                bot_g += u64::from(g);
                bot_n += 1;
            }
        }
    }
    assert!(top_n > 30 && bot_n > 30, "expected solid glyph pixels in top ({top_n}) and bottom ({bot_n}) bands");
    let (top_r, top_g) = (top_r as f32 / top_n as f32, top_g as f32 / top_n as f32);
    let (bot_r, bot_g) = (bot_r as f32 / bot_n as f32, bot_g as f32 / bot_n as f32);
    // Top approaches #0BD6FF (high green, low red); bottom approaches #7521F3 (higher red, lower green).
    assert!(top_g > bot_g + 40.0, "to-top gradient must transition toward cyan green at top (top_g={top_g}, bot_g={bot_g})");
    assert!(bot_r > top_r + 25.0, "to-top gradient must transition toward purple red at bottom (bot_r={bot_r}, top_r={top_r})");
}

#[test]
fn multiline_wrapped_text_spans_one_continuous_gradient_across_lines() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(16.0).child(
            text("HHHHH HHHHH")
                .key("wrap")
                .w(110.0)
                .wrap()
                .font(TextStyle::new(28.0, 700.0))
                .text_gradient(Gradient::vertical(RED, BLUE)),
        )
    }
    let (w, h) = (160u32, 140u32);
    let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    let imgs = image_instances(&rt);
    assert!(imgs.len() >= 10, "expected wrapped glyphs across 2 lines, got {}", imgs.len());
    let min_y = imgs.iter().map(|i| i.rect[1]).fold(f32::INFINITY, f32::min);
    let max_y = imgs.iter().map(|i| i.rect[1] + i.rect[3]).fold(f32::NEG_INFINITY, f32::max);
    assert!(max_y - min_y > 40.0, "text must wrap onto at least two lines (span={})", max_y - min_y);
    let mid_y = (min_y + max_y) * 0.5;

    let px = render_cpu(&rt, w, h, [0.0, 0.0, 0.0, 0.0]);
    let (mut line1_red, mut line2_blue) = (0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let (b, _g, r, a) = (px[idx], px[idx + 1], px[idx + 2], px[idx + 3]);
            if a < 180 {
                continue;
            }
            if (y as f32) < mid_y && r > b + 40 {
                line1_red += 1;
            } else if (y as f32) > mid_y && b > r + 40 {
                line2_blue += 1;
            }
        }
    }
    assert!(line1_red > 80, "first wrapped line must sample the top (red) half of the gradient (got {line1_red})");
    assert!(line2_blue > 80, "second wrapped line must sample the bottom (blue) half of the gradient (got {line2_blue})");
}

#[test]
fn composes_with_text_stroke_shadow_opacity_spans_and_paint_keep() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(30.0).child(
            text("AB")
                .key("combo")
                .font(TextStyle::new(36.0, 700.0))
                .opacity(0.6)
                .text_gradient(Gradient::horizontal(RED, BLUE))
                .text_stroke(3.0, GREEN)
                .text_shadow(8.0, 6.0, 0.0, Color::WHITE)
                .spans([Span { start: 1, end: 2, color: Some(Color::WHITE), ..Span::default() }]),
        )
    }
    let mut rt = Runtime::new((), view, (200.0, 140.0), Env::new(true, 1.0));
    rt.paint.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Glyph 'A' gets gradient fill (KIND_IMAGE); glyph 'B' has explicit Span::color override (KIND_GLYPH).
    // Shadows and strokes for both 'A' and 'B' emit KIND_GLYPH behind the fills.
    let imgs = image_instances(&rt);
    let glyphs = glyph_instances(&rt);
    assert_eq!(imgs.len(), 1, "only un-overridden glyph 'A' emits KIND_IMAGE gradient fill");
    assert_eq!(glyphs.len(), 5, "expected 2 shadow + 2 stroke + 1 span-colored fill glyph instances, got {}", glyphs.len());
    // Gradient fill carries element opacity (or 1.0 inside isolated opacity layer).
    assert!(imgs[0].fill[3] > 0.0);
    // Gradient fill sits AFTER its shadow and stroke in instance order.
    let last_stroke_pos = rt.instances.iter().rposition(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.fill[1] > 0.4 && i.fill[0] < 0.05 && i.fill[2] < 0.05).unwrap();
    let grad_pos = rt.instances.iter().position(|i| i.kind() == Some(crate::render::Kind::Image)).unwrap();
    assert!(grad_pos > last_stroke_pos, "gradient fill must draw over text_stroke");

    // Steady subsequent frames produce zero PaintKeep mismatches and stay idle.
    let want_next = rt.frame(1.0 / 60.0);
    assert!(!want_next, "settled gradient text must ask for no frame");
    assert_eq!(rt.paint.keep_check_mismatches(), 0, "PaintKeep must report zero mismatches");
}

#[test]
fn gradient_glyph_cache_enforces_limits_and_reuses_across_translation() {
    fn view(&dy: &f32, _: &mut Cx<f32>) -> El {
        col().padding(16.0).child(
            text("ABCD")
                .key("moved")
                .offset(0.0, dy)
                .font(TextStyle::new(28.0, 700.0))
                .text_gradient(Gradient::horizontal(RED, BLUE)),
        )
    }
    let mut rt = Runtime::new(0.0f32, view, (200.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let initial_entries = rt.paint.gradient_glyphs.or_init().len();
    let initial_bytes = rt.paint.gradient_glyphs.or_init().bytes();
    assert_eq!(initial_entries, 4, "4 glyphs cached on first frame");
    assert!(initial_bytes > 0);

    // Whole-pixel translation (scrolling) reuses the exact same cached RGBA entries!
    rt.update(|dy, tx| {
        *dy = 24.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint.gradient_glyphs.or_init().len(), initial_entries, "whole-pixel shift must hit gradient glyph cache without adding entries");
    assert_eq!(rt.paint.gradient_glyphs.or_init().bytes(), initial_bytes);

    // Entry and byte limits evict cleanly.
    rt.paint.gradient_glyphs.or_insert().set_limits(2, usize::MAX);
    assert!(rt.paint.gradient_glyphs.or_init().len() <= 2);
    rt.paint.gradient_glyphs.or_insert().set_limits(16, 1);
    assert_eq!(rt.paint.gradient_glyphs.or_init().len(), 0);
    assert_eq!(rt.paint.gradient_glyphs.or_init().bytes(), 0);
}

#[test]
fn css_export_emits_background_clip_text_linear_gradient() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            text("Hero")
                .font(TextStyle::new(32.0, 700.0))
                .text_gradient(Gradient::horizontal(RED, BLUE)),
        )
    }
    let mut rt = Runtime::new((), view, (200.0, 80.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    let nodes = rt.export_nodes();
    let node = nodes.iter().find(|n| n.inner == "Hero").expect("exported Hero node");
    assert!(node.decls.iter().any(|(k, v)| *k == "background-image" && v.starts_with("linear-gradient(")));
    assert!(node.decls.contains(&("background-clip", "text".into())));
    assert!(node.decls.contains(&("-webkit-background-clip", "text".into())));
    assert!(node.decls.contains(&("-webkit-text-fill-color", "transparent".into())));
}

#[test]
fn headless_gpu_renders_gradient_text_matching_start_and_end_stops() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(20.0).child(
            text("HHHHHH")
                .font(TextStyle::new(36.0, 700.0))
                .text_gradient(Gradient::horizontal(RED, BLUE)),
        )
    }
    let (w, h) = (260u32, 90u32);
    let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 0.0]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let px = target.read(&gpu.device);

    let imgs = image_instances(&rt);
    let min_x = imgs.iter().map(|i| i.rect[0]).fold(f32::INFINITY, f32::min);
    let max_x = imgs.iter().map(|i| i.rect[0] + i.rect[2]).fold(f32::NEG_INFINITY, f32::max);

    // Offscreen Rgba8Unorm is RGBA8.
    let (mut left_red, mut right_blue, mut corner_alpha) = (0usize, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let (r, g, b, a) = (px[idx], px[idx + 1], px[idx + 2], px[idx + 3]);
            if (y < 10 || x < 10) && a > 0 {
                corner_alpha += 1;
            }
            if a > 180 {
                if (x as f32) < min_x + (max_x - min_x) * 0.25 && r > 150 && b < 100 && g < 40 {
                    left_red += 1;
                }
                if (x as f32) > min_x + (max_x - min_x) * 0.75 && b > 150 && r < 100 && g < 40 {
                    right_blue += 1;
                }
            }
        }
    }
    assert_eq!(corner_alpha, 0, "GPU pixels outside glyphs must stay transparent");
    assert!(left_red > 40, "GPU left side of gradient text must be red (got {left_red})");
    assert!(right_blue > 40, "GPU right side of gradient text must be blue (got {right_blue})");
}
