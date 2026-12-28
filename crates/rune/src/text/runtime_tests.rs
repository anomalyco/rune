//! Text integration tests that exercise `Runtime`, `El`, and the GPU renderer alongside `rune-text`.

use crate::color::Color;
use crate::text::{FontSmoothing, Run, Span};
use crate::tok::TextStyle;

#[test]
fn advance_in_off_grapheme_draws_as_plain_text() {
    use crate::{Cx, El, Env, Runtime};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::el::row()
            .child(crate::el::text("y").advance_in(&Run::new("x\u{301}y"), 2))
            .child(crate::el::text("y").advance_in(&Run::new("y"), 99))
    }
    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count(), 2);
}

/// A window narrowing re-breaks its wrapped texts without shaping them, and draws what a
/// window opened at that width draws.
#[test]
fn resizing_a_window_rebreaks_wrapped_text_and_draws_as_a_fresh_one() {
    use crate::{Cx, El, Env, Runtime, col};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let para = "Paragraph text long enough to wrap over several lines as the window narrows, with words of varied length.";
        col().w_full().padding(12.0).gap(8.0).children((0..6).map(|i| {
            let t = crate::el::text(format!("{i}. {para}")).w_full().wrap();
            if i % 2 == 0 { t.align(crate::Align::Center) } else { t }
        }))
    }
    let glyphs = |rt: &Runtime<()>| {
        rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).map(|i| i.rect.map(f32::to_bits)).collect::<Vec<_>>()
    };
    let mut rt = Runtime::new((), view, (700.0, 900.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for w in [640.0, 517.5, 380.0, 700.0, 233.0] {
        rt.set_viewport((w, 900.0), 2.0);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.stats.shaped, 0, "at {w}");
        let mut fresh = Runtime::new((), view, (w, 900.0), Env::new(true, 2.0));
        fresh.frame(0.0);
        assert_eq!(glyphs(&rt), glyphs(&fresh), "at {w}");
    }
}

/// `Tx::set_font_smoothing` switches a running window: the next frame rasterises the new
/// mode's glyphs and draws them; asking for the current mode asks for no frame.
#[test]
fn a_handler_switches_font_smoothing_at_run_time() {
    use crate::{Cx, El, Env, Runtime};
    fn view(_: &(), _: &mut Cx<()>) -> El { crate::el::text("Hamburgefonstiv").size(13.0, 400.0) }
    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(false, 2.0));
    rt.set_font_smoothing(FontSmoothing::On);
    rt.frame(0.0);
    let glyphs = |rt: &Runtime<()>| rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).map(|i| (i.rect, i.uv)).collect::<Vec<_>>();
    let before = (glyphs(&rt), rt.text.atlas.rasterized());
    assert!(!rt.update_if(|_, tx| { tx.set_font_smoothing(FontSmoothing::On); false }), "the current mode asks for no frame");
    assert!(rt.update_if(|_, tx| { tx.set_font_smoothing(FontSmoothing::Off); false }), "a new mode asks for a frame");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
    assert_eq!(rt.text.apple_pipeline(), crate::text::ApplePipeline::UNSMOOTHED);
    assert!(rt.text.atlas.rasterized() > before.1, "Off rasterises its own glyphs");
    assert_ne!(glyphs(&rt), before.0, "and draws them");
    let srgb = rt.srgb_blend();
    assert!(rt.update_if(|_, tx| { tx.set_font_smoothing(FontSmoothing::On); false }));
    assert_eq!(rt.srgb_blend(), srgb, "blending is separate from the mode");
}

fn glyph_masks_in_band(rt: &crate::Runtime<()>, y_min: f32, y_max: f32) -> Vec<(u32, u32, Vec<u8>)> {
    let mut out = Vec::new();
    for inst in &rt.instances {
        if inst.kind() != Some(crate::render::Kind::Glyph) {
            continue;
        }
        if inst.rect[1] < y_min || inst.rect[1] >= y_max {
            continue;
        }
        let page = rt.text.atlas.page_data(inst.params[2] as usize).expect("glyph atlas page");
        let (ux, uy) = (inst.uv[0] as u32, inst.uv[1] as u32);
        let (w, h) = (inst.rect[2] as u32, inst.rect[3] as u32);
        let mut bytes = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let row = ((uy + y) * crate::text::ATLAS_SIZE + ux) as usize;
            bytes.extend_from_slice(&page[row..row + w as usize]);
        }
        out.push((w, h, bytes));
    }
    out
}

