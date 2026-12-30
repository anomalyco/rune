use super::*;
use crate::app_drag::{
    DragPayload, PayloadDragOutcome, alloc_drag_id, alloc_window_id, reset_global_for_test,
};
use crate::{Cx, DragItem, DragOutcome, El, Env, PromisedFile, Runtime, Tx, col, el};

struct Guard;

impl Guard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DocId(u32);

#[derive(Default)]
struct DualApp {
    offer_payload: bool,
    offer_drag_out: bool,
    mount_source: bool,
    handoff_on_export_hover: bool,
    cancel_with_handoff: bool,
    drag_out_calls: std::cell::Cell<u32>,
    presses: u32,
    log: Vec<String>,
    payload_ends: Vec<PayloadDragOutcome>,
    drag_out_ends: Vec<DragOutcome>,
    drops: Vec<u32>,
}

impl DualApp {
    fn dual() -> Self {
        Self {
            offer_payload: true,
            offer_drag_out: true,
            mount_source: true,
            ..Self::default()
        }
    }
}

fn dual_view(s: &DualApp, _: &mut Cx<DualApp>) -> El {
    let mut root = col().w_full().h_full();
    if s.mount_source {
        let src = el()
            .key("doc")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .on_press(|st: &mut DualApp| st.presses += 1)
            .on_drag_payload(|st: &DualApp| st.offer_payload.then(|| DragPayload::new(DocId(7))))
            .drag_preview_label("Doc #7")
            .on_payload_drag_start(|st: &mut DualApp, p, _| {
                if let Some(id) = p.downcast_ref::<DocId>() {
                    st.log.push(format!("app-start {}", id.0));
                }
            })
            .on_payload_drag_end(|st: &mut DualApp, o, _| {
                st.payload_ends.push(o);
                st.log.push(format!("app-end {o:?}"));
            })
            .drag_out(|st: &DualApp| {
                st.drag_out_calls.set(st.drag_out_calls.get() + 1);
                st.offer_drag_out.then(|| {
                    DragItem::new().promised_file(PromisedFile::bytes("doc.txt", || Ok(b"hi".to_vec())))
                })
            })
            .on_drag_start(|st: &mut DualApp, _| {
                st.log.push("os-start".into());
            })
            .on_drag_end(|st: &mut DualApp, o, _| {
                st.drag_out_ends.push(o);
                st.log.push(format!("os-end {o:?}"));
            });
        root = root.child(src);
    }
    root = root.child(
        el().key("folder")
            .absolute(100.0, 10.0)
            .size(80.0, 80.0)
            .accepts_payload(|_: &DualApp, p| p.is::<DocId>())
            .on_payload_hover(|st: &mut DualApp, h, tx| {
                st.log.push(format!("hover {:?}", h.phase()));
                if st.handoff_on_export_hover && h.entered() {
                    tx.handoff_drag_out(DragItem::new().text("exported"));
                    if st.cancel_with_handoff {
                        tx.cancel_pointer();
                    }
                }
            })
            .on_payload_drop_as(|st: &mut DualApp, doc: &DocId, _, _| {
                st.drops.push(doc.0);
                st.log.push(format!("drop {}", doc.0));
            }),
    );
    root
}

