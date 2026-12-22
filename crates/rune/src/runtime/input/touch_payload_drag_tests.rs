use super::*;
use crate::app_drag::{
    DragPayload, PayloadDragOutcome, PayloadHoverPhase, reset_global_for_test,
};
use crate::{Cx, El, Env, Haptic, ImpactStrength, Runtime, ScrollSpec, col, el, row};

struct DragTestGuard;

impl DragTestGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragTestGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowId(u32);

#[derive(Default)]
struct ListBoard {
    taps: Vec<u32>,
    secondary: Vec<u32>,
    starts: Vec<u32>,
    hovers: Vec<(PayloadHoverPhase, u32)>,
    active_hover: Option<u32>,
    drop_seen_hover: Vec<Option<u32>>,
    events: Vec<&'static str>,
    drops: Vec<u32>,
    ends: Vec<PayloadDragOutcome>,
    allow_drag: bool,
    disable_row0: bool,
    with_magnify: bool,
    magnifies: usize,
}

impl ListBoard {
    fn new() -> Self {
        Self { allow_drag: true, ..Self::default() }
    }
}

fn board_view(s: &ListBoard, _: &mut Cx<ListBoard>) -> El {
    let allow = s.allow_drag;
    let list = col()
        .key("list")
        .size(200.0, 200.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .children((0..20u32).map(|i| {
            let mut item = el()
                .key(format!("row{i}"))
                .w_full()
                .h(40.0)
                .on_press(move |st: &mut ListBoard| st.taps.push(i))
                .on_secondary_press(move |st: &mut ListBoard, _, _| st.secondary.push(i))
                .on_payload_drag_start(|st: &mut ListBoard, p, _| {
                    if let Some(id) = p.downcast_ref::<RowId>() {
                        st.starts.push(id.0);
                    }
                })
                .on_payload_drag_end(|st: &mut ListBoard, outcome, _| {
                    st.events.push("end");
                    st.ends.push(outcome);
                });
            item = if i == 1 {
                item.on_drag_payload(move |st: &ListBoard| {
                    st.allow_drag.then(|| DragPayload::new(RowId(i)))
                })
            } else if allow {
                item.drag_payload(RowId(i))
            } else {
                item.on_drag_payload(|_: &ListBoard| None)
            };
            if i == 0 && s.disable_row0 {
                item = item.disabled(true);
            }
            item
        }));
    let target = el()
        .key("target")
        .size(160.0, 200.0)
        .on_payload_hover(|st: &mut ListBoard, ev, _| {
            if let Some(id) = ev.payload().downcast_ref::<RowId>() {
                st.hovers.push((ev.phase(), id.0));
                match ev.phase() {
                    PayloadHoverPhase::Enter => {
                        st.active_hover = Some(id.0);
                        st.events.push("enter");
                    }
                    PayloadHoverPhase::Over => {
                        st.active_hover = Some(id.0);
                        st.events.push("over");
                    }
                    PayloadHoverPhase::Leave => {
                        st.active_hover = None;
                        st.events.push("leave");
                    }
                }
            }
        })
        .on_payload_drop_as::<ListBoard, RowId>(|st, id, _, _| {
            st.drop_seen_hover.push(st.active_hover);
            st.events.push("drop");
            st.drops.push(id.0);
        });
    let mut root = row().size(360.0, 200.0).child(list).child(target);
    if s.with_magnify {
        root = root.on_magnify(|st: &mut ListBoard, _, _| {
            st.magnifies += 1;
            true
        });
    }
    root
}

fn board_rig(state: ListBoard) -> Runtime<ListBoard> {
    let mut rt = Runtime::new(state, board_view, (360.0, 200.0), Env::default());
    rt.frame(0.0);
    rt
}

fn scroll_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    rt.scroll.scrolls[&id].offset
}

