use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::text::{RichLayoutOptions, measure_lines_with};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, row};

use super::plan::plan_cache_slot;
use super::wrap_rows::take_measured_logical_lines;
use super::{
    GutterCaches, GutterEvent, GutterOptions, GutterPhase, GutterPlan, gutter_caches_slot,
    resolve_gutter_width_with_folds, visual_rows_per_logical_line,
};
use crate::code_editor::fold::{FOLD_LANE_WIDTH, FoldMap, FoldRange};
use crate::code_editor::{CodeLayoutHandle, PAD_X, PAD_Y};
use crate::{CodeEditor, CodeView, Kit};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn wrapped_fixture(line_count: usize) -> String {
    (0..line_count)
        .map(|i| {
            if i % 3 == 0 {
                format!("line_{i:03} alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu")
            } else {
                format!("line_{i:03}_short")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn chrome_aware_wrap_width_cache_adjusts_and_evicts() {
    let mut caches = GutterCaches::new();
    for bad in [0.0, -4.0, f32::NAN, f32::INFINITY] {
        caches.record_wrap_width(1, bad, 36.0, 20.0);
        assert_eq!(caches.wrap_width_for_chrome(1, 36.0, 20.0), None);
    }

    let text_w = 224.25f32;
    let g2 = 36.0f32;
    let g3 = 44.0f32;
    let pad2 = 20.0f32;
    caches.record_wrap_width(1, text_w, g2, pad2);
    assert_eq!(caches.wrap_width_for_chrome(1, g2, pad2).map(f32::to_bits), Some(text_w.to_bits()));

    // Digit growth, fold-lane addition, and pad_x changes all match Taffy's subtraction order.
    let expected_g3 = (((text_w + pad2) + g2 - g3) - pad2).max(1.0);
    assert_eq!(caches.wrap_width_for_chrome(1, g3, pad2).map(f32::to_bits), Some(expected_g3.to_bits()));

    let g_fold = g2 + FOLD_LANE_WIDTH;
    let expected_fold = (((text_w + pad2) + g2 - g_fold) - pad2).max(1.0);
    assert_eq!(caches.wrap_width_for_chrome(1, g_fold, pad2).map(f32::to_bits), Some(expected_fold.to_bits()));

    let new_pad2 = 32.0f32;
    let expected_pad = (((text_w + pad2) + g2 - g2) - new_pad2).max(1.0);
    assert_eq!(caches.wrap_width_for_chrome(1, g2, new_pad2).map(f32::to_bits), Some(expected_pad.to_bits()));

    // Extreme chrome growth clamps safely to 1.0.
    assert_eq!(caches.wrap_width_for_chrome(1, 900.0, 20.0), Some(1.0));

    // Exceeding MAX_WRAP_WIDTHS (64) evicts older entries and retains the newest site.
    for site in 2..=65u64 {
        caches.record_wrap_width(site, 100.0 + site as f32, 36.0, 20.0);
    }
    assert_eq!(caches.wrap_width_for_chrome(1, 36.0, 20.0), None);
    assert_eq!(caches.wrap_width_for_chrome(65, 36.0, 20.0), Some(165.0));
}

#[test]
fn flex_open_wrapped_code_editor_and_code_view_measure_once_and_skip_unwrapped_bucket() {
    std::thread::spawn(|| {
        let line_count = 40usize;
        let src = wrapped_fixture(line_count);
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let expected_gutter_w = resolve_gutter_width_with_folds(1, line_count, style, None, None, false);

        for pre_focus in [false, true] {
            // 1. Flex-width wrapped CodeEditor.
            struct EdApp {
                code: TextEdit,
                layout: CodeLayoutHandle,
                slot: Rc<RefCell<Option<Rc<RefCell<GutterCaches>>>>>,
                plan_slot: Rc<RefCell<Option<Rc<RefCell<super::plan::GutterPlanCache>>>>>,
            }
            fn ed_view(s: &EdApp, _: &mut Cx<EdApp>) -> El {
                let k = Kit::neutral(true);
                *s.slot.borrow_mut() = Some(gutter_caches_slot());
                *s.plan_slot.borrow_mut() = Some(plan_cache_slot());
                col().w(260.0).child(
                    CodeEditor::new(&s.code)
                        .plain()
                        .wrap(true)
                        .height(220.0)
                        .layout_handle(&s.layout)
                        .on_edit(|st: &mut EdApp| &mut st.code)
                        .build(&k),
                )
            }

            let layout = CodeLayoutHandle::new();
            let slot_cap = Rc::new(RefCell::new(None));
            let plan_cap = Rc::new(RefCell::new(None));
            let mut rt = Runtime::new(
                EdApp {
                    code: TextEdit::new(&src),
                    layout: layout.clone(),
                    slot: Rc::clone(&slot_cap),
                    plan_slot: Rc::clone(&plan_cap),
                },
                ed_view,
                (320.0, 260.0),
                Env::new(true, 1.0),
            );
            take_measured_logical_lines();
            if pre_focus {
                rt.window_focus(true);
            }
            rt.frame(0.0);
            let slot = slot_cap.borrow().clone().expect("gutter slot");
            let plan_slot = plan_cap.borrow().clone().expect("plan slot");
            assert_eq!(take_measured_logical_lines(), 0, "CodeEditor Frame 0 (pre_focus={pre_focus}) must measure 0 lines");
            assert_eq!(slot.borrow().wrap_rows_bytes(), 0, "CodeEditor Frame 0 must not populate wrap_rows");
            assert_eq!(plan_slot.borrow().bytes(), 0, "CodeEditor Frame 0 must not pollute GutterPlanCache");
            assert!(!slot.borrow().has_wrap_rows_bucket(style, None, false));
            assert!(!layout.is_wrap_settled(), "CodeEditor Frame 0 must remain unsettled until Commit 1");
            let g0 = find(&rt, "gutter").expect("gutter on Frame 0");
            assert_eq!(g0.rect[2].to_bits(), expected_gutter_w.to_bits());

            rt.frame(1.0 / 60.0);
            rt.frame(2.0 / 60.0);
            assert_eq!(
                take_measured_logical_lines(),
                line_count,
                "CodeEditor flex open (pre_focus={pre_focus}) must measure exactly 1x",
            );
            assert!(layout.is_wrap_settled());
            let settled_w = layout.text_rect().expect("text rect")[2];
            assert!(!slot.borrow().has_wrap_rows_bucket(style, None, false), "must never create width_bits=None bucket");
            assert_eq!(slot.borrow().wrap_rows_bucket_count(), 1);
            assert!(slot.borrow().has_wrap_rows_bucket(style, Some(settled_w), false));
            let gn = find(&rt, "gutter-numbers").expect("gutter-numbers");
            assert!(gn.text.as_deref().unwrap_or("").contains("\n\n"), "wrapped lines must emit continuations");
            drop(rt);

            // 2. Flex-width wrapped CodeView.
            struct ViewApp {
                src: String,
                layout: CodeLayoutHandle,
                slot: Rc<RefCell<Option<Rc<RefCell<GutterCaches>>>>>,
                plan_slot: Rc<RefCell<Option<Rc<RefCell<super::plan::GutterPlanCache>>>>>,
            }
            fn cv_view(s: &ViewApp, _: &mut Cx<ViewApp>) -> El {
                let k = Kit::neutral(true);
                *s.slot.borrow_mut() = Some(gutter_caches_slot());
                *s.plan_slot.borrow_mut() = Some(plan_cache_slot());
                col().w(260.0).child(
                    CodeView::new(&s.src)
                        .plain()
                        .wrap(true)
                        .height(220.0)
                        .layout_handle(&s.layout)
                        .build(&k),
                )
            }

            let cv_layout = CodeLayoutHandle::new();
            let cv_slot_cap = Rc::new(RefCell::new(None));
            let cv_plan_cap = Rc::new(RefCell::new(None));
            let mut cv_rt = Runtime::new(
                ViewApp {
                    src: src.clone(),
                    layout: cv_layout.clone(),
                    slot: Rc::clone(&cv_slot_cap),
                    plan_slot: Rc::clone(&cv_plan_cap),
                },
                cv_view,
                (320.0, 260.0),
                Env::new(true, 1.0),
            );
            take_measured_logical_lines();
            if pre_focus {
                cv_rt.window_focus(true);
            }
            cv_rt.frame(0.0);
            let cv_slot = cv_slot_cap.borrow().clone().expect("cv gutter slot");
            let cv_plan = cv_plan_cap.borrow().clone().expect("cv plan slot");
            assert_eq!(take_measured_logical_lines(), 0, "CodeView Frame 0 (pre_focus={pre_focus}) must measure 0 lines");
            assert_eq!(cv_slot.borrow().wrap_rows_bytes(), 0);
            assert_eq!(cv_plan.borrow().bytes(), 0);
            assert!(!cv_layout.is_wrap_settled());

            cv_rt.frame(1.0 / 60.0);
            cv_rt.frame(2.0 / 60.0);
            assert_eq!(
                take_measured_logical_lines(),
                line_count,
                "CodeView flex open (pre_focus={pre_focus}) must measure exactly 1x",
            );
            assert!(cv_layout.is_wrap_settled());
            let cv_w = cv_layout.text_rect().expect("cv text rect")[2];
            assert!(!cv_slot.borrow().has_wrap_rows_bucket(style, None, false));
            assert_eq!(cv_slot.borrow().wrap_rows_bucket_count(), 1);
            assert!(cv_slot.borrow().has_wrap_rows_bucket(style, Some(cv_w), false));
        }
    })
    .join()
    .unwrap();
}

#[test]
fn flex_open_matches_explicit_wrap_width_with_folds_caret_and_gutter_hit_testing() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let line_px = style.line_px();
        let src = wrapped_fixture(14);
        let folds = vec![FoldRange::collapsed(3, 6)];

        // Provisional wrap_pending plan preserves folded gutter geometry & hit_source_line with 0 Parley calls.
        let fold_map = FoldMap::new(14, &folds);
        let disp = fold_map.display_text(&src, None);
        take_measured_logical_lines();
        let pending_plan = GutterPlan::build_with_folds(
            &src,
            &disp,
            14,
            style,
            GutterOptions {
                first_line: 1,
                min_digits: None,
                explicit_width: None,
                active_line: Some(8),
                wrap_width: None,
                wrap_pending: true,
                wrap_anywhere: false,
                word_break: rune::WordBreak::Normal,
                line_starts: None,
                format_numbers: true,
            },
            Some(&fold_map),
            None,
        );
        assert_eq!(take_measured_logical_lines(), 0);
        assert_eq!(pending_plan.gutter_width, resolve_gutter_width_with_folds(1, 14, style, None, None, true));
        assert_eq!(pending_plan.fold_markers.len(), 1);
        assert_eq!(pending_plan.hit_source_line(PAD_Y + 4.5 * line_px, PAD_Y), Some(7));

        struct App {
            code: TextEdit,
            folds: Vec<FoldRange>,
            explicit_w: Option<f32>,
            layout: CodeLayoutHandle,
            clicks: Vec<usize>,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            col().w(260.0).child(
                CodeEditor::new(&s.code)
                    .plain()
                    .wrap(true)
                    .wrap_width(s.explicit_w)
                    .folds(&s.folds)
                    .height(260.0)
                    .layout_handle(&s.layout)
                    .on_gutter_press(|st: &mut App, ev: GutterEvent, _| {
                        if ev.phase == GutterPhase::Down {
                            st.clicks.push(ev.line);
                        }
                        false
                    })
                    .on_edit(|st: &mut App| &mut st.code)
                    .build(&k),
            )
        }

        let mut edit = TextEdit::new(&src);
        let line8_byte = edit.line_range(8).start;
        edit.set_caret(line8_byte);

        let flex_layout = CodeLayoutHandle::new();
        let mut flex_rt = Runtime::new(
            App {
                code: edit.clone(),
                folds: folds.clone(),
                explicit_w: None,
                layout: flex_layout.clone(),
                clicks: Vec::new(),
            },
            view,
            (320.0, 300.0),
            Env::new(true, 1.0),
        );
        take_measured_logical_lines();
        flex_rt.frame(0.0);
        assert_eq!(take_measured_logical_lines(), 0);
        assert!(!flex_layout.is_wrap_settled());
        assert!(find(&flex_rt, "fold-3").is_some(), "Frame 0 must render fold controls");
        assert!(find(&flex_rt, "active-line").is_some(), "Frame 0 must render active-line band");

        // Settle flex open and compare bit-identically against explicit wrap_width(Some(settled_w)).
        flex_rt.frame(1.0 / 60.0);
        flex_rt.settle_all();
        flex_rt.frame(2.0 / 60.0);
        assert!(flex_layout.is_wrap_settled());
        let settled_w = flex_layout.text_rect().expect("flex text rect")[2];

        let exp_layout = CodeLayoutHandle::new();
        let mut exp_rt = Runtime::new(
            App {
                code: edit,
                folds,
                explicit_w: Some(settled_w),
                layout: exp_layout.clone(),
                clicks: Vec::new(),
            },
            view,
            (320.0, 300.0),
            Env::new(true, 1.0),
        );
        exp_rt.frame(0.0);
        exp_rt.frame(1.0 / 60.0);
        assert!(exp_layout.is_wrap_settled());

        let fg = find(&flex_rt, "gutter-numbers").expect("flex gutter-numbers");
        let eg = find(&exp_rt, "gutter-numbers").expect("explicit gutter-numbers");
        assert_eq!(fg.text, eg.text);
        assert_eq!(fg.rect.map(f32::to_bits), eg.rect.map(f32::to_bits));
        let fa = find(&flex_rt, "active-line").expect("flex active-line");
        let ea = find(&exp_rt, "active-line").expect("explicit active-line");
        assert_eq!(fa.rect.map(f32::to_bits), ea.rect.map(f32::to_bits));

        let f_snap = flex_layout.snapshot().expect("flex snapshot");
        let e_snap = exp_layout.snapshot().expect("explicit snapshot");
        assert_eq!(f_snap.wrap_width().map(f32::to_bits), e_snap.wrap_width().map(f32::to_bits));
        assert_eq!(f_snap.total_height().to_bits(), e_snap.total_height().to_bits());
        assert_eq!(f_snap.visible_lines(), e_snap.visible_lines());
        assert_eq!(f_snap.visual_rows(), e_snap.visual_rows());

        // Settled gutter press hit-tests the collapsed fold header accurately and selects the folded range.
        let gutter_rect = find(&flex_rt, "gutter").expect("gutter").rect;
        let fold_row = f_snap.visible_line_for_source(3).expect("fold header metrics");
        let click_x = gutter_rect[0] + 6.0;
        let click_y = gutter_rect[1] + PAD_Y + fold_row.y + 0.5 * line_px;
        flex_rt.pointer_down(click_x, click_y);
        flex_rt.frame(3.0 / 60.0);
        flex_rt.pointer_up(click_x, click_y);
        flex_rt.frame(4.0 / 60.0);
        assert_eq!(flex_rt.state.clicks, vec![3]);
        assert_eq!(flex_rt.state.code.line_of_byte(flex_rt.state.code.anchor), 3);

        // Keyboard caret move stays in sync after settle.
        flex_rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        flex_rt.frame(5.0 / 60.0);
        assert!(flex_rt.state.code.focus >= flex_rt.state.code.line_range(7).start);
    })
    .join()
    .unwrap();
}

#[test]
fn flex_wrapped_resize_and_digit_boundary_transitions_avoid_extra_rebuild() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;

        // 1. Sub-0.5 pt word-break straddle resize on flex-width wrapped CodeEditor.
        let line = "alpha beta gamma delta epsilon";
        let opts = RichLayoutOptions::default();
        let (mut lo, mut hi) = (10.0f32, 600.0f32);
        for _ in 0..32 {
            let mid = 0.5 * (lo + hi);
            if measure_lines_with(line, style, Some(mid), opts).len() >= 2 { lo = mid; } else { hi = mid; }
        }
        let lo_mount = (lo - 0.1).max(1.0);
        let hi_mount = hi + 0.1;
        assert!(hi_mount - lo_mount < 0.5);
        let doc = format!("{line}\nshort");
        let expected_narrow: usize = visual_rows_per_logical_line(&doc, 2, style, lo_mount, false, None).iter().sum();

        struct ResizeApp {
            code: TextEdit,
            container_w: f32,
            min_digits: Option<usize>,
            layout: CodeLayoutHandle,
            builds: Rc<Cell<usize>>,
        }
        fn resize_view(s: &ResizeApp, _: &mut Cx<ResizeApp>) -> El {
            s.builds.set(s.builds.get() + 1);
            let k = Kit::neutral(true);
            let mut ed = CodeEditor::new(&s.code)
                .plain()
                .wrap(true)
                .rows(4)
                .layout_handle(&s.layout)
                .on_edit(|st: &mut ResizeApp| &mut st.code);
            if let Some(d) = s.min_digits {
                ed = ed.gutter_digits(d);
            }
            col().child(col().w(s.container_w).child(ed.build(&k)))
        }

        let layout = CodeLayoutHandle::new();
        let builds = Rc::new(Cell::new(0));
        let probe_w = hi + 120.0;
        let mut rt = Runtime::new(
            ResizeApp {
                code: TextEdit::new(&doc),
                container_w: probe_w,
                min_digits: None,
                layout: layout.clone(),
                builds: Rc::clone(&builds),
            },
            resize_view,
            (hi + 220.0, 260.0),
            Env::new(true, 1.0),
        );
        let mut t = 0.0;
        for _ in 0..3 { rt.frame(t); t += 1.0 / 60.0; }
        let chrome_w = probe_w - find(&rt, "input").expect("input").rect[2];

        rt.update(|s, tx| { s.container_w = chrome_w + hi_mount; tx.instant(); });
        for _ in 0..3 { rt.frame(t); t += 1.0 / 60.0; }
        assert_eq!(find(&rt, "gutter-numbers").and_then(|e| e.text).as_deref(), Some("1\n2"));

        rt.update(|s, tx| { s.container_w = chrome_w + lo_mount; tx.instant(); });
        for _ in 0..3 { rt.frame(t); t += 1.0 / 60.0; }
        let narrow_text = find(&rt, "gutter-numbers").and_then(|e| e.text).unwrap_or_default();
        assert_eq!(narrow_text.split('\n').count(), expected_narrow);
        assert!(layout.is_wrap_settled());

        // 2. Digit transitions 9 -> 10 (with gutter_digits(1)) and 99 -> 100 -> 99 resolve in the
        //    same frame with zero extra layout-feedback commit.
        for (start_lines, min_digits, shrink_back) in [(9usize, Some(1usize), false), (99usize, None, true)] {
            let d_layout = CodeLayoutHandle::new();
            let d_builds = Rc::new(Cell::new(0));
            let base_src = wrapped_fixture(start_lines);
            let mut drt = Runtime::new(
                ResizeApp {
                    code: TextEdit::new(&base_src),
                    container_w: 280.0,
                    min_digits,
                    layout: d_layout.clone(),
                    builds: Rc::clone(&d_builds),
                },
                resize_view,
                (340.0, 260.0),
                Env::new(true, 1.0),
            );
            let mut dt = 0.0;
            for _ in 0..3 { drt.frame(dt); dt += 1.0 / 60.0; }
            drt.settle_all();
            drt.frame(dt);
            dt += 1.0 / 60.0;
            assert!(d_layout.is_wrap_settled());
            let g_before = resolve_gutter_width_with_folds(1, start_lines, style, min_digits, None, false);
            assert_eq!(find(&drt, "gutter").expect("gutter").rect[2].to_bits(), g_before.to_bits());

            d_builds.set(0);
            drt.update(|s, tx| {
                let end = s.code.text.len();
                s.code.set_caret(end);
                s.code.insert("\nnew wrapped line alpha beta gamma delta epsilon");
                tx.instant();
            });
            drt.frame(dt);
            dt += 1.0 / 60.0;
            drt.frame(dt);
            dt += 1.0 / 60.0;
            assert_eq!(
                d_builds.get(),
                1,
                "{start_lines} -> {} digit growth must resolve in the same frame with 0 extra commits",
                start_lines + 1,
            );
            let expected_g_grown = resolve_gutter_width_with_folds(1, start_lines + 1, style, min_digits, None, false);
            let g_grown = find(&drt, "gutter").expect("grown gutter").rect[2];
            assert!(g_grown > g_before && g_grown.to_bits() == expected_g_grown.to_bits());
            let settled_text_w = d_layout.text_rect().expect("settled text rect")[2];
            assert_eq!(find(&drt, "input").expect("input").rect[2].to_bits(), settled_text_w.to_bits());
            assert_eq!(d_layout.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(settled_text_w.to_bits()));
            assert!(d_layout.is_wrap_settled());

            if shrink_back {
                d_builds.set(0);
                drt.update(|s, tx| {
                    s.code = TextEdit::new(&base_src);
                    tx.instant();
                });
                drt.frame(dt);
                dt += 1.0 / 60.0;
                drt.frame(dt);
                assert_eq!(d_builds.get(), 1, "100 -> 99 digit shrink must resolve in the same frame");
                let g_shrunk = find(&drt, "gutter").expect("shrunk gutter").rect[2];
                assert_eq!(g_shrunk.to_bits(), g_before.to_bits());
                let settled_text_w2 = d_layout.text_rect().expect("shrunk text rect")[2];
                assert_eq!(find(&drt, "input").expect("input").rect[2].to_bits(), settled_text_w2.to_bits());
                assert_eq!(
                    d_layout.snapshot().unwrap().wrap_width().map(f32::to_bits),
                    Some(settled_text_w2.to_bits()),
                );
                assert!(d_layout.is_wrap_settled());
            }
        }
    })
    .join()
    .unwrap();
}