#[test]
fn el_and_tx_sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew to {} (limit 400)",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn state_machine_handoff_transitions_cleanly_once() {
    let mut phase = AppDragPhase::Idle;
    let win = alloc_window_id();
    let id = alloc_drag_id();

    // Pending + Handoff -> Idle with no effects.
    assert!(
        step_app_drag(&mut phase, AppDragEvent::Arm {
            path: "doc".into(),
            origin: (10.0, 10.0),
            threshold: 4.0,
        })
        .into_iter()
        .next()
        .is_none()
    );
    assert!(step_app_drag(&mut phase, AppDragEvent::Handoff).into_iter().next().is_none());
    assert!(matches!(phase, AppDragPhase::Idle));

    // Dragging + Handoff -> Idle + Finish(HandedOff), and a second Handoff is a no-op.
    assert!(
        step_app_drag(&mut phase, AppDragEvent::Arm {
            path: "doc".into(),
            origin: (10.0, 10.0),
            threshold: 4.0,
        })
        .into_iter()
        .next()
        .is_none()
    );
    let started: Vec<_> = step_app_drag(&mut phase, AppDragEvent::Started {
        id,
        payload: DragPayload::new(DocId(1)),
        source_window: win,
    })
    .into_iter()
    .collect();
    assert_eq!(started.len(), 1);
    let eff: Vec<_> = step_app_drag(&mut phase, AppDragEvent::Handoff).into_iter().collect();
    assert!(matches!(
        eff.as_slice(),
        [AppDragEffect::Finish { id: done, outcome: PayloadDragOutcome::HandedOff, .. }] if *done == id
    ));
    assert!(matches!(phase, AppDragPhase::Idle));
    assert!(step_app_drag(&mut phase, AppDragEvent::Handoff).into_iter().next().is_none());
    assert!(step_app_drag(&mut phase, AppDragEvent::Release).into_iter().next().is_none());

    assert!(PayloadDragOutcome::HandedOff.handed_off());
    assert_eq!(PayloadDragOutcome::HandedOff.screen_point(), None);
    assert!(!PayloadDragOutcome::Dropped.handed_off());
    assert!(!PayloadDragOutcome::Cancelled.handed_off());
    assert!(!PayloadDragOutcome::Escaped.handed_off());
}

#[test]
fn dual_element_drops_in_app_without_evaluating_drag_out_or_promised_files() {
    let _g = Guard::acquire();
    let mut rt = Runtime::new(DualApp::dual(), dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Click before threshold still runs on_press.
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(26.0, 25.0);
    rt.pointer_up(26.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.drag_out_calls.get(), 0);

    // Drag inside window onto folder target stays purely in-app.
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(120.0, 30.0);
    assert!(rt.take_drag_out().is_none());
    assert!(rt.is_app_dragging());
    assert!(rt.active_app_drag().is_some_and(|info| info.can_drag_out()));
    rt.frame(2.0 / 60.0);
    assert!(rt.app_drag_preview_rect().is_some());
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("folder"));

    rt.pointer_up(120.0, 30.0);
    rt.frame(3.0 / 60.0);

    assert!(!rt.is_app_dragging());
    assert!(rt.take_drag_out().is_none());
    assert_eq!(rt.state.drag_out_calls.get(), 0, "drag_out closure must not run for in-app drop");
    assert_eq!(rt.state.drops, [7]);
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::Dropped]);
    assert!(rt.state.drag_out_ends.is_empty());
    assert_eq!(
        rt.state.log,
        ["app-start 7", "hover Enter", "drop 7", "hover Leave", "app-end Dropped"]
    );
}

#[test]
fn dual_element_hands_off_to_os_drag_out_when_leaving_window_and_clears_ghost() {
    let _g = Guard::acquire();
    let mut rt = Runtime::new(DualApp::dual(), dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Start drag at (25, 25) on element at [10, 10, 80, 40] -> grab offset [15, 15].
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(120.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert!(rt.app_drag_preview_rect().is_some());
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("folder"));

    // Leave window bounds -> automatic handoff to OS drag_out.
    rt.pointer_move(240.0, 50.0);
    assert!(!rt.is_app_dragging(), "in-app session must end immediately on handoff");
    assert!(rt.active_app_drag().is_none());
    assert!(!rt.pointer_captured());

    let start = rt.take_drag_out().expect("OS drag-out armed on window exit");
    assert_eq!(start.item.promises().len(), 1);
    assert_eq!(start.press, (240.0, 50.0));
    assert_eq!(start.rect, [10.0, 10.0, 80.0, 40.0], "rect stays on source for GPU snapshot crop");
    assert_eq!(
        start.bounds,
        [225.0, 35.0, 80.0, 40.0],
        "bounds preserves original grab offset [15, 15] under handoff point (240, 50)"
    );

    // Frame clears ghost preview, fires Leave -> HandedOff -> on_drag_start in order.
    rt.frame(2.0 / 60.0);
    assert!(rt.app_drag_preview_rect().is_none(), "in-app ghost must be gone after handoff");
    assert!(rt.app_drag_hovered().is_none());
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::HandedOff]);
    assert_eq!(
        rt.state.log,
        ["app-start 7", "hover Enter", "hover Leave", "app-end HandedOff", "os-start"]
    );

    // OS drag completes with Copied.
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Copied));
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.drag_out_ends, [DragOutcome::Copied]);
    assert_eq!(rt.state.log.last().map(String::as_str), Some("os-end Copied"));
}

