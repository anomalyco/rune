use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use super::{DialogSuspend, DialogSuspendEffect, DialogSuspendEvent, step};
use crate::file_dialog::{
    DialogAnswer, DialogOutcome, FileDialogKind, FileDialogOptions, FileHandle, PhotoPickerError,
    PhotoPickerOptions, SaveFileChoice,
};
use crate::overlay::headless::HeadlessOverlay;
use crate::overlay::{Overlay, OverlayDefaults, OverlayHost, OverlaySpec, make_pending_overlay};
use crate::app::{AppSpec, Args};
use crate::tooling::tree_json_core;
use crate::{Cx, El, el};

#[derive(Default)]
struct State {
    single: Option<Result<Option<PathBuf>, String>>,
    many: Option<Result<Option<Vec<PathBuf>>, String>>,
    saved: Option<Result<Option<PathBuf>, String>>,
    saved_filter: Option<Result<Option<SaveFileChoice>, String>>,
    folder: Option<Result<Option<PathBuf>, String>>,
    pick_one: Option<Result<Option<PathBuf>, String>>,
    pick_many: Option<Result<Option<Vec<PathBuf>>, String>>,
    pick_save: Option<Result<Option<PathBuf>, String>>,
    image_save: Arc<Mutex<Option<Result<Option<PathBuf>, String>>>>,
    photos: Option<PhotoPickerError>,
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    el().key("overlay-root").size(200.0, 80.0)
}

fn host_app() -> AppSpec<()> {
    AppSpec::new("Host", (400.0, 300.0), || (), |_, _| el())
}

fn spec(name: &'static str, suspend: bool) -> OverlaySpec<State> {
    OverlaySpec::new(name, (200.0, 80.0), view).suspend_during_file_dialog(suspend)
}

#[allow(clippy::type_complexity)]
struct ManualDialog {
    slot: Arc<Mutex<(Option<DialogOutcome>, Option<Waker>)>>,
    dropped: Arc<AtomicBool>,
}

impl Future for ManualDialog {
    type Output = DialogOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.slot.lock().unwrap();
        if let Some(outcome) = guard.0.take() {
            Poll::Ready(outcome)
        } else {
            guard.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl Drop for ManualDialog {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

#[allow(clippy::type_complexity)]
fn manual_dialog() -> (
    ManualDialog,
    Arc<Mutex<(Option<DialogOutcome>, Option<Waker>)>>,
    Arc<AtomicBool>,
) {
    let slot = Arc::new(Mutex::new((None, None)));
    let dropped = Arc::new(AtomicBool::new(false));
    (
        ManualDialog {
            slot: Arc::clone(&slot),
            dropped: Arc::clone(&dropped),
        },
        slot,
        dropped,
    )
}

#[test]
fn dialog_suspend_machine_covers_sync_explicit_show_explicit_hide_and_policy_toggle() {
    let mut state = DialogSuspend::Idle;

    // Hidden overlay or opt-out policy never suspends.
    assert!(step(&mut state, DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: false }).is_empty());
    assert_eq!(state, DialogSuspend::Idle);
    assert!(step(&mut state, DialogSuspendEvent::Sync { dialogs_active: true, policy: false, shown: true }).is_empty());
    assert_eq!(state, DialogSuspend::Idle);

    // Shown overlay with policy enabled suspends and later restores.
    let effects = step(&mut state, DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: true });
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![DialogSuspendEffect::SuspendHide]);
    assert_eq!(state, DialogSuspend::Suspended);