#[test]
fn quick_touch_swipe_on_drag_payload_inside_scroll_pans_and_disarms() {
    let _guard = DragTestGuard::acquire();
    let mut rt = board_rig(ListBoard::new());

    rt.touch(1, TouchPhase::Started, 100.0, 140.0, 0.0);
    assert!(rt.pointer.app_drag.is_pending(), "touch-down arms pending payload drag");
    assert_eq!(rt.wake_deadline(), Some(LONG_PRESS), "hold timer armed for long press");

    for i in 1..=5 {
        let t = i as f64 * 0.01;
        rt.touch(1, TouchPhase::Moved, 100.0, 140.0 - 15.0 * i as f32, t);
    }
    assert!(rt.pointer.app_drag.is_idle(), "entering scroll pan must immediately disarm payload drag");
    assert_eq!(rt.wake_deadline(), None, "crossing slop into pan cancels hold wake");

    rt.touch(1, TouchPhase::Ended, 100.0, 65.0, 0.055);
    rt.frame(1.0 / 60.0);
    let lifted = scroll_y(&rt, "list");
    assert!(lifted >= 65.0, "quick swipe must pan vertical scroll list, got {lifted}");
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(scroll_y(&rt, "list") > lifted + 20.0, "vertical pan must fling with momentum");

    assert!(!rt.is_app_dragging());
    assert!(rt.state.starts.is_empty());
    assert!(rt.state.hovers.is_empty());
    assert!(rt.state.drops.is_empty());
    assert!(rt.state.ends.is_empty());
    assert!(rt.state.taps.is_empty());
    assert!(rt.state.secondary.is_empty());
    assert!(rt.take_haptics().is_empty());
}

#[test]
fn touch_long_press_lifts_drag_payload_inside_scroll_and_drops_outside() {
    let _guard = DragTestGuard::acquire();
    let mut rt = board_rig(ListBoard::new());

    // Press row0 at (100, 20), jitter within 8 pt slop, hold past LONG_PRESS (0.5 s).
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 103.0, 22.0, 0.20);
    rt.frame(0.49);
    assert!(!rt.is_app_dragging(), "must not lift before long-press delay");
    assert!(rt.take_haptics().is_empty());

    rt.frame(0.02);
    assert!(rt.is_app_dragging(), "holding past LONG_PRESS must lift payload drag");
    assert!(!rt.core().touch_in_menu(), "lifted payload drag must not enter Mode::Menu");
    assert_eq!(rt.state.starts, [0]);
    assert!(rt.state.secondary.is_empty(), "must not fire secondary press when payload lifts");
    assert_eq!(
        rt.take_haptics(),
        [Haptic::Impact(ImpactStrength::Medium)],
        "long-press lift must emit medium impact haptic"
    );
    assert!(rt.app_drag_preview_rect().is_some(), "lifted drag must paint preview");
    assert_eq!(scroll_y(&rt, "list"), 0.0);

    // Move vertically inside list then across onto target outside scroll: list must not pan.
    rt.touch(1, TouchPhase::Moved, 100.0, 120.0, 0.55);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_y(&rt, "list"), 0.0, "dragging lifted payload must not pan scroll list");

    rt.touch(1, TouchPhase::Moved, 260.0, 100.0, 0.60);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("target"));
    assert_eq!(rt.state.hovers, [(PayloadHoverPhase::Enter, 0)]);

    rt.touch(1, TouchPhase::Moved, 280.0, 110.0, 0.62);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.hovers,
        [(PayloadHoverPhase::Enter, 0), (PayloadHoverPhase::Over, 0)]
    );

    rt.touch(1, TouchPhase::Ended, 280.0, 110.0, 0.65);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(!rt.touching());
    assert_eq!(rt.app_drag_hovered(), None);
    assert_eq!(rt.app_drag_preview_rect(), None);
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(scroll_y(&rt, "list"), 0.0);
    assert_eq!(rt.state.drops, [0]);
    assert_eq!(rt.state.drop_seen_hover, [Some(0)], "touch drop must observe active hover before Leave");
    assert_eq!(rt.state.active_hover, None, "terminal Leave must clear active hover after touch drop");
    assert_eq!(rt.state.events, ["enter", "over", "drop", "leave", "end"]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);
    assert_eq!(rt.state.hovers.last(), Some(&(PayloadHoverPhase::Leave, 0)));
    assert!(rt.state.taps.is_empty(), "lifted drag must not fire on_press");

    // Verify custom host touch_long_press delay is respected on on_drag_payload (row1).
    rt.core_mut().set_touch_long_press(0.25);
    rt.touch(2, TouchPhase::Started, 100.0, 60.0, 1.0);
    rt.frame(0.24);
    assert!(!rt.is_app_dragging());
    rt.frame(0.02);
    assert!(rt.is_app_dragging(), "custom 0.25 s long-press delay must lift row1");
    assert_eq!(rt.state.starts, [0, 1]);
    assert_eq!(rt.take_haptics(), [Haptic::Impact(ImpactStrength::Medium)]);
    rt.touch(2, TouchPhase::Ended, 100.0, 60.0, 1.30);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ends.last(), Some(&PayloadDragOutcome::Cancelled));
    assert!(!rt.is_app_dragging());
    assert!(rt.state.taps.is_empty());
}

