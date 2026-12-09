use std::cell::RefCell;
use std::rc::Rc;

use winit::dpi::PhysicalPosition;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::{
    AppDragScreenPoint, DragRouteEvent, DragRouteOutcome, DragTarget, DragTargetCandidate,
    FocusOrder, OsTopWindow, drag_target_visible, resolve_drag_target, route_cross_window_app_drag,
};
use crate::window::{AnyHost, WakeEvent};

fn candidate(
    slot: usize,
    native_id: Option<u64>,
    visible: bool,
    always_on_top: bool,
    contains_point: bool,
) -> DragTargetCandidate {
    DragTargetCandidate { slot, native_id, visible, always_on_top, contains_point }
}

#[test]
fn os_z_order_picks_frontmost_window_regardless_of_slot_or_focus_order() {
    // Main window in slot 0 (focused earlier, native 10) and smaller window in slot 1 (native 20)
    // both contain the point; OS reports slot 1 on top even if focus_order lists slot 0 first.
    let candidates = [
        candidate(0, Some(10), true, false, true),
        candidate(1, Some(20), true, false, true),
    ];
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Window(20), &[0, 1]),
        DragTarget::Window(1),
    );
    // Reversed stacking: OS reports slot 0 on top.
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Window(10), &[1, 0]),
        DragTarget::Window(0),
    );
}

#[test]
fn os_z_order_distinguishes_own_window_chrome_from_external_window_and_desktop() {
    // Window 1 lies over Window 0; pointer is on Window 1's titlebar (contains_point = false)
    // while geometrically inside Window 0's content (contains_point = true).
    let candidates = [
        candidate(0, Some(10), true, false, true),
        candidate(1, Some(20), true, false, false),
    ];
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Window(20), &[1, 0]),
        DragTarget::OwnWindowChrome,
    );
    // Another application's window (native 999) covers both Rune windows -> Outside (never drop through).
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Window(999), &[1, 0]),
        DragTarget::Outside,
    );
    // Bare desktop / off-screen -> Outside.
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::None, &[1, 0]),
        DragTarget::Outside,
    );
}

#[test]
fn os_z_order_ignores_hidden_or_minimized_candidate_matching_id() {
    let candidates = [
        candidate(0, Some(10), true, false, true),
        candidate(1, Some(20), false, false, true),
    ];
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Window(20), &[1, 0]),
        DragTarget::Outside,
    );
}

#[test]
fn focus_order_fallback_picks_frontmost_visible_stacked_window() {
    // Three overlapping windows: slot 0 (oldest), slot 1 (middle), slot 2 (newest).
    let candidates = [
        candidate(0, None, true, false, true),
        candidate(1, None, true, false, true),
        candidate(2, None, true, false, true),
    ];
    let mut order = FocusOrder::default();
    order.promote(0);
    order.promote(1);
    order.promote(2);
    // Most recently opened (slot 2) wins over main window in slot 0.
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Unsupported, order.slots()),
        DragTarget::Window(2),
    );
    // Focusing slot 1 raises it above slot 2 while keeping slot 2 above slot 0.
    order.promote(1);
    assert_eq!(order.slots(), &[1, 2, 0]);
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Unsupported, order.slots()),
        DragTarget::Window(1),
    );
    // Promoting an already-frontmost slot is a no-op.
    order.promote(1);
    assert_eq!(order.slots(), &[1, 2, 0]);
}

#[test]
fn focus_order_fallback_skips_hidden_minimized_and_non_containing_windows() {
    let mut order = FocusOrder::default();
    order.promote(0);
    order.promote(1);
    order.promote(2);
    // Frontmost slot 2 is hidden/minimized (visible = false); slot 1 does not contain the point;
    // visible slot 0 behind them wins.
    let candidates = [
        candidate(0, None, true, false, true),
        candidate(1, None, true, false, false),
        candidate(2, None, false, false, true),
    ];
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Unsupported, order.slots()),
        DragTarget::Window(0),
    );
    // If every containing window is hidden/minimized, result is Outside.
    let all_hidden = [
        candidate(0, None, false, false, true),
        candidate(2, None, false, false, true),
    ];
    assert_eq!(
        resolve_drag_target(&all_hidden, OsTopWindow::Unsupported, order.slots()),
        DragTarget::Outside,
    );
}

