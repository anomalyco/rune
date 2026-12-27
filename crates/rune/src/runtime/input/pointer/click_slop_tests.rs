use std::time::Duration;

use crate::el::{Drag, El, Phase, ScrollSpec, col, el, row, text};
use super::super::press_run::within_drag_slop_of;
use super::super::touch_machine::TOUCH_SLOP;
use super::CLICK_SLOP;
use crate::runtime::{Env, Runtime};
use crate::{Cx, PointerButton, TouchPhase, Tx, memo};

#[test]
fn el_and_tx_sizes_and_slop_sanitization() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>(),
    );

    assert_eq!(el().handlers.click_slop, None);
    assert_eq!(el().click_slop(10.0).handlers.click_slop, Some(10.0));
    assert_eq!(el().click_slop(1.25).handlers.click_slop, Some(1.25));

    // Negative, -0.0, 0.0, NaN, +inf, and -inf all clamp to canonical +0.0.
    for raw in [0.0_f32, -0.0, -0.5, -100.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let got = el().click_slop(raw).handlers.click_slop;
        assert_eq!(
            got.map(f32::to_bits),
            Some(0.0_f32.to_bits()),
            "raw={raw:?} must sanitize to canonical +0.0, got {got:?}",
        );
    }
}

#[test]
fn within_drag_slop_of_covers_default_custom_zero_nan_and_touch() {
    let origin = (50.0, 50.0);

    // Default mouse slop matches CLICK_SLOP per axis (inclusive).
    assert!(within_drag_slop_of(origin, (50.0 + CLICK_SLOP, 50.0 - CLICK_SLOP), false, None));
    assert!(!within_drag_slop_of(origin, (50.0 + CLICK_SLOP + 0.1, 50.0), false, None));

    // Custom larger mouse slop (10 pt per axis).
    assert!(within_drag_slop_of(origin, (60.0, 60.0), false, Some(10.0)));
    assert!(!within_drag_slop_of(origin, (60.1, 50.0), false, Some(10.0)));
    assert!(!within_drag_slop_of(origin, (50.0, 39.9), false, Some(10.0)));

    // Custom smaller mouse slop (1.5 pt) and zero slop.
    assert!(within_drag_slop_of(origin, (51.5, 48.5), false, Some(1.5)));
    assert!(!within_drag_slop_of(origin, (52.0, 50.0), false, Some(1.5)));
    assert!(within_drag_slop_of(origin, origin, false, Some(0.0)));
    assert!(!within_drag_slop_of(origin, (50.05, 50.0), false, Some(0.0)));

    // Non-finite pointer coordinates are never within slop.
    assert!(!within_drag_slop_of(origin, (f32::NAN, 50.0), false, Some(10.0)));
    assert!(!within_drag_slop_of(origin, (f32::INFINITY, 50.0), false, Some(10.0)));

    // Touch ignores click_slop override and stays on Euclidean TOUCH_SLOP (8 pt).
    assert!(within_drag_slop_of(origin, (50.0 + TOUCH_SLOP, 50.0), true, Some(0.0)));
    assert!(!within_drag_slop_of(origin, (56.0, 56.0), true, Some(25.0)));
}

