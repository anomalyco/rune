//! `El::truncate_fade` fades a label only when it runs past its box, wherever the box lands.

use super::*;
use crate::{Cx, El, Env, TextStyle, el, row, text};

/// (zoom, offset before the label, label, room after it)
type S = (f32, f32, &'static str, f32);

fn view(s: &S, _: &mut Cx<S>) -> El {
    let (zoom, offset, label, room) = *s;
    el().w(400.0 / zoom).h(60.0 / zoom).scale(zoom).child(
        row().w(400.0 / zoom).child(el().w(offset).h(1.0)).child(
            el().max_w(room).child(text(label).key("label").font(TextStyle::new(13.0, 500.0)).truncate_fade().shrink()),
        ),
    )
}

/// The widest right-edge fade on the label's glyphs, in device px.
fn fade<T>(rt: &Runtime<T>) -> f32 {
    rt.instances.iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
        .map(|i| crate::render::unpack_fade(i.fade).0[2])
        .fold(0.0, f32::max)
}

#[test]
fn a_label_that_fits_never_fades_wherever_it_lands() {
    let mut faded = Vec::new();
    for scale in [1.0, 2.0] {
        for zoom in [1.0, 1.1, 1.25, 1.3, 1.5, 1.6] {
            for label in ["Skill, Shell", "Read, Grep", "Shell"] {
                for k in 0..40 {
                    let offset = 30.0 + k as f32 * 0.137;
                    let mut rt = Runtime::new((zoom, offset, label, 300.0), view, (400.0, 60.0), Env::new(true, scale));
                    rt.frame(0.0);
                    let f = fade(&rt);
                    if f > 0.0 {
                        faded.push(format!("{scale}x, zoom {zoom}, {label:?} after {offset}: fades {f} px"));
                    }
                }
            }
        }
    }
    assert!(faded.is_empty(), "{} labels with room faded: {faded:#?}", faded.len());
}

#[test]
fn a_label_cut_short_still_fades() {
    for scale in [1.0, 2.0] {
        for zoom in [1.0, 1.3] {
            let mut rt = Runtime::new((zoom, 30.0, "Skill, Shell", 40.0), view, (400.0, 60.0), Env::new(true, scale));
            rt.frame(0.0);
            assert!(fade(&rt) > 0.0, "{scale}x, zoom {zoom}");
        }
    }
}

/// A label in a row that springs to its new layout (`El::animate_layout`).
fn growing(label: &&'static str, _: &mut Cx<&'static str>) -> El {
    row().w(400.0).h(40.0).child(
        text(*label).key("label").font(TextStyle::new(13.0, 500.0)).truncate_fade().shrink().animate_layout(),
    )
}

#[test]
fn a_label_that_fits_its_layout_never_fades_while_its_box_grows_to_it() {
    for scale in [1.0, 2.0] {
        let mut rt = Runtime::new("Read", growing, (400.0, 40.0), Env::new(true, scale));
        for _ in 0..60 { rt.frame(1.0 / 60.0); }
        rt.update(|s, _| *s = "Read, Shell");
        let mut grew = false;
        for f in 0..60 {
            rt.frame(1.0 / 120.0);
            let label = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("label")).unwrap();
            grew |= label.rect[2] + 1.0 < label.target[2];
            assert_eq!(fade(&rt), 0.0, "{scale}x frame {f}: drawn {:?}, laid out {:?}", label.rect, label.target);
            let right = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
                .map(|i| i.clip[2] - (i.rect[0] + i.rect[2])).fold(f32::MAX, f32::min);
            assert!(right >= -1.0, "{scale}x frame {f}: a glyph ends {} px past its clip", -right);
        }
        assert!(grew, "{scale}x: the box should spring wider over frames");
    }
}

const FRACTIONAL_SCALES: [f32; 8] = [1.0, 1.1, 1.15, 1.25, 1.33, 1.5, 1.75, 2.0];
const FRACTIONAL_Y_PX: [f32; 6] = [0.0, 0.25, 0.4, 0.5, 0.6, 0.75];

/// Every glyph quad's vertical extent `[rect[1], rect[1] + rect[3]]` lies inside its clip rect so
/// `clip.wgsl`'s `ramp(d, 0.0) = clamp(d + 0.5, 0.0, 1.0)` yields full `1.0` coverage on both top
/// ascender and bottom descender AA pixel rows.
fn assert_glyphs_unclipped_vertically<T>(rt: &Runtime<T>, outer_y: [f32; 2], ctx: &str) {
    let glyphs: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect();
    assert!(!glyphs.is_empty(), "{ctx}: expected painted glyphs");
    for g in glyphs {
        assert_eq!(g.clip[1], outer_y[0], "{ctx}: top clip {:?} narrowed from outer {outer_y:?}", g.clip);
        assert_eq!(g.clip[3], outer_y[1], "{ctx}: bottom clip {:?} narrowed from outer {outer_y:?}", g.clip);
        let gy0 = g.rect[1];
        let gy1 = g.rect[1] + g.rect[3];
        assert!(g.clip[1] <= gy0, "{ctx}: ascender row shaved: clip_top={} > glyph_top={gy0}", g.clip[1]);
        assert!(g.clip[3] >= gy1, "{ctx}: descender row shaved: clip_bot={} < glyph_bot={gy1}", g.clip[3]);
    }
}

