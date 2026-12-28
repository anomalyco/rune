//! Headless Runtime and CPU-boot pixel tests for `SpanBox` (`El::span_box` / `El::span_boxes`)
//! and `El::overline` / `El::overlines`.

use super::*;
use crate::color::Color;
use crate::el::{col, rich, text, text_input};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::{Direction, Env, Ime, Key, KeyEvent, Mods, Span, SpanBox, TextCase, TextEdit, TextStyle};

const KEY_BG: Color = Color { r: 0.22, g: 0.28, b: 0.42, a: 1.0 };
const VAL_BG: Color = Color { r: 0.14, g: 0.46, b: 0.82, a: 1.0 };
const RING_C: Color = Color { r: 0.55, g: 0.78, b: 1.0, a: 1.0 };
const OVER_C: Color = Color { r: 0.92, g: 0.22, b: 0.22, a: 1.0 };
const STRIKE_C: Color = Color { r: 0.2, g: 0.82, b: 0.32, a: 1.0 };
const UNDER_C: Color = Color { r: 0.22, g: 0.45, b: 0.95, a: 1.0 };

fn approx_color(inst: &[f32; 4], c: Color) -> bool {
    let want = c.premul_srgb(1.0);
    (inst[0] - want[0]).abs() < 0.03
        && (inst[1] - want[1]).abs() < 0.03
        && (inst[2] - want[2]).abs() < 0.03
        && (inst[3] - want[3]).abs() < 0.03
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0; 4]).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

#[test]
fn span_box_grows_layout_emits_per_corner_radii_and_keeps_copy_bytes() {
    const BODY: &str = "search from:ada now";
    struct S {
        boxed: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k0 = BODY.find("from:").unwrap();
        let k1 = k0 + "from:".len();
        let v1 = k1 + "ada".len();
        let mut t = text(BODY)
            .key("chips")
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(Color::WHITE)
            .selectable(true);
        if s.boxed {
            t = t
                .span_box(k0..k1, SpanBox::new().bg(KEY_BG).pad_x(6.0, 4.0).corners([5.0, 0.0, 0.0, 5.0]))
                .span_boxes([(
                    k1..v1,
                    SpanBox::new()
                        .bg(VAL_BG)
                        .pad_x(4.0, 6.0)
                        .corners([0.0, 5.0, 5.0, 0.0])
                        .border(RING_C, 1.0),
                )]);
        }
        crate::el::row().key("root").padding(12.0).child(t)
    }

    let mut plain = Runtime::new(S { boxed: false }, view, (360.0, 80.0), Env::new(true, 1.0));
    plain.frame(0.0);
    let plain_w = plain.elements().into_iter().find(|e| e.key.as_deref() == Some("chips")).unwrap().rect[2];
    assert!(!plain.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, KEY_BG)));

    let mut rt = Runtime::new(S { boxed: true }, view, (360.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let boxed_w = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("chips")).unwrap().rect[2];
    assert!(
        (boxed_w - plain_w - 20.0).abs() < 2.0,
        "layout width must grow by pad_left + pad_right (20 pt): plain={plain_w}, boxed={boxed_w}",
    );

    let key_inst = rt
        .instances
        .iter()
        .copied()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, KEY_BG))
        .expect("key SpanBox rect emitted");
    let val_inst = rt
        .instances
        .iter()
        .copied()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, VAL_BG))
        .expect("value SpanBox rect emitted");
    assert_eq!(key_inst.radii, [5.0, 0.0, 0.0, 5.0]);
    assert_eq!(val_inst.radii, [0.0, 5.0, 5.0, 0.0]);
    assert!((val_inst.params[0] - 1.0).abs() < 0.01, "inset border width=1px: {:?}", val_inst.params);
    assert!(approx_color(&val_inst.border, RING_C), "inset border color preserved");
    assert!(
        (key_inst.rect[0] + key_inst.rect[2] - val_inst.rect[0]).abs() < 0.01,
        "adjacent chips meet without overlapping: key={:?} val={:?}",
        key_inst.rect,
        val_inst.rect,
    );

    // Accessibility name and role stay unchanged (only the laid-out bounds widen by 20 pt).
    let a11y_plain = plain.accessibility_json();
    let a11y_boxed = rt.accessibility_json();
    assert_eq!(a11y_plain["children"][0]["children"][0]["name"], BODY);
    assert_eq!(a11y_boxed["children"][0]["children"][0]["name"], BODY);
    assert_eq!(a11y_boxed["children"][0]["children"][0]["role"], a11y_plain["children"][0]["children"][0]["role"]);

    // Selection + Cmd/Ctrl+C copies the exact authored bytes with zero extra padding chars.
    let rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("chips")).unwrap().rect;
    let cy = rect[1] + rect[3] * 0.5;
    rt.pointer_down(rect[0] + 1.0, cy);
    rt.pointer_move(rect[0] + rect[2] - 1.0, cy);
    rt.pointer_up(rect[0] + rect[2] - 1.0, cy);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some(BODY));
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(0.0);
    let copied = rt.copy_request.as_ref().map(|w| w.content().text().to_owned());
    assert_eq!(copied.as_deref(), Some(BODY));

    // Off-screen CPU-boot render produces non-blank pixels inside both chip rects.
    let px = render_cpu(&rt, 360, 80);
    let sample_at = |x: f32, y: f32| -> [u8; 4] {
        let (ix, iy) = (x.round() as usize, y.round() as usize);
        let o = (iy * 360 + ix) * 4;
        [px[o], px[o + 1], px[o + 2], px[o + 3]]
    };
    let k_px = sample_at(key_inst.rect[0] + 2.0, key_inst.rect[1] + key_inst.rect[3] * 0.5);
    let v_px = sample_at(val_inst.rect[0] + val_inst.rect[2] - 3.0, val_inst.rect[1] + val_inst.rect[3] * 0.5);
    assert!(k_px[3] > 200, "key SpanBox pixels painted: {k_px:?}");
    assert!(v_px[3] > 200, "val SpanBox pixels painted: {v_px:?}");
    assert_ne!(k_px, v_px, "key and value chips paint distinct colours");
}