#[test]
fn selectable_text_within_and_past_click_slop_vs_default() {
    #[derive(Default)]
    struct Reader {
        custom_presses: u32,
        default_presses: u32,
    }
    fn view(_: &Reader, _: &mut Cx<Reader>) -> El {
        col().size(320.0, 120.0)
            .child(
                el().key("custom")
                    .size(300.0, 40.0)
                    .on_press(|s: &mut Reader| s.custom_presses += 1)
                    .click_slop(10.0)
                    .child(text("alpha beta gamma delta").key("t-custom").size(300.0, 40.0).selectable(true)),
            )
            .child(
                el().key("default")
                    .size(300.0, 40.0)
                    .on_press(|s: &mut Reader| s.default_presses += 1)
                    .child(text("alpha beta gamma delta").key("t-default").size(300.0, 40.0).selectable(true)),
            )
    }

    let mut rt = Runtime::new(Reader::default(), view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Default element keeps 4 pt slop: +4 pt clicks, +40 pt drags & selects and suppresses press.
    rt.pointer_down(4.0, 52.0);
    rt.pointer_move(4.0 + CLICK_SLOP, 52.0);
    rt.pointer_up(4.0 + CLICK_SLOP, 52.0);
    rt.frame(0.6);
    assert_eq!(rt.state.default_presses, 1, "4 pt slip on default element still clicks");

    rt.pointer_down(4.0, 52.0);
    rt.pointer_move(4.0 + 40.0, 52.0);
    let default_drag_sel = rt.selected_text();
    rt.pointer_up(4.0 + 40.0, 52.0);
    rt.frame(0.6);
    assert!(default_drag_sel.as_deref().is_some_and(|s| !s.is_empty()), "default drag selects text");
    assert_eq!(rt.state.default_presses, 1, "default drag suppresses on_press");

    // 2. Pressing custom element clears the prior non-empty selection, slips 6 pt -> clicks & selects nothing.
    rt.pointer_down(4.0, 12.0);
    assert_eq!(rt.selected_text(), None, "prior selection clears on press down");
    assert!(!rt.core().edit.selectable.phase.dragging(), "stays Armed, not Dragging, within slop");
    assert!(!rt.observe_pointer(10.0, 12.0), "sub-slop move selects nothing and needs no repaint");
    assert_eq!(rt.selected_text(), None);
    rt.pointer_up(10.0, 12.0);
    rt.frame(0.6);
    assert_eq!(rt.state.custom_presses, 1, "6 pt slip within click_slop(10) still clicks");
    assert_eq!(rt.selected_text(), None);

    // 3. Exact diagonal (10, 10) per-axis boundary still clicks and selects nothing.
    rt.pointer_down(4.0, 12.0);
    rt.pointer_move(14.0, 22.0);
    assert_eq!(rt.selected_text(), None);
    rt.pointer_up(14.0, 22.0);
    rt.frame(0.6);
    assert_eq!(rt.state.custom_presses, 2, "exact (10, 10) slip clicks");
    assert_eq!(rt.selected_text(), None);

    // 4. Slip +9 pt then return to origin still clicks and selects nothing.
    rt.pointer_down(4.0, 12.0);
    rt.pointer_move(13.0, 12.0);
    rt.pointer_move(4.0, 12.0);
    rt.pointer_up(4.0, 12.0);
    rt.frame(0.6);
    assert_eq!(rt.state.custom_presses, 3);
    assert_eq!(rt.selected_text(), None);

    // 5. Drag past slop: at +8 pt selection is still empty; at +40 pt selects from the original down
    //    point (matching the default element's identical drag) and suppresses on_press.
    rt.pointer_down(4.0, 12.0);
    rt.pointer_move(12.0, 12.0);
    assert_eq!(rt.selected_text(), None, "8 pt stays unarmed and empty");
    assert!(rt.observe_pointer(44.0, 12.0), "crossing slop updates selection and wakes host");
    assert_eq!(
        rt.selected_text(),
        default_drag_sel,
        "drag past click_slop must select from the original down point",
    );
    rt.pointer_up(44.0, 12.0);
    rt.frame(0.6);
    assert_eq!(rt.state.custom_presses, 3, "selection drag past click_slop suppresses on_press");
}

#[test]
fn selection_group_across_clickable_words_respects_click_slop() {
    #[derive(Default)]
    struct Words {
        picked: Vec<&'static str>,
    }
    fn view(_: &Words, _: &mut Cx<Words>) -> El {
        row().key("line").size(300.0, 40.0).selection_group(true)
            .child(
                el().key("w1").size(80.0, 40.0)
                    .on_press(|s: &mut Words| s.picked.push("hello"))
                    .click_slop(10.0)
                    .child(text("hello ").size(80.0, 40.0).selectable(true)),
            )
            .child(
                el().key("w2").size(80.0, 40.0)
                    .on_press(|s: &mut Words| s.picked.push("world"))
                    .click_slop(10.0)
                    .child(text("world").size(80.0, 40.0).selectable(true)),
            )
    }

    let mut rt = Runtime::new(Words::default(), view, (300.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Slip 7 pt inside first word -> picks "hello", no selection.
    rt.pointer_down(6.0, 14.0);
    rt.pointer_move(13.0, 14.0);
    assert_eq!(rt.selected_text(), None);
    rt.pointer_up(13.0, 14.0);
    rt.frame(0.6);
    assert_eq!(rt.state.picked, vec!["hello"]);
    assert_eq!(rt.selected_text(), None);

    // Drag across both words -> spans selection from first word into second, fires neither press.
    // Press before the midpoint of 'h' so the press-point anchor starts at byte 0 of "hello ".
    rt.pointer_down(1.0, 14.0);
    rt.pointer_move(9.0, 14.0);
    assert_eq!(rt.selected_text(), None);
    rt.pointer_move(130.0, 14.0);
    rt.pointer_up(130.0, 14.0);
    rt.frame(0.6);
    assert_eq!(rt.state.picked, vec!["hello"]);
    let sel = rt.selected_text().unwrap_or_default();
    assert!(sel.contains("hello") && sel.contains("w"), "expected cross-word selection, got {sel:?}");
}

#[test]
fn on_drag_on_double_press_secondary_drag_and_clamped_slop() {
    #[derive(Default)]
    struct DragState {
        wide_press: u32,
        wide_double: u32,
        wide_secondary: u32,
        tight_press: u32,
        clamped_press: u32,
        drag_phases: Vec<Phase>,
    }
    fn view(_: &DragState, _: &mut Cx<DragState>) -> El {
        col().size(240.0, 200.0)
            .child(
                el().key("wide").size(200.0, 50.0)
                    .click_slop(12.0)
                    .pointer_buttons([PointerButton::Primary, PointerButton::Secondary])
                    .on_press(|s: &mut DragState| s.wide_press += 1)
                    .on_double_press(|s: &mut DragState| s.wide_double += 1)
                    .on_secondary_press(|s: &mut DragState, _, _| s.wide_secondary += 1)
                    .on_drag(|s: &mut DragState, d: &mut Drag, _| s.drag_phases.push(d.phase)),
            )
            .child(
                el().key("tight").size(200.0, 50.0)
                    .click_slop(1.5)
                    .on_press(|s: &mut DragState| s.tight_press += 1)
                    .on_drag(|_: &mut DragState, _: &mut Drag, _| {}),
            )
            .child(
                el().key("clamped").size(200.0, 50.0)
                    .click_slop(f32::INFINITY)
                    .on_press(|s: &mut DragState| s.clamped_press += 1)
                    .on_drag(|_: &mut DragState, _: &mut Drag, _| {}),
            )
    }

    let mut rt = Runtime::new(DragState::default(), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Wide (12 pt): 8 pt wobble still clicks AND keeps double-click pairing eligible when second
    // press lands within default CLICK_SLOP (4 pt) of first down point.
    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(48.0, 20.0);
    rt.pointer_up(48.0, 20.0);
    rt.frame(0.05);
    assert_eq!((rt.state.wide_press, rt.state.wide_double), (1, 0));
    assert_eq!(rt.state.drag_phases, vec![Phase::Down, Phase::Move, Phase::Up]);

    rt.pointer_down(42.0, 20.0);
    rt.pointer_move(50.0, 20.0);
    rt.pointer_up(50.0, 20.0);
    rt.frame(0.05);
    assert_eq!((rt.state.wide_press, rt.state.wide_double), (2, 1));

    // Multi-click pairing still uses default CLICK_SLOP (4 pt): 6 pt apart does NOT double-press.
    rt.frame(0.6);
    rt.pointer_down(40.0, 20.0);
    rt.pointer_up(40.0, 20.0);
    rt.frame(0.05);
    rt.pointer_down(46.0, 20.0);
    rt.pointer_up(46.0, 20.0);
    rt.frame(0.05);
    assert_eq!((rt.state.wide_press, rt.state.wide_double), (4, 1));

    // Wide (12 pt): 13 pt drag returning to origin latches moved and suppresses on_press.
    rt.frame(0.6);
    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(53.0, 20.0);
    rt.pointer_move(40.0, 20.0);
    rt.pointer_up(40.0, 20.0);
    rt.frame(0.05);
    assert_eq!(rt.state.wide_press, 4, "drag past 12 pt returning to origin must suppress press");

    // Secondary drag honors click_slop(12.0): 8 pt opens menu, 13 pt suppresses it.
    rt.secondary_down(40.0, 20.0);
    rt.pointer_move(48.0, 20.0);
    rt.secondary_up(48.0, 20.0);
    rt.frame(0.05);
    assert_eq!(rt.state.wide_secondary, 1, "8 pt secondary wobble within 12 pt opens menu");

    rt.secondary_down(40.0, 20.0);
    rt.pointer_move(53.0, 20.0);
    rt.secondary_up(53.0, 20.0);
    rt.frame(0.05);
    assert_eq!(rt.state.wide_secondary, 1, "13 pt secondary drag suppresses menu");

    // Tight (1.5 pt): 1.5 pt clicks; 2.0 pt (< default 4 pt) suppresses on_press.
    rt.pointer_down(40.0, 75.0);
    rt.pointer_move(41.5, 75.0);
    rt.pointer_up(41.5, 75.0);
    rt.frame(0.05);
    assert_eq!(rt.state.tight_press, 1);

    rt.pointer_down(40.0, 75.0);
    rt.pointer_move(42.0, 75.0);
    rt.pointer_up(42.0, 75.0);
    rt.frame(0.05);
    assert_eq!(rt.state.tight_press, 1, "2 pt move exceeds click_slop(1.5)");

    // Non-finite +inf clamped to 0.0: stationary clicks, 0.5 pt move suppresses on_press.
    rt.pointer_down(40.0, 125.0);
    rt.pointer_up(40.0, 125.0);
    rt.frame(0.05);
    assert_eq!(rt.state.clamped_press, 1);

    rt.pointer_down(40.0, 125.0);
    rt.pointer_move(40.5, 125.0);
    rt.pointer_up(40.5, 125.0);
    rt.frame(0.05);
    assert_eq!(rt.state.clamped_press, 1, "clamped +inf -> 0.0 must suppress click on 0.5 pt move");
}

#[test]
fn mouse_long_press_honors_click_slop() {
    #[derive(Default)]
    struct Hold {
        wide_holds: u32,
        tight_holds: u32,
    }
    fn view(_: &Hold, _: &mut Cx<Hold>) -> El {
        col().size(200.0, 120.0)
            .child(
                el().key("wide").size(200.0, 50.0)
                    .click_slop(10.0)
                    .on_long_press(|s: &mut Hold, _, _| s.wide_holds += 1),
            )
            .child(
                el().key("tight").size(200.0, 50.0)
                    .click_slop(1.5)
                    .on_long_press(|s: &mut Hold, _, _| s.tight_holds += 1),
            )
    }

    let mut rt = Runtime::new(Hold::default(), view, (200.0, 120.0), Env::default());
    rt.frame(0.0);

    // 8 pt drift stays armed on click_slop(10.0) and fires at 0.5 s.
    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(48.0, 20.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    assert_eq!(rt.state.wide_holds, 1);
    rt.pointer_up(48.0, 20.0);
    rt.frame(0.1);

    // 11 pt drift cancels permanently even when returning to origin.
    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(51.0, 20.0);
    rt.pointer_move(40.0, 20.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.6);
    assert_eq!(rt.state.wide_holds, 1);
    rt.pointer_up(40.0, 20.0);
    rt.frame(0.1);

    // 2 pt drift (< default 4 pt) cancels on click_slop(1.5).
    rt.pointer_down(40.0, 75.0);
    rt.pointer_move(42.0, 75.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.6);
    assert_eq!(rt.state.tight_holds, 0);
    rt.pointer_up(42.0, 75.0);
}

#[test]
fn touch_slop_and_scroll_pan_stay_unchanged_and_sub_slop_does_not_edge_scroll() {
    #[derive(Default)]
    struct ScrollState {
        taps: u32,
    }
    fn view(_: &ScrollState, _: &mut Cx<ScrollState>) -> El {
        col().key("list").size(200.0, 120.0).scroll(ScrollSpec { stick_bottom: false })
            .children((0..12).map(|i| {
                let slop = if i == 0 { 1.0 } else { 30.0 };
                el().key(format!("r{i}")).w_full().h(36.0)
                    .click_slop(slop)
                    .on_press(|s: &mut ScrollState| s.taps += 1)
                    .child(text(format!("row {i} selectable copy")).w_full().h(36.0).selectable(true))
            }))
    }

    let mut rt = Runtime::new(ScrollState::default(), view, (200.0, 120.0), Env::default());
    rt.frame(0.0);
    let list = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // 1. Touch on click_slop(1.0) still keeps 8 pt Euclidean TOUCH_SLOP: 6 pt wobble still taps.
    rt.touch(1, TouchPhase::Started, 50.0, 18.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 56.0, 18.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 56.0, 18.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1, "touch must keep 8 pt TOUCH_SLOP even on click_slop(1.0)");

    // 2. Touch vertical swipe on click_slop(30.0) pans immediately past 8 pt without waiting for 30 pt.
    rt.touch(2, TouchPhase::Started, 50.0, 80.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 50.0, 60.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 50.0, 60.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert!(rt.scroll.scrolls[&list].offset > 0.0, "touch scroll must pan past 8 pt regardless of click_slop(30.0)");
    assert_eq!(rt.state.taps, 1, "scroll pan must not fire tap");

    // 3. Mouse press on click_slop(30.0) near the bottom edge moving 6 pt stays Armed and never
    //    starts selection auto-scroll.
    let offset_before = rt.scroll.scrolls[&list].offset;
    rt.pointer_down(20.0, 112.0);
    rt.pointer_move(26.0, 112.0);
    assert!(!rt.core().edit.selectable.edge.running(), "sub-slop press must not arm selection edge-scroll");
    rt.frame(0.3);
    assert_eq!(rt.scroll.scrolls[&list].offset, offset_before);
    rt.pointer_up(26.0, 112.0);
    rt.frame(0.1);
    assert_eq!(rt.state.taps, 2);
}

#[test]
fn memo_reuse_updates_when_only_click_slop_changes() {
    #[derive(Default)]
    struct MemoState {
        slop: f32,
        presses: u32,
    }
    fn view(s: &MemoState, _: &mut Cx<MemoState>) -> El {
        let slop = s.slop;
        memo("m", slop.to_bits(), move || {
            el().key("box").size(120.0, 60.0)
                .click_slop(slop)
                .on_press(|s: &mut MemoState| s.presses += 1)
                .on_drag(|_: &mut MemoState, _: &mut Drag, _| {})
        })
    }

    let mut rt = Runtime::new(MemoState { slop: 2.0, presses: 0 }, view, (120.0, 60.0), Env::default());
    rt.frame(0.0);

    // At slop = 2.0, a 6 pt move suppresses press.
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(26.0, 20.0);
    rt.pointer_up(26.0, 20.0);
    rt.frame(0.05);
    assert_eq!(rt.state.presses, 0);

    // Update slop to 12.0 via state change; same 6 pt move must now press.
    rt.update(|s, _| s.slop = 12.0);
    rt.frame(0.05);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(26.0, 20.0);
    rt.pointer_up(26.0, 20.0);
    rt.frame(0.05);
    assert_eq!(rt.state.presses, 1, "updated click_slop must not be dropped by memo/keep-epoch reuse");
}

#[test]
fn hit_slop_expands_pointer_target_clips_to_ancestor_and_later_sibling_wins() {
    assert!(el().hit_slop(0.0).handlers.get().is_none(), "zero hit_slop must not allocate");
    assert!(el().hit_slop(-4.0).handlers.get().is_none(), "negative hit_slop must not allocate");
    assert!(el().hit_slop(f32::NAN).handlers.get().is_none(), "NaN hit_slop must not allocate");
    assert!(el().hit_slop(f32::INFINITY).handlers.get().is_none(), "Inf hit_slop must not allocate");
    assert_eq!(el().hit_slop_edges(1.0, 2.0, 3.0, 4.0).handlers.hit_slop, [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(el().hit_slop_xy(5.0, 6.0).handlers.hit_slop, [6.0, 5.0, 6.0, 5.0]);
    assert_eq!(el().hit_slop(4.0).hit_slop(0.0).handlers.hit_slop, [0.0; 4]);

    #[derive(Default)]
    struct St {
        hits: Vec<&'static str>,
    }
    fn view(_: &St, _: &mut Cx<St>) -> El {
        el().size(120.0, 120.0).child(
            el().absolute(10.0, 10.0).size(80.0, 80.0).clip_soft(0.0)
                // Drawn at (12..28, 20..36) in window coords; +6 pt slop -> (6..34, 14..42),
                // clipped on the left by parent clip at x = 10.
                .child(
                    el().key("a")
                        .absolute(2.0, 10.0)
                        .size(16.0, 16.0)
                        .hit_slop(6.0)
                        .on_press(|s: &mut St| s.hits.push("a")),
                )
                // Drawn at (32..48, 20..36); +6 pt slop -> (26..54, 14..42), overlapping "a" at x = 30.
                .child(
                    el().key("b")
                        .absolute(22.0, 10.0)
                        .size(16.0, 16.0)
                        .hit_slop(6.0)
                        .on_press(|s: &mut St| s.hits.push("b")),
                ),
        )
    }

    let mut rt = Runtime::new(St::default(), view, (120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Drawn/layout rect of "a" is unchanged (16x16).
    let els = rt.elements();
    let a = els.iter().find(|e| e.key.as_deref() == Some("a")).expect("element a");
    assert_eq!((a.rect[2], a.rect[3]), (16.0, 16.0));

    // Outside ancestor clip (x = 8 < 10): does not hit "a".
    rt.pointer_down(8.0, 28.0);
    rt.pointer_up(8.0, 28.0);
    rt.frame(0.016);
    assert!(rt.state.hits.is_empty());

    // Inside "a"'s top slop (y = 16, above drawn y = 20): hits "a".
    rt.pointer_down(20.0, 16.0);
    rt.pointer_up(20.0, 16.0);
    rt.frame(0.016);
    assert_eq!(rt.state.hits, ["a"]);

    // Inside overlapping slop of "a" and "b" (x = 30): later sibling "b" wins.
    rt.pointer_down(30.0, 28.0);
    rt.pointer_up(30.0, 28.0);
    rt.frame(0.016);
    assert_eq!(rt.state.hits, ["a", "b"]);
}
