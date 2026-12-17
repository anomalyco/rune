use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use rune_core::linux_x11::{
    self as x11, Event as XEvent,
    xproto::{
        ButtonReleaseEvent, ClientMessageEvent, KeyButMask, KeyPressEvent, MotionNotifyEvent,
        Property, PropertyNotifyEvent, SelectionClearEvent,
    },
};

use super::machine::{Effect, Event, State, TargetInfo, step};
use super::protocol::{XDND_VERSION, XdndAction, XdndAtoms, decode_status, pack_position_coords};
use super::x11_ops::{
    Disconnected, DragDriver, DrainOutcome, PollWait, StepControl, TargetLookupOps,
    TranslatedPoint, WindowAttrs, WindowGeom, acquire_timestamp_with, classify_poll,
    drain_pending_events, find_xdnd_target_with, mods_from_mask, run_drag_loop,
};
use crate::Mods;
use crate::drag_out::{DragOperations, DragOutcome};

const ESC_KEYCODE: u8 = 9;
const SEL_ATOM: u32 = 101;
const STATUS_ATOM: u32 = 104;
const COPY_ATOM: u32 = 200;

fn test_atoms() -> XdndAtoms {
    XdndAtoms {
        aware: 100,
        selection: SEL_ATOM,
        enter: 102,
        position: 103,
        status: STATUS_ATOM,
        type_list: 105,
        action_list: 106,
        action_description: 107,
        drop: 108,
        leave: 109,
        finished: 110,
        proxy: 111,
        action_copy: COPY_ATOM,
        action_move: 201,
        action_link: 202,
        action_ask: 203,
        action_private: 204,
        targets: 300,
        timestamp: 301,
        incr: 302,
    }
}

fn motion_ev(x: i16, y: i16, time: u32, state: KeyButMask) -> XEvent {
    XEvent::MotionNotify(MotionNotifyEvent {
        root_x: x,
        root_y: y,
        time,
        state,
        ..MotionNotifyEvent::default()
    })
}

#[derive(Default)]
struct FakeDriver {
    queue: VecDeque<Result<Option<XEvent>, Disconnected>>,
    waits: VecDeque<PollWait>,
    dragging: bool,
    finished: bool,
    needs_flush: bool,
    flush_ok: bool,
    disconnect_on_motion: bool,
    inject_on_motion: VecDeque<XEvent>,
    log: Vec<String>,
    motions: Vec<(i16, i16, u32, KeyButMask)>,
    wait_calls: usize,
    flush_calls: usize,
    display_lost_calls: usize,
    outcomes: Vec<DragOutcome>,
}

impl FakeDriver {
    fn active() -> Self {
        Self { dragging: true, flush_ok: true, ..Self::default() }
    }

    fn finish_once(&mut self, outcome: DragOutcome) {
        if !self.finished {
            self.finished = true;
            self.dragging = false;
            self.outcomes.push(outcome);
        }
    }
}

impl DragDriver for FakeDriver {
    fn is_finished(&self) -> bool {
        self.finished
    }

    fn is_dragging(&self) -> bool {
        self.dragging
    }

    fn poll_event(&mut self) -> Result<Option<XEvent>, Disconnected> {
        self.queue.pop_front().unwrap_or(Ok(None))
    }

    fn is_immediate_cancel(&self, ev: &XEvent) -> bool {
        match ev {
            XEvent::KeyPress(k) => self.dragging && k.detail == ESC_KEYCODE,
            XEvent::SelectionClear(sc) => sc.selection == SEL_ATOM,
            _ => false,
        }
    }

    fn on_motion(&mut self, m: MotionNotifyEvent) -> StepControl {
        self.motions.push((m.root_x, m.root_y, m.time, m.state));
        self.log.push(format!("motion({},{},{})", m.root_x, m.root_y, m.time));
        if self.disconnect_on_motion {
            return StepControl::Disconnected;
        }
        self.needs_flush = true;
        if let Some(ev) = self.inject_on_motion.pop_front() {
            self.queue.push_front(Ok(Some(ev)));
        }
        StepControl::Continue
    }