#[test]
fn truncate_and_truncate_fade_never_clip_ascenders_or_descenders_vertically_across_scales() {
    use crate::{Color, col};

    #[derive(Clone, Copy)]
    struct Case {
        label: &'static str,
        size: f32,
        lh: f32,
        box_w: f32,
        btn_h: f32,
        y_off_pt: f32,
        py: f32,
        fade: bool,
    }
    fn case_view(c: &Case, _: &mut Cx<Case>) -> El {
        let style = TextStyle::new(c.size, 400.0).lh(c.lh);
        let t = text(c.label).key("lbl").font(style).color(Color::WHITE).w(c.box_w).py(c.py);
        let t = if c.fade { t.truncate_fade() } else { t.truncate() };
        col().w(320.0).h(120.0).child(el().h(c.y_off_pt)).child(row().w(300.0).h(c.btn_h).center_y().child(t))
    }

    let (vp_w, vp_h) = (320.0, 120.0);
    let outer_y = [crate::render::NO_CLIP[1], crate::render::NO_CLIP[3]];
    for &scale in &FRACTIONAL_SCALES {
        for &y_px in &FRACTIONAL_Y_PX {
            // Exact opencode-rune#2537 geometry (13/16 inside a 28 pt centered button -> 7.5 px at
            // 1.25×), tight 11/11 badge, and padded text leaf with py(2.0).
            for (size, lh, btn_h, py) in [(13.0, 16.0, 28.0, 0.0), (11.0, 11.0, 20.0, 0.0), (13.0, 16.0, 28.0, 2.0)] {
                for fade in [false, true] {
                    // Both non-overflowing (260 pt) and horizontally overflowing (48 pt).
                    for (label, box_w, expect_overflow) in [
                        ("gyqpj ÅÉÎ", 260.0, false),
                        ("gyqpj ÅÉÎ long label that overflows horizontally", 48.0, true),
                    ] {
                        let c = Case { label, size, lh, box_w, btn_h, y_off_pt: 20.0 + y_px / scale, py, fade };
                        let mut rt = Runtime::new(c, case_view, (vp_w, vp_h), Env::new(true, scale));
                        rt.frame(0.0);
                        let tag = format!("scale={scale} y_px={y_px} {size}/{lh} py={py} fade={fade} over={expect_overflow}");
                        assert_glyphs_unclipped_vertically(&rt, outer_y, &tag);
                        if fade && !expect_overflow {
                            assert_eq!(fade_right(&rt), 0.0, "{tag}: fitting truncate_fade must not fade");
                            for g in rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
                                assert_eq!(g.clip, crate::render::NO_CLIP, "{tag}: fitting truncate_fade keeps outer clip");
                            }
                        } else if fade && expect_overflow {
                            assert!(fade_right(&rt) > 0.0, "{tag}: overflowing truncate_fade must still fade");
                            let lbl = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("lbl")).unwrap();
                            let right_px = (lbl.rect[0] + lbl.rect[2]) * scale;
                            for g in rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
                                assert!(g.clip[2] <= right_px + 0.5, "{tag}: horizontal clip {:?} escaped {right_px}", g.clip);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn fade_right<T>(rt: &Runtime<T>) -> f32 {
    fade(rt)
}

#[test]
fn truncate_fade_still_respects_explicit_ancestor_vertical_clip_and_rtl_fade() {
    use crate::{Color, Direction, col};

    // Explicit parent clip bounds overflowing text vertically as expected.
    let mut rt = Runtime::new(
        (),
        |_, _| {
            col().size(240.0, 120.0).padding(16.0).child(
                row().w(100.0).h(24.0).clip_soft(0.0).child(
                    text("gyqpj long overflowing label inside parent clip")
                        .font(TextStyle::new(13.0, 400.0).lh(16.0))
                        .color(Color::WHITE)
                        .w(80.0)
                        .truncate_fade(),
                ),
            )
        },
        (240.0, 120.0),
        Env::new(true, 1.25),
    );
    rt.frame(0.0);
    for g in rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
        assert_eq!((g.clip[1], g.clip[3]), (20.0, 50.0), "inherits parent vertical clip [16..40]*1.25: {:?}", g.clip);
        assert!(g.clip[2] <= (16.0 + 80.0) * 1.25 + 0.5, "still clips horizontally: {:?}", g.clip);
    }

    // RTL overflowing truncate_fade fades on the left while leaving vertical bounds on the viewport clip.
    let mut rtl = Runtime::new(
        (),
        |_, _| {
            col().size(240.0, 80.0).padding(16.0).child(
                text("مرحبا بالعالم في شريط التبويبات الطويل جدا")
                    .dir(Direction::Auto)
                    .font(TextStyle::new(13.0, 400.0).lh(16.0))
                    .color(Color::WHITE)
                    .w(60.0)
                    .truncate_fade(),
            )
        },
        (240.0, 80.0),
        Env::new(true, 1.25),
    );
    rtl.frame(0.0);
    let left_fade = rtl.instances.iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
        .map(|i| crate::render::unpack_fade(i.fade).0[0])
        .fold(0.0f32, f32::max);
    assert!(left_fade > 0.0, "RTL overflowing truncate_fade must fade on the left");
    assert_glyphs_unclipped_vertically(&rtl, [crate::render::NO_CLIP[1], crate::render::NO_CLIP[3]], "RTL overflowing truncate_fade");

    // Zero-height truncate_fade hides its glyphs (matching live_text for h(0) collapsing boxes).
    let mut zero_h = Runtime::new(
        (),
        |_, _| {
            col().size(240.0, 80.0).child(
                text("hidden")
                    .font(TextStyle::new(13.0, 400.0).lh(16.0))
                    .color(Color::WHITE)
                    .w(120.0)
                    .h(0.0)
                    .truncate_fade(),
            )
        },
        (240.0, 80.0),
        Env::new(true, 1.25),
    );
    zero_h.frame(0.0);
    assert_eq!(
        zero_h.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count(),
        0,
        "zero-height truncate_fade must emit no glyphs",
    );
}

#[test]
fn live_text_skips_vertical_clip_when_fitting_and_clips_multiline_overflow() {
    use crate::{Color, LiveText, col};

    struct S {
        single: LiveText,
        fade: LiveText,
        wrapped: LiveText,
        clamped: LiveText,
        zero_h: LiveText,
    }
    fn live_view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(13.0, 400.0).lh(16.0);
        col().size(320.0, 260.0).padding(10.0).gap(12.0)
            .child(text("init").key("single").font(st).color(Color::WHITE).w(60.0).h(16.0).live_text(&s.single))
            .child(text("init").key("fade").font(st).color(Color::WHITE).w(60.0).h(16.0).truncate_fade().live_text(&s.fade))
            .child(text("init").key("wrapped").font(st).color(Color::WHITE).w(90.0).h(32.0).wrap().live_text(&s.wrapped))
            .child(text("init").key("clamped").font(st).color(Color::WHITE).w(90.0).h(32.0).max_lines(2).live_text(&s.clamped))
            .child(text("init").key("zero_h").font(st).color(Color::WHITE).w(90.0).h(0.0).live_text(&s.zero_h))
    }

    let scale = 1.25;
    let outer_y = [crate::render::NO_CLIP[1], crate::render::NO_CLIP[3]];
    let state = S {
        single: LiveText::new("gyqpj ÅÉÎ overflowing horizontally"),
        fade: LiveText::new("gyqpj ÅÉÎ overflowing horizontally"),
        wrapped: LiveText::new("gyqpj short"),
        clamped: LiveText::new("one two three four five six seven eight nine gyqpj"),
        zero_h: LiveText::new("hidden"),
    };
    let mut rt = Runtime::new(state, live_view, (320.0, 260.0), Env::new(true, scale));
    rt.frame(0.0);

    let glyphs_near = |rt: &Runtime<S>, key: &str| -> Vec<crate::render::Instance> {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        let (y0, y1) = (r[1] * scale - 6.0, (r[1] + r[3]) * scale + 6.0);
        rt.instances.iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && {
                let cy = i.rect[1] + i.rect[3] * 0.5;
                cy >= y0 && cy <= y1
            })
            .copied()
            .collect()
    };

    // Single-line overflowing live_text, fade live_text, fitting wrapped live_text, and
    // elided max_lines(2) live_text all leave vertical clip unclipped at outer_y.
    for key in ["single", "fade", "wrapped", "clamped"] {
        let gs = glyphs_near(&rt, key);
        assert!(!gs.is_empty(), "{key}: expected glyphs");
        for g in &gs {
            assert_eq!([g.clip[1], g.clip[3]], outer_y, "{key}: unexpected vertical clip {:?}", g.clip);
        }
    }
    for key in ["single", "fade"] {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
        let right_px = (r[0] + r[2]) * scale;
        for g in glyphs_near(&rt, key) {
            assert!(g.clip[2] <= right_px + 0.5, "{key}: overflowing single-line live_text escaped {right_px}: {:?}", g.clip);
        }
    }
    // Zero-height live_text emits zero glyphs.
    assert!(glyphs_near(&rt, "zero_h").is_empty(), "zero-height live_text must emit no glyphs");

    // Multi-line wrapped live_text overflowing its 32 pt box DOES clip vertically to its box.
    rt.state.wrapped.set("line one gyqpj line two gyqpj line three gyqpj line four gyqpj line five");
    rt.frame(1.0 / 60.0);
    let wr = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("wrapped")).unwrap().rect;
    let wgs = glyphs_near(&rt, "wrapped");
    assert!(!wgs.is_empty());
    for g in &wgs {
        assert!(g.clip[3] <= (wr[1] + wr[3]) * scale + 0.5, "overflowing wrapped live_text must clip vertically: {:?}", g.clip);
    }

    // Embedded newline overflowing a single-line live_text box also clips vertically.
    rt.state.single.set("first line
second line
third line");
    rt.frame(2.0 / 60.0);
    let sr = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("single")).unwrap().rect;
    let sgs = glyphs_near(&rt, "single");
    assert!(!sgs.is_empty());
    for g in &sgs {
        assert!(g.clip[3] <= (sr[1] + sr[3]) * scale + 0.5, "multi-line newline live_text must clip vertically: {:?}", g.clip);
    }
}

#[test]
fn single_line_text_input_and_placeholder_never_shave_descenders_and_ignore_truncate_fade() {
    use crate::{Color, TextEdit, col, text_input};

    // Builder guard: text_input ignores truncate_fade / truncate_fade_width like truncate().
    let probe = TextEdit::new("hello");
    let guarded = text_input(&probe, TextStyle::new(13.0, 400.0).lh(16.0)).single_line().truncate_fade();
    assert!(!guarded.text.as_ref().unwrap().truncate_fade, "text_input must ignore truncate_fade");

    struct S {
        edit: TextEdit,
        placeholder: &'static str,
        box_w: f32,
        y_off_pt: f32,
    }
    fn field_view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(13.0, 400.0).lh(16.0);
        col().size(320.0, 120.0).child(el().h(s.y_off_pt)).child(
            text_input(&s.edit, st)
                .key("inp")
                .single_line()
                .truncate_fade()
                .w(s.box_w)
                .color(Color::WHITE)
                .placeholder(s.placeholder, Color::WHITE.alpha(0.5)),
        )
    }

    let outer_y = [crate::render::NO_CLIP[1], crate::render::NO_CLIP[3]];
    for &scale in &[1.0, 1.1, 1.25, 1.5] {
        for &y_px in &FRACTIONAL_Y_PX {
            for (entered, placeholder, box_w, expect_x_clip) in [
                ("", "Ask anything gyqpj ÅÉÎ", 260.0, false),
                ("", "Ask anything gyqpj ÅÉÎ very long overflowing placeholder text", 64.0, true),
                ("gyqpj ÅÉÎ", "Ask anything", 260.0, false),
                ("gyqpj ÅÉÎ very long overflowing entered field value text", "Ask anything", 64.0, true),
            ] {
                let s = S { edit: TextEdit::new(entered), placeholder, box_w, y_off_pt: 20.0 + y_px / scale };
                let mut rt = Runtime::new(s, field_view, (320.0, 120.0), Env::new(true, scale));
                rt.frame(0.0);
                let tag = format!("scale={scale} y_px={y_px} entered={entered:?} w={box_w}");
                assert_glyphs_unclipped_vertically(&rt, outer_y, &tag);
                if expect_x_clip {
                    let inp = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("inp")).unwrap();
                    let right_px = (inp.rect[0] + inp.rect[2]) * scale;
                    for g in rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)) {
                        assert!(g.clip[2] <= right_px + 0.5, "{tag}: overflowing field escaped {right_px}: {:?}", g.clip);
                    }
                }
            }
        }
    }
}