/// `El::font_smoothing` overrides a subtree and inherits to descendants until a nested element
/// sets another mode, matching standalone windows configured with each mode.
#[test]
fn el_font_smoothing_inherits_and_matches_window_mode() {
    use crate::{Cx, El, Env, Runtime, col};
    fn mixed(_: &(), _: &mut Cx<()>) -> El {
        col()
            .child(crate::el::text("Hamburgefonstiv").color(Color::WHITE).h(30.0))
            .child(
                col()
                    .font_smoothing(FontSmoothing::Off)
                    .child(crate::el::text("Hamburgefonstiv").color(Color::WHITE).h(30.0))
                    .child(
                        crate::el::text("Hamburgefonstiv")
                            .color(Color::WHITE)
                            .h(30.0)
                            .font_smoothing(FontSmoothing::On),
                    ),
            )
    }
    fn single(_: &(), _: &mut Cx<()>) -> El {
        col().child(crate::el::text("Hamburgefonstiv").color(Color::WHITE).h(30.0))
    }

    assert_eq!(col().font_smoothing_value(), None);
    assert_eq!(col().font_smoothing(FontSmoothing::Off).font_smoothing_value(), Some(FontSmoothing::Off));

    let mut rt = Runtime::new((), mixed, (320.0, 120.0), Env::new(true, 2.0));
    rt.set_font_smoothing(FontSmoothing::On);
    rt.frame(0.0);
    assert_eq!(rt.font_smoothing(), FontSmoothing::On, "window mode is restored after paint");

    let mut on_rt = Runtime::new((), single, (320.0, 120.0), Env::new(true, 2.0));
    on_rt.set_font_smoothing(FontSmoothing::On);
    on_rt.frame(0.0);

    let mut off_rt = Runtime::new((), single, (320.0, 120.0), Env::new(true, 2.0));
    off_rt.set_font_smoothing(FontSmoothing::Off);
    off_rt.frame(0.0);

    let row_on = glyph_masks_in_band(&rt, 0.0, 60.0);
    let row_off = glyph_masks_in_band(&rt, 60.0, 120.0);
    let row_nested_on = glyph_masks_in_band(&rt, 120.0, 180.0);
    let want_on = glyph_masks_in_band(&on_rt, 0.0, 60.0);
    let want_off = glyph_masks_in_band(&off_rt, 0.0, 60.0);

    assert!(!want_on.is_empty() && !want_off.is_empty());
    assert_ne!(want_on, want_off, "On and Off must produce distinct glyph masks");
    assert_eq!(row_on, want_on, "unset sibling inherits window On");
    assert_eq!(row_off, want_off, "child inherits container Off");
    assert_eq!(row_nested_on, want_on, "nested override restores On");
}

/// `Tx::set_text_tuning` updates shader gamma and outline dilation weight from the next frame,
/// leaving defaults unchanged when reset.
#[test]
fn tx_set_text_tuning_updates_gamma_and_dilation_next_frame() {
    use crate::text::TextTuning;
    use crate::{Cx, El, Env, Runtime};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::el::text("Hamburgefonstiv").color(Color::WHITE).h(30.0)
    }
    let exps = |rt: &Runtime<()>| -> Vec<f32> {
        rt.instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .map(|i| i.params[3])
            .collect()
    };
    let ink = |rt: &Runtime<()>| -> u64 {
        glyph_masks_in_band(rt, 0.0, 100.0)
            .into_iter()
            .flat_map(|(_, _, b)| b)
            .map(u64::from)
            .sum()
    };

    // 1. Gamma override on WindfoilChromium updates coverage exponent on the next frame.
    let mut wf = Runtime::new((), view, (320.0, 80.0), Env::new(true, 2.0));
    wf.set_font_smoothing(FontSmoothing::WindfoilChromium);
    wf.frame(0.0);
    let base_exps = exps(&wf);
    assert!(!base_exps.is_empty());
    assert!(!wf.update_if(|_, tx| { tx.set_text_tuning(TextTuning::DEFAULT); false }));
    let tuned = TextTuning::new().gamma(1.4, 1.25);
    assert!(wf.update_if(|_, tx| { tx.set_text_tuning(tuned); false }));
    wf.frame(1.0 / 60.0);
    let next_exps = exps(&wf);
    assert_ne!(next_exps, base_exps);
    assert!(next_exps.iter().all(|&e| (e - 1.25).abs() < 1e-4), "got {next_exps:?}");

    // 2. Dilation weight override on On lowers glyph mask ink and resets cleanly.
    let mut on = Runtime::new((), view, (320.0, 80.0), Env::new(true, 2.0));
    on.set_font_smoothing(FontSmoothing::On);
    on.frame(0.0);
    let base_ink = ink(&on);
    assert!(on.update_if(|_, tx| { tx.set_text_tuning(TextTuning::new().dilation_weight(0.0)); false }));
    on.frame(1.0 / 60.0);
    let light_ink = ink(&on);
    assert!(light_ink < base_ink, "expected lighter ink: {light_ink} < {base_ink}");
    assert!(on.update_if(|_, tx| { tx.set_text_tuning(TextTuning::DEFAULT); false }));
    on.frame(1.0 / 60.0);
    assert_eq!(ink(&on), base_ink, "default tuning restores original mask ink");
}