    fn on_event(&mut self, ev: XEvent) -> StepControl {
        match ev {
            XEvent::ButtonRelease(b) => {
                self.log.push(format!("release({})", b.time));
                self.finish_once(DragOutcome::NotAccepted);
                StepControl::Done
            }
            XEvent::KeyPress(k) if k.detail == ESC_KEYCODE => {
                self.log.push("escape".to_owned());
                self.finish_once(DragOutcome::Escaped);
                StepControl::Done
            }
            XEvent::SelectionClear(_) => {
                self.log.push("selection_clear".to_owned());
                self.finish_once(DragOutcome::Cancelled);
                StepControl::Done
            }
            _ => {
                self.log.push("other".to_owned());
                StepControl::Continue
            }
        }
    }

    fn check_cancel_and_timeout(&mut self) -> StepControl {
        StepControl::Continue
    }

    fn flush_if_needed(&mut self) -> bool {
        if !self.needs_flush {
            return true;
        }
        self.needs_flush = false;
        self.flush_calls += 1;
        self.flush_ok
    }

    fn wait(&mut self) -> PollWait {
        self.wait_calls += 1;
        self.log.push("wait".to_owned());
        self.waits.pop_front().unwrap_or(PollWait::Dead)
    }

    fn on_stop(&mut self) {
        self.finish_once(DragOutcome::Cancelled);
    }

    fn on_display_lost(&mut self) {
        self.display_lost_calls += 1;
        self.finish_once(DragOutcome::Cancelled);
    }
}

#[test]
fn drain_coalesces_thousand_motions_to_latest_and_skips_irrelevant_events() {
    let mut d = FakeDriver::active();
    for i in 0..999i16 {
        d.queue.push_back(Ok(Some(motion_ev(i, -i, i as u32, KeyButMask::default()))));
        if i == 500 {
            d.queue.push_back(Ok(Some(XEvent::PropertyNotify(PropertyNotifyEvent {
                state: Property::NEW_VALUE,
                ..PropertyNotifyEvent::default()
            }))));
            d.queue.push_back(Ok(Some(XEvent::ButtonRelease(ButtonReleaseEvent {
                detail: 2,
                ..ButtonReleaseEvent::default()
            }))));
        }
    }
    d.queue.push_back(Ok(Some(motion_ev(1920, -42, 999, KeyButMask::SHIFT))));
    assert_eq!(drain_pending_events(&mut d), DrainOutcome::FlushedMotion);
    assert_eq!(d.motions, vec![(1920, -42, 999, KeyButMask::SHIFT)]);
}

#[test]
fn drain_flushes_latest_motion_before_button_release_and_drops_on_escape_or_selection_clear() {
    let mut d = FakeDriver::active();
    d.queue.push_back(Ok(Some(motion_ev(1, 2, 10, KeyButMask::default()))));
    d.queue.push_back(Ok(Some(motion_ev(30, 40, 11, KeyButMask::default()))));
    d.queue.push_back(Ok(Some(XEvent::ButtonRelease(ButtonReleaseEvent {
        detail: 1,
        root_x: 35,
        root_y: 45,
        time: 12,
        state: KeyButMask::CONTROL,
        ..ButtonReleaseEvent::default()
    }))));
    assert_eq!(drain_pending_events(&mut d), DrainOutcome::Done);
    assert_eq!(d.log, vec!["motion(35,45,12)", "release(12)"]);
    assert_eq!(d.motions, vec![(35, 45, 12, KeyButMask::CONTROL)]);

    let mut esc = FakeDriver::active();
    esc.queue.push_back(Ok(Some(motion_ev(10, 20, 1, KeyButMask::default()))));
    esc.queue.push_back(Ok(Some(XEvent::KeyPress(KeyPressEvent {
        detail: ESC_KEYCODE,
        ..KeyPressEvent::default()
    }))));
    assert_eq!(drain_pending_events(&mut esc), DrainOutcome::Done);
    assert!(esc.motions.is_empty());
    assert_eq!(esc.log, vec!["escape"]);

    let mut clear = FakeDriver::active();
    clear.queue.push_back(Ok(Some(motion_ev(10, 20, 1, KeyButMask::default()))));
    clear.queue.push_back(Ok(Some(XEvent::SelectionClear(SelectionClearEvent {
        selection: SEL_ATOM,
        ..SelectionClearEvent::default()
    }))));
    assert_eq!(drain_pending_events(&mut clear), DrainOutcome::Done);
    assert!(clear.motions.is_empty());
    assert_eq!(clear.log, vec!["selection_clear"]);
}