#[test]
fn max_lines_2_hides_line_3_without_shaving_line_2_descenders() {
    use crate::{Color, col};

    const BODY: &str = "first line words second line gyqpj ÅÉÎ third line hidden fourth line hidden fifth line";
    for &scale in &[1.0, 1.1, 1.25, 1.5, 1.75, 2.0] {
        for &y_px in &FRACTIONAL_Y_PX {
            let y_off = 20.0 + y_px / scale;
            let mut rt = Runtime::new(
                y_off,
                |y, _| {
                    col().size(260.0, 160.0).child(el().h(*y)).child(
                        text(BODY)
                            .key("clamped")
                            .font(TextStyle::new(13.0, 400.0).lh(16.0))
                            .color(Color::WHITE)
                            .w(110.0)
                            .max_lines(2),
                    )
                },
                (260.0, 160.0),
                Env::new(true, scale),
            );
            rt.frame(0.0);
            let node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("clamped")).unwrap();
            let layout = node.text_layout().and_then(crate::text::TextLayout::single).unwrap();
            assert_eq!(layout.len(), 2, "scale={scale} y_px={y_px}: line 3+ must be elided");
            assert!(node.elided.is_some(), "scale={scale} y_px={y_px}: expected elision");
            assert_glyphs_unclipped_vertically(&rt, [crate::render::NO_CLIP[1], crate::render::NO_CLIP[3]], &format!("max_lines(2) scale={scale} y_px={y_px}"));
        }
    }
}

