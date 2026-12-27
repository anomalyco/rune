use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rune_transfer::drag_out::{DragOperation, DragOperations};

use super::{
    DropSyncKey, DropTargetEffect, DropTargetEvent, DropTargetState, step, sync_state,
};
use crate::app::AppSpec;
use crate::overlay::{Overlay, OverlayHost, OverlayOptions, OverlaySpec, Presence};
use crate::window::{DriverBridge, FileStep};
use crate::{Cx, El, Mods, OverlayInput, TextEdit, TextStyle, Tx, el, text_input};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DropKind {
    #[default]
    None,
    Files,
    Handles,
    Text,
    TextInput,
}

#[derive(Default)]
struct DropLog {
    hovers: Vec<bool>,
    dropped_paths: Vec<Vec<PathBuf>>,
    dropped_handles: Vec<Vec<String>>,
}

#[derive(Default)]
struct DropState {
    kind: DropKind,
    modal_open: bool,
    log: Arc<Mutex<DropLog>>,
    text: String,
    edit: TextEdit,
}

fn drop_view(s: &DropState, _cx: &mut Cx<DropState>) -> El {
    let mut target = el().key("drop-target").w_full().h_full().hit();
    target = match s.kind {
        DropKind::None => target,
        DropKind::Files => target
            .on_drop_hover(|s: &mut DropState, over, _: &mut Tx| {
                s.log.lock().unwrap().hovers.push(over);
            })
            .on_drop_files(|s: &mut DropState, files, _: &mut Tx| {
                s.log.lock().unwrap().dropped_paths.push(files.to_vec());
            }),
        DropKind::Handles => target
            .on_drop_hover(|s: &mut DropState, over, _: &mut Tx| {
                s.log.lock().unwrap().hovers.push(over);
            })
            .on_drop_file_handles(|s: &mut DropState, handles, _: &mut Tx| {
                s.log.lock().unwrap().dropped_handles.push(
                    handles.iter().map(|h| h.name().to_owned()).collect(),
                );
            }),
        DropKind::Text => target.on_drop_text(|s: &mut DropState, text, _: &mut Tx| {
            s.text.push_str(text);
        }),
        DropKind::TextInput => target.child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .single_line()
                .size(200.0, 32.0)
                .on_edit(|s: &mut DropState| &mut s.edit),
        ),
    };
    let mut root = el().key("root").w_full().h_full().child(target);
    if s.modal_open {
        root = root.child(
            el().key("modal")
                .modal(true, |_: &mut DropState| {})
                .w_full()
                .h_full(),
        );
    }
    root
}

fn make_overlay(kind: DropKind) -> Overlay<DropState> {
    let initial = DropState { kind, ..Default::default() };
    let app = AppSpec::new("overlay-drop-test", (300.0, 160.0), DropState::default, drop_view);
    let spec = OverlaySpec::new("overlay-drop-test", app.size, drop_view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, initial, &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);
    overlay
}

fn make_host(kind: DropKind, input: OverlayInput) -> (OverlayHost, Arc<Mutex<DropLog>>) {
    let log = Arc::new(Mutex::new(DropLog::default()));
    let initial = DropState { kind, log: Arc::clone(&log), ..Default::default() };
    let app = AppSpec::new("overlay-drop-host", (300.0, 160.0), DropState::default, drop_view);
    let spec = OverlaySpec::new("overlay-drop-host", app.size, drop_view)
        .options(OverlayOptions { input, ..Default::default() });
    let (mut host, _handle) = OverlayHost::new(spec, initial, &app, Default::default());
    host.core.presence = Presence::Shown { occluded: false };
    host.app.rt_mut().set_viewport(app.size, 1.0);
    host.app.frame(0.0);
    host.core.dirty = false;
    (host, log)
}

fn run_sync(
    state: &mut DropTargetState,
    rt: &crate::runtime::RuntimeCore,
    shown: bool,
    presented: bool,
    takes_input: bool,
    has_window: bool,
    install_ok: bool,
    counts: &mut (usize, usize),
) -> bool {
    let mut leave = false;
    for effect in sync_state(state, rt, shown, presented, takes_input, has_window) {
        match effect {
            DropTargetEffect::Install => {
                counts.0 += 1;
                if !install_ok {
                    let _ = step(state, DropTargetEvent::InstallFailed);
                }
            }
            DropTargetEffect::Uninstall => counts.1 += 1,
            DropTargetEffect::LeaveRuntimeDrag => leave = true,
        }
    }
    leave
}

