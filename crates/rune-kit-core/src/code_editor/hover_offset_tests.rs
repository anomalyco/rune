//! Headless tests for `CodeEditor` and `CodeView` `on_hover_offset` forwarding across collapsed
//! folds, multi-byte UTF-8, wrapped lines, horizontal scroll, gutter/fold buttons, padding,
//! blank trailing space, disabled editors, and secure buffers.

use rune::{Cx, Env, Runtime, TextEdit, col};

use super::{CodeEditor, CodeLayoutHandle, CodeView, FoldRange};
use crate::{Kit, State};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            return;
        }
    }
    panic!("never settled");
}

/// Window-space point inside the glyph starting at authored UTF-8 `byte` (using `handle` + the
/// presented rect of `"input"` or `"code"` so horizontal/vertical scrolls are already applied).
fn glyph_point<S: 'static>(
    rt: &Runtime<S>,
    text_key: &str,
    handle: &CodeLayoutHandle,
    src: &str,
    byte: usize,
    line_px: f32,
) -> (f32, f32) {
    let rect = find(rt, text_key)
        .unwrap_or_else(|| panic!("missing element {text_key:?}"))
        .rect;
    let p0 = handle.position_for_byte(byte).expect("layout snapshot published");
    let ch_len = src[byte..].chars().next().map_or(1, char::len_utf8);
    let next = (byte + ch_len).min(src.len());
    let p1 = handle.position_for_byte(next).unwrap_or([p0[0] + 7.0, p0[1]]);
    let x_local = if (p1[1] - p0[1]).abs() < 1.0 && p1[0] > p0[0] {
        (p0[0] + p1[0]) * 0.5
    } else {
        p0[0] + 3.0
    };
    (rect[0] + x_local, rect[1] + p0[1] + line_px * 0.5)
}