#[test]
fn grid_row_text_leaves_vertical_bounds_on_outer_clip() {
    use std::rc::Rc;
    use crate::{GridRow, col, grid};

    for &scale in &[1.0, 1.25, 1.5] {
        let style = TextStyle::new(13.0, 400.0).lh(16.0);
        let rows = vec![
            Rc::new(GridRow::new("gyqpj ÅÉÎ", vec![], style)),
            Rc::new(GridRow::new("gyqpj ÅÉÎ overflowing terminal row text past 10 cols", vec![], style)),
        ];
        let mut rt = Runtime::new(
            rows,
            |rows, _| col().size(240.0, 120.0).pt(16.4).child(grid(10, 8.0, 16.0, rows.clone()).w(80.0).h(32.0)),
            (240.0, 120.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        assert_glyphs_unclipped_vertically(&rt, [crate::render::NO_CLIP[1], crate::render::NO_CLIP[3]], &format!("grid scale={scale}"));
        let clipped_x = rt.instances.iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
            .any(|i| i.clip[2] <= 80.0 * scale + 0.5);
        assert!(clipped_x, "scale={scale}: overflowing grid row must still clip horizontally");
    }
}

#[test]
fn gpu_truncate_fade_and_live_text_match_unclipped_reference_vertically() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
    use crate::{Color, LiveText, col};

    let Some(gpu) = Gpu::test_headless() else { return };
    #[derive(Clone, Copy)]
    enum Mode { Plain, PlainLong, Truncate, FadeFit, FadeOverflow, LiveFit }

    const LONG: &str = "gyqpj ÅÉÎ trailing overflow text that must fade far to the right";

    fn render_mode(gpu: &Gpu, mode: Mode, scale: f32, size: f32, lh: f32, y_px: f32) -> (u32, u32, Vec<u8>) {
        let (vp_w, vp_h) = (260.0, 80.0);
        let px_w = (vp_w * scale).round() as u32;
        let px_h = (vp_h * scale).round() as u32;
        let live = LiveText::new("gyqpj ÅÉÎ");
        let y_off = 16.0 + y_px / scale;
        let mut rt = Runtime::new(
            (mode, live, size, lh, y_off),
            |(m, live, sz, lh, y_off), _| {
                let st = TextStyle::new(*sz, 400.0).lh(*lh);
                let label = match m {
                    Mode::PlainLong | Mode::FadeOverflow => LONG,
                    _ => "gyqpj ÅÉÎ",
                };
                let t = text(label).font(st).color(Color::WHITE);
                let t = match m {
                    Mode::Plain => t.w(220.0),
                    Mode::PlainLong => t.w(140.0),
                    Mode::Truncate => t.w(220.0).truncate(),
                    Mode::FadeFit => t.w(220.0).truncate_fade(),
                    Mode::FadeOverflow => t.w(140.0).truncate_fade(),
                    Mode::LiveFit => t.w(220.0).live_text(live),
                };
                col().size(260.0, 80.0).pl(12.0).child(el().h(*y_off)).child(row().w(240.0).h(28.0).center_y().child(t))
            },
            (vp_w, vp_h),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, px_w, px_h);
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (px_w, px_h));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0; 4]);
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        (px_w, px_h, target.read(&gpu.device))
    }

    for &scale in &[1.1, 1.25, 1.5] {
        for (size, lh) in [(13.0, 16.0), (11.0, 11.0)] {
            for &y_px in &[0.0, 0.5] {
                let (w, h, ref_px) = render_mode(&gpu, Mode::Plain, scale, size, lh, y_px);
                assert!(ref_px.chunks_exact(4).any(|p| p[3] > 0), "reference must draw ink");
                for mode in [Mode::Truncate, Mode::FadeFit, Mode::LiveFit] {
                    let (_, _, got) = render_mode(&gpu, mode, scale, size, lh, y_px);
                    assert_eq!(got, ref_px, "scale={scale} {size}/{lh} y_px={y_px}: fitting text must match unclipped reference pixel-for-pixel");
                }
                // For horizontally overflowing truncate_fade, columns clear of the left ClearType apron
                // and clear of the right 1.5 em fade ramp must match the unclipped reference on every row y.
                let (_, _, ref_long) = render_mode(&gpu, Mode::PlainLong, scale, size, lh, y_px);
                let (_, _, over_px) = render_mode(&gpu, Mode::FadeOverflow, scale, size, lh, y_px);
                let x_start = ((12.0 * scale).ceil() as u32 + 2).min(w);
                let x_end = (((12.0 + 140.0 - 1.5 * size - 4.0) * scale).floor() as u32).min(w);
                for y in 0..h {
                    for x in x_start..x_end {
                        let at = ((y * w + x) * 4) as usize;
                        assert_eq!(
                            &over_px[at..at + 4],
                            &ref_long[at..at + 4],
                            "scale={scale} {size}/{lh} y_px={y_px} ({x},{y}): overflowing truncate_fade shaved vertical ink",
                        );
                    }
                }
                // Past the right edge of the 140 pt box, overflowing truncate_fade must clip to 0.
                let x_past = (((12.0 + 140.0) * scale).ceil() as u32 + 2).min(w);
                for y in 0..h {
                    for x in x_past..w {
                        assert_eq!(over_px[((y * w + x) * 4 + 3) as usize], 0, "scale={scale} {size}/{lh} ({x},{y}): leaked past box right edge");
                    }
                }
            }
        }
    }
}