#[test]
fn collapsed_zero_width_flex_container_has_no_rebuild_loop_and_measures_once_on_widen() {
    std::thread::spawn(|| {
        let line_count = 16usize;
        let src = wrapped_fixture(line_count);
        struct App {
            code: TextEdit,
            container_w: f32,
            layout: CodeLayoutHandle,
            builds: Rc<Cell<usize>>,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            s.builds.set(s.builds.get() + 1);
            let k = Kit::neutral(true);
            col().child(
                col().w(s.container_w).child(
                    CodeEditor::new(&s.code)
                        .plain()
                        .wrap(true)
                        .height(200.0)
                        .layout_handle(&s.layout)
                        .on_edit(|st: &mut App| &mut st.code)
                        .build(&k),
                ),
            )
        }

        let layout = CodeLayoutHandle::new();
        let builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            App {
                code: TextEdit::new(&src),
                container_w: 0.0,
                layout: layout.clone(),
                builds: Rc::clone(&builds),
            },
            view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        take_measured_logical_lines();
        for step in 0..6 {
            rt.frame(step as f64 / 60.0);
        }
        assert_eq!(builds.get(), 1, "w(0.0) collapsed container must not loop rebuilds");
        assert_eq!(take_measured_logical_lines(), 0, "w(0.0) collapsed container must measure 0 lines");
        assert!(!layout.is_wrap_settled(), "w(0.0) observation must never mark wrap settled");

        rt.update(|s, tx| {
            s.container_w = 280.0;
            tx.instant();
        });
        for step in 6..10 {
            rt.frame(step as f64 / 60.0);
        }
        assert_eq!(
            take_measured_logical_lines(),
            line_count,
            "widening from w(0.0) must measure the full gutter exactly once",
        );
        assert!(layout.is_wrap_settled());
        let expected_w = 280.0 - find(&rt, "gutter").expect("gutter").rect[2] - 2.0 * PAD_X;
        assert_eq!(layout.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(expected_w.to_bits()));

        // Re-collapsing a settled editor back to w(0.0) clears settled state without looping rebuilds.
        builds.set(0);
        rt.update(|s, tx| {
            s.container_w = 0.0;
            tx.instant();
        });
        for step in 10..14 {
            rt.frame(step as f64 / 60.0);
        }
        assert_eq!(builds.get(), 1, "re-collapsing to w(0.0) must not loop rebuilds");
        assert!(!layout.is_wrap_settled(), "re-collapsing to w(0.0) must mark wrap unsettled");
    })
    .join()
    .unwrap();
}

