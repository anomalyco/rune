use std::path::PathBuf;
use std::sync::Arc;

use crate::file_dialog::{FileDialogError, FileDialogKind, FileDialogOptions, PhotoPickerError, PhotoPickerOptions};
use crate::tooling::inspect_socket::protocol::{Method, ParseOutcome, parse_line};
use crate::tooling::{InspectDismiss, dispatch_inspect_events, tree_json_core};
use crate::{Cx, El, Env, Runtime};

use super::{DialogAnswer, DialogOutcome, Presenter};

fn noop_presenter(virtual_dialogs: bool) -> Presenter {
    Presenter::new(Arc::new(|| {})).with_virtual_dialogs(virtual_dialogs)
}

fn dispatch_inspect_raw<S: 'static>(
    rt: &mut Runtime<S>,
    presenter: &mut Presenter,
    raw: &str,
) -> (Result<usize, String>, Vec<InspectDismiss>) {
    let ParseOutcome::Request(req) = parse_line(raw) else {
        panic!("expected valid input request for {raw}");
    };
    let Method::Input(input) = req.method else {
        panic!("expected Method::Input for {raw}");
    };
    let (mut last_down, mut drag_target, mut dismissed) = ((0.0, 0.0), None, Vec::new());
    let (core, mut app) = rt.split_mut();
    let res = dispatch_inspect_events(
        core,
        &mut app,
        &input.events,
        "main",
        &mut last_down,
        &mut drag_target,
        |_| Err(crate::MenuError::NotRunning),
        |d| {
            if d == InspectDismiss::FileDialog {
                presenter.dismiss();
            }
            dismissed.push(d);
        },
    );
    (res, dismissed)
}

#[test]
fn virtual_dialogs_for_gates_on_dev_tooling_and_inspect_socket() {
    assert!(!Presenter::virtual_dialogs_for(false, false));
    assert!(!Presenter::virtual_dialogs_for(false, true));
    assert!(!Presenter::virtual_dialogs_for(true, false));
    assert!(Presenter::virtual_dialogs_for(true, true));
    assert!(!Presenter::new(Arc::new(|| {})).virtual_dialogs());
    assert!(noop_presenter(true).virtual_dialogs());
}

