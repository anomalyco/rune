use std::path::PathBuf;

use super::{
    NativeDropAction, NativeDropKey, can_register_native_drop, should_yield_cursor_to_drag,
    step_native_drop,
};
use crate::app::AppSpec;
use crate::overlay::{Overlay, OverlayOptions, OverlaySpec, Presence};
use crate::window::FileStep;
use crate::{Cx, DragOperation, DragOperations, El, Mods, OverlayInput, Tx};

#[derive(Default)]
struct DropState {
    accept: bool,
    hovers: Vec<bool>,
    dropped: Vec<Vec<PathBuf>>,
}

fn drop_view(s: &DropState, _: &mut Cx<DropState>) -> El {
    let root = crate::el().w_full().h_full().hit();
    if s.accept {
        root.on_drop_hover(|s: &mut DropState, over, _: &mut Tx| s.hovers.push(over))
            .on_drop_files(|s: &mut DropState, files, _: &mut Tx| s.dropped.push(files.to_vec()))
    } else {
        root
    }
}

fn make_drop_overlay(input: OverlayInput, accept: bool) -> Overlay<DropState> {
    let app = AppSpec::new("overlay-drop", (300.0, 160.0), DropState::default, drop_view);
    let spec = OverlaySpec::new("overlay-drop", app.size, drop_view)
        .options(OverlayOptions { input, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, DropState { accept, ..Default::default() }, &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_viewport(app.size, 1.0);
    overlay.rt.frame(0.0);
    overlay
}

#[test]
fn eligibility_requires_shown_ready_and_non_click_through_input() {
    assert!(can_register_native_drop(true, true, OverlayInput::All));
    assert!(can_register_native_drop(true, true, OverlayInput::Regions));
    assert!(!can_register_native_drop(true, true, OverlayInput::None));
    assert!(!can_register_native_drop(false, true, OverlayInput::All));
    assert!(!can_register_native_drop(true, false, OverlayInput::All));
}

#[test]
fn step_native_drop_gates_scans_and_handles_eligibility_transitions() {
    let mut last_key = None;
    let mut scans = 0usize;
    let k1 = NativeDropKey { commit: 1, modal: None, text_drag_and_drop: true };

    // Ineligible before first frame: no scan, stays unregistered.
    let act = step_native_drop(&mut last_key, false, false, k1, || { scans += 1; true });
    assert_eq!(act, NativeDropAction::Keep);
    assert_eq!(scans, 0);
    assert_eq!(last_key, None);

    // Eligible with no targets: scans once and stays unregistered.
    let act = step_native_drop(&mut last_key, false, true, k1, || { scans += 1; false });
    assert_eq!(act, NativeDropAction::Keep);
    assert_eq!(scans, 1);

    // Steady frame with same key: zero scans.
    let act = step_native_drop(&mut last_key, false, true, k1, || { scans += 1; true });
    assert_eq!(act, NativeDropAction::Keep);
    assert_eq!(scans, 1);

    // New commit mounts a drop target: installs.
    let k2 = NativeDropKey { commit: 2, ..k1 };
    let act = step_native_drop(&mut last_key, false, true, k2, || { scans += 1; true });
    assert_eq!(act, NativeDropAction::Install);
    assert_eq!(scans, 2);

    // Failed install (still unregistered) does not retry on the same key.
    let act = step_native_drop(&mut last_key, false, true, k2, || { scans += 1; true });
    assert_eq!(act, NativeDropAction::Keep);
    assert_eq!(scans, 2);

    // Modal change re-scans while registered; keeping targets leaves it installed.
    let k3 = NativeDropKey { modal: Some(7), ..k2 };
    let act = step_native_drop(&mut last_key, true, true, k3, || { scans += 1; true });
    assert_eq!(act, NativeDropAction::Keep);
    assert_eq!(scans, 3);

    // Switching to OverlayInput::None or hiding uninstalls and clears the cached key.
    let act = step_native_drop(&mut last_key, true, false, k3, || { scans += 1; true });
    assert_eq!(act, NativeDropAction::Uninstall);
    assert_eq!(scans, 3);
    assert_eq!(last_key, None);

    // Becoming eligible again on the same commit re-scans and re-installs.
    let act = step_native_drop(&mut last_key, false, true, k3, || { scans += 1; true });
    assert_eq!(act, NativeDropAction::Install);
    assert_eq!(scans, 4);

    // Unmounting the last drop target (or disabling text DnD) uninstalls.
    let k4 = NativeDropKey { text_drag_and_drop: false, ..k3 };
    let act = step_native_drop(&mut last_key, true, true, k4, || { scans += 1; false });
    assert_eq!(act, NativeDropAction::Uninstall);
    assert_eq!(scans, 5);
}

#[test]
fn cursor_yields_while_runtime_or_native_drag_is_over() {
    assert!(!should_yield_cursor_to_drag(false, false));
    assert!(should_yield_cursor_to_drag(true, false));
    assert!(should_yield_cursor_to_drag(false, true));
    assert!(should_yield_cursor_to_drag(true, true));
}

#[test]
fn overlay_drop_key_tracks_view_targets_and_dispatches_native_steps() {
    let mut overlay = make_drop_overlay(OverlayInput::All, false);
    let mut last_key = None;
    let key = NativeDropKey::from_runtime(overlay.rt.core());
    let eligible = can_register_native_drop(
        overlay.presence.shown(),
        true,
        overlay.options.input.resolved(overlay.interactive),
    );
    let act = step_native_drop(&mut last_key, false, eligible, key, || {
        let (files, text) = overlay.rt.core().drop_target_kinds();
        files || text
    });
    assert_eq!(act, NativeDropAction::Keep);

    // Mount drop handlers and rebuild.
    overlay.rt.state.accept = true;
    overlay.rt.invalidate();
    overlay.rt.frame(1.0 / 60.0);
    let key = NativeDropKey::from_runtime(overlay.rt.core());
    let act = step_native_drop(&mut last_key, false, eligible, key, || {
        let (files, text) = overlay.rt.core().drop_target_kinds();
        files || text
    });
    assert_eq!(act, NativeDropAction::Install);

    // Native EnterWith -> MoveWith -> DropWith steps drive hover and drop callbacks.
    let path = PathBuf::from("note.txt");
    let queued = overlay.core.files.dispatch_steps(
        overlay.rt.core_mut(),
        vec![
            FileStep::EnterWith {
                paths: vec![path.clone()],
                at: (40.0, 40.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
            FileStep::MoveWith {
                at: (60.0, 50.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        ],
        |_| None,
        |_| None,
    );
    assert!(queued);
    assert!(overlay.rt.dragging_files());
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.hovers, vec![true]);

    let dropped = overlay.core.files.dispatch_steps(
        overlay.rt.core_mut(),
        vec![FileStep::DropWith {
            paths: vec![path.clone()],
            at: (60.0, 50.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        }],
        |_| None,
        |_| None,
    );
    assert!(dropped);
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.dragging_files());
    assert_eq!(overlay.rt.state.hovers, vec![true, false]);
    assert_eq!(overlay.rt.state.dropped, vec![vec![path]]);

    // Click-through overlays never register even when drop handlers are mounted.
    let click_through = can_register_native_drop(true, true, OverlayInput::None);
    let act = step_native_drop(&mut last_key, true, click_through, key, || true);
    assert_eq!(act, NativeDropAction::Uninstall);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn sync_native_drop_target_ends_stale_drag_when_ineligible() {
    let mut overlay = make_drop_overlay(OverlayInput::None, true);
    assert!(!overlay.core.drop_target.is_registered());
    assert!(!overlay.core.clear_native_drop_target());
    overlay.rt.drag_files(vec![PathBuf::from("stale.txt")], Some((20.0, 20.0)));
    assert!(overlay.rt.dragging_files());
    overlay.core.dirty = false;
    assert!(overlay.core.sync_native_drop_target(overlay.rt.core_mut()));
    assert!(!overlay.rt.dragging_files());
    assert!(overlay.core.dirty);
}