#[test]
fn span_box_validation_text_case_isolates_paragraphs_and_field_support() {
    // Editable fields accept valid SpanBox ranges in model bytes and skip invalid/no-op ones.
    let field = text_input(&TextEdit::new("from:ada"), TextStyle::new(14.0, 400.0))
        .span_boxes([
            (0..5, SpanBox::new().bg(KEY_BG).pad(4.0)),
            (2..6, SpanBox::new().bg(VAL_BG).pad(4.0)), // overlaps -> skipped
            (5..5, SpanBox::new().bg(VAL_BG)),          // empty -> skipped
            (5..99, SpanBox::new().bg(VAL_BG)),         // out of bounds -> skipped
            (5..8, SpanBox::new()),                     // no-op -> skipped
        ]);
    let fboxes = &field.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(fboxes.len(), 1);
    assert_eq!((fboxes[0].start, fboxes[0].end), (0, 5));

    // Plain field with inline_code_box and no marks keeps TextCold unallocated.
    let plain_field = text_input(&TextEdit::new("plain"), TextStyle::new(14.0, 400.0))
        .inline_code_box(SpanBox::new().pad_x(4.0, 4.0));
    assert!(plain_field.text.as_ref().unwrap().cold.get().is_none());

    // Invalid ranges (empty, out-of-bounds, non-char-boundary, overlapping, no-op style) are skipped.
    let utf8 = "é from:ada";
    let e = text(utf8).span_boxes([
        (0..1, SpanBox::new().bg(KEY_BG)),                  // non-char boundary inside 'é'
        (3..3, SpanBox::new().bg(KEY_BG)),                  // empty
        (3..100, SpanBox::new().bg(KEY_BG)),                // out of bounds
        (3..8, SpanBox::new()),                             // no fill, no border, no pad -> no-op
        (3..8, SpanBox::new().bg(KEY_BG).pad(4.0)),         // valid
        (6..10, SpanBox::new().bg(VAL_BG).pad(4.0)),        // overlaps 3..8 -> skipped
        (8..utf8.len(), SpanBox::new().bg(VAL_BG).pad(4.0)), // adjacent -> valid
    ]);
    let boxes = &e.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(boxes.len(), 2);
    assert_eq!((boxes[0].start, boxes[0].end), (3, 8));
    assert_eq!((boxes[1].start, boxes[1].end), (8, utf8.len() as u32));

    // TextCase ("ß" -> "SS"), isolates, by_line, dir_by_paragraph, and truncate all remap cleanly.
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .gap(4.0)
            .child(
                text("ß from:ada")
                    .key("cased")
                    .text_case(TextCase::Uppercase)
                    .isolate(3..11, Direction::Ltr)
                    .span_box(3..8, SpanBox::new().bg(KEY_BG).pad(4.0).corners([4.0, 0.0, 0.0, 4.0])),
            )
            .child(
                text("from:ada\nمرحبا")
                    .key("bidi")
                    .w(240.0)
                    .wrap()
                    .span_box(0..5, SpanBox::new().bg(KEY_BG).pad(4.0))
                    .dir_by_paragraph(),
            )
            .child(
                text("line one\nfrom:ada line two")
                    .key("by-line")
                    .w(240.0)
                    .wrap()
                    .by_line()
                    .span_box(9..14, SpanBox::new().bg(VAL_BG).pad(4.0)),
            )
            .child(
                text("from:ada very long truncated label")
                    .key("trunc")
                    .w(110.0)
                    .truncate()
                    .span_box(0..5, SpanBox::new().bg(KEY_BG).pad(4.0)),
            )
    };
    let mut rt = Runtime::new((), view, (320.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let key_rects = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, KEY_BG)).count();
    let val_rects = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, VAL_BG)).count();
    assert_eq!(key_rects, 3, "cased + bidi + trunc all emit KEY_BG rects");
    assert_eq!(val_rects, 1, "by_line emits VAL_BG rect");
}