#[test]
fn focus_order_fallback_places_always_on_top_above_focused_normal_window() {
    let mut order = FocusOrder::default();
    order.promote(1); // floating palette
    order.promote(0); // main window focused afterward
    let candidates = [
        candidate(0, None, true, false, true),
        candidate(1, None, true, true, true),
    ];
    assert_eq!(
        resolve_drag_target(&candidates, OsTopWindow::Unsupported, order.slots()),
        DragTarget::Window(1),
    );
    // If the always-on-top window is hidden or minimized, fall back to the normal window beneath.
    let hidden_top = [
        candidate(0, None, true, false, true),
        candidate(1, None, false, true, true),
    ];
    assert_eq!(
        resolve_drag_target(&hidden_top, OsTopWindow::Unsupported, order.slots()),
        DragTarget::Window(0),
    );
    // Two overlapping always-on-top windows resolve by focus order between themselves.
    order.promote(2);
    let two_top = [
        candidate(0, None, true, false, true),
        candidate(1, None, true, true, true),
        candidate(2, None, true, true, true),
    ];
    assert_eq!(
        resolve_drag_target(&two_top, OsTopWindow::Unsupported, order.slots()),
        DragTarget::Window(2),
    );
}

#[test]
fn focus_order_retain_drops_closed_slots_before_reuse() {
    let mut order = FocusOrder::default();
    order.promote(0);
    order.promote(1);
    order.promote(2);
    // Slot 1 closes; slot 0 stays behind slot 2.
    order.retain(|s| s != 1);
    assert_eq!(order.slots(), &[2, 0]);
    // Reopening a new window in reused slot 1 promotes it to the front.
    order.promote(1);
    assert_eq!(order.slots(), &[1, 2, 0]);
}

// ── Multi-host routing tests ─────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
enum ActionLog {
    Deliver { slot: usize, sx: i32, sy: i32, release: bool },
    ClearHover { slot: usize },
    TrackCoveredMove { slot: usize, x: f64, y: f64 },
    FinishCoveredRelease { slot: usize, outside: bool, screen: Option<(i32, i32)> },
}

struct MockDragHost {
    slot: usize,
    native_id: Option<u64>,
    rect: [i32; 4], // x0, y0, x1, y1 in desktop pixels
    visible: bool,
    always_on_top: bool,
    owns_drag: bool,
    os_top: OsTopWindow,
    last_pos: Option<(i32, i32)>,
    log: Rc<RefCell<Vec<ActionLog>>>,
}

impl MockDragHost {
    fn contains(&self, sx: i32, sy: i32) -> bool {
        sx >= self.rect[0] && sx < self.rect[2] && sy >= self.rect[1] && sy < self.rect[3]
    }
}

impl AnyHost for MockDragHost {
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
    fn owns(&self, _: WindowId) -> bool { false }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn app_drag_screen(&self, pos: PhysicalPosition<f64>) -> Option<AppDragScreenPoint> {
        self.owns_drag.then_some(AppDragScreenPoint {
            screen: (self.rect[0] + pos.x.round() as i32, self.rect[1] + pos.y.round() as i32),
            os_top: self.os_top,
        })
    }

    fn app_drag_last_screen(&self) -> Option<AppDragScreenPoint> {
        let screen = self.last_pos?;
        self.owns_drag.then_some(AppDragScreenPoint { screen, os_top: self.os_top })
    }

    fn app_drag_target_candidate(&self, slot: usize, sx: i32, sy: i32) -> Option<DragTargetCandidate> {
        Some(DragTargetCandidate {
            slot,
            native_id: self.native_id,
            visible: self.visible,
            always_on_top: self.always_on_top,
            contains_point: self.visible && self.contains(sx, sy),
        })
    }

    fn deliver_cross_window_app_drag(&mut self, sx: i32, sy: i32, release: bool) -> bool {
        if !self.visible || !self.contains(sx, sy) {
            return false;
        }
        self.log.borrow_mut().push(ActionLog::Deliver { slot: self.slot, sx, sy, release });
        true
    }

    fn clear_cross_window_app_drag_hover(&mut self) {
        self.log.borrow_mut().push(ActionLog::ClearHover { slot: self.slot });
    }

