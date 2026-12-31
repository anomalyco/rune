//! Unit tests for external file-drop registration, routing, and X11 XDND v5 state transitions on
//! `PopupHost` popups (#13860).

use std::path::PathBuf;

use rune_transfer::drag_out::{DragOperation, DragOperations};

use crate::window::FileStep;
use crate::{Cx, El, Mods, Tx, el, text};

use super::super::host::backend::PopupDropInterest;
use super::super::x11::dnd::{
    XdndAtoms, XdndEffect, XdndEvent, XdndState, decode_xdnd_root_pos, step_xdnd,
};
use super::*;

fn push_drop(shared: &Rc<RefCell<MockShared>>, id: PopupId, step: FileStep) {
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::FileDrop {
            id,
            step: Box::new(step),
        });
}

#[test]
fn shared_popup_receives_file_drop_hover_and_drop() {
    struct State {
        host: PopupHost,
        hovers: Vec<bool>,
        dropped: Vec<PathBuf>,
    }

    fn popup_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("drop-zone")
            .w_full()
            .h_full()
            .child(text("drop here"))
            .on_drop_hover(|s: &mut State, over, _: &mut Tx| s.hovers.push(over))
            .on_drop_files(|s: &mut State, files, _: &mut Tx| s.dropped.extend(files.iter().cloned()))
    }

    let (host, shared) = host_with_mock();
    let mut state = State {
        host,
        hovers: Vec::new(),
        dropped: Vec::new(),
    };
    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 40.0, (200.0, 120.0)))
        .dismiss_on_outside_click(false)
        .dismiss_on_parent_deactivate(false);
    let PopupOutcome::Native(handle) = state.host.open_shared(&spec, popup_view) else {
        panic!("expected native mock popup");
    };
    let id = handle.id();
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id,
            serial: 1,
            rect: PopupAnchorRect::new(20.0, 40.0, 200.0, 120.0),
        });
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    assert_eq!(
        shared.borrow().drop_interests,
        vec![(
            id,
            PopupDropInterest {
                files: true,
                text: false,
            }
        )]
    );

    let file = PathBuf::from("/tmp/dropped.txt");
    push_drop(
        &shared,
        id,
        FileStep::EnterWith {
            paths: vec![file.clone()],
            at: (50.0, 50.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        },
    );
    let (_, mutated) = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    assert!(mutated);
    assert_eq!(state.hovers, vec![true]);
    assert!(state.dropped.is_empty());

    push_drop(
        &shared,
        id,
        FileStep::MoveWith {
            at: (80.0, 60.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        },
    );
    push_drop(
        &shared,
        id,
        FileStep::DropWith {
            paths: vec![file.clone()],
            at: (80.0, 60.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        },
    );
    let (_, mutated) = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    assert!(mutated);
    assert_eq!(state.hovers, vec![true, false]);
    assert_eq!(state.dropped, vec![file]);
}

#[test]
fn stateful_popup_receives_file_drop_and_leave() {
    struct Local {
        hovers: Rc<RefCell<Vec<bool>>>,
        dropped: Rc<RefCell<Vec<PathBuf>>>,
    }

    fn view(_: &Local, _: &mut Cx<Local>) -> El {
        el().key("local-drop")
            .w_full()
            .h_full()
            .on_drop_hover(|s: &mut Local, over, _: &mut Tx| s.hovers.borrow_mut().push(over))
            .on_drop_files(|s: &mut Local, files, _: &mut Tx| {
                s.dropped.borrow_mut().extend(files.iter().cloned());
            })
    }

    let (mut host, shared) = host_with_mock();
    let hovers = Rc::new(RefCell::new(Vec::new()));
    let dropped = Rc::new(RefCell::new(Vec::new()));
    let (h_init, d_init) = (Rc::clone(&hovers), Rc::clone(&dropped));
    let PopupOutcome::Native(handle) = host.open_stateful(
        &PopupSpec::new(sample_placement()),
        move |_| Local {
            hovers: h_init,
            dropped: d_init,
        },
        view,
    ) else {
        panic!("expected native mock popup");
    };
    let id = handle.id();
    map_popup(&mut host, &shared, id, PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0), 1);

    let file = PathBuf::from("/tmp/local.txt");
    push_drop(&shared, id, FileStep::Enter(vec![file.clone()], Some((20.0, 20.0))));
    let _ = host.poll_events();
    push_drop(&shared, id, FileStep::Leave);
    let _ = host.poll_events();
    push_drop(&shared, id, FileStep::Enter(vec![file.clone()], Some((20.0, 20.0))));
    push_drop(&shared, id, FileStep::Drop(vec![file.clone()], Some((20.0, 20.0))));
    let _ = host.poll_events();

    assert_eq!(*hovers.borrow(), vec![true, false, true, false]);
    assert_eq!(*dropped.borrow(), vec![file]);
}

#[test]
fn passive_and_non_drop_popups_stay_unregistered_and_ignore_drops() {
    struct State {
        host: PopupHost,
        dropped: Vec<PathBuf>,
    }

    fn plain_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(text("plain"))
    }

    fn passive_drop_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("passive-drop")
            .w_full()
            .h_full()
            .on_drop_files(|s: &mut State, files, _: &mut Tx| s.dropped.extend(files.iter().cloned()))
    }

    let (host, shared) = host_with_mock();
    let mut state = State {
        host,
        dropped: Vec::new(),
    };
    let PopupOutcome::Native(plain) =
        state.host.open_shared(&PopupSpec::new(sample_placement()), plain_view)
    else {
        panic!("expected plain popup");
    };
    let PopupOutcome::Native(passive) = state.host.open_shared(
        &PopupSpec::new(sample_placement()).passive(true),
        passive_drop_view,
    ) else {
        panic!("expected passive popup");
    };
    for (serial, id) in [(1, plain.id()), (2, passive.id())] {
        shared
            .borrow_mut()
            .pending_events
            .push_back(BackendEvent::Configured {
                id,
                serial,
                rect: PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0),
            });
    }
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    assert!(shared.borrow().drop_interests.is_empty());

    push_drop(
        &shared,
        passive.id(),
        FileStep::Drop(vec![PathBuf::from("/tmp/ignored.txt")], Some((10.0, 10.0))),
    );
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    assert!(state.dropped.is_empty());
}