#[test]
fn mounted_editor_survives_rest_and_eviction_and_unconfirmed_estimate_starts_unsettled() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let line_count = 24usize;
        let src = wrapped_fixture(line_count);

        // 1. Unconfirmed fixed-width estimate before layout must NOT report is_wrap_settled() == true.
        let est_handle = CodeLayoutHandle::new();
        let est_edit = TextEdit::new(&src);
        drop(
            CodeEditor::new(&est_edit)
                .width(Some(260.0))
                .wrap(true)
                .layout_handle(&est_handle)
                .build(&k),
        );
        assert!(
            !est_handle.is_wrap_settled(),
            "fixed-width estimate before layout confirmation must report is_wrap_settled() == false",
        );

        // 2. Mounted flex-width wrapped CodeEditor survives rt.rest() and MAX_WRAP_WIDTHS churn
        //    without stranding a subsequent same-size keystroke in wrap_pending.
        struct App {
            open: bool,
            code: TextEdit,
            layout: CodeLayoutHandle,
            slot: Rc<RefCell<Option<Rc<RefCell<GutterCaches>>>>>,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            *s.slot.borrow_mut() = Some(gutter_caches_slot());
            if s.open {
                col().w(260.0).child(
                    CodeEditor::new(&s.code)
                        .plain()
                        .wrap(true)
                        .height(220.0)
                        .layout_handle(&s.layout)
                        .on_edit(|st: &mut App| &mut st.code)
                        .build(&k),
                )
            } else {
                rune::el()
            }
        }

        let layout = CodeLayoutHandle::new();
        let slot_cap = Rc::new(RefCell::new(None));
        let mut rt = Runtime::new(
            App {
                open: true,
                code: TextEdit::new(&src),
                layout: layout.clone(),
                slot: Rc::clone(&slot_cap),
            },
            view,
            (320.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(2.0 / 60.0);
        assert!(layout.is_wrap_settled());
        let settled_w = layout.text_rect().expect("settled text rect")[2];
        let before_gutter = find(&rt, "gutter-numbers").and_then(|e| e.text).expect("gutter text");
        assert!(before_gutter.contains("\n\n"), "fixture must wrap before rest()");

        // Rest while mounted AND flood unmounted sites past MAX_WRAP_WIDTHS (64).
        let slot = slot_cap.borrow().clone().expect("gutter slot");
        rt.rest();
        for site in 10_000..10_070u64 {
            slot.borrow_mut().record_wrap_width(site, 150.0, 36.0, 20.0);
        }

        // Perform a same-size 1-character replacement on a short line so the layout rect does NOT
        // change (on_layout_any_exact will not re-fire).
        rt.update(|s, _| {
            let r = s.code.line_range(1);
            s.code.set_selection(r.end - 1, r.end);
            s.code.insert("X");
        });
        rt.frame(3.0 / 60.0);
        rt.frame(4.0 / 60.0);

        assert!(layout.is_wrap_settled(), "same-size edit after rest()/eviction must remain settled");
        assert_eq!(layout.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(settled_w.to_bits()));
        let after_gutter = find(&rt, "gutter-numbers").and_then(|e| e.text).expect("gutter text after edit");
        assert_eq!(after_gutter, before_gutter, "wrapped gutter must not revert to unwrapped provisional rows");
        assert!(!slot.borrow().has_wrap_rows_bucket(style, None, false));

        // Unmounting and resting releases the site entry cleanly with zero leaks.
        rt.update(|s, _| s.open = false);
        rt.frame(5.0 / 60.0);
        rt.settle_all();
        rt.frame(6.0 / 60.0);
        rt.rest();
        assert_eq!(slot.borrow().wrap_widths_len(), 0, "unmounted editor must release wrap_widths pin on rest()");
    })
    .join()
    .unwrap();
}