    fn track_covered_app_drag_move(&mut self, pos: PhysicalPosition<f64>) {
        self.last_pos = Some((
            self.rect[0] + pos.x.round() as i32,
            self.rect[1] + pos.y.round() as i32,
        ));
        self.log.borrow_mut().push(ActionLog::TrackCoveredMove {
            slot: self.slot,
            x: pos.x,
            y: pos.y,
        });
    }

    fn finish_covered_app_drag_release(&mut self, outside: bool, screen: Option<(i32, i32)>) -> bool {
        self.log.borrow_mut().push(ActionLog::FinishCoveredRelease {
            slot: self.slot,
            outside,
            screen,
        });
        true
    }
}

fn boxed_host(h: MockDragHost) -> Option<Box<dyn AnyHost>> {
    Some(Box::new(h))
}

#[test]
fn overlapping_remote_windows_deliver_move_and_drop_only_to_topmost() {
    // Issue #3374 case 1: source in slot 0; slot 1 (main, back) and slot 2 (small, front) overlap.
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut hosts = vec![
        boxed_host(MockDragHost {
            slot: 0, native_id: Some(10), rect: [0, 0, 200, 200],
            visible: true, always_on_top: false, owns_drag: true,
            os_top: OsTopWindow::Unsupported, last_pos: None, log: log.clone(),
        }),
        boxed_host(MockDragHost {
            slot: 1, native_id: Some(20), rect: [300, 0, 700, 400],
            visible: true, always_on_top: false, owns_drag: false,
            os_top: OsTopWindow::Unsupported, last_pos: None, log: log.clone(),
        }),
        boxed_host(MockDragHost {
            slot: 2, native_id: Some(30), rect: [350, 50, 500, 200],
            visible: true, always_on_top: false, owns_drag: false,
            os_top: OsTopWindow::Unsupported, last_pos: None, log: log.clone(),
        }),
    ];
    let mut order = FocusOrder::default();
    order.promote(1);
    order.promote(2); // slot 2 lies over slot 1
    order.promote(0); // source window focused while dragging

    // Move into overlap (400, 100): ONLY slot 2 receives delivery; slot 1 clears stale hover.
    let move_out = route_cross_window_app_drag(
        &mut hosts,
        &order,
        0,
        DragRouteEvent::Move(PhysicalPosition::new(400.0, 100.0)),
    );
    assert_eq!(move_out, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::ClearHover { slot: 1 },
            ActionLog::Deliver { slot: 2, sx: 400, sy: 100, release: false },
            ActionLog::TrackCoveredMove { slot: 0, x: 400.0, y: 100.0 },
        ],
    );

    // Release in overlap: ONLY slot 2 receives release; slot 1 never steals the drop.
    log.borrow_mut().clear();
    let up_out = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Release);
    assert_eq!(up_out, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::ClearHover { slot: 1 },
            ActionLog::Deliver { slot: 2, sx: 400, sy: 100, release: true },
        ],
    );
}

#[test]
fn window_overlapping_source_receives_hover_and_drop_even_inside_source_viewport() {
    // Issue #3374 case 2: slot 1 lies ON TOP OF source slot 0 at (120, 80), which is inside slot 0.
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut hosts = vec![
        boxed_host(MockDragHost {
            slot: 0, native_id: Some(10), rect: [0, 0, 400, 300],
            visible: true, always_on_top: false, owns_drag: true,
            os_top: OsTopWindow::Window(20), last_pos: None, log: log.clone(),
        }),
        boxed_host(MockDragHost {
            slot: 1, native_id: Some(20), rect: [100, 50, 260, 200],
            visible: true, always_on_top: false, owns_drag: false,
            os_top: OsTopWindow::Unsupported, last_pos: None, log: log.clone(),
        }),
    ];
    let mut order = FocusOrder::default();
    order.promote(0);
    order.promote(1);

    // Move inside source viewport at (120, 80) where slot 1 covers slot 0.
    let move_out = route_cross_window_app_drag(
        &mut hosts,
        &order,
        0,
        DragRouteEvent::Move(PhysicalPosition::new(120.0, 80.0)),
    );
    assert_eq!(move_out, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::Deliver { slot: 1, sx: 120, sy: 80, release: false },
            ActionLog::TrackCoveredMove { slot: 0, x: 120.0, y: 80.0 },
        ],
    );

    // Release at (120, 80) lands in slot 1 and skips source's local drop.
    log.borrow_mut().clear();
    let up_out = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Release);
    assert_eq!(up_out, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![ActionLog::Deliver { slot: 1, sx: 120, sy: 80, release: true }],
    );
}