#[test]
fn touch_tap_before_long_press_clicks_without_lifting_payload() {
    let _guard = DragTestGuard::acquire();
    let mut rt = board_rig(ListBoard::new());

    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 102.0, 21.0, 0.05);
    rt.touch(1, TouchPhase::Ended, 102.0, 21.0, 0.08);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.taps, [0], "quick tap on drag_payload row must click");
    assert!(rt.pointer.app_drag.is_idle());
    assert!(!rt.is_app_dragging());
    assert!(rt.state.starts.is_empty());
    assert!(rt.state.drops.is_empty());
    assert!(rt.state.ends.is_empty());
    assert!(rt.take_haptics().is_empty());
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn touch_cancel_second_finger_and_window_blur_abort_armed_and_lifted_payload_drag() {
    let _guard = DragTestGuard::acquire();

    // 1. TouchPhase::Cancelled while armed (before long press).
    let mut rt = board_rig(ListBoard::new());
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    assert!(rt.pointer.app_drag.is_pending());
    rt.touch(1, TouchPhase::Cancelled, 100.0, 20.0, 0.1);
    rt.frame(0.6);
    assert!(rt.pointer.app_drag.is_idle());
    assert!(!rt.is_app_dragging());
    assert!(!rt.touching());
    assert!(rt.state.taps.is_empty());
    assert!(rt.state.starts.is_empty());
    assert!(rt.take_haptics().is_empty());
    assert_eq!(rt.wake_deadline(), None);

    // 2. TouchPhase::Cancelled while lifted and hovering target.
    rt.touch(2, TouchPhase::Started, 100.0, 20.0, 1.0);
    rt.frame(LONG_PRESS + 0.01);
    drop(rt.take_haptics());
    rt.touch(2, TouchPhase::Moved, 260.0, 100.0, 1.55);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("target"));
    rt.touch(2, TouchPhase::Cancelled, 260.0, 100.0, 1.60);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(!rt.touching());
    assert_eq!(rt.app_drag_hovered(), None);
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
    assert_eq!(rt.state.hovers.last(), Some(&(PayloadHoverPhase::Leave, 0)));

    // 3. Window blur while armed.
    let mut rt = board_rig(ListBoard::new());
    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.window_focus(false);
    rt.frame(LONG_PRESS + 0.05);
    assert!(rt.pointer.app_drag.is_idle());
    assert!(!rt.is_app_dragging());
    assert!(rt.state.starts.is_empty());
    rt.touch(1, TouchPhase::Ended, 100.0, 20.0, 0.6);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert!(rt.state.taps.is_empty());

    // 4. Window blur while lifted and hovering target.
    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    rt.touch(2, TouchPhase::Started, 100.0, 20.0, 1.0);
    rt.frame(LONG_PRESS + 0.02);
    assert!(rt.is_app_dragging());
    rt.touch(2, TouchPhase::Moved, 260.0, 100.0, 1.55);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("target"));
    rt.window_focus(false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.app_drag_hovered(), None);
    assert_eq!(rt.app_drag_preview_rect(), None);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
    assert_eq!(rt.state.hovers.last(), Some(&(PayloadHoverPhase::Leave, 0)));
    // Subsequent stale finger move/end must not drop, click, or double-end.
    rt.touch(2, TouchPhase::Moved, 270.0, 100.0, 1.60);
    rt.touch(2, TouchPhase::Ended, 270.0, 100.0, 1.65);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert!(rt.state.drops.is_empty());
    assert!(rt.state.taps.is_empty());
    assert_eq!(rt.state.ends.len(), 1);

    // 5. Second finger over a two-finger gesture surface (on_magnify) aborts armed & lifted drags.
    let mut rt = board_rig(ListBoard { with_magnify: true, ..ListBoard::new() });
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.touch(2, TouchPhase::Started, 180.0, 80.0, 0.05);
    rt.frame(LONG_PRESS + 0.05);
    assert!(rt.pointer.app_drag.is_idle());
    assert!(!rt.is_app_dragging());
    assert!(rt.state.starts.is_empty());
    rt.touch(1, TouchPhase::Ended, 100.0, 20.0, 0.6);
    rt.touch(2, TouchPhase::Ended, 180.0, 80.0, 0.61);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());

    rt.touch(3, TouchPhase::Started, 100.0, 20.0, 1.0);
    rt.frame(LONG_PRESS + 0.02);
    assert!(rt.is_app_dragging());
    rt.touch(3, TouchPhase::Moved, 260.0, 100.0, 1.55);
    rt.frame(1.0 / 60.0);
    rt.touch(4, TouchPhase::Started, 120.0, 100.0, 1.58);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging(), "second finger starting TwoFinger must cancel lifted drag");
    assert_eq!(rt.app_drag_hovered(), None);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
    assert_eq!(rt.state.hovers.last(), Some(&(PayloadHoverPhase::Leave, 0)));
    rt.touch(3, TouchPhase::Ended, 260.0, 100.0, 1.62);
    rt.touch(4, TouchPhase::Ended, 120.0, 100.0, 1.63);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert!(rt.state.drops.is_empty());

    // 6. Plain scroll view (no two-finger gesture handler): second finger is ignored, finger 1 finishes cleanly.
    let mut rt = board_rig(ListBoard::new());
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.frame(LONG_PRESS + 0.02);
    assert!(rt.is_app_dragging());
    rt.touch(2, TouchPhase::Started, 150.0, 120.0, 0.55);
    rt.touch(2, TouchPhase::Moved, 150.0, 40.0, 0.56);
    rt.touch(2, TouchPhase::Ended, 150.0, 40.0, 0.57);
    assert!(rt.is_app_dragging(), "stray second finger without pinch handler must not drop finger 1");
    rt.touch(1, TouchPhase::Moved, 260.0, 100.0, 0.60);
    rt.touch(1, TouchPhase::Ended, 260.0, 100.0, 0.62);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(!rt.touching());
    assert_eq!(rt.state.drops, [0]);
}

