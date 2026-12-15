use std::cell::{Cell, RefCell};

use super::*;
use crate::{
    Cx, Drag, El, Env, Phase, Runtime, ScrollSpec, TextEdit, TextStyle, TouchSelectionHandle,
    TouchSelectionKind, TouchSelectionSnapshot, Tx, col, el, memo, text, text_input,
};

fn handle_overlay(key: &'static str, handle: TouchSelectionHandle, anchor: TouchHandleAnchor) -> El {
    let mid_y = (anchor.top + anchor.bottom) * 0.5;
    let h = (anchor.bottom - anchor.top).max(16.0);
    el().key(key)
        .absolute(anchor.x - 8.0, mid_y - h * 0.5)
        .size(16.0, h)
        .preserve_focus_on_press(true)
        .keeps_text_selection()
        .on_drag_any(move |d: &mut Drag, tx: &mut Tx| {
            let [x, y] = d.window_point();
            match d.phase {
                Phase::Down => tx.touch_handle_grab(handle, x, y),
                Phase::Move => tx.touch_handle_drag(x, y),
                Phase::Up => tx.touch_handle_release(),
            }
        })
}

#[test]
fn in_tree_field_caret_and_range_handles_drive_drag_with_pointer_events() {
    struct State {
        edit: TextEdit,
        seen: RefCell<Option<TouchSelectionSnapshot>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let snap = cx.touch_selection_snapshot();
        *s.seen.borrow_mut() = snap;
        let mut root = col().size(340.0, 120.0).child(
            col().padding(20.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("ed")
                    .on_edit(|s: &mut State| &mut s.edit)
                    .size(280.0, 32.0),
            ),
        );
        if let Some(snap) = snap {
            match snap.kind {
                TouchSelectionKind::FieldCaret if snap.start.visible => {
                    root = root.child(handle_overlay("h-caret", TouchSelectionHandle::Caret, snap.start));
                }
                TouchSelectionKind::FieldRange => {
                    if snap.start.visible {
                        root = root.child(handle_overlay("h-start", TouchSelectionHandle::Start, snap.start));
                    }
                    if let Some(end) = snap.end.filter(|a| a.visible) {
                        root = root.child(handle_overlay("h-end", TouchSelectionHandle::End, end));
                    }
                }
                _ => {}
            }
        }
        root
    }

    let mut edit = TextEdit::new("alpha beta gamma");
    edit.focused = true;
    edit.set_caret(0);
    let mut rt = Runtime::new(
        State { edit, seen: RefCell::new(None) },
        view,
        (340.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Collapsed caret handle: drag via real pointer events moves caret & bumps revision on release.
    let caret_snap = rt.state.seen.borrow().expect("settled FieldCaret snapshot");
    assert_eq!(caret_snap.kind, TouchSelectionKind::FieldCaret);
    assert!(caret_snap.end.is_none());
    assert!(caret_snap.editable && !caret_snap.can_copy && caret_snap.can_select_all);
    assert!(caret_snap.start.visible);
    let rev0 = caret_snap.revision;
    let mid_y = (caret_snap.start.top + caret_snap.start.bottom) * 0.5;
    let (cx0, cy0) = rt.find("h-caret").expect("in-tree caret handle mounted");

    rt.pointer_down(cx0, cy0);
    rt.frame(0.0);
    assert!(rt.state.edit.focused, "preserve_focus_on_press must keep field focused on handle down");
    rt.pointer_move(260.0, mid_y);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus, "caret handle drag keeps selection collapsed");
    assert!(rt.state.edit.focus > 8, "caret handle drag must move caret rightward, got {}", rt.state.edit.focus);
    rt.pointer_up(260.0, mid_y);
    rt.frame(0.0);
    let after_caret = rt.state.seen.borrow().expect("snapshot after caret release");
    assert!(after_caret.revision > rev0, "releasing caret handle must bump revision and update view");

    // 2. Range selection handles: drag End rightward, then drag Start rightward without inverting.
    rt.update(|s, _| s.edit.set_selection(6, 10)); // "beta"
    rt.frame(0.0);
    let range_snap = rt.state.seen.borrow().expect("FieldRange snapshot");
    assert_eq!(range_snap.kind, TouchSelectionKind::FieldRange);
    let end_anchor = range_snap.end.expect("FieldRange has end anchor");
    assert!(range_snap.start.visible && end_anchor.visible && end_anchor.x > range_snap.start.x);
    let range_mid_y = (end_anchor.top + end_anchor.bottom) * 0.5;

    let (ex, ey) = rt.find("h-end").expect("in-tree end handle mounted");
    rt.pointer_down(ex, ey);
    rt.frame(0.0);
    rt.pointer_move(280.0, range_mid_y);
    rt.frame(0.0);
    rt.pointer_up(280.0, range_mid_y);
    rt.frame(0.0);
    assert!(rt.state.edit.focused);
    assert_eq!(rt.state.edit.range(), (6, 16), "End handle drag must extend through 'gamma'");

    let (sx, sy) = rt.find("h-start").expect("in-tree start handle mounted");
    rt.pointer_down(sx, sy);
    rt.frame(0.0);
    // Drag Start past End (byte 16): must stop short at byte 15 rather than inverting or collapsing.
    rt.pointer_move(295.0, range_mid_y);
    rt.frame(0.0);
    rt.pointer_up(295.0, range_mid_y);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.range(), (15, 16), "Start handle must stop short of End");
}