#[test]
fn loop_redrains_events_queued_during_motion_roundtrip_before_waiting() {
    let mut d = FakeDriver::active();
    d.queue.push_back(Ok(Some(motion_ev(10, 10, 1, KeyButMask::default()))));
    d.queue.push_back(Ok(Some(motion_ev(20, 20, 2, KeyButMask::default()))));
    d.inject_on_motion.push_back(XEvent::ButtonRelease(ButtonReleaseEvent {
        detail: 1,
        root_x: 20,
        root_y: 20,
        time: 3,
        ..ButtonReleaseEvent::default()
    }));
    run_drag_loop(&mut d);
    assert_eq!(d.wait_calls, 0);
    assert_eq!(d.flush_calls, 1);
    assert_eq!(d.log, vec!["motion(20,20,2)", "motion(20,20,3)", "release(3)"]);
}

#[test]
fn drain_ignores_motions_when_not_dragging() {
    let mut d = FakeDriver::active();
    d.dragging = false;
    d.queue.push_back(Ok(Some(motion_ev(1, 1, 1, KeyButMask::default()))));
    d.queue.push_back(Ok(Some(motion_ev(2, 2, 2, KeyButMask::default()))));
    assert_eq!(drain_pending_events(&mut d), DrainOutcome::Empty);
    assert!(d.motions.is_empty());
}

#[test]
fn coalesced_drain_plus_machine_throttles_xdnd_position_until_status() {
    struct MachineDriver {
        atoms: XdndAtoms,
        state: State,
        target: TargetInfo,
        queue: VecDeque<Result<Option<XEvent>, Disconnected>>,
        lookups: usize,
        sent_positions: Vec<(i16, i16)>,
    }
    impl DragDriver for MachineDriver {
        fn is_finished(&self) -> bool { self.state.is_idle() }
        fn is_dragging(&self) -> bool { matches!(self.state, State::Dragging(_)) }
        fn poll_event(&mut self) -> Result<Option<XEvent>, Disconnected> {
            self.queue.pop_front().unwrap_or(Ok(None))
        }
        fn is_immediate_cancel(&self, _: &XEvent) -> bool { false }
        fn on_motion(&mut self, m: MotionNotifyEvent) -> StepControl {
            self.lookups += 1;
            let fx = step(
                &mut self.state,
                &self.atoms,
                Event::PointerMotion {
                    root_x: m.root_x,
                    root_y: m.root_y,
                    timestamp: m.time,
                    mods: Mods::default(),
                    target: Some(self.target),
                    is_own_window: false,
                },
            );
            for e in fx {
                if let Effect::SendPosition { root_x, root_y, .. } = e {
                    self.sent_positions.push((root_x, root_y));
                }
            }
            StepControl::Continue
        }
        fn on_event(&mut self, ev: XEvent) -> StepControl {
            if let XEvent::ClientMessage(cm) = ev {
                let msg = decode_status(cm.data.as_data32(), &self.atoms);
                for e in step(
                    &mut self.state,
                    &self.atoms,
                    Event::XdndStatus {
                        target: msg.target,
                        accepted: msg.accepted,
                        want_position: msg.want_position,
                        suppress_rect: msg.suppress_rect,
                        action: msg.action,
                    },
                ) {
                    if let Effect::SendPosition { root_x, root_y, .. } = e {
                        self.sent_positions.push((root_x, root_y));
                    }
                }
            }
            StepControl::Continue
        }
        fn check_cancel_and_timeout(&mut self) -> StepControl { StepControl::Continue }
        fn flush_if_needed(&mut self) -> bool { true }
        fn wait(&mut self) -> PollWait { PollWait::Stop }
        fn on_stop(&mut self) { self.state = State::Idle; }
        fn on_display_lost(&mut self) { self.state = State::Idle; }
    }

    let atoms = test_atoms();
    let mut state = State::Idle;
    let target = TargetInfo { window: 500, proxy: 500, version: XDND_VERSION };
    drop(step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 1,
            origin_window: 10,
            source_window: 20,
            timestamp: 1,
            offered_ops: DragOperations::COPY,
            within_app: false,
            offers: vec![(400, Arc::from(b"x".as_slice()))],
            max_direct_bytes: 4096,
        },
    ));
    drop(step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 0,
            root_y: 0,
            timestamp: 2,
            mods: Mods::default(),
            target: Some(target),
            is_own_window: false,
        },
    ));
    let mut d = MachineDriver {
        atoms,
        state,
        target,
        queue: VecDeque::new(),
        lookups: 0,
        sent_positions: Vec::new(),
    };
    for i in 1..=500i16 {
        d.queue.push_back(Ok(Some(motion_ev(i, -i, 10 + i as u32, KeyButMask::default()))));
    }
    let status_ev = XEvent::ClientMessage(ClientMessageEvent::new(
        32,
        20,
        STATUS_ATOM,
        [500, 0b11, pack_position_coords(0, 0), 0, XdndAction::Copy.to_atom(&atoms)],
    ));
    d.queue.push_back(Ok(Some(status_ev)));
    for i in 501..=600i16 {
        d.queue.push_back(Ok(Some(motion_ev(i, -i, 10 + i as u32, KeyButMask::default()))));
    }
    assert_eq!(drain_pending_events(&mut d), DrainOutcome::FlushedMotion);
    assert_eq!(d.lookups, 2);
    assert_eq!(d.sent_positions, vec![(500, -500)]);
}