#[test]
fn drop_target_registers_only_while_mounted_and_skips_steady_frames() {
    let mut overlay = make_overlay(DropKind::None);
    let mut state = DropTargetState::default();
    let mut counts = (0usize, 0usize);

    let leave = run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(!leave);
    assert!(!state.is_registered());
    assert_eq!(counts, (0, 0));

    let steady_key = DropSyncKey::capture(overlay.rt.core(), true, true, true);
    assert!(!state.needs_probe(steady_key), "steady frame with no commit change must skip tree probe");

    overlay.rt.state.kind = DropKind::Files;
    overlay.rt.invalidate();
    overlay.rt.frame(0.0);
    let leave = run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(!leave);
    assert!(state.is_registered());
    assert_eq!(counts, (1, 0));

    let registered_key = DropSyncKey::capture(overlay.rt.core(), true, true, true);
    assert!(!state.needs_probe(registered_key), "steady registered frame must skip tree probe");
    let leave = run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(!leave);
    assert_eq!(counts, (1, 0));

    overlay.rt.state.kind = DropKind::None;
    overlay.rt.invalidate();
    overlay.rt.frame(0.0);
    let leave = run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(leave, "unregistering after unmounting targets must clear any active runtime drag");
    assert!(!state.is_registered());
    assert_eq!(counts, (1, 1));
}

#[test]
fn drop_target_waits_until_first_frame_has_presented() {
    let overlay = make_overlay(DropKind::Files);
    let mut state = DropTargetState::default();
    let mut counts = (0usize, 0usize);

    // Shown and interactive with a drop target, but not yet presented -> must not install yet.
    let key_unpresented = DropSyncKey::capture(overlay.rt.core(), true, false, true);
    assert!(!state.needs_probe(key_unpresented));
    let leave = run_sync(&mut state, overlay.rt.core(), true, false, true, true, true, &mut counts);
    assert!(!leave);
    assert!(!state.is_registered());
    assert_eq!(counts, (0, 0));

    // Once the first visible frame has presented -> installs immediately without a new commit.
    let leave = run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(!leave);
    assert!(state.is_registered());
    assert_eq!(counts, (1, 0));
}

#[test]
fn drop_target_tracks_file_handles_text_drops_and_text_inputs() {
    for kind in [DropKind::Handles, DropKind::Text, DropKind::TextInput] {
        let overlay = make_overlay(kind);
        let mut state = DropTargetState::default();
        let mut counts = (0usize, 0usize);
        run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
        assert!(state.is_registered(), "kind {kind:?} must register native drop target");
        assert_eq!(counts, (1, 0));
    }

    let mut overlay = make_overlay(DropKind::TextInput);
    let mut state = DropTargetState::default();
    let mut counts = (0usize, 0usize);
    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(state.is_registered());
    assert_eq!(counts, (1, 0));

    // Disabling text_drag_and_drop without a tree commit must unregister a text-input-only overlay.
    overlay.rt.set_text_drag_and_drop(false);
    let leave = run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(leave);
    assert!(!state.is_registered());
    assert_eq!(counts, (1, 1));

    // Re-enabling without a tree commit must re-register.
    overlay.rt.set_text_drag_and_drop(true);
    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(state.is_registered());
    assert_eq!(counts, (2, 1));
}

#[test]
fn drop_target_unregisters_when_hidden_click_through_or_modal_covered() {
    let mut overlay = make_overlay(DropKind::Files);
    let mut state = DropTargetState::default();
    let mut counts = (0usize, 0usize);

    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert_eq!(counts, (1, 0));

    // A modal without drop targets covers the background drop target -> unregister.
    overlay.rt.state.modal_open = true;
    overlay.rt.invalidate();
    overlay.rt.frame(0.0);
    let leave = run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(leave);
    assert!(!state.is_registered());
    assert_eq!(counts, (1, 1));

    // Dismissing the modal restores registration.
    overlay.rt.state.modal_open = false;
    overlay.rt.invalidate();
    overlay.rt.frame(0.0);
    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(state.is_registered());
    assert_eq!(counts, (2, 1));

    // Switching to OverlayInput::None (takes_input = false) unregisters without probing.
    let key_none = DropSyncKey::capture(overlay.rt.core(), true, true, false);
    assert!(!state.needs_probe(key_none));
    let leave = run_sync(&mut state, overlay.rt.core(), true, true, false, true, true, &mut counts);
    assert!(leave);
    assert!(!state.is_registered());
    assert_eq!(counts, (2, 2));

    // Re-enabling input without a new tree commit re-registers immediately.
    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(state.is_registered());
    assert_eq!(counts, (3, 2));

    // Hiding the overlay unregisters; re-showing re-registers without a new tree commit.
    let leave = run_sync(&mut state, overlay.rt.core(), false, true, true, true, true, &mut counts);
    assert!(leave);
    assert!(!state.is_registered());
    assert_eq!(counts, (3, 3));

    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(state.is_registered());
    assert_eq!(counts, (4, 3));
}