#[test]
fn virtual_presenter_keeps_file_dialogs_pending_and_resolves_via_inspect_input() {
    #[derive(Default)]
    struct State {
        single: Option<Result<Option<PathBuf>, String>>,
        many: Option<Result<Option<Vec<PathBuf>>, String>>,
        saved: Option<Result<Option<PathBuf>, String>>,
        folder: Option<Result<Option<PathBuf>, String>>,
        photos: Option<Result<Option<Vec<PathBuf>>, PhotoPickerError>>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        crate::el().key("root").size(200.0, 100.0)
    }

    let mut rt = Runtime::new(
        State::default(),
        view,
        (200.0, 100.0),
        Env { scale: 1.0, system_dark: false },
    );
    rt.frame(1.0 / 60.0);

    let mut presenter = noop_presenter(true);
    let mut native_calls = 0usize;

    // 1. `open_file` stays pending without invoking native OS dialogs and resolves via `file-dialog`.
    rt.update(|_, tx| {
        let opts = FileDialogOptions { title: "Open Doc".into(), ..Default::default() };
        tx.open_file(opts, |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| {
        native_calls += 1;
        Box::pin(std::future::ready(DialogOutcome::Err(FileDialogError(
            "no XDG desktop portal FileChooser is available".into(),
        ))))
    }));
    assert_eq!(native_calls, 0, "virtual presenter must never invoke native OS file dialogs");
    let tree = tree_json_core(rt.core(), rt.core().clock);
    assert_eq!(tree["fileDialog"]["kind"], "open");
    assert_eq!(tree["fileDialog"]["title"], "Open Doc");

    let (res, dismissed) = dispatch_inspect_raw(
        &mut rt,
        &mut presenter,
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"file-dialog","path":"/abs/doc.md"}}"#,
    );
    assert_eq!(res.expect("resolve open_file"), 1);
    assert_eq!(dismissed, vec![InspectDismiss::FileDialog]);
    assert!(tree_json_core(rt.core(), rt.core().clock).get("fileDialog").is_none());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single, Some(Ok(Some(PathBuf::from("/abs/doc.md")))));

    // 2. `open_files` stays pending and resolves via `paths`.
    rt.update(|_, tx| {
        let opts = FileDialogOptions { title: "Import".into(), ..Default::default() };
        tx.open_files(opts, |s: &mut State, res, _| {
            s.many = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| {
        native_calls += 1;
        Box::pin(std::future::pending::<DialogOutcome>())
    }));
    assert_eq!(native_calls, 0);
    let tree = tree_json_core(rt.core(), rt.core().clock);
    assert_eq!(tree["fileDialog"]["kind"], "open");
    assert_eq!(tree["fileDialog"]["multiple"], true);

    let (res, _) = dispatch_inspect_raw(
        &mut rt,
        &mut presenter,
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"type":"file-dialog","paths":["/abs/a.csv","/abs/b.csv"]}}"#,
    );
    assert_eq!(res.expect("resolve open_files"), 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.many,
        Some(Ok(Some(vec![PathBuf::from("/abs/a.csv"), PathBuf::from("/abs/b.csv")])))
    );

    // 3. `save_file` stays pending and cancels cleanly via `file-dialog-cancel`.
    rt.update(|_, tx| {
        tx.save_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.saved = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| {
        native_calls += 1;
        Box::pin(std::future::pending::<DialogOutcome>())
    }));
    assert_eq!(native_calls, 0);
    assert_eq!(tree_json_core(rt.core(), rt.core().clock)["fileDialog"]["kind"], "save");

    let (res, _) = dispatch_inspect_raw(
        &mut rt,
        &mut presenter,
        r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"type":"file-dialog-cancel"}}"#,
    );
    assert_eq!(res.expect("cancel save_file"), 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.saved, Some(Ok(None)));

    // 4. `open_folder` stays pending and resolves via `file-dialog`.
    rt.update(|_, tx| {
        tx.open_folder(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.folder = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| {
        native_calls += 1;
        Box::pin(std::future::pending::<DialogOutcome>())
    }));
    assert_eq!(native_calls, 0);
    assert_eq!(tree_json_core(rt.core(), rt.core().clock)["fileDialog"]["kind"], "folder");

    let (res, _) = dispatch_inspect_raw(
        &mut rt,
        &mut presenter,
        r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"type":"file-dialog","path":"/abs/dir"}}"#,
    );
    assert_eq!(res.expect("resolve open_folder"), 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.folder, Some(Ok(Some(PathBuf::from("/abs/dir")))));

    // 4b. `open_folders` stays pending with `multiple: true` and resolves via `paths`.
    rt.state.many = None;
    rt.update(|_, tx| {
        tx.open_folders(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.many = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| {
        native_calls += 1;
        Box::pin(std::future::pending::<DialogOutcome>())
    }));
    assert_eq!(native_calls, 0);
    let tree = tree_json_core(rt.core(), rt.core().clock);
    assert_eq!(tree["fileDialog"]["kind"], "folder");
    assert_eq!(tree["fileDialog"]["multiple"], true);
    let (res, _) = dispatch_inspect_raw(
        &mut rt,
        &mut presenter,
        r#"{"jsonrpc":"2.0","id":41,"method":"input","params":{"type":"file-dialog","paths":["/abs/dir-a","/abs/dir-b"]}}"#,
    );
    assert_eq!(res.expect("resolve open_folders"), 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.many,
        Some(Ok(Some(vec![PathBuf::from("/abs/dir-a"), PathBuf::from("/abs/dir-b")])))
    );

    // 5. `pick_photos` also stays pending (matching headless) rather than immediately Unsupported.
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut State, res, _| {
            s.photos = Some(res.map(|opt| {
                opt.map(|hs| hs.into_iter().filter_map(|h| h.path().map(PathBuf::from)).collect())
            }));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| {
        native_calls += 1;
        Box::pin(std::future::pending::<DialogOutcome>())
    }));
    assert_eq!(native_calls, 0);
    assert_eq!(tree_json_core(rt.core(), rt.core().clock)["fileDialog"]["kind"], "photos");
    let (res, _) = dispatch_inspect_raw(
        &mut rt,
        &mut presenter,
        r#"{"jsonrpc":"2.0","id":5,"method":"input","params":{"type":"file-dialog-cancel"}}"#,
    );
    assert_eq!(res.expect("cancel pick_photos"), 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.photos, Some(Ok(None)));

    // 6. Window hide/close teardown (`cancel_core`) still cancels a pending virtual dialog.
    rt.state.single = None;
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    {
        let (core, mut app) = rt.split_mut();
        presenter.cancel_core(core, &mut app);
    }
    assert!(tree_json_core(rt.core(), rt.core().clock).get("fileDialog").is_none());
    assert_eq!(rt.state.single, Some(Ok(None)));
}