#[derive(Default)]
struct FakeTree {
    translated: HashMap<u32, TranslatedPoint>,
    children: HashMap<u32, Vec<u32>>,
    attrs: HashMap<u32, Result<Option<WindowAttrs>, Disconnected>>,
    geoms: HashMap<u32, WindowGeom>,
    aware: HashMap<u32, TargetInfo>,
    query_tree_calls: usize,
    probed: Vec<u32>,
}

impl FakeTree {
    fn add(&mut self, win: u32, viewable: bool, input_output: bool, geom: WindowGeom) {
        self.attrs.insert(win, Ok(Some(WindowAttrs { viewable, input_output })));
        self.geoms.insert(win, geom);
    }

    fn set_aware(&mut self, win: u32) {
        self.aware.insert(win, TargetInfo { window: win, proxy: win, version: XDND_VERSION });
    }
}

impl TargetLookupOps for FakeTree {
    fn translate_coordinates(
        &mut self,
        _: u32,
        dst: u32,
        _: i16,
        _: i16,
    ) -> Result<Option<TranslatedPoint>, Disconnected> {
        Ok(self.translated.get(&dst).copied())
    }

    fn query_tree_children(&mut self, window: u32) -> Result<Option<Vec<u32>>, Disconnected> {
        self.query_tree_calls += 1;
        Ok(self.children.get(&window).cloned())
    }

    fn window_attrs(&mut self, window: u32) -> Result<Option<WindowAttrs>, Disconnected> {
        self.probed.push(window);
        self.attrs.get(&window).copied().unwrap_or(Ok(None))
    }

    fn window_attrs_and_geom(
        &mut self,
        window: u32,
    ) -> Result<Option<(WindowAttrs, WindowGeom)>, Disconnected> {
        self.probed.push(window);
        let Some(attrs) = self.attrs.get(&window).copied().unwrap_or(Ok(None))? else {
            return Ok(None);
        };
        Ok(self.geoms.get(&window).copied().map(|g| (attrs, g)))
    }

    fn query_xdnd_aware(&mut self, window: u32) -> Result<Option<TargetInfo>, Disconnected> {
        Ok(self.aware.get(&window).copied())
    }
}

fn rect(x: i16, y: i16, width: u16, height: u16, border_width: u16) -> WindowGeom {
    WindowGeom { x, y, width, height, border_width }
}