    // Staying active while already suspended is idempotent.
    assert!(step(&mut state, DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: false }).is_empty());
    assert_eq!(state, DialogSuspend::Suspended);

    // Ending all file dialogs restores immediately.
    let effects = step(&mut state, DialogSuspendEvent::Sync { dialogs_active: false, policy: true, shown: false });
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![DialogSuspendEffect::RestoreShow]);
    assert_eq!(state, DialogSuspend::Idle);

    // Explicit show while dialogs are active enters Suspended without showing over the picker.
    let effects = step(&mut state, DialogSuspendEvent::ExplicitShow { dialogs_active: true, policy: true });
    assert!(effects.is_empty());
    assert_eq!(state, DialogSuspend::Suspended);

    // Explicit hide while suspended clears suspension so it never auto-reappears later.
    assert!(step(&mut state, DialogSuspendEvent::ExplicitHide).is_empty());
    assert_eq!(state, DialogSuspend::Idle);
    assert!(step(&mut state, DialogSuspendEvent::Sync { dialogs_active: false, policy: true, shown: false }).is_empty());

    // Runtime policy toggle off while suspended restores immediately; toggle on while active suspends.
    let effects = step(&mut state, DialogSuspendEvent::PolicyChanged { dialogs_active: true, policy: true, shown: true });
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![DialogSuspendEffect::SuspendHide]);
    assert_eq!(state, DialogSuspend::Suspended);
    let effects = step(&mut state, DialogSuspendEvent::PolicyChanged { dialogs_active: true, policy: false, shown: false });
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![DialogSuspendEffect::RestoreShow]);
    assert_eq!(state, DialogSuspend::Idle);

    // Explicit show when no dialogs are active (or policy is false) emits ShowNow.
    assert_eq!(
        step(&mut state, DialogSuspendEvent::ExplicitShow { dialogs_active: false, policy: true }).into_iter().collect::<Vec<_>>(),
        vec![DialogSuspendEffect::ShowNow]
    );
    assert_eq!(
        step(&mut state, DialogSuspendEvent::ExplicitShow { dialogs_active: true, policy: false }).into_iter().collect::<Vec<_>>(),
        vec![DialogSuspendEffect::ShowNow]
    );
}

#[test]
fn suspend_during_file_dialog_handle_and_deferred_builder_preserve_overrides() {
    let app = host_app();
    let (ov_default, h_default) = Overlay::new(spec("def", false), State::default(), &app);
    assert!(!ov_default.suspend_during_file_dialog);
    assert!(!h_default.suspends_during_file_dialog());

    let (ov_opt, h_opt) = Overlay::new(spec("opt", true), State::default(), &app);
    assert!(ov_opt.suspend_during_file_dialog);
    assert!(h_opt.suspends_during_file_dialog());

    h_opt.set_suspend_during_file_dialog(false);
    assert!(!h_opt.suspends_during_file_dialog());
    h_opt.set_suspend_during_file_dialog(true);
    assert!(h_opt.suspends_during_file_dialog());
    {
        let q = crate::sync::lock_unpoisoned(&ov_opt.shared.core.requests);
        assert_eq!(q.suspend_during_file_dialog, Some(true));
    }
    h_opt.close();
    h_opt.set_suspend_during_file_dialog(false);
    assert!(h_opt.suspends_during_file_dialog(), "closed handle ignores further toggles");

    // Pre-build toggle on a deferred `make_pending_overlay` handle must survive build_parts.
    let (builder, pending_handle) = make_pending_overlay(|| (spec("dyn", true), State::default()));
    pending_handle.set_suspend_during_file_dialog(false);
    assert!(!pending_handle.suspends_during_file_dialog());
    let defaults = OverlayDefaults::from_spec(&app, Default::default(), None, crate::PrewarmEffects::NONE, None);
    let _built = builder(&defaults).expect("pending overlay builds");
    assert!(!pending_handle.suspends_during_file_dialog());
}