#[test]
fn dual_element_falls_back_to_drag_out_when_payload_returns_none() {
    let _g = Guard::acquire();
    let mut state = DualApp::dual();
    state.offer_payload = false;
    let mut rt = Runtime::new(state, dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(50.0, 25.0);
    assert!(!rt.is_app_dragging());
    let start = rt.take_drag_out().expect("falls back immediately to OS drag_out");
    assert_eq!(start.item.promises().len(), 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.payload_ends.is_empty());
    assert_eq!(rt.state.log, ["os-start"]);

    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Moved));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.drag_out_ends, [DragOutcome::Moved]);
}

#[test]
fn dual_element_stays_a_press_when_both_handlers_return_none() {
    let _g = Guard::acquire();
    let mut state = DualApp::dual();
    state.offer_payload = false;
    state.offer_drag_out = false;
    let mut rt = Runtime::new(state, dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(50.0, 25.0);
    assert!(!rt.is_app_dragging());
    assert!(rt.take_drag_out().is_none());
    assert!(rt.pointer_captured());

    rt.pointer_up(30.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, 1);
    assert!(rt.state.log.is_empty());
}

#[test]
fn declined_drag_out_on_exit_keeps_in_app_drag_alive_and_rearms_on_reentry() {
    let _g = Guard::acquire();
    let mut state = DualApp::dual();
    state.offer_drag_out = false;
    let mut rt = Runtime::new(state, dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_window_pixels(Some((100, 100)));
    rt.frame(0.0);

    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());

    // Leave window while drag_out returns None: stays in-app, evaluated once while outside.
    rt.pointer_move(230.0, 25.0);
    rt.pointer_move(250.0, 25.0);
    assert!(rt.is_app_dragging());
    assert!(rt.take_drag_out().is_none());
    assert_eq!(rt.state.drag_out_calls.get(), 1, "must not re-invoke drag_out per outside pixel");

    // Re-enter window -> re-arms outside check; enable drag_out and exit again -> hands off.
    rt.pointer_move(60.0, 25.0);
    rt.state.offer_drag_out = true;
    rt.pointer_move(260.0, 30.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.drag_out_calls.get(), 2);
    let start = rt.take_drag_out().expect("hands off on second exit");
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::NotAccepted));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::HandedOff]);
    assert_eq!(rt.state.drag_out_ends, [DragOutcome::NotAccepted]);

    // If drag_out keeps returning None and user releases outside -> ReleasedOutside.
    rt.state.offer_drag_out = false;
    rt.state.payload_ends.clear();
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    rt.pointer_move(260.0, 40.0);
    rt.pointer_up(260.0, 40.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::ReleasedOutside { screen: Some((360, 140)) }]);
}

#[test]
fn unmounted_dual_source_still_hands_off_and_delivers_drag_start_and_end() {
    let _g = Guard::acquire();
    let mut rt = Runtime::new(DualApp::dual(), dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());

    // Source unmounts mid-drag (e.g. scrolled out of a virtual list).
    rt.update(|s, _| s.mount_source = false);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("doc").is_none());

    // Leaving window still hands off using captured fallback closures.
    rt.pointer_move(250.0, 40.0);
    let start = rt.take_drag_out().expect("fallback drag_out hands off after unmount");
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Copied));
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::HandedOff]);
    assert_eq!(rt.state.drag_out_ends, [DragOutcome::Copied]);
    assert_eq!(rt.state.log, ["app-start 7", "app-end HandedOff", "os-start", "os-end Copied"]);
}