#[test]
fn target_walk_skips_input_only_barriers_icon_source_and_unmapped_windows() {
    let mut t = FakeTree::default();
    let root = 1;
    let source = 2;
    let icon = 3;
    let barrier = 4;
    let unmapped = 5;
    let outside = 6;
    let target = 7;

    t.translated.insert(root, TranslatedPoint { same_screen: true, child: barrier, dst_x: 50, dst_y: 50 });
    t.children.insert(root, vec![target, outside, unmapped, barrier, source, icon]);
    t.add(target, true, true, rect(0, 0, 100, 100, 2));
    t.add(outside, true, true, rect(200, 200, 100, 100, 0));
    t.add(unmapped, false, true, rect(0, 0, 100, 100, 0));
    t.add(barrier, true, false, rect(0, 0, 100, 100, 0));
    t.add(source, true, false, rect(0, 0, 100, 100, 0));
    t.add(icon, true, true, rect(0, 0, 100, 100, 0));
    t.set_aware(target);

    let hit = find_xdnd_target_with(&mut t, root, 50, 50, source, icon).unwrap();
    assert_eq!(hit.map(|i| i.window), Some(target));
    // `barrier` was already checked via `window_attrs` and is not re-probed in `query_tree`.
    assert_eq!(t.probed.iter().filter(|&&w| w == barrier).count(), 1);
    assert!(!t.probed.contains(&source));
    assert!(!t.probed.contains(&icon));
}

#[test]
fn target_walk_fast_path_nested_barrier_opaque_blocking_and_negative_bounds() {
    // Fast path: InputOutput XdndAware child avoids query_tree.
    let mut fast = FakeTree::default();
    fast.translated.insert(1, TranslatedPoint { same_screen: true, child: 10, dst_x: 5, dst_y: 5 });
    fast.add(10, true, true, rect(0, 0, 50, 50, 0));
    fast.set_aware(10);
    assert_eq!(find_xdnd_target_with(&mut fast, 1, 5, 5, 2, 3).unwrap().map(|i| i.window), Some(10));
    assert_eq!(fast.query_tree_calls, 0);

    // Nested InputOnly grip inside a WM frame uses frame-relative (dst_x, dst_y) and negative geometry.
    let mut nested = FakeTree::default();
    nested.translated.insert(1, TranslatedPoint { same_screen: true, child: 20, dst_x: -900, dst_y: -400 });
    nested.translated.insert(20, TranslatedPoint { same_screen: true, child: 21, dst_x: 10, dst_y: 45 });
    nested.add(20, true, true, rect(-910, -445, 200, 200, 0));
    nested.add(21, true, false, rect(0, 0, 200, 200, 0));
    // Outer bounds: x in [-2, 102), y in [40, 46) because border_width = 2 on height = 2.
    nested.add(22, true, true, rect(-2, 40, 100, 2, 2));
    nested.children.insert(20, vec![22, 21]);
    nested.set_aware(22);
    assert_eq!(
        find_xdnd_target_with(&mut nested, 1, -900, -400, 2, 3).unwrap().map(|i| i.window),
        Some(22),
    );

    // Opaque non-XdndAware InputOutput window does NOT punch through to target or root.
    let mut opaque = FakeTree::default();
    opaque.translated.insert(1, TranslatedPoint { same_screen: true, child: 30, dst_x: 10, dst_y: 10 });
    opaque.translated.insert(30, TranslatedPoint { same_screen: true, child: 0, dst_x: 10, dst_y: 10 });
    opaque.add(30, true, true, rect(0, 0, 100, 100, 0));
    opaque.add(31, true, true, rect(0, 0, 100, 100, 0));
    opaque.children.insert(1, vec![31, 30]);
    opaque.set_aware(31);
    opaque.set_aware(1);
    assert_eq!(find_xdnd_target_with(&mut opaque, 1, 10, 10, 2, 3).unwrap(), None);

    // Off-screen pointer returns None without querying root; barrier-only root falls back to root.
    let mut off = FakeTree::default();
    off.translated.insert(1, TranslatedPoint { same_screen: false, child: 0, dst_x: 0, dst_y: 0 });
    off.set_aware(1);
    assert_eq!(find_xdnd_target_with(&mut off, 1, 0, 0, 2, 3).unwrap(), None);

    let mut root_only = FakeTree::default();
    root_only.translated.insert(1, TranslatedPoint { same_screen: true, child: 40, dst_x: 5, dst_y: 5 });
    root_only.add(40, true, false, rect(0, 0, 10, 10, 0));
    root_only.children.insert(1, vec![40]);
    root_only.set_aware(1);
    assert_eq!(find_xdnd_target_with(&mut root_only, 1, 5, 5, 2, 3).unwrap().map(|i| i.window), Some(1));
}

