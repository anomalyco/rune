//! Headless Runtime and CPU-boot pixel tests for paint-only styled text decorations
//! (`El::text_decoration` / `El::text_decorations`, `TextDecoration`, `DecorationStyle`,
//! `DecorationLine`) and 1-quad analytic SDF spellcheck markers.

use super::*;
use crate::color::Color;
use crate::el::{TextCold, TextSpec, col, rich, text, text_input};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::render::{Instance, NO_CLIP};
use crate::text::DecoPattern;
use crate::{
    DecorationLine, DecorationStyle, Direction, Env, Ime, Link, LinkPaint, Span, TextCase,
    TextDecoration, TextEdit, TextStyle,
};

const RED: Color = Color { r: 0.95, g: 0.16, b: 0.16, a: 1.0 };
const BLUE: Color = Color { r: 0.2, g: 0.45, b: 0.95, a: 1.0 };
const GREEN: Color = Color { r: 0.18, g: 0.82, b: 0.32, a: 1.0 };
const AMBER: Color = Color { r: 0.95, g: 0.72, b: 0.15, a: 1.0 };

fn approx_color(inst: &[f32; 4], c: Color) -> bool {
    let want = c.premul_srgb(1.0);
    (inst[0] - want[0]).abs() < 0.03
        && (inst[1] - want[1]).abs() < 0.03
        && (inst[2] - want[2]).abs() < 0.03
        && (inst[3] - want[3]).abs() < 0.03
}

fn render_cpu_instances(instances: &[Instance], rt: &Runtime<()>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]);
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

#[test]
fn size_invariants_preserved_for_styled_decorations() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx grew to {}", std::mem::size_of::<Tx>());
    assert_eq!(std::mem::size_of::<TextSpec>(), 112);
    assert!(std::mem::size_of::<TextCold>() <= 96);
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn dotted_dashed_and_wavy_emit_one_quad_and_render_distinct_cpu_pixels() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(12.0).gap(12.0)
            .child(
                text("DOTTED LINE")
                    .font(TextStyle::new(14.0, 400.0).lh(24.0))
                    .color(Color::WHITE)
                    .text_decoration(TextDecoration::underline(0..11).dotted().color(RED)),
            )
            .child(
                text("DASHED LINE")
                    .font(TextStyle::new(14.0, 400.0).lh(24.0))
                    .color(Color::WHITE)
                    .text_decoration(TextDecoration::underline(0..11).dashed().color(GREEN)),
            )
            .child(
                text("WAVY SQUIGGLE")
                    .font(TextStyle::new(14.0, 400.0).lh(24.0))
                    .color(Color::WHITE)
                    .text_decoration(TextDecoration::underline(0..13).wavy().color(BLUE)),
            )
            .child(
                text("SOLID DOUBLE")
                    .font(TextStyle::new(14.0, 400.0).lh(24.0))
                    .color(Color::WHITE)
                    .text_decorations([
                        TextDecoration::underline(0..5).solid().color(AMBER),
                        TextDecoration::underline(6..12).double().color(AMBER),
                        TextDecoration::underline(3..3).wavy().color(RED),
                        TextDecoration::underline(8..2).wavy().color(RED),
                    ]),
            )
    }

    let mut rt = Runtime::new((), view, (260.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let dotted: Vec<_> = rt.instances.iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Dashed) && q.uv[3] == DecoPattern::DOTTED && approx_color(&q.fill, RED))
        .collect();
    let dashed: Vec<_> = rt.instances.iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Dashed) && q.uv[3] == DecoPattern::DASHED && approx_color(&q.fill, GREEN))
        .collect();
    let wavy: Vec<_> = rt.instances.iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Dashed) && q.uv[3] == DecoPattern::WAVY && approx_color(&q.fill, BLUE))
        .collect();
    let solid_and_double: Vec<_> = rt.instances.iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, AMBER))
        .collect();

    assert_eq!(dotted.len(), 1, "dotted emits 1 quad");
    assert_eq!(dashed.len(), 1, "dashed emits 1 quad");
    assert_eq!(wavy.len(), 1, "wavy emits 1 quad");
    assert_eq!(solid_and_double.len(), 3, "solid (1) + double (2) emit 3 KIND_RECT quads");

    // Render isolated decoration instances through cpu_boot to verify exact SDF pixels.
    let (w, h) = (260u32, 180u32);
    let px_dot = render_cpu_instances(&[*dotted[0]], &rt, w, h);
    let dy = (dotted[0].rect[1] + dotted[0].rect[3] * 0.5).floor() as u32;
    let dx0 = dotted[0].rect[0].ceil() as u32;
    let dx_len = (dotted[0].rect[2].floor() as u32).min(16);
    let dot_alphas: Vec<u8> = (0..dx_len).map(|i| px_dot[((dy * w + dx0 + i) * 4 + 3) as usize]).collect();
    assert!(dot_alphas.iter().any(|&a| a > 200), "dotted has lit pixels: {dot_alphas:?}");
    assert!(dot_alphas.iter().any(|&a| a < 20), "dotted has clear gap pixels: {dot_alphas:?}");

    let px_dash = render_cpu_instances(&[*dashed[0]], &rt, w, h);
    let sy = (dashed[0].rect[1] + dashed[0].rect[3] * 0.5).floor() as u32;
    let sx0 = dashed[0].rect[0].ceil() as u32;
    let sx_len = (dashed[0].rect[2].floor() as u32).min(24);
    let dash_alphas: Vec<u8> = (0..sx_len).map(|i| px_dash[((sy * w + sx0 + i) * 4 + 3) as usize]).collect();
    let lit = dash_alphas.iter().filter(|&&a| a > 200).count();
    let clear = dash_alphas.iter().filter(|&&a| a < 20).count();
    assert!(lit >= 4 && clear >= 2, "dashed alternates dashes and gaps: {dash_alphas:?}");

    let px_wave = render_cpu_instances(&[*wavy[0]], &rt, w, h);
    let wy0 = wavy[0].rect[1].floor() as u32;
    let wy1 = (wavy[0].rect[1] + wavy[0].rect[3]).ceil() as u32;
    let wx0 = wavy[0].rect[0].ceil() as u32;
    let wx1 = (wavy[0].rect[0] + wavy[0].rect[2]).floor() as u32;
    let mut row_hits = 0usize;
    for y in wy0..wy1 {
        let mut lit_cols = 0usize;
        let mut dark_cols = 0usize;
        for x in wx0..wx1.min(wx0 + 36) {
            let a = px_wave[((y * w + x) * 4 + 3) as usize];
            if a > 120 { lit_cols += 1; } else if a < 40 { dark_cols += 1; }
        }
        if lit_cols > 0 && dark_cols > 0 {
            row_hits += 1;
        }
    }
    assert!(row_hits >= 2, "wavy modulates vertically across >= 2 rows inside 1 quad");
}

