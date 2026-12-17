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
#[derive(Default)]
#[doc(hidden)] pub struct Presenter {
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub showing: Option<(u64, Pin<Box<dyn Future<Output = DialogOutcome>>>)>,
    #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
    #[doc(hidden)] pub sheet_parent: Option<rune_objc::Retained<rune_objc::app_kit::NSWindow>>,
    #[doc(hidden)] pub wake: Option<Waker>,
    #[doc(hidden)] pub task_wake: Option<std::task::Waker>,
    /// When `true` (active `--inspect-socket` on a real window), native OS file dialogs are
    /// suppressed so requests stay pending in `RuntimeCore` for `tree` (`fileDialog`) and
    /// synthetic `file-dialog` / `file-dialog-cancel` input events, matching headless runs.
    #[doc(hidden)] pub virtual_dialogs: bool,
}

#[doc(hidden)] pub struct Wake(#[doc(hidden)] pub Waker);
impl std::task::Wake for Wake {
    fn wake(self: Arc<Self>) { (self.0)() }
    fn wake_by_ref(self: &Arc<Self>) { (self.0)() }
}

impl Presenter {
    /// Registers the desktop file-dialog hook table and `shell_presenters` factory.
    #[inline]
    #[doc(hidden)] pub fn register_host() {
        register_file_dialog();
    }

    #[doc(hidden)] pub fn new(wake: Waker) -> Self {
        Self {
            showing: None,
            #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
            sheet_parent: None,
            wake: Some(wake),
            task_wake: None,
            virtual_dialogs: false,
        }
    }

    #[doc(hidden)] pub fn connect(&mut self, wake: Waker) {
        self.wake = Some(wake);
        self.task_wake = None;
    }

    #[doc(hidden)] pub fn task_waker(&mut self) -> &std::task::Waker {
        let wake = &self.wake;
        self.task_wake.get_or_insert_with(|| {
            let w = wake.clone().unwrap_or_else(|| Arc::new(|| {}));
            Arc::new(Wake(w)).into()
        })
    }

    /// Whether real-window native file dialogs should stay virtual so requests remain pending in
    /// `RuntimeCore` for `tree.fileDialog` and synthetic `--inspect-socket` input events.
    /// Gated by `dev_tooling_enabled()` just like `--inspect-socket`.
    #[doc(hidden)] pub const fn virtual_dialogs_for(dev_tooling: bool, inspect_socket_active: bool) -> bool {
        crate::overlay::runtime_hooks::shell_presenters::virtual_file_dialogs_for(
            dev_tooling,
            inspect_socket_active,
        )
    }

    #[doc(hidden)] pub fn with_virtual_dialogs(mut self, enabled: bool) -> Self {
        self.virtual_dialogs = enabled;
        self
    }

    #[doc(hidden)] pub fn set_virtual_dialogs(&mut self, enabled: bool) {
        self.virtual_dialogs = enabled;
    }

    #[inline]
    #[doc(hidden)] pub const fn virtual_dialogs(&self) -> bool {
        self.virtual_dialogs
    }

    /// True while a native dialog future is in flight on this presenter, or while a virtual
    /// (`--inspect-socket`) dialog is pending on `rt`.
    #[inline]
    #[doc(hidden)] pub fn is_active(&self, rt: &crate::runtime::RuntimeCore) -> bool {
        self.showing.is_some() || (self.virtual_dialogs && rt.file_dialog().is_some())
    }

    /// Queues the answer of a dialog that closed. True when one did.
    #[inline]
    #[doc(hidden)] pub fn answer_core(&mut self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let Some(h) = file_dialog_hooks() else {
            return false;
        };
        (h.answer)(self, rt)
    }

    #[doc(hidden)] pub fn answer_core_impl(&mut self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        if self.showing.is_none() {
            return false;
        }
        let waker = self.task_waker().clone();
        let Some((id, future)) = &mut self.showing else { return false };
        let Poll::Ready(result) = future.as_mut().poll(&mut Context::from_waker(&waker)) else {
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
    #[inline]
    #[doc(hidden)] pub fn open_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        window: Option<&winit::window::Window>,
    ) -> bool {
        let Some(h) = file_dialog_hooks() else {
            return false;
        };
        (h.open)(self, rt, window)
    }

    #[cfg_attr(all(feature = "native-file-dialog", target_os = "macos"), allow(unsafe_code))]
    #[doc(hidden)] pub fn open_core_impl(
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
            show_over_impl(kind, multiple, options, window)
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
    #[inline]
    #[doc(hidden)] pub fn open_standalone_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
    ) -> bool {
        let Some(h) = file_dialog_hooks() else {
            return false;
        };
        (h.open_standalone)(self, rt)
    }

    #[doc(hidden)] pub fn open_standalone_core_impl(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
    ) -> bool {
        self.open_core_with(rt, show_standalone_impl)
    }

    #[doc(hidden)] pub fn open_core_with<F>(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        show: F,
    ) -> bool
    where
        F: FnOnce(FileDialogKind, bool, FileDialogOptions) -> Pin<Box<dyn Future<Output = DialogOutcome>>>,
    {
        register_file_dialog();
        if self.virtual_dialogs || self.showing.is_some() {
            return false;
        }
        if let Some((id, _)) = rt.take_photo_picker() {
            rt.answer_file_dialog(id, Ok(DialogAnswer::Unsupported));
            return true;
        }
        let Some((id, kind, multiple, options)) = rt.take_file_dialog() else { return false };
        self.showing = Some((id, show(kind, multiple, options)));
        self.answer_core_impl(rt)
    }

    /// The window is going away (hidden, closed or quitting): any attached sheet is ended and
    /// the open or waiting dialog is answered `Ok(None)` while its state is alive.
    #[inline]
    #[doc(hidden)] pub fn cancel_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        app: &mut dyn crate::runtime::AppDriver,
    ) {
        let Some(h) = file_dialog_hooks() else {
            return;
        };
        (h.cancel)(self, rt, app);
    }

    #[doc(hidden)] pub fn cancel_core_impl(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        app: &mut dyn crate::runtime::AppDriver,
    ) {
        self.stop_impl();
        rt.cancel_file_dialogs(app);
    }

    /// Dismisses any in-flight native file dialog future (and macOS sheet) after the runtime's
    /// pending dialog has already been resolved synthetically (for example via `--inspect-socket`).
    #[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn dismiss(&mut self) {
        self.stop();
    }

    #[doc(hidden)] pub fn stop(&mut self) {
        #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
        let has_active = self.showing.is_some() || self.sheet_parent.is_some();
        #[cfg(not(all(feature = "native-file-dialog", target_os = "macos")))]
        let has_active = self.showing.is_some();
        if !has_active {
            return;
        }
        if let Some(h) = file_dialog_hooks() {
            (h.stop)(self);
        }
    }

    #[cfg_attr(all(feature = "native-file-dialog", target_os = "macos"), allow(unsafe_code))]
    #[doc(hidden)] pub fn stop_impl(&mut self) {
        self.showing = None;
        #[cfg(all(feature = "native-file-dialog", target_os = "macos"))]
        if let Some(window) = self.sheet_parent.take() {
            // SAFETY: `window` is a live `NSWindow` on the main thread; `attachedSheet` returns
            // nil or a live sheet window, which is retained before calling `endSheet:`.
            let sheet = unsafe {
                let raw: *mut rune_objc::app_kit::NSWindow =
                    rune_objc::msg_send![window.as_objc_ptr(), attachedSheet];
                rune_objc::Retained::retain_raw(raw)
            };
            if let Some(sheet) = sheet {
                // SAFETY: `sheet` is currently attached to `window` on the main thread.
                unsafe {
                    let (): () = rune_objc::msg_send![window.as_objc_ptr(), endSheet: sheet.as_ptr()];
                }
            }
        }
    }
}

