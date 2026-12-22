use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, TextEdit, col, el, row};

use super::GutterCaches;
use crate::code_editor::{CodeLayoutHandle, PAD_Y};
use crate::syntax::hash_of;
use crate::{CodeEditor, CodeView, Kit};

fn find_under<S: 'static>(rt: &Runtime<S>, ancestor: &str, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && e.path.split('/').any(|seg| seg == ancestor))
}

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn js_fixture() -> String {
    // 54 chars: wraps to >= 2 visual rows inside a 260 pt column (~204 pt text width) while
    // staying on 1 visual row inside a 640 pt column (~584 pt text width).
    "const msg = \"alpha beta gamma delta epsilon zeta eta\";\nconst lineTwo = 42;\nconst lineThree = true;".to_string()
}

#[test]
fn sibling_code_editors_from_one_helper_keep_distinct_wrap_widths_and_settle_once() {
    std::thread::spawn(|| {
        #[track_caller]
        fn build_script_editor(
            k: &Kit,
            code: &TextEdit,
            layout: &CodeLayoutHandle,
            lens: impl for<'a> Fn(&'a mut App) -> &'a mut TextEdit + 'static,
        ) -> El {
            CodeEditor::new(code)
                .plain()
                .label("Script")
                .language("javascript")
                .wrap(true)
                .height(220.0)
                .layout_handle(layout)
                .on_edit(lens)
                .build(k)
        }

        struct App {
            panes: [TextEdit; 2],
            layouts: [CodeLayoutHandle; 2],
            builds: Rc<Cell<usize>>,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            s.builds.set(s.builds.get() + 1);
            let k = Kit::neutral(true);
            let widths = [260.0f32, 640.0f32];
            let keys = ["pane-0", "pane-1"];
            let mut r = row().w_full();
            for idx in 0..2 {
                let ed = build_script_editor(&k, &s.panes[idx], &s.layouts[idx], move |st: &mut App| {
                    &mut st.panes[idx]
                });
                r = r.child(col().key(keys[idx]).w(widths[idx]).child(ed));
            }
            r
        }

        let src = js_fixture();
        let mut e0 = TextEdit::new(&src);
        let mut e1 = TextEdit::new(&src);
        let line2_start = e0.line_range(1).start;
        e0.set_caret(line2_start);
        e1.set_caret(line2_start);

        let l0 = CodeLayoutHandle::new();
        let l1 = CodeLayoutHandle::new();
        let builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            App { panes: [e0, e1], layouts: [l0.clone(), l1.clone()], builds: Rc::clone(&builds) },
            view,
            (960.0, 280.0),
            Env::new(true, 1.0),
        );

        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(2.0 / 60.0);
        assert!(l0.is_wrap_settled() && l1.is_wrap_settled());

        // Zero further commits after Frame 1 settle.
        builds.set(0);
        for step in 3..6 {
            rt.frame(step as f64 / 60.0);
        }
        assert_eq!(builds.get(), 0, "settled sibling editors must trigger zero further view commits");

        let w0 = l0.snapshot().unwrap().wrap_width().expect("narrow wrap width");
        let w1 = l1.snapshot().unwrap().wrap_width().expect("wide wrap width");
        assert!(w1 > w0 + 300.0, "distinct columns must retain distinct wrap widths ({w0} vs {w1})");

        let g0 = find_under(&rt, "pane-0", "gutter-numbers").and_then(|e| e.text).expect("pane-0 gutter");
        let g1 = find_under(&rt, "pane-1", "gutter-numbers").and_then(|e| e.text).expect("pane-1 gutter");
        let rows0 = g0.split('\n').count();
        let rows1 = g1.split('\n').count();
        assert!(rows0 > rows1, "narrow pane must wrap to more gutter rows ({rows0} vs {rows1})");
        assert_eq!(rows1, 3, "wide 640pt pane must keep all 3 lines unwrapped");

        // Line-2 active-line Y coordinate aligns with each snapshot's line-2 Y coordinate.
        let s0_y = l0.snapshot().unwrap().visible_line(1).expect("narrow line 2").y;
        let s1_y = l1.snapshot().unwrap().visible_line(1).expect("wide line 2").y;
        assert!(s0_y > s1_y, "narrow line 2 must sit lower than wide line 2 ({s0_y} vs {s1_y})");
        let cp0 = find_under(&rt, "pane-0", "code-pane").expect("pane-0 code-pane").rect;
        let al0 = find_under(&rt, "pane-0", "active-line").expect("pane-0 active-line").rect;
        let cp1 = find_under(&rt, "pane-1", "code-pane").expect("pane-1 code-pane").rect;
        let al1 = find_under(&rt, "pane-1", "active-line").expect("pane-1 active-line").rect;
        assert!((al0[1] - (cp0[1] + PAD_Y + s0_y)).abs() <= 0.5);
        assert!((al1[1] - (cp1[1] + PAD_Y + s1_y)).abs() <= 0.5);
    })
    .join()
    .unwrap();
}