#[test]
fn styled_decorations_never_reshape_text_and_trigger_epoch_and_live_check() {
    struct State {
        style: Option<DecorationStyle>,
        thickness: f32,
        offset: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut t = text("Diagnostic squiggle test")
            .key("diag")
            .font(TextStyle::new(14.0, 400.0).lh(22.0))
            .color(Color::WHITE);
        if let Some(ds) = s.style {
            t = t.text_decoration(
                TextDecoration::underline(0..10)
                    .style(ds)
                    .color(RED)
                    .thickness(s.thickness)
                    .offset(s.offset),
            );
        }
        col().size(280.0, 80.0).child(t)
    }

    let mut rt = Runtime::new(
        State { style: None, thickness: 1.0, offset: 0.0 },
        view,
        (280.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let shaped_base = rt.text.shaped;
    let node_epoch = |rt: &Runtime<State>| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("diag")).unwrap().epoch
    };
    let ep0 = node_epoch(&rt);
    #[cfg(debug_assertions)]
    let print0 = rt.core().view_print();

    // Adding a wavy underline does not reshape Parley text, but bumps epoch and live_check.
    rt.update(|s, _| s.style = Some(DecorationStyle::Wavy));
    rt.frame(0.016);
    assert_eq!(rt.text.shaped, shaped_base, "paint-only decoration must not reshape text");
    assert_ne!(node_epoch(&rt), ep0, "adding decoration must bump node epoch");
    #[cfg(debug_assertions)]
    assert!(print0.first_difference(&rt.core().view_print()).is_some());

    // Shifting offset downward moves the quad down without reshaping.
    let y_before = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Dashed)).unwrap().rect[1];
    rt.update(|s, _| {
        s.thickness = 2.5;
        s.offset = 3.0;
    });
    rt.frame(0.032);
    assert_eq!(rt.text.shaped, shaped_base, "updating thickness/offset must not reshape text");
    let inst_after = rt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Dashed)).unwrap();
    assert!((inst_after.params[0] - 2.5).abs() < 1e-3);
    assert!((inst_after.rect[1] - (y_before + 3.0)).abs() <= 1.0);
}

