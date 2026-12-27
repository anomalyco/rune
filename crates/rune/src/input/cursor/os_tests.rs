use super::*;

#[test]
fn a_host_sets_its_cursor_while_active_and_the_arrow_once_when_it_stops() {
    let mut applied = (false, Cursor::Default);
    assert_eq!(next(&mut applied, Cursor::Crosshair, false), None, "never while inactive");
    assert_eq!(next(&mut applied, Cursor::Crosshair, true), Some(Cursor::Crosshair));
    assert_eq!(next(&mut applied, Cursor::Hidden, true), Some(Cursor::Hidden));
    assert_eq!(next(&mut applied, Cursor::Hidden, true), None);
    assert_eq!(next(&mut applied, Cursor::Hidden, false), Some(Cursor::Default), "the arrow once on leaving");
    assert_eq!(next(&mut applied, Cursor::Hidden, false), None, "then another window's cursor stays");
    assert_eq!(next(&mut applied, Cursor::Pointer, false), None);
    assert_eq!(next(&mut applied, Cursor::Default, true), Some(Cursor::Default), "entering claims the cursor");
    assert_eq!(next(&mut applied, Cursor::Default, true), None);
}

#[test]
fn only_an_image_holding_the_pointer_is_set_again() {
    static PNG: [u8; 4] = [1, 2, 3, 4];
    let image = Cursor::Image(crate::cursor::CursorImage::png(&PNG, [0.0, 0.0]));
    let mut applied = (false, Cursor::Default);
    next(&mut applied, image, true);
    assert!(holds_image(applied));
    next(&mut applied, image, false);
    assert!(!holds_image(applied), "not once the pointer leaves");
    next(&mut applied, Cursor::Crosshair, true);
    assert!(!holds_image(applied), "nor for a system shape, which the window's cursor rects keep");
}

#[test]
fn every_cursor_variant_maps_to_winit_and_css_names() {
    static PNG: [u8; 4] = [1, 2, 3, 4];
    let image = crate::cursor::CursorImage::png(&PNG, [0.0, 0.0]);
    let all = [
        Cursor::Default, Cursor::Pointer, Cursor::Text, Cursor::Grab, Cursor::Grabbing,
        Cursor::NotAllowed, Cursor::Move, Cursor::AllScroll, Cursor::ResizeColumn, Cursor::ResizeRow,
        Cursor::ResizeEw, Cursor::ResizeNs, Cursor::ResizeNwse, Cursor::ResizeNesw,
        Cursor::ResizeN, Cursor::ResizeE, Cursor::ResizeS, Cursor::ResizeW,
        Cursor::Alias, Cursor::Copy, Cursor::Crosshair, Cursor::Cell,
        Cursor::ZoomIn, Cursor::ZoomOut, Cursor::Help, Cursor::Progress, Cursor::Wait,
        Cursor::Hidden, Cursor::Image(image),
    ];
    // Exhaustive match so adding a Cursor variant fails to compile until tested here.
    let expected = |c: Cursor| -> (CursorIcon, &'static str) {
        match c {
            Cursor::Default => (CursorIcon::Default, "default"),
            Cursor::Pointer => (CursorIcon::Pointer, "pointer"),
            Cursor::Text => (CursorIcon::Text, "text"),
            Cursor::Grab => (CursorIcon::Grab, "grab"),
            Cursor::Grabbing => (CursorIcon::Grabbing, "grabbing"),
            Cursor::NotAllowed => (CursorIcon::NotAllowed, "not-allowed"),
            Cursor::Move => (CursorIcon::Move, "move"),
            Cursor::AllScroll => (CursorIcon::AllScroll, "all-scroll"),
            Cursor::ResizeColumn => (CursorIcon::ColResize, "col-resize"),
            Cursor::ResizeRow => (CursorIcon::RowResize, "row-resize"),
            Cursor::ResizeEw => (CursorIcon::EwResize, "ew-resize"),
            Cursor::ResizeNs => (CursorIcon::NsResize, "ns-resize"),
            Cursor::ResizeNwse => (CursorIcon::NwseResize, "nwse-resize"),
            Cursor::ResizeNesw => (CursorIcon::NeswResize, "nesw-resize"),
            Cursor::ResizeN => (CursorIcon::NResize, "n-resize"),
            Cursor::ResizeE => (CursorIcon::EResize, "e-resize"),
            Cursor::ResizeS => (CursorIcon::SResize, "s-resize"),
            Cursor::ResizeW => (CursorIcon::WResize, "w-resize"),
            Cursor::Alias => (CursorIcon::Alias, "alias"),
            Cursor::Copy => (CursorIcon::Copy, "copy"),
            Cursor::Crosshair => (CursorIcon::Crosshair, "crosshair"),
            Cursor::Cell => (CursorIcon::Cell, "cell"),
            Cursor::ZoomIn => (CursorIcon::ZoomIn, "zoom-in"),
            Cursor::ZoomOut => (CursorIcon::ZoomOut, "zoom-out"),
            Cursor::Help => (CursorIcon::Help, "help"),
            Cursor::Progress => (CursorIcon::Progress, "progress"),
            Cursor::Wait => (CursorIcon::Wait, "wait"),
            Cursor::Hidden => (CursorIcon::Default, "none"),
            Cursor::Image(_) | _ => (CursorIcon::Default, "image"),
        }
    };
    for cursor in all {
        let (expected_icon, expected_css) = expected(cursor);
        let mapped = icon(cursor);
        assert_eq!(mapped, expected_icon, "{cursor:?}");
        assert_eq!(cursor.css_name(), expected_css, "{cursor:?}");
        if !matches!(cursor, Cursor::Hidden | Cursor::Image(_)) {
            assert_eq!(mapped.name(), expected_css, "{cursor:?}");
        }
    }
}