#[test]
fn target_walk_skips_vanished_window_and_aborts_on_disconnect() {
    let mut vanished = FakeTree::default();
    vanished.translated.insert(1, TranslatedPoint { same_screen: true, child: 50, dst_x: 5, dst_y: 5 });
    vanished.children.insert(1, vec![51, 52, 50]);
    vanished.attrs.insert(50, Ok(None));
    vanished.attrs.insert(52, Ok(None));
    vanished.add(51, true, true, rect(0, 0, 50, 50, 0));
    vanished.set_aware(51);
    assert_eq!(find_xdnd_target_with(&mut vanished, 1, 5, 5, 2, 3).unwrap().map(|i| i.window), Some(51));

    let mut dead = FakeTree::default();
    dead.translated.insert(1, TranslatedPoint { same_screen: true, child: 3, dst_x: 5, dst_y: 5 });
    dead.children.insert(1, vec![60, 61, 3]);
    dead.attrs.insert(61, Err(Disconnected));
    dead.add(60, true, true, rect(0, 0, 50, 50, 0));
    dead.set_aware(60);
    assert_eq!(find_xdnd_target_with(&mut dead, 1, 5, 5, 2, 3), Err(Disconnected));
    assert!(!dead.probed.contains(&60));
}

#[test]
fn classify_poll_and_acquire_timestamp_exit_immediately_on_dead_socket() {
    assert_eq!(classify_poll(1, false, libc::POLLHUP, 0), PollWait::Dead);
    assert_eq!(classify_poll(1, false, libc::POLLERR, 0), PollWait::Dead);
    assert_eq!(classify_poll(1, false, libc::POLLNVAL, 0), PollWait::Dead);
    assert_eq!(classify_poll(1, false, libc::POLLIN | libc::POLLHUP, 0), PollWait::Dead);
    assert_eq!(classify_poll(1, false, libc::POLLIN, 0), PollWait::Readable);
    assert_eq!(classify_poll(1, false, 0, libc::POLLIN), PollWait::Stop);
    assert_eq!(classify_poll(1, false, libc::POLLHUP, libc::POLLIN), PollWait::Dead);
    assert_eq!(classify_poll(0, true, 0, 0), PollWait::Timeout);
    assert_eq!(classify_poll(-1, true, 0, 0), PollWait::Interrupted);
    assert_eq!(classify_poll(-1, false, 0, 0), PollWait::Dead);
    assert_eq!(classify_poll(1, false, 0, 0), PollWait::Dead);

    let t0 = crate::time::now();
    let deadline = t0 + Duration::from_millis(100);

    let mut waits = 0;
    let ts = acquire_timestamp_with(deadline, 10, 20, || t0, || Err(Disconnected), |_| {
        waits += 1;
        PollWait::Readable
    });
    assert_eq!((ts, waits), (x11::CURRENT_TIME, 0));

    let mut waits = 0;
    let ts = acquire_timestamp_with(deadline, 10, 20, || t0, || Ok(None), |_| {
        waits += 1;
        PollWait::Dead
    });
    assert_eq!((ts, waits), (x11::CURRENT_TIME, 1));

    let mut waits = 0;
    let ts = acquire_timestamp_with(deadline, 10, 20, || t0, || Ok(None), |_| {
        waits += 1;
        PollWait::Timeout
    });
    assert_eq!((ts, waits), (x11::CURRENT_TIME, 1));

    let mut evs = VecDeque::from([
        Ok(None),
        Ok(None),
        Ok(Some(XEvent::PropertyNotify(PropertyNotifyEvent {
            window: 99,
            atom: 20,
            time: 111,
            ..PropertyNotifyEvent::default()
        }))),
        Ok(Some(XEvent::PropertyNotify(PropertyNotifyEvent {
            window: 10,
            atom: 20,
            time: 4242,
            ..PropertyNotifyEvent::default()
        }))),
    ]);
    let mut poll_seq = VecDeque::from([PollWait::Interrupted, PollWait::Readable]);
    let ts = acquire_timestamp_with(
        deadline,
        10,
        20,
        || t0,
        || evs.pop_front().unwrap_or(Ok(None)),
        |_| poll_seq.pop_front().unwrap_or(PollWait::Dead),
    );
    assert_eq!(ts, 4242);
}