#[test]
fn touch_drag_payload_outside_scroll_lifts_on_move_and_on_long_press() {
    let _guard = DragTestGuard::acquire();

    #[derive(Default)]
    struct FreeState {
        starts: Vec<u32>,
        drops: Vec<u32>,
        taps: usize,
    }

    fn free_view(_: &FreeState, _: &mut Cx<FreeState>) -> El {
        row()
            .size(300.0, 120.0)
            .child(
                el().key("src")
                    .size(120.0, 120.0)
                    .drag_payload(RowId(7))
                    .on_press(|s: &mut FreeState| s.taps += 1)
                    .on_payload_drag_start(|s: &mut FreeState, p, _| {
                        if let Some(id) = p.downcast_ref::<RowId>() {
                            s.starts.push(id.0);
                        }
                    }),
            )
            .child(
                el().key("dst")
                    .size(180.0, 120.0)
                    .on_payload_drop_as::<FreeState, RowId>(|s, id, _, _| s.drops.push(id.0)),
            )
    }

    let mut rt = Runtime::new(FreeState::default(), free_view, (300.0, 120.0), Env::default());
    rt.frame(0.0);

    // Quick swipe past slop outside any scroll view lifts and drops cleanly.
    rt.touch(1, TouchPhase::Started, 60.0, 60.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 200.0, 60.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert!(rt.take_haptics().is_empty(), "swipe lift without long press emits no hold haptic");
    rt.touch(1, TouchPhase::Ended, 200.0, 60.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.starts, [7]);
    assert_eq!(rt.state.drops, [7]);
    assert_eq!(rt.state.taps, 0);

    // Long press outside any scroll view also lifts with medium impact haptic.
    rt.touch(2, TouchPhase::Started, 60.0, 60.0, 0.2);
    rt.frame(LONG_PRESS + 0.02);
    assert!(rt.is_app_dragging());
    assert_eq!(rt.take_haptics(), [Haptic::Impact(ImpactStrength::Medium)]);
    rt.touch(2, TouchPhase::Moved, 210.0, 60.0, 0.75);
    rt.touch(2, TouchPhase::Ended, 210.0, 60.0, 0.78);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.starts, [7, 7]);
    assert_eq!(rt.state.drops, [7, 7]);
    assert!(!rt.is_app_dragging());
}