#[test]
fn span_box_wrapped_border_omits_broken_edges_and_pad_y_grows_vertical_bounds() {
    const FILL: Color = Color { r: 0.0, g: 0.15, b: 0.75, a: 1.0 };
    const BORDER: Color = Color { r: 0.95, g: 0.05, b: 0.05, a: 1.0 };
    const INK: Color = Color { r: 0.0, g: 0.75, b: 0.2, a: 1.0 };
    const WRAP_SRC: &str = "alpha beta gamma delta epsilon zeta eta theta";
    const SINGLE_SRC: &str = "chip";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let font = TextStyle::new(14.0, 400.0).lh(24.0);
        col()
            .padding(12.0)
            .gap(16.0)
            .child(
                text(SINGLE_SRC)
                    .key("single")
                    .font(font)
                    .color(INK)
                    .span_box(
                        0..SINGLE_SRC.len(),
                        SpanBox::new()
                            .bg(KEY_BG)
                            .pad_x(6.0, 6.0)
                            .corners([3.0; 4])
                            .border(BORDER, 2.0),
                    ),
            )
            .child(
                text(SINGLE_SRC)
                    .key("padded-y")
                    .font(font)
                    .color(INK)
                    .span_box(
                        0..SINGLE_SRC.len(),
                        SpanBox::new()
                            .bg(VAL_BG)
                            .pad_x(6.0, 6.0)
                            .pad_y(4.0, 3.0)
                            .corners([3.0; 4])
                            .border(BORDER, 2.0),
                    ),
            )
            .child(
                text(WRAP_SRC)
                    .key("wrapped")
                    .font(font)
                    .color(INK)
                    .w(110.0)
                    .wrap()
                    .span_box(
                        0..WRAP_SRC.len(),
                        SpanBox::new()
                            .bg(FILL)
                            .pad_x(6.0, 6.0)
                            .pad_y(2.0, 2.0)
                            .corners([3.0; 4])
                            .border(BORDER, 2.0),
                    ),
            )
    }

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104);
    }

    let mut rt = Runtime::new((), view, (260.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Single-line unbroken box keeps uniform 4-sided border (uv == [0; 4]).
    let single = rt
        .instances
        .iter()
        .copied()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, KEY_BG))
        .expect("single-line SpanBox rect emitted");
    assert_eq!(single.uv, [0.0; 4], "single-line unbroken box uses uniform border");
    assert!((single.params[0] - 2.0).abs() < 0.01);

    // 2. Custom pad_y(4.0, 3.0) expands height by (4 - 1) + (3 - 1) = +5 px over default (1, 1).
    let padded_y = rt
        .instances
        .iter()
        .copied()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, VAL_BG))
        .expect("pad_y SpanBox rect emitted");
    assert!(
        ((padded_y.rect[3] - single.rect[3]) - 5.0).abs() <= 1.0,
        "pad_y(4, 3) should grow height by +5 px over default pad_y(1, 1): single={:?}, padded_y={:?}",
        single.rect,
        padded_y.rect,
    );

    // 3. Multi-line wrapped box (>= 3 lines) omits broken vertical edges on first, middle, and last fragments.
    let mut frags: Vec<_> = rt
        .instances
        .iter()
        .copied()
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, FILL))
        .collect();
    frags.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
    assert!(frags.len() >= 3, "expected >= 3 wrapped SpanBox fragments, got {}", frags.len());

    let first = frags.first().unwrap();
    let last = frags.last().unwrap();
    assert_eq!(first.uv, [2.0, 0.0, 2.0, 2.0], "first fragment: top+bottom+left border");
    assert_eq!(first.radii, [3.0, 0.0, 0.0, 3.0]);
    assert_eq!(last.uv, [2.0, 2.0, 2.0, 0.0], "last fragment: top+right+bottom border");
    assert_eq!(last.radii, [0.0, 3.0, 3.0, 0.0]);
    for mid in &frags[1..frags.len() - 1] {
        assert_eq!(mid.uv, [2.0, 0.0, 2.0, 0.0], "middle fragment: top+bottom only");
        assert_eq!(mid.radii, [0.0; 4]);
    }

    // 4. Off-screen CPU-boot render proves red border pixels appear ONLY on kept edges, not broken edges.
    let px = render_cpu(&rt, 260, 320);
    let red_at = |x: f32, y: f32| -> (u8, u8) {
        let ix = (x.floor() as usize).min(259);
        let iy = (y.floor() as usize).min(319);
        let o = (iy * 260 + ix) * 4;
        (px[o + 2], px[o + 3])
    };
    let f_cy = first.rect[1] + first.rect[3] * 0.5;
    let f_cx = first.rect[0] + first.rect[2] * 0.5;
    let (fl_r, fl_a) = red_at(first.rect[0] + 0.5, f_cy);
    let (fr_r, fr_a) = red_at(first.rect[0] + first.rect[2] - 0.5, f_cy);
    let (ft_r, _) = red_at(f_cx, first.rect[1] + 0.5);
    let (fb_r, _) = red_at(f_cx, first.rect[1] + first.rect[3] - 0.5);
    assert!(fl_r > 180 && fl_a > 200, "first left edge stroked: r={fl_r}, a={fl_a}");
    assert!(fr_r < 40 && fr_a > 200, "first broken right edge NOT stroked: r={fr_r}, a={fr_a}");
    assert!(ft_r > 180 && fb_r > 180, "first top/bottom stroked: top={ft_r}, bot={fb_r}");

    let mid = &frags[1];
    let m_cy = mid.rect[1] + mid.rect[3] * 0.5;
    let m_cx = mid.rect[0] + mid.rect[2] * 0.5;
    let (ml_r, ml_a) = red_at(mid.rect[0] + 0.5, m_cy);
    let (mr_r, mr_a) = red_at(mid.rect[0] + mid.rect[2] - 0.5, m_cy);
    let (mt_r, _) = red_at(m_cx, mid.rect[1] + 0.5);
    let (mb_r, _) = red_at(m_cx, mid.rect[1] + mid.rect[3] - 0.5);
    assert!(ml_r < 40 && ml_a > 200, "middle broken left edge NOT stroked: r={ml_r}, a={ml_a}");
    assert!(mr_r < 40 && mr_a > 200, "middle broken right edge NOT stroked: r={mr_r}, a={mr_a}");
    assert!(mt_r > 180 && mb_r > 180, "middle top/bottom stroked: top={mt_r}, bot={mb_r}");

    let l_cy = last.rect[1] + last.rect[3] * 0.5;
    let l_cx = last.rect[0] + last.rect[2] * 0.5;
    let (ll_r, ll_a) = red_at(last.rect[0] + 0.5, l_cy);
    let (lr_r, lr_a) = red_at(last.rect[0] + last.rect[2] - 0.5, l_cy);
    let (lt_r, _) = red_at(l_cx, last.rect[1] + 0.5);
    let (lb_r, _) = red_at(l_cx, last.rect[1] + last.rect[3] - 0.5);
    assert!(ll_r < 40 && ll_a > 200, "last broken left edge NOT stroked: r={ll_r}, a={ll_a}");
    assert!(lr_r > 180 && lr_a > 200, "last right edge stroked: r={lr_r}, a={lr_a}");
    assert!(lt_r > 180 && lb_r > 180, "last top/bottom stroked: top={lt_r}, bot={lb_r}");
}

