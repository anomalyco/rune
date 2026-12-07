use super::*;
use crate::app_drag::{
    AppDragPreview, DragPayload, PayloadDragOutcome, PayloadHoverPhase, alloc_drag_id,
    alloc_window_id, reset_global_for_test,
};
use crate::{Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime, col, el};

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

#[derive(Clone, Debug, PartialEq, Eq)]
struct CardId(u32);

#[derive(Clone, Debug, PartialEq, Eq)]
struct FolderId(u32);

#[test]
fn drag_payload_downcast_tag_and_preview() {
    let p = DragPayload::tagged("app/card", CardId(42));
    assert!(p.is::<CardId>());
    assert!(!p.is::<FolderId>());
    assert_eq!(p.downcast_ref::<CardId>(), Some(&CardId(42)));
    assert_eq!(p.downcast_ref::<FolderId>(), None);
    assert_eq!(p.tag(), Some("app/card"));
    let cloned = p.clone();
    assert!(p.ptr_eq(&cloned));

    let preview = AppDragPreview::new().label("Card #42").ghost_offset(8.0, -4.0);
    assert_eq!(preview.text(), Some("Card #42"));
    assert_eq!(preview.offset(), [8.0, -4.0]);
}

#[test]
fn state_machine_transitions_idle_pending_dragging_idle() {
    let mut phase = AppDragPhase::Idle;
    let win = alloc_window_id();
    let id1 = alloc_drag_id();
    let id2 = alloc_drag_id();
    let payload = DragPayload::new(CardId(1));

    // Idle -> Pending
    let eff = step_app_drag(&mut phase, AppDragEvent::Arm {
        path: "root/card".into(),
        origin: (10.0, 10.0),
        threshold: 6.0,
    });
    assert!(eff.into_iter().next().is_none());
    assert!(matches!(phase, AppDragPhase::Pending { .. }));

    // Move within threshold emits nothing.
    let eff = step_app_drag(&mut phase, AppDragEvent::Move { at: (13.0, 12.0) });
    assert!(eff.into_iter().next().is_none());

    // Move past threshold requests start.
    let eff: Vec<_> = step_app_drag(&mut phase, AppDragEvent::Move { at: (20.0, 10.0) }).into_iter().collect();
    assert!(matches!(eff.as_slice(), [AppDragEffect::RequestStart { path }] if path == "root/card"));

    // Declined returns Pending -> Idle cleanly.
    let eff = step_app_drag(&mut phase, AppDragEvent::Declined);
    assert!(eff.into_iter().next().is_none());
    assert!(matches!(phase, AppDragPhase::Idle));

    // Arm -> Started -> Escape -> Idle (Escaped).
    let _ = step_app_drag(&mut phase, AppDragEvent::Arm {
        path: "root/card".into(),
        origin: (0.0, 0.0),
        threshold: 4.0,
    });
    let eff: Vec<_> = step_app_drag(&mut phase, AppDragEvent::Started {
        id: id1,
        payload: payload.clone(),
        source_window: win,
    }).into_iter().collect();
    assert!(matches!(eff.as_slice(), [AppDragEffect::NotifyStart { source_path, .. }] if source_path == "root/card"));
    assert!(matches!(phase, AppDragPhase::Dragging { .. }));

    let eff: Vec<_> = step_app_drag(&mut phase, AppDragEvent::Escape).into_iter().collect();
    assert!(matches!(eff.as_slice(), [AppDragEffect::Finish { id, outcome: PayloadDragOutcome::Escaped, .. }] if *id == id1));
    assert!(matches!(phase, AppDragPhase::Idle));
    // Second Escape is a no-op (no double Finish).
    assert!(step_app_drag(&mut phase, AppDragEvent::Escape).into_iter().next().is_none());

    // Arm -> Started -> RemoteFinished (mismatched id ignored, matching id finishes).
    let _ = step_app_drag(&mut phase, AppDragEvent::Arm {
        path: "root/card".into(),
        origin: (0.0, 0.0),
        threshold: 4.0,
    });
    let _ = step_app_drag(&mut phase, AppDragEvent::Started {
        id: id2,
        payload,
        source_window: win,
    });
    let stale: Vec<_> = step_app_drag(&mut phase, AppDragEvent::RemoteFinished {
        id: id1,
        outcome: PayloadDragOutcome::Dropped,
    }).into_iter().collect();
    assert!(stale.is_empty());
    assert!(matches!(phase, AppDragPhase::Dragging { .. }));
    let done: Vec<_> = step_app_drag(&mut phase, AppDragEvent::RemoteFinished {
        id: id2,
        outcome: PayloadDragOutcome::Dropped,
    }).into_iter().collect();
    assert!(matches!(done.as_slice(), [AppDragEffect::Finish { id, outcome: PayloadDragOutcome::Dropped, .. }] if *id == id2));
    assert!(matches!(phase, AppDragPhase::Idle));
}