#[test]
fn mouse_drag_payload_inside_scroll_unchanged() {
    let _guard = DragTestGuard::acquire();
    let mut rt = board_rig(ListBoard::new());

    rt.pointer_down(100.0, 20.0);
    rt.pointer_move(260.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging(), "mouse drag must start immediately without long press");
    assert!(rt.take_haptics().is_empty(), "mouse drag must not emit touch long-press haptic");
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("target"));
    assert_eq!(scroll_y(&rt, "list"), 0.0);

    rt.pointer_up(260.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.drops, [0]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);
    assert!(rt.state.taps.is_empty());
}

#[test]
fn declining_or_disabled_on_drag_payload_falls_back_to_context_menu() {
    let _guard = DragTestGuard::acquire();
    let mut rt = board_rig(ListBoard { allow_drag: false, ..ListBoard::new() });

    rt.touch(1, TouchPhase::Started, 100.0, 60.0, 0.0);
    rt.frame(LONG_PRESS + 0.02);
    assert!(!rt.is_app_dragging(), "declining on_drag_payload must not start drag");
    assert!(rt.pointer.app_drag.is_idle());
    assert!(rt.core().touch_in_menu(), "declining payload hold falls back to Mode::Menu");
    assert_eq!(rt.state.secondary, [1], "context menu handler still fires on declined hold");
    assert!(rt.take_haptics().is_empty(), "no lift haptic when payload declines");
    rt.touch(1, TouchPhase::Ended, 100.0, 60.0, 0.6);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.taps.is_empty());

    // Row disabled mid-hold (committed before the hold deadline) must not lift payload drag.
    let mut rt = board_rig(ListBoard::new());
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.update(|s, _| s.disable_row0 = true);
    rt.frame(0.1);
    rt.frame(LONG_PRESS);
    assert!(!rt.is_app_dragging(), "disabled source must not lift on hold");
    assert!(rt.state.starts.is_empty());
    assert!(rt.take_haptics().is_empty());
    rt.touch(1, TouchPhase::Ended, 100.0, 20.0, 0.6);
    rt.frame(1.0 / 60.0);
}