#[test]
fn single_line_truncation_collapses_all_hard_breaks_to_one_line() {
    use crate::text::TextLayout;
    use crate::{Color, MiddleTruncate, col};

    #[derive(Clone, Copy)]
    enum Mode { End, Middle, MiddleWith, Head, Fade, FadeWidth }

    let st = TextStyle::new(14.0, 400.0).lh(20.0);
    let modes = [
        Mode::End,
        Mode::Middle,
        Mode::MiddleWith,
        Mode::Head,
        Mode::Fade,
        Mode::FadeWidth,
    ];
    let samples = [
        "First line\n\nSecond line that is longer than the tab\n\nThird line",
        "alpha\nbeta",
        "alpha\r\nbeta",
        "alpha\rbeta",
        "alpha\x0Bbeta",
        "alpha\x0Cbeta",
        "alpha\u{0085}beta",
        "alpha\u{2028}beta",
        "alpha\u{2029}beta",
        "\nHello\r\n",
        "\r\n\n",
    ];
    for sample in samples {
        for mode in modes {
            let mut rt = Runtime::new(
                (sample, mode, st),
                |(s, m, st), _| {
                    let t = text(*s).key("t").font(*st).color(Color::WHITE).w(180.0);
                    let t = match m {
                        Mode::End => t.truncate(),
                        Mode::Middle => t.truncate_middle(),
                        Mode::MiddleWith => t.truncate_middle_with(MiddleTruncate::tail(4)),
                        Mode::Head => t.truncate_head(),
                        Mode::Fade => t.truncate_fade(),
                        Mode::FadeWidth => t.truncate_fade_width(2.0),
                    };
                    col().size(300.0, 120.0).child(t)
                },
                (300.0, 120.0),
                Env::new(true, 2.0),
            );
            rt.frame(0.0);
            let idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("t")).unwrap();
            let n = rt.tree.node(idx);
            if sample == "\r\n\n" {
                assert_eq!(n.text().unwrap().content_str(), "");
                if let Some(laid) = n.text_layout().and_then(TextLayout::single) {
                    assert!(laid.len() <= 1, "all-break laid out {} lines", laid.len());
                }
            } else {
                let laid = n.text_layout().and_then(TextLayout::single).unwrap();
                assert_eq!(laid.len(), 1, "sample={sample:?} laid out {} lines", laid.len());
                if sample == "\nHello\r\n" {
                    assert_eq!(n.text().unwrap().content_str(), "Hello");
                }
            }
            let r = rt.core().node_target(idx);
            assert!(r[3] - r[1] <= 20.5, "sample={sample:?} height {} exceeded single line", r[3] - r[1]);
        }
    }
}