#[test]
fn code_editor_and_code_view_report_exact_source_bytes_across_folds_and_utf8() {
    // Includes multi-byte UTF-8 ("café", "🦀") and a collapsible body on lines 0..=3.
    const SRC: &str = "fn café() {\n    let hidden = 1;\n    let also = 2;\n}\nlet 🦀 = beta;";
    let cafe_e_acute = SRC.find('é').unwrap();
    let crab = SRC.find('🦀').unwrap();
    let beta_b = SRC.find("beta").unwrap();
    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();

    struct EdState {
        edit: TextEdit,
        handle: CodeLayoutHandle,
        events: Vec<Option<usize>>,
    }

    let mut rt_ed = Runtime::new(
        EdState {
            edit: TextEdit::new(SRC),
            handle: CodeLayoutHandle::new(),
            events: Vec::new(),
        },
        |s: &EdState, _: &mut Cx<EdState>| {
            let k = Kit::neutral(true);
            col().w(440.0).h(220.0).child(
                CodeEditor::new(&s.edit)
                    .fold(FoldRange::collapsed(0, 3))
                    .layout_handle(&s.handle)
                    .on_edit(|s: &mut EdState| &mut s.edit)
                    .on_hover_offset(|s: &mut EdState, off, tx| {
                        tx.live_only();
                        s.events.push(off);
                    })
                    .build(&k),
            )
        },
        (440.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_ed.frame(0.0);
    settle(&mut rt_ed);

    struct CvState {
        handle: CodeLayoutHandle,
        events: Vec<Option<usize>>,
    }

    let mut rt_cv = Runtime::new(
        CvState { handle: CodeLayoutHandle::new(), events: Vec::new() },
        |s: &CvState, _: &mut Cx<CvState>| {
            let k = Kit::neutral(true);
            col().w(440.0).h(220.0).child(
                CodeView::new(SRC)
                    .fold(FoldRange::collapsed(0, 3))
                    .layout_handle(&s.handle)
                    .on_hover_offset(|s: &mut CvState, off, tx| {
                        tx.live_only();
                        s.events.push(off);
                    })
                    .build(&k),
            )
        },
        (440.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_cv.frame(0.0);
    settle(&mut rt_cv);

    // 1. Multi-byte UTF-8 before fold ('é') and after collapsed fold ('🦀' and 'b' of "beta").
    let ed_handle = rt_ed.state.handle.clone();
    let cv_handle = rt_cv.state.handle.clone();
    for &target in &[cafe_e_acute, crab, beta_b] {
        let (ex, ey) = glyph_point(&rt_ed, "input", &ed_handle, SRC, target, line_px);
        rt_ed.pointer_move(ex, ey);
        rt_ed.frame(1.0 / 60.0);
        assert_eq!(rt_ed.state.events.last(), Some(&Some(target)), "CodeEditor byte {target}");

        let (cx, cy) = glyph_point(&rt_cv, "code", &cv_handle, SRC, target, line_px);
        rt_cv.pointer_move(cx, cy);
        rt_cv.frame(1.0 / 60.0);
        assert_eq!(rt_cv.state.events.last(), Some(&Some(target)), "CodeView byte {target}");
    }

    // 2. Hovering gutter, fold button, padding, and blank trailing space all clear to None.
    let ed_gutter = find(&rt_ed, "gutter").expect("editor gutter").rect;
    let ed_fold = find(&rt_ed, "fold-0").expect("editor fold-0").rect;
    let ed_pane = find(&rt_ed, "code-pane").expect("editor code-pane").rect;
    let ed_input = find(&rt_ed, "input").expect("editor input").rect;

    rt_ed.pointer_move(ed_gutter[0] + 4.0, ed_gutter[1] + 12.0);
    rt_ed.frame(1.0 / 60.0);
    assert_eq!(rt_ed.state.events.last(), Some(&None), "CodeEditor gutter -> None");

    let (bx, by) = glyph_point(&rt_ed, "input", &ed_handle, SRC, beta_b, line_px);
    rt_ed.pointer_move(bx, by);
    rt_ed.frame(1.0 / 60.0);
    assert_eq!(rt_ed.state.events.last(), Some(&Some(beta_b)));

    rt_ed.pointer_move(ed_fold[0] + ed_fold[2] * 0.5, ed_fold[1] + ed_fold[3] * 0.5);
    rt_ed.frame(1.0 / 60.0);
    assert_eq!(rt_ed.state.events.last(), Some(&None), "CodeEditor fold button -> None");

    rt_ed.pointer_move(bx, by);
    rt_ed.frame(1.0 / 60.0);
    rt_ed.pointer_move(ed_pane[0] + 2.0, ed_pane[1] + 2.0);
    rt_ed.frame(1.0 / 60.0);
    assert_eq!(rt_ed.state.events.last(), Some(&None), "CodeEditor padding -> None");

    rt_ed.pointer_move(bx, by);
    rt_ed.frame(1.0 / 60.0);
    rt_ed.pointer_move(ed_input[0] + ed_input[2] - 4.0, by);
    rt_ed.frame(1.0 / 60.0);
    assert_eq!(rt_ed.state.events.last(), Some(&None), "CodeEditor blank trailing space -> None");

    let cv_gutter = find(&rt_cv, "gutter").expect("view gutter").rect;
    let cv_fold = find(&rt_cv, "fold-0").expect("view fold-0").rect;
    let cv_pane = find(&rt_cv, "code-pane").expect("view code-pane").rect;
    let cv_code = find(&rt_cv, "code").expect("view code").rect;

    rt_cv.pointer_move(cv_gutter[0] + 4.0, cv_gutter[1] + 12.0);
    rt_cv.frame(1.0 / 60.0);
    assert_eq!(rt_cv.state.events.last(), Some(&None), "CodeView gutter -> None");

    let (cbx, cby) = glyph_point(&rt_cv, "code", &cv_handle, SRC, beta_b, line_px);
    rt_cv.pointer_move(cbx, cby);
    rt_cv.frame(1.0 / 60.0);
    assert_eq!(rt_cv.state.events.last(), Some(&Some(beta_b)));

    rt_cv.pointer_move(cv_fold[0] + cv_fold[2] * 0.5, cv_fold[1] + cv_fold[3] * 0.5);
    rt_cv.frame(1.0 / 60.0);
    assert_eq!(rt_cv.state.events.last(), Some(&None), "CodeView fold button -> None");

    rt_cv.pointer_move(cbx, cby);
    rt_cv.frame(1.0 / 60.0);
    rt_cv.pointer_move(cv_pane[0] + 2.0, cv_pane[1] + 2.0);
    rt_cv.frame(1.0 / 60.0);
    assert_eq!(rt_cv.state.events.last(), Some(&None), "CodeView padding -> None");

    rt_cv.pointer_move(cbx, cby);
    rt_cv.frame(1.0 / 60.0);
    rt_cv.pointer_move(cv_code[0] + cv_code[2] - 4.0, cby);
    rt_cv.frame(1.0 / 60.0);
    assert_eq!(rt_cv.state.events.last(), Some(&None), "CodeView blank trailing space -> None");
}

#[test]
fn code_editor_and_code_view_hover_offset_wrapped_and_horizontally_scrolled() {
    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();

    // 1. Wrapped line: second visual row maps back to exact source byte.
    const WRAP_SRC: &str = "alpha beta gamma delta epsilon zeta eta theta iota";
    let zeta_byte = WRAP_SRC.find("zeta").unwrap();

    struct WrapState {
        edit: TextEdit,
        ed_handle: CodeLayoutHandle,
        cv_handle: CodeLayoutHandle,
        ed_events: Vec<Option<usize>>,
        cv_events: Vec<Option<usize>>,
    }

    let mut rt_wrap = Runtime::new(
        WrapState {
            edit: TextEdit::new(WRAP_SRC),
            ed_handle: CodeLayoutHandle::new(),
            cv_handle: CodeLayoutHandle::new(),
            ed_events: Vec::new(),
            cv_events: Vec::new(),
        },
        |s: &WrapState, _: &mut Cx<WrapState>| {
            let k = Kit::neutral(true);
            col().w(240.0).h(260.0).gap(8.0)
                .child(
                    CodeEditor::new(&s.edit)
                        .key("ed")
                        .width(Some(220.0))
                        .wrap(true)
                        .rows(4)
                        .layout_handle(&s.ed_handle)
                        .on_edit(|s: &mut WrapState| &mut s.edit)
                        .on_hover_offset(|s: &mut WrapState, off, tx| {
                            tx.live_only();
                            s.ed_events.push(off);
                        })
                        .build(&k),
                )
                .child(
                    CodeView::new(WRAP_SRC)
                        .key("cv")
                        .width(Some(220.0))
                        .wrap(true)
                        .rows(4)
                        .layout_handle(&s.cv_handle)
                        .on_hover_offset(|s: &mut WrapState, off, tx| {
                            tx.live_only();
                            s.cv_events.push(off);
                        })
                        .build(&k),
                )
        },
        (240.0, 260.0),
        Env::new(true, 1.0),
    );
    rt_wrap.frame(0.0);
    settle(&mut rt_wrap);

    let ed_h = rt_wrap.state.ed_handle.clone();
    let cv_h = rt_wrap.state.cv_handle.clone();
    assert!(ed_h.position_for_byte(zeta_byte).unwrap()[1] > 0.0, "zeta must wrap onto a lower row");
    assert!(cv_h.position_for_byte(zeta_byte).unwrap()[1] > 0.0, "CodeView zeta must wrap onto a lower row");

    let (ex, ey) = glyph_point(&rt_wrap, "input", &ed_h, WRAP_SRC, zeta_byte, line_px);
    rt_wrap.pointer_move(ex, ey);
    rt_wrap.frame(1.0 / 60.0);
    assert_eq!(rt_wrap.state.ed_events.last(), Some(&Some(zeta_byte)));

    let (cx, cy) = glyph_point(&rt_wrap, "code", &cv_h, WRAP_SRC, zeta_byte, line_px);
    rt_wrap.pointer_move(cx, cy);
    rt_wrap.frame(1.0 / 60.0);
    assert_eq!(rt_wrap.state.cv_events.last(), Some(&Some(zeta_byte)));

    // 2. Unwrapped horizontally scrolled line: scrolling scroll-x reveals distant token accurately.
    let long_src = format!("{}TARGET_TOKEN", "x".repeat(80));
    let target_byte = long_src.find("TARGET_TOKEN").unwrap();

    struct ScrollState {
        src: String,
        edit: TextEdit,
        ed_handle: CodeLayoutHandle,
        cv_handle: CodeLayoutHandle,
        ed_events: Vec<Option<usize>>,
        cv_events: Vec<Option<usize>>,
    }

    let mut rt_sc = Runtime::new(
        ScrollState {
            src: long_src.clone(),
            edit: TextEdit::new(&long_src),
            ed_handle: CodeLayoutHandle::new(),
            cv_handle: CodeLayoutHandle::new(),
            ed_events: Vec::new(),
            cv_events: Vec::new(),
        },
        |s: &ScrollState, _: &mut Cx<ScrollState>| {
            let k = Kit::neutral(true);
            col().w(260.0).h(200.0).gap(8.0)
                .child(
                    CodeEditor::new(&s.edit)
                        .key("ed")
                        .width(Some(240.0))
                        .rows(2)
                        .layout_handle(&s.ed_handle)
                        .on_edit(|s: &mut ScrollState| &mut s.edit)
                        .on_hover_offset(|s: &mut ScrollState, off, tx| {
                            tx.live_only();
                            s.ed_events.push(off);
                        })
                        .build(&k),
                )
                .child(
                    CodeView::new(&s.src)
                        .key("cv")
                        .width(Some(240.0))
                        .rows(2)
                        .layout_handle(&s.cv_handle)
                        .on_hover_offset(|s: &mut ScrollState, off, tx| {
                            tx.live_only();
                            s.cv_events.push(off);
                        })
                        .build(&k),
                )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_sc.frame(0.0);
    settle(&mut rt_sc);

    let ed_sc_path = rt_sc
        .elements()
        .into_iter()
        .find(|e| e.path.contains("ed/") && e.key.as_deref() == Some("scroll-x"))
        .expect("editor scroll-x")
        .path;
    let cv_sc_path = rt_sc
        .elements()
        .into_iter()
        .find(|e| e.path.contains("cv/") && e.key.as_deref() == Some("scroll-x"))
        .expect("view scroll-x")
        .path;
    let target_x = rt_sc.state.ed_handle.x_for_byte(target_byte).unwrap();
    let scroll_x = (target_x - 40.0).max(0.0);
    rt_sc.update(move |_, tx| {
        tx.scroll_to_instant(ed_sc_path.as_str(), scroll_x, 0.0);
        tx.scroll_to_instant(cv_sc_path.as_str(), scroll_x, 0.0);
    });
    rt_sc.frame(1.0 / 60.0);
    if let Some(due) = rt_sc.wake_deadline() {
        rt_sc.frame((due - rt_sc.clock).max(0.0) + 1e-4);
    }
    settle(&mut rt_sc);

    let ed_h2 = rt_sc.state.ed_handle.clone();
    let cv_h2 = rt_sc.state.cv_handle.clone();
    let (sex, sey) = glyph_point(&rt_sc, "input", &ed_h2, &long_src, target_byte, line_px);
    rt_sc.pointer_move(sex, sey);
    rt_sc.frame(1.0 / 60.0);
    assert_eq!(rt_sc.state.ed_events.last(), Some(&Some(target_byte)));

    let (scx, scy) = glyph_point(&rt_sc, "code", &cv_h2, &long_src, target_byte, line_px);
    rt_sc.pointer_move(scx, scy);
    rt_sc.frame(1.0 / 60.0);
    assert_eq!(rt_sc.state.cv_events.last(), Some(&Some(target_byte)));
}

#[test]
fn code_editor_disabled_and_secure_never_report_hover_offsets() {
    const SRC: &str = "secret_token_value";
    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();

    struct GuardState {
        edit: TextEdit,
        disabled: bool,
        handle: CodeLayoutHandle,
        events: Vec<Option<usize>>,
    }

    let mut rt = Runtime::new(
        GuardState {
            edit: TextEdit::new(SRC),
            disabled: true,
            handle: CodeLayoutHandle::new(),
            events: Vec::new(),
        },
        |s: &GuardState, _: &mut Cx<GuardState>| {
            let k = Kit::neutral(true);
            let mut ed = CodeEditor::new(&s.edit)
                .layout_handle(&s.handle)
                .on_edit(|s: &mut GuardState| &mut s.edit)
                .on_hover_offset(|s: &mut GuardState, off, tx| {
                    tx.live_only();
                    s.events.push(off);
                });
            if s.disabled {
                ed = ed.state(State::Disabled);
            }
            col().w(360.0).h(120.0).child(ed.build(&k))
        },
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    let handle = rt.state.handle.clone();
    let (gx, gy) = glyph_point(&rt, "input", &handle, SRC, 2, line_px);
    rt.pointer_move(gx, gy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty(), "disabled CodeEditor must never fire on_hover_offset");

    // Re-enable, mark secure, and hover: secure buffer never leaks offsets.
    rt.update(|s, _| {
        s.disabled = false;
        s.edit.set_secure(true);
    });
    settle(&mut rt);
    rt.pointer_move(gx + 1.0, gy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty(), "secure CodeEditor must never fire on_hover_offset");
}