/// Glyph extents per drawn line, in device pixels, for one text element 300 pt wide at 2×.
fn line_spans(content: &str, align: crate::Align, justify: bool) -> Vec<(f32, f32)> {
    use crate::{Cx, El, Env, Runtime};
    type S = (String, crate::Align, bool);
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let t = crate::el::text(s.0.clone()).w(300.0).wrap().align(s.1);
        if s.2 { t.justify() } else { t }
    }
    let mut rt = Runtime::new((content.to_string(), align, justify), view, (300.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut quads: Vec<[f32; 4]> =
        rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).map(|i| i.rect).collect();
    quads.sort_by(|a, b| (a[1] + a[3] / 2.0).total_cmp(&(b[1] + b[3] / 2.0)));
    let mut lines: Vec<(f32, f32, f32)> = Vec::new();
    for q in quads {
        let cy = q[1] + q[3] / 2.0;
        match lines.last_mut() {
            Some(l) if cy - l.0 < 16.0 => { l.1 = l.1.min(q[0]); l.2 = l.2.max(q[0] + q[2]); }
            _ => lines.push((cy, q[0], q[0] + q[2])),
        }
    }
    lines.into_iter().map(|(_, l, r)| (l, r)).collect()
}

#[test]
fn justified_text_fills_each_wrapped_line_but_the_last() {
    use crate::Align;
    let content = "the quick brown fox jumps over the lazy dog while five boxing wizards jump quickly and pack my box with five dozen liquor jugs";
    let justified = line_spans(content, Align::Start, true);
    assert!(justified.len() >= 3, "{justified:?}");
    for &(l, r) in &justified[..justified.len() - 1] {
        assert!(l < 8.0 && r > 592.0, "justified line spans {l}..{r}");
    }
    let start = line_spans(content, Align::Start, false);
    assert_eq!(start.len(), justified.len(), "justifying never rewraps");
    assert!(start[..start.len() - 1].iter().any(|&(_, r)| r < 592.0), "start lines stay ragged: {start:?}");
}

#[test]
fn wrapped_right_to_left_text_aligns_and_justifies_from_the_right() {
    use crate::Align;
    let hebrew = "שלום עולם זהו טקסט ארוך שנשבר לכמה שורות כדי לבדוק יישור מימין לשמאל בתוך רוחב קבוע של האלמנט";
    let start = line_spans(hebrew, Align::Start, false);
    if start.is_empty() {
        eprintln!("skipping: no Hebrew glyphs");
        return;
    }
    assert!(start.len() >= 2, "{start:?}");
    assert!(start.iter().all(|&(_, r)| r > 592.0), "wrapped RTL start hugs the right edge: {start:?}");
    let end = line_spans(hebrew, Align::End, false);
    assert!(end.iter().all(|&(l, _)| l < 8.0), "wrapped RTL end hugs the left edge: {end:?}");
    let justified = line_spans(hebrew, Align::Start, true);
    let last = justified.len() - 1;
    assert!(justified[..last].iter().all(|&(l, r)| l < 8.0 && r > 592.0), "{justified:?}");
    assert!(justified[last].1 > 592.0, "justified RTL last line starts at the right: {justified:?}");
}