type BoardHover = (&'static str, PayloadHoverPhase, Option<(f32, f32)>, Option<u32>);

#[derive(Default)]
struct Board {
    clicks: u32,
    starts: Vec<u32>,
    ends: Vec<PayloadDragOutcome>,
    hovers: Vec<BoardHover>,
    drops: Vec<(&'static str, u32, (f32, f32))>,
    allow_inner: bool,
    offer_payload: bool,
    drag_folder: bool,
    hide_source: bool,
    hide_target: bool,
    modal_open: bool,
}

fn board_view(s: &Board, _: &mut Cx<Board>) -> El {
    let mut root = col().w_full().h_full();
    if !s.hide_source {
        let src = el()
            .key("source")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .on_press(|s: &mut Board| s.clicks += 1)
            .on_drag_payload(|s: &Board| {
                if !s.offer_payload { return None; }
                if s.drag_folder {
                    Some(DragPayload::tagged("app/folder", FolderId(9)))
                } else {
                    Some(DragPayload::tagged("app/card", CardId(7)))
                }
            })
            .drag_preview_label("Card #7")
            .drag_ghost_offset(6.0, 12.0)
            .drag_threshold(5.0)
            .on_payload_drag_start(|s: &mut Board, p, _| {
                let id = p.downcast_ref::<CardId>().map(|c| c.0)
                    .or_else(|| p.downcast_ref::<FolderId>().map(|f| f.0))
                    .unwrap_or(0);
                s.starts.push(id);
            })
            .on_payload_drag_end(|s: &mut Board, outcome, _| s.ends.push(outcome));
        root = root.child(src);
    }
    if !s.hide_target {
        let inner = el()
            .key("inner")
            .size(100.0, 100.0)
            .accepts_payload(|s: &Board, p| s.allow_inner && p.is::<CardId>())
            .on_payload_hover(|s: &mut Board, h, _| {
                s.hovers.push(("inner", h.phase(), h.point().map(|pt| (pt.x, pt.y)), h.downcast_ref::<CardId>().map(|c| c.0)));
            })
            .on_payload_drop_as(|s: &mut Board, card: &CardId, pt, _| {
                s.drops.push(("inner", card.0, (pt.x, pt.y)));
            });
        let outer = el()
            .key("outer")
            .absolute(150.0, 50.0)
            .size(200.0, 200.0)
            .accepts_payload(|_: &Board, p| p.is::<CardId>())
            .on_payload_hover(|s: &mut Board, h, _| {
                s.hovers.push(("outer", h.phase(), h.point().map(|pt| (pt.x, pt.y)), h.downcast_ref::<CardId>().map(|c| c.0)));
            })
            .on_payload_drop(|s: &mut Board, p, pt, _| {
                if let Some(card) = p.downcast_ref::<CardId>() {
                    s.drops.push(("outer", card.0, (pt.x, pt.y)));
                }
            })
            .child(inner);
        root = root.child(outer);
    }
    if s.modal_open {
        let modal = el()
            .key("modal")
            .absolute(100.0, 100.0)
            .size(120.0, 120.0)
            .modal(false, |s: &mut Board| s.modal_open = false)
            .on_payload_drop_as(|s: &mut Board, card: &CardId, pt, _| {
                s.drops.push(("modal", card.0, (pt.x, pt.y)));
            });
        root = root.child(modal);
    }
    root
}

fn board_rt(allow_inner: bool) -> Runtime<Board> {
    let mut rt = Runtime::new(
        Board { allow_inner, offer_payload: true, ..Default::default() },
        board_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

#[test]
fn same_window_drag_hover_enter_over_leave_and_drop_delivery() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);

    // 1. Press + small move below threshold (5.0 pt) + release clicks and never drags.
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(32.0, 25.0);
    rt.pointer_up(32.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(rt.state.starts.is_empty());
    assert!(!rt.is_app_dragging());

    // 2. Press + move past threshold starts drag and exposes preview metadata.
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(50.0, 25.0);
    assert!(rt.is_app_dragging());
    let info = rt.active_app_drag().expect("active drag info");
    assert_eq!(info.preview_label(), Some("Card #7"));
    assert_eq!(info.ghost_offset(), [6.0, 12.0]);
    assert_eq!(info.payload().downcast_ref::<CardId>(), Some(&CardId(7)));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.starts, [7]);
    assert_eq!(rt.state.clicks, 1, "starting drag suppresses on_press");

    // 3. Enter inner target (150..250, 50..150), move inside it (Over), then move to outer (Leave inner, Enter outer).
    rt.pointer_move(170.0, 80.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("inner"));
    rt.pointer_move(180.0, 90.0);
    rt.frame(4.0 / 60.0);
    rt.pointer_move(280.0, 180.0);
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("outer"));

    // 4. Release on outer target: on_payload_drop fires before Leave, then on_payload_drag_end(Dropped).
    rt.pointer_up(285.0, 190.0);
    rt.frame(6.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.app_drag_hovered(), None);
    assert_eq!(rt.state.hovers, [
        ("inner", PayloadHoverPhase::Enter, Some((20.0, 30.0)), Some(7)),
        ("inner", PayloadHoverPhase::Over, Some((30.0, 40.0)), Some(7)),
        ("inner", PayloadHoverPhase::Leave, None, Some(7)),
        ("outer", PayloadHoverPhase::Enter, Some((130.0, 130.0)), Some(7)),
        ("outer", PayloadHoverPhase::Leave, None, Some(7)),
    ]);
    assert_eq!(rt.state.drops, [("outer", 7, (135.0, 140.0))]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);
    assert_eq!(rt.state.clicks, 1);
}

#[test]
fn accepts_payload_predicate_bubbles_and_typed_reject_cancels() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(false);

    // Inner rejects when allow_inner == false, so dropping over inner (170, 80) bubbles to outer.
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("outer"));
    rt.pointer_up(170.0, 80.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.drops, [("outer", 7, (20.0, 30.0))]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);

    // Dragging FolderId is rejected by both inner and outer -> no hover, no drop, Cancelled.
    rt.state.drag_folder = true;
    rt.state.allow_inner = true;
    rt.state.hovers.clear();
    rt.state.drops.clear();
    rt.state.ends.clear();
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.app_drag_hovered(), None);
    rt.pointer_up(170.0, 80.0);
    rt.frame(4.0 / 60.0);
    assert!(rt.state.hovers.is_empty());
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn declining_payload_builder_keeps_press_as_click() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);
    rt.state.offer_payload = false;
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    assert!(!rt.is_app_dragging());
    rt.pointer_up(60.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(rt.state.starts.is_empty());
    assert!(rt.state.ends.is_empty());
}