#[test]
fn shared_popup_unregisters_drop_target_when_handler_unmounts() {
    struct State {
        host: PopupHost,
        accept: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let base = el().key("toggle").w_full().h_full();
        if s.accept {
            base.on_drop_files(|_: &mut State, _, _: &mut Tx| {})
        } else {
            base
        }
    }

    let (host, shared) = host_with_mock();
    let mut state = State { host, accept: true };
    let PopupOutcome::Native(handle) =
        state.host.open_shared(&PopupSpec::new(sample_placement()), view)
    else {
        panic!("expected popup");
    };
    let id = handle.id();
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured {
            id,
            serial: 1,
            rect: PopupAnchorRect::new(40.0, 56.0, 180.0, 120.0),
        });
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    state.accept = false;
    assert!(state.host.request_redraw(id));
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    assert_eq!(
        shared.borrow().drop_interests,
        vec![
            (id, PopupDropInterest { files: true, text: false }),
            (id, PopupDropInterest { files: false, text: false }),
        ]
    );
}

fn sample_xdnd_atoms() -> XdndAtoms {
    XdndAtoms {
        aware: 1,
        enter: 2,
        position: 3,
        status: 4,
        leave: 5,
        drop: 6,
        finished: 7,
        selection: 8,
        type_list: 9,
        action_copy: 10,
        action_move: 11,
        action_link: 12,
        action_ask: 13,
        action_private: 14,
        text_uri_list: 15,
    }
}