#[test]
fn push_spelling_marker_emits_single_quad_at_hidpi_and_paints_pixels() {
    let mut out = Vec::new();
    let color = [1.0, 0.0, 0.0, 1.0];
    // 200 pt word at 2x DPI = 400 physical px wide (previously 400 instances / 51 KB on non-macOS).
    crate::runtime::paint::helpers::push_spelling_marker(
        &mut out,
        10.0,
        410.0,
        20.0,
        2.0,
        color,
        NO_CLIP,
        [0.0; 4],
    );
    assert_eq!(out.len(), 1, "spelling marker must emit exactly 1 instance, got {}", out.len());
    let inst = out[0];
    assert_eq!(inst.kind(), Some(crate::render::Kind::Dashed));
    let want_mode = if cfg!(target_os = "macos") { DecoPattern::DOTTED } else { DecoPattern::WAVY };
    assert_eq!(inst.uv[3], want_mode);

    let rt = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (440.0, 40.0), Env::new(true, 1.0));
    let px = render_cpu_instances(&out, &rt, 440, 40);
    let lit = px.chunks_exact(4).filter(|p| p[2] > 180 && p[3] > 180).count();
    assert!(lit > 40, "1-quad spelling marker draws visible red pixels, got {lit}");

    // Empty/inverted width emits zero instances.
    let mut empty = Vec::new();
    crate::runtime::paint::helpers::push_spelling_marker(&mut empty, 50.0, 50.0, 10.0, 2.0, color, NO_CLIP, [0.0; 4]);
    crate::runtime::paint::helpers::push_spelling_marker(&mut empty, 60.0, 40.0, 10.0, 2.0, color, NO_CLIP, [0.0; 4]);
    assert!(empty.is_empty());
}

#[test]
fn text_input_styled_decorations_remap_ime_secure_case_isolate_paragraphs_and_links() {
    struct App {
        edit: TextEdit,
        secure: bool,
        deco: TextDecoration,
    }
    let deco = TextDecoration::underline(2..8).wavy().color(RED).thickness(1.5).offset(1.0);
    let view = |s: &App, _: &mut Cx<App>| {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("field")
            .w(240.0)
            .text_decoration(s.deco)
            .color(Color::WHITE);
        if s.secure {
            field = field.secure();
        }
        col().child(field)
    };
    let mut rt = Runtime::new(
        App { edit: TextEdit::new("hello world"), secure: false, deco },
        view,
        (300.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let decos_of = |rt: &Runtime<App>| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap()
            .text().unwrap().cold.text_decorations.clone()
    };
    assert_eq!(decos_of(&rt), vec![deco]);

    // Preedit at byte 0 shifts decoration right by 3 bytes.
    rt.update(|s, _| {
        s.edit.focused = true;
        s.edit.set_caret(0);
        s.edit.ime(&Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(decos_of(&rt), vec![deco.with_range(5..11)]);

    // Preedit inside 2..8 splits the decoration cleanly around the preedit.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_caret(5);
        s.edit.ime(&Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(decos_of(&rt), vec![deco.with_range(2..5), deco.with_range(8..11)]);

    // Secure field clears styled decorations and emits no KIND_DASHED quads.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.secure = true;
    });
    rt.frame(0.0);
    assert!(decos_of(&rt).is_empty());
    assert!(!rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Dashed)));

    // dir_by_paragraph clips styled decorations onto each paragraph.
    let bidi = "english\nمرحبا";
    let split = text(bidi)
        .text_decoration(TextDecoration::underline(0..7).wavy().color(RED))
        .text_decoration(TextDecoration::overline(8..bidi.len()).dotted().color(BLUE))
        .dir_by_paragraph();
    assert_eq!(split.children.len(), 2);
    let p0 = split.children[0].text.as_ref().unwrap();
    let p1 = split.children[1].text.as_ref().unwrap();
    assert_eq!(p0.cold.text_decorations, vec![TextDecoration::underline(0..7).wavy().color(RED)]);
    assert_eq!(p1.cold.text_decorations, vec![TextDecoration::overline(0.."مرحبا".len()).dotted().color(BLUE)]);

    // text_case + bidi isolate remap byte ranges and hovered links leave styled decoration intact.
    fn link_view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(8.0).child(
            text("TOTAL")
                .font(TextStyle::new(14.0, 400.0).lh(22.0))
                .color(Color::WHITE)
                .link(Link::new(0..5, "https://example.com").hover(LinkPaint::new().underline(AMBER)))
                .text_decoration(TextDecoration::underline(0..5).wavy().color(BLUE))
                .text_case(TextCase::Uppercase)
                .isolate(0..5, Direction::Ltr),
        )
    }
    let mut lrt = Runtime::new((), link_view, (200.0, 60.0), Env::new(true, 1.0));
    lrt.frame(0.0);
    let wave = *lrt.instances.iter().find(|q| q.kind() == Some(crate::render::Kind::Dashed) && approx_color(&q.fill, BLUE)).unwrap();
    lrt.pointer_move(wave.rect[0] + wave.rect[2] * 0.5, wave.rect[1] - 6.0);
    lrt.frame(0.0);
    assert!(lrt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, AMBER)));
    assert!(lrt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Dashed) && approx_color(&q.fill, BLUE)));
}