#[test]
fn overline_paints_above_strike_and_underline_wraps_and_renders_pixels() {
    const SRC: &str = "OVER plain\nwrap this overlined text at narrow widths";
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().padding(12.0).child(
            rich(SRC, vec![Span::new(0, 4).underline(UNDER_C)])
                .key("ov")
                .font(TextStyle::new(14.0, 400.0).lh(22.0))
                .color(Color::WHITE)
                .w(140.0)
                .wrap()
                .strike(0, 4, Some(STRIKE_C))
                .overline(0, 4, Some(OVER_C))
                .overlines([(11, SRC.len(), Some(OVER_C)), (5, 5, Some(OVER_C)), (9, 6, Some(OVER_C))]),
        )
    }
    let mut rt = Runtime::new((), view, (240.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let overs: Vec<_> = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, OVER_C)).collect();
    let strikes: Vec<_> = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, STRIKE_C)).collect();
    let unders: Vec<_> = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, UNDER_C)).collect();

    assert!(overs.len() >= 3, "OVER + >=2 wrapped overline segments, got {}", overs.len());
    assert_eq!(strikes.len(), 1);
    assert_eq!(unders.len(), 1);
    assert!(
        overs[0].rect[1] < strikes[0].rect[1] && strikes[0].rect[1] < unders[0].rect[1],
        "expected overline y={} < strike y={} < underline y={}",
        overs[0].rect[1],
        strikes[0].rect[1],
        unders[0].rect[1],
    );

    // Off-screen CPU-boot pixel render proves the overline draws red pixels at its y row.
    let px = render_cpu(&rt, 240, 140);
    let ox = (overs[0].rect[0] + overs[0].rect[2] * 0.5).round() as usize;
    let oy = overs[0].rect[1].round() as usize;
    let idx = (oy * 240 + ox) * 4;
    // cpu_boot writes BGRA8: red channel sits at +2.
    assert!(px[idx + 2] > 180 && px[idx + 3] > 200, "overline pixel drawn at ({ox}, {oy}): {:?}", &px[idx..idx + 4]);
}