#[test]
fn external_window_or_own_chrome_covering_source_never_drops_into_source_underneath() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut hosts = vec![
        boxed_host(MockDragHost {
            slot: 0, native_id: Some(10), rect: [0, 0, 400, 300],
            visible: true, always_on_top: false, owns_drag: true,
            os_top: OsTopWindow::Window(999), last_pos: Some((150, 120)), log: log.clone(),
        }),
        boxed_host(MockDragHost {
            slot: 1, native_id: Some(20), rect: [100, 150, 260, 260],
            visible: true, always_on_top: false, owns_drag: false,
            os_top: OsTopWindow::Unsupported, last_pos: None, log: log.clone(),
        }),
    ];
    let order = FocusOrder::default();

    // Another app's window (999) covers source at (150, 120): move tracks covered pos, release reports ReleasedOutside.
    let move_out = route_cross_window_app_drag(
        &mut hosts,
        &order,
        0,
        DragRouteEvent::Move(PhysicalPosition::new(150.0, 120.0)),
    );
    assert_eq!(move_out, DragRouteOutcome { skip_source_event: true, wake_pending: false });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::ClearHover { slot: 1 },
            ActionLog::TrackCoveredMove { slot: 0, x: 150.0, y: 120.0 },
        ],
    );

    log.borrow_mut().clear();
    let up_out = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Release);
    assert_eq!(up_out, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::ClearHover { slot: 1 },
            ActionLog::FinishCoveredRelease { slot: 0, outside: true, screen: Some((150, 120)) },
        ],
    );

    // Frontmost own window's titlebar (native 20, outside rect [100..260, 150..260]) covers source at (150, 120):
    // release cancels instead of dropping through to source underneath.
    hosts[0] = boxed_host(MockDragHost {
        slot: 0, native_id: Some(10), rect: [0, 0, 400, 300],
        visible: true, always_on_top: false, owns_drag: true,
        os_top: OsTopWindow::Window(20), last_pos: Some((150, 120)), log: log.clone(),
    });
    log.borrow_mut().clear();
    let chrome_up = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Release);
    assert_eq!(chrome_up, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::ClearHover { slot: 1 },
            ActionLog::FinishCoveredRelease { slot: 0, outside: false, screen: None },
        ],
    );
}

#[test]
fn moving_back_onto_uncovered_source_clears_remote_hover_and_resumes_source_event() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut hosts = vec![
        boxed_host(MockDragHost {
            slot: 0, native_id: Some(10), rect: [0, 0, 400, 300],
            visible: true, always_on_top: false, owns_drag: true,
            os_top: OsTopWindow::Window(10), last_pos: None, log: log.clone(),
        }),
        boxed_host(MockDragHost {
            slot: 1, native_id: Some(20), rect: [100, 50, 260, 200],
            visible: true, always_on_top: false, owns_drag: false,
            os_top: OsTopWindow::Unsupported, last_pos: None, log: log.clone(),
        }),
    ];
    let order = FocusOrder::default();

    let out = route_cross_window_app_drag(
        &mut hosts,
        &order,
        0,
        DragRouteEvent::Move(PhysicalPosition::new(40.0, 40.0)),
    );
    assert_eq!(out, DragRouteOutcome { skip_source_event: false, wake_pending: false });
    assert_eq!(*log.borrow(), vec![ActionLog::ClearHover { slot: 1 }]);
}