#[test]
fn escape_cancels_active_drag_and_clears_hover_without_dropping() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);

    // Logical Key::Escape cancels drag.
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("inner"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    assert!(!rt.is_app_dragging());
    rt.pointer_up(170.0, 80.0);
    rt.frame(2.0 / 60.0);
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Escaped]);
    assert_eq!(rt.state.hovers.last().map(|h| (h.0, h.1)), Some(("inner", PayloadHoverPhase::Leave)));

    // Physical Escape also cancels drag.
    rt.state.ends.clear();
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(3.0 / 60.0);
    rt.physical_input(PhysicalInput::Key {
        key: PhysicalKeyCode::Escape,
        pressed: true,
        repeat: false,
        mods: Mods::default(),
        consumed_mods: Mods::default(),
        text: None,
    });
    rt.frame(4.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Escaped]);
}

#[test]
fn cancel_pointer_and_unmount_deliver_leave_and_end() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);

    // 1. cancel_pointer ends drag cleanly.
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(1.0 / 60.0);
    rt.cancel_pointer();
    rt.frame(2.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
    assert_eq!(rt.state.hovers.last().map(|h| (h.0, h.1)), Some(("inner", PayloadHoverPhase::Leave)));

    // 2. Unmounting source & target mid-drag still fires Leave and End via fallback handlers.
    rt.state.hovers.clear();
    rt.state.ends.clear();
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(3.0 / 60.0);
    rt.update(|s, _| { s.hide_source = true; s.hide_target = true; });
    rt.frame(4.0 / 60.0);
    rt.pointer_up(170.0, 80.0);
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
    assert_eq!(rt.state.hovers.last().map(|h| (h.0, h.1)), Some(("inner", PayloadHoverPhase::Leave)));
}

#[test]
fn modal_blocks_background_drop_targets() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    rt.frame(1.0 / 60.0);
    // Opening a modal cancels an active drag owned by that window cleanly.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(2.0 / 60.0);
    assert!(!rt.is_app_dragging());
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);

    // While a modal is open, a cross-window drag cannot drop on background targets outside the
    // modal, while drop targets inside the modal still receive drops.
    let mut src = Runtime::new(SourceWin::default(), source_win_view, (300.0, 200.0), Env::new(true, 1.0));
    src.frame(0.0);
    src.pointer_down(25.0, 25.0);
    src.pointer_move(50.0, 25.0);
    src.frame(1.0 / 60.0);
    // Outer target at (280, 180) is behind the modal (100..220, 100..220) and blocked.
    rt.pointer_move(280.0, 180.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.app_drag_hovered(), None);
    // Drop inside the modal (150, 150) succeeds.
    rt.pointer_up(150.0, 150.0);
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.drops, [("modal", 99, (50.0, 50.0))]);
    src.frame(2.0 / 60.0);
    assert_eq!(src.state.ended, [PayloadDragOutcome::Dropped]);
}