#[test]
fn in_tree_selectable_handles_extend_across_group_and_preserve_selection() {
    #[derive(Default)]
    struct State {
        seen: RefCell<Option<TouchSelectionSnapshot>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let snap = cx.touch_selection_snapshot();
        *s.seen.borrow_mut() = snap;
        let mut root = col().size(340.0, 160.0).child(
            col().padding(20.0).child(
                col().key("grp").selection_group(true).size(280.0, 120.0)
                    .child(text("first line here").font(TextStyle::new(14.0, 400.0)).key("l1").selectable(true))
                    .child(text("second line here").font(TextStyle::new(14.0, 400.0)).key("l2").selectable(true)),
            ),
        );
        if let Some(snap) = snap
            && snap.kind == TouchSelectionKind::SelectableRange
        {
            if snap.start.visible {
                root = root.child(handle_overlay("s-start", TouchSelectionHandle::Start, snap.start));
            }
            if let Some(end) = snap.end.filter(|a| a.visible) {
                root = root.child(handle_overlay("s-end", TouchSelectionHandle::End, end));
            }
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (340.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.seen.borrow().is_none());

    // `Tx::select_text` applies post-commit; the next frame's reactive read check re-runs the view.
    rt.update(|_, tx| tx.select_text("l1", 0..5));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("first"));
    let snap = rt.state.seen.borrow().expect("SelectableRange snapshot");
    assert_eq!(snap.kind, TouchSelectionKind::SelectableRange);
    assert!(!snap.editable && snap.can_copy && !snap.can_select_all);

    let (ex, ey) = rt.find("s-end").expect("selectable end handle mounted");
    let l2_rect = rt.presented("l2").unwrap().0;
    rt.pointer_down(ex, ey);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("first"), "keeps_text_selection must preserve selection on handle down");
    rt.pointer_move(l2_rect[0] + 200.0, l2_rect[1] + l2_rect[3] * 0.5);
    rt.frame(0.0);
    rt.pointer_up(l2_rect[0] + 200.0, l2_rect[1] + l2_rect[3] * 0.5);
    rt.frame(0.0);

    let extended = rt.selected_text().expect("extended group selection");
    assert!(
        extended.contains("first line here") && extended.contains("second"),
        "expected cross-line selection, got {extended:?}"
    );
}