impl Drop for Presenter {
    fn drop(&mut self) { self.stop(); }
}

impl crate::overlay::runtime_hooks::shell_presenters::FileDialogPresenter for Presenter {
    #[inline]
    fn connect(&mut self, wake: Waker) {
        Self::connect(self, wake);
    }

    #[inline]
    fn set_virtual_dialogs(&mut self, enabled: bool) {
        Self::set_virtual_dialogs(self, enabled);
    }

    #[inline]
    fn is_active(&self, rt: &crate::runtime::RuntimeCore) -> bool {
        Self::is_active(self, rt)
    }

    #[inline]
    fn answer_core(&mut self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        Self::answer_core(self, rt)
    }

    #[inline]
    fn open_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        window: Option<&winit::window::Window>,
    ) -> bool {
        Self::open_core(self, rt, window)
    }

    #[inline]
    fn open_standalone_core(&mut self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        Self::open_standalone_core(self, rt)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    fn open_core_with_boxed<'a>(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        show: crate::overlay::runtime_hooks::shell_presenters::FileDialogShowFn<'a>,
    ) -> bool {
        Self::open_core_with(self, rt, show)
    }

    #[inline]
    fn cancel_core(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        app: &mut dyn crate::runtime::AppDriver,
    ) {
        Self::cancel_core(self, rt, app);
    }

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[inline]
    fn dismiss(&mut self) {
        Self::dismiss(self);
    }
}