#[derive(Default)]
struct SourceWin {
    started: Vec<u32>,
    ended: Vec<PayloadDragOutcome>,
    local_hovers: Vec<PayloadHoverPhase>,
}

type TargetHover = (PayloadHoverPhase, Option<(f32, f32)>, Option<u32>);

#[derive(Default)]
struct TargetWin {
    hovers: Vec<TargetHover>,
    drops: Vec<(u32, (f32, f32))>,
}

fn source_win_view(_: &SourceWin, _: &mut Cx<SourceWin>) -> El {
    col().w_full().h_full()
        .child(
            el().key("src").absolute(10.0, 10.0).size(80.0, 40.0)
                .drag_payload(CardId(99))
                .drag_preview_label("Cam #99")
                .on_payload_drag_start(|s: &mut SourceWin, p, _| {
                    if let Some(c) = p.downcast_ref::<CardId>() { s.started.push(c.0); }
                })
                .on_payload_drag_end(|s: &mut SourceWin, o, _| s.ended.push(o)),
        )
        .child(
            el().key("local-zone").absolute(100.0, 10.0).size(100.0, 100.0)
                .on_payload_hover(|s: &mut SourceWin, h, _| s.local_hovers.push(h.phase()))
                .on_payload_drop(|_: &mut SourceWin, _, _, _| {}),
        )
}

fn target_win_view(_: &TargetWin, _: &mut Cx<TargetWin>) -> El {
    col().w_full().h_full().child(
        el().key("device").absolute(40.0, 30.0).size(120.0, 120.0)
            .accepts_payload(|_: &TargetWin, p| p.is::<CardId>())
            .on_payload_hover(|s: &mut TargetWin, h, _| {
                s.hovers.push((h.phase(), h.point().map(|pt| (pt.x, pt.y)), h.downcast_ref::<CardId>().map(|c| c.0)));
            })
            .on_payload_drop_as(|s: &mut TargetWin, card: &CardId, pt, _| {
                s.drops.push((card.0, (pt.x, pt.y)));
            }),
    )
}

