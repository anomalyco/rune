//! Headless Runtime and CPU-boot pixel tests for double underline (`El::double_underline` /
//! `El::double_underlines`) and double strikethrough (`El::double_strike` / `El::double_strikes`).

use super::*;
use crate::color::Color;
use crate::el::{col, rich, text, text_input};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::{Direction, Env, Ime, Link, LinkPaint, Span, TextCase, TextEdit, TextStyle};

const DU_C: Color = Color { r: 0.22, g: 0.45, b: 0.95, a: 1.0 };
const DS_C: Color = Color { r: 0.92, g: 0.22, b: 0.22, a: 1.0 };
const OVER_C: Color = Color { r: 0.2, g: 0.82, b: 0.32, a: 1.0 };
const HOVER_C: Color = Color { r: 0.95, g: 0.8, b: 0.15, a: 1.0 };

fn approx_color(inst: &[f32; 4], c: Color) -> bool {
    let want = c.premul_srgb(1.0);
    (inst[0] - want[0]).abs() < 0.03
        && (inst[1] - want[1]).abs() < 0.03
        && (inst[2] - want[2]).abs() < 0.03
        && (inst[3] - want[3]).abs() < 0.03
}

fn rects_of_color<S: 'static>(rt: &Runtime<S>, c: Color) -> Vec<[f32; 4]> {
    rt.instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, c))
        .map(|q| q.rect)
        .collect()
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

#[test]
fn double_decorations_paint_two_crisp_strokes_with_clear_gap_pixels() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(12.0).child(
            rich("TOTAL     VOID", vec![Span::new(0, 5).bold()])
                .key("p")
                .font(TextStyle::new(14.0, 400.0).lh(24.0))
                .color(Color::WHITE)
                .overline(0, 5, Some(OVER_C))
                .double_underline(0, 5, Some(DU_C))
                .double_strike(5, 14, Some(DS_C)),
        )
    }
    let mut rt = Runtime::new((), view, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let du = rects_of_color(&rt, DU_C);
    let ds = rects_of_color(&rt, DS_C);
    let ov = rects_of_color(&rt, OVER_C);
    assert_eq!(ov.len(), 1);
    assert_eq!(du.len(), 2, "double underline emits 2 strokes, got {du:?}");
    assert_eq!(ds.len(), 2, "double strike emits 2 strokes, got {ds:?}");
    assert!(ov[0][1] < ds[0][1] && ds[0][1] + ds[0][3] < ds[1][1]);
    assert!(ds[1][1] < du[0][1] && du[0][1] + du[0][3] < du[1][1]);

    // CPU-boot pixel check: uppercase "TOTAL" has no descenders, so the gap row between the two
    // blue double-underline strokes stays transparent while both strokes draw blue (BGRA8: B at +0).
    let px = render_cpu(&rt, 240, 80);
    let ux = (du[0][0] + du[0][2] * 0.5).round() as usize;
    let uy_top = du[0][1].round() as usize;
    let uy_gap = (du[0][1] + du[0][3]).round() as usize;
    let uy_bot = du[1][1].round() as usize;
    assert!(uy_top < uy_gap && uy_gap < uy_bot);
    let at = |x: usize, y: usize| -> [u8; 4] {
        let k = (y * 240 + x) * 4;
        [px[k], px[k + 1], px[k + 2], px[k + 3]]
    };
    let top_px = at(ux, uy_top);
    let gap_px = at(ux, uy_gap);
    let bot_px = at(ux, uy_bot);
    assert!(top_px[0] > 180 && top_px[3] > 200, "upper underline pixel at ({ux},{uy_top}): {top_px:?}");
    assert_eq!(gap_px[3], 0, "clear gap pixel at ({ux},{uy_gap}): {gap_px:?}");
    assert!(bot_px[0] > 180 && bot_px[3] > 200, "lower underline pixel at ({ux},{uy_bot}): {bot_px:?}");

    // Sample inside the leading spaces of "     VOID" for the red double-strike pair (BGRA8: R at +2).
    let sx = (ds[0][0] + 6.0).round() as usize;
    let sy_top = ds[0][1].round() as usize;
    let sy_gap = (ds[0][1] + ds[0][3]).round() as usize;
    let sy_bot = ds[1][1].round() as usize;
    assert!(sy_top < sy_gap && sy_gap < sy_bot);
    let stop_px = at(sx, sy_top);
    let sgap_px = at(sx, sy_gap);
    let sbot_px = at(sx, sy_bot);
    assert!(stop_px[2] > 180 && stop_px[3] > 200, "upper strike pixel at ({sx},{sy_top}): {stop_px:?}");
    assert_eq!(sgap_px[3], 0, "clear strike gap pixel at ({sx},{sy_gap}): {sgap_px:?}");
    assert!(sbot_px[2] > 180 && sbot_px[3] > 200, "lower strike pixel at ({sx},{sy_bot}): {sbot_px:?}");
}