#[test]
fn dead_socket_in_drag_loop_cancels_once_without_spinning() {
    let mut on_poll = FakeDriver::active();
    on_poll.queue.push_back(Ok(Some(motion_ev(5, 5, 1, KeyButMask::default()))));
    on_poll.queue.push_back(Err(Disconnected));
    run_drag_loop(&mut on_poll);
    assert!(on_poll.motions.is_empty());
    assert_eq!(on_poll.wait_calls, 0);
    assert_eq!(on_poll.display_lost_calls, 1);
    assert_eq!(on_poll.outcomes, vec![DragOutcome::Cancelled]);

    let mut on_wait = FakeDriver::active();
    on_wait.waits.push_back(PollWait::Interrupted);
    on_wait.waits.push_back(PollWait::Dead);
    run_drag_loop(&mut on_wait);
    assert_eq!(on_wait.wait_calls, 2);
    assert_eq!(on_wait.display_lost_calls, 1);
    assert_eq!(on_wait.outcomes, vec![DragOutcome::Cancelled]);

    let mut on_motion = FakeDriver::active();
    on_motion.disconnect_on_motion = true;
    on_motion.queue.push_back(Ok(Some(motion_ev(1, 2, 3, KeyButMask::default()))));
    run_drag_loop(&mut on_motion);
    assert_eq!(on_motion.wait_calls, 0);
    assert_eq!(on_motion.display_lost_calls, 1);
    assert_eq!(on_motion.outcomes, vec![DragOutcome::Cancelled]);

    let mut on_flush = FakeDriver::active();
    on_flush.flush_ok = false;
    on_flush.queue.push_back(Ok(Some(motion_ev(1, 2, 3, KeyButMask::default()))));
    run_drag_loop(&mut on_flush);
    assert_eq!(on_flush.wait_calls, 0);
    assert_eq!(on_flush.display_lost_calls, 1);
    assert_eq!(on_flush.outcomes, vec![DragOutcome::Cancelled]);
}