#[test]
fn truncate_without_hard_breaks_keeps_zero_text_cold() {
    use crate::col;

    let st = TextStyle::new(13.0, 400.0).lh(18.0);
    for sample in ["plain label", "non\u{00A0}breaking", "already…elided", "\u{2066}iso\u{2069}"] {
        let mut rt = Runtime::new(
            (sample, st),
            |(s, st), _| {
                col()
                    .size(260.0, 80.0)
                    .child(text(*s).key("t").font(*st).w(120.0).truncate())
                    .child(text(*s).key("f").font(*st).w(120.0).truncate_fade())
            },
            (260.0, 80.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        for key in ["t", "f"] {
            let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
            assert!(
                n.text().unwrap().cold.get().is_none(),
                "{key} unexpectedly allocated TextCold for {sample:?}",
            );
        }
    }
}

#[test]
fn truncate_hard_break_ordering_with_wrap_nowrap_max_lines_and_case() {
    use crate::text::TextLayout;
    use crate::{TextCase, col};

    let st = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut rt = Runtime::new(
        st,
        |st, _| {
            col()
                .size(320.0, 320.0)
                .child(text("a\nb\nc").key("ml_then_t").font(*st).w(200.0).max_lines(2).truncate())
                .child(text("a\nb\nc").key("t_then_ml").font(*st).w(200.0).truncate().max_lines(2))
                .child(text("a\nb\nc").key("t_then_wrap").font(*st).w(200.0).truncate().wrap())
                .child(text("a\nb\nc").key("nowrap").font(*st).w(200.0).nowrap())
                .child(text("alpha\n\nbeta").key("c_then_t").font(*st).w(240.0).text_case(TextCase::Uppercase).truncate())
                .child(text("alpha\n\nbeta").key("t_then_c").font(*st).w(240.0).truncate().text_case(TextCase::Uppercase))
        },
        (320.0, 320.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let node = |k: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap();
    let lines = |k: &str| node(k).text_layout().and_then(TextLayout::single).unwrap().len();

    assert_eq!(lines("ml_then_t"), 1);
    assert_eq!(node("ml_then_t").text().unwrap().content_str(), "a b c");
    assert_eq!(lines("t_then_ml"), 2);
    assert_eq!(lines("t_then_wrap"), 3);
    assert_eq!(lines("nowrap"), 3);
    for key in ["c_then_t", "t_then_c"] {
        assert_eq!(lines(key), 1);
        let spec = node(key).text().unwrap();
        assert_eq!(spec.content_str(), "ALPHA BETA");
        assert_eq!(spec.source_text(), "alpha\n\nbeta");
    }
}

#[test]
fn truncate_hard_breaks_preserve_copy_a11y_rich_and_memo_isolate() {
    use crate::el::PillStyle;
    use crate::memo::Built;
    use crate::text::TextLayout;
    use crate::{Direction, Key, KeyEvent, Link, Mods, Span, col, rich};

    const BODY: &str = "First line\n\nSecond line\nThird";
    let st = TextStyle::new(14.0, 400.0).lh(20.0);
    let (memo_built, _) = Built::new(text("\na\r\nb\n").font(st).isolate(1..2, Direction::Ltr), 2.0, false, None);
    assert!(memo_built.root.text.as_ref().unwrap().flags.has_sealed_isolates());

    let mut rt = Runtime::new(
        (st, memo_built.clone()),
        |(st, mb), _| {
            col()
                .size(320.0, 200.0)
                .child(text(BODY).key("trunc").font(*st).w(180.0).selectable(true).truncate())
                .child(text(BODY).key("fade").font(*st).w(180.0).selectable(true).truncate_fade())
                .child(
                    rich("ab\r\ncd ef", vec![Span::new(4, 6).bold()])
                        .key("rich")
                        .font(*st)
                        .w(260.0)
                        .link(Link::new(4..6, "x"))
                        .pill(7..9, PillStyle::new())
                        .truncate(),
                )
                .child(mb.placeholder(None).key("memo").w(240.0).truncate())
        },
        (320.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let elems = rt.elements();
    for key in ["trunc", "fade"] {
        let got = elems.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().text.as_deref();
        assert_eq!(got, Some(BODY), "a11y text mismatch for {key}");
    }
    let memo_el = elems.iter().find(|e| e.key.as_deref() == Some("memo")).unwrap();
    assert_eq!(memo_el.text.as_deref(), Some("\n\u{2066}a\u{2069}\r\nb\n"));

    for fade_mode in [false, true] {
        let mut srt = Runtime::new(
            (st, fade_mode),
            |(st, f), _| {
                let t = text(BODY).key("s").font(*st).w(180.0).selectable(true);
                col().size(240.0, 60.0).child(if *f { t.truncate_fade() } else { t.truncate() })
            },
            (240.0, 60.0),
            Env::new(true, 2.0),
        );
        srt.frame(0.0);
        let idx = srt.tree.find_slot(|n| n.key.as_deref() == Some("s")).unwrap();
        let r = srt.core().node_target(idx);
        let (x, y) = (r[0] + 10.0, (r[1] + r[3]) / 2.0);
        srt.pointer_move(x, y);
        srt.pointer_down(x, y);
        srt.pointer_up(x, y);
        srt.frame(0.1);
        srt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } });
        srt.frame(0.2);
        assert_eq!(srt.selected_text().as_deref(), Some(BODY), "select-all mismatch for fade={fade_mode}");
    }

    let rich_n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("rich")).unwrap();
    assert_eq!(rich_n.text_layout().and_then(TextLayout::single).unwrap().len(), 1);
    let rspec = rich_n.text().unwrap();
    let link = &rspec.cold.links[0];
    assert_eq!(&rspec.content_str()[link.start as usize..link.end as usize], "cd");
    let bold = rspec.spans.iter().find(|s| s.weight == Some(600.0)).unwrap();
    assert_eq!(&rspec.content_str()[bold.start as usize..bold.end as usize], "cd");
    let pill = &rspec.cold.pills[0];
    assert_eq!(&rspec.content_str()[pill.start as usize..pill.end as usize], "ef");

    let memo_n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("memo")).unwrap();
    assert_eq!(memo_n.text_layout().and_then(TextLayout::single).unwrap().len(), 1);
    let mspec = memo_n.text().unwrap();
    assert_eq!(mspec.content_str(), "\u{2066}a\u{2069} b");
    assert!(mspec.cold.source.as_ref().unwrap().has_concealed());
    assert_eq!(mspec.cold.source_uncopied, vec![(1, 4), (5, 8)]);
    let memo_copied = mspec
        .extract_slice(
            0,
            mspec.content.len() as u32,
            crate::el::Extract { authored: true, drop_uncopied: true, labels: false, a11y_ranges: false },
        )
        .unwrap();
    assert_eq!(memo_copied, "\na\r\nb\n", "copying memo-isolated truncate must drop isolate marks and keep breaks");
    assert!(memo_built.root.text.as_ref().unwrap().flags.has_sealed_isolates());
}

#[test]
fn live_text_truncate_transitions_between_multiline_and_single_line() {
    use crate::text::TextLayout;
    use crate::{LiveText, col};

    let st = TextStyle::new(14.0, 400.0).lh(20.0);
    let live = LiveText::new("one\n\ntwo");
    let mut rt = Runtime::new(
        (st, live.clone()),
        |(st, lt), _| {
            col()
                .size(300.0, 120.0)
                .child(text("").key("trunc").font(*st).w(220.0).truncate().live_text(lt))
                .child(text("").key("fade").font(*st).w(220.0).truncate_fade().live_text(lt))
                .child(text("").key("reflow").font(*st).w(220.0).truncate_fade().live_text_reflow(lt))
        },
        (300.0, 120.0),
        Env::new(true, 2.0),
    );
    let check = |rt: &Runtime<_>, shown: &str, authored: &str, expect_source: bool| {
        for key in ["trunc", "fade", "reflow"] {
            let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
            let spec = n.text().unwrap();
            assert_eq!(spec.content_str(), shown, "{key} shown");
            assert_eq!(spec.source_text(), authored, "{key} authored");
            assert_eq!(spec.cold.source.is_some(), expect_source, "{key} source presence");
            let laid = n.text_layout().and_then(TextLayout::single).unwrap();
            assert_eq!(laid.len(), 1, "{key} laid out {} lines", laid.len());
        }
    };

    rt.frame(0.0);
    check(&rt, "one two", "one\n\ntwo", true);

    assert!(live.set("single"));
    rt.frame(1.0 / 60.0);
    check(&rt, "single", "single", false);

    assert!(live.set("\nback\r\nagain\n"));
    rt.frame(2.0 / 60.0);
    check(&rt, "back again", "\nback\r\nagain\n", true);
}

#[test]
fn truncate_fade_collapses_revealed_secure_text_without_retaining_source() {
    use crate::text::TextLayout;
    use crate::{Color, col};

    let st = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut rt = Runtime::new(
        st,
        |st, _| {
            col()
                .size(300.0, 120.0)
                .child(text("a\nb").key("rev").font(*st).color(Color::WHITE).w(180.0).secure().revealed(true).truncate_fade())
                .child(text("a\nb").key("hid").font(*st).color(Color::WHITE).w(180.0).secure().truncate_fade())
                .child(col().secure().child(text("x\r\ny").key("inh").font(*st).color(Color::WHITE).w(180.0).truncate()))
        },
        (300.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    for (key, expected) in [("rev", "a b"), ("hid", crate::edit::MULTILINE_SECURE_MASK), ("inh", "x y")] {
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
        let spec = n.text().unwrap();
        assert_eq!(spec.content_str(), expected, "{key} content");
        assert!(spec.cold.source.is_none(), "{key} must not retain CaseSource");
        let laid = n.text_layout().and_then(TextLayout::single).unwrap();
        assert_eq!(laid.len(), 1, "{key} laid out {} lines", laid.len());
    }
}
