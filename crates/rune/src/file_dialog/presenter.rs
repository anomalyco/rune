//! Per-window native file dialog presenter shared by desktop hosts.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use crate::runtime::Waker;

use super::{DialogAnswer, DialogOutcome, FileDialogKind, FileDialogOptions};
#[cfg(not(feature = "native-file-dialog"))]
use super::FileDialogError;
#[cfg(all(
    feature = "native-file-dialog",
    not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
))]
use super::{native, native_files, native_folders, native_save};
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
use super::{portal_show_outcome, portal_show_standalone_outcome};
#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
use super::{macos_show_outcome, macos_show_standalone_outcome};
#[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
use super::windows_show_outcome;

/// One window's native file dialog: shows what its runtime asks for, and queues the answer
/// after `wake` brings the host back to poll it. The dialog's future owns copies of the
/// options and the window's handle, never the app's state or the runtime.
pub(crate) struct Presenter {
    #[allow(clippy::type_complexity)]
    showing: Option<(u64, Pin<Box<dyn Future<Output = DialogOutcome>>>)>,
    #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
    sheet_parent: Option<objc2::rc::Retained<objc2_app_kit::NSWindow>>,
    wake: std::task::Waker,
    /// When `true` (active `--inspect-socket` on a real window), native OS file dialogs are
    /// suppressed so requests stay pending in `RuntimeCore` for `tree` (`fileDialog`) and
    /// synthetic `file-dialog` / `file-dialog-cancel` input events, matching headless runs.
    virtual_dialogs: bool,
}

struct Wake(Waker);
impl std::task::Wake for Wake {
    fn wake(self: Arc<Self>) { (self.0)() }
    fn wake_by_ref(self: &Arc<Self>) { (self.0)() }
}

impl Default for Presenter {
    fn default() -> Self {
        Self::new(Arc::new(|| {}))
    }
}

impl Presenter {
    pub(crate) fn new(wake: Waker) -> Self {
        Self {
            showing: None,
            #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
            sheet_parent: None,
            wake: Arc::new(Wake(wake)).into(),
            virtual_dialogs: false,
        }
    }

    pub(crate) fn connect(&mut self, wake: Waker) {
        self.wake = Arc::new(Wake(wake)).into();
    }

    /// Whether real-window native file dialogs should stay virtual so requests remain pending in
    /// `RuntimeCore` for `tree.fileDialog` and synthetic `--inspect-socket` input events.
    /// Gated by `dev_tooling_enabled()` just like `--inspect-socket`.
    pub(crate) const fn virtual_dialogs_for(dev_tooling: bool, inspect_socket_active: bool) -> bool {
        dev_tooling && inspect_socket_active
    }

    pub(crate) fn with_virtual_dialogs(mut self, enabled: bool) -> Self {
        self.virtual_dialogs = enabled;
        self
    }

    pub(crate) fn set_virtual_dialogs(&mut self, enabled: bool) {
        self.virtual_dialogs = enabled;
    }

    #[inline]
    pub(crate) const fn virtual_dialogs(&self) -> bool {
        self.virtual_dialogs
    }

    /// True while a native dialog future is in flight on this presenter, or while a virtual
    /// (`--inspect-socket`) dialog is pending on `rt`.
    #[inline]
    pub(crate) fn is_active(&self, rt: &crate::runtime::RuntimeCore) -> bool {
        self.showing.is_some() || (self.virtual_dialogs && rt.file_dialog().is_some())
    }

    /// Queues the answer of a dialog that closed. True when one did.
    pub(crate) fn answer_core(&mut self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let Some((id, future)) = &mut self.showing else { return false };
        let Poll::Ready(result) = future.as_mut().poll(&mut Context::from_waker(&self.wake)) else {
            return false;
        };
        let id = *id;
        self.showing = None;
        #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
        {
            self.sheet_parent = None;
        }
        rt.answer_file_dialog(id, result);
        true
    }

