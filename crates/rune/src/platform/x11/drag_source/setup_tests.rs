use std::collections::HashMap;
use std::sync::Arc;

use super::machine::{Effect, Event, State, TargetInfo, step};
use super::protocol::{XDND_VERSION, XdndAction, XdndAtoms};
use super::setup::{
    AcquiredDragWindow, GrabSessionOps, PointerGrabOutcome, SOURCE_WINDOW_SPEC, SourceWindowSpec,
    acquire_drag_session,
};
use crate::Mods;
use crate::drag_out::{DragOperations, DragOutcome};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Op {
    Create(u32, SourceWindowSpec),
    WriteProps(u32),
    AcquireTimestamp(u32),
    ClaimSelection(u32, u32),
    Map(u32),
    UngrabOrigin,
    GrabPointer(u32, PointerGrabOutcome),
    GrabKeyboard(u32, bool),
    QueryPointer,
    UngrabInput,
    Destroy(u32),
}

#[derive(Clone, Copy, Debug)]
struct FakeWindow {
    spec: SourceWindowSpec,
    mapped: bool,
    destroyed: bool,
}

impl FakeWindow {
    /// Models X11 viewability for a child of root: override-redirect windows become viewable
    /// synchronously upon `MapWindow`, while unmapped windows are never viewable.
    fn is_viewable(&self) -> bool {
        !self.destroyed && self.mapped && self.spec.override_redirect
    }
}

struct FakeX11Server {
    next_xid: u32,
    windows: HashMap<u32, FakeWindow>,
    origin_pointer_grabbed: bool,
    pointer_grab_window: Option<u32>,
    keyboard_grab_window: Option<u32>,
    selection_owner: Option<u32>,
    fail_claim_selection: bool,
    fail_map: bool,
    forced_grab_outcome: Option<PointerGrabOutcome>,
    pointer_query: Option<(i16, i16, Mods, bool)>,
    ops: Vec<Op>,
}

impl FakeX11Server {
    fn new() -> Self {
        Self {
            next_xid: 500,
            windows: HashMap::new(),
            origin_pointer_grabbed: true,
            pointer_grab_window: None,
            keyboard_grab_window: None,
            selection_owner: None,
            fail_claim_selection: false,
            fail_map: false,
            forced_grab_outcome: None,
            pointer_query: Some((130, 80, Mods::default(), true)),
            ops: Vec::new(),
        }
    }
}

impl GrabSessionOps for FakeX11Server {
    fn create_source_window(&mut self, spec: SourceWindowSpec) -> Option<u32> {
        let xid = self.next_xid;
        self.next_xid += 1;
        self.windows.insert(xid, FakeWindow { spec, mapped: false, destroyed: false });
        self.ops.push(Op::Create(xid, spec));
        Some(xid)
    }

    fn write_xdnd_properties(&mut self, source_window: u32) {
        self.ops.push(Op::WriteProps(source_window));
    }

    fn acquire_timestamp(&mut self, source_window: u32) -> u32 {
        self.ops.push(Op::AcquireTimestamp(source_window));
        42_000
    }

    fn claim_selection(&mut self, source_window: u32, timestamp: u32) -> bool {
        self.ops.push(Op::ClaimSelection(source_window, timestamp));
        if self.fail_claim_selection {
            return false;
        }
        self.selection_owner = Some(source_window);
        true
    }

    fn map_source_window(&mut self, source_window: u32) -> bool {
        self.ops.push(Op::Map(source_window));
        if self.fail_map {
            return false;
        }
        if let Some(win) = self.windows.get_mut(&source_window) {
            win.mapped = true;
            true
        } else {
            false
        }
    }

    fn ungrab_origin_pointer(&mut self) {
        self.origin_pointer_grabbed = false;
        self.ops.push(Op::UngrabOrigin);
    }

    fn grab_pointer(&mut self, grab_window: u32) -> PointerGrabOutcome {
        let outcome = if let Some(forced) = self.forced_grab_outcome {
            forced
        } else if !self.windows.get(&grab_window).is_some_and(FakeWindow::is_viewable) {
            PointerGrabOutcome::NotViewable
        } else if self.origin_pointer_grabbed {
            PointerGrabOutcome::AlreadyGrabbed
        } else {
            self.pointer_grab_window = Some(grab_window);
            PointerGrabOutcome::Success
        };
        self.ops.push(Op::GrabPointer(grab_window, outcome));
        outcome
    }