#[test]
fn span_ring_subranges_case_elision_and_cache_changes() {
    use crate::{Cx, El, Env, Link, LinkPaint, Runtime, TextCase, col, rich};

    fn view(color: &Color, _: &mut Cx<Color>) -> El {
        col().child(rich("aa Straße zz", vec![Span::new(0, 13).bg(Color::WHITE, 3.0)])
            .span_ring(3, 10, *color, 1.0).text_case(TextCase::Uppercase)
            .link(Link::new(0..13, "whole").hover(LinkPaint::new().bg(Color::BLACK)))
            .on_link(|_: &mut Color, _, _| {}))
    }
    let mut rt = Runtime::new(Color::BLACK, view, (300.0, 80.0), Env::new(false, 1.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let ring = *rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] == 1.0).unwrap();
    let rects: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).collect();
    assert_eq!(rects.len(), 3, "ring boundaries split one background into three pieces");
    assert!(ring.rect[0] > rects[0].rect[0] && ring.rect[2] < rects.iter().map(|i| i.rect[2]).sum());
    let bounds = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("whole")).unwrap().rect;
    rt.pointer_move(bounds[0] + 2.0, bounds[1] + 2.0);
    rt.frame(0.01);
    let hovered: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).collect();
    assert_eq!(hovered.len(), 3, "hover recolors split backgrounds in place");
    assert_eq!(hovered.iter().filter(|i| i.params[0] == 1.0).count(), 1, "hover does not extend the ring outside its range");
    assert_eq!(hovered.iter().find(|i| i.params[0] == 1.0).unwrap().rect, ring.rect);
    assert!(hovered.iter().all(|i| i.fill == Color::BLACK.premul(1.0)));
    rt.pointer_move(299.0, 79.0);
    rt.state = Color::WHITE;
    rt.invalidate();
    rt.settle_all();
    rt.frame(0.0);
    let changed = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] == 1.0).unwrap();
    assert_eq!(changed.border, Color::WHITE.premul(1.0), "ring color invalidates cached paint");
    assert_eq!(changed.rect, ring.rect);

    let mut cased = rich("İ xy", vec![Span::new(0, 5).bg(Color::WHITE, 2.0)])
        .span_ring(3, 5, Color::BLACK, 1.0).text_case(TextCase::Lowercase).text.take().unwrap();
    cased.apply_case();
    assert_eq!(cased.content, "i\u{307} xy");
    assert_eq!((cased.cold.rings[0].0, cased.cold.rings[0].1), (4, 6));
    assert_eq!((cased.spans[1].start, cased.spans[1].end), (4, 6));

    fn truncated(_: &(), _: &mut Cx<()>) -> El {
        col().w(60.0).child(rich("prefix middle suffix", vec![Span::new(14, 20).bg(Color::WHITE, 2.0)])
            .w(60.0).truncate_head().span_ring(14, 20, Color::BLACK, 1.0))
    }
    let mut cut = Runtime::new((), truncated, (60.0, 40.0), Env::new(false, 1.0));
    cut.frame(0.0);
    let rings: Vec<_> = cut.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] == 1.0).collect();
    assert_eq!(rings.len(), 1, "head truncation remaps the suffix ring");
    assert!(rings[0].rect[0] >= 0.0 && rings[0].rect[2] <= 64.0);
}

#[test]
fn span_ring_without_background_is_empty_and_reveal_fades_the_chip() {
    use crate::{Cx, El, Env, Runtime, col, rich, text};
    fn plain(_: &(), _: &mut Cx<()>) -> El { text("plain").span_ring(0, 5, Color::BLACK, 1.0) }
    let mut plain = Runtime::new((), plain, (100.0, 40.0), Env::new(false, 1.0));
    plain.frame(0.0);
    assert!(!plain.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] > 0.0));

    fn view(s: &String, _: &mut Cx<String>) -> El {
        col().key("root").streaming(true).child(rich(s, vec![Span::new(0, s.len()).bg(Color::WHITE, 3.0)])
            .key("body").span_ring(0, s.len(), Color::BLACK, 1.0).reveal(0.2))
    }
    let mut rt = Runtime::new("one".to_string(), view, (300.0, 80.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.state.push_str(" two");
    rt.invalidate();
    rt.frame(0.01);
    let initial = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] == 1.0).unwrap().border[3];
    assert!(initial < 0.2, "new chip is not opaque before its final word: {initial}");
    rt.frame(0.11);
    let middle = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] == 1.0).unwrap();
    assert!(middle.border[3] > initial && middle.border[3] < 1.0);
    assert_eq!(middle.border[3], middle.fill[3]);
    rt.frame(1.0);
    assert_eq!(rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] == 1.0).unwrap().border[3], 1.0);
}