#[test]
fn double_decorations_stay_crisp_at_fractional_scales_and_invalidate_epoch_on_change() {
    let view = |active: &bool, _: &mut Cx<bool>| {
        let mut el = text("TOTAL amount")
            .key("t")
            .font(TextStyle::new(14.0, 400.0).lh(22.0))
            .color(Color::WHITE);
        if *active {
            el = el
                .double_underlines([(0, 5, Some(DU_C)), (3, 3, Some(DU_C)), (5, 2, Some(DU_C))])
                .double_strikes([(6, 12, Some(DS_C)), (8, 8, Some(DS_C))]);
        }
        col().padding(8.0).child(el)
    };
    for scale in [1.25_f32, 1.5] {
        let mut rt = Runtime::new(false, view, (260.0, 80.0), Env::new(true, scale));
        rt.frame(0.0);
        assert!(rects_of_color(&rt, DU_C).is_empty());
        assert!(rects_of_color(&rt, DS_C).is_empty());

        // Enabling double decorations updates painted instances (same_text_cold detects change).
        rt.update(|active, _| *active = true);
        rt.frame(0.0);
        let du = rects_of_color(&rt, DU_C);
        let ds = rects_of_color(&rt, DS_C);
        assert_eq!(du.len(), 2, "scale {scale}");
        assert_eq!(ds.len(), 2, "scale {scale}");
        for pair in [&du, &ds] {
            assert_eq!(pair[0][1].fract(), 0.0, "top y crisp at scale {scale}");
            assert_eq!(pair[1][1].fract(), 0.0, "bot y crisp at scale {scale}");
            assert_eq!(pair[0][3].fract(), 0.0, "height crisp at scale {scale}");
            assert!(pair[1][1] - (pair[0][1] + pair[0][3]) >= 1.0, "gap >= 1px at scale {scale}");
        }
    }
}

#[test]
fn double_decorations_remap_through_elision_by_line_and_dir_by_paragraph() {
    // Elision drops ranges wholly hidden inside the truncated tail while keeping visible ranges.
    const LONG: &str = "VISIBLE middle HIDDEN_TAIL_WORD_THAT_WILL_BE_TRUNCATED";
    fn trunc_view(_: &(), _: &mut Cx<()>) -> El {
        let hidden_start = LONG.find("HIDDEN").unwrap();
        col().child(
            text(LONG)
                .key("tr")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(Color::WHITE)
                .w(110.0)
                .truncate()
                .double_underline(0, 7, Some(DU_C))
                .double_strike(hidden_start, LONG.len(), Some(DS_C)),
        )
    }
    let mut rt = Runtime::new((), trunc_view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("tr")).unwrap();
    assert!(node.elided.is_some(), "text should be elided at w=110");
    assert_eq!(rects_of_color(&rt, DU_C).len(), 2, "visible prefix double underline stays painted");
    assert!(rects_of_color(&rt, DS_C).is_empty(), "hidden truncated double strike is dropped");

    // Empty/inverted ranges keep TextCold unallocated.
    let plain = text("hello")
        .double_underline(2, 2, Some(DU_C))
        .double_underline(4, 1, Some(DU_C))
        .double_strike(3, 3, Some(DS_C))
        .double_strike(5, 2, Some(DS_C));
    assert!(plain.text.as_ref().unwrap().cold.is_empty());

    // Multi-paragraph `by_line` paints double decorations across paragraph pieces.
    const MULTI: &str = "first line\nsecond line";
    fn by_line_view(_: &(), _: &mut Cx<()>) -> El {
        col().child(
            text(MULTI)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(Color::WHITE)
                .w(200.0)
                .wrap()
                .by_line()
                .double_underline(0, 5, Some(DU_C))
                .double_strike(11, 17, Some(DS_C)),
        )
    }
    let mut rt_bl = Runtime::new((), by_line_view, (240.0, 100.0), Env::new(true, 1.0));
    rt_bl.frame(0.0);
    assert_eq!(rects_of_color(&rt_bl, DU_C).len(), 2);
    assert_eq!(rects_of_color(&rt_bl, DS_C).len(), 2);

    // Mixed-direction `dir_by_paragraph` clips double decorations onto each split paragraph.
    let bidi = "english\nمرحبا";
    let split = text(bidi)
        .double_underline(0, 7, Some(DU_C))
        .double_strike(8, bidi.len(), Some(DS_C))
        .dir_by_paragraph();
    assert_eq!(split.children.len(), 2);
    let p0 = split.children[0].text.as_ref().unwrap();
    let p1 = split.children[1].text.as_ref().unwrap();
    assert_eq!(p0.cold.double_underlines, vec![(0, 7, Some(DU_C))]);
    assert!(p0.cold.double_strikes.is_empty());
    assert!(p1.cold.double_underlines.is_empty());
    assert_eq!(p1.cold.double_strikes, vec![(0, "مرحبا".len() as u32, Some(DS_C))]);
}