#[test]
fn text_input_overlines_persist_across_rebuilds_and_shift_across_ime_preedit() {
    struct App {
        edit: TextEdit,
        secure: bool,
    }
    let view = |s: &App, _: &mut Cx<App>| {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
            .key("field")
            .w(240.0)
            .overline(2, 8, Some(OVER_C))
            .overlines([(8, 11, None)])
            .spans(vec![Span::new(8, 11).color(VAL_BG)])
            .color(Color::WHITE)
            .font(TextStyle::new(14.0, 400.0).lh(20.0));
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

    let overlines_of = |rt: &Runtime<App>| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap()
            .text().unwrap().cold.overlines.clone()
    };
    assert_eq!(overlines_of(&rt), vec![(2, 8, Some(OVER_C)), (8, 11, None)]);
    assert!(rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, OVER_C)));

    // Preedit before the range shifts it right by 3 bytes ("abc").
    rt.update(|s, _| {
        s.edit.focused = true;
        s.edit.set_caret(0);
        s.edit.ime(&Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(overlines_of(&rt), vec![(5, 11, Some(OVER_C)), (11, 14, None)]);

    // Preedit inside 2..8 splits it cleanly around the preedit.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_caret(5);
        s.edit.ime(&Ime::Preedit("abc".into(), Some((3, 3)), Vec::new()));
    });
    rt.frame(0.0);
    assert_eq!(overlines_of(&rt), vec![(2, 5, Some(OVER_C)), (8, 11, Some(OVER_C)), (11, 14, None)]);

    // Secure fields conceal overlines.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.secure = true;
    });
    rt.frame(0.0);
    assert!(overlines_of(&rt).is_empty());
    assert!(!rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, OVER_C)));
}