#[test]
fn cross_window_drag_hover_drop_escape_and_source_close() {
    let _g = DragTestGuard::acquire();
    let mut rt_a = Runtime::new(SourceWin::default(), source_win_view, (300.0, 200.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new(TargetWin::default(), target_win_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_a.set_window_pixels(Some((0, 0)));
    rt_b.set_window_pixels(Some((400, 0)));
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    // Screen-to-window mapping helper for desktop cross-window forwarding.
    assert_eq!(rt_b.core().window_point_from_screen(450, 60), Some((50.0, 60.0)));
    assert_eq!(rt_b.core().window_point_from_screen(50, 60), None);

    // 1. Start drag in Window A, hover local zone, leave Window A, hover & drop in Window B.
    rt_a.pointer_down(25.0, 25.0);
    rt_a.pointer_move(120.0, 30.0);
    rt_a.frame(1.0 / 60.0);
    assert_eq!(rt_a.state.started, [99]);
    assert_eq!(rt_a.state.local_hovers, [PayloadHoverPhase::Enter]);
    assert!(rt_b.is_app_dragging());

    // Leaving Window A clears local hover without cancelling the active cross-window drag.
    rt_a.pointer_leave();
    rt_a.frame(2.0 / 60.0);
    assert_eq!(rt_a.state.local_hovers, [PayloadHoverPhase::Enter, PayloadHoverPhase::Leave]);
    assert!(rt_a.is_app_dragging());

    // Move and drop inside Window B.
    rt_b.pointer_move(60.0, 50.0);
    rt_b.frame(2.0 / 60.0);
    assert_eq!(rt_b.app_drag_hovered().as_deref(), Some("device"));
    rt_b.pointer_move(75.0, 65.0);
    rt_b.frame(3.0 / 60.0);
    rt_b.pointer_up(75.0, 65.0);
    rt_b.frame(4.0 / 60.0);

    assert!(!rt_b.is_app_dragging());
    assert_eq!(rt_b.state.hovers, [
        (PayloadHoverPhase::Enter, Some((20.0, 20.0)), Some(99)),
        (PayloadHoverPhase::Over, Some((35.0, 35.0)), Some(99)),
        (PayloadHoverPhase::Leave, None, Some(99)),
    ]);
    assert_eq!(rt_b.state.drops, [(99, (35.0, 35.0))]);

    // Window A learns the drag dropped on its next frame.
    assert!(rt_a.core().has_app_drag_pending());
    rt_a.frame(4.0 / 60.0);
    assert_eq!(rt_a.state.ended, [PayloadDragOutcome::Dropped]);

    // 2. Escape pressed in Window B cancels drag started in Window A.
    rt_a.state.ended.clear();
    rt_b.state.hovers.clear();
    rt_a.pointer_down(25.0, 25.0);
    rt_a.pointer_move(50.0, 25.0);
    rt_a.frame(5.0 / 60.0);
    rt_b.pointer_move(60.0, 50.0);
    rt_b.frame(5.0 / 60.0);
    rt_b.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt_b.frame(6.0 / 60.0);
    assert!(!rt_b.is_app_dragging());
    assert_eq!(rt_b.state.hovers.last().map(|h| h.0), Some(PayloadHoverPhase::Leave));
    rt_a.frame(6.0 / 60.0);
    assert_eq!(rt_a.state.ended, [PayloadDragOutcome::Escaped]);

    // 3. Dropping Window A while dragging clears global session and clears Window B's hover.
    rt_b.state.hovers.clear();
    rt_a.pointer_down(25.0, 25.0);
    rt_a.pointer_move(50.0, 25.0);
    rt_a.frame(7.0 / 60.0);
    rt_b.pointer_move(60.0, 50.0);
    rt_b.frame(7.0 / 60.0);
    assert_eq!(rt_b.app_drag_hovered().as_deref(), Some("device"));
    drop(rt_a);
    assert!(!rt_b.is_app_dragging());
    assert!(rt_b.core().has_app_drag_pending());
    rt_b.frame(8.0 / 60.0);
    assert_eq!(rt_b.app_drag_hovered(), None);
    assert_eq!(rt_b.state.hovers.last().map(|h| h.0), Some(PayloadHoverPhase::Leave));
}

#[derive(Default)]
struct MemoDragState {
    version: u32,
    dropped_version: Option<u32>,
    dropped_card: Option<u32>,
}

fn memo_drag_view(s: &MemoDragState, _: &mut Cx<MemoDragState>) -> El {
    let v = s.version;
    // Attach app_drag and app_drop on memo placeholders so memo_reuse::same_handlers is exercised.
    let src = crate::memo::memo("memo-src", 0u32, || el().size(80.0, 40.0))
        .key("src")
        .absolute(10.0, 10.0)
        .drag_payload(CardId(v))
        .drag_preview_label(format!("v{v}"));
    let dst = crate::memo::memo("memo-dst", 0u32, || el().size(120.0, 120.0))
        .key("dst")
        .absolute(120.0, 10.0)
        .accepts_payload(|_: &MemoDragState, p| p.is::<CardId>())
        .on_payload_drop_as(move |s: &mut MemoDragState, card: &CardId, _, _| {
            s.dropped_version = Some(v);
            s.dropped_card = Some(card.0);
        });
    col().w_full().h_full().child(src).child(dst)
}

#[test]
fn memo_reuse_updates_when_app_drag_and_app_drop_handlers_change() {
    let _g = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        MemoDragState { version: 1, ..Default::default() },
        memo_drag_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Bump version without changing the memo keys (`&()`): same_handlers must notice new
    // app_drag and app_drop handlers and bypass stale memo reuse.
    rt.update(|s, _| s.version = 2);
    rt.frame(1.0 / 60.0);

    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(160.0, 40.0);
    assert_eq!(rt.active_app_drag().and_then(|d| d.preview_label().map(str::to_owned)).as_deref(), Some("v2"));
    rt.pointer_up(160.0, 40.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.dropped_version, Some(2));
    assert_eq!(rt.state.dropped_card, Some(2));
}

#[test]
fn active_drag_is_isolated_from_runtimes_on_other_threads() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(false);

    // Start drag on this thread and queue HoverMove before frame().
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    assert!(rt.is_app_dragging());

    // An unrelated Runtime on another thread performing pointer_up and Escape must neither steal
    // this thread's active drag nor have its own on_press suppressed.
    std::thread::spawn(|| {
        let mut other = board_rt(true);
        assert!(!other.is_app_dragging());
        other.pointer_down(30.0, 25.0);
        other.pointer_up(30.0, 25.0);
        other.frame(1.0 / 60.0);
        assert_eq!(other.state.clicks, 1);
        other.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        other.frame(2.0 / 60.0);
    })
    .join()
    .expect("worker thread panicked");

    // Original thread's drag and hover delivery stay intact.
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("outer"));
    rt.pointer_up(170.0, 80.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.drops, [("outer", 7, (20.0, 30.0))]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);
}

#[test]
fn release_outside_reports_desktop_pixels_and_unknown_screen_separately() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);
    rt.set_window_pixels(Some((100, 200)));

    // 1. Release outside right/bottom of the (400, 300) viewport reports desktop pixels.
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(520.0, 340.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(520.0, 340.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::ReleasedOutside { screen: Some((620, 540)) }]);
    assert_eq!(rt.state.ends[0].screen_point(), Some((620, 540)));
    assert!(rt.state.drops.is_empty());

    // 2. Negative release coordinates (monitor to the left/above) work cleanly.
    rt.state.ends.clear();
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(-250.0, -40.0);
    rt.frame(3.0 / 60.0);
    rt.pointer_up(-250.0, -40.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::ReleasedOutside { screen: Some((-150, 160)) }]);

    // 3. Release inside viewport over empty space still reports Cancelled, not ReleasedOutside.
    rt.state.ends.clear();
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(5.0, 250.0);
    rt.frame(5.0 / 60.0);
    rt.pointer_up(5.0, 250.0);
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
    assert_eq!(rt.state.ends[0].screen_point(), None);

    // 4. Without window_pixels (Wayland, web, or headless default), releasing outside still
    //    reports ReleasedOutside with screen: None so callers can distinguish it from Cancelled.
    rt.set_window_pixels(None);
    rt.state.ends.clear();
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(450.0, 50.0);
    rt.frame(7.0 / 60.0);
    rt.pointer_up(450.0, 50.0);
    rt.frame(8.0 / 60.0);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::ReleasedOutside { screen: None }]);
    assert_eq!(rt.state.ends[0].screen_point(), None);

    // 5. screen_point() helper across all outcomes.
    assert_eq!(PayloadDragOutcome::Dropped.screen_point(), None);
    assert_eq!(PayloadDragOutcome::Cancelled.screen_point(), None);
    assert_eq!(PayloadDragOutcome::Escaped.screen_point(), None);
    assert_eq!(PayloadDragOutcome::ReleasedOutside { screen: None }.screen_point(), None);
    assert_eq!(PayloadDragOutcome::ReleasedOutside { screen: Some((-12, 34)) }.screen_point(), Some((-12, 34)));
}