#[test]
fn text_input_double_decorations_shift_across_ime_and_clear_when_secure() {
    struct App {
        edit: TextEdit,
        secure: bool,
    }
    let view = |s: &App, _: &mut Cx<App>| {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("field")
            .w(240.0)
            .double_underline(2, 8, Some(DU_C))
            .double_strike(8, 11, Some(DS_C))
            .color(Color::WHITE);
        if s.secure {
            field = field.secure();
        }
        col().child(field)
    };
    let mut rt = Runtime::new(
        App { edit: TextEdit::new("hello world"), secure: false },
        view,
        (300.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let ranges_of = |rt: &Runtime<App>| {
        let cold = &rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap()
            .text().unwrap().cold;
        (cold.double_underlines.clone(), cold.double_strikes.clone())
    };
    assert_eq!(ranges_of(&rt), (vec![(2, 8, Some(DU_C))], vec![(8, 11, Some(DS_C))]));
    assert_eq!(rects_of_color(&rt, DU_C).len(), 2);
    assert_eq!(rects_of_color(&rt, DS_C).len(), 2);

    // Preedit at byte 0 shifts both ranges right by 3 bytes.
    rt.update(|s, _| {
        s.edit.focused = true;
        s.edit.set_caret(0);
        s.edit.ime(&Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(ranges_of(&rt), (vec![(5, 11, Some(DU_C))], vec![(11, 14, Some(DS_C))]));

    // Preedit inside 2..8 splits the double underline cleanly around the preedit.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_caret(5);
        s.edit.ime(&Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(
        ranges_of(&rt),
        (vec![(2, 5, Some(DU_C)), (8, 11, Some(DU_C))], vec![(11, 14, Some(DS_C))]),
    );

    // Secure mode clears both decoration vectors and emits zero strokes.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.secure = true;
    });
    rt.frame(0.0);
    assert_eq!(ranges_of(&rt), (vec![], vec![]));
    assert!(rects_of_color(&rt, DU_C).is_empty());
    assert!(rects_of_color(&rt, DS_C).is_empty());
}

#[test]
fn hovered_link_underline_does_not_recolor_half_of_double_underline() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(8.0).child(
            text("TOTAL")
                .font(TextStyle::new(14.0, 400.0).lh(22.0))
                .color(Color::WHITE)
                .link(Link::new(0..5, "https://example.com").hover(LinkPaint::new().underline(HOVER_C)))
                .double_underline(0, 5, Some(DU_C))
                .text_case(TextCase::Uppercase)
                .isolate(0..5, Direction::Ltr),
        )
    }
    let mut rt = Runtime::new((), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let before = rects_of_color(&rt, DU_C);
    assert_eq!(before.len(), 2);
    // Hover the middle of "TOTAL" (above the baseline, inside the glyph box).
    rt.pointer_move(before[0][0] + before[0][2] * 0.5, before[0][1] - 6.0);
    rt.frame(0.0);
    // Hover underline activates while both parallel strokes of the double underline retain DU_C.
    assert_eq!(rects_of_color(&rt, HOVER_C).len(), 1);
    assert_eq!(rects_of_color(&rt, DU_C).len(), 2);
}