#[test]
fn host_without_os_drag_keeps_dual_element_purely_in_app() {
    let _g = Guard::acquire();
    let mut rt = Runtime::new(DualApp::dual(), dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_os_drag(false);
    rt.frame(0.0);

    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    assert!(rt.is_app_dragging());
    assert!(rt.active_app_drag().is_some_and(|info| !info.can_drag_out()));
    rt.pointer_move(250.0, 25.0);
    assert!(rt.is_app_dragging(), "no OS drag support -> stays in-app");
    assert!(rt.take_drag_out().is_none());
    assert_eq!(rt.state.drag_out_calls.get(), 0);
}

#[test]
fn tx_handoff_drag_out_from_hover_and_update_works_and_respects_cancel_pointer() {
    let _g = Guard::acquire();
    let mut state = DualApp::dual();
    state.handoff_on_export_hover = true;
    let mut rt = Runtime::new(state, dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Explicit handoff from on_payload_hover clears ghost in the same frame and arms drag_out.
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(120.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(rt.app_drag_preview_rect().is_none());
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::HandedOff]);
    let start = rt.take_drag_out().expect("explicit handoff armed drag_out");
    assert_eq!(start.item.plain_text(), Some("exported"));
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Copied));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.drag_out_ends, [DragOutcome::Copied]);
    assert_eq!(
        rt.state.log,
        ["app-start 7", "hover Enter", "hover Leave", "app-end HandedOff", "os-start", "os-end Copied"]
    );

    // 2. If both handoff_drag_out and cancel_pointer are called, cancel_pointer wins.
    rt.state.log.clear();
    rt.state.payload_ends.clear();
    rt.state.cancel_with_handoff = true;
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(120.0, 30.0);
    rt.frame(3.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(rt.take_drag_out().is_none());
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::Cancelled]);

    // 3. Explicit handoff from Runtime::update works, and empty/idle handoffs are no-ops.
    rt.state.handoff_on_export_hover = false;
    rt.state.cancel_with_handoff = false;
    rt.state.payload_ends.clear();
    rt.update(|_, tx| tx.handoff_drag_out(DragItem::new().text("idle")));
    assert!(rt.take_drag_out().is_none());
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    rt.update(|_, tx| tx.handoff_drag_out(DragItem::new()));
    assert!(rt.is_app_dragging(), "empty DragItem is a no-op");
    rt.update(|_, tx| tx.handoff_drag_out(DragItem::new().text("via-update")));
    assert!(!rt.is_app_dragging());
    let start = rt.take_drag_out().expect("handoff via update");
    assert_eq!(start.item.plain_text(), Some("via-update"));
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::HandedOff]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn snapshot_alignment_preserves_grab_offset_on_handoff() {
    let mut img = crate::DragImage::rgba(2, 2, &[255; 16]).unwrap().size(80.0, 40.0);
    // Simulate GPU snapshot placement at source rect [10, 10, 80, 40].
    let rect = [10.0, 10.0, 80.0, 40.0];
    let handoff_bounds = [225.0, 35.0, 80.0, 40.0];
    let handoff_press = (240.0, 50.0);
    // Non-At placement stays untouched (Pointer centers on press).
    img.align_snapshot_to_bounds(rect, handoff_bounds, handoff_press);
    assert_eq!(img.frame(handoff_bounds, handoff_press, (80.0, 40.0)), [200.0, 30.0, 80.0, 40.0]);
}

fn node_path_ptr<S>(rt: &Runtime<S>, key: &str) -> *const u8 {
    rt.tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node with key")
        .path
        .as_str()
        .as_ptr()
}