    fn grab_keyboard(&mut self, grab_window: u32) {
        let viewable = self.windows.get(&grab_window).is_some_and(FakeWindow::is_viewable);
        if viewable {
            self.keyboard_grab_window = Some(grab_window);
        }
        self.ops.push(Op::GrabKeyboard(grab_window, viewable));
    }

    fn query_root_pointer(&mut self) -> Option<(i16, i16, Mods, bool)> {
        self.ops.push(Op::QueryPointer);
        self.pointer_query
    }

    fn ungrab_input(&mut self) {
        self.pointer_grab_window = None;
        self.keyboard_grab_window = None;
        self.ops.push(Op::UngrabInput);
    }

    fn destroy_source_window(&mut self, source_window: u32) {
        if let Some(win) = self.windows.get_mut(&source_window) {
            win.mapped = false;
            win.destroyed = true;
        }
        if self.selection_owner == Some(source_window) {
            self.selection_owner = None;
        }
        self.ops.push(Op::Destroy(source_window));
    }
}

fn test_atoms() -> XdndAtoms {
    XdndAtoms {
        aware: 100,
        selection: 101,
        enter: 102,
        position: 103,
        status: 104,
        type_list: 105,
        action_list: 106,
        action_description: 107,
        drop: 108,
        leave: 109,
        finished: 110,
        proxy: 111,
        action_copy: 200,
        action_move: 201,
        action_link: 202,
        action_ask: 203,
        action_private: 204,
        targets: 300,
        timestamp: 301,
        incr: 302,
    }
}

#[test]
fn acquire_drag_session_maps_override_redirect_input_only_source_before_grabs() {
    let mut server = FakeX11Server::new();
    let acquired = acquire_drag_session(&mut server).expect("mapped source window allows grab");
    let win = acquired.source_window;

    assert_eq!(
        acquired,
        AcquiredDragWindow {
            source_window: win,
            timestamp: 42_000,
            initial_pointer: (130, 80, Mods::default()),
        }
    );
    let created_spec = server.windows[&win].spec;
    assert!(created_spec.input_only);
    assert!(created_spec.override_redirect);
    assert!(created_spec.x < 0 && created_spec.y < 0);
    assert_eq!((created_spec.width, created_spec.height), (1, 1));
    assert!(server.windows[&win].is_viewable());
    assert_eq!(server.pointer_grab_window, Some(win));
    assert_eq!(server.keyboard_grab_window, Some(win));
    assert_eq!(server.selection_owner, Some(win));

    assert_eq!(
        server.ops,
        vec![
            Op::Create(win, SOURCE_WINDOW_SPEC),
            Op::WriteProps(win),
            Op::AcquireTimestamp(win),
            Op::ClaimSelection(win, 42_000),
            Op::Map(win),
            Op::UngrabOrigin,
            Op::GrabPointer(win, PointerGrabOutcome::Success),
            Op::GrabKeyboard(win, true),
            Op::QueryPointer,
        ]
    );
}

#[test]
fn acquire_drag_session_cleans_up_when_map_or_grab_or_selection_fails() {
    // Selection claim fails -> destroys source window without mapping or ungrabbing origin.
    let mut server = FakeX11Server::new();
    server.fail_claim_selection = true;
    assert!(acquire_drag_session(&mut server).is_none());
    assert!(server.origin_pointer_grabbed);
    assert!(!server.ops.iter().any(|op| matches!(op, Op::Map(_) | Op::UngrabOrigin | Op::GrabPointer(..))));
    assert!(server.windows[&500].destroyed);

    // Map fails -> destroys source window without ungrabbing origin or attempting GrabPointer.
    let mut server = FakeX11Server::new();
    server.fail_map = true;
    assert!(acquire_drag_session(&mut server).is_none());
    assert!(server.origin_pointer_grabbed);
    assert!(!server.ops.iter().any(|op| matches!(op, Op::UngrabOrigin | Op::GrabPointer(..))));
    assert!(server.windows[&500].destroyed);

    // GrabPointer returns NotViewable or AlreadyGrabbed -> destroys window and skips keyboard grab.
    for outcome in [PointerGrabOutcome::NotViewable, PointerGrabOutcome::AlreadyGrabbed, PointerGrabOutcome::Other] {
        let mut server = FakeX11Server::new();
        server.forced_grab_outcome = Some(outcome);
        assert!(acquire_drag_session(&mut server).is_none());
        assert_eq!(server.pointer_grab_window, None);
        assert_eq!(server.keyboard_grab_window, None);
        assert!(server.windows[&500].destroyed);
        assert!(!server.ops.iter().any(|op| matches!(op, Op::GrabKeyboard(..))));
    }
}

