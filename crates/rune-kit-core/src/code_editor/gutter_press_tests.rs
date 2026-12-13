use rune::{Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, TextEdit, col};

use super::{CodeEditor, CodeView, FoldRange, GutterEvent, GutterPhase, LineNumberGutter, PAD_Y, toggle_fold};
use crate::line_selection::{Column, LineEffect, LineEvent, LineSelection, Lines};
use crate::{Kit, State};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn find_path_ends<S: 'static>(rt: &Runtime<S>, suffix: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.path.ends_with(suffix))
}

fn find_text<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    find_el(rt, key)
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("missing text on element {key:?}"))
}

fn gutter_row_point(gutter_rect: [f32; 4], pad_y: f32, line_px: f32, visual_row: usize) -> (f32, f32) {
    let x = gutter_rect[0] + 6.0;
    let y = gutter_rect[1] + pad_y + (visual_row as f32 + 0.5) * line_px;
    (x, y)
}

fn click_point<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    settle(rt);
}

#[test]
fn code_editor_gutter_press_and_drag_selects_lines_shift_extends_and_restores_on_cancel() {
    struct S {
        code: TextEdit,
        read_only: bool,
        disabled: bool,
        presses: Vec<usize>,
        drags: Vec<GutterEvent>,
        sel_events: usize,
        blurs: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .width(Some(320.0))
            .rows(5)
            .read_only(s.read_only)
            .on_edit(|st: &mut S| &mut st.code)
            .on_input_selection(|st: &mut S, _| st.sel_events += 1)
            .on_blur(|st: &mut S, _| st.blurs += 1)
            .on_gutter_press(|st: &mut S, line, _| st.presses.push(line))
            .on_gutter_drag(|st: &mut S, ev, _| st.drags.push(ev));
        if s.disabled {
            ed = ed.state(State::Disabled);
        }
        ed.build(&k).key("ed")
    }

    let src = "alpha\nbeta\ngamma\ndelta";
    let mut rt = Runtime::new(
        S {
            code: TextEdit::new(src),
            read_only: false,
            disabled: false,
            presses: Vec::new(),
            drags: Vec::new(),
            sel_events: 0,
            blurs: 0,
        },
        view,
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let line_px = Kit::neutral(true).ty.mono.line_px();
    let g_rect = find_el(&rt, "gutter").expect("gutter").rect;
    let p0 = gutter_row_point(g_rect, PAD_Y, line_px, 0);
    let p1 = gutter_row_point(g_rect, PAD_Y, line_px, 1);
    let p2 = gutter_row_point(g_rect, PAD_Y, line_px, 2);
    let p3 = gutter_row_point(g_rect, PAD_Y, line_px, 3);

    // 1. Single-line click on line 0 selects "alpha\n", focuses editor, and fires callbacks.
    assert!(!rt.state.code.focused);
    click_point(&mut rt, p0.0, p0.1);
    assert!(rt.state.code.focused, "gutter click must focus editor input");
    assert_eq!(rt.state.code.selected(), "alpha\n");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (0, 6));
    assert_eq!(rt.state.presses, vec![0]);
    assert_eq!(rt.state.sel_events, 1);
    assert_eq!(rt.state.blurs, 0);
    assert_eq!(
        rt.state.drags.iter().map(|e| (e.phase, e.anchor_line, e.line, e.shift)).collect::<Vec<_>>(),
        vec![(GutterPhase::Down, 0, 0, false), (GutterPhase::Up, 0, 0, false)]
    );

    // 2. Single-line click on final line without trailing '\n' preserves focus (no blur).
    rt.state.drags.clear();
    click_point(&mut rt, p3.0, p3.1);
    assert!(rt.state.code.focused, "preserve_focus_on_press keeps editor focused");
    assert_eq!(rt.state.blurs, 0, "gutter press must not blur focused editor");
    assert_eq!(rt.state.code.selected(), "delta");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (17, 22));
    assert_eq!(rt.state.presses, vec![0, 3]);
    assert_eq!(rt.state.sel_events, 2);

    // 3. Downward multi-line drag (line 0 -> line 2) deduplicates Move on same line and skips on_gutter_press.
    rt.state.presses.clear();
    rt.state.drags.clear();
    let sel_before_drag = rt.state.sel_events;
    rt.pointer_down(p0.0, p0.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p0.0 + 1.0, p0.1 + 1.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p1.0, p1.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p2.0, p2.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(p2.0, p2.1);
    settle(&mut rt);
    assert_eq!(rt.state.code.selected(), "alpha\nbeta\ngamma\n");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (0, 17));
    assert!(rt.state.presses.is_empty(), "multi-line drag must not fire on_gutter_press");
    assert_eq!(
        rt.state.drags.iter().map(|e| (e.phase, e.anchor_line, e.line)).collect::<Vec<_>>(),
        vec![
            (GutterPhase::Down, 0, 0),
            (GutterPhase::Move, 0, 1),
            (GutterPhase::Move, 0, 2),
            (GutterPhase::Up, 0, 2),
        ]
    );
    assert_eq!(rt.state.sel_events, sel_before_drag + 3);

    // 4. Upward multi-line drag (line 2 -> line 0) sets backward selection (anchor > focus).
    rt.state.drags.clear();
    rt.pointer_down(p2.0, p2.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p0.0, p0.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(p0.0, p0.1);
    settle(&mut rt);
    assert_eq!(rt.state.code.selected(), "alpha\nbeta\ngamma\n");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (17, 0));
    assert!(rt.state.presses.is_empty());

    // 5. Shift+click extends selection forward and backward from the anchored line.
    click_point(&mut rt, p1.0, p1.1);
    assert_eq!(rt.state.code.selected(), "beta\n");
    rt.state.presses.clear();
    rt.state.drags.clear();
    let shift_mods = Mods { shift: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(shift_mods));
    click_point(&mut rt, p3.0, p3.1);
    assert_eq!(rt.state.code.selected(), "beta\ngamma\ndelta");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (6, 22));
    assert_eq!(rt.state.presses, vec![3]);
    assert!(rt.state.drags.iter().all(|e| e.shift));

    // Shift+click above anchor line 1 extends backward to line 0.
    click_point(&mut rt, p0.0, p0.1);
    assert_eq!(rt.state.code.selected(), "alpha\nbeta\n");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (11, 0));

    // A subsequent Shift+click below the backward-selected anchor still pivots from line 1.
    click_point(&mut rt, p2.0, p2.1);
    assert_eq!(rt.state.code.selected(), "beta\ngamma\n");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (6, 17));
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));

    // 6. Cancel via cancel_pointer restores pre-drag selection, fires Cancel, and skips on_gutter_press.
    click_point(&mut rt, p1.0, p1.1);
    let saved = (rt.state.code.anchor, rt.state.code.focus);
    assert_eq!(saved, (6, 11));
    rt.state.presses.clear();
    rt.state.drags.clear();
    let sel_before_cancel = rt.state.sel_events;
    rt.pointer_down(p0.0, p0.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p2.0, p2.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.code.selected(), "alpha\nbeta\ngamma\n");
    rt.cancel_pointer();
    settle(&mut rt);
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), saved, "cancel must restore pre-drag selection");
    assert!(rt.state.presses.is_empty(), "cancelled gesture must not fire on_gutter_press");
    assert_eq!(rt.state.drags.last().map(|e| e.phase), Some(GutterPhase::Cancel));
    assert!(rt.state.sel_events > sel_before_cancel);

    // 7. Escape cancellation also restores pre-drag selection.
    rt.state.drags.clear();
    rt.pointer_down(p3.0, p3.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.code.selected(), "delta");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    rt.pointer_up(p3.0, p3.1);
    settle(&mut rt);
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), saved, "Escape cancel must restore selection");
    assert_eq!(rt.state.drags.last().map(|e| e.phase), Some(GutterPhase::Cancel));

    // 8. read_only(true) still supports gutter line selection and focus.
    rt.update(|s, _| {
        s.read_only = true;
        s.code.focused = false;
        s.code.set_selection(0, 0);
        s.presses.clear();
        s.drags.clear();
    });
    settle(&mut rt);
    click_point(&mut rt, p2.0, p2.1);
    assert!(rt.state.code.focused, "read_only editor should focus on gutter click");
    assert_eq!(rt.state.code.selected(), "gamma\n");
    assert_eq!(rt.state.presses, vec![2]);

    // 9. State::Disabled suppresses gutter selection, focus, and all gutter callbacks.
    rt.update(|s, _| {
        s.disabled = true;
        s.code.focused = false;
        s.code.set_selection(0, 0);
        s.presses.clear();
        s.drags.clear();
        s.sel_events = 0;
    });
    settle(&mut rt);
    click_point(&mut rt, p1.0, p1.1);
    assert!(!rt.state.code.focused);
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (0, 0));
    assert!(rt.state.presses.is_empty());
    assert!(rt.state.drags.is_empty());
    assert_eq!(rt.state.sel_events, 0);
}