#[test]
fn concealed_window_drops_out_of_cross_window_drag_targets() {
    // Full truth table: only shown, non-minimized, non-click-through, non-concealed windows qualify.
    for bits in 0u8..16 {
        let shown = (bits & 1) != 0;
        let minimized = (bits & 2) != 0;
        let click_through = (bits & 4) != 0;
        let concealed = (bits & 8) != 0;
        let expected = shown && !minimized && !click_through && !concealed;
        assert_eq!(
            drag_target_visible(shown, minimized, click_through, concealed),
            expected,
            "shown={shown} minimized={minimized} click_through={click_through} concealed={concealed}",
        );
    }

    // Source window (slot 0) is concealed during a tab drag while target window (slot 1) lies underneath.
    // Even if OS z-order falls back to focus order (with slot 0 still first in `focus_order`),
    // slot 0 is excluded as a target and moves/releases route to slot 1.
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut hosts = vec![
        boxed_host(MockDragHost {
            slot: 0, native_id: Some(10), rect: [0, 0, 400, 300],
            visible: drag_target_visible(true, false, false, true),
            always_on_top: false, owns_drag: true,
            os_top: OsTopWindow::Unsupported, last_pos: Some((150, 120)), log: log.clone(),
        }),
        boxed_host(MockDragHost {
            slot: 1, native_id: Some(20), rect: [100, 50, 300, 250],
            visible: drag_target_visible(true, false, false, false),
            always_on_top: false, owns_drag: false,
            os_top: OsTopWindow::Unsupported, last_pos: None, log: log.clone(),
        }),
    ];
    let mut order = FocusOrder::default();
    order.promote(1);
    order.promote(0);

    let mv = route_cross_window_app_drag(
        &mut hosts,
        &order,
        0,
        DragRouteEvent::Move(PhysicalPosition::new(150.0, 120.0)),
    );
    assert_eq!(mv, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::Deliver { slot: 1, sx: 150, sy: 120, release: false },
            ActionLog::TrackCoveredMove { slot: 0, x: 150.0, y: 120.0 },
        ],
    );

    // Dragging over slot 0's own old bounds where no other window sits treats the pointer as Outside
    // and reports `ReleasedOutside` on release rather than dropping back into the concealed source.
    log.borrow_mut().clear();
    hosts[0] = boxed_host(MockDragHost {
        slot: 0, native_id: Some(10), rect: [0, 0, 400, 300],
        visible: drag_target_visible(true, false, false, true),
        always_on_top: false, owns_drag: true,
        os_top: OsTopWindow::Window(10), last_pos: Some((40, 40)), log: log.clone(),
    });
    let outside_mv = route_cross_window_app_drag(
        &mut hosts,
        &order,
        0,
        DragRouteEvent::Move(PhysicalPosition::new(40.0, 40.0)),
    );
    assert_eq!(outside_mv, DragRouteOutcome { skip_source_event: true, wake_pending: false });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::ClearHover { slot: 1 },
            ActionLog::TrackCoveredMove { slot: 0, x: 40.0, y: 40.0 },
        ],
    );

    log.borrow_mut().clear();
    let outside_up = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Release);
    assert_eq!(outside_up, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(
        *log.borrow(),
        vec![
            ActionLog::ClearHover { slot: 1 },
            ActionLog::FinishCoveredRelease { slot: 0, outside: true, screen: Some((40, 40)) },
        ],
    );
}