#[test]
fn span_ring_draws_inset_border_on_light_page_merges_runs_wraps_and_stays_on_hover() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
    use crate::{Cx, El, Env, Link, LinkPaint, Runtime, col, rich};

    const PAGE: Color = Color { r: 0.96, g: 0.96, b: 0.97, a: 1.0 };
    const FILL: Color = Color { r: 0.95, g: 0.95, b: 0.96, a: 1.0 };
    const HOVER: Color = Color { r: 0.88, g: 0.90, b: 0.96, a: 1.0 };
    const RING: Color = Color { r: 0.12, g: 0.38, b: 0.88, a: 1.0 };

    fn view(alpha: &f32, _: &mut Cx<f32>) -> El {
        let content = " Try  bold code  now";
        let (a, b) = (1, content.find(" now").unwrap());
        let bold_a = content.find("bold").unwrap();
        let code_a = content.find("code").unwrap();
        let spans = vec![
            Span::new(a, b).bg(FILL, 6.0),
            Span::new(bold_a, bold_a + 4).bold(),
            Span::new(code_a, code_a + 4).mono(),
        ];
        col()
            .size(200.0, 44.0)
            .fill(PAGE)
            .padding(8.0)
            .child(
                rich(content, spans)
                    .font(TextStyle::new(14.0, 400.0))
                    .color(Color::BLACK)
                    .opacity(*alpha)
                    .span_ring(a, b, RING, 1.0)
                    .link(Link::new(a..b, "chip").hover(LinkPaint::new().bg(HOVER)))
                    .on_link(|_: &mut f32, _, _| {}),
            )
    }

    let mut rt = Runtime::new(1.0f32, view, (200.0, 44.0), Env::new(false, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let chips: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] > 0.0).copied().collect();
    assert_eq!(chips.len(), 1, "plain, bold and mono runs merge into one ringed chip: {chips:?}");
    let chip = chips[0];
    assert_eq!((chip.radii, chip.params[0]), ([8.0; 4], 2.0), "4 pt radius and 1 pt ring at 2x");
    assert_eq!((chip.fill, chip.border), (FILL.premul(1.0), RING.premul(1.0)));

    // Offscreen GPU readback in a light theme where fill ≈ page colour: the ring is visible
    // at the inset edge while the interior shows the fill.
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (400u32, 88u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, OFFSCREEN_FORMAT_LINEAR);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let out = target.read(&gpu.device);
    let px = |x: usize, y: usize| -> [u8; 4] { out[(y * size.0 as usize + x) * 4..][..4].try_into().unwrap() };

    let [x0, y0, w, h] = chip.rect.map(|v| v as usize);
    let mid_x = x0 + w / 2;
    let mid_y = y0 + h / 2;
    let outside = px(mid_x, y0 - 2);
    let top_ring = px(mid_x, y0 + 1);
    let bot_ring = px(mid_x, y0 + h - 2);
    let left_ring = px(x0 + 1, mid_y);
    // Inside the left padding (past the 2 px ring, before the first glyph): fill ≈ page, not ring.
    let inside_fill = px(x0 + 5, mid_y);
    assert!(outside[0] > 235 && outside[2] > 235 && (outside[0] as i32 - outside[2] as i32).abs() <= 5, "page outside: {outside:?}");
    for (edge, p) in [("top", top_ring), ("bottom", bot_ring), ("left", left_ring)] {
        assert!(
            (p[0] as i32 - 97).abs() <= 2 && (p[1] as i32 - 166).abs() <= 2 && (p[2] as i32 - 241).abs() <= 2 && p[3] == 255,
            "{edge} inset ring pixel is ring-coloured: {p:?}"
        );
    }
    assert!(inside_fill[0] > 230 && inside_fill[2] > 230 && (inside_fill[2] as i32 - inside_fill[0] as i32) < 10, "interior pixel is fill, not ring: {inside_fill:?}");
    // Outside the 8 px rounded corner radius, the corner pixel stays on the page background.
    let corner_out = px(x0, y0);
    assert!(corner_out[0] > 235 && (corner_out[0] as i32 - corner_out[2] as i32).abs() <= 5, "rounded corner cuts outside pixel: {corner_out:?}");

    // A partial-range ring at fractional scale keeps its right edge even though the
    // following unringed background overlaps it by bg_pad.
    fn partial(_: &(), _: &mut Cx<()>) -> El {
        col().fill(PAGE).padding(8.0).child(
            rich("aa ring zz", vec![Span::new(0, 10).bg(FILL, 6.0)])
                .span_ring(3, 7, RING, 1.0),
        )
    }
    let mut partial_rt = Runtime::new((), partial, (200.0, 44.0), Env::new(false, 1.5));
    partial_rt.frame(0.0);
    let partial_chip = partial_rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] > 0.0).unwrap();
    renderer.prepare(&gpu.device, &gpu.queue, &mut partial_rt.text.atlas, &partial_rt.instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    let partial_out = target.read(&gpu.device);
    let x = (partial_chip.rect[0] + partial_chip.rect[2] - 1.0) as usize;
    let y = (partial_chip.rect[1] + partial_chip.rect[3] * 0.5) as usize;
    let edge = &partial_out[(y * size.0 as usize + x) * 4..][..4];
    assert!(edge[2] as i32 - edge[0] as i32 > 50, "fractional right ring survives adjacent fill: {edge:?}");

    // Hover replaces the fill with HOVER while keeping the resting ring on the same rect.
    let link_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("chip")).unwrap();
    rt.pointer_move(link_el.rect[0] + 4.0, link_el.rect[1] + 4.0);
    rt.frame(1.0 / 60.0);
    let hovered = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] > 0.0).unwrap();
    assert_eq!((hovered.rect, hovered.fill, hovered.border, hovered.params[0]), (chip.rect, HOVER.premul(1.0), RING.premul(1.0), 2.0));

    // Fading the text element scales both the fill and the ring border alpha.
    rt.pointer_move(0.0, 0.0);
    rt.state = 0.5;
    rt.invalidate();
    rt.settle_all();
    rt.frame(0.0);
    let faded = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] > 0.0).unwrap();
    assert!((faded.fill[3] - FILL.premul(0.5)[3]).abs() < 1e-3 && (faded.border[3] - RING.premul(0.5)[3]).abs() < 1e-3);

    // Fractional scale (1.5x) and wrapping across lines: each wrapped line gets its own ringed chip.
    fn wrapped(_: &(), _: &mut Cx<()>) -> El {
        let s = "one long ringed link that wraps across lines";
        col().w(90.0).child(
            rich(s, vec![Span::new(4, s.len() - 13).bg(FILL, 3.0)])
                .font(TextStyle::new(14.0, 400.0))
                .span_rings([(4, s.len() - 13, RING, 1.0)]),
        )
    }
    let mut wrap_rt = Runtime::new((), wrapped, (90.0, 120.0), Env::new(false, 1.5));
    wrap_rt.set_srgb_blend(false);
    wrap_rt.frame(0.0);
    let lines: Vec<_> = wrap_rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.params[0] > 0.0).collect();
    assert!(lines.len() >= 2, "wrapped span splits into one ringed rect per line: {lines:?}");
    for d in &lines {
        assert_eq!((d.radii, d.params[0], d.border), ([6.0; 4], 1.5, RING.premul(1.0)));
    }
}