#[test]
fn styled_strikethrough_copies_as_s_tag_and_exports_css_text_decoration() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("doc").size(300.0, 100.0).selection_group(true).child(
            rich("old error ok", vec![Span::new(0, 3).bold()])
                .key("line")
                .selectable(true)
                .text_decoration(TextDecoration::strikethrough(0..3).dashed())
                .text_decoration(
                    TextDecoration::underline(4..9)
                        .wavy()
                        .color(RED)
                        .thickness(1.5)
                        .offset(2.0),
                ),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(0.0);
    let (plain, html) = rt.copy_content().expect("selection copied");
    assert_eq!(plain, "old error ok");
    assert_eq!(html.as_deref(), Some("<p><strong><s>old</s></strong> error ok</p>"));

    // Web CSS export includes standard text-decoration-* and text-underline-offset declarations.
    let mut wrt = Runtime::new((), view, (300.0, 100.0), Env::default());
    wrt.page_mode();
    wrt.frame(0.0);
    let exported = wrt.export_nodes();
    let line_html = exported.iter().find(|n| n.path.ends_with("line")).expect("exported text").inner.as_str();
    assert!(line_html.contains("text-decoration-line:line-through;"), "{line_html}");
    assert!(line_html.contains("text-decoration-style:dashed"), "{line_html}");
    assert!(line_html.contains("text-decoration-line:underline;"), "{line_html}");
    assert!(line_html.contains("text-decoration-style:wavy;"), "{line_html}");
    assert!(line_html.contains("text-decoration-thickness:1.5px;"), "{line_html}");
    assert!(line_html.contains("text-underline-offset:2px"), "{line_html}");
    assert!(line_html.contains("text-decoration-skip-ink:none"), "{line_html}");

    // Smoke-check full-frame CPU render does not fail with mixed solid/wavy/dashed quads.
    let px = render_cpu(&rt, 300, 100);
    assert!(px.iter().skip(3).step_by(4).any(|&a| a > 0));
    assert_eq!(DecorationLine::default(), DecorationLine::Underline);
}

