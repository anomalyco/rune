use rune::text::Affinity;
use rune::{Cx, El, Env, Runtime, TextCaretGeometry, TextEdit, TextStyle, col, text_input};

struct State {
    edit: TextEdit,
    secret: TextEdit,
    caret: Option<TextCaretGeometry>,
    rects: Vec<[f32; 4]>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let st = TextStyle::new(14.0, 400.0);
    col()
        .size(120.0, 220.0)
        .child(text_input(&s.edit, st).key("f").w_full().on_edit(|s: &mut State| &mut s.edit))
        .child(text_input(&s.secret, st).key("sec").secure().w_full().on_edit(|s: &mut State| &mut s.secret))
}

fn make(text: &str) -> Runtime<State> {
    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new(text),
            secret: TextEdit::new("hunter2"),
            caret: None,
            rects: Vec::new(),
        },
        view,
        (120.0, 220.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt
}

#[test]
fn caret_geometry_respects_soft_wrap_affinity_hard_breaks_and_unfocused_fields() {
    let text = "alpha beta gamma delta epsilon\nshort";
    let rt = make(text);
    assert!(!rt.state.edit.focused);

    let first = rt.text_line("f", 0).unwrap();
    let wrap = first.next.expect("first paragraph should soft-wrap at 120 pt");
    assert!(wrap < text.find('\n').unwrap());

    let up = rt.text_caret_geometry("f", wrap, Affinity::Upstream).unwrap();
    let down = rt.text_caret_geometry("f", wrap, Affinity::Downstream).unwrap();
    assert_eq!(up.row_start, 0);
    assert_eq!(up.row_end, wrap);
    assert_eq!(down.row_start, wrap);
    assert!(down.row_end > wrap);
    assert!(down.rect[1] > up.rect[1], "downstream sits on the next visual row: up={up:?} down={down:?}");

    // Past-end byte clamps to the end of the last row.
    let end = rt.text_caret_geometry("f", 999, Affinity::Downstream).unwrap();
    assert_eq!(end.row_end, text.len());

    // Missing and secure fields return None.
    assert_eq!(rt.text_caret_geometry("missing", 0, Affinity::Downstream), None);
    assert_eq!(rt.text_caret_geometry("sec", 0, Affinity::Downstream), None);
}

#[test]
fn range_rects_cover_wrapped_rows_and_work_through_tx() {
    let text = "alpha beta gamma delta epsilon";
    let mut rt = make(text);

    let rects = rt.text_range_rects("f", 0..text.len());
    assert!(rects.len() >= 2, "expected wrapped rows, got {rects:?}");
    for w in rects.windows(2) {
        assert!(w[1][1] >= w[0][1] + w[0][3] - 0.5, "rows should stack vertically: {w:?}");
    }
    assert!(rt.text_range_rects("f", 3..3).is_empty());
    #[allow(clippy::reversed_empty_ranges)]
    let reversed = 5..2;
    assert!(rt.text_range_rects("f", reversed).is_empty());
    assert!(rt.text_range_rects("missing", 0..4).is_empty());
    assert!(rt.text_range_rects("sec", 0..4).is_empty());

    let expected_caret = rt.text_caret_geometry("f", 0, Affinity::Downstream);
    let len = text.len();
    rt.update(|_, tx| {
        tx.text_caret_geometry("f", 0, Affinity::Downstream, |s: &mut State, g, _| s.caret = g);
        tx.text_range_rects("f", 0..len, |s: &mut State, r, _| s.rects = r);
    });
    rt.frame(0.0);
    assert_eq!(rt.state.caret, expected_caret);
    assert_eq!(rt.state.rects, rects);
}