#[test]
fn one_way_resize_alias_and_copy_cursors_resolve_inherit_and_hold() {
    use crate::{Cx, El, Env, Runtime, col, el};

    let cases = [
        ("n", Cursor::ResizeN),
        ("e", Cursor::ResizeE),
        ("s", Cursor::ResizeS),
        ("w", Cursor::ResizeW),
        ("alias", Cursor::Alias),
        ("copy", Cursor::Copy),
    ];
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 260.0)
            .child(el().key("n").size(200.0, 30.0).hit().cursor(Cursor::ResizeN)
                .child(el().key("n-child").size(100.0, 30.0)))
            .child(el().key("e").size(200.0, 30.0).hit().cursor(Cursor::ResizeE))
            .child(el().key("s").size(200.0, 30.0).hit().cursor(Cursor::ResizeS))
            .child(el().key("w").size(200.0, 30.0).cursor(Cursor::ResizeW).on_press(|_: &mut ()| {}))
            .child(el().key("alias").size(200.0, 30.0).hit().cursor(Cursor::Alias))
            .child(el().key("copy").size(200.0, 30.0).hit().cursor(Cursor::Copy))
            .child(el().key("inert-copy").size(200.0, 30.0).hit().inert().cursor(Cursor::Copy))
            .child(el().key("plain").size(200.0, 50.0))
    }
    let mut rt = Runtime::new((), view, (200.0, 260.0), Env::new(false, 1.0));
    rt.frame(0.0);
    for (i, (key, expected)) in cases.iter().enumerate() {
        let y = i as f32 * 30.0 + 15.0;
        rt.pointer_move(50.0, y);
        assert_eq!(rt.cursor(), *expected, "{key}");
    }
    // Child inherits ResizeN.
    rt.pointer_move(20.0, 15.0);
    assert_eq!(rt.cursor(), Cursor::ResizeN);
    // Inert element does not claim Copy.
    rt.pointer_move(100.0, 195.0);
    assert_eq!(rt.cursor(), Cursor::Default);
    // Held press on ResizeW keeps it outside its bounds.
    rt.pointer_move(100.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::ResizeW);
    rt.pointer_down(100.0, 105.0);
    rt.pointer_move(100.0, 235.0);
    assert_eq!(rt.cursor(), Cursor::ResizeW);
    rt.pointer_up(100.0, 235.0);
    assert_eq!(rt.cursor(), Cursor::Default);
}