#[test]
fn sibling_collapse_never_strands_visible_sibling_and_explicit_zero_width_stays_unsettled() {
    std::thread::spawn(|| {
        // 1. Sibling CodeEditor collapse (w(0.0)) followed by a same-size edit on the visible
        //    sibling must keep the visible sibling settled and accurately wrapped.
        fn make_ed(
            k: &Kit,
            code: &TextEdit,
            layout: &CodeLayoutHandle,
            lens: impl for<'a> Fn(&'a mut EdApp) -> &'a mut TextEdit + 'static,
        ) -> El {
            CodeEditor::new(code)
                .plain()
                .label("Script")
                .wrap(true)
                .height(220.0)
                .layout_handle(layout)
                .on_edit(lens)
                .build(k)
        }
        struct EdApp {
            left: TextEdit,
            right: TextEdit,
            left_w: f32,
            right_w: f32,
            left_layout: CodeLayoutHandle,
            right_layout: CodeLayoutHandle,
        }
        fn ed_view(s: &EdApp, _: &mut Cx<EdApp>) -> El {
            let k = Kit::neutral(true);
            row()
                .w_full()
                .child(col().key("left").w(s.left_w).child(make_ed(&k, &s.left, &s.left_layout, |st| &mut st.left)))
                .child(col().key("right").w(s.right_w).child(make_ed(&k, &s.right, &s.right_layout, |st| &mut st.right)))
        }

        let src = js_fixture();
        let left_l = CodeLayoutHandle::new();
        let right_l = CodeLayoutHandle::new();
        let mut rt = Runtime::new(
            EdApp {
                left: TextEdit::new(&src),
                right: TextEdit::new(&src),
                left_w: 260.0,
                right_w: 260.0,
                left_layout: left_l.clone(),
                right_layout: right_l.clone(),
            },
            ed_view,
            (600.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(2.0 / 60.0);
        assert!(left_l.is_wrap_settled() && right_l.is_wrap_settled());
        let right_w_before = right_l.text_rect().expect("right text rect")[2];
        let right_gutter_before = find_under(&rt, "right", "gutter-numbers").and_then(|e| e.text).expect("right gutter");
        assert!(right_gutter_before.contains("\n\n"), "visible sibling must wrap before collapse");

        // Collapse left sibling to w(0.0).
        rt.update(|s, tx| {
            s.left_w = 0.0;
            tx.instant();
        });
        rt.frame(3.0 / 60.0);
        rt.frame(4.0 / 60.0);
        assert!(!left_l.is_wrap_settled(), "collapsed sibling must be unsettled");
        assert!(right_l.is_wrap_settled(), "visible sibling must stay settled after peer collapses");

        // Perform a same-size 1-char edit on the visible sibling (layout rect unchanged).
        rt.update(|s, _| {
            let r = s.right.line_range(1);
            s.right.set_selection(r.end - 1, r.end);
            s.right.insert("9");
        });
        rt.frame(5.0 / 60.0);
        rt.frame(6.0 / 60.0);
        assert!(right_l.is_wrap_settled(), "visible sibling must never strand in wrap_pending");
        assert_eq!(right_l.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(right_w_before.to_bits()));
        let right_gutter_after = find_under(&rt, "right", "gutter-numbers").and_then(|e| e.text).expect("right gutter");
        assert_eq!(right_gutter_after, right_gutter_before);

        // 2. Explicit wrap_width inside a w(0.0) collapsed container must NOT record settled == true
        //    until laid out with positive width.
        struct ExpApp {
            code: TextEdit,
            w: f32,
            layout: CodeLayoutHandle,
        }
        fn exp_view(s: &ExpApp, _: &mut Cx<ExpApp>) -> El {
            let k = Kit::neutral(true);
            // Wrap the fixed-width column inside `row().w_full()` (matching `ed_view`) so
            // `apply_root_sizing` does not overwrite `s.w` with the viewport width.
            row().w_full().child(
                col().w(s.w).child(
                    CodeEditor::new(&s.code)
                        .plain()
                        .wrap(true)
                        .wrap_width(Some(180.0))
                        .height(160.0)
                        .layout_handle(&s.layout)
                        .on_edit(|st: &mut ExpApp| &mut st.code)
                        .build(&k),
                ),
            )
        }
        let exp_l = CodeLayoutHandle::new();
        let mut exp_rt = Runtime::new(
            ExpApp { code: TextEdit::new(&src), w: 0.0, layout: exp_l.clone() },
            exp_view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        exp_rt.frame(0.0);
        exp_rt.frame(1.0 / 120.0);
        assert!(!exp_l.is_wrap_settled(), "explicit wrap_width at w(0.0) must not record settled == true");
        exp_rt.update(|s, tx| {
            s.w = 260.0;
            tx.instant();
        });
        exp_rt.frame(1.0 / 60.0);
        exp_rt.frame(2.0 / 60.0);
        assert!(exp_l.is_wrap_settled(), "widening explicit wrap_width container must settle");
    })
    .join()
    .unwrap();
}

#[test]
fn sibling_code_views_with_identical_str_isolate_with_and_without_explicit_keys() {
    std::thread::spawn(|| {
        fn build_cv(k: &Kit, src: &str, layout: &CodeLayoutHandle, mode: u8, idx: usize) -> El {
            let mut cv = CodeView::new(src).plain().wrap(true).height(200.0).layout_handle(layout);
            match mode {
                1 => cv = cv.key(format!("cv-root-{idx}")),
                2 => cv = cv.cache_key(idx),
                _ => {}
            }
            cv.build(k)
        }

        struct CvApp {
            src: String,
            mode: u8,
            l0: CodeLayoutHandle,
            l1: CodeLayoutHandle,
        }
        fn cv_view(s: &CvApp, _: &mut Cx<CvApp>) -> El {
            let k = Kit::neutral(true);
            row()
                .w_full()
                .child(col().key("cv-0").w(260.0).child(build_cv(&k, &s.src, &s.l0, s.mode, 0)))
                .child(col().key("cv-1").w(640.0).child(build_cv(&k, &s.src, &s.l1, s.mode, 1)))
        }

        let src = js_fixture();
        for mode in [0u8, 1, 2] {
            let l0 = CodeLayoutHandle::new();
            let l1 = CodeLayoutHandle::new();
            let mut rt = Runtime::new(
                CvApp { src: src.clone(), mode, l0: l0.clone(), l1: l1.clone() },
                cv_view,
                (960.0, 260.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt.settle_all();
            rt.frame(2.0 / 60.0);
            assert!(l0.is_wrap_settled() && l1.is_wrap_settled(), "mode={mode}: both CodeViews must settle");
            let w0 = l0.snapshot().unwrap().wrap_width().expect("narrow cv wrap width");
            let w1 = l1.snapshot().unwrap().wrap_width().expect("wide cv wrap width");
            assert!(w1 > w0 + 300.0, "mode={mode}: distinct widths expected ({w0} vs {w1})");
            if mode == 1 {
                assert!(find(&rt, "cv-root-0").is_some(), ".key() must attach to built CodeView root El");
                assert!(find(&rt, "cv-root-1").is_some(), ".key() must attach to built CodeView root El");
            }
        }
    })
    .join()
    .unwrap();
}

#[test]
fn memo_partial_rebuild_and_lensless_temporary_editor_stay_isolated_without_loop() {
    std::thread::spawn(|| {
        // 1. rune::memo partial rebuild: sibling 0 is memo-skipped while sibling 1 edits.
        fn make_memo_ed(
            k: &Kit,
            code: &TextEdit,
            layout: &CodeLayoutHandle,
            lens: impl for<'a> Fn(&'a mut MemoApp) -> &'a mut TextEdit + 'static,
        ) -> El {
            CodeEditor::new(code)
                .plain()
                .label("Script")
                .wrap(true)
                .height(200.0)
                .layout_handle(layout)
                .on_edit(lens)
                .build(k)
        }
        struct MemoApp {
            left: TextEdit,
            right: TextEdit,
            l0: CodeLayoutHandle,
            l1: CodeLayoutHandle,
            left_builds: Rc<Cell<usize>>,
            right_builds: Rc<Cell<usize>>,
        }
        fn memo_view(s: &MemoApp, _: &mut Cx<MemoApp>) -> El {
            let k = Kit::neutral(true);
            let k0 = (s.left.content_revision(), s.l0.text_rect().map(|r| r[2].to_bits()));
            let k1 = (s.right.content_revision(), s.l1.text_rect().map(|r| r[2].to_bits()));
            let left_el = rune::memo("memo-ed-0", k0, || {
                s.left_builds.set(s.left_builds.get() + 1);
                make_memo_ed(&k, &s.left, &s.l0, |st| &mut st.left)
            });
            let right_el = rune::memo("memo-ed-1", k1, || {
                s.right_builds.set(s.right_builds.get() + 1);
                make_memo_ed(&k, &s.right, &s.l1, |st| &mut st.right)
            });
            row()
                .w_full()
                .child(col().key("m0").w(260.0).child(left_el))
                .child(col().key("m1").w(640.0).child(right_el))
        }

        let src = js_fixture();
        let l0 = CodeLayoutHandle::new();
        let l1 = CodeLayoutHandle::new();
        let lb = Rc::new(Cell::new(0));
        let rb = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            MemoApp {
                left: TextEdit::new(&src),
                right: TextEdit::new(&src),
                l0: l0.clone(),
                l1: l1.clone(),
                left_builds: Rc::clone(&lb),
                right_builds: Rc::clone(&rb),
            },
            memo_view,
            (960.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(2.0 / 60.0);
        assert!(l0.is_wrap_settled() && l1.is_wrap_settled());
        let w1_before = l1.snapshot().unwrap().wrap_width().expect("wide memo width");

        // Edit ONLY sibling 1 so sibling 0 is memo-skipped.
        lb.set(0);
        rb.set(0);
        rt.update(|s, _| {
            let r = s.right.line_range(1);
            s.right.set_selection(r.end - 1, r.end);
            s.right.insert("7");
        });
        rt.frame(3.0 / 60.0);
        rt.frame(4.0 / 60.0);
        assert_eq!(lb.get(), 0, "sibling 0 must remain memo-skipped");
        assert_eq!(rb.get(), 1, "sibling 1 must rebuild once with zero width-swap oscillation");
        assert!(l1.is_wrap_settled());
        assert_eq!(l1.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(w1_before.to_bits()));

        // 2. Lens-less temporary CodeEditor::new(&TextEdit::new(...)).wrap(true) must settle with
        //    zero infinite rebuild loop despite fresh model_id() every build.
        struct TempApp {
            src: String,
            layout: CodeLayoutHandle,
            builds: Rc<Cell<usize>>,
        }
        fn temp_view(s: &TempApp, _: &mut Cx<TempApp>) -> El {
            s.builds.set(s.builds.get() + 1);
            let k = Kit::neutral(true);
            let tmp = TextEdit::new(&s.src);
            col().w(260.0).child(
                CodeEditor::new(&tmp)
                    .plain()
                    .key("temp-ed")
                    .wrap(true)
                    .height(180.0)
                    .layout_handle(&s.layout)
                    .build(&k),
            )
        }
        let tl = CodeLayoutHandle::new();
        let tb = Rc::new(Cell::new(0));
        let mut trt = Runtime::new(
            TempApp { src, layout: tl.clone(), builds: Rc::clone(&tb) },
            temp_view,
            (320.0, 220.0),
            Env::new(true, 1.0),
        );
        for step in 0..8 {
            trt.frame(step as f64 / 60.0);
        }
        assert!(tl.is_wrap_settled());
        assert_eq!(tb.get(), 2, "lens-less temporary editor must settle in 2 builds (Frame 0 + Commit 1)");
        assert!(find(&trt, "temp-ed").is_some(), ".key() must attach to built CodeEditor root El");
    })
    .join()
    .unwrap();
}

#[test]
fn unkeyed_code_views_in_memo_stay_isolated_when_sibling_zero_is_skipped_and_explicit_waits_for_layout() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let src = js_fixture();

        // 1. Pre-layout explicit wrap_width must NOT report is_wrap_settled() == true before
        //    layout observes a positive finite width (both CodeEditor and CodeView).
        let ed_pre = CodeLayoutHandle::new();
        let ed_tmp = TextEdit::new(&src);
        drop(
            CodeEditor::new(&ed_tmp)
                .plain()
                .wrap(true)
                .wrap_width(Some(180.0))
                .layout_handle(&ed_pre)
                .build(&k),
        );
        assert!(!ed_pre.is_wrap_settled(), "CodeEditor explicit wrap_width must not settle pre-layout");

        let cv_pre = CodeLayoutHandle::new();
        drop(
            CodeView::new(&src)
                .plain()
                .wrap(true)
                .wrap_width(Some(180.0))
                .layout_handle(&cv_pre)
                .build(&k),
        );
        assert!(!cv_pre.is_wrap_settled(), "CodeView explicit wrap_width must not settle pre-layout");

        // 2. Two UNKEYED CodeViews (no .key(), no .cache_key(), no model_id) built from ONE shared
        //    helper inside distinct rune::memo blocks must keep independent wrap widths even when
        //    sibling 0 is memo-skipped while sibling 1 rebuilds.
        fn build_unkeyed_cv(k: &Kit, src: &str, layout: &CodeLayoutHandle) -> El {
            CodeView::new(src).plain().wrap(true).height(200.0).layout_handle(layout).build(k)
        }
        struct MemoCvApp {
            left_src: String,
            right_src: String,
            l0: CodeLayoutHandle,
            l1: CodeLayoutHandle,
            left_builds: Rc<Cell<usize>>,
            right_builds: Rc<Cell<usize>>,
        }
        fn memo_cv_view(s: &MemoCvApp, _: &mut Cx<MemoCvApp>) -> El {
            let k = Kit::neutral(true);
            let k0 = (s.left_src.as_str(), s.l0.text_rect().map(|r| r[2].to_bits()));
            let k1 = (s.right_src.as_str(), s.l1.text_rect().map(|r| r[2].to_bits()));
            let left_el = rune::memo("unkeyed-cv-0", k0, || {
                s.left_builds.set(s.left_builds.get() + 1);
                build_unkeyed_cv(&k, &s.left_src, &s.l0)
            });
            let right_el = rune::memo("unkeyed-cv-1", k1, || {
                s.right_builds.set(s.right_builds.get() + 1);
                build_unkeyed_cv(&k, &s.right_src, &s.l1)
            });
            row()
                .w_full()
                .child(col().key("ucv-0").w(260.0).child(left_el))
                .child(col().key("ucv-1").w(640.0).child(right_el))
        }

        let l0 = CodeLayoutHandle::new();
        let l1 = CodeLayoutHandle::new();
        let lb = Rc::new(Cell::new(0));
        let rb = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            MemoCvApp {
                left_src: src.clone(),
                right_src: src.clone(),
                l0: l0.clone(),
                l1: l1.clone(),
                left_builds: Rc::clone(&lb),
                right_builds: Rc::clone(&rb),
            },
            memo_cv_view,
            (960.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(2.0 / 60.0);
        assert!(l0.is_wrap_settled() && l1.is_wrap_settled());
        let w0 = l0.snapshot().unwrap().wrap_width().expect("narrow unkeyed cv width");
        let w1 = l1.snapshot().unwrap().wrap_width().expect("wide unkeyed cv width");
        assert!(w1 > w0 + 300.0, "unkeyed memo CodeViews must have distinct widths ({w0} vs {w1})");

        // Update ONLY sibling 1 so sibling 0 is memo-skipped: sibling 1 must NOT collide with
        // sibling 0's width or incur an extra layout-feedback rebuild.
        lb.set(0);
        rb.set(0);
        rt.update(|s, _| {
            s.right_src = s.right_src.replace("42", "99");
        });
        rt.frame(3.0 / 60.0);
        rt.frame(4.0 / 60.0);
        assert_eq!(lb.get(), 0, "sibling 0 must stay memo-skipped");
        assert_eq!(rb.get(), 1, "sibling 1 must rebuild once using its own memo-scoped wrap width");
        assert!(l1.is_wrap_settled());
        assert_eq!(l1.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(w1.to_bits()));

        // 3. Same-size edit on a settled explicit wrap_width editor stays settled.
        struct ExpEditApp {
            code: TextEdit,
            layout: CodeLayoutHandle,
        }
        fn exp_edit_view(s: &ExpEditApp, _: &mut Cx<ExpEditApp>) -> El {
            let k = Kit::neutral(true);
            col().w(260.0).child(
                CodeEditor::new(&s.code)
                    .plain()
                    .wrap(true)
                    .wrap_width(Some(180.0))
                    .height(160.0)
                    .layout_handle(&s.layout)
                    .on_edit(|st: &mut ExpEditApp| &mut st.code)
                    .build(&k),
            )
        }
        let el = CodeLayoutHandle::new();
        let mut ert = Runtime::new(
            ExpEditApp { code: TextEdit::new(&src), layout: el.clone() },
            exp_edit_view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        ert.frame(0.0);
        ert.frame(1.0 / 60.0);
        assert!(el.is_wrap_settled());
        ert.update(|s, _| {
            let r = s.code.line_range(1);
            s.code.set_selection(r.end - 1, r.end);
            s.code.insert("8");
        });
        ert.frame(1.0 / 60.0);
        assert!(el.is_wrap_settled(), "same-size edit on settled explicit wrap_width editor must stay settled");
    })
    .join()
    .unwrap();
}

#[test]
fn single_site_model_switch_resize_restore_uses_newest_width_without_extra_commit() {
    std::thread::spawn(|| {
        struct TabApp {
            active: usize,
            docs: [TextEdit; 2],
            width: f32,
            layout: CodeLayoutHandle,
            builds: Rc<Cell<usize>>,
        }
        fn view(s: &TabApp, _: &mut Cx<TabApp>) -> El {
            s.builds.set(s.builds.get() + 1);
            let k = Kit::neutral(true);
            let active = s.active;
            // Wrap the fixed-width column inside `row().w_full()` (matching `ed_view`) so
            // `apply_root_sizing` does not overwrite `s.width` with the viewport width.
            row().w_full().child(
                col().w(s.width).child(
                    CodeEditor::new(&s.docs[active])
                        .plain()
                        .wrap(true)
                        .height(200.0)
                        .layout_handle(&s.layout)
                        .on_edit(move |st: &mut TabApp| &mut st.docs[active])
                        .build(&k),
                ),
            )
        }

        let src = js_fixture();
        let layout = CodeLayoutHandle::new();
        let builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            TabApp {
                active: 0,
                docs: [TextEdit::new(&src), TextEdit::new(&src)],
                width: 260.0,
                layout: layout.clone(),
                builds: Rc::clone(&builds),
            },
            view,
            (680.0, 260.0),
            Env::new(true, 1.0),
        );
        // Settle A at 260 pt.
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.settle_all();
        rt.frame(2.0 / 60.0);
        assert!(layout.is_wrap_settled());
        let w_narrow = layout.text_rect().expect("narrow rect")[2];

        // Switch A -> B at 260 pt.
        rt.update(|s, tx| {
            s.active = 1;
            tx.instant();
        });
        rt.frame(3.0 / 60.0);
        rt.frame(4.0 / 60.0);
        assert!(layout.is_wrap_settled());

        // Resize B to 600 pt.
        rt.update(|s, tx| {
            s.width = 600.0;
            tx.instant();
        });
        rt.frame(5.0 / 60.0);
        rt.frame(6.0 / 60.0);
        rt.settle_all();
        rt.frame(7.0 / 60.0);
        assert!(layout.is_wrap_settled());
        let w_wide = layout.text_rect().expect("wide rect")[2];
        assert!(w_wide > w_narrow + 300.0);

        // Restore A at unchanged 600 pt geometry: must pick B's newer post-resize width (not A's
        // stale pre-resize 260 pt width) in a single commit with zero layout-feedback rebuild.
        builds.set(0);
        rt.update(|s, tx| {
            s.active = 0;
            tx.instant();
        });
        rt.frame(8.0 / 60.0);
        rt.frame(9.0 / 60.0);
        assert_eq!(builds.get(), 1, "restoring A after resizing B must settle in 1 commit");
        assert!(layout.is_wrap_settled());
        assert_eq!(layout.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(w_wide.to_bits()));
        let restored_gutter = find(&rt, "gutter-numbers").and_then(|e| e.text).expect("restored gutter");
        assert_eq!(restored_gutter, "1\n2\n3", "restored A at 600 pt must use fresh unwrapped wide layout");
    })
    .join()
    .unwrap();
}

#[test]
fn claim_site_key_inlines_single_slot_and_reuses_extra_across_commits() {
    let mut caches = GutterCaches::new();
    let base = 42u64;

    // `commit_gen == 0` stays a no-op without inserting into `claimed_ordinals`.
    let p0 = Rc::new(());
    assert_eq!(caches.claim_site_key_at(base, &p0, 0), base);
    assert_eq!(caches.claimed_ordinals_len(), 0);

    // Single-instance claims across commits (and discarded same-commit retries) keep `extra` unallocated.
    for commit_gen in 1..=4u64 {
        let pass = Rc::new(());
        assert_eq!(caches.claim_site_key_at(base, &pass, commit_gen), base);
        assert_eq!(caches.claimed_extra_info(base).map(|(_, cap)| cap), Some(0));
        drop(pass);
        let retry = Rc::new(());
        assert_eq!(caches.claim_site_key_at(base, &retry, commit_gen), base);
        assert_eq!(caches.claimed_extra_info(base).map(|(_, cap)| cap), Some(0));
    }

    // Sibling claims preserve ordinals `0, 1, 2`, reuse dropped slots, and reuse `extra` across commits.
    let (a, b, c) = (Rc::new(()), Rc::new(()), Rc::new(()));
    let want1 = hash_of((base, 1u32));
    let want2 = hash_of((base, 2u32));
    assert_eq!(caches.claim_site_key_at(base, &a, 5), base);
    assert_eq!(caches.claim_site_key_at(base, &b, 5), want1);
    assert_eq!(caches.claim_site_key_at(base, &c, 5), want2);
    drop(b);
    let b_retry = Rc::new(());
    assert_eq!(caches.claim_site_key_at(base, &b_retry, 5), want1);
    let (extra_ptr, extra_cap) = caches.claimed_extra_info(base).expect("claimed site");
    assert!(extra_cap >= 2);
    drop((a, b_retry, c));

    let (d, e, f) = (Rc::new(()), Rc::new(()), Rc::new(()));
    assert_eq!(caches.claim_site_key_at(base, &d, 6), base);
    assert_eq!(caches.claim_site_key_at(base, &e, 6), want1);
    assert_eq!(caches.claim_site_key_at(base, &f, 6), want2);
    assert_eq!(caches.claimed_extra_info(base), Some((extra_ptr, extra_cap)));
}

#[test]
fn gutter_trim_unused_prunes_dead_weak_entries_above_threshold() {
    std::thread::spawn(|| {
        struct TrimApp {
            ran: Cell<bool>,
        }
        fn view(s: &TrimApp, _: &mut Cx<TrimApp>) -> El {
            if s.ran.replace(true) {
                return el();
            }
            assert!(rune::runtime_commit_generation() > 0);
            let mut caches = GutterCaches::new();
            let live_site = 100u64;
            let live_pass = Rc::new(());
            assert_eq!(caches.claim_site_key(live_site, live_site, &live_pass), live_site);
            let dropped_sibling = Rc::new(());
            assert_eq!(caches.claim_site_key(live_site, live_site, &dropped_sibling), hash_of((live_site, 1u32)));
            drop(dropped_sibling);
            caches.bind_layout_site(live_site, live_site, None, &live_pass);
            let live_pin = caches.pin_wrap_width_for_call_site(live_site, live_site, Rc::clone(&live_pass));

            for site in 101..116u64 {
                let dead = Rc::new(());
                assert_eq!(caches.claim_site_key(site, site, &dead), site);
                caches.bind_layout_site(site, site, None, &dead);
                drop(caches.pin_wrap_width_for_call_site(site, site, dead));
            }
            assert_eq!((caches.wrap_widths_len(), caches.call_sites_len(), caches.claimed_ordinals_len()), (16, 16, 16));

            // At `len() == 16` (not `> 16`), side maps stay untouched.
            caches.trim_unused(10);
            assert_eq!((caches.wrap_widths_len(), caches.call_sites_len(), caches.claimed_ordinals_len()), (16, 16, 16));

            // Above `16` (`len() == 17`), dead entries drop while the live pinned site remains and
            // its dead trailing `extra` claim buffer shrinks back to `0`.
            let dead16 = Rc::new(());
            assert_eq!(caches.claim_site_key(116, 116, &dead16), 116);
            caches.bind_layout_site(116, 116, None, &dead16);
            drop(caches.pin_wrap_width_for_call_site(116, 116, dead16));
            assert_eq!((caches.wrap_widths_len(), caches.call_sites_len(), caches.claimed_ordinals_len()), (17, 17, 17));

            caches.trim_unused(10);
            assert_eq!((caches.wrap_widths_len(), caches.call_sites_len(), caches.claimed_ordinals_len()), (1, 1, 1));
            assert_eq!(caches.claimed_extra_info(live_site).map(|(_, cap)| cap), Some(0));
            drop((live_pin, live_pass));
            el()
        }

        let mut rt = Runtime::new(TrimApp { ran: Cell::new(false) }, view, (64.0, 64.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.state.ran.get());
    })
    .join()
    .unwrap();
}