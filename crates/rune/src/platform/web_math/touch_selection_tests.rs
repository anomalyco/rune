use super::*;

fn anchor(x: f32, top: f32, bottom: f32, visible: bool) -> HandleAnchor {
    HandleAnchor { x, top, bottom, visible }
}

fn range_snap(
    kind: TouchSelectionKind,
    start: HandleAnchor,
    end: HandleAnchor,
    content_rect: [f32; 4],
) -> TouchSelectionSnapshot {
    TouchSelectionSnapshot {
        kind,
        start,
        end: Some(end),
        content_rect,
        editable: kind == TouchSelectionKind::FieldRange,
        can_copy: true,
        can_select_all: kind == TouchSelectionKind::FieldRange,
        revision: 1,
    }
}

#[test]
fn mouse_selection_keeps_handles_hidden_and_touch_hold_reveals_them() {
    let mut state = WebTouchSelectionState::default();
    let s = anchor(20.0, 10.0, 26.0, true);
    let e = anchor(90.0, 10.0, 26.0, true);
    let snap = range_snap(TouchSelectionKind::SelectableRange, s, e, [20.0, 10.0, 90.0, 26.0]);

    // Desktop mouse selection without touch activation emits no visible handles.
    assert_eq!(state.sync(Some(snap), false, false), None);

    // Touch long-press marks selection touch-owned and publishes both handles.
    state.note_touch_selection();
    let shown = state.sync(Some(snap), false, false).expect("touch selection shows handles");
    assert_eq!(shown, WebTouchHandlesPose { visible: true, start: s, end: e });

    // Identical follow-up sync is deduplicated.
    assert_eq!(state.sync(Some(snap), false, false), None);

    // Hold-then-drag hides handles while dragging and restores them on lift.
    let hidden = state.sync(Some(snap), true, true).expect("hide during hold-drag");
    assert!(!hidden.visible);
    let restored = state.sync(Some(snap), true, false).expect("restore on lift");
    assert!(restored.visible);
    assert_eq!(restored.start, s);
    assert_eq!(restored.end, e);

    // Mouse input immediately clears touch ownership and hides handles.
    state.on_mouse_input();
    let after_mouse = state.sync(Some(snap), false, false).expect("hide on mouse input");
    assert!(!after_mouse.visible);
}

#[test]
fn handle_grab_release_clear_and_blur_lifecycle() {
    let mut state = WebTouchSelectionState::default();
    let s = anchor(15.0, 40.0, 56.0, true);
    let e = anchor(120.0, 60.0, 76.0, true);
    let snap = range_snap(TouchSelectionKind::FieldRange, s, e, [15.0, 40.0, 120.0, 76.0]);

    assert!(!state.is_dragging());
    state.on_handle_grab(Handle::End);
    assert!(state.is_dragging());
    let shown = state.sync(Some(snap), false, false).expect("grab reveals handles");
    assert!(shown.visible);

    assert!(state.on_handle_release());
    assert!(!state.is_dragging());
    assert!(!state.on_handle_release());

    // Blur/hide hides active handles once and clears ownership.
    let blurred = state.on_hide_or_blur().expect("blur hides visible handles");
    assert!(!blurred.visible);
    assert_eq!(state.on_hide_or_blur(), None);

    // Collapsed FieldCaret never displays range handles.
    let caret = TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldCaret,
        start: s,
        end: None,
        content_rect: [15.0, 40.0, 15.0, 56.0],
        editable: true,
        can_copy: false,
        can_select_all: true,
        revision: 2,
    };
    assert_eq!(state.sync(Some(caret), true, false), None);

    // Off-screen range with both anchors invisible stays hidden.
    let offscreen = range_snap(
        TouchSelectionKind::SelectableRange,
        HandleAnchor::hidden(),
        HandleAnchor::hidden(),
        [0.0; 4],
    );
    assert_eq!(state.sync(Some(offscreen), true, false), None);

    // If the actively dragged handle scrolls out of view, dragging clears so Rust can release capture.
    state.on_handle_grab(Handle::End);
    assert!(state.sync(Some(snap), true, false).is_some());
    assert!(state.is_dragging());
    let end_hidden = range_snap(TouchSelectionKind::FieldRange, s, HandleAnchor::hidden(), [15.0, 40.0, 120.0, 76.0]);
    assert!(state.sync(Some(end_hidden), true, false).is_some());
    assert!(!state.is_dragging(), "hiding the actively dragged handle must clear drag state");
}