#[test]
fn touch_drag_payload_honours_touch_drags_at_once_and_touch_drag_axis() {
    let _guard = DragTestGuard::acquire();

    #[derive(Default)]
    struct OptState {
        drops: Vec<u32>,
        starts: Vec<u32>,
    }

    fn opt_view(_: &OptState, _: &mut Cx<OptState>) -> El {
        let list = col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..12u32).map(|i| {
                let mut item = el()
                    .key(format!("row{i}"))
                    .w_full()
                    .h(40.0)
                    .drag_payload(RowId(i))
                    .on_payload_drag_start(|s: &mut OptState, p, _| {
                        if let Some(id) = p.downcast_ref::<RowId>() {
                            s.starts.push(id.0);
                        }
                    });
                if i == 0 {
                    item = item.touch_drags_at_once();
                } else if i == 1 {
                    item = item.touch_drag_axis(true);
                }
                item
            }));
        let target = el()
            .key("target")
            .size(160.0, 200.0)
            .on_payload_drop_as::<OptState, RowId>(|s, id, _, _| s.drops.push(id.0));
        row().size(360.0, 200.0).child(list).child(target)
    }

    let mut rt = Runtime::new(OptState::default(), opt_view, (360.0, 200.0), Env::default());
    rt.frame(0.0);

    // 1. touch_drags_at_once: no hold timer, immediate lift past drag_threshold without panning.
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    assert_eq!(rt.wake_deadline(), None, "touch_drags_at_once suppresses hold timer");
    rt.touch(1, TouchPhase::Moved, 100.0, 32.0, 0.01);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert_eq!(scroll_y(&rt, "list"), 0.0);
    rt.touch(1, TouchPhase::Moved, 260.0, 80.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 260.0, 80.0, 0.03);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drops, [0]);

    // 2. touch_drag_axis(true): horizontal swipe lifts without panning.
    rt.touch(2, TouchPhase::Started, 100.0, 60.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 130.0, 62.0, 0.11);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert_eq!(scroll_y(&rt, "list"), 0.0);
    rt.touch(2, TouchPhase::Moved, 260.0, 80.0, 0.12);
    rt.touch(2, TouchPhase::Ended, 260.0, 80.0, 0.13);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drops, [0, 1]);

    // 3. touch_drag_axis(true): vertical swipe yields to vertical scroll and disarms payload drag.
    rt.touch(3, TouchPhase::Started, 100.0, 60.0, 0.20);
    rt.touch(3, TouchPhase::Moved, 102.0, 10.0, 0.22);
    assert!(rt.pointer.app_drag.is_idle(), "vertical swipe must disarm horizontal payload drag");
    rt.touch(3, TouchPhase::Ended, 102.0, 10.0, 0.24);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(scroll_y(&rt, "list") >= 40.0, "vertical swipe must pan scroll view");
}

#[test]
fn touch_long_press_payload_drag_supports_scroll_edge_auto_scroll() {
    let _guard = DragTestGuard::acquire();
    let mut rt = board_rig(ListBoard::new());

    // Lift row0 via long press, then move near the bottom edge of the 200 pt tall scroll list.
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.frame(LONG_PRESS + 0.02);
    assert!(rt.is_app_dragging());

    rt.touch(1, TouchPhase::Moved, 100.0, 192.0, 0.55);
    for _ in 0..45 {
        rt.frame(1.0 / 30.0);
    }
    assert!(
        scroll_y(&rt, "list") > 10.0,
        "holding lifted touch payload near bottom edge must auto-scroll list, got {}",
        scroll_y(&rt, "list")
    );

    rt.touch(1, TouchPhase::Ended, 100.0, 192.0, 2.2);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(!rt.core().drag_edge_scroll_active());
}