/// Outer underline spans drawn at 2× for `words`, each its own underlined text element side by
/// side in a row; device px `(left, right)`, left to right. Skip-ink may split a word's underline
/// around descenders, so segments are grouped back onto their owning word element.
fn underlines(words: &[&str]) -> Vec<(f32, f32)> {
    use crate::{Cx, El, Env, Runtime};
    #[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
    fn view(s: &Vec<String>, _: &mut Cx<Vec<String>>) -> El {
        let line = crate::oklcha(0.6, 0.15, 260.0, 0.4);
        crate::row().children(s.iter().enumerate().map(|(i, w)| {
            crate::el::rich(w.clone(), vec![Span::new(0, w.len()).underline(line)]).key(format!("w{i}"))
        }))
    }
    let scale = 2.0;
    let mut rt = Runtime::new(words.iter().map(|w| w.to_string()).collect(), view, (600.0, 100.0), Env::new(true, scale));
    rt.frame(0.0);
    let segs: Vec<(f32, f32)> = rt.instances.iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect[3] == 2.0)
        .map(|i| (i.rect[0], i.rect[0] + i.rect[2]))
        .collect();
    let els = rt.elements();
    (0..words.len())
        .filter_map(|i| {
            let key = format!("w{i}");
            let r = els.iter().find(|e| e.key.as_deref() == Some(key.as_str()))?.rect;
            let (x0, x1) = (r[0] * scale, (r[0] + r[2]) * scale);
            let mut span: Option<(f32, f32)> = None;
            for &(l, rr) in &segs {
                let mid = 0.5 * (l + rr);
                if mid >= x0 && mid <= x1 {
                    span = Some(span.map_or((l, rr), |(lo, hi)| (lo.min(l), hi.max(rr))));
                }
            }
            span
        })
        .collect()
}

/// A link flowed a word an element underlines as one line: each word's line
/// meets the next one's at the space, with no gap where an element's width rounds up (t942).
#[test]
fn underlined_words_in_a_row_meet_without_gaps() {
    let lines = underlines(&["Watch ", "Kaizen ", "× ", "OpenCode ", "(4:12, ", "1080p60) ", "→"]);
    assert_eq!(lines.len(), 7, "{lines:?}");
    for w in lines.windows(2) {
        assert_eq!(w[0].1, w[1].0, "each line meets the next: {lines:?}");
    }
}