#[test]
fn wait_and_all_scroll_cursors_resolve_inherit_and_hold() {
    use crate::{Cx, El, Env, Runtime, col, el};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 160.0)
            .child(el().key("wait").size(200.0, 40.0).hit().cursor(Cursor::Wait)
                .child(el().key("wait-child").size(100.0, 40.0)))
            .child(el().key("all-scroll").size(200.0, 40.0).cursor(Cursor::AllScroll).on_press(|_: &mut ()| {}))
            .child(el().key("inert-wait").size(200.0, 40.0).hit().inert().cursor(Cursor::Wait))
            .child(el().key("plain").size(200.0, 40.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 160.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // Wait resolves on self and is inherited by child.
    rt.pointer_move(150.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Wait);
    rt.pointer_move(50.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Wait);

    // AllScroll resolves and holds during an active press outside its bounds.
    rt.pointer_move(100.0, 60.0);
    assert_eq!(rt.cursor(), Cursor::AllScroll);
    rt.pointer_down(100.0, 60.0);
    rt.pointer_move(100.0, 140.0);
    assert_eq!(rt.cursor(), Cursor::AllScroll);
    rt.pointer_up(100.0, 140.0);
    assert_eq!(rt.cursor(), Cursor::Default);

    // Inert wait overlay does not claim Wait.
    rt.pointer_move(100.0, 100.0);
    assert_eq!(rt.cursor(), Cursor::Default);

    // Leaving viewport resets to Default.
    rt.pointer_move(100.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Wait);
    rt.pointer_leave();
    assert_eq!(rt.cursor(), Cursor::Default);
}

#[test]
fn resize_cursors_resolve_inherit_hold_during_drag_and_respect_inert() {
    use crate::{Cx, El, Env, Runtime, col, el};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0)
            .child(el().key("ew").size(200.0, 30.0).hit().cursor(Cursor::ResizeEw)
                .child(el().key("ew-child").size(100.0, 30.0)))
            .child(el().key("ns").size(200.0, 30.0).hit().cursor(Cursor::ResizeNs))
            .child(el().key("nwse").size(200.0, 30.0).cursor(Cursor::ResizeNwse)
                .on_press(|_: &mut ()| {}))
            .child(el().key("nesw").size(200.0, 30.0).hit().cursor(Cursor::ResizeNesw))
            .child(el().key("inert-handle").size(200.0, 30.0).hit().inert().cursor(Cursor::ResizeNwse))
            .child(el().key("plain").size(200.0, 50.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // Inherited by child inside a resize handle.
    rt.pointer_move(50.0, 15.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw, "child inherits parent ResizeEw");
    rt.pointer_move(150.0, 15.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw);

    // Vertical and diagonal handles.
    rt.pointer_move(100.0, 45.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNs);
    rt.pointer_move(100.0, 75.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse);
    rt.pointer_move(100.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNesw);

    // Inert handle does not claim a cursor.
    rt.pointer_move(100.0, 135.0);
    assert_eq!(rt.cursor(), Cursor::Default, "inert resize handle must not set cursor");

    // Plain element without a cursor stays Default.
    rt.pointer_move(100.0, 175.0);
    assert_eq!(rt.cursor(), Cursor::Default);

    // Held press/drag keeps the handle's resize cursor even outside its bounds.
    rt.pointer_move(100.0, 75.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse);
    rt.pointer_down(100.0, 75.0);
    rt.pointer_move(100.0, 175.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNwse, "held press keeps ResizeNwse");
    rt.pointer_up(100.0, 175.0);
    assert_eq!(rt.cursor(), Cursor::Default, "release over plain area returns Default");

    // Leaving the viewport clears back to Default.
    rt.pointer_move(100.0, 105.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNesw);
    rt.pointer_leave();
    assert_eq!(rt.cursor(), Cursor::Default);
}

#[test]
fn macos_cursor_rects_leaves_external_disable_untouched_on_standard_transitions_and_leave() {
    let win = 0x1000usize;
    let mut applied = (false, Cursor::Default);
    let mut rects = MacosCursorRects::default();

    // Pointer enters the window with default cursor; rects stay Idle without querying AppKit.
    let next_enter = next(&mut applied, Cursor::Default, true).expect("entering claims cursor");
    assert_eq!(
        rects.step_window_cursor(win, next_enter, false, || panic!("must not query while Idle on standard cursor")),
        MacosCursorAction::ApplyStandard(Cursor::Default),
    );
    assert_eq!(rects, MacosCursorRects::Idle);

    // App calls `-[NSWindow disableCursorRects]`. Standard cursor transitions and pointer leave
    // must never turn cursor rects back on or set NSCursor directly.
    for (want, active, expected) in [
        (Cursor::Text, true, Cursor::Text),
        (Cursor::Pointer, true, Cursor::Pointer),
        (Cursor::Pointer, false, Cursor::Default),
    ] {
        let next_cursor = next(&mut applied, want, active).expect("transition produces cursor");
        assert_eq!(
            rects.step_window_cursor(win, next_cursor, false, || panic!("must not query while Idle")),
            MacosCursorAction::ApplyStandard(expected),
        );
        assert_eq!(rects, MacosCursorRects::Idle);
    }

    // Re-enter with Default, disable externally, then leave directly (exact #12865 sequence).
    let enter_again = next(&mut applied, Cursor::Default, true).unwrap();
    assert_eq!(
        rects.step_window_cursor(win, enter_again, false, || false),
        MacosCursorAction::ApplyStandard(Cursor::Default),
    );
    let leave_again = next(&mut applied, Cursor::Default, false).unwrap();
    assert_eq!(
        rects.step_window_cursor(win, leave_again, false, || false),
        MacosCursorAction::ApplyStandard(Cursor::Default),
    );
    assert_eq!(rects, MacosCursorRects::Idle);
}

#[test]
fn macos_cursor_rects_disables_and_restores_only_what_rune_turned_off_for_image_cursors() {
    static PNG_A: [u8; 4] = [1, 2, 3, 4];
    static PNG_B: [u8; 4] = [5, 6, 7, 8];
    let img_a = Cursor::Image(crate::cursor::CursorImage::png(&PNG_A, [0.0, 0.0]));
    let img_b = Cursor::Image(crate::cursor::CursorImage::png(&PNG_B, [0.0, 0.0]));
    let win = 0x2000usize;
    let mut rects = MacosCursorRects::Idle;

    // Entering a decoded image cursor when rects are enabled disables them and records ownership.
    assert_eq!(
        rects.step_window_cursor(win, img_a, true, || true),
        MacosCursorAction::SetImage { disable_rects: true },
    );
    assert_eq!(rects, MacosCursorRects::DisabledByRune(win));

    // Periodic reassert and switching to another decoded image keep ownership without toggling.
    assert_eq!(rects.step_reassert(win, || false), MacosImageReassert::Set { disable_rects: false });
    assert_eq!(
        rects.step_window_cursor(win, img_b, true, || false),
        MacosCursorAction::SetImage { disable_rects: false },
    );
    assert_eq!(rects, MacosCursorRects::DisabledByRune(win));

    // Leaving the image cursor restores rects and clears the image cursor.
    assert_eq!(
        rects.step_window_cursor(win, Cursor::Default, false, || false),
        MacosCursorAction::RestoreAndApply { enable_rects: true, cursor: Cursor::Default },
    );
    assert_eq!(rects, MacosCursorRects::Idle);

    // Failed image decode while Rune owns disabled rects restores rects and falls back to arrow.
    assert_eq!(
        rects.step_window_cursor(win, img_a, true, || true),
        MacosCursorAction::SetImage { disable_rects: true },
    );
    assert_eq!(
        rects.step_window_cursor(win, img_b, false, || false),
        MacosCursorAction::RestoreAndApply { enable_rects: true, cursor: Cursor::Default },
    );
    assert_eq!(rects, MacosCursorRects::Idle);

    // If the app already re-enabled rects while Rune held an image cursor, leaving skips a
    // redundant `enableCursorRects` while still clearing the image cursor.
    assert_eq!(
        rects.step_window_cursor(win, img_a, true, || true),
        MacosCursorAction::SetImage { disable_rects: true },
    );
    assert_eq!(
        rects.step_window_cursor(win, Cursor::Pointer, false, || true),
        MacosCursorAction::RestoreAndApply { enable_rects: false, cursor: Cursor::Pointer },
    );
    assert_eq!(rects, MacosCursorRects::Idle);
}

#[test]
fn macos_cursor_rects_respects_external_disable_for_image_cursors_and_window_changes() {
    static PNG: [u8; 4] = [9, 8, 7, 6];
    let img = Cursor::Image(crate::cursor::CursorImage::png(&PNG, [0.0, 0.0]));
    let win_a = 0x3000usize;
    let win_b = 0x4000usize;
    let mut rects = MacosCursorRects::Idle;

    // App already disabled cursor rects before Rune enters an image cursor: skip setting and do
    // not claim ownership, so reasserts and leave both leave cursor rects disabled.
    assert_eq!(rects.step_window_cursor(win_a, img, true, || false), MacosCursorAction::SkipImage);
    assert_eq!(rects, MacosCursorRects::Idle);
    assert_eq!(rects.step_reassert(win_a, || false), MacosImageReassert::Skip);
    assert_eq!(rects, MacosCursorRects::Idle);
    assert_eq!(
        rects.step_window_cursor(win_a, Cursor::Default, false, || false),
        MacosCursorAction::ApplyStandard(Cursor::Default),
    );
    assert_eq!(rects, MacosCursorRects::Idle);

    // Once the app re-enables cursor rects while the image cursor is still held, reassert claims
    // them and leaving restores them cleanly.
    assert_eq!(rects.step_window_cursor(win_a, img, true, || false), MacosCursorAction::SkipImage);
    assert_eq!(rects.step_reassert(win_a, || true), MacosImageReassert::Set { disable_rects: true });
    assert_eq!(rects, MacosCursorRects::DisabledByRune(win_a));
    assert_eq!(
        rects.step_window_cursor(win_a, Cursor::Default, false, || false),
        MacosCursorAction::RestoreAndApply { enable_rects: true, cursor: Cursor::Default },
    );

    // Ownership on `win_a` never re-enables cursor rects on a different `NSWindow` (`win_b`).
    assert_eq!(
        rects.step_window_cursor(win_a, img, true, || true),
        MacosCursorAction::SetImage { disable_rects: true },
    );
    assert_eq!(
        rects.step_window_cursor(win_b, Cursor::Default, false, || false),
        MacosCursorAction::ApplyStandard(Cursor::Default),
    );
    assert_eq!(rects, MacosCursorRects::Idle);
}