#[test]
fn wrapped_editor_and_code_view_in_narrow_row_column_number_wrapped_rows_on_mount() {
    std::thread::spawn(|| {
        const DOC: &str = "short line\nthis second line is long enough to wrap across multiple visual rows inside a three hundred point column\nthird line";

        // 1. Exact issue #7929 repro: wrapped CodeEditor with width(None) in row().w_full() > col().w(300.0).
        struct EdApp { code: TextEdit, builds: Rc<Cell<usize>> }
        fn ed_view(s: &EdApp, _: &mut Cx<EdApp>) -> El {
            s.builds.set(s.builds.get() + 1);
            row().w_full().child(
                col().w(300.0).child(
                    CodeEditor::new(&s.code).plain().width(None).wrap(true).line_numbers(true)
                        .on_edit(|st: &mut EdApp| &mut st.code)
                        .build(&Kit::neutral(true)),
                ),
            )
        }
        let ed_builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            EdApp { code: TextEdit::new(DOC), builds: Rc::clone(&ed_builds) },
            ed_view, (800.0, 400.0), Env::new(true, 1.0),
        );
        take_measured_logical_lines();
        rt.frame(0.0);
        assert_eq!(take_measured_logical_lines(), 0, "CodeEditor Frame 0 flex-open must measure 0 logical lines");
        rt.frame(1.0 / 60.0); rt.settle_all(); rt.frame(2.0 / 60.0);
        let at_mount = find(&rt, "gutter-numbers").and_then(|e| e.text).expect("CodeEditor gutter-numbers");
        assert!(at_mount.contains("2\n\n"), "wrapped CodeEditor must emit continuation row on mount, got: {at_mount:?}");
        ed_builds.set(0);
        for step in 3..6 { rt.frame(step as f64 / 60.0); }
        assert_eq!(ed_builds.get(), 0, "settled narrow-column CodeEditor must trigger zero extra commits");
        drop(rt);

        // 2. CodeView counterpart in row().w_full() > col().w(300.0) with height: None, width: None.
        struct CvApp { src: String, builds: Rc<Cell<usize>> }
        fn cv_view(s: &CvApp, _: &mut Cx<CvApp>) -> El {
            s.builds.set(s.builds.get() + 1);
            row().w_full().child(
                col().w(300.0).child(
                    CodeView::new(&s.src).plain().width(None).wrap(true).line_numbers(true)
                        .build(&Kit::neutral(true)),
                ),
            )
        }
        let cv_builds = Rc::new(Cell::new(0));
        let mut cv_rt = Runtime::new(
            CvApp { src: DOC.to_string(), builds: Rc::clone(&cv_builds) },
            cv_view, (800.0, 400.0), Env::new(true, 1.0),
        );
        take_measured_logical_lines();
        cv_rt.frame(0.0);
        assert_eq!(take_measured_logical_lines(), 0, "CodeView Frame 0 flex-open must measure 0 logical lines");
        cv_rt.frame(1.0 / 60.0); cv_rt.settle_all(); cv_rt.frame(2.0 / 60.0);
        let cv_mount = find(&cv_rt, "gutter-numbers").and_then(|e| e.text).expect("CodeView gutter-numbers");
        assert!(cv_mount.contains("2\n\n"), "wrapped CodeView must emit continuation row on mount, got: {cv_mount:?}");
        cv_builds.set(0);
        for step in 3..6 { cv_rt.frame(step as f64 / 60.0); }
        assert_eq!(cv_builds.get(), 0, "settled narrow-column CodeView must trigger zero extra commits");
    }).join().unwrap();
}