#[test]
fn text_input_inline_code_box_layout_caret_selection_hit_and_wrap() {
    use crate::text::Affinity;
    use crate::{Mark, MarkRange, RichStyle};

    const BODY: &str = "hi code bye";
    const C0: usize = 3;
    const C1: usize = 7;
    const PAD: f32 = 4.0;

    let make_edit = || {
        let mut e = TextEdit::new(BODY).rich();
        e.set_marks(vec![MarkRange::new(C0..C1, Mark::Code)]);
        e
    };

    #[derive(Clone)]
    struct S {
        edit: TextEdit,
        code_box: Option<SpanBox>,
        wrap_w: Option<f32>,
    }

    let view = |s: &S, _: &mut Cx<S>| {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut f = text_input(&s.edit, style)
            .key("field")
            .rich_style(RichStyle { code_bg: VAL_BG, ..RichStyle::default() });
        if let Some(cb) = s.code_box {
            f = f.inline_code_box(cb);
        }
        if let Some(w) = s.wrap_w {
            f = f.wrap().w(w);
        } else {
            f = f.w(320.0);
        }
        col().child(f)
    };

    fn node_of<T>(rt: &Runtime<T>) -> &Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap()
    }

    // Default (no inline_code_box): keeps legacy paint-only Span::bg with bg_pad = 2.0.
    let mut legacy = Runtime::new(S { edit: make_edit(), code_box: None, wrap_w: None }, view, (360.0, 120.0), Env::new(true, 1.0));
    legacy.frame(0.0);
    let legacy_spec = node_of(&legacy).text().unwrap();
    assert!(legacy_spec.cold.span_boxes.is_empty());
    let legacy_code_span = legacy_spec.spans.iter().find(|sp| sp.mono).expect("mono span for Mark::Code");
    assert_eq!(legacy_code_span.bg, Some(VAL_BG));
    assert_eq!(legacy_code_span.bg_pad, 2.0);
    let lf = node_of(&legacy).text_layout().unwrap().view();
    let legacy_w = lf.full_width();
    let legacy_c0 = lf.caret(C0, Affinity::Downstream, 0.0).x0;
    let legacy_c1 = lf.caret(C1, Affinity::Upstream, 0.0).x0;
    let legacy_after = lf.caret(C1 + 1, Affinity::Downstream, 0.0).x0;

    // Zero-padding SpanBox: replaces Span::bg (inheriting RichStyle::code_bg), zero layout shift.
    let mut zero = Runtime::new(
        S { edit: make_edit(), code_box: Some(SpanBox::new().border(RING_C, 1.0)), wrap_w: None },
        view, (360.0, 120.0), Env::new(true, 1.0),
    );
    zero.frame(0.0);
    let zero_spec = node_of(&zero).text().unwrap();
    assert!(zero_spec.spans.iter().all(|sp| sp.bg.is_none()), "legacy Span::bg suppressed");
    assert_eq!(zero_spec.cold.span_boxes.len(), 1);
    assert_eq!(zero_spec.cold.span_boxes[0].style.bg_color(), Some(VAL_BG), "inherits RichStyle::code_bg");
    let zf = node_of(&zero).text_layout().unwrap().view();
    assert!((zf.full_width() - legacy_w).abs() < 0.01, "zero-pad SpanBox must not shift width");
    assert!((zf.caret(C0, Affinity::Downstream, 0.0).x0 - legacy_c0).abs() < 0.01);
    assert!((zf.caret(C1 + 1, Affinity::Downstream, 0.0).x0 - legacy_after).abs() < 0.01);

    // Padded SpanBox: 4 pt on each side shifts code glyphs by +4 and following glyphs by +8.
    let padded_box = SpanBox::new().bg(KEY_BG).border(RING_C, 1.0).pad_x(PAD, PAD);
    let mut padded = Runtime::new(
        S { edit: make_edit(), code_box: Some(padded_box), wrap_w: None },
        view, (360.0, 120.0), Env::new(true, 1.0),
    );
    padded.frame(0.0);
    let pf = node_of(&padded).text_layout().unwrap().view();
    assert!((pf.full_width() - legacy_w - 2.0 * PAD).abs() < 0.5, "width: legacy={legacy_w}, padded={}", pf.full_width());

    // Caret at leading edge sits inside padding on Downstream, outside on Upstream.
    let p_c0_out = pf.caret(C0, Affinity::Upstream, 0.0).x0;
    let p_c0_in = pf.caret(C0, Affinity::Downstream, 0.0).x0;
    let p_c1_in = pf.caret(C1, Affinity::Upstream, 0.0).x0;
    let p_c1_down = pf.caret(C1, Affinity::Downstream, 0.0).x0;
    let p_after = pf.caret(C1 + 1, Affinity::Downstream, 0.0).x0;
    assert!((p_c0_out - legacy_c0).abs() < 0.5, "upstream caret before box stays outside: {p_c0_out} vs {legacy_c0}");
    assert!((p_c0_in - (legacy_c0 + PAD)).abs() < 0.5, "downstream caret enters left padding: {p_c0_in} vs {legacy_c0}");
    assert!((p_c1_in - (legacy_c1 + PAD)).abs() < 0.5, "trailing caret sits inside right padding: {p_c1_in} vs {legacy_c1}");
    assert!((p_c1_down - p_c1_in).abs() < 0.01, "downstream trailing caret stays inside right padding");
    assert!((p_after - (legacy_after + 2.0 * PAD)).abs() < 0.5, "glyph after box shifts by 2*PAD: {p_after} vs {legacy_after}");

    // Selection rects: exact code range stops at inner glyph edges; spanning range bridges padding.
    let inner_sel = pf.range_boxes_with_lines(C0, C1, true);
    assert_eq!(inner_sel.len(), 1, "inner selection is one rect: {inner_sel:?}");
    assert!((inner_sel[0].0.x0 - p_c0_in).abs() < 0.5);
    assert!((inner_sel[0].0.x1 - p_c1_in).abs() < 0.5);
    let full_sel = pf.range_boxes_with_lines(0, BODY.len(), true);
    assert_eq!(full_sel.len(), 1, "selection across SpanBox bridges padding with no gaps: {full_sel:?}");

    // Hit-testing: left/right padding and shifted trailing glyph all agree with layout.
    let mid_y = pf.height() * 0.5;
    let hit_left_pad = pf.hit(p_c0_out + PAD * 0.5, mid_y);
    assert_eq!((hit_left_pad.index, hit_left_pad.side), (C0, Affinity::Downstream));
    let hit_right_pad = pf.hit(p_c1_in + PAD * 0.5, mid_y);
    assert_eq!((hit_right_pad.index, hit_right_pad.side), (C1, Affinity::Upstream));
    let hit_after = pf.hit(p_after + 0.5, mid_y);
    assert_eq!(hit_after.index, C1 + 1);

    // Paint: SpanBox rect is emitted with KEY_BG and RING_C border, and no legacy VAL_BG fill.
    let chip = padded.instances.iter().copied()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, KEY_BG))
        .expect("padded SpanBox rect painted");
    assert!(approx_color(&chip.border, RING_C));
    assert!((chip.rect[2] - ((p_c1_in - p_c0_in) + 2.0 * PAD)).abs() < 1.0, "chip width covers glyphs + 2*PAD: {:?}", chip.rect);
    assert!(!padded.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect) && approx_color(&q.fill, VAL_BG)));

    // Wrapping: a width that fits the unpadded line wraps once 2*PAD is reserved.
    let tight_w = legacy_w + PAD;
    let mut wrap_plain = Runtime::new(S { edit: make_edit(), code_box: None, wrap_w: Some(tight_w) }, view, (360.0, 120.0), Env::new(true, 1.0));
    wrap_plain.frame(0.0);
    let mut wrap_padded = Runtime::new(S { edit: make_edit(), code_box: Some(padded_box), wrap_w: Some(tight_w) }, view, (360.0, 120.0), Env::new(true, 1.0));
    wrap_padded.frame(0.0);
    let plain_h = node_of(&wrap_plain).text_layout().unwrap().view().height();
    let padded_h = node_of(&wrap_padded).text_layout().unwrap().view().height();
    assert!(padded_h > plain_h + 1.0, "padded SpanBox should trigger wrap: plain_h={plain_h}, padded_h={padded_h}");
}

