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
use super::{native, native_files, native_save};
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
use super::portal_show_outcome;
#[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
use super::macos_show_outcome;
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
}

struct Wake(Waker);
impl std::task::Wake for Wake {
    fn wake(self: Arc<Self>) { (self.0)() }
    fn wake_by_ref(self: &Arc<Self>) { (self.0)() }
}

impl Presenter {
    pub(crate) fn new(wake: Waker) -> Self {
        Self {
            showing: None,
            #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
            sheet_parent: None,
            wake: Arc::new(Wake(wake)).into(),
        }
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
        let Some(window) = window.filter(|_| self.showing.is_none()) else { return false };
        if let Some((id, _)) = rt.take_photo_picker() {
            rt.answer_file_dialog(id, Ok(DialogAnswer::Unsupported));
            return true;
        }
        let Some((id, kind, multiple, options)) = rt.take_file_dialog() else { return false };
        #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
        {
            self.sheet_parent = crate::platform::macos::ns_window(window);
        }
        self.showing = Some((id, show_over(kind, multiple, options, window)));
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