#[test]
fn non_unit_zoom_keeps_view_point_parity_without_zoom_squared_drift() {
    struct State {
        edit: TextEdit,
        seen: RefCell<Option<TouchSelectionSnapshot>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(1.5);
        let snap = cx.touch_selection_snapshot();
        *s.seen.borrow_mut() = snap;
        let mut root = col().size(280.0, 120.0).child(
            col().padding(20.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("ed")
                    .on_edit(|s: &mut State| &mut s.edit)
                    .size(220.0, 32.0),
            ),
        );
        if let Some(snap) = snap
            && let Some(end) = snap.end.filter(|a| a.visible)
        {
            root = root.child(handle_overlay("z-end", TouchSelectionHandle::End, end));
        }
        root
    }

    let mut edit = TextEdit::new("zoom parity check");
    edit.focused = true;
    edit.set_selection(0, 4); // "zoom"
    let mut rt = Runtime::new(
        State { edit, seen: RefCell::new(None) },
        view,
        (420.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let view_snap = rt.state.seen.borrow().expect("view-point snapshot under zoom=1.5");
    let win_snap = rt.touch_selection_snapshot().expect("window-point snapshot under zoom=1.5");
    assert!(view_snap.start.x >= 18.0 && view_snap.start.top >= 18.0, "non-zero origin tests scaling");
    let eps = 0.2;
    assert!((win_snap.start.x - view_snap.start.x * 1.5).abs() < eps);
    assert!((win_snap.start.top - view_snap.start.top * 1.5).abs() < eps);
    assert!((win_snap.start.bottom - view_snap.start.bottom * 1.5).abs() < eps);
    let (ve, we) = (view_snap.end.unwrap(), win_snap.end.unwrap());
    assert!((we.x - ve.x * 1.5).abs() < eps, "win={} vs view*1.5={}", we.x, ve.x * 1.5);
    assert!((we.bottom - ve.bottom * 1.5).abs() < eps);
    for k in 0..4 {
        assert!((win_snap.content_rect[k] - view_snap.content_rect[k] * 1.5).abs() < eps);
    }

    // Grab the in-tree handle placed directly at view-point coordinates and drag rightward.
    let (ex, ey) = rt.find("z-end").expect("zoomed in-tree end handle");
    assert!((ex - ve.x).abs() < 1.0, "handle center {ex} must sit on view-point end.x {}", ve.x);
    rt.pointer_down(ex, ey);
    rt.frame(0.0);
    rt.pointer_move(230.0, (ve.top + ve.bottom) * 0.5);
    rt.frame(0.0);
    rt.pointer_up(230.0, (ve.top + ve.bottom) * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.range(), (0, "zoom parity check".len()));
}

#[test]
fn memo_invalidates_and_scroll_clip_flips_visibility_on_same_frame() {
    struct State {
        edit: TextEdit,
        unrelated: u32,
        memo_builds: Cell<usize>,
        seen: RefCell<Option<TouchSelectionSnapshot>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let handles = memo("touch-handles", 0u8, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            let snap = cx.touch_selection_snapshot();
            *s.seen.borrow_mut() = snap;
            el().size(1.0, 1.0)
        });
        col().size(280.0, 120.0)
            .child(
                col().key("scroller").size(280.0, 60.0).scroll(ScrollSpec::default())
                    .child(el().size(280.0, 10.0))
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("ed")
                            .on_edit(|s: &mut State| &mut s.edit)
                            .size(240.0, 28.0),
                    )
                    .child(el().size(280.0, 240.0)),
            )
            .child(handles)
    }

    let mut edit = TextEdit::new("scrollable field");
    edit.focused = true;
    edit.set_selection(0, 10);
    let mut rt = Runtime::new(
        State {
            edit,
            unrelated: 0,
            memo_builds: Cell::new(0),
            seen: RefCell::new(None),
        },
        view,
        (280.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let initial = rt.state.seen.borrow().expect("visible snapshot");
    assert!(initial.start.visible && initial.end.unwrap().visible);
    let builds_after_settle = rt.state.memo_builds.get();

    // Unrelated state change keeps the memo cached while snapshot is unchanged.
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(0.0);
    assert_eq!(rt.state.memo_builds.get(), builds_after_settle, "memo must hold when snapshot did not move");

    // Programmatic scroll clips the field out of the scrollport: memo invalidates and visible flips false in the same frame.
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 140.0));
    rt.frame(0.0);
    let clipped = rt.state.seen.borrow().expect("clipped snapshot");
    assert!(!clipped.start.visible && !clipped.end.unwrap().visible, "scrolled-out handles must flip visible=false");
    let builds_after_clip = rt.state.memo_builds.get();
    assert!(builds_after_clip > builds_after_settle, "scroll clip must invalidate memo");

    // Scrolling back into view restores visible=true and rebuilds the memo.
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 0.0));
    rt.frame(0.0);
    let restored = rt.state.seen.borrow().expect("restored snapshot");
    assert!(restored.start.visible && restored.end.unwrap().visible);
    assert!(rt.state.memo_builds.get() > builds_after_clip);
}

