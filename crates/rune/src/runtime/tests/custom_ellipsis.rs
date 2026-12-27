//! Headless Runtime tests for `El::ellipsis` and `El::ellipsis_el` (#12798).

use super::*;
use crate::color::Color;
use crate::el::{col, el, text, text_input};
use crate::{Env, TextEdit, TextStyle};

fn body_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn drawn_text_of<S: 'static>(rt: &Runtime<S>, key: &str) -> (String, bool) {
    let (_, n) = rt
        .core()
        .tree
        .walk_nodes()
        .find(|(_, n)| n.key.as_deref() == Some(key))
        .expect("keyed text node");
    let spec = n.text_spec().expect("text spec");
    let raw = spec.content_str();
    match n.elided {
        Some(e) => (e.drawn_text(spec, raw), true),
        None => (raw.to_owned(), false),
    }
}

fn find_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

#[test]
fn custom_ellipsis_string_applies_to_end_head_middle_and_max_lines() {
    const LONG: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w(220.0)
            .child(text(LONG).key("end").w(120.0).font(body_style()).truncate().ellipsis(" ..."))
            .child(text(LONG).key("head").w(120.0).font(body_style()).truncate_head().ellipsis("[..] "))
            .child(text(LONG).key("mid").w(140.0).font(body_style()).truncate_middle().ellipsis(" ~ "))
            .child(text(LONG).key("clamp").w(120.0).font(body_style()).wrap().max_lines(2).ellipsis(" [more]"))
            .child(text("short").key("fit").w(200.0).font(body_style()).truncate().ellipsis(" ..."))
    }
    let mut rt = Runtime::new((), view, (260.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let (end_s, end_cut) = drawn_text_of(&rt, "end");
    assert!(end_cut && end_s.ends_with(" ..."), "unexpected end truncation: {end_s:?}");

    let (head_s, head_cut) = drawn_text_of(&rt, "head");
    assert!(head_cut && head_s.starts_with("[..] "), "unexpected head truncation: {head_s:?}");

    let (mid_s, mid_cut) = drawn_text_of(&rt, "mid");
    assert!(mid_cut && mid_s.contains(" ~ "), "unexpected middle truncation: {mid_s:?}");

    let (clamp_s, clamp_cut) = drawn_text_of(&rt, "clamp");
    assert!(clamp_cut && clamp_s.ends_with(" [more]"), "unexpected max_lines truncation: {clamp_s:?}");

    let (fit_s, fit_cut) = drawn_text_of(&rt, "fit");
    assert!(!fit_cut && fit_s == "short", "fitting text must not be cut: {fit_s:?}");

    // Authored text stays intact for inspection / accessibility.
    let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("end")).expect("end element");
    assert_eq!(info.text.as_deref(), Some(LONG));
}

#[test]
fn ellipsis_el_sits_on_third_line_is_pressable_reflows_and_hides_when_fitting() {
    const COPY: &str = "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty.";
    struct S {
        width: f32,
        presses: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let more = text("… Show more")
            .key("more")
            .font(body_style())
            .color(Color::WHITE)
            .on_press(|s: &mut S| s.presses += 1);
        col().padding(8.0).child(
            text(COPY)
                .key("para")
                .w(s.width)
                .font(body_style())
                .wrap()
                .max_lines(3)
                .ellipsis_el(more),
        )
    }

    let mut rt = Runtime::new(S { width: 180.0, presses: 0 }, view, (1200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let para_r = find_rect(&rt, "para").expect("para rect");
    let more_r = find_rect(&rt, "more").expect("more rect when clamped");
    let (drawn_180, cut_180) = drawn_text_of(&rt, "para");
    assert!(cut_180, "paragraph must be clamped at 180pt");
    assert!(!drawn_180.ends_with('…'), "ellipsis_el omits default text ellipsis unless El::ellipsis is set");
    assert!(more_r[2] > 10.0 && more_r[3] > 10.0, "more button must have non-zero size: {more_r:?}");
    // Sits on the 3rd line (y around para_y + 40 for lh=20), inside the paragraph's right edge.
    assert!(more_r[1] >= para_r[1] + 35.0 && more_r[1] + more_r[3] <= para_r[1] + para_r[3] + 1.0, "more={more_r:?} para={para_r:?}");
    assert!(more_r[0] + more_r[2] <= para_r[0] + para_r[2] + 1.0, "more={more_r:?} overflows para={para_r:?}");

    // Clicking "… Show more" fires its press handler.
    let (mx, my) = (more_r[0] + more_r[2] * 0.5, more_r[1] + more_r[3] * 0.5);
    rt.pointer_move(mx, my);
    rt.pointer_down(mx, my);
    rt.pointer_up(mx, my);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1, "ellipsis_el must be pressable");

    // Widen slightly (still clamped): more text fits and "… Show more" stays on the 3rd line within bounds.
    rt.update(|s, tx| {
        s.width = 240.0;
        tx.instant();
    });
    rt.frame(0.0);
    let para_240 = find_rect(&rt, "para").expect("para rect at 240");
    let more_240 = find_rect(&rt, "more").expect("more rect at 240");
    let (drawn_240, cut_240) = drawn_text_of(&rt, "para");
    assert!(cut_240 && drawn_240.len() > drawn_180.len(), "wider box should keep more text: {} vs {}", drawn_240.len(), drawn_180.len());
    assert!(more_240[0] + more_240[2] <= para_240[0] + para_240[2] + 1.0, "more={more_240:?} overflows para={para_240:?}");
    assert!(more_240[1] >= para_240[1] + 35.0, "more stays on 3rd line: {more_240:?} vs {para_240:?}");

    // Widen enough that the full paragraph fits: "… Show more" disappears and cannot be pressed.
    rt.update(|s, tx| {
        s.width = 1100.0;
        tx.instant();
    });
    rt.frame(0.0);
    let (_, cut_wide) = drawn_text_of(&rt, "para");
    assert!(!cut_wide, "paragraph must fit at 1100pt");
    let more_wide = find_rect(&rt, "more");
    assert!(more_wide.is_none_or(|r| r[2] == 0.0 && r[3] == 0.0), "ellipsis_el must hide when nothing is cut: {more_wide:?}");
    let more_idx = rt.core().tree.walk_nodes().find(|(_, n)| n.key.as_deref() == Some("more")).expect("more slot").0;
    assert!(crate::runtime::commit::inline::is_elided_inline_child_tree(&rt.core().tree, rt.core().geom(), more_idx));

    // Edge cases: ignored on text_input and non-text elements; calling twice replaces the child.
    let edit = TextEdit::new("hello");
    let field = text_input(&edit, body_style()).ellipsis("...").ellipsis_el(text("more"));
    assert!(field.text.as_ref().unwrap().cold.ellipsis.is_none());
    assert!(field.text.as_ref().unwrap().cold.ellipsis_el.is_none());
    let plain = el().ellipsis_el(text("more"));
    assert!(plain.children.is_empty());
    let replaced = text("hello").ellipsis_el(text("a")).ellipsis_el(text("b"));
    assert_eq!(replaced.children.len(), 1);
}