#[test]
fn wrapped_editor_and_code_view_inside_memo_settle_on_mount_without_width_change() {
    std::thread::spawn(|| {
        const DOC: &str = "short line\nthis second line is long enough to wrap across multiple visual rows inside a three hundred point column\nthird line";

        // 1. Wrapped CodeEditor inside rune::memo without CodeLayoutHandle in the memo key.
        struct MemoEdApp { code: TextEdit, width: u32, memo_builds: Rc<Cell<usize>> }
        fn memo_ed_view(s: &MemoEdApp, _: &mut Cx<MemoEdApp>) -> El {
            row().w_full().child(rune::memo("col", (s.code.content_revision(), s.width), || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                col().w(s.width as f32).child(
                    CodeEditor::new(&s.code).plain().width(None).wrap(true).line_numbers(true)
                        .on_edit(|st: &mut MemoEdApp| &mut st.code).build(&Kit::neutral(true)),
                )
            }))
        }
        let ed_memo_builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            MemoEdApp { code: TextEdit::new(DOC), width: 300, memo_builds: Rc::clone(&ed_memo_builds) },
            memo_ed_view, (800.0, 400.0), Env::new(true, 1.0),
        );
        take_measured_logical_lines();
        rt.frame(0.0);
        assert_eq!(take_measured_logical_lines(), 0, "memo CodeEditor Frame 0 must measure 0 logical lines");
        assert_eq!(ed_memo_builds.get(), 1);
        rt.frame(1.0 / 60.0);
        let at_mount = find(&rt, "gutter-numbers").and_then(|e| e.text).expect("memo CodeEditor gutter");
        assert!(at_mount.contains("2\n\n"), "memo CodeEditor must settle continuation rows on Frame 1, got: {at_mount:?}");
        assert_eq!(ed_memo_builds.get(), 2, "memo CodeEditor must rebuild once on Frame 1 settle");
        for step in 2..5 { rt.frame(step as f64 / 60.0); }
        assert_eq!(ed_memo_builds.get(), 2, "settled memo CodeEditor must stay idle on steady frames");

        ed_memo_builds.set(0);
        rt.update(|s, tx| { s.width = 0; tx.instant(); });
        for step in 5..9 { rt.frame(step as f64 / 60.0); }
        assert_eq!(ed_memo_builds.get(), 1, "collapsed w(0.0) memo CodeEditor must not spin");
        drop(rt);

        // 2. Wrapped CodeView inside rune::memo without CodeLayoutHandle in the memo key.
        struct MemoCvApp { src: String, rev: u64, width: u32, memo_builds: Rc<Cell<usize>> }
        fn memo_cv_view(s: &MemoCvApp, _: &mut Cx<MemoCvApp>) -> El {
            row().w_full().child(rune::memo("col", (s.rev, s.width), || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                col().w(s.width as f32).child(
                    CodeView::new(&s.src).plain().width(None).wrap(true).line_numbers(true).build(&Kit::neutral(true)),
                )
            }))
        }
        let cv_memo_builds = Rc::new(Cell::new(0));
        let mut cv_rt = Runtime::new(
            MemoCvApp { src: DOC.to_string(), rev: 1, width: 300, memo_builds: Rc::clone(&cv_memo_builds) },
            memo_cv_view, (800.0, 400.0), Env::new(true, 1.0),
        );
        take_measured_logical_lines();
        cv_rt.frame(0.0);
        assert_eq!(take_measured_logical_lines(), 0, "memo CodeView Frame 0 must measure 0 logical lines");
        assert_eq!(cv_memo_builds.get(), 1);
        cv_rt.frame(1.0 / 60.0);
        let cv_mount = find(&cv_rt, "gutter-numbers").and_then(|e| e.text).expect("memo CodeView gutter");
        assert!(cv_mount.contains("2\n\n"), "memo CodeView must settle continuation rows on Frame 1, got: {cv_mount:?}");
        assert_eq!(cv_memo_builds.get(), 2, "memo CodeView must rebuild once on Frame 1 settle");
        for step in 2..5 { cv_rt.frame(step as f64 / 60.0); }
        assert_eq!(cv_memo_builds.get(), 2, "settled memo CodeView must stay idle on steady frames");
    }).join().unwrap();
}