/// Ringless inline code pill backgrounds (`Span::bg` with `ring: None`) fade in locked sync
/// with their glyphs under `El::reveal` instead of painting at full opacity on frame 0 before
/// the words inside them fade in.
#[test]
fn ringless_inline_code_pill_fades_with_streaming_word_reveal() {
    use crate::el::{col, rich};
    use crate::{Color, Cx, El, Env, Runtime};

    const PILL: Color = Color { r: 0.25, g: 0.25, b: 0.28, a: 1.0 };
    fn view(src: &String, _: &mut Cx<String>) -> El {
        let mut spans = Vec::new();
        if let Some(i) = src.find("invalid duration") {
            spans.push(Span::new(i, i + "invalid duration".len()).mono().bg(PILL, 4.0));
        }
        col().w(360.0).child(rich(src.clone(), spans).wrap().w_full().reveal(0.20))
    }

    let mut rt = Runtime::new("prefix words ".to_owned(), view, (360.0, 120.0), Env::new(true, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    for _ in 0..30 {
        rt.frame(1.0 / 120.0);
    }

    // Append multi-word inline code span; at dt = 0 the newly queued words start at alpha == 0.
    rt.update(|s, _| s.push_str("fell into the invalid duration throw"));
    rt.frame(0.0);
    let pill_alpha_t0 = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.radii[0] > 0.0)
        .map_or(0.0, |i| i.fill[3]);
    assert!(
        pill_alpha_t0 < 0.05,
        "ringless inline code pill must start near 0 alpha before its words fade in, got {pill_alpha_t0}"
    );

    // Mid-fade: pill alpha is strictly between 0 and 1.
    for _ in 0..10 {
        rt.frame(1.0 / 120.0);
    }
    let pill_alpha_mid = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.radii[0] > 0.0)
        .expect("pill rect mounted mid-fade")
        .fill[3];
    assert!(
        pill_alpha_mid > pill_alpha_t0 && pill_alpha_mid < 0.98,
        "ringless inline code pill must ramp smoothly during word_fade, got {pill_alpha_mid}"
    );

    // Settled: reaches full alpha 1.0.
    for _ in 0..40 {
        rt.frame(1.0 / 120.0);
    }
    let pill_alpha_end = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.radii[0] > 0.0)
        .expect("pill rect present at rest")
        .fill[3];
    assert!((pill_alpha_end - 1.0).abs() < 1e-3, "settled pill must reach 1.0 alpha, got {pill_alpha_end}");
}