#[test]
fn release_outside_scales_desktop_pixels_for_hidpi_and_zoom() {
    let _g = DragTestGuard::acquire();
    // 2x HiDPI window at desktop pixels (200, 100), logical size (400, 300).
    let mut rt = Runtime::new(
        Board { allow_inner: true, offer_payload: true, ..Default::default() },
        |s: &Board, cx: &mut Cx<Board>| {
            cx.zoom(1.5);
            board_view(s, cx)
        },
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.set_window_pixels(Some((200, 100)));
    rt.frame(0.0);
    // input_scale = 2.0 * 1.5 = 3.0; zoomed viewport is (400/1.5, 300/1.5) = (266.67, 200.0).
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(300.0, -20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(300.0, -20.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.state.ends,
        [PayloadDragOutcome::ReleasedOutside { screen: Some((200 + 900, 100 - 60)) }],
    );
}

#[test]
fn pointer_leave_preserves_outside_release_point_and_clears_after_drop() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);
    rt.set_window_pixels(Some((50, 60)));

    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    assert!(rt.core().pointer_captured(), "active in-app drag holds pointer capture");

    // Drag outside the viewport and receive an OS CursorLeft before MouseInput::Released.
    rt.pointer_move(480.0, 120.0);
    rt.pointer_leave();
    assert_eq!(rt.pointer(), Some((480.0, 120.0)));
    assert_eq!(rt.core().app_drag_outside_screen_point(480.0, 120.0), Some((530, 180)));

    rt.pointer_up(480.0, 120.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::ReleasedOutside { screen: Some((530, 180)) }]);
    assert!(!rt.core().pointer_captured());
    assert_eq!(rt.pointer(), None, "releasing outside clears stale pointer position");
}