#[test]
fn x11_xdnd_state_machine_eager_deferred_reject_and_cleanup() {
    let atoms = sample_xdnd_atoms();
    let id = PopupId::from_raw(7);
    let (target, source) = (100, 200);

    // Signed 16-bit root coordinate decoding.
    let packed = (((-12i16 as u16) as u32) << 16) | (340u16 as u32);
    assert_eq!(decode_xdnd_root_pos(packed), (-12, 340));

    // 1. Eager hover selection -> move -> drop.
    let mut state = XdndState::Idle;
    assert!(step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Enter { id, target, source, version: 5, has_uri_list: true },
    )
    .is_empty());
    let pos_eff = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Position { target, source, at: (10.0, 20.0), time: 42, action_atom: atoms.action_copy },
    );
    assert_eq!(
        pos_eff,
        vec![
            XdndEffect::ConvertSelection { requestor: target, time: 42 },
            XdndEffect::SendStatus { target, source, accepted: true, action_atom: atoms.action_copy },
        ]
    );
    let sel_eff = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Selection {
            requestor: target,
            bytes: Some(b"file:///tmp/a.txt\r\n".to_vec()),
        },
    );
    assert!(matches!(
        sel_eff.as_slice(),
        [XdndEffect::Emit { id: got, step: FileStep::EnterWith { paths, at: (10.0, 20.0), .. } }]
            if *got == id && paths == &[PathBuf::from("/tmp/a.txt")]
    ));
    let drop_eff = step_xdnd(&mut state, &atoms, XdndEvent::Drop { target, source, time: 43 });
    assert!(matches!(
        drop_eff.as_slice(),
        [
            XdndEffect::Emit { step: FileStep::DropWith { paths, .. }, .. },
            XdndEffect::SendFinished { accepted: true, action_atom, .. },
        ] if paths == &[PathBuf::from("/tmp/a.txt")] && *action_atom == atoms.action_copy
    ));
    assert_eq!(state, XdndState::Idle);

    // 2. Source defers selection until XdndDrop.
    let _ = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Enter { id, target, source, version: 5, has_uri_list: true },
    );
    let _ = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Position { target, source, at: (5.0, 6.0), time: 1, action_atom: atoms.action_copy },
    );
    assert!(step_xdnd(&mut state, &atoms, XdndEvent::Selection { requestor: target, bytes: None }).is_empty());
    let retry = step_xdnd(&mut state, &atoms, XdndEvent::Drop { target, source, time: 2 });
    assert_eq!(retry, vec![XdndEffect::ConvertSelection { requestor: target, time: 2 }]);
    let done = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Selection { requestor: target, bytes: Some(b"file:///tmp/b.txt\n".to_vec()) },
    );
    assert!(matches!(
        done.as_slice(),
        [
            XdndEffect::Emit { step: FileStep::DropWith { paths, .. }, .. },
            XdndEffect::SendFinished { accepted: true, .. },
        ] if paths == &[PathBuf::from("/tmp/b.txt")]
    ));

    // 3. Feedback refusal rejects status and drop, and emits Leave after hover.
    let _ = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Enter { id, target, source, version: 5, has_uri_list: true },
    );
    let _ = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Position { target, source, at: (1.0, 1.0), time: 10, action_atom: atoms.action_copy },
    );
    let _ = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Selection { requestor: target, bytes: Some(b"file:///tmp/c.txt\n".to_vec()) },
    );
    let _ = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Feedback { id, accepted: DragOperations::NONE, preferred: None },
    );
    let refused = step_xdnd(&mut state, &atoms, XdndEvent::Drop { target, source, time: 11 });
    assert_eq!(
        refused,
        vec![
            XdndEffect::Emit { id, step: FileStep::Leave },
            XdndEffect::SendFinished { target, source, accepted: false, action_atom: 0 },
        ]
    );

    // 4. TargetRemoved while awaiting drop sends rejected XdndFinished.
    let _ = step_xdnd(
        &mut state,
        &atoms,
        XdndEvent::Enter { id, target, source, version: 5, has_uri_list: true },
    );
    let _ = step_xdnd(&mut state, &atoms, XdndEvent::Drop { target, source, time: 20 });
    let removed = step_xdnd(&mut state, &atoms, XdndEvent::TargetRemoved { target });
    assert_eq!(
        removed,
        vec![XdndEffect::SendFinished { target, source, accepted: false, action_atom: 0 }]
    );
    assert_eq!(state, XdndState::Idle);
}