#[test]
fn link_paint_decoration_replaces_and_clears_resting_without_rebuild() {
    struct S {
        builds: std::cell::Cell<usize>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        col().padding(8.0).child(
            rich("alpha beta gamma", vec![Span::new(6, 10).underline(GREEN)])
                .font(TextStyle::new(14.0, 400.0).lh(22.0))
                .color(Color::WHITE)
                .text_decoration(TextDecoration::underline(0..5).dotted().skip_ink(false).color(BLUE))
                .text_decoration(TextDecoration::underline(11..16).dotted().skip_ink(false).color(BLUE))
                .link(
                    Link::new(0..5, "a").hover(
                        // Own range (99..100) is ignored; the link's 0..5 range is used.
                        LinkPaint::new().decoration(TextDecoration::underline(99..100).solid().color(AMBER)),
                    ),
                )
                .link(Link::new(6..10, "b").hover(LinkPaint::new().no_decoration())),
        )
    }
    let mut rt = Runtime::new(S { builds: std::cell::Cell::new(0) }, view, (320.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let builds_after_init = rt.state.builds.get();
    assert_eq!(builds_after_init, 1);

    let count_blue_dotted = |rt: &Runtime<S>| {
        rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Dashed) && approx_color(&q.fill, BLUE)).count()
    };
    let has_rect = |rt: &Runtime<S>, c: Color| {
        rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, c))
    };

    assert_eq!(count_blue_dotted(&rt), 2, "both resting dotted underlines paint at rest");
    assert!(has_rect(&rt, GREEN), "resting Span::underline paints at rest");
    assert!(!has_rect(&rt, AMBER), "hover solid underline hidden at rest");

    // Hover link "a": dotted underline on 0..5 becomes solid AMBER; 11..16 stays dotted.
    let (ax, ay) = rt.find("a").expect("link a");
    rt.pointer_move(ax, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), builds_after_init, "hover must not rebuild");
    assert_eq!(count_blue_dotted(&rt), 1, "hovered link's resting dotted underline is replaced");
    assert!(has_rect(&rt, AMBER), "hovered link paints solid replacement underline");
    assert!(has_rect(&rt, GREEN), "sibling Span::underline stays intact");

    // Hover link "b": no_decoration() removes its resting Span::underline without rebuilding.
    let (bx, by) = rt.find("b").expect("link b");
    rt.pointer_move(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), builds_after_init, "switching hover must not rebuild");
    assert_eq!(count_blue_dotted(&rt), 2, "link a's dotted underline returns");
    assert!(!has_rect(&rt, AMBER), "link a's hover underline clears");
    assert!(!has_rect(&rt, GREEN), "no_decoration removes resting Span::underline");

    // Leave: resting decorations return without rebuilding.
    rt.pointer_leave();
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), builds_after_init, "pointer leave must not rebuild");
    assert!(has_rect(&rt, GREEN), "resting Span::underline returns on leave");
}

#[test]
fn link_paint_underline_matches_skip_ink_and_custom_offset_thickness() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(8.0).gap(8.0)
            .child(
                rich("aa g aa", vec![Span::new(0, 7).underline(GREEN)])
                    .font(TextStyle::new(24.0, 400.0).lh(36.0))
                    .color(Color::WHITE)
                    .link(Link::new(0..7, "same").hover(LinkPaint::new().underline(AMBER))),
            )
            .child(
                text("aa g aa")
                    .font(TextStyle::new(24.0, 400.0).lh(36.0))
                    .color(Color::WHITE)
                    .link(
                        Link::new(0..7, "custom").hover(
                            LinkPaint::new()
                                .underline(RED)
                                .underline_offset(5.0)
                                .underline_thickness(3.0)
                                .underline_skip_ink(false),
                        ),
                    ),
            )
    }
    let mut rt = Runtime::new((), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let rects = |rt: &Runtime<()>, c: Color| -> Vec<[f32; 4]> {
        rt.instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, c))
            .map(|q| q.rect)
            .collect()
    };
    let rest = rects(&rt, GREEN);
    assert!(rest.len() >= 2, "resting Span::underline should skip 'g', got {rest:?}");

    let (sx, sy) = rt.find("same").expect("link same");
    rt.pointer_move(sx, sy);
    rt.frame(0.0);
    assert!(rects(&rt, GREEN).is_empty(), "hover must recolor every resting skip-ink segment");
    assert_eq!(rects(&rt, AMBER), rest, "hover underline must match resting geometry identically");

    let (cx, cy) = rt.find("custom").expect("link custom");
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    let custom = rects(&rt, RED);
    assert_eq!(custom.len(), 1, "underline_skip_ink(false) keeps hover line whole");
    assert!((custom[0][3] - 3.0).abs() < 1e-3, "custom thickness 3pt, got {}", custom[0][3]);
}