    /// Shows the runtime's dialog over `window`, starting it before this returns, so nothing
    /// blocks the event loop. A dialog asked for while the window is hidden waits for it to
    /// show. True when an answer was queued.
    pub(crate) fn open_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        window: Option<&winit::window::Window>,
    ) -> bool {
        if self.virtual_dialogs || self.showing.is_some() {
            return false;
        }
        let Some(window) = window else { return false };
        #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
        let mut sheet_parent = None;
        let answered = self.open_core_with(rt, |kind, multiple, options| {
            #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
            {
                sheet_parent = crate::platform::macos::ns_window(window);
            }
            show_over(kind, multiple, options, window)
        });
        #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
        if self.showing.is_some() {
            self.sheet_parent = sheet_parent;
        }
        answered
    }

    /// Shows the runtime's dialog standalone (unparented) so floating desktop overlays can
    /// present native file pickers without attaching to or revealing the app's main window.
    /// True when an answer was queued immediately.
    pub(crate) fn open_standalone_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
    ) -> bool {
        self.open_core_with(rt, show_standalone)
    }

    pub(crate) fn open_core_with<F>(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        show: F,
    ) -> bool
    where
        F: FnOnce(FileDialogKind, bool, FileDialogOptions) -> Pin<Box<dyn Future<Output = DialogOutcome>>>,
    {
        if self.virtual_dialogs || self.showing.is_some() {
            return false;
        }
        if let Some((id, _)) = rt.take_photo_picker() {
            rt.answer_file_dialog(id, Ok(DialogAnswer::Unsupported));
            return true;
        }
        let Some((id, kind, multiple, options)) = rt.take_file_dialog() else { return false };
        self.showing = Some((id, show(kind, multiple, options)));
        self.answer_core(rt)
    }

    /// The window is going away (hidden, closed or quitting): any attached sheet is ended and
    /// the open or waiting dialog is answered `Ok(None)` while its state is alive.
    pub(crate) fn cancel_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        app: &mut dyn crate::runtime::AppDriver,
    ) {
        self.stop();
        rt.cancel_file_dialogs(app);
    }

    /// Dismisses any in-flight native file dialog future (and macOS sheet) after the runtime's
    /// pending dialog has already been resolved synthetically (for example via `--inspect-socket`).
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
    pub(crate) fn dismiss(&mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.showing = None;
        #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
        if let Some(window) = self.sheet_parent.take()
            && let Some(sheet) = window.attachedSheet()
        {
            window.endSheet(&sheet);
        }
    }
}

impl Drop for Presenter {
    fn drop(&mut self) { self.stop(); }
}

fn show_over(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    window: &winit::window::Window,
) -> Pin<Box<dyn Future<Output = DialogOutcome>>> {
    #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
    return macos_show_outcome(kind, multiple, options, window);
    #[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
    return Box::pin(windows_show_outcome(
        kind,
        multiple,
        options,
        crate::platform::win32::hwnd(window),
    ));
    // The portal's parent is the focused window (`window_focus`).
    #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
    return {
        let _ = window;
        Box::pin(portal_show_outcome(kind, multiple, options))
    };
    #[cfg(all(
        feature = "native-file-dialog",
        not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
    ))]
    return {
        let _ = window;
        if multiple && kind == FileDialogKind::Open {
            Box::pin(async move { native_files(options).await.map(DialogAnswer::Many) })
        } else if multiple && kind == FileDialogKind::Folder {
            Box::pin(async move { native_folders(options).await.map(DialogAnswer::Many) })
        } else if kind == FileDialogKind::Save {
            Box::pin(async move { native_save(options).await.map(DialogAnswer::Saved) })
        } else {
            Box::pin(async move { native(kind, options).await.map(DialogAnswer::Single) })
        }
    };
    #[cfg(not(feature = "native-file-dialog"))]
    {
        let _ = (kind, multiple, options, window);
        Box::pin(std::future::ready(Err(FileDialogError(
            "file dialogs need Rune's native-file-dialog feature".into(),
        ))))
    }
}

fn show_standalone(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> Pin<Box<dyn Future<Output = DialogOutcome>>> {
    #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
    return macos_show_standalone_outcome(kind, multiple, options);
    #[cfg(all(feature = "native-file-dialog", target_os = "windows"))]
    return Box::pin(windows_show_outcome(kind, multiple, options, None));
    #[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
    return Box::pin(portal_show_standalone_outcome(kind, multiple, options));
    #[cfg(all(
        feature = "native-file-dialog",
        not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
    ))]
    return {
        if multiple && kind == FileDialogKind::Open {
            Box::pin(async move { native_files(options).await.map(DialogAnswer::Many) })
        } else if multiple && kind == FileDialogKind::Folder {
            Box::pin(async move { native_folders(options).await.map(DialogAnswer::Many) })
        } else if kind == FileDialogKind::Save {
            Box::pin(async move { native_save(options).await.map(DialogAnswer::Saved) })
        } else {
            Box::pin(async move { native(kind, options).await.map(DialogAnswer::Single) })
        }
    };
    #[cfg(not(feature = "native-file-dialog"))]
    {
        let _ = (kind, multiple, options);
        Box::pin(std::future::ready(Err(FileDialogError(
            "file dialogs need Rune's native-file-dialog feature".into(),
        ))))
    }
}

#[cfg(test)]
mod tests {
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
}