#[test]
fn button_release_over_new_target_switches_before_drop_and_same_coords_drop_immediately() {
    struct ReleaseDriver {
        atoms: XdndAtoms,
        state: State,
        queue: VecDeque<Result<Option<XEvent>, Disconnected>>,
        effects: Vec<Effect>,
    }
    impl DragDriver for ReleaseDriver {
        fn is_finished(&self) -> bool { self.state.is_idle() }
        fn is_dragging(&self) -> bool { matches!(self.state, State::Dragging(_)) }
        fn poll_event(&mut self) -> Result<Option<XEvent>, Disconnected> {
            self.queue.pop_front().unwrap_or(Ok(None))
        }
        fn is_immediate_cancel(&self, _: &XEvent) -> bool { false }
        fn on_motion(&mut self, m: MotionNotifyEvent) -> StepControl {
            let win = if m.root_x >= 300 { 600 } else { 500 };
            let target = Some(TargetInfo { window: win, proxy: win, version: XDND_VERSION });
            let fx = step(
                &mut self.state,
                &self.atoms,
                Event::PointerMotion {
                    root_x: m.root_x,
                    root_y: m.root_y,
                    timestamp: m.time,
                    mods: mods_from_mask(m.state),
                    target,
                    is_own_window: false,
                },
            );
            self.effects.extend(fx);
            StepControl::Continue
        }
        fn on_event(&mut self, ev: XEvent) -> StepControl {
            match ev {
                XEvent::ButtonRelease(b) if b.detail == 1 => {
                    self.effects.extend(step(
                        &mut self.state,
                        &self.atoms,
                        Event::ButtonReleased { timestamp: b.time },
                    ));
                }
                XEvent::ClientMessage(cm) => {
                    let msg = decode_status(cm.data.as_data32(), &self.atoms);
                    self.effects.extend(step(
                        &mut self.state,
                        &self.atoms,
                        Event::XdndStatus {
                            target: msg.target,
                            accepted: msg.accepted,
                            want_position: msg.want_position,
                            suppress_rect: msg.suppress_rect,
                            action: msg.action,
                        },
                    ));
                }
                _ => {}
            }
            if self.state.is_idle() { StepControl::Done } else { StepControl::Continue }
        }
        fn check_cancel_and_timeout(&mut self) -> StepControl { StepControl::Continue }
        fn flush_if_needed(&mut self) -> bool { true }
        fn wait(&mut self) -> PollWait { PollWait::Stop }
        fn on_stop(&mut self) { self.state = State::Idle; }
        fn on_display_lost(&mut self) { self.state = State::Idle; }
    }

    let make_accepted = || {
        let atoms = test_atoms();
        let mut state = State::Idle;
        let t500 = TargetInfo { window: 500, proxy: 500, version: XDND_VERSION };
        drop(step(
            &mut state,
            &atoms,
            Event::Start {
                drag_id: 1,
                origin_window: 10,
                source_window: 20,
                timestamp: 1,
                offered_ops: DragOperations::COPY | DragOperations::MOVE,
                within_app: false,
                offers: vec![(400, Arc::from(b"x".as_slice()))],
                max_direct_bytes: 4096,
            },
        ));
        drop(step(
            &mut state,
            &atoms,
            Event::PointerMotion {
                root_x: 10,
                root_y: 10,
                timestamp: 2,
                mods: Mods::default(),
                target: Some(t500),
                is_own_window: false,
            },
        ));
        drop(step(
            &mut state,
            &atoms,
            Event::XdndStatus {
                target: 500,
                accepted: true,
                want_position: true,
                suppress_rect: None,
                action: XdndAction::Copy,
            },
        ));
        ReleaseDriver { atoms, state, queue: VecDeque::new(), effects: Vec::new() }
    };

    // Release directly over target 600 without a prior MotionNotify updates target & waits.
    let mut moved = make_accepted();
    moved.queue.push_back(Ok(Some(XEvent::ButtonRelease(ButtonReleaseEvent {
        detail: 1,
        root_x: 500,
        root_y: 400,
        time: 50,
        state: KeyButMask::SHIFT,
        ..ButtonReleaseEvent::default()
    }))));
    assert_eq!(drain_pending_events(&mut moved), DrainOutcome::Empty);
    assert!(moved.effects.iter().any(|e| matches!(e, Effect::SendLeave { target, .. } if target.window == 500)));
    assert!(moved.effects.iter().any(|e| matches!(e, Effect::SendEnter { target, .. } if target.window == 600)));
    assert!(moved.effects.iter().any(|e| matches!(
        e,
        Effect::SendPosition { target, root_x: 500, root_y: 400, action: XdndAction::Move, .. }
            if target.window == 600
    )));
    assert!(!moved.effects.iter().any(|e| matches!(e, Effect::SendDrop { .. })));

    let ok600 = XEvent::ClientMessage(ClientMessageEvent::new(
        32,
        20,
        STATUS_ATOM,
        [600, 0b01, pack_position_coords(0, 0), 0, moved.atoms.action_move],
    ));
    moved.queue.push_back(Ok(Some(ok600)));
    assert_eq!(drain_pending_events(&mut moved), DrainOutcome::Empty);
    assert!(moved.effects.iter().any(|e| matches!(e, Effect::SendDrop { target, .. } if target.window == 600)));

    // Release at the already-accepted (10, 10) coords drops immediately with no extra XdndPosition.
    let mut same = make_accepted();
    same.queue.push_back(Ok(Some(XEvent::ButtonRelease(ButtonReleaseEvent {
        detail: 1,
        root_x: 10,
        root_y: 10,
        time: 60,
        state: KeyButMask::default(),
        ..ButtonReleaseEvent::default()
    }))));
    assert_eq!(drain_pending_events(&mut same), DrainOutcome::Empty);
    assert!(!same.effects.iter().any(|e| matches!(e, Effect::SendPosition { .. })));
    assert!(same.effects.iter().any(|e| matches!(e, Effect::SendDrop { target, .. } if target.window == 500)));
}