#[test]
fn hover_hit_pressing_observer_and_app_drag_share_node_path() {
    use crate::runtime::input::action::Action;
    use crate::runtime::input::capture::Press;
    use crate::runtime::types::NodePath;

    // 1. `AppDrag` state machine shares `NodePath` across Arm, Move, Started, and Escape.
    let src = NodePath::from("root/card");
    let src_ptr = src.as_str().as_ptr();
    let mut phase = AppDragPhase::Idle;
    let win = alloc_window_id();
    let id = alloc_drag_id();
    let payload = DragPayload::new(DocId(1));

    assert!(
        step_app_drag(
            &mut phase,
            AppDragEvent::Arm {
                path: src,
                origin: (10.0, 10.0),
                threshold: 6.0
            }
        )
        .into_iter()
        .next()
        .is_none()
    );
    assert!(
        matches!(&phase, AppDragPhase::Pending { path, .. } if path.as_str().as_ptr() == src_ptr)
    );
    assert!(
        step_app_drag(&mut phase, AppDragEvent::Move { at: (12.0, 10.0) })
            .into_iter()
            .next()
            .is_none()
    );
    let move_eff: Vec<_> = step_app_drag(&mut phase, AppDragEvent::Move { at: (20.0, 10.0) })
        .into_iter()
        .collect();
    assert!(matches!(
        move_eff.as_slice(),
        [AppDragEffect::RequestStart { path }] if path.as_str().as_ptr() == src_ptr
    ));
    assert!(
        matches!(&phase, AppDragPhase::Pending { path, .. } if path.as_str().as_ptr() == src_ptr)
    );
    let start_eff: Vec<_> = step_app_drag(
        &mut phase,
        AppDragEvent::Started {
            id,
            payload,
            source_window: win,
        },
    )
    .into_iter()
    .collect();
    assert!(matches!(
        start_eff.as_slice(),
        [AppDragEffect::NotifyStart { source_path, .. }] if source_path.as_str().as_ptr() == src_ptr
    ));
    assert!(matches!(
        &phase,
        AppDragPhase::Dragging { source_path, .. } if source_path.as_str().as_ptr() == src_ptr
    ));
    let end_eff: Vec<_> = step_app_drag(&mut phase, AppDragEvent::Escape)
        .into_iter()
        .collect();
    assert!(matches!(
        end_eff.as_slice(),
        [AppDragEffect::Finish { source_path, outcome: PayloadDragOutcome::Escaped, .. }]
            if source_path.as_str().as_ptr() == src_ptr
    ));

    // 2. `hover_hit`, `PressingObserver`, and `FirstClick` share `Node::path`.
    #[derive(Default)]
    struct HoverState {
        presses: u32,
        doubles: u32,
        pressing: Vec<bool>,
    }

    fn hover_view(_: &HoverState, _: &mut Cx<HoverState>) -> El {
        col()
            .w_full()
            .h_full()
            .child(
                el().key("a")
                    .absolute(10.0, 10.0)
                    .size(80.0, 40.0)
                    .on_press(|s: &mut HoverState| s.presses += 1)
                    .on_double_press(|s: &mut HoverState| s.doubles += 1)
                    .on_pressing_change(|s: &mut HoverState, p, _| s.pressing.push(p)),
            )
            .child(
                el().key("b")
                    .absolute(100.0, 10.0)
                    .size(80.0, 40.0)
                    .on_press(|s: &mut HoverState| s.presses += 1),
            )
    }

    let mut rt = Runtime::new(
        HoverState::default(),
        hover_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let a_ptr = node_path_ptr(&rt, "a");
    let b_ptr = node_path_ptr(&rt, "b");
    let (ax, ay) = rt.find("a").unwrap();
    let (bx, by) = rt.find("b").unwrap();

    rt.pointer_move(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.pointer.hover_hit.as_ref().map(|p| p.as_str().as_ptr()),
        Some(a_ptr)
    );
    rt.pointer_move(bx, by);
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.pointer.hover_hit.as_ref().map(|p| p.as_str().as_ptr()),
        Some(b_ptr)
    );
    rt.pointer_leave();
    rt.frame(3.0 / 60.0);
    assert!(rt.pointer.hover_hit.is_none());
    rt.pointer_move(ax, ay);
    rt.frame(4.0 / 60.0);
    assert_eq!(
        rt.pointer.hover_hit.as_ref().map(|p| p.as_str().as_ptr()),
        Some(a_ptr)
    );

    rt.pointer_down(ax, ay);
    assert_eq!(
        rt.pointer
            .pressing_observer
            .as_deref()
            .map(|o| o.path.as_str().as_ptr()),
        Some(a_ptr)
    );
    let down_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::PressingChange(p, true, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(down_ptr, Some(a_ptr));
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.pressing, [true]);

    rt.pointer_up(ax, ay);
    assert!(matches!(
        &rt.pointer.press,
        Press::Up { first: Some(f) } if f.path.as_str().as_ptr() == a_ptr
    ));
    let up_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::PressingChange(p, false, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(up_ptr, Some(a_ptr));
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.state.doubles, 0);
    assert_eq!(rt.state.pressing, [true, false]);

    // 3. Live runtime `AppDragPhase` and `HoveredAppDrop` share `Node::path`.
    let _g = Guard::acquire();
    let mut drag_rt = Runtime::new(
        DualApp::dual(),
        dual_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    drag_rt.frame(0.0);
    let doc_ptr = node_path_ptr(&drag_rt, "doc");
    let folder_ptr = node_path_ptr(&drag_rt, "folder");
    drag_rt.pointer_down(25.0, 25.0);
    assert!(matches!(
        &drag_rt.pointer.app_drag.phase,
        AppDragPhase::Pending { path, .. } if path.as_str().as_ptr() == doc_ptr
    ));
    drag_rt.pointer_move(120.0, 30.0);
    assert!(matches!(
        &drag_rt.pointer.app_drag.phase,
        AppDragPhase::Dragging { source_path, .. } if source_path.as_str().as_ptr() == doc_ptr
    ));
    drag_rt.frame(1.0 / 60.0);
    assert_eq!(
        drag_rt
            .pointer
            .app_drag
            .hovered_path()
            .map(|p| p.as_str().as_ptr()),
        Some(folder_ptr)
    );
    drag_rt.pointer_up(120.0, 30.0);
    drag_rt.frame(2.0 / 60.0);
    assert!(matches!(drag_rt.pointer.app_drag.phase, AppDragPhase::Idle));
    assert!(!drag_rt.pointer.app_drag.has_hover());
}

#[test]
fn hovered_hover_gone_and_app_drag_actions_share_node_path() {
    use std::rc::Rc;

    use crate::runtime::input::action::Action;
    use crate::runtime::types::NodePath;

    // 1. `PointerState::hovered` shares `Node::path` across moves and clears on leave.
    fn hover_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w_full()
            .h_full()
            .child(
                el().key("a")
                    .absolute(10.0, 10.0)
                    .size(80.0, 40.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                el().key("b")
                    .absolute(100.0, 10.0)
                    .size(80.0, 40.0)
                    .on_press(|_: &mut ()| {}),
            )
    }

    let mut rt = Runtime::new((), hover_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let a_ptr = node_path_ptr(&rt, "a");
    let b_ptr = node_path_ptr(&rt, "b");
    let (ax, ay) = rt.find("a").unwrap();
    let (bx, by) = rt.find("b").unwrap();

    rt.pointer_move(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.pointer.hovered.as_ref().map(|p| p.as_str().as_ptr()),
        Some(a_ptr)
    );
    rt.pointer_move(bx, by);
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.pointer.hovered.as_ref().map(|p| p.as_str().as_ptr()),
        Some(b_ptr)
    );
    rt.pointer_leave();
    rt.frame(3.0 / 60.0);
    assert!(rt.pointer.hovered.is_none());

    // 2. `hover_gone` retains a shared `NodePath` handle and delivers leave on unmount.
    let gone_path = NodePath::from("root/gone");
    let gone_ptr = gone_path.as_str().as_ptr();
    let cb: crate::el::WindowFocusFn = Rc::new(|_, _, _| {});
    rt.pointer.push_hover_gone(gone_path.clone(), cb);
    assert_eq!(gone_path.strong_count(), 2);
    assert!(rt.pointer.take_hover_gone("root/other").is_none());
    let taken = rt.pointer.take_hover_gone("root/gone");
    assert!(taken.is_some());
    assert_eq!(gone_path.strong_count(), 1);
    assert_eq!(gone_path.as_str().as_ptr(), gone_ptr);

    struct PruneState {
        mounted: bool,
        changes: Vec<bool>,
    }

    fn prune_view(s: &PruneState, _: &mut Cx<PruneState>) -> El {
        let mut root = col().w_full().h_full();
        if s.mounted {
            root = root.child(
                el().key("gone")
                    .absolute(10.0, 10.0)
                    .size(80.0, 40.0)
                    .on_hover_change(|st: &mut PruneState, inside, _| st.changes.push(inside)),
            );
        }
        root
    }

    let mut prune_rt = Runtime::new(
        PruneState { mounted: true, changes: Vec::new() },
        prune_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    prune_rt.frame(0.0);
    prune_rt.pointer_move(25.0, 25.0);
    prune_rt.frame(1.0 / 60.0);
    assert_eq!(prune_rt.state.changes, [true]);
    prune_rt.update(|s, _| s.mounted = false);
    prune_rt.frame(2.0 / 60.0);
    prune_rt.frame(3.0 / 60.0);
    assert_eq!(prune_rt.state.changes, [true, false]);

    // 3. `AppDragAction::{Start, Drop, End}` carry the source node's shared `NodePath`.
    let _g = Guard::acquire();
    let mut drag_rt = Runtime::new(
        DualApp::dual(),
        dual_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    drag_rt.frame(0.0);
    let doc_ptr = node_path_ptr(&drag_rt, "doc");
    drag_rt.pointer_down(25.0, 25.0);
    drag_rt.pointer_move(120.0, 30.0);
    assert!(drag_rt.frame.queue.iter().any(|a| matches!(
        a,
        Action::AppDrag(ev) if matches!(
            &**ev,
            AppDragAction::Start { path, .. } if path.as_str().as_ptr() == doc_ptr
        )
    )));
    drag_rt.frame(1.0 / 60.0);
    drag_rt.pointer_up(120.0, 30.0);
    assert!(drag_rt.frame.queue.iter().any(|a| matches!(
        a,
        Action::AppDrag(ev) if matches!(
            &**ev,
            AppDragAction::Drop { source_path, .. } if source_path.as_str().as_ptr() == doc_ptr
        )
    )));
    drag_rt.frame(2.0 / 60.0);
    assert_eq!(drag_rt.state.drops, [7]);
    assert_eq!(drag_rt.state.payload_ends, [PayloadDragOutcome::Dropped]);

    let doc_ptr = node_path_ptr(&drag_rt, "doc");
    drag_rt.pointer_down(25.0, 25.0);
    drag_rt.pointer_move(120.0, 30.0);
    drag_rt.frame(3.0 / 60.0);
    assert!(drag_rt.core_mut().cancel_app_drag_with(true));
    assert!(drag_rt.frame.queue.iter().any(|a| matches!(
        a,
        Action::AppDrag(ev) if matches!(
            &**ev,
            AppDragAction::End { path, outcome: PayloadDragOutcome::Escaped }
                if path.as_str().as_ptr() == doc_ptr
        )
    )));
    drag_rt.pointer_up(120.0, 30.0);
    drag_rt.frame(4.0 / 60.0);
    assert_eq!(
        drag_rt.state.payload_ends,
        [PayloadDragOutcome::Dropped, PayloadDragOutcome::Escaped]
    );
}

#[test]
fn peek_app_drag_out_item_keeps_in_app_drag_alive_and_external_drop_delivers_outcomes() {
    let _g = Guard::acquire();
    let mut rt = Runtime::new(DualApp::dual(), dual_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Idle returns None without calling drag_out.
    assert!(rt.peek_app_drag_out_item().is_none());
    assert_eq!(rt.state.drag_out_calls.get(), 0);

    // Active dual drag peeks the item without ending the drag or queuing drag_out_request.
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(120.0, 30.0);
    let peeked = rt.peek_app_drag_out_item().expect("dual drag_out item");
    assert_eq!(peeked.promises().len(), 1);
    assert_eq!(rt.state.drag_out_calls.get(), 1);
    assert!(rt.is_app_dragging());
    assert!(rt.take_drag_out().is_none());

    // Subsequent in-app drop still succeeds cleanly without firing on_drag_end.
    rt.pointer_up(120.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drops, [7]);
    assert_eq!(rt.state.payload_ends, [PayloadDragOutcome::Dropped]);
    assert!(rt.state.drag_out_ends.is_empty());

    // Declining drag_out or disabled os_drag returns None.
    rt.state.offer_drag_out = false;
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    assert!(rt.peek_app_drag_out_item().is_none());
    rt.state.offer_drag_out = true;
    rt.set_os_drag(false);
    assert!(rt.peek_app_drag_out_item().is_none());
    rt.set_os_drag(true);

    // External drop concludes with HandedOff + on_drag_end(Copied) and is idempotent.
    rt.state.log.clear();
    assert!(rt.core_mut().finish_app_drag_external_drop(DragOutcome::Copied));
    assert!(!rt.core_mut().finish_app_drag_external_drop(DragOutcome::Moved));
    assert!(!rt.is_app_dragging());
    assert!(rt.take_drag_out().is_none());
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.state.payload_ends,
        [PayloadDragOutcome::Dropped, PayloadDragOutcome::HandedOff]
    );
    assert_eq!(rt.state.drag_out_ends, [DragOutcome::Copied]);
    assert!(!rt.state.log.iter().any(|entry| entry == "os-start"));

    // Unmounting the source mid-drag still delivers on_drag_end via HandoffFallbacks.
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(60.0, 25.0);
    rt.frame(3.0 / 60.0);
    rt.state.mount_source = false;
    rt.frame(4.0 / 60.0);
    assert!(rt.peek_app_drag_out_item().is_some());
    assert!(rt.core_mut().finish_app_drag_external_drop(DragOutcome::Moved));
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.drag_out_ends, [DragOutcome::Copied, DragOutcome::Moved]);
}