#[test]
fn label_and_cache_key_swap_at_unchanged_geometry_keeps_wrapped_numbering() {
    std::thread::spawn(|| {
        const DOC: &str = "short line\nthis second line is long enough to wrap across multiple visual rows inside a three hundred point column\nthird line";

        // 1. Mounted wrapped CodeEditor swapping .label() and .cache_key() at unchanged geometry.
        struct EdApp { code: TextEdit, label: &'static str, cache_key: u64, builds: Rc<Cell<usize>> }
        fn ed_view(s: &EdApp, _: &mut Cx<EdApp>) -> El {
            s.builds.set(s.builds.get() + 1);
            row().w_full().child(
                col().w(300.0).child(
                    CodeEditor::new(&s.code).plain().width(None).wrap(true).line_numbers(true)
                        .label(s.label).cache_key(s.cache_key)
                        .on_edit(|st: &mut EdApp| &mut st.code)
                        .build(&Kit::neutral(true)),
                ),
            )
        }
        let ed_builds = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            EdApp { code: TextEdit::new(DOC), label: "Alpha", cache_key: 1, builds: Rc::clone(&ed_builds) },
            ed_view, (800.0, 400.0), Env::new(true, 1.0),
        );
        rt.frame(0.0); rt.frame(1.0 / 60.0); rt.settle_all(); rt.frame(2.0 / 60.0);
        let settled = find(&rt, "gutter-numbers").and_then(|e| e.text).expect("CodeEditor gutter");
        assert!(settled.contains("2\n\n"), "settled CodeEditor must wrap before swap, got: {settled:?}");
        ed_builds.set(0);
        rt.update(|s, tx| { s.label = "Beta"; s.cache_key = 2; tx.instant(); });
        for step in 3..6 { rt.frame(step as f64 / 60.0); }
        assert_eq!(find(&rt, "gutter-numbers").and_then(|e| e.text).as_deref(), Some(settled.as_str()));
        assert_eq!(ed_builds.get(), 1, "CodeEditor label/cache_key swap must resolve in 1 commit");
        drop(rt);

        // 2. Mounted wrapped CodeView swapping .label() and .cache_key() at unchanged geometry.
        struct CvApp { src: String, label: &'static str, cache_key: u64, builds: Rc<Cell<usize>> }
        fn cv_view(s: &CvApp, _: &mut Cx<CvApp>) -> El {
            s.builds.set(s.builds.get() + 1);
            row().w_full().child(
                col().w(300.0).child(
                    CodeView::new(&s.src).plain().width(None).wrap(true).line_numbers(true)
                        .label(s.label).cache_key(s.cache_key)
                        .build(&Kit::neutral(true)),
                ),
            )
        }
        let cv_builds = Rc::new(Cell::new(0));
        let mut cv_rt = Runtime::new(
            CvApp { src: DOC.to_string(), label: "Alpha", cache_key: 1, builds: Rc::clone(&cv_builds) },
            cv_view, (800.0, 400.0), Env::new(true, 1.0),
        );
        cv_rt.frame(0.0); cv_rt.frame(1.0 / 60.0); cv_rt.settle_all(); cv_rt.frame(2.0 / 60.0);
        let cv_settled = find(&cv_rt, "gutter-numbers").and_then(|e| e.text).expect("CodeView gutter");
        assert!(cv_settled.contains("2\n\n"), "settled CodeView must wrap before swap, got: {cv_settled:?}");
        cv_builds.set(0);
        cv_rt.update(|s, tx| { s.label = "Beta"; s.cache_key = 2; tx.instant(); });
        for step in 3..6 { cv_rt.frame(step as f64 / 60.0); }
        assert_eq!(find(&cv_rt, "gutter-numbers").and_then(|e| e.text).as_deref(), Some(cv_settled.as_str()));
        assert_eq!(cv_builds.get(), 1, "CodeView label/cache_key swap must resolve in 1 commit");
    })
    .join()
    .unwrap();
}

#[test]
fn sibling_helper_cache_key_swap_preserves_wrapped_numbering_without_cross_contamination() {
    std::thread::spawn(|| {
        const DOC: &str = "short line\nthis second line wraps inside a two hundred sixty point column easily\nthird";
        fn make_ed(
            k: &Kit,
            code: &TextEdit,
            cache_key: u64,
            layout: &CodeLayoutHandle,
            lens: impl for<'a> Fn(&'a mut App) -> &'a mut TextEdit + 'static,
        ) -> El {
            CodeEditor::new(code).plain().width(None).wrap(true).line_numbers(true)
                .cache_key(cache_key).layout_handle(layout).on_edit(lens).build(k)
        }
        struct App {
            left: TextEdit,
            right: TextEdit,
            left_ck: u64,
            right_ck: u64,
            l0: CodeLayoutHandle,
            l1: CodeLayoutHandle,
            builds: Rc<Cell<usize>>,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            s.builds.set(s.builds.get() + 1);
            let k = Kit::neutral(true);
            row().w_full()
                .child(col().key("sib-0").w(260.0).child(make_ed(&k, &s.left, s.left_ck, &s.l0, |st| &mut st.left)))
                .child(col().key("sib-1").w(340.0).child(make_ed(&k, &s.right, s.right_ck, &s.l1, |st| &mut st.right)))
        }
        let find_under = |rt: &Runtime<App>, anc: &str, key: &str| {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && e.path.split('/').any(|p| p == anc))
        };
        let (l0, l1, builds) = (CodeLayoutHandle::new(), CodeLayoutHandle::new(), Rc::new(Cell::new(0)));
        let mut rt = Runtime::new(
            App { left: TextEdit::new(DOC), right: TextEdit::new(DOC), left_ck: 1, right_ck: 2, l0: l0.clone(), l1: l1.clone(), builds: Rc::clone(&builds) },
            view, (700.0, 320.0), Env::new(true, 1.0),
        );
        rt.frame(0.0); rt.frame(1.0 / 60.0); rt.settle_all(); rt.frame(2.0 / 60.0);
        let g0 = find_under(&rt, "sib-0", "gutter-numbers").and_then(|e| e.text).expect("sib-0 gutter");
        let g1 = find_under(&rt, "sib-1", "gutter-numbers").and_then(|e| e.text).expect("sib-1 gutter");
        let w0 = l0.snapshot().unwrap().wrap_width().expect("sib-0 width");
        let w1 = l1.snapshot().unwrap().wrap_width().expect("sib-1 width");
        assert!(g0.contains("2\n\n") && w1 > w0 + 60.0, "siblings must settle distinct widths ({w0} vs {w1})");

        // Swap .cache_key() on sibling 0 at unchanged geometry: must keep exact wrapped numbering & distinct widths.
        builds.set(0);
        rt.update(|s, tx| { s.left_ck = 10; tx.instant(); });
        for step in 3..6 { rt.frame(step as f64 / 60.0); }
        assert_eq!(find_under(&rt, "sib-0", "gutter-numbers").and_then(|e| e.text).as_deref(), Some(g0.as_str()));
        assert_eq!(find_under(&rt, "sib-1", "gutter-numbers").and_then(|e| e.text).as_deref(), Some(g1.as_str()));
        assert_eq!(l0.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(w0.to_bits()));
        assert_eq!(l1.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(w1.to_bits()));
        assert_eq!(builds.get(), 1, "sibling cache_key swap must settle in 1 commit without stranding");
    }).join().unwrap();
}