#[test]
fn normal_presenter_invokes_native_dialog_and_propagates_outcomes_unchanged() {
    #[derive(Default)]
    struct State {
        single: Option<Result<Option<PathBuf>, String>>,
        folders: Option<Result<Option<Vec<PathBuf>>, String>>,
        photos: Option<PhotoPickerError>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        crate::el().key("root").size(200.0, 100.0)
    }

    let mut rt = Runtime::new(
        State::default(),
        view,
        (200.0, 100.0),
        Env { scale: 1.0, system_dark: false },
    );
    rt.frame(1.0 / 60.0);

    let mut presenter = noop_presenter(false);
    let mut seen = Vec::new();

    // 1. Normal window invokes the native dialog future and delivers its answer.
    rt.update(|_, tx| {
        let opts = FileDialogOptions { title: "Native Open".into(), ..Default::default() };
        tx.open_file(opts, |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    let answered = presenter.open_core_with(rt.core_mut(), |kind, multiple, opts| {
        seen.push((kind, multiple, opts.title));
        Box::pin(std::future::ready(DialogOutcome::Ok(DialogAnswer::Single(Some(PathBuf::from("/native/picked.rs"))))))
    });
    assert!(answered, "immediate native outcome must signal redraw");
    assert_eq!(seen, vec![(FileDialogKind::Open, false, "Native Open".to_owned())]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single, Some(Ok(Some(PathBuf::from("/native/picked.rs")))));

    // 1b. Normal window forwards `open_folders` with `(Folder, true)` and delivers `Many`.
    rt.update(|_, tx| {
        let opts = FileDialogOptions { title: "Native Folders".into(), ..Default::default() };
        tx.open_folders(opts, |s: &mut State, res, _| {
            s.folders = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    let answered = presenter.open_core_with(rt.core_mut(), |kind, multiple, opts| {
        seen.push((kind, multiple, opts.title));
        Box::pin(std::future::ready(DialogOutcome::Ok(DialogAnswer::Many(Some(vec![
            PathBuf::from("/native/a"),
            PathBuf::from("/native/b"),
        ])))))
    });
    assert!(answered);
    assert_eq!(seen.last(), Some(&(FileDialogKind::Folder, true, "Native Folders".to_owned())));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.folders,
        Some(Ok(Some(vec![PathBuf::from("/native/a"), PathBuf::from("/native/b")])))
    );

    // 2. Normal window still propagates immediate portal errors unchanged.
    rt.state.single = None;
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(presenter.open_core_with(rt.core_mut(), |_, _, _| {
        Box::pin(std::future::ready(DialogOutcome::Err(FileDialogError(
            "no XDG desktop portal FileChooser is available".into(),
        ))))
    }));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.single,
        Some(Err("no XDG desktop portal FileChooser is available".into()))
    );

    // 3. Normal window keeps an in-flight native dialog guarded until dismissed or cancelled.
    rt.state.single = None;
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| Box::pin(std::future::pending::<DialogOutcome>())));
    assert!(presenter.showing.is_some());
    // While showing, a second open call is a no-op.
    let mut second_calls = 0usize;
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| {
        second_calls += 1;
        Box::pin(std::future::pending::<DialogOutcome>())
    }));
    assert_eq!(second_calls, 0);
    presenter.dismiss();
    assert!(presenter.showing.is_none());
    {
        let (core, mut app) = rt.split_mut();
        presenter.cancel_core(core, &mut app);
    }
    assert_eq!(rt.state.single, Some(Ok(None)));

    // 4. Normal desktop window still answers `pick_photos` with `Unsupported`.
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut State, res, _| {
            s.photos = res.err();
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(presenter.open_core_with(rt.core_mut(), |_, _, _| {
        panic!("photo picker must answer Unsupported without calling native file dialog");
    }));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.photos, Some(PhotoPickerError::Unsupported));
}

#[test]
fn standalone_presenter_tracks_active_state_connects_waker_and_respects_virtual_mode() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll};

    #[derive(Default)]
    struct State {
        single: Option<Result<Option<PathBuf>, String>>,
        photos: Option<PhotoPickerError>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        crate::el().key("root").size(120.0, 60.0)
    }

    let mut rt = Runtime::new(
        State::default(),
        view,
        (120.0, 60.0),
        Env { scale: 1.0, system_dark: false },
    );
    rt.core_mut().host.native_overlay = true;
    rt.frame(1.0 / 60.0);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let mut presenter = Presenter::default();
    presenter.connect(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    }));
    assert!(!presenter.is_active(rt.core()));

    // Virtual mode leaves standalone requests pending and reports `is_active == true`.
    presenter.set_virtual_dialogs(true);
    rt.update(|_, tx| {
        tx.open_file(
            FileDialogOptions { title: "Overlay Attach".into(), ..Default::default() },
            |s: &mut State, res, _| {
                s.single = Some(res.map_err(|e| e.to_string()));
            },
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(!presenter.open_standalone_core(rt.core_mut()));
    assert!(presenter.is_active(rt.core()), "virtual pending dialog counts as active");
    rt.resolve_file_dialog(Some(PathBuf::from("/virtual/overlay.png"))).unwrap();
    assert!(!presenter.is_active(rt.core()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single, Some(Ok(Some(PathBuf::from("/virtual/overlay.png")))));

    // Normal mode wakes via connected waker when an async standalone future completes.
    presenter.set_virtual_dialogs(false);
    rt.state.single = None;
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
            s.single = Some(res.map_err(|e| e.to_string()));
        });
    });
    rt.frame(1.0 / 60.0);
    #[allow(clippy::type_complexity)]
    let slot: Arc<std::sync::Mutex<(Option<DialogOutcome>, Option<std::task::Waker>)>> =
        Arc::new(std::sync::Mutex::new((None, None)));
    let slot_fut = Arc::clone(&slot);
    #[allow(clippy::type_complexity)]
    struct ManualFuture(Arc<std::sync::Mutex<(Option<DialogOutcome>, Option<std::task::Waker>)>>);
    impl Future for ManualFuture {
        type Output = DialogOutcome;
        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let mut g = self.0.lock().unwrap();
            if let Some(out) = g.0.take() {
                Poll::Ready(out)
            } else {
                g.1 = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
    assert!(!presenter.open_core_with(rt.core_mut(), |_, _, _| Box::pin(ManualFuture(slot_fut))));
    assert!(presenter.is_active(rt.core()));
    {
        let mut g = slot.lock().unwrap();
        g.0 = Some(Ok(DialogAnswer::Single(Some(PathBuf::from("/standalone/ok.txt")))));
        g.1.take().unwrap().wake();
    }
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(presenter.answer_core(rt.core_mut()));
    assert!(!presenter.is_active(rt.core()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single, Some(Ok(Some(PathBuf::from("/standalone/ok.txt")))));

    // Photo picker on a standalone overlay presenter immediately answers Unsupported.
    rt.update(|_, tx| {
        tx.pick_photos(PhotoPickerOptions::default(), |s: &mut State, res, _| {
            s.photos = res.err();
        });
    });
    rt.frame(1.0 / 60.0);
    assert!(presenter.open_standalone_core(rt.core_mut()));
    assert!(!presenter.is_active(rt.core()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.photos, Some(PhotoPickerError::Unsupported));
}