#[test]
fn cross_window_app_drag_delivery_enters_target_turn_scope_without_nesting() {
    struct ScopedDragHost {
        key: &'static str,
        native_id: u64,
        rect: [i32; 4],
        owns_drag: bool,
        last_pos: Option<(i32, i32)>,
        scope_depth: Rc<RefCell<usize>>,
        max_depth: Rc<RefCell<usize>>,
        events: Rc<RefCell<Vec<(char, &'static str)>>>,
    }

    impl ScopedDragHost {
        fn in_turn<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
            let mut d = self.scope_depth.borrow_mut();
            assert_eq!(*d, 0, "cross-window drag delivery must never nest turn scopes");
            *d += 1;
            let mut max = self.max_depth.borrow_mut();
            *max = (*max).max(*d);
            drop(max);
            drop(d);
            self.events.borrow_mut().push(('E', self.key));
            let out = f(self);
            self.events.borrow_mut().push(('L', self.key));
            *self.scope_depth.borrow_mut() -= 1;
            out
        }
    }

    impl AnyHost for ScopedDragHost {
        fn resumed(&mut self, _: &winit::event_loop::ActiveEventLoop) {}
        fn user_event(&mut self, _: &winit::event_loop::ActiveEventLoop, _: crate::window::WakeEvent) {}
        fn owns(&self, _: winit::window::WindowId) -> bool { false }
        fn window_event(&mut self, _: &winit::event_loop::ActiveEventLoop, _: winit::window::WindowId, _: winit::event::WindowEvent) {}

        fn app_drag_screen(&self, pos: PhysicalPosition<f64>) -> Option<AppDragScreenPoint> {
            self.owns_drag.then_some(AppDragScreenPoint {
                screen: (self.rect[0] + pos.x.round() as i32, self.rect[1] + pos.y.round() as i32),
                os_top: OsTopWindow::Unsupported,
            })
        }

        fn app_drag_last_screen(&self) -> Option<AppDragScreenPoint> {
            self.owns_drag.then_some(AppDragScreenPoint {
                screen: self.last_pos?,
                os_top: OsTopWindow::Unsupported,
            })
        }

        fn app_drag_target_candidate(&self, slot: usize, sx: i32, sy: i32) -> Option<DragTargetCandidate> {
            let contains = sx >= self.rect[0] && sx < self.rect[2] && sy >= self.rect[1] && sy < self.rect[3];
            Some(DragTargetCandidate {
                slot,
                native_id: Some(self.native_id),
                visible: true,
                always_on_top: false,
                contains_point: contains,
            })
        }

        fn deliver_cross_window_app_drag(&mut self, _sx: i32, _sy: i32, release: bool) -> bool {
            self.in_turn(|h| {
                h.events.borrow_mut().push((if release { 'D' } else { 'H' }, h.key));
                true
            })
        }

        fn track_covered_app_drag_move(&mut self, pos: PhysicalPosition<f64>) {
            assert_eq!(*self.scope_depth.borrow(), 0, "source covered move runs after target scope leaves");
            self.last_pos = Some((
                self.rect[0] + pos.x.round() as i32,
                self.rect[1] + pos.y.round() as i32,
            ));
        }
    }

    let scope_depth = Rc::new(RefCell::new(0));
    let max_depth = Rc::new(RefCell::new(0));
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(ScopedDragHost {
            key: "main", native_id: 1, rect: [0, 0, 200, 200], owns_drag: true, last_pos: None,
            scope_depth: Rc::clone(&scope_depth), max_depth: Rc::clone(&max_depth), events: Rc::clone(&events),
        })),
        Some(Box::new(ScopedDragHost {
            key: "inspector", native_id: 2, rect: [300, 0, 600, 300], owns_drag: false, last_pos: None,
            scope_depth: Rc::clone(&scope_depth), max_depth: Rc::clone(&max_depth), events: Rc::clone(&events),
        })),
    ];
    let mut order = FocusOrder::default();
    order.promote(1);
    order.promote(0);

    let mv = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Move(PhysicalPosition::new(400.0, 100.0)));
    assert_eq!(mv, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    let up = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Release);
    assert_eq!(up, DragRouteOutcome { skip_source_event: true, wake_pending: true });

    assert_eq!(*scope_depth.borrow(), 0);
    assert_eq!(*max_depth.borrow(), 1);
    assert_eq!(
        *events.borrow(),
        vec![
            ('E', "inspector"), ('H', "inspector"), ('L', "inspector"),
            ('E', "inspector"), ('D', "inspector"), ('L', "inspector"),
        ]
    );
}