#[test]
fn cross_window_non_accepting_release_cancels_while_outside_all_windows_reports_released_outside() {
    let _g = DragTestGuard::acquire();
    let mut rt_a = Runtime::new(SourceWin::default(), source_win_view, (300.0, 200.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new(TargetWin::default(), target_win_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_a.set_window_pixels(Some((0, 0)));
    rt_b.set_window_pixels(Some((400, 0)));
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    // 1. Release inside Window B over empty space (10, 10) -> Cancelled, not ReleasedOutside.
    rt_a.pointer_down(25.0, 25.0);
    rt_a.pointer_move(410.0, 10.0);
    rt_a.frame(1.0 / 60.0);
    assert_eq!(rt_b.core().window_point_from_screen(410, 10), Some((10.0, 10.0)));
    rt_b.pointer_move(10.0, 10.0);
    rt_b.pointer_up(10.0, 10.0);
    rt_b.frame(2.0 / 60.0);
    rt_a.frame(2.0 / 60.0);
    assert_eq!(rt_a.state.ended, [PayloadDragOutcome::Cancelled]);
    assert!(rt_b.state.drops.is_empty());

    // 2. Release at (800, 150) outside both windows -> source receives ReleasedOutside with (800, 150).
    rt_a.state.ended.clear();
    rt_a.pointer_down(25.0, 25.0);
    rt_a.pointer_move(800.0, 150.0);
    rt_a.frame(3.0 / 60.0);
    assert_eq!(rt_b.core().window_point_from_screen(800, 150), None);
    rt_a.pointer_up(800.0, 150.0);
    rt_a.frame(4.0 / 60.0);
    assert_eq!(rt_a.state.ended, [PayloadDragOutcome::ReleasedOutside { screen: Some((800, 150)) }]);
}

#[test]
fn lost_release_during_outside_app_drag_cancels_instead_of_releasing_outside() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);
    rt.set_window_pixels(Some((100, 100)));

    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(500.0, 50.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_release_lost(500.0, 50.0);
    rt.frame(2.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn app_drag_screen_point_and_covered_move_or_release_suppress_local_targets() {
    let _g = DragTestGuard::acquire();
    let mut rt = board_rt(true);
    rt.set_window_pixels(Some((100, 200)));

    // 1. Start drag and hover the local "inner" target at (170, 80) inside source's viewport.
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("inner"));
    // app_drag_screen_point reports desktop pixels even INSIDE the source viewport so another
    // window lying on top of the source can claim hover and drop.
    assert_eq!(rt.core().app_drag_screen_point(170.0, 80.0), Some((270, 280)));

    // 2. Another window covers (175, 85) inside the source viewport: track_covered_app_drag_move
    //    records the latest pointer position for release while clearing local hover underneath.
    assert!(rt.core_mut().track_covered_app_drag_move(175.0, 85.0));
    assert_eq!(rt.pointer(), Some((175.0, 85.0)));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.app_drag_hovered(), None);
    assert!(rt.is_app_dragging());

    // 3. Releasing while covered by another app's window reports ReleasedOutside and never drops
    //    into the local "inner" target underneath.
    assert!(rt.core_mut().finish_covered_app_drag_release(true, Some((275, 285))));
    rt.frame(3.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.pointer(), None);
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::ReleasedOutside { screen: Some((275, 285)) }]);

    // 4. Releasing while covered by a Rune window's non-content chrome reports Cancelled without
    //    dropping into the local target underneath.
    rt.state.ends.clear();
    rt.pointer_down(30.0, 25.0);
    rt.pointer_move(170.0, 80.0);
    rt.frame(4.0 / 60.0);
    assert!(rt.core_mut().finish_covered_app_drag_release(false, None));
    rt.frame(5.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Cancelled]);
}