#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct FileDialogHooks {
    #[doc(hidden)] pub answer: fn(&mut Presenter, &mut crate::runtime::RuntimeCore) -> bool,
    #[doc(hidden)] pub open: fn(&mut Presenter, &mut crate::runtime::RuntimeCore, Option<&winit::window::Window>) -> bool,
    #[doc(hidden)] pub open_standalone: fn(&mut Presenter, &mut crate::runtime::RuntimeCore) -> bool,
    #[doc(hidden)] pub cancel: fn(&mut Presenter, &mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver),
    #[doc(hidden)] pub stop: fn(&mut Presenter),
}

#[doc(hidden)] pub static FILE_DIALOG_HOOK: crate::runtime::hooks::HookSlot<FileDialogHooks> =
    crate::runtime::hooks::HookSlot::new();

#[inline]
#[doc(hidden)] pub fn register_file_dialog() {
    if FILE_DIALOG_HOOK.get().is_some() {
        return;
    }
    register_file_dialog_cold();
}

#[doc(hidden)] pub fn new_presenter_impl(
    wake: Waker,
    virtual_dialogs: bool,
) -> Box<dyn crate::overlay::runtime_hooks::shell_presenters::FileDialogPresenter> {
    Box::new(Presenter::new(wake).with_virtual_dialogs(virtual_dialogs))
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn register_file_dialog_cold() {
    crate::overlay::runtime_hooks::shell_presenters::register_file_dialog_host(new_presenter_impl);
    FILE_DIALOG_HOOK.register(FileDialogHooks {
        answer: Presenter::answer_core_impl,
        open: Presenter::open_core_impl,
        open_standalone: Presenter::open_standalone_core_impl,
        cancel: Presenter::cancel_core_impl,
        stop: Presenter::stop_impl,
    });
}

#[inline(always)]
#[doc(hidden)] pub fn file_dialog_hooks() -> Option<&'static FileDialogHooks> {
    if let Some(h) = FILE_DIALOG_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::file_dialog_used() {
        register_file_dialog_cold();
        return FILE_DIALOG_HOOK.get();
    }
    None
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn file_dialog_hook_registered() -> bool {
    FILE_DIALOG_HOOK.get().is_some() || crate::el::used::file_dialog_used()
}

/// Focused X11 window id kept lightweight outside `portal.rs` (zero D-Bus/portal code rooted) so
/// direct `FileDialogs::native()` calls and background-window dialogs observe the true focused
/// parent window even before `FILE_DIALOG_HOOK` registers.
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub static FOCUSED_X11_PARENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub fn focused_x11_parent() -> u32 {
    FOCUSED_X11_PARENT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub fn window_focus(window: &winit::window::Window, focused: bool) {
    use std::sync::atomic::Ordering;
    use winit::platform::x11::WindowExtX11;

    crate::platform::wayland::foreign::wire::window_focus(window, focused);
    let id = window.x11_window_id().unwrap_or(0);
    if id == 0 {
        return;
    }
    if focused {
        FOCUSED_X11_PARENT.store(id, Ordering::Relaxed);
    } else {
        FOCUSED_X11_PARENT
            .compare_exchange(id, 0, Ordering::Relaxed, Ordering::Relaxed)
            .ok();
    }
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub fn window_hidden(window: &winit::window::Window) {
    crate::platform::wayland::foreign::wire::window_hidden(window);
}

#[doc(hidden)] pub fn show_over_impl(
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

#[doc(hidden)] pub fn show_standalone_impl(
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