/// Multi-paragraph (`El::by_line`, `TextFlow::Paragraphs`) streaming reveal remaps `PillIcon.start`
/// to full-content byte offsets so paragraph 2+ pill icons fade with their own words instead of
/// reading paragraph 1's settled byte offset, and wrapped multi-line link hover decorations clamp
/// `byte` per visual line.
#[test]
fn multi_paragraph_reveal_remaps_pill_icon_start_and_wrapped_link_decos() {
    use crate::el::{PillStyle, col, text};
    use crate::text::{Icon, Link, LinkPaint};
    use crate::{Color, Cx, El, Env, Runtime};

    static CHECK_ICON: Icon = Icon {
        name: "para-pill-check",
        view: 16.0,
        body: r#"<path d="M3 8l3 3 7-7" stroke="currentColor" stroke-width="2" fill="none"/>"#,
    };
    const ICON_FG: Color = Color { r: 0.12, g: 0.88, b: 0.52, a: 1.0 };
    const CHIP_BG: Color = Color { r: 0.22, g: 0.24, b: 0.30, a: 1.0 };

    fn para_view(src: &String, _: &mut Cx<String>) -> El {
        let mut t = text(src.clone()).w_full().wrap().by_line().reveal(0.24);
        for tag in ["@foo", "@bar"] {
            if let Some(i) = src.find(tag) {
                t = t.pill(i..i + tag.len(), PillStyle::new().icon(&CHECK_ICON).bg(CHIP_BG).fg(ICON_FG));
            }
        }
        col().w(320.0).child(t)
    }

    // Both paragraphs put the pill at piece-local byte offset 7 ("Para 1 @foo" / "Para 2 @bar").
    let mut rt = Runtime::new("Para 1 @foo\n".to_owned(), para_view, (320.0, 140.0), Env::new(true, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    for _ in 0..40 {
        rt.frame(1.0 / 120.0);
    }

    // Find the unique atlas UV slot of `CHECK_ICON` from paragraph 1's settled square icon quad.
    let icon_uv = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.rect[2] == i.rect[3] && i.rect[2] >= 16.0)
        .map(|i| (i.uv[0], i.uv[1], i.params[2]))
        .expect("paragraph 1 pill icon mounted");
    let icon_alphas = |rt: &Runtime<String>| -> Vec<f32> {
        let mut icons: Vec<(f32, f32)> = rt
            .instances
            .iter()
            .filter(|i| {
                i.kind() == Some(crate::render::Kind::Glyph)
                    && (i.uv[0] - icon_uv.0).abs() <= 1.5
                    && (i.uv[1] - icon_uv.1).abs() <= 1.5
                    && i.params[2] == icon_uv.2
            })
            .map(|i| (i.rect[1], i.fill[3]))
            .collect();
        icons.sort_by(|a, b| a.0.total_cmp(&b.0));
        icons.into_iter().map(|(_, a)| a).collect()
    };
    let settled_p1 = icon_alphas(&rt);
    assert_eq!(settled_p1.len(), 1);
    assert!((settled_p1[0] - 1.0).abs() < 1e-3);

    // Append paragraph 2 with @bar at identical piece-local start=7 (full-content start=19).
    rt.update(|s, _| s.push_str("Para 2 @bar"));
    rt.frame(0.0);
    let t0 = icon_alphas(&rt);
    assert_eq!(t0.len(), 2, "both paragraph pill icons emit quads: {t0:?}");
    assert!((t0[0] - 1.0).abs() < 1e-3, "paragraph 1 icon stays at 1.0, got {}", t0[0]);
    assert!(t0[1] < 0.05, "paragraph 2 icon must start near 0.0 (not read para 1 byte 7), got {}", t0[1]);

    for _ in 0..10 {
        rt.frame(1.0 / 120.0);
    }
    let mid = icon_alphas(&rt);
    assert!(mid[1] > 0.08 && mid[1] < 0.98, "paragraph 2 icon must ramp smoothly mid-reveal, got {}", mid[1]);

    for _ in 0..50 {
        rt.frame(1.0 / 120.0);
    }
    let end = icon_alphas(&rt);
    assert!((end[0] - 1.0).abs() < 1e-3 && (end[1] - 1.0).abs() < 1e-3, "both settle to 1.0: {end:?}");

    // Wrapped multi-line hovered link clamps hover underline/background byte to each visual line.
    const HOVER_UL: Color = Color { r: 0.95, g: 0.35, b: 0.25, a: 1.0 };
    const HOVER_BG: Color = Color { r: 0.20, g: 0.50, b: 0.90, a: 1.0 };
    fn link_view(src: &String, _: &mut Cx<String>) -> El {
        let mut t = text(src.clone()).key("lnk").w(150.0).wrap().selectable(true).reveal(0.30);
        if let Some(i) = src.find("alpha") {
            let paint = LinkPaint::new().bg(HOVER_BG).underline(HOVER_UL);
            t = t.link(Link::new(i..src.len(), "wrapped").hover(paint)).on_link(|_: &mut String, _, _| {});
        }
        col().w(180.0).child(t)
    }

    let mut lrt = Runtime::new("Lead: ".to_owned(), link_view, (180.0, 140.0), Env::new(true, 1.0));
    lrt.set_srgb_blend(false);
    lrt.frame(0.0);
    for _ in 0..30 {
        lrt.frame(1.0 / 120.0);
    }
    lrt.update(|s, _| s.push_str("alpha bravo charlie delta echo foxtrot golf"));
    lrt.frame(0.0);
    let (lx, ly) = lrt.find("wrapped").expect("wrapped link mounted");
    lrt.pointer_move(lx, ly);
    // Step far enough into the staggered word-reveal chain that line 1's words are fading in
    // while line 2's trailing word is still queued behind them.
    let mut saw_line1_ahead = false;
    for _ in 0..45 {
        lrt.frame(1.0 / 120.0);
        let mut uls: Vec<(f32, f32)> = lrt
            .instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.radii[0] == 0.0 && i.rect[3] <= 2.0)
            .map(|i| (i.rect[1], i.fill[3]))
            .collect();
        uls.sort_by(|a, b| a.0.total_cmp(&b.0));
        if uls.len() >= 2 && uls[0].1 > uls.last().unwrap().1 + 0.15 {
            saw_line1_ahead = true;
            break;
        }
    }
    assert!(
        saw_line1_ahead,
        "wrapped hovered link line 1 underline must fade with line 1's end byte ahead of line 2's end byte"
    );
}