#[test]
fn non_finite_coordinates_are_rejected_without_corrupting_active_drag() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(280.0, 80.0).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("ed")
                .on_edit(|e: &mut TextEdit| e)
                .size(260.0, 32.0),
        )
    }

    let mut edit = TextEdit::new("alpha beta");
    edit.focused = true;
    edit.set_selection(0, 5);
    let mut rt = Runtime::new(edit, view, (280.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let snap = rt.touch_selection_snapshot().expect("field snapshot");
    let mid_y = (snap.start.top + snap.start.bottom) * 0.5;

    // Non-finite grab is rejected before touching handle_drag.
    assert!(!rt.core_mut().touch_handle_grab_view(Handle::End, f32::NAN, mid_y));
    assert!(!rt.core_mut().touch_handle_grab_view(Handle::End, f32::INFINITY, mid_y));
    assert!(!rt.core().edit.handle_drag.is_active());

    // Start a real grab, then send non-finite grab/drag coords via both core and Tx: active drag stays intact.
    assert!(rt.core_mut().touch_handle_grab_view(Handle::End, snap.end.unwrap().x, mid_y));
    assert!(!rt.core_mut().touch_handle_grab_view(Handle::Start, f32::NEG_INFINITY, mid_y));
    assert!(rt.core().edit.handle_drag.is_active(), "rejected non-finite grab must not clear active HandleDrag");

    rt.update(|_, tx| {
        tx.touch_handle_drag(f32::NAN, mid_y);
        tx.touch_handle_drag(100.0, f32::INFINITY);
    });
    rt.frame(0.0);
    assert!(rt.core().edit.handle_drag.is_active());
    assert_eq!(rt.state.range(), (0, 5));

    // A subsequent valid drag still succeeds on the intact HandleDrag.
    rt.update(|_, tx| {
        tx.touch_handle_drag(240.0, mid_y);
        tx.touch_handle_release();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (0, 10));
    assert!(!rt.core().edit.handle_drag.is_active());
}

#[test]
fn touch_selection_moved_checks_tolerance_and_exact_metadata() {
    let base = TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldRange,
        start: TouchHandleAnchor { x: 10.0, top: 4.0, bottom: 20.0, visible: true },
        end: Some(TouchHandleAnchor { x: 42.0, top: 4.0, bottom: 20.0, visible: true }),
        content_rect: [10.0, 4.0, 42.0, 20.0],
        editable: true,
        can_copy: true,
        can_select_all: true,
        revision: 3,
    };

    assert!(!touch_selection_moved(None, None));
    assert!(touch_selection_moved(None, Some(&base)));
    assert!(touch_selection_moved(Some(&base), None));

    let mut sub_eps = base;
    sub_eps.start.x += 5e-4;
    sub_eps.content_rect[2] -= 5e-4;
    assert!(!touch_selection_moved(Some(&base), Some(&sub_eps)));

    let mut past_eps = base;
    past_eps.start.x += 2e-3;
    assert!(touch_selection_moved(Some(&base), Some(&past_eps)));

    let mut flipped_vis = base;
    flipped_vis.end.as_mut().unwrap().visible = false;
    assert!(touch_selection_moved(Some(&base), Some(&flipped_vis)));

    let mut rev_bumped = base;
    rev_bumped.revision = 4;
    assert!(touch_selection_moved(Some(&base), Some(&rev_bumped)));

    let mut no_end = base;
    no_end.end = None;
    assert!(touch_selection_moved(Some(&base), Some(&no_end)));
}

#[test]
fn offscreen_anchor_with_mounted_focus_at_zero_keeps_canonical_handle_order() {
    use crate::GrowthSpec;

    const ROWS: usize = 40;
    const ROW_H: f32 = 40.0;

    #[derive(Default)]
    struct State {
        tick: u32,
        seen: RefCell<Option<TouchSelectionSnapshot>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let _ = s.tick;
        *s.seen.borrow_mut() = cx.touch_selection_snapshot();
        col().key("root").size(300.0, 120.0).child(
            col().key("scroll").w_full().h(120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("list").w_full().growth(GrowthSpec::default()).selection_group(true).virtual_rows(
                    ROWS,
                    ROW_H,
                    |_: &State, i| format!("r{i}").into(),
                    |_: &State, i| {
                        text(format!("row {i:02}"))
                            .font(TextStyle::new(14.0, 400.0))
                            .w_full()
                            .h(ROW_H)
                            .selectable(true)
                    },
                ),
            ),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Forward selection: anchor in row 0 (scrolled offscreen above), focus mounted at byte 0.
    rt.pointer_down(2.0, 20.0);
    rt.pointer_move(296.0, 100.0);
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 10_000.0));
    rt.frame(0.0);
    rt.pointer_move(0.5, 20.0);
    rt.pointer_up(0.5, 20.0);
    rt.frame(0.0);

    let (focus_path, focus_byte) = {
        let sel = rt.core().edit.selectable.phase.selection().expect("virtual selection active");
        let far = sel.far.as_ref().expect("cross-row virtual selection");
        (far.path.clone(), sel.focus)
    };
    assert_eq!(focus_byte, 0, "mounted focus must sit at byte 0 so it contributes no nonempty range");
    let ranges = rt.core().selection_by_path();
    assert!(
        !ranges.iter().any(|(p, _, _)| p == &focus_path),
        "byte-0 focus row must be absent from nonempty SelectedRanges"
    );

    // Force a full commit so Pass-1/Pass-2 settle runs `touch_selection_snapshot_in(nodes, Some(ranges))`.
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);

    let host_snap = rt.touch_selection_snapshot().expect("host snapshot");
    let view_snap = rt.state.seen.borrow().expect("view snapshot");
    let settle_snap = rt
        .core()
        .touch_selection_snapshot_in(&rt.core().tree.nodes, Some(&ranges))
        .expect("settle snapshot");

    for (label, snap) in [("host", host_snap), ("view", view_snap), ("settle", settle_snap)] {
        assert_eq!(snap.kind, TouchSelectionKind::SelectableRange, "{label}");
        assert!(!snap.start.visible, "{label}: offscreen anchor must stay Start (hidden)");
        assert!(snap.end.expect("end anchor").visible, "{label}: mounted byte-0 focus must stay End (visible)");
    }
    assert!((settle_snap.end.unwrap().x - host_snap.end.unwrap().x).abs() < 0.2);
    assert!((settle_snap.end.unwrap().top - host_snap.end.unwrap().top).abs() < 0.2);

    // 2. Reverse selection: anchor offscreen below (row 39), focus mounted near top at byte len.
    rt.pointer_down(296.0, 100.0);
    rt.pointer_move(2.0, 20.0);
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 0.0));
    rt.frame(0.0);
    rt.pointer_move(296.0, 100.0);
    rt.pointer_up(296.0, 100.0);
    rt.frame(0.0);

    let (rev_focus_path, rev_focus_byte, rev_focus_len) = {
        let sel = rt.core().edit.selectable.phase.selection().expect("reverse virtual selection");
        let far = sel.far.as_ref().expect("cross-row reverse selection");
        (far.path.clone(), sel.focus, far.content.len())
    };
    assert_eq!(rev_focus_byte, rev_focus_len, "mounted focus sits at byte len (empty tail range)");
    let rev_ranges = rt.core().selection_by_path();
    assert!(!rev_ranges.iter().any(|(p, _, _)| p == &rev_focus_path));

    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);

    let rev_host = rt.touch_selection_snapshot().expect("reverse host snapshot");
    let rev_view = rt.state.seen.borrow().expect("reverse view snapshot");
    let rev_settle = rt
        .core()
        .touch_selection_snapshot_in(&rt.core().tree.nodes, Some(&rev_ranges))
        .expect("reverse settle snapshot");

    for (label, snap) in [("host", rev_host), ("view", rev_view), ("settle", rev_settle)] {
        assert_eq!(snap.kind, TouchSelectionKind::SelectableRange, "{label}");
        assert!(snap.start.visible, "{label}: mounted byte-len focus must stay Start (visible)");
        assert!(!snap.end.expect("end anchor").visible, "{label}: offscreen bottom anchor must stay End (hidden)");
    }
}