#[test]
fn lensless_sibling_cache_key_exchange_preserves_each_columns_width() {
    std::thread::spawn(|| {
        // Line 2 (~34 chars) wraps inside a 260 pt column (~204 pt text) while staying on 1 visual
        // row inside a 340 pt column (~284 pt text), so swapping widths flips gutter row counts.
        const DOC: &str = "short\nalpha beta gamma delta epsilon zeta\nthird";
        fn make_lensless(k: &Kit, code: &TextEdit, ck: u64, layout: &CodeLayoutHandle) -> El {
            CodeEditor::new(code).plain().width(None).wrap(true).line_numbers(true)
                .cache_key(ck).layout_handle(layout).build(k)
        }
        struct App { code: TextEdit, ck0: u64, ck1: u64, l0: CodeLayoutHandle, l1: CodeLayoutHandle, builds: Rc<Cell<usize>> }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            s.builds.set(s.builds.get() + 1);
            let k = Kit::neutral(true);
            row().w_full()
                .child(col().key("ex-0").w(260.0).child(make_lensless(&k, &s.code, s.ck0, &s.l0)))
                .child(col().key("ex-1").w(340.0).child(make_lensless(&k, &s.code, s.ck1, &s.l1)))
        }
        let find_under = |rt: &Runtime<App>, anc: &str, key: &str| {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && e.path.split('/').any(|p| p == anc))
        };
        let (l0, l1, builds) = (CodeLayoutHandle::new(), CodeLayoutHandle::new(), Rc::new(Cell::new(0)));
        let mut rt = Runtime::new(
            App { code: TextEdit::new(DOC), ck0: 1, ck1: 2, l0: l0.clone(), l1: l1.clone(), builds: Rc::clone(&builds) },
            view, (700.0, 320.0), Env::new(true, 1.0),
        );
        rt.frame(0.0); rt.frame(1.0 / 60.0); rt.settle_all(); rt.frame(2.0 / 60.0);
        let g0 = find_under(&rt, "ex-0", "gutter-numbers").and_then(|e| e.text).expect("ex-0 gutter");
        let g1 = find_under(&rt, "ex-1", "gutter-numbers").and_then(|e| e.text).expect("ex-1 gutter");
        let w0 = l0.snapshot().unwrap().wrap_width().expect("ex-0 width");
        let w1 = l1.snapshot().unwrap().wrap_width().expect("ex-1 width");
        assert!(g0.contains("2\n\n") && !g1.contains("2\n\n") && w1 > w0 + 60.0, "expected distinct wrapping ({g0:?} vs {g1:?})");

        // Exchange existing cache_keys (1 <-> 2) at unchanged geometry: each column must keep its own width.
        builds.set(0);
        rt.update(|s, tx| { std::mem::swap(&mut s.ck0, &mut s.ck1); tx.instant(); });
        for step in 3..6 { rt.frame(step as f64 / 60.0); }
        assert_eq!(find_under(&rt, "ex-0", "gutter-numbers").and_then(|e| e.text).as_deref(), Some(g0.as_str()));
        assert_eq!(find_under(&rt, "ex-1", "gutter-numbers").and_then(|e| e.text).as_deref(), Some(g1.as_str()));
        assert_eq!(l0.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(w0.to_bits()));
        assert_eq!(l1.snapshot().unwrap().wrap_width().map(f32::to_bits), Some(w1.to_bits()));
        assert_eq!(builds.get(), 1, "exchanging cache_keys at unchanged geometry must settle in 1 commit");
    }).join().unwrap();
}