#[test]
fn shown_overlay_opens_every_standalone_file_dialog_method() {
    let app = host_app();
    let (mut ov, _handle) = Overlay::new(spec("picker", false), State::default(), &app);
    ov.mark_shown_for_test();
    ov.rt.frame(1.0 / 60.0);

    let seen: Arc<Mutex<Vec<(FileDialogKind, bool, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let run_mock = |ov: &mut Overlay<State>, answer: DialogAnswer| {
        let seen = Arc::clone(&seen);
        let answered = ov.open_file_dialog_with(move |kind, multiple, opts| {
            seen.lock().unwrap().push((kind, multiple, opts.title));
            Box::pin(std::future::ready(Ok(answer)))
        });
        assert!(answered, "immediate mock outcome queues callback");
        ov.rt.frame(1.0 / 60.0);
    };

    // 1. open_file
    ov.rt.update(|_, tx| {
        tx.open_file(FileDialogOptions { title: "Open".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Single(Some(PathBuf::from("/ov/a.txt"))));
    assert_eq!(ov.rt.state.single, Some(Ok(Some(PathBuf::from("/ov/a.txt")))));

    // 2. open_files
    ov.rt.update(|_, tx| {
        tx.open_files(FileDialogOptions { title: "OpenMany".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.many = Some(res.map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Many(Some(vec![PathBuf::from("/ov/1.png"), PathBuf::from("/ov/2.png")])));
    assert_eq!(ov.rt.state.many, Some(Ok(Some(vec![PathBuf::from("/ov/1.png"), PathBuf::from("/ov/2.png")]))));

    // 3. save_file
    ov.rt.update(|_, tx| {
        tx.save_file(FileDialogOptions { title: "Save".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.saved = Some(res.map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Saved(Some(SaveFileChoice { path: PathBuf::from("/ov/out.md"), filter_index: None })));
    assert_eq!(ov.rt.state.saved, Some(Ok(Some(PathBuf::from("/ov/out.md")))));

    // 4. save_file_with_filter
    ov.rt.update(|_, tx| {
        let opts = FileDialogOptions { title: "SaveFilter".into(), ..Default::default() }
            .filter("PNG", &["png"])
            .filter("JPEG", &["jpg"]);
        tx.save_file_with_filter(opts, |s: &mut State, res, _| {
            s.saved_filter = Some(res.map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Saved(Some(SaveFileChoice { path: PathBuf::from("/ov/img.jpg"), filter_index: Some(1) })));
    assert_eq!(
        ov.rt.state.saved_filter,
        Some(Ok(Some(SaveFileChoice { path: PathBuf::from("/ov/img.jpg"), filter_index: Some(1) })))
    );

    // 5. open_folder
    ov.rt.update(|_, tx| {
        tx.open_folder(FileDialogOptions { title: "Folder".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.folder = Some(res.map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Single(Some(PathBuf::from("/ov/workspace"))));
    assert_eq!(ov.rt.state.folder, Some(Ok(Some(PathBuf::from("/ov/workspace")))));

    // 6. pick_file
    ov.rt.update(|_, tx| {
        tx.pick_file(FileDialogOptions { title: "PickOne".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.pick_one = Some(res.map(|h| h.and_then(|f| f.path().map(PathBuf::from))).map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Single(Some(PathBuf::from("/ov/pick.bin"))));
    assert_eq!(ov.rt.state.pick_one, Some(Ok(Some(PathBuf::from("/ov/pick.bin")))));

    // 7. pick_files
    ov.rt.update(|_, tx| {
        tx.pick_files(FileDialogOptions { title: "PickMany".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.pick_many = Some(
                res.map(|opt| opt.map(|hs| hs.into_iter().filter_map(|h| h.path().map(PathBuf::from)).collect()))
                    .map_err(|e| e.0),
            );
        });
    });
    run_mock(&mut ov, DialogAnswer::Handles(Some(vec![FileHandle::from_path("/ov/p1"), FileHandle::from_path("/ov/p2")])));
    assert_eq!(ov.rt.state.pick_many, Some(Ok(Some(vec![PathBuf::from("/ov/p1"), PathBuf::from("/ov/p2")]))));

    // 8. pick_save_file
    ov.rt.update(|_, tx| {
        tx.pick_save_file(FileDialogOptions { title: "PickSave".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.pick_save = Some(res.map(|h| h.and_then(|f| f.path().map(PathBuf::from))).map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Saved(Some(SaveFileChoice { path: PathBuf::from("/ov/save_handle.txt"), filter_index: None })));
    assert_eq!(ov.rt.state.pick_save, Some(Ok(Some(PathBuf::from("/ov/save_handle.txt")))));

    // 9. Image-save context menu path (`save_file_any`)
    let img_slot = Arc::clone(&ov.rt.state.image_save);
    ov.rt.update(move |_, tx| {
        tx.save_file_any(FileDialogOptions { title: "SaveImage".into(), ..Default::default() }, move |res, _| {
            *img_slot.lock().unwrap() = Some(res.map_err(|e| e.0));
        });
    });
    run_mock(&mut ov, DialogAnswer::Saved(Some(SaveFileChoice { path: PathBuf::from("/ov/snap.png"), filter_index: None })));
    assert_eq!(*ov.rt.state.image_save.lock().unwrap(), Some(Ok(Some(PathBuf::from("/ov/snap.png")))));

    let calls = seen.lock().unwrap();
    assert_eq!(calls.len(), 9);
    assert_eq!(calls[0], (FileDialogKind::Open, false, "Open".into()));
    assert_eq!(calls[1], (FileDialogKind::Open, true, "OpenMany".into()));
    assert_eq!(calls[4], (FileDialogKind::Folder, false, "Folder".into()));
    assert_eq!(calls[8], (FileDialogKind::Save, false, "SaveImage".into()));
}

#[test]
fn self_suspension_keeps_own_dialog_alive_and_delivers_answer_after_restore() {
    let app = host_app();
    let (mut ov, _handle) = Overlay::new(spec("self-suspend", true), State::default(), &app);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    ov.core.file_dialog.connect(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    }));
    ov.mark_shown_for_test();
    ov.rt.frame(1.0 / 60.0);

    let (fut, slot, dropped) = manual_dialog();
    ov.rt.update(|_, tx| {
        tx.open_file(FileDialogOptions { title: "Attach".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.0));
        });
    });
    assert!(!ov.open_file_dialog_with(move |_, _, _| Box::pin(fut)));
    assert!(ov.has_active_file_dialog());

    // Reconcile suspension: overlay hides immediately WITHOUT cancelling its own dialog future.
    let effects = step(
        &mut ov.core.dialog_suspend,
        DialogSuspendEvent::Sync {
            dialogs_active: true,
            policy: ov.core.suspend_during_file_dialog,
            shown: ov.core.presence.shown(),
        },
    );
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![DialogSuspendEffect::SuspendHide]);
    ov.hide_for_suspend();
    assert!(!ov.core.presence.shown());
    assert!(ov.core.dialog_suspend.is_suspended());
    assert!(!dropped.load(Ordering::Acquire), "suspend hide must NOT cancel the overlay's own file dialog");
    assert!(ov.has_active_file_dialog());

    // User chooses a file -> waker fires -> `file_dialog_due` polls answer and waits for restore.
    {
        let mut g = slot.lock().unwrap();
        g.0 = Some(Ok(DialogAnswer::Single(Some(PathBuf::from("/picked/note.md")))));
        g.1.take().unwrap().wake();
    }
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(ov.file_dialog_due());
    assert!(!ov.has_active_file_dialog());
    // Real host guard: neither `hidden_input()` nor a concurrent wake may invoke `on_answer`
    // while `dialog_suspend.is_suspended()` is still true; restoration must precede callback.
    ov.hidden_input();
    ov.apply_wake(false, vec![]);
    assert!(
        ov.rt.state.single.is_none(),
        "on_answer must NOT run before the suspended overlay is restored"
    );

    // No dialogs active -> reconcile restores the overlay, and its restored frame runs `on_answer`.
    let effects = step(
        &mut ov.core.dialog_suspend,
        DialogSuspendEvent::Sync {
            dialogs_active: false,
            policy: ov.core.suspend_during_file_dialog,
            shown: ov.core.presence.shown(),
        },
    );
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![DialogSuspendEffect::RestoreShow]);
    ov.mark_shown_for_test();
    assert!(ov.core.presence.shown());
    ov.rt.frame(2.0 / 60.0);
    assert_eq!(ov.rt.state.single, Some(Ok(Some(PathBuf::from("/picked/note.md")))));
}

#[test]
fn close_window_while_suspended_cancels_dialog_and_prevents_reappear() {
    let app = host_app();
    let (mut ov, _handle) = Overlay::new(spec("close-while-suspended", true), State::default(), &app);
    ov.mark_shown_for_test();
    ov.rt.frame(1.0 / 60.0);

    let (fut, _slot, dropped) = manual_dialog();
    ov.rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.0));
        });
    });
    assert!(!ov.open_file_dialog_with(move |_, _, _| Box::pin(fut)));
    let _ = step(
        &mut ov.core.dialog_suspend,
        DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: true },
    );
    ov.hide_for_suspend();
    assert!(ov.core.dialog_suspend.is_suspended());
    assert!(!dropped.load(Ordering::Acquire));

    // A queued update calling `tx.close_window()` while suspended must cancel suspension and the
    // active dialog rather than being dropped by `drop_window_requests`.
    ov.apply_wake(false, vec![Box::new(|_: &mut State, tx: &mut crate::Tx| {
        tx.close_window();
        true
    })]);
    assert!(dropped.load(Ordering::Acquire), "Shell::Close while suspended must cancel active picker");
    assert_eq!(ov.core.dialog_suspend, DialogSuspend::Idle);
    assert!(!ov.has_active_file_dialog());
    assert_eq!(ov.rt.state.single, Some(Ok(None)));
    assert!(
        step(
            &mut ov.core.dialog_suspend,
            DialogSuspendEvent::Sync { dialogs_active: false, policy: true, shown: false }
        )
        .is_empty(),
        "overlay closed via Tx::close_window() while suspended must never auto-reappear"
    );
}

#[test]
fn live_inspect_socket_exposes_and_resolves_overlay_virtual_file_dialogs() {
    use crate::tooling::inspect_socket::protocol::{Method, ParseOutcome, parse_line};
    use crate::window::AnyHost;

    let app = host_app();
    let (mut host, handle) = OverlayHost::new(
        spec("hud-inspect", true),
        State::default(),
        &app,
        Default::default(),
    );
    host.core.file_dialog.set_virtual_dialogs(true);
    // Simulate a shown overlay with a pending virtual file dialog under `--inspect-socket`.
    host.core.presence = crate::overlay::Presence::Shown { occluded: false };
    host.app.with_driver(&mut |rt, drv| {
        let _ = rt.frame(drv, 1.0 / 60.0);
    });
    let picked = Arc::new(Mutex::new(None));
    let picked_cb = Arc::clone(&picked);
    handle.update(move |_, tx| {
        tx.open_file(
            FileDialogOptions { title: "Inspect Overlay".into(), ..Default::default() },
            move |_: &mut State, res, _| {
                *picked_cb.lock().unwrap() = Some(res.map_err(|e| e.0));
            },
        );
    });
    let _ = host.app.drain_updates();
    assert!(!host.core.open_file_dialog(&mut *host.app), "virtual mode must suppress OS dialog");
    assert!(host.has_active_file_dialog(), "virtual overlay dialog must report active");
    assert!(host.inspect_has_file_dialog());

    // Tree payload exposes the overlay's pending `fileDialog` and summary lists the overlay.
    let summary = host.inspect_summary();
    assert_eq!(summary["key"], "hud-inspect");
    assert_eq!(summary["overlay"], true);
    let tree_payload = crate::tooling::inspect_socket::desktop_host::overlay_inspect_tree_payload(&host);
    assert_eq!(tree_payload["window"], "hud-inspect");
    assert_eq!(tree_payload["tree"]["fileDialog"]["kind"], "open");
    assert_eq!(tree_payload["tree"]["fileDialog"]["title"], "Inspect Overlay");

    // Resolve via `--inspect-socket` `file-dialog` input event on the live `OverlayHost`.
    let raw = r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"window":"hud-inspect","type":"file-dialog","path":"/inspect/overlay.png"}}"#;
    let ParseOutcome::Request(req) = parse_line(raw) else {
        panic!("valid inspect input request");
    };
    let Method::Input(input) = req.method else {
        panic!("expected Method::Input");
    };
    let (mut last_down, mut drag_target, mut active_drag_out) = ((0.0, 0.0), None, None);
    for (idx, ev) in input.events.iter().enumerate() {
        crate::tooling::inspect_socket::desktop_host::overlay_inspect_dispatch_event(&mut host, idx, ev, &mut last_down, &mut drag_target, &mut active_drag_out)
            .expect("resolve overlay file dialog via inspect socket");
    }
    assert!(!host.has_active_file_dialog());
    assert!(crate::tooling::inspect_socket::desktop_host::overlay_inspect_tree_payload(&host)["tree"].get("fileDialog").is_none());
    host.app.with_driver(&mut |rt, drv| {
        let _ = rt.frame(drv, 1.0 / 60.0);
    });
    assert_eq!(
        *picked.lock().unwrap(),
        Some(Ok(Some(PathBuf::from("/inspect/overlay.png"))))
    );
}

#[test]
fn sibling_suspension_and_explicit_hide_during_suspension() {
    let app = host_app();
    let (mut opt_in, _) = Overlay::new(spec("opt-in", true), State::default(), &app);
    let (mut stay_up, _) = Overlay::new(spec("stay-up", false), State::default(), &app);
    opt_in.mark_shown_for_test();
    stay_up.mark_shown_for_test();

    // Another host (e.g. main window or sibling overlay) opens a file dialog -> only opt-in hides.
    assert_eq!(
        step(
            &mut opt_in.core.dialog_suspend,
            DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: opt_in.core.presence.shown() }
        )
        .into_iter().collect::<Vec<_>>(),
        vec![DialogSuspendEffect::SuspendHide]
    );
    opt_in.hide_for_suspend();
    assert!(!opt_in.core.presence.shown());

    assert!(step(
        &mut stay_up.core.dialog_suspend,
        DialogSuspendEvent::Sync { dialogs_active: true, policy: false, shown: stay_up.core.presence.shown() }
    )
    .is_empty());
    assert!(stay_up.core.presence.shown());

    // Now test explicit hide while suspended on a self-dialog overlay: cancels dialog & clears suspend.
    let (mut self_ov, _) = Overlay::new(spec("self-cancel", true), State::default(), &app);
    self_ov.mark_shown_for_test();
    self_ov.rt.frame(1.0 / 60.0);
    let (fut, _slot, dropped) = manual_dialog();
    self_ov.rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.0));
        });
    });
    assert!(!self_ov.open_file_dialog_with(move |_, _, _| Box::pin(fut)));
    let _ = step(
        &mut self_ov.core.dialog_suspend,
        DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: true },
    );
    self_ov.hide_for_suspend();
    assert!(self_ov.core.dialog_suspend.is_suspended());
    assert!(!dropped.load(Ordering::Acquire));

    // Explicit hide cancels the in-flight picker and clears suspension permanently.
    self_ov.hide();
    assert!(dropped.load(Ordering::Acquire), "explicit hide must drop/cancel active file dialog");
    assert!(!self_ov.has_active_file_dialog());
    assert_eq!(self_ov.core.dialog_suspend, DialogSuspend::Idle);
    assert_eq!(self_ov.rt.state.single, Some(Ok(None)));
    assert!(
        step(
            &mut self_ov.core.dialog_suspend,
            DialogSuspendEvent::Sync { dialogs_active: false, policy: true, shown: false }
        )
        .is_empty(),
        "explicitly hidden overlay must never auto-reappear after dialog closes"
    );
}

#[test]
fn hidden_overlay_refuses_file_dialog_and_photo_picker() {
    let app = host_app();
    let (mut ov, _) = Overlay::new(spec("hidden", false), State::default(), &app);
    ov.rt.frame(1.0 / 60.0);

    // 1. Hidden overlay requesting `open_file` stays untouched during `open_file_dialog` (allowing
    // same-turn `show()`), then refuses at end-of-turn via `refuse_hidden_file_dialog`.
    ov.rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.0));
        });
    });
    assert!(!ov.open_file_dialog());
    assert!(ov.rt.file_dialog().is_some());
    assert!(ov.refuse_hidden_file_dialog());
    ov.hidden_input();
    assert_eq!(
        ov.rt.state.single,
        Some(Err("cannot open a file dialog while the overlay is hidden".into()))
    );

    // 2. Hidden overlay requesting `pick_photos` receives `PhotoPickerError::Unsupported`.
    ov.rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut State, res, _| {
            s.photos = res.err();
        });
    });
    assert!(ov.refuse_hidden_file_dialog());
    ov.hidden_input();
    assert_eq!(ov.rt.state.photos, Some(PhotoPickerError::Unsupported));
}