#[test]
fn code_editor_gutter_hit_test_respects_soft_wrap_continuations_first_line_and_collapsed_folds() {
    struct S {
        code: TextEdit,
        folds: Vec<FoldRange>,
        interactive_folds: bool,
        toggles: Vec<usize>,
        presses: Vec<usize>,
        drags: Vec<GutterEvent>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .width(Some(220.0))
            .wrap(true)
            .rows(8)
            .first_line(100)
            .folds(&s.folds)
            .on_edit(|st: &mut S| &mut st.code)
            .on_gutter_press(|st: &mut S, line, _| st.presses.push(line))
            .on_gutter_drag(|st: &mut S, ev, _| st.drags.push(ev));
        if s.interactive_folds {
            ed = ed.on_fold_toggle(|st: &mut S, line, _| {
                st.toggles.push(line);
                toggle_fold(&mut st.folds, line);
            });
        }
        ed.build(&k).key("ed")
    }

    let line0 = "let very_long_wrapped_line = compute_value(alpha, beta, gamma, delta);";
    let src = [
        line0,         // 0 -> line 100 (soft-wraps across multiple visual rows)
        "fn folded() {", // 1 -> line 101 (collapsed fold 1..=3)
        "    step_one();", // 2 -> line 102 (hidden)
        "}",           // 3 -> line 103 (hidden)
        "after();",    // 4 -> line 104
        "tail()",      // 5 -> line 105
    ]
    .join("\n");

    let mut rt = Runtime::new(
        S {
            code: TextEdit::new(&src),
            folds: vec![FoldRange::collapsed(1, 3)],
            interactive_folds: true,
            toggles: Vec::new(),
            presses: Vec::new(),
            drags: Vec::new(),
        },
        view,
        (260.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let line_px = Kit::neutral(true).ty.mono.line_px();
    let nums = find_text(&rt, "gutter-numbers");
    let rows: Vec<&str> = nums.split('\n').collect();
    assert_eq!(rows[0], "100");
    assert_eq!(rows[1], "", "expected soft-wrap continuation row for line 100, got {nums:?}");
    let row_line1 = rows.iter().position(|&r| r == "101").expect("101 row");
    let row_line4 = rows.iter().position(|&r| r == "104").expect("104 row");
    assert!(row_line1 >= 2, "wrapped line 100 must span at least 2 visual rows: {rows:?}");
    assert_eq!(row_line4, row_line1 + 1, "collapsed fold 1..=3 hides lines 102 and 103");

    let g_rect = find_el(&rt, "gutter").expect("gutter").rect;
    let fold1_rect = find_el(&rt, "fold-1").expect("fold-1").rect;
    let p_row0 = gutter_row_point(g_rect, PAD_Y, line_px, 0);
    let p_cont = gutter_row_point(g_rect, PAD_Y, line_px, 1);
    let p_fold_num = gutter_row_point(g_rect, PAD_Y, line_px, row_line1);
    let p_line4 = gutter_row_point(g_rect, PAD_Y, line_px, row_line4);
    assert!(p_fold_num.0 < fold1_rect[0], "number-lane click x must stay left of fold-1 button");

    // 1. Clicking a soft-wrap continuation row hits source line 0 with first_line=100.
    click_point(&mut rt, p_cont.0, p_cont.1);
    assert_eq!(rt.state.code.selected(), format!("{line0}\n"));
    assert_eq!(rt.state.presses, vec![0]);
    assert_eq!(rt.state.drags[0].first_line, 100);
    assert_eq!(rt.state.drags[0].line_number(), 100);

    // 2. Dragging between visual rows of the same wrapped line deduplicates Move and still fires press.
    rt.state.presses.clear();
    rt.state.drags.clear();
    rt.pointer_down(p_row0.0, p_row0.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_cont.0, p_cont.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(p_cont.0, p_cont.1);
    settle(&mut rt);
    assert_eq!(rt.state.presses, vec![0]);
    assert_eq!(
        rt.state.drags.iter().map(|e| e.phase).collect::<Vec<_>>(),
        vec![GutterPhase::Down, GutterPhase::Up]
    );

    // 3. Clicking the number lane on a collapsed fold header selects header + entire concealed body.
    rt.state.presses.clear();
    rt.state.drags.clear();
    click_point(&mut rt, p_fold_num.0, p_fold_num.1);
    assert_eq!(rt.state.code.selected(), "fn folded() {\n    step_one();\n}\n");
    assert_eq!(rt.state.presses, vec![1]);
    assert_eq!(rt.state.drags[0].line_number(), 101);

    // 4. Dragging upward from collapsed header line 1 to line 0, then Shift+clicking line 4 below
    //    the fold normalizes the hidden anchor line back to fold header 1 so the fold header stays included.
    rt.pointer_down(p_fold_num.0, p_fold_num.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_row0.0, p_row0.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(p_row0.0, p_row0.1);
    settle(&mut rt);
    assert_eq!(rt.state.code.selected(), format!("{line0}\nfn folded() {{\n    step_one();\n}}\n"));
    assert!(rt.state.code.anchor > rt.state.code.focus, "upward drag from fold header creates backward selection");

    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    click_point(&mut rt, p_line4.0, p_line4.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    assert_eq!(
        rt.state.code.selected(),
        "fn folded() {\n    step_one();\n}\nafter();\n",
        "Shift+click below fold after upward drag must include collapsed fold header line 1"
    );

    // 5. Clicking the visual row right below the collapsed fold hits source line 4 (line 104).
    rt.state.presses.clear();
    rt.state.drags.clear();
    click_point(&mut rt, p_line4.0, p_line4.1);
    assert_eq!(rt.state.code.selected(), "after();\n");
    assert_eq!(rt.state.presses, vec![4]);
    assert_eq!(rt.state.drags[0].line_number(), 104);

    // 6. When on_fold_toggle is None, clicking a visible fold marker must not fall through to gutter selection or callbacks.
    rt.update(|s, _| {
        s.interactive_folds = false;
        s.presses.clear();
        s.drags.clear();
    });
    settle(&mut rt);
    let sel_before_non_interactive_fold = (rt.state.code.anchor, rt.state.code.focus);
    let fx = fold1_rect[0] + fold1_rect[2] * 0.5;
    let fy = fold1_rect[1] + fold1_rect[3] * 0.5;
    click_point(&mut rt, fx, fy);
    assert!(rt.state.presses.is_empty(), "non-interactive fold click must not fire on_gutter_press");
    assert!(rt.state.drags.is_empty(), "non-interactive fold click must not fire on_gutter_drag");
    assert_eq!(
        (rt.state.code.anchor, rt.state.code.focus),
        sel_before_non_interactive_fold,
        "non-interactive fold click must not mutate selection"
    );
    assert!(rt.state.code.focused, "non-interactive fold click preserves editor focus");

    // 7. With on_fold_toggle wired, clicking the fold-1 disclosure triangle toggles the fold without firing gutter press/drag or changing selection.
    rt.update(|s, _| s.interactive_folds = true);
    settle(&mut rt);
    let sel_before_fold = (rt.state.code.anchor, rt.state.code.focus);
    rt.state.presses.clear();
    rt.state.drags.clear();
    click_point(&mut rt, fx, fy);
    assert_eq!(rt.state.toggles, vec![1], "fold triangle must still receive primary click");
    assert!(rt.state.presses.is_empty(), "fold click must not trigger on_gutter_press");
    assert!(rt.state.drags.is_empty(), "fold click must not trigger on_gutter_drag");
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), sel_before_fold, "fold click must not mutate selection");
    let expanded_nums = find_text(&rt, "gutter-numbers");
    assert!(expanded_nums.contains("\n102\n103\n"), "fold should expand: {expanded_nums:?}");
}

#[test]
fn code_view_and_standalone_gutter_drive_line_selection_via_on_gutter_drag_and_press() {
    struct S {
        code: TextEdit,
        ed_presses: Vec<usize>,
        ed_sel: LineSelection<u32>,
        cv_presses: Vec<usize>,
        cv_sel: LineSelection<u32>,
        cv_ended: Vec<Option<Lines<u32>>>,
        lng_presses: Vec<usize>,
        lng_sel: LineSelection<u32>,
        lng_events: Vec<GutterEvent>,
    }

    const SRC: &str = "one\ntwo\nthree\nfour";

    fn step_sel(sel: &mut LineSelection<u32>, ev: GutterEvent, ended: Option<&mut Vec<Option<Lines<u32>>>>) {
        let effects = sel.step(ev.to_line_event(), |&line| Some(line));
        if let Some(out) = ended {
            for LineEffect::Ended(lines) in effects {
                out.push(lines);
            }
        }
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .w(320.0)
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .width(Some(300.0))
                    .rows(4)
                    .first_line(10)
                    .gutter_line_selection(false)
                    .on_edit(|st: &mut S| &mut st.code)
                    .on_gutter_press(|st: &mut S, line, _| st.ed_presses.push(line))
                    .on_gutter_drag(|st: &mut S, ev, _| step_sel(&mut st.ed_sel, ev, None))
                    .build(&k)
                    .key("ed"),
            )
            .child(
                CodeView::new(SRC)
                    .width(Some(300.0))
                    .first_line(50)
                    .on_gutter_press(|st: &mut S, line, _| st.cv_presses.push(line))
                    .on_gutter_drag(|st: &mut S, ev, _| {
                        step_sel(&mut st.cv_sel, ev, Some(&mut st.cv_ended));
                    })
                    .build(&k)
                    .key("cv"),
            )
            .child(
                LineNumberGutter::new(SRC)
                    .first_line(200)
                    .pad_y(6.0)
                    .on_gutter_press(|st: &mut S, line, _| st.lng_presses.push(line))
                    .on_gutter_drag(|st: &mut S, ev, _| {
                        st.lng_events.push(ev);
                        step_sel(&mut st.lng_sel, ev, None);
                    })
                    .build(&k)
                    .key("lng"),
            )
    }

    let mut initial_code = TextEdit::new(SRC);
    initial_code.set_selection(0, 0);
    let mut rt = Runtime::new(
        S {
            code: initial_code,
            ed_presses: Vec::new(),
            ed_sel: LineSelection::default(),
            cv_presses: Vec::new(),
            cv_sel: LineSelection::default(),
            cv_ended: Vec::new(),
            lng_presses: Vec::new(),
            lng_sel: LineSelection::default(),
            lng_events: Vec::new(),
        },
        view,
        (360.0, 520.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let line_px = Kit::neutral(true).ty.mono.line_px();

    // 1. CodeEditor with gutter_line_selection(false) leaves TextEdit untouched while driving LineSelection.
    let ed_g = find_path_ends(&rt, "ed/body/gutter").expect("ed gutter").rect;
    let ed_p1 = gutter_row_point(ed_g, PAD_Y, line_px, 1);
    let ed_p3 = gutter_row_point(ed_g, PAD_Y, line_px, 3);
    click_point(&mut rt, ed_p1.0, ed_p1.1);
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (0, 0), "opt-out must not mutate TextEdit");
    assert_eq!(rt.state.ed_presses, vec![1]);
    assert_eq!(rt.state.ed_sel.selected(), Some(Lines::line(11)));

    rt.pointer_down(ed_p1.0, ed_p1.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(ed_p3.0, ed_p3.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(ed_p3.0, ed_p3.1);
    settle(&mut rt);
    assert_eq!((rt.state.code.anchor, rt.state.code.focus), (0, 0));
    assert_eq!(rt.state.ed_presses, vec![1], "drag must not fire on_gutter_press");
    assert_eq!(rt.state.ed_sel.selected(), Some(Lines { start: 11, end: 13 }));

    // 2. CodeView drives LineSelection across click, re-click unselect, drag, and cancel.
    let cv_g = find_path_ends(&rt, "cv/body/gutter").expect("cv gutter").rect;
    let cv_p0 = gutter_row_point(cv_g, PAD_Y, line_px, 0);
    let cv_p1 = gutter_row_point(cv_g, PAD_Y, line_px, 1);
    let cv_p2 = gutter_row_point(cv_g, PAD_Y, line_px, 2);
    let cv_p3 = gutter_row_point(cv_g, PAD_Y, line_px, 3);

    click_point(&mut rt, cv_p1.0, cv_p1.1);
    assert_eq!(rt.state.cv_presses, vec![1]);
    assert_eq!(rt.state.cv_sel.selected(), Some(Lines::line(51)));
    assert_eq!(rt.state.cv_ended, vec![Some(Lines::line(51))]);

    // Re-clicking the sole selected line unselects it in LineSelection.
    click_point(&mut rt, cv_p1.0, cv_p1.1);
    assert_eq!(rt.state.cv_presses, vec![1, 1]);
    assert_eq!(rt.state.cv_sel.selected(), None);
    assert_eq!(rt.state.cv_ended, vec![Some(Lines::line(51)), None]);

    // Dragging line 0 -> line 2 selects 50..=52 without firing on_gutter_press.
    rt.pointer_down(cv_p0.0, cv_p0.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(cv_p2.0, cv_p2.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(cv_p2.0, cv_p2.1);
    settle(&mut rt);
    assert_eq!(rt.state.cv_presses, vec![1, 1]);
    assert_eq!(rt.state.cv_sel.selected(), Some(Lines { start: 50, end: 52 }));

    // Cancelling a drag restores 50..=52 and does not fire on_gutter_press.
    rt.pointer_down(cv_p1.0, cv_p1.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(cv_p3.0, cv_p3.1);
    rt.frame(1.0 / 60.0);
    rt.cancel_pointer();
    settle(&mut rt);
    assert_eq!(rt.state.cv_sel.selected(), Some(Lines { start: 50, end: 52 }));
    assert_eq!(rt.state.cv_presses, vec![1, 1]);

    // 3. Standalone LineNumberGutter drives LineSelection with custom pad_y, first_line, and Shift+click.
    let lng_g = find_el(&rt, "lng").expect("standalone gutter").rect;
    let lng_p0 = gutter_row_point(lng_g, 6.0, line_px, 0);
    let lng_p2 = gutter_row_point(lng_g, 6.0, line_px, 2);

    click_point(&mut rt, lng_p2.0, lng_p2.1);
    assert_eq!(rt.state.lng_presses, vec![2]);
    assert_eq!(rt.state.lng_sel.selected(), Some(Lines::line(202)));
    let first_ev = rt.state.lng_events[0];
    assert_eq!(first_ev.line_number(), 202);
    assert_eq!(first_ev.anchor_line_number(), 202);
    assert_eq!(first_ev.to_line_event(), LineEvent::Press { at: 202, column: Column::Numbers, shift: false });

    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    click_point(&mut rt, lng_p0.0, lng_p0.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    assert_eq!(rt.state.lng_presses, vec![2, 0]);
    assert_eq!(rt.state.lng_sel.selected(), Some(Lines { start: 202, end: 200 }));

    // 4. GutterEvent::to_line_event saturates huge line numbers to u32::MAX cleanly.
    let huge = GutterEvent {
        phase: GutterPhase::Down,
        anchor_line: 0,
        line: usize::MAX,
        first_line: 1,
        clicks: 1,
        shift: true,
    };
    assert_eq!(huge.line_number(), usize::MAX);
    assert_eq!(huge.to_line_event(), LineEvent::Press { at: u32::MAX, column: Column::Numbers, shift: true });
}