#[test]
fn dual_drag_stays_in_app_over_peer_windows_and_hands_off_only_outside() {
    #[derive(Clone, Debug, PartialEq)]
    enum Ev {
        Deliver(usize),
        NoteInApp,
        Handoff(bool),
        CoveredMove,
    }
    struct HandoffHost {
        slot: usize,
        native_id: u64,
        rect: [i32; 4],
        owns_drag: bool,
        os_top: OsTopWindow,
        accept_handoff: bool,
        events: Rc<RefCell<Vec<Ev>>>,
    }
    impl AnyHost for HandoffHost {
        fn resumed(&mut self, _: &ActiveEventLoop) {}
        fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
        fn owns(&self, _: WindowId) -> bool { false }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        fn app_drag_screen(&self, pos: PhysicalPosition<f64>) -> Option<AppDragScreenPoint> {
            self.owns_drag.then_some(AppDragScreenPoint {
                screen: (self.rect[0] + pos.x.round() as i32, self.rect[1] + pos.y.round() as i32),
                os_top: self.os_top,
            })
        }
        fn app_drag_target_candidate(&self, slot: usize, sx: i32, sy: i32) -> Option<DragTargetCandidate> {
            let contains = sx >= self.rect[0] && sx < self.rect[2] && sy >= self.rect[1] && sy < self.rect[3];
            Some(DragTargetCandidate {
                slot,
                native_id: Some(self.native_id),
                visible: true,
                always_on_top: false,
                contains_point: contains,
            })
        }
        fn deliver_cross_window_app_drag(&mut self, _: i32, _: i32, _: bool) -> bool {
            self.events.borrow_mut().push(Ev::Deliver(self.slot));
            true
        }
        fn note_app_drag_in_app(&mut self) {
            self.events.borrow_mut().push(Ev::NoteInApp);
        }
        fn handoff_app_drag_to_os(&mut self, _: PhysicalPosition<f64>) -> bool {
            self.events.borrow_mut().push(Ev::Handoff(self.accept_handoff));
            self.accept_handoff
        }
        fn track_covered_app_drag_move(&mut self, _: PhysicalPosition<f64>) {
            self.events.borrow_mut().push(Ev::CoveredMove);
        }
    }

    let events = Rc::new(RefCell::new(Vec::new()));
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(HandoffHost {
            slot: 0, native_id: 10, rect: [0, 0, 200, 200], owns_drag: true,
            os_top: OsTopWindow::Window(20), accept_handoff: true, events: Rc::clone(&events),
        })),
        Some(Box::new(HandoffHost {
            slot: 1, native_id: 20, rect: [220, 0, 420, 200], owns_drag: false,
            os_top: OsTopWindow::Unsupported, accept_handoff: false, events: Rc::clone(&events),
        })),
    ];
    let mut order = FocusOrder::default();
    order.promote(1);
    order.promote(0);

    // 1. Moving into peer Rune window stays in-app (no OS handoff) and notes in-app.
    let over_peer = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Move(PhysicalPosition::new(260.0, 80.0)));
    assert_eq!(over_peer, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(*events.borrow(), [Ev::Deliver(1), Ev::NoteInApp, Ev::CoveredMove]);

    // 2. Moving over own window chrome (native_id == 10, outside content rect) does NOT hand off.
    events.borrow_mut().clear();
    hosts[0] = Some(Box::new(HandoffHost {
        slot: 0, native_id: 10, rect: [0, 0, 200, 200], owns_drag: true,
        os_top: OsTopWindow::Window(10), accept_handoff: true, events: Rc::clone(&events),
    }));
    let over_chrome = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Move(PhysicalPosition::new(50.0, -20.0)));
    assert_eq!(over_chrome, DragRouteOutcome { skip_source_event: true, wake_pending: false });
    assert_eq!(*events.borrow(), [Ev::CoveredMove]);

    // 3. Moving outside every Rune window triggers OS handoff and wakes peers.
    events.borrow_mut().clear();
    hosts[0] = Some(Box::new(HandoffHost {
        slot: 0, native_id: 10, rect: [0, 0, 200, 200], owns_drag: true,
        os_top: OsTopWindow::Window(999), accept_handoff: true, events: Rc::clone(&events),
    }));
    let outside_ok = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Move(PhysicalPosition::new(600.0, 80.0)));
    assert_eq!(outside_ok, DragRouteOutcome { skip_source_event: true, wake_pending: true });
    assert_eq!(*events.borrow(), [Ev::Handoff(true)]);

    // 4. When handoff declines (e.g. drag_out returned None), falls back to covered move.
    events.borrow_mut().clear();
    hosts[0] = Some(Box::new(HandoffHost {
        slot: 0, native_id: 10, rect: [0, 0, 200, 200], owns_drag: true,
        os_top: OsTopWindow::None, accept_handoff: false, events: Rc::clone(&events),
    }));
    let outside_declined = route_cross_window_app_drag(&mut hosts, &order, 0, DragRouteEvent::Move(PhysicalPosition::new(600.0, 80.0)));
    assert_eq!(outside_declined, DragRouteOutcome { skip_source_event: true, wake_pending: false });
    assert_eq!(*events.borrow(), [Ev::Handoff(false), Ev::CoveredMove]);
}