#[test]
fn drop_target_install_failure_waits_for_key_change_or_new_window() {
    let overlay = make_overlay(DropKind::Files);
    let mut state = DropTargetState::default();
    let mut counts = (0usize, 0usize);

    // Failed install stays unregistered and does not hot-loop on unchanged key.
    run_sync(&mut state, overlay.rt.core(), true, true, true, true, false, &mut counts);
    assert!(!state.is_registered());
    assert_eq!(counts, (1, 0));

    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(!state.is_registered());
    assert_eq!(counts, (1, 0));

    // Losing the window resets cached key so a recreated window retries registration cleanly.
    run_sync(&mut state, overlay.rt.core(), true, true, true, false, true, &mut counts);
    assert_eq!(counts, (1, 0));

    run_sync(&mut state, overlay.rt.core(), true, true, true, true, true, &mut counts);
    assert!(state.is_registered());
    assert_eq!(counts, (2, 0));

    // WindowGone on a registered target emits Uninstall once.
    let effects: Vec<_> = step(&mut state, DropTargetEvent::WindowGone).into_iter().collect();
    assert_eq!(effects, vec![DropTargetEffect::Uninstall]);
    assert!(!state.is_registered());
}

#[test]
fn flush_native_files_delivers_hover_files_handles_and_respects_input_none() {
    let path = PathBuf::from("media/note.txt");

    // 1. Native EnterWith + DropWith through OverlayCore::flush_native_files runs hover & drop.
    let (mut host, log) = make_host(DropKind::Files, OverlayInput::All);
    assert!(host.core.flush_native_files(
        &mut *host.app,
        vec![FileStep::EnterWith {
            paths: vec![path.clone()],
            at: (40.0, 40.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        }],
    ));
    assert!(host.core.dirty, "native enter step must dirty overlay for redraw");
    host.app.frame(0.0);
    host.core.dirty = false;
    assert_eq!(log.lock().unwrap().hovers, vec![true]);
    assert!(host.app.rt().dragging_files());

    assert!(host.core.flush_native_files(
        &mut *host.app,
        vec![FileStep::DropWith {
            paths: vec![path.clone()],
            at: (40.0, 40.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        }],
    ));
    assert!(host.core.dirty, "native drop step must dirty overlay for redraw");
    host.app.frame(0.0);
    {
        let log = log.lock().unwrap();
        assert_eq!(log.hovers, vec![true, false]);
        assert_eq!(log.dropped_paths, vec![vec![path.clone()]]);
    }
    assert!(!host.app.rt().dragging_files());

    // 2. El::on_drop_file_handles through OverlayCore::flush_native_files.
    let (mut handle_host, handle_log) = make_host(DropKind::Handles, OverlayInput::All);
    assert!(handle_host.core.flush_native_files(
        &mut *handle_host.app,
        vec![
            FileStep::EnterWith {
                paths: vec![path.clone()],
                at: (40.0, 40.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
            FileStep::DropWith {
                paths: vec![path.clone()],
                at: (40.0, 40.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        ],
    ));
    handle_host.app.frame(0.0);
    {
        let log = handle_log.lock().unwrap();
        assert_eq!(log.hovers, vec![true, false]);
        assert_eq!(log.dropped_handles, vec![vec!["note.txt".to_owned()]]);
    }

    // 3. OverlayInput::None discards incoming native steps and leaves any active drag hover.
    let (mut none_host, none_log) = make_host(DropKind::Files, OverlayInput::All);
    assert!(none_host.core.flush_native_files(
        &mut *none_host.app,
        vec![FileStep::EnterWith {
            paths: vec![path.clone()],
            at: (40.0, 40.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        }],
    ));
    none_host.app.frame(0.0);
    none_host.core.dirty = false;
    assert!(none_host.app.rt().dragging_files());

    none_host.core.options.input = OverlayInput::None;
    assert!(none_host.core.flush_native_files(
        &mut *none_host.app,
        vec![FileStep::DropWith {
            paths: vec![path],
            at: (40.0, 40.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        }],
    ));
    assert!(none_host.core.dirty);
    none_host.app.frame(0.0);
    {
        let log = none_log.lock().unwrap();
        assert_eq!(log.hovers, vec![true, false]);
        assert!(log.dropped_paths.is_empty(), "drop while OverlayInput::None must not fire");
    }
    assert!(!none_host.app.rt().dragging_files());
}