#[test]
fn span_hover_paints_strikethrough_without_link_or_rebuild() {
    struct S {
        builds: std::cell::Cell<usize>,
        parent_presses: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        col()
            .size(300.0, 80.0)
            .padding(8.0)
            .on_press(|s: &mut S| s.parent_presses += 1)
            .child(
                text("alpha beta")
                    .font(TextStyle::new(14.0, 400.0).lh(22.0))
                    .color(Color::WHITE)
                    .span_hover(
                        0..5,
                        LinkPaint::new().decoration(TextDecoration::strikethrough(0..0).color(RED)),
                    ),
            )
    }
    let mut rt = Runtime::new(
        S { builds: std::cell::Cell::new(0), parent_presses: 0 },
        view,
        (300.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let builds_after_init = rt.state.builds.get();
    let has_red = |rt: &Runtime<S>| {
        rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, RED))
    };
    assert!(!has_red(&rt), "strikethrough hidden at rest");

    let text_i = rt.core().tree.walk_nodes().find(|(_, n)| n.text().is_some()).expect("text node").0;
    assert!(!rt.core().tree.node(text_i).focus.enabled, "span_hover must not add a Tab stop");
    let rect = rt.core().drawn_box(text_i);
    let boxes = rt.core().span_boxes(rt.core().tree.node(text_i), rect, 1.0, [(0, 5), (6, 10)]);
    let a = boxes.iter().find(|(k, _)| *k == 0).expect("alpha box").1;
    let b = boxes.iter().find(|(k, _)| *k == 1).expect("beta box").1;
    let (ax, ay) = ((a[0] + a[2]) * 0.5, (a[1] + a[3]) * 0.5);
    let (bx, by) = ((b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5);

    // Hover "alpha": strikethrough appears with no rebuild and without becoming a hovered link.
    rt.pointer_move(ax, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), builds_after_init, "span_hover enter must not rebuild");
    assert_eq!(rt.core().hovered_link(), None, "span_hover is not a link");
    assert!(has_red(&rt), "strikethrough paints while hovered");

    // Move to "beta": strikethrough clears with no rebuild.
    rt.pointer_move(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), builds_after_init, "span_hover leave must not rebuild");
    assert!(!has_red(&rt), "strikethrough clears outside hovered range");

    // Primary press over "alpha" still reaches the parent container.
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.parent_presses, 1, "span_hover must let primary presses pass through");
}

#[test]
fn wrapped_link_underline_trims_trailing_space_at_rest_and_on_hover() {
    // Descender-free words so skip-ink keeps one underline rect per wrapped line.
    const WORDS: &str = "the tall name of a link that runs across a few lines";
    const WIDTH: f32 = 150.0;

    fn font() -> TextStyle {
        TextStyle::new(14.0, 400.0).lh(20.0)
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 400.0).child(
            rich(WORDS, vec![Span::new(0, WORDS.len()).underline(BLUE)])
                .font(font())
                .w(WIDTH)
                .link(
                    Link::new(0..WORDS.len(), "https://example.com")
                        .hover(LinkPaint::new().underline(AMBER)),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let layout = rt.text.layout_rich(WORDS, &[], font(), 1.0, Some(WIDTH));
    assert!(layout.len() >= 3, "expected wrapped link across >= 3 lines");
    let expected: Vec<f32> = layout
        .lines()
        .map(|l| {
            let m = l.metrics();
            if matches!(l.break_reason(), crate::text::BreakReason::Regular | crate::text::BreakReason::Emergency) {
                assert!(m.hanging_advance > 1.0, "expected hanging trailing space on wrapped line");
                m.advance - m.hanging_advance
            } else {
                m.advance
            }
        })
        .collect();

    let rects_of = |rt: &Runtime<()>, color: Color| -> Vec<[f32; 4]> {
        let mut v: Vec<[f32; 4]> = rt
            .instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, color))
            .map(|q| q.rect)
            .collect();
        v.sort_by(|a, b| a[1].total_cmp(&b[1]));
        v
    };

    let rest = rects_of(&rt, BLUE);
    assert_eq!(rest.len(), expected.len(), "rest underlines: {rest:?}");
    for (r, &want) in rest.iter().zip(&expected) {
        assert!((r[2] - want).abs() <= 1.0, "rest width {} vs expected {want}", r[2]);
    }

    // Hover the first line: LinkPaint::underline recolors in place and stays trimmed.
    rt.pointer_move(rest[0][0] + 10.0, rest[0][1] - 6.0);
    rt.frame(0.0);
    assert!(rects_of(&rt, BLUE).is_empty(), "resting underlines must be recolored in place on hover");
    let hovered = rects_of(&rt, AMBER);
    assert_eq!(hovered.len(), expected.len(), "hovered underlines: {hovered:?}");
    for (r, &want) in hovered.iter().zip(&expected) {
        assert!((r[2] - want).abs() <= 1.0, "hovered width {} vs expected {want}", r[2]);
    }
}