#[test]
fn parse_handle_and_menu_anchor_view_respect_zoom_and_fallbacks() {
    assert_eq!(parse_handle("start"), Some(Handle::Start));
    assert_eq!(parse_handle("end"), Some(Handle::End));
    assert_eq!(parse_handle("caret"), None);
    assert_eq!(parse_handle(""), None);

    let s = anchor(40.0, 20.0, 50.0, true);
    let e = anchor(200.0, 20.0, 50.0, true);
    let snap = range_snap(TouchSelectionKind::SelectableRange, s, e, [40.0, 20.0, 200.0, 50.0]);
    assert_eq!(menu_anchor_view(&snap, 2.0), (60.0, 10.0));

    // Empty content_rect falls back to visible start, then visible end.
    let start_only = range_snap(TouchSelectionKind::SelectableRange, s, HandleAnchor::hidden(), [0.0; 4]);
    assert_eq!(menu_anchor_view(&start_only, 2.0), (20.0, 10.0));

    let end_only = range_snap(TouchSelectionKind::SelectableRange, HandleAnchor::hidden(), e, [0.0; 4]);
    assert_eq!(menu_anchor_view(&end_only, 2.0), (100.0, 10.0));
}

#[test]
fn fast_sync_helpers_match_full_sync_exhaustively() {
    let s = anchor(10.0, 20.0, 36.0, true);
    let e = anchor(140.0, 80.0, 96.0, true);
    let h = HandleAnchor::hidden();
    let caret = TouchSelectionSnapshot {
        kind: TouchSelectionKind::FieldCaret,
        start: s,
        end: None,
        content_rect: [10.0, 20.0, 10.0, 36.0],
        editable: true,
        can_copy: false,
        can_select_all: true,
        revision: 3,
    };
    let snaps = [
        None,
        Some(caret),
        Some(range_snap(TouchSelectionKind::FieldRange, s, e, [10.0, 20.0, 140.0, 96.0])),
        Some(range_snap(TouchSelectionKind::FieldRange, s, h, [10.0, 20.0, 50.0, 36.0])),
        Some(range_snap(TouchSelectionKind::FieldRange, h, e, [90.0, 80.0, 140.0, 96.0])),
        Some(range_snap(TouchSelectionKind::FieldRange, h, h, [0.0; 4])),
        Some(range_snap(TouchSelectionKind::SelectableRange, s, e, [10.0, 20.0, 140.0, 96.0])),
    ];
    let visible_pose = WebTouchHandlesPose { visible: true, start: s, end: e };

    for sent_visible in [false, true] {
        for touch_owned in [false, true] {
            for dragging in [None, Some(Handle::Start), Some(Handle::End), Some(Handle::Caret)] {
                let base = WebTouchSelectionState {
                    touch_owned,
                    dragging,
                    sent: if sent_visible { visible_pose } else { WebTouchHandlesPose::default() },
                };
                for touch_select_active in [false, true] {
                    assert_eq!(
                        base.needs_snapshot(touch_select_active),
                        touch_select_active || touch_owned || dragging.is_some(),
                    );
                    for hide_during_hold_drag in [false, true] {
                        for snap in snaps {
                            let mut expected = base.clone();
                            let expected_pose = expected.sync(snap, touch_select_active, hide_during_hold_drag);

                            let mut actual = base.clone();
                            let actual_pose = if !actual.needs_snapshot(touch_select_active) {
                                actual.sync_hidden()
                            } else if hide_during_hold_drag {
                                actual.sync_kind_hidden(snap.map(|x| x.kind), touch_select_active)
                            } else {
                                let handles_only = snap.map(|x| TouchSelectionSnapshot { content_rect: [0.0; 4], ..x });
                                actual.sync(handles_only, touch_select_active, false)
                            };

                            assert_eq!(
                                (actual_pose, actual),
                                (expected_pose, expected),
                                "mismatch for sent={sent_visible} owned={touch_owned} drag={dragging:?} active={touch_select_active} hide={hide_during_hold_drag} snap={snap:?}",
                            );
                        }
                    }
                }
            }
        }
    }
}