#[test]
fn acquire_drag_session_ungrabs_and_destroys_on_early_button_release_or_query_error() {
    for query in [Some((130, 80, Mods::default(), false)), None] {
        let mut server = FakeX11Server::new();
        server.pointer_query = query;
        assert!(acquire_drag_session(&mut server).is_none());
        assert_eq!(server.pointer_grab_window, None);
        assert_eq!(server.keyboard_grab_window, None);
        assert!(server.windows[&500].destroyed);
        assert_eq!(server.ops.last(), Some(&Op::Destroy(500)));
        assert!(server.ops.contains(&Op::UngrabInput));
    }
}

#[test]
fn drop_and_cancel_ungrab_before_finishing_while_keeping_source_window_alive_for_transfer() {
    let atoms = test_atoms();
    let target = TargetInfo { window: 900, proxy: 900, version: XDND_VERSION };
    let mut server = FakeX11Server::new();
    let acquired = acquire_drag_session(&mut server).expect("session starts");

    let mut state = State::Idle;
    let _ = step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 1,
            origin_window: 100,
            source_window: acquired.source_window,
            timestamp: acquired.timestamp,
            offered_ops: DragOperations::COPY,
            within_app: false,
            offers: vec![(401, Arc::from(b"hello".as_slice()))],
            max_direct_bytes: 4096,
        },
    );
    let enter_fx = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 130,
            root_y: 80,
            timestamp: 42_010,
            mods: Mods::default(),
            target: Some(target),
            is_own_window: false,
        },
    );
    assert!(enter_fx.iter().any(|e| matches!(e, Effect::SendEnter { source_window, .. } if *source_window == acquired.source_window)));
    let _ = step(
        &mut state,
        &atoms,
        Event::XdndStatus {
            target: target.window,
            accepted: true,
            want_position: false,
            suppress_rect: None,
            action: XdndAction::Copy,
        },
    );

    // Releasing over an accepted target emits UngrabAndHideIcon (ungrab + unmap source window)
    // before SendDrop, while staying in Dropped so SelectionRequest and XdndFinished succeed.
    let drop_fx = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 42_500 });
    let ungrab_pos = drop_fx.iter().position(|e| matches!(e, Effect::UngrabAndHideIcon)).expect("ungrab on release");
    let drop_pos = drop_fx.iter().position(|e| matches!(e, Effect::SendDrop { .. })).expect("send drop");
    assert!(ungrab_pos < drop_pos);
    assert!(!state.is_idle());

    let sel_fx = step(
        &mut state,
        &atoms,
        Event::SelectionRequest {
            requestor: target.window,
            selection: atoms.selection,
            target_atom: 401,
            property: 777,
            time: 42_500,
        },
    );
    assert!(sel_fx.iter().any(|e| matches!(e, Effect::ReplySelectionDirect { bytes, .. } if bytes == b"hello")));

    let fin_fx = step(
        &mut state,
        &atoms,
        Event::XdndFinished { target: target.window, accepted: true, action: XdndAction::Copy },
    );
    assert!(fin_fx.contains(&Effect::Complete { drag_id: 1, outcome: DragOutcome::Copied }));
    assert!(state.is_idle());

    // Releasing over a window with no XDND support emits UngrabAndHideIcon and reports NotAccepted.
    let _ = step(
        &mut state,
        &atoms,
        Event::Start {
            drag_id: 2,
            origin_window: 100,
            source_window: acquired.source_window,
            timestamp: acquired.timestamp,
            offered_ops: DragOperations::COPY,
            within_app: false,
            offers: vec![(401, Arc::from(b"hello".as_slice()))],
            max_direct_bytes: 4096,
        },
    );
    let _ = step(
        &mut state,
        &atoms,
        Event::PointerMotion {
            root_x: 130,
            root_y: 80,
            timestamp: 43_000,
            mods: Mods::default(),
            target: None,
            is_own_window: false,
        },
    );
    let cancel_fx = step(&mut state, &atoms, Event::ButtonReleased { timestamp: 43_500 });
    assert!(cancel_fx.contains(&Effect::UngrabAndHideIcon));
    assert!(cancel_fx.contains(&Effect::Complete { drag_id: 2, outcome: DragOutcome::NotAccepted }));
    assert!(state.is_idle());
}