#[test]
fn headless_overlay_exposes_file_dialog_in_tree_resolves_and_cancels_on_close() {
    let app = host_app();
    let (host, handle) = OverlayHost::new(spec("headless-picker", true), State::default(), &app, Default::default());
    let args = Args::default();
    let mut headless = HeadlessOverlay::prepare(host, &args, false, true, None, 1.0, false, Arc::new(|| {})).unwrap();
    let desktop = crate::desktop::displays::VirtualDesktop::single(1.0);
    headless.resolve_frame(&desktop, 1.0);

    // 1. Open dialog shows up in `--tree` (`fileDialog`) and resolves cleanly.
    handle.update(|_, tx| {
        tx.open_files(FileDialogOptions { title: "Attach Files".into(), ..Default::default() }, |s: &mut State, res, _| {
            s.many = Some(res.map_err(|e| e.0));
        });
    });
    let _ = headless.drain(&desktop, 0.0);
    headless.with_driver(&mut |rt, drv| { let _ = rt.frame(drv, 1.0 / 60.0); });
    let tree = tree_json_core(headless.rt(), 0.0);
    assert_eq!(tree["fileDialog"]["kind"], "open");
    assert_eq!(tree["fileDialog"]["title"], "Attach Files");
    assert_eq!(tree["fileDialog"]["multiple"], true);

    headless
        .rt_mut()
        .resolve_file_dialog_files(Some(vec![PathBuf::from("/headless/a.md")]))
        .unwrap();
    headless.with_driver(&mut |rt, drv| { let _ = rt.frame(drv, 1.0 / 60.0); });
    assert!(tree_json_core(headless.rt(), 0.0).get("fileDialog").is_none());

    // 2. Closing a headless overlay cancels any pending file dialog cleanly.
    let answered = Arc::new(Mutex::new(None));
    let answered_cb = Arc::clone(&answered);
    handle.update(move |_, tx| {
        tx.save_file(FileDialogOptions::default(), move |_: &mut State, res, _| {
            *answered_cb.lock().unwrap() = Some(res.map_err(|e| e.0));
        });
    });
    let _ = headless.drain(&desktop, 0.1);
    headless.with_driver(&mut |rt, drv| { let _ = rt.frame(drv, 1.0 / 60.0); });
    assert!(headless.rt().file_dialog().is_some());
    headless.close_now();
    assert!(headless.rt().file_dialog().is_none());
    assert_eq!(*answered.lock().unwrap(), Some(Ok(None)));
}