#[test]
fn text_input_span_box_maps_preedit_conceal_mask_and_rebases_code_mark() {
    use crate::{Mark, MarkRange};

    let style = TextStyle::new(14.0, 400.0);
    let box_a = SpanBox::new().bg(KEY_BG).pad_x(4.0, 6.0);
    let box_b = SpanBox::new().bg(VAL_BG).pad_x(2.0, 2.0);

    // Explicit span_box shifts across preedit before it, splits with open edges around preedit
    // inside it, maps across concealed ranges, and disappears when masked.
    let mut e = TextEdit::new("hi code bye");
    e.focused = true;
    e.set_caret(0);
    e.ime(&Ime::Preedit("xyz".into(), Some((3, 3)), Vec::new()));
    let shifted = text_input(&e, style).span_box(3..7, box_a);
    let sb = &shifted.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(sb.len(), 1);
    assert_eq!((sb[0].start, sb[0].end, sb[0].style.pad_left(), sb[0].style.pad_right()), (6, 10, 4.0, 6.0));

    e.ime(&Ime::Preedit(String::new(), None, Vec::new()));
    e.set_caret(5);
    e.ime(&Ime::Preedit("ZZ".into(), Some((2, 2)), Vec::new()));
    let split = text_input(&e, style).span_box(3..7, box_a);
    let sb = &split.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(sb.len(), 2);
    assert_eq!((sb[0].start, sb[0].end, sb[0].style.pad_left(), sb[0].style.pad_right()), (3, 5, 4.0, 0.0));
    assert!(!sb[0].style.is_open_start() && sb[0].style.is_open_end());
    assert_eq!((sb[1].start, sb[1].end, sb[1].style.pad_left(), sb[1].style.pad_right()), (7, 9, 0.0, 6.0));
    assert!(sb[1].style.is_open_start() && !sb[1].style.is_open_end());

    e.ime(&Ime::Preedit(String::new(), None, Vec::new()));
    let concealed = text_input(&e, style).conceal([0..2]).span_box(3..7, box_a);
    let sb = &concealed.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(sb.len(), 1);
    assert_eq!((sb[0].start, sb[0].end), (1, 5));

    let masked = text_input(&e, style).span_box(3..7, box_a).secure();
    assert!(masked.text.as_ref().unwrap().cold.span_boxes.is_empty());

    // Mark::Code + inline_code_box: merges IME preedit inside code into one box, rebases on edit,
    // and lets an explicit overlapping span_box win.
    let mut rich = TextEdit::new("hi code bye").rich();
    rich.set_marks(vec![MarkRange::new(3..7, Mark::Code)]);
    rich.focused = true;
    rich.set_caret(5);
    rich.ime(&Ime::Preedit("ZZ".into(), Some((2, 2)), Vec::new()));
    let merged = text_input(&rich, style).inline_code_box(box_a);
    let sb = &merged.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(sb.len(), 1, "preedit inheriting Mark::Code merges into one SpanBox: {sb:?}");
    assert_eq!((sb[0].start, sb[0].end), (3, 9));

    rich.ime(&Ime::Preedit(String::new(), None, Vec::new()));
    rich.set_caret(0);
    rich.insert("ok ");
    let rebased = text_input(&rich, style).inline_code_box(box_a);
    let sb = &rebased.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(sb.len(), 1);
    assert_eq!((sb[0].start, sb[0].end), (6, 10));

    let overridden = text_input(&rich, style).inline_code_box(box_a).span_box(6..10, box_b);
    let sb = &overridden.text.as_ref().unwrap().cold.span_boxes;
    assert_eq!(sb.len(), 1);
    assert_eq!(sb[0].style.bg_color(), Some(VAL_BG));
}