#[test]
fn drop_runs_before_hover_leave_and_clears_after_drop_or_cancel() {
    let _g = DragTestGuard::acquire();

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Ev {
        Enter(usize),
        Over(usize),
        Drop(Option<usize>),
        Leave,
        End(PayloadDragOutcome),
    }

    struct OrderState {
        accept: bool,
        incoming_slot: Option<usize>,
        log: Vec<Ev>,
    }

    fn slot_from_x(x: f32) -> usize {
        (x / 50.0).floor().clamp(0.0, 3.0) as usize
    }

    fn view(_: &OrderState, _: &mut Cx<OrderState>) -> El {
        el().size(400.0, 200.0)
            .child(
                el().key("src")
                    .absolute(10.0, 10.0)
                    .size(80.0, 60.0)
                    .drag_payload(CardId(1))
                    .on_payload_drag_end(|s: &mut OrderState, out, _| s.log.push(Ev::End(out))),
            )
            .child(
                el().key("dst")
                    .absolute(120.0, 40.0)
                    .size(200.0, 100.0)
                    .accepts_payload(|s: &OrderState, p| s.accept && p.is::<CardId>())
                    .on_payload_hover(|s: &mut OrderState, h, _| match h.phase() {
                        PayloadHoverPhase::Enter => {
                            let slot = slot_from_x(h.point().expect("enter point").x);
                            s.incoming_slot = Some(slot);
                            s.log.push(Ev::Enter(slot));
                        }
                        PayloadHoverPhase::Over => {
                            let slot = slot_from_x(h.point().expect("over point").x);
                            s.incoming_slot = Some(slot);
                            s.log.push(Ev::Over(slot));
                        }
                        PayloadHoverPhase::Leave => {
                            s.incoming_slot = None;
                            s.log.push(Ev::Leave);
                        }
                    })
                    .on_payload_drop_as(|s: &mut OrderState, _: &CardId, _, _| {
                        s.log.push(Ev::Drop(s.incoming_slot));
                    }),
            )
    }

    let mut rt = Runtime::new(
        OrderState { accept: true, incoming_slot: None, log: Vec::new() },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Same-window mouse drop: Enter -> Over -> Drop(Some(slot)) -> Leave -> End(Dropped).
    rt.pointer_down(30.0, 30.0);
    rt.pointer_move(140.0, 80.0); // local x = 20 -> slot 0
    rt.frame(1.0 / 60.0);
    rt.pointer_move(240.0, 80.0); // local x = 120 -> slot 2
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.incoming_slot, Some(2));
    rt.pointer_up(240.0, 80.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(
        rt.state.log,
        [Ev::Enter(0), Ev::Over(2), Ev::Drop(Some(2)), Ev::Leave, Ev::End(PayloadDragOutcome::Dropped)]
    );
    assert_eq!(rt.state.incoming_slot, None, "terminal Leave must clear hover state after drop");
    assert_eq!(rt.app_drag_hovered(), None);

    // 2. Same-frame pointer_move + pointer_up over already-hovered target keeps active slot.
    rt.state.log.clear();
    rt.pointer_down(30.0, 30.0);
    rt.pointer_move(190.0, 80.0); // local x = 70 -> slot 1
    rt.frame(4.0 / 60.0);
    rt.pointer_move(195.0, 80.0);
    rt.pointer_up(195.0, 80.0);
    rt.frame(5.0 / 60.0);
    assert_eq!(
        rt.state.log,
        [Ev::Enter(1), Ev::Drop(Some(1)), Ev::Leave, Ev::End(PayloadDragOutcome::Dropped)]
    );
    assert_eq!(rt.state.incoming_slot, None);

    // 3. Declined drop (accepts_payload turns false before release): Leave fires, no Drop.
    rt.state.log.clear();
    rt.pointer_down(30.0, 30.0);
    rt.pointer_move(240.0, 80.0);
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.incoming_slot, Some(2));
    rt.state.accept = false;
    rt.pointer_up(240.0, 80.0);
    rt.frame(7.0 / 60.0);
    assert_eq!(rt.state.log, [Ev::Enter(2), Ev::Leave, Ev::End(PayloadDragOutcome::Cancelled)]);
    assert_eq!(rt.state.incoming_slot, None);
    rt.state.accept = true;

    // 4. Outside release while hovered: Leave fires, no Drop, ReleasedOutside.
    rt.state.log.clear();
    rt.pointer_down(30.0, 30.0);
    rt.pointer_move(290.0, 80.0); // local x = 170 -> slot 3
    rt.frame(8.0 / 60.0);
    assert_eq!(rt.state.incoming_slot, Some(3));
    rt.pointer_up(500.0, 80.0);
    rt.frame(9.0 / 60.0);
    assert_eq!(
        rt.state.log,
        [Ev::Enter(3), Ev::Leave, Ev::End(PayloadDragOutcome::ReleasedOutside { screen: None })]
    );
    assert_eq!(rt.state.incoming_slot, None);

    // 5. Escape cancellation while hovered: Leave fires, no Drop, Escaped.
    rt.state.log.clear();
    rt.pointer_down(30.0, 30.0);
    rt.pointer_move(190.0, 80.0);
    rt.frame(10.0 / 60.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.pointer_up(190.0, 80.0);
    rt.frame(11.0 / 60.0);
    assert_eq!(rt.state.log, [Ev::Enter(1), Ev::Leave, Ev::End(PayloadDragOutcome::Escaped)]);
    assert_eq!(rt.state.incoming_slot, None);

    // 6. Cross-window drop: Window B observes Drop(Some(slot)) before Leave; Window A gets End.
    let mut rt_a = Runtime::new(SourceWin::default(), source_win_view, (300.0, 200.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new(
        OrderState { accept: true, incoming_slot: None, log: Vec::new() },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);
    rt_b.frame(0.0);
    rt_a.pointer_down(30.0, 30.0);
    rt_a.pointer_move(60.0, 30.0);
    rt_a.frame(1.0 / 60.0);
    rt_a.pointer_leave();
    rt_b.pointer_move(140.0, 80.0); // slot 0
    rt_b.frame(1.0 / 60.0);
    rt_b.pointer_move(290.0, 80.0); // slot 3
    rt_b.frame(2.0 / 60.0);
    rt_b.pointer_up(290.0, 80.0);
    rt_b.frame(3.0 / 60.0);
    rt_a.frame(3.0 / 60.0);
    assert_eq!(rt_b.state.log, [Ev::Enter(0), Ev::Over(3), Ev::Drop(Some(3)), Ev::Leave]);
    assert_eq!(rt_b.state.incoming_slot, None);
    assert_eq!(rt_a.state.ended, [PayloadDragOutcome::Dropped]);
}