#[test]
fn web_confirming_timer_and_host_touch_hold_lift_payload_drag() {
    let _guard = DragTestGuard::acquire();

    // ConfirmingTimer (web iOS/iPadOS/macOS/Windows)
    let mut rt = board_rig(ListBoard::new());
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.core_mut().set_touch_hold_policy(TouchHoldPolicy::ConfirmingTimer);
    rt.frame(0.0);

    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    rt.frame.test_clock_mut().unwrap().seek(LONG_PRESS + 0.05);
    rt.frame(LONG_PRESS + 0.05);
    let Some(TouchHoldCommand::Confirm(attempt)) = rt.core_mut().take_touch_hold_command() else {
        panic!("expected ConfirmHold command for payload drag under ConfirmingTimer");
    };
    assert!(!rt.is_app_dragging(), "must wait for host confirmation");
    let confirmed = {
        let (core, app) = rt.split_mut();
        core.confirm_touch_hold(&app, attempt)
    };
    assert!(confirmed);
    assert!(rt.is_app_dragging());
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.take_haptics(), [Haptic::Impact(ImpactStrength::Medium)]);
    rt.touch(1, TouchPhase::Ended, 260.0, 100.0, 0.6);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drops, [0]);

    // HostContextMenu (web Android/Linux/ChromeOS)
    let mut rt = board_rig(ListBoard::new());
    rt.core_mut().set_touch_hold_policy(TouchHoldPolicy::HostContextMenu);
    rt.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    let fired = {
        let (core, app) = rt.split_mut();
        core.host_touch_hold(&app, 1)
    };
    assert!(fired);
    assert!(rt.is_app_dragging());
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.take_haptics(), [Haptic::Impact(ImpactStrength::Medium)]);
    rt.touch(1, TouchPhase::Ended, 260.0, 100.0, 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drops, [0]);
}

#[test]
fn orthogonal_touch_drag_axis_payload_source_hands_off_to_claims_drag_axis_ancestor() {
    let _guard = DragTestGuard::acquire();

    #[derive(Default)]
    struct SheetPayload {
        sheet: Vec<(crate::Phase, bool)>,
        starts: Vec<u32>,
        drops: Vec<u32>,
    }

    fn view(_: &SheetPayload, _: &mut Cx<SheetPayload>) -> El {
        let sheet = col()
            .key("sheet")
            .size(200.0, 200.0)
            .on_drag(|s: &mut SheetPayload, d: &mut Drag, _| s.sheet.push((d.phase, d.cancelled())))
            .claims_drag_axis(false)
            .child(
                el().key("item")
                    .size(200.0, 80.0)
                    .drag_payload(RowId(7))
                    .touch_drag_axis(true)
                    .on_payload_drag_start(|s: &mut SheetPayload, p, _| {
                        if let Some(id) = p.downcast_ref::<RowId>() {
                            s.starts.push(id.0);
                        }
                    }),
            );
        let target = el()
            .key("target")
            .size(160.0, 200.0)
            .on_payload_drop_as::<SheetPayload, RowId>(|s, id, _, _| s.drops.push(id.0));
        row().size(360.0, 200.0).child(sheet).child(target)
    }

    let mut rt = Runtime::new(SheetPayload::default(), view, (360.0, 200.0), Env::default());
    rt.frame(0.0);

    // 1. Vertical touch swipe disarms the horizontal payload drag and hands off to the sheet.
    rt.touch(1, TouchPhase::Started, 100.0, 40.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 102.0, 110.0, 0.02);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::Drag));
    assert!(rt.pointer.app_drag.is_idle(), "orthogonal claim must disarm pending payload drag");
    rt.touch(1, TouchPhase::Ended, 102.0, 110.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(rt.state.starts.is_empty());
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.sheet.first(), Some(&(crate::Phase::Down, false)));
    assert!(rt.state.sheet.contains(&(crate::Phase::Move, false)));
    assert_eq!(rt.state.sheet.last(), Some(&(crate::Phase::Up, false)));

    // 2. Horizontal touch swipe still lifts the payload drag without triggering the sheet.
    rt.state.sheet.clear();
    rt.touch(2, TouchPhase::Started, 100.0, 40.0, 0.10);
    rt.touch(2, TouchPhase::Moved, 140.0, 42.0, 0.12);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert!(rt.state.sheet.is_empty());
    rt.touch(2, TouchPhase::Moved, 260.0, 100.0, 0.14);
    rt.touch(2, TouchPhase::Ended, 260.0, 100.0, 0.16);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.starts, [7]);
    assert_eq!(rt.state.drops, [7]);
    assert!(rt.state.sheet.is_empty());
}
