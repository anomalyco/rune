//! Lazy `OnceLock` hook tables and type-erased presenter traits decoupling `crate::window`,
//! `crate::overlay`, `crate::quit`, and `crate::app` from Tier-B desktop-shell modules
//! (`native_menu`, `file_dialog`, `popup_menu`, `clipboard`, `share`, and `drag_out`).
//!
//! Each subsystem populates its own `OnceLock` slot inside its existing lazy `register_*_cold()`
//! entrypoint rather than eagerly from `window` or `overlay`, keeping Thin LTO dead-stripping
//! and every `*_hook_registered()` probe intact for apps that never use that feature.
//!
//! Placed under `window/host/events/` (desktop-only, avoiding a third `shell_*.rs` sibling in
//! `window/host/` and staying disjoint from `window/host.rs` and `window/host/shell_hooks.rs`)
//! and mounted as `crate::overlay::runtime_hooks::shell_presenters` so `window`, `overlay`, and
//! the Tier-B shell modules can all reach it with `pub(crate)` visibility.

#![forbid(unsafe_code)]

use std::cell::OnceCell;
#[cfg(target_os = "macos")]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(target_os = "macos")]
use rune_transfer::clipboard::ClipboardImage;

use rune_transfer::drag_out::{DragImage, DragItem, DragOutStart, DragOutcome};
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

use crate::app::Shared;
use crate::el::used;
use crate::render::{Gpu, Renderer};
#[cfg(target_os = "macos")]
use crate::runtime::hooks::HookSlot;
use crate::runtime::{AppDriver, RuntimeCore, Waker};
use crate::window::{AnyHost, WakeEvent};

#[cold]
#[inline(never)]
fn run_bootstrap(slot: &OnceLock<fn()>) {
    if slot.get().is_none() {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(boot) = slot.get() {
        boot();
    }
}

#[cfg(any(test, feature = "test-hooks"))]
fn ensure_host_for_test<T: 'static>(slot: &'static OnceLock<T>, register: fn()) -> &'static T {
    if let Some(h) = slot.get() {
        return h;
    }
    register();
    slot.get()
        .expect("shell presenter host bootstrap must register slot")
}

#[inline(always)]
fn lazy_host<T: 'static>(
    slot: &'static OnceLock<T>,
    used: fn() -> bool,
    register: fn(),
) -> Option<&'static T> {
    if let Some(h) = slot.get() {
        return Some(h);
    }
    if used() {
        register();
        return slot.get();
    }
    None
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks"
))]
use crate::app::shell_hooks::MenuError;
#[doc(hidden)] pub use crate::app::shell_hooks::{MenuGuard, OnClipboardChange, OnShare};

/// Type-erased per-window native-menu guard backed by [`MenuGuard`].
#[doc(hidden)] pub trait NativeMenuGuard {
    fn drain(&mut self);
    fn sync_app_menu_title(&mut self, runtime_core: &mut RuntimeCore) -> bool;
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn has_native_menubar(&self) -> bool;
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    fn fire(&self, _selector: &str) -> Result<(), MenuError> {
        unreachable!("test-only hook");
    }
}

/// Type-erased per-window clipboard client backed by `crate::clipboard::Client`.
#[doc(hidden)] pub trait ClipboardClient {
    fn connect(&mut self, wake: Waker);
    fn flush_core(&self, rt: &mut RuntimeCore);
    fn receive_core(&self, rt: &mut RuntimeCore) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn use_memory(&mut self, _clipboard: &rune_transfer::clipboard::MemoryClipboard) {
        unreachable!("test-only hook");
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn read_core(&self, _rt: &RuntimeCore) {
        unreachable!("test-only hook");
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub type FileDialogShowFn<'a> = Box<
    dyn FnOnce(
            rune_el::file_dialog::FileDialogKind,
            bool,
            rune_el::file_dialog::FileDialogOptions,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = rune_el::file_dialog::choice::DialogOutcome>>,
        > + 'a,
>;

/// Type-erased per-window file-dialog presenter backed by `crate::file_dialog::Presenter`.
#[doc(hidden)] pub trait FileDialogPresenter {
    fn connect(&mut self, wake: Waker);
    fn set_virtual_dialogs(&mut self, enabled: bool);
    fn is_active(&self, rt: &RuntimeCore) -> bool;
    fn answer_core(&mut self, rt: &mut RuntimeCore) -> bool;
    fn open_core(&mut self, rt: &mut RuntimeCore, window: Option<&Window>) -> bool;
    fn open_standalone_core(&mut self, rt: &mut RuntimeCore) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn open_core_with_boxed<'a>(&mut self, _rt: &mut RuntimeCore, _show: FileDialogShowFn<'a>) -> bool {
        unreachable!("test-only hook");
    }
    fn cancel_core(&mut self, rt: &mut RuntimeCore, app: &mut dyn AppDriver);
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    fn dismiss(&mut self) {
        unreachable!("test-only hook");
    }
}

/// Type-erased per-window pop-up menu presenter backed by `crate::popup_menu::Presenter`.
#[doc(hidden)] pub trait PopupMenuPresenter {
    fn answer_core(&mut self, rt: &mut RuntimeCore, app: &mut dyn AppDriver) -> bool;
    fn open_core(
        &mut self,
        rt: &mut RuntimeCore,
        app: &mut dyn AppDriver,
        window: Option<&Arc<Window>>,
        paints: bool,
    ) -> bool;
    fn cancel_core(&mut self, rt: &mut RuntimeCore, app: &mut dyn AppDriver);

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    fn dismiss(&mut self) {
        unreachable!("test-only hook");
    }
}

/// Native-menu lifecycle callbacks registered lazily when `native_menu` activates.
#[cfg(all(
    feature = "desktop-shell",
    any(target_os = "macos", all(target_os = "linux", feature = "dbus"))
))]
#[doc(hidden)] pub struct NativeMenuHostHooks {
    #[doc(hidden)] pub shutdown: fn(),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub bar_waits: fn() -> bool,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub bar_ready: fn() -> bool,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub list_window: fn(&Window),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub install_standard_menus: fn(bool),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub settle_standard_menus: fn(),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub adopt_standard_view: fn(),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub take_unhandled: fn(Option<&crate::KeyEvent>) -> Option<crate::runtime::Unhandled>,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub promote_default_menu: fn(&rune_objc::app_kit::NSApplication),
}

#[cfg(all(
    feature = "desktop-shell",
    any(target_os = "macos", all(target_os = "linux", feature = "dbus"))
))]
static NATIVE_MENU_HOST: OnceLock<NativeMenuHostHooks> = OnceLock::new();

/// Registers the native-menu lifecycle hooks when `NATIVE_MENU_HOOK` activates.
/// The first registration wins.
#[cfg(all(
    feature = "desktop-shell",
    any(target_os = "macos", all(target_os = "linux", feature = "dbus"))
))]
#[doc(hidden)] pub fn register_native_menu_host(hooks: NativeMenuHostHooks) {
    NATIVE_MENU_HOST.set(hooks).ok();
}

/// Attaches a type-erased [`MenuGuard`] to `shared`.
#[inline]
#[doc(hidden)] pub fn native_menu_attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> MenuGuard {
    MenuGuard::attach(shared, headless)
}

/// Activates native menus on macOS (e.g. `AppHandle::set_dock_icon(true)`).
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_register() {
    crate::app::shell_hooks::menu_register();
}

/// Activates native menus for regular macOS apps built with `macos-standard-menus`.
#[cfg(all(target_os = "macos", feature = "macos-standard-menus"))]
#[inline]
#[doc(hidden)] pub fn native_menu_register_standard() {
    native_menu_register();
}

/// Begins deferring macOS menu-bar creation until the first window's first frame when native menus
/// are registered, returning `true` to suppress winit's eager default menu.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_bar_waits() -> bool {
    #[cfg(feature = "desktop-shell")]
    {
        NATIVE_MENU_HOST.get().is_some_and(|h| (h.bar_waits)())
    }
    #[cfg(not(feature = "desktop-shell"))]
    {
        false
    }
}

/// Installs the deferred macOS menu bar once the launch's first frame is ready (or on a windowless
/// launch). No-op when native menus are unregistered.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_bar_ready() {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.bar_ready)();
    }
}

/// Lists `window` in the macOS Window menu after deferred bar creation; no-op when unregistered.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_list_window(window: &Window) {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.list_window)(window);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = window;
}

/// Promotes an accessory app's menu bar to winit's default app menu when its Dock icon becomes
/// visible. No-op when native menus are unregistered.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_promote_default_menu(app: &rune_objc::app_kit::NSApplication) {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.promote_default_menu)(app);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = app;
}

/// Installs macOS standard Edit/Window menu items on startup; no-op when unregistered.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_install_standard_menus(opt_in: bool) {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.install_standard_menus)(opt_in);
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = opt_in;
}

/// Reconciles macOS standard Edit menu items once AppKit finishes launching.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_settle_standard_menus() {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.settle_standard_menus)();
    }
}

/// Hooks `WinitView` standard menu action selectors after window or panel creation.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn native_menu_adopt_standard_view() {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.adopt_standard_view)();
    }
}

/// Returns the pending fallback action for a key press handed from a macOS menu item.
#[inline]
#[doc(hidden)] pub fn native_menu_take_unhandled(
    key: Option<&crate::KeyEvent>,
) -> Option<crate::runtime::Unhandled> {
    #[cfg(all(target_os = "macos", feature = "desktop-shell"))]
    {
        let h = NATIVE_MENU_HOST.get()?;
        (h.take_unhandled)(key)
    }
    #[cfg(not(all(target_os = "macos", feature = "desktop-shell")))]
    {
        let _ = key;
        None
    }
}

/// Tears down any process-wide native menu state before exit (Linux `com.canonical.dbusmenu`, macOS repeat monitor).
#[inline]
#[doc(hidden)] pub fn native_menu_shutdown() {
    #[cfg(all(feature = "desktop-shell", any(target_os = "macos", all(target_os = "linux", feature = "dbus"))))]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.shutdown)();
    }
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
static FILE_DIALOG_WINDOW_FOCUS: OnceLock<fn(&Window, bool)> = OnceLock::new();

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub fn register_file_dialog_window_focus(hook: fn(&Window, bool)) {
    FILE_DIALOG_WINDOW_FOCUS.set(hook).ok();
}

/// Notifies the Linux file-dialog portal helper of window focus changes without registering
/// `FILE_DIALOG_HOOK`, so dialogs opened before first hook activation observe the focused parent.
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[inline]
#[doc(hidden)] pub fn file_dialog_window_focus(window: &Window, focused: bool) {
    if FILE_DIALOG_WINDOW_FOCUS.get().is_none() {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(hook) = FILE_DIALOG_WINDOW_FOCUS.get() {
        hook(window, focused);
    }
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
static FILE_DIALOG_WINDOW_HIDDEN: OnceLock<fn(&Window)> = OnceLock::new();

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[doc(hidden)] pub fn register_file_dialog_window_hidden(hook: fn(&Window)) {
    FILE_DIALOG_WINDOW_HIDDEN.set(hook).ok();
}

/// Notifies the Linux file-dialog portal helper that `window` hid without registering `FILE_DIALOG_HOOK`.
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[inline]
#[doc(hidden)] pub fn file_dialog_window_hidden(window: &Window) {
    if FILE_DIALOG_WINDOW_HIDDEN.get().is_none() {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(hook) = FILE_DIALOG_WINDOW_HIDDEN.get() {
        hook(window);
    }
}

#[doc(hidden)] pub type FileDialogNewFn = fn(Waker, bool) -> Box<dyn FileDialogPresenter>;
static FILE_DIALOG_HOST: OnceLock<FileDialogNewFn> = OnceLock::new();
static FILE_DIALOG_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)] pub fn register_file_dialog_bootstrap(boot: fn()) {
    FILE_DIALOG_BOOTSTRAP.set(boot).ok();
}

/// Registers the desktop file-dialog presenter factory (first wins).
#[doc(hidden)] pub fn register_file_dialog_host(new_presenter: FileDialogNewFn) {
    FILE_DIALOG_HOST.set(new_presenter).ok();
}

#[cold]
#[inline(never)]
fn register_file_dialog_default() {
    run_bootstrap(&FILE_DIALOG_BOOTSTRAP);
}

/// Lazy per-window file-dialog presenter slot owned by `Host`; stays unallocated until used.
#[doc(hidden)] pub struct FileDialogSlot {
    wake: Waker,
    virtual_dialogs: bool,
    inner: Option<Box<dyn FileDialogPresenter>>,
}

impl Default for FileDialogSlot {
    fn default() -> Self {
        Self::new(Arc::new(|| {}))
    }
}

impl FileDialogSlot {
    #[doc(hidden)] pub fn new(wake: Waker) -> Self {
        Self {
            wake,
            virtual_dialogs: false,
            inner: None,
        }
    }
    #[doc(hidden)] pub fn connect(&mut self, wake: Waker) {
        self.wake = wake.clone();
        if let Some(inner) = self.inner.as_deref_mut() {
            inner.connect(wake);
        }
    }
    #[doc(hidden)] pub fn with_virtual_dialogs(mut self, enabled: bool) -> Self {
        self.virtual_dialogs = enabled;
        self
    }
    #[doc(hidden)] pub fn set_virtual_dialogs(&mut self, enabled: bool) {
        self.virtual_dialogs = enabled;
        if let Some(inner) = self.inner.as_deref_mut() {
            inner.set_virtual_dialogs(enabled);
        }
    }
    #[inline]
    #[doc(hidden)] pub const fn virtual_dialogs(&self) -> bool {
        self.virtual_dialogs
    }
    #[inline]
    fn get_mut(&mut self) -> Option<&mut (dyn FileDialogPresenter + 'static)> {
        if self.inner.is_none() {
            let &new_presenter = lazy_host(
                &FILE_DIALOG_HOST,
                used::file_dialog_used,
                register_file_dialog_default,
            )?;
            self.inner = Some(new_presenter(self.wake.clone(), self.virtual_dialogs));
        }
        self.inner.as_deref_mut()
    }
    #[inline]
    #[doc(hidden)] pub fn is_active(&self, rt: &RuntimeCore) -> bool {
        self.inner.as_deref().is_some_and(|p| p.is_active(rt))
            || (self.virtual_dialogs && rt.file_dialog().is_some())
    }
    #[inline]
    #[doc(hidden)] pub fn answer_core(&mut self, rt: &mut RuntimeCore) -> bool {
        self.inner.as_deref_mut().is_some_and(|p| p.answer_core(rt))
    }
    #[inline]
    #[doc(hidden)] pub fn open_core(&mut self, rt: &mut RuntimeCore, window: Option<&Window>) -> bool {
        if self.virtual_dialogs {
            return false;
        }
        self.get_mut().is_some_and(|p| p.open_core(rt, window))
    }
    #[inline]
    #[doc(hidden)] pub fn open_standalone_core(&mut self, rt: &mut RuntimeCore) -> bool {
        if self.virtual_dialogs {
            return false;
        }
        self.get_mut().is_some_and(|p| p.open_standalone_core(rt))
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub fn open_core_with<F>(&mut self, rt: &mut RuntimeCore, show: F) -> bool
    where
        F: FnOnce(
            rune_el::file_dialog::FileDialogKind,
            bool,
            rune_el::file_dialog::FileDialogOptions,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = rune_el::file_dialog::choice::DialogOutcome>>,
        >,
    {
        if self.inner.is_none() {
            let &new_presenter =
                ensure_host_for_test(&FILE_DIALOG_HOST, register_file_dialog_default);
            self.inner = Some(new_presenter(self.wake.clone(), self.virtual_dialogs));
        }
        self.inner
            .as_deref_mut()
            .is_some_and(|p| p.open_core_with_boxed(rt, Box::new(show)))
    }
}

impl FileDialogPresenter for FileDialogSlot {
    fn connect(&mut self, wake: Waker) {
        Self::connect(self, wake);
    }
    fn set_virtual_dialogs(&mut self, enabled: bool) {
        Self::set_virtual_dialogs(self, enabled);
    }
    fn is_active(&self, rt: &RuntimeCore) -> bool {
        Self::is_active(self, rt)
    }
    fn answer_core(&mut self, rt: &mut RuntimeCore) -> bool {
        Self::answer_core(self, rt)
    }
    fn open_core(&mut self, rt: &mut RuntimeCore, window: Option<&Window>) -> bool {
        Self::open_core(self, rt, window)
    }
    fn open_standalone_core(&mut self, rt: &mut RuntimeCore) -> bool {
        Self::open_standalone_core(self, rt)
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn open_core_with_boxed<'a>(
        &mut self,
        rt: &mut RuntimeCore,
        show: FileDialogShowFn<'a>,
    ) -> bool {
        Self::open_core_with(self, rt, show)
    }
    #[inline]
    fn cancel_core(&mut self, rt: &mut RuntimeCore, app: &mut dyn AppDriver) {
        if let Some(p) = self.get_mut() {
            p.cancel_core(rt, app);
        }
    }
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[inline]
    fn dismiss(&mut self) {
        if let Some(p) = self.inner.as_deref_mut() {
            p.dismiss();
        }
    }
}

/// Whether real-window native file dialogs stay virtual so requests remain pending in
/// `RuntimeCore` for `tree.fileDialog` and synthetic `--inspect-socket` input events.
#[inline]
#[doc(hidden)] pub const fn virtual_file_dialogs_for(
    dev_tooling: bool,
    inspect_socket_active: bool,
) -> bool {
    dev_tooling && inspect_socket_active
}

/// Pop-up menu callbacks registered lazily when `POPUP_MENU_HOOK` activates.
#[doc(hidden)] pub struct PopupMenuHostHooks {
    #[doc(hidden)] pub start: fn(Waker),
    #[doc(hidden)] pub new_presenter: fn(Waker) -> Box<dyn PopupMenuPresenter>,
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    #[doc(hidden)] pub will_suppress_left_mouse_down: fn(&rune_objc::app_kit::NSEvent) -> bool,
}

static PENDING_POPUP_TURN: Mutex<Option<Waker>> = Mutex::new(None);
static POPUP_MENU_HOST: OnceLock<PopupMenuHostHooks> = OnceLock::new();

/// Registers the pop-up menu host callbacks and forwards any waker already saved by the event
/// loop. The first registration wins for the slot.
#[doc(hidden)] pub fn register_popup_menu_host(hooks: PopupMenuHostHooks) {
    let start = hooks.start;
    if POPUP_MENU_HOST.set(hooks).is_ok() {
        let pending_turn = crate::sync::lock_unpoisoned(&PENDING_POPUP_TURN).clone();
        if let Some(turn) = pending_turn {
            start(turn);
        }
    }
}

/// Returns the event loop's saved modal-turn waker even before `POPUP_MENU_HOOK` registers (used
/// by Win32 system/titlebar menu modal loops).
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
#[doc(hidden)] pub fn pending_popup_turn() -> Option<Waker> {
    crate::sync::lock_unpoisoned(&PENDING_POPUP_TURN).clone()
}

/// Whether `event` is a left mouse-down that a macOS pop-up menu will suppress. Returns `false`
/// until pop-up menu hooks are registered or latched by element/API usage.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn popup_menu_will_suppress_left_mouse_down(
    event: &rune_objc::app_kit::NSEvent,
) -> bool {
    #[cfg(feature = "desktop-shell")]
    {
        lazy_host(
            &POPUP_MENU_HOST,
            used::popup_menu_used,
            register_popup_menu_default,
        )
        .is_some_and(|h| (h.will_suppress_left_mouse_down)(event))
    }
    #[cfg(not(feature = "desktop-shell"))]
    {
        let _ = event;
        false
    }
}

/// Saves the event loop's modal-turn waker and forwards it to `popup_menu` once active.
#[doc(hidden)] pub fn popup_menu_start(turn: Waker) {
    *crate::sync::lock_unpoisoned(&PENDING_POPUP_TURN) = Some(turn.clone());
    if let Some(h) = POPUP_MENU_HOST.get() {
        (h.start)(turn);
    } else if used::popup_menu_used() {
        register_popup_menu_default();
    }
}

static POPUP_MENU_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)] pub fn register_popup_menu_bootstrap(boot: fn()) {
    POPUP_MENU_BOOTSTRAP.set(boot).ok();
}

#[cold]
#[inline(never)]
fn register_popup_menu_default() {
    run_bootstrap(&POPUP_MENU_BOOTSTRAP);
}

/// Lazy per-window pop-up menu presenter slot owned by `Host` and `OverlayCore`; stays unallocated
/// until used.
#[doc(hidden)] pub struct PopupMenuSlot {
    wake: Waker,
    inner: Option<Box<dyn PopupMenuPresenter>>,
}

impl Default for PopupMenuSlot {
    fn default() -> Self {
        Self::new(Arc::new(|| {}))
    }
}

impl PopupMenuSlot {
    #[doc(hidden)] pub fn new(wake: Waker) -> Self {
        Self { wake, inner: None }
    }
    #[doc(hidden)] pub fn connect(&mut self, wake: Waker) {
        debug_assert!(
            self.inner.is_none(),
            "PopupMenuSlot::connect called after presenter initialized"
        );
        self.wake = wake;
    }
    #[inline]
    fn get_mut(&mut self) -> Option<&mut (dyn PopupMenuPresenter + 'static)> {
        if self.inner.is_none() {
            let new_presenter = lazy_host(
                &POPUP_MENU_HOST,
                used::popup_menu_used,
                register_popup_menu_default,
            )?
            .new_presenter;
            self.inner = Some(new_presenter(self.wake.clone()));
        }
        self.inner.as_deref_mut()
    }
}

impl PopupMenuPresenter for PopupMenuSlot {
    #[inline]
    fn answer_core(&mut self, rt: &mut RuntimeCore, app: &mut dyn AppDriver) -> bool {
        self.inner
            .as_deref_mut()
            .is_some_and(|p| p.answer_core(rt, app))
    }
    #[inline]
    fn open_core(
        &mut self,
        rt: &mut RuntimeCore,
        app: &mut dyn AppDriver,
        window: Option<&Arc<Window>>,
        paints: bool,
    ) -> bool {
        self.get_mut()
            .is_some_and(|p| p.open_core(rt, app, window, paints))
    }
    #[inline]
    fn cancel_core(&mut self, rt: &mut RuntimeCore, app: &mut dyn AppDriver) {
        if let Some(p) = self.get_mut() {
            p.cancel_core(rt, app);
        }
    }
    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks"
    ))]
    #[inline]
    fn dismiss(&mut self) {
        if let Some(p) = self.inner.as_deref_mut() {
            p.dismiss();
        }
    }
}

#[cfg(target_os = "macos")]
static TIFF_TO_PNG_HOOK: HookSlot<fn(&[u8]) -> Option<ClipboardImage>> = HookSlot::new();

/// Registers the macOS TIFF-to-PNG transcoder hook on first file-drop target or clipboard use so
/// plain apps without drop targets or clipboard usage dead-strip ImageIO TIFF transcoding.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn register_tiff_to_png() {
    if TIFF_TO_PNG_HOOK.get().is_some() {
        return;
    }
    register_tiff_to_png_cold();
}

#[cfg(target_os = "macos")]
#[cold]
#[inline(never)]
fn register_tiff_to_png_cold() {
    TIFF_TO_PNG_HOOK.register(rune_transfer::clipboard::tiff_to_png);
}

/// Transcodes macOS TIFF bytes to PNG through the lazy `TIFF_TO_PNG_HOOK` slot.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn tiff_to_png_via_hook(tiff: &[u8]) -> Option<ClipboardImage> {
    if TIFF_TO_PNG_HOOK.get().is_none()
        && (used::USED_TIFF_TO_PNG.load(Ordering::Relaxed) || used::clipboard_used())
    {
        register_tiff_to_png_cold();
    }
    if let Some(&convert) = TIFF_TO_PNG_HOOK.get() {
        convert(tiff)
    } else {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            rune_transfer::clipboard::tiff_to_png(tiff)
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        {
            None
        }
    }
}

/// Desktop clipboard callbacks registered lazily when `CLIPBOARD_HOOK` activates.
#[doc(hidden)] pub struct ClipboardHostHooks {
    #[doc(hidden)] pub new_client: fn(Waker) -> Box<dyn ClipboardClient>,
    #[doc(hidden)] pub shutdown: fn(),
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub ensure_host_hooks: fn(),
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub clear_secret_now: fn(),
}

static CLIPBOARD_HOST: OnceLock<ClipboardHostHooks> = OnceLock::new();
static CLIPBOARD_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)] pub fn register_clipboard_bootstrap(boot: fn()) {
    CLIPBOARD_BOOTSTRAP.set(boot).ok();
}

/// Registers the desktop clipboard host hooks (first wins).
#[doc(hidden)] pub fn register_clipboard_host(hooks: ClipboardHostHooks) {
    CLIPBOARD_HOST.set(hooks).ok();
}

#[cold]
#[inline(never)]
fn register_clipboard_default() {
    run_bootstrap(&CLIPBOARD_BOOTSTRAP);
}

/// Whether desktop clipboard hooks are registered or latched by element/API usage.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[inline(always)]
#[doc(hidden)] pub fn clipboard_hook_registered() -> bool {
    CLIPBOARD_HOST.get().is_some() || used::clipboard_used()
}

/// Ensures host-owned clipboard callbacks in `rune-transfer` are registered on desktop Unix.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[inline]
#[doc(hidden)] pub fn clipboard_ensure_host_hooks() {
    #[cfg(any(test, feature = "test-hooks"))]
    {
        (ensure_host_for_test(&CLIPBOARD_HOST, register_clipboard_default).ensure_host_hooks)();
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    if let Some(h) = lazy_host(
        &CLIPBOARD_HOST,
        used::clipboard_used,
        register_clipboard_default,
    ) {
        (h.ensure_host_hooks)();
    }
}

/// Wipes the secret Rune copied last on Windows, if clipboard hooks are registered or latched.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn clipboard_clear_secret_now() {
    if let Some(h) = lazy_host(
        &CLIPBOARD_HOST,
        used::clipboard_used,
        register_clipboard_default,
    ) {
        (h.clear_secret_now)();
    }
}

/// Tears down the shared desktop clipboard worker if clipboard hooks were ever registered.
#[inline]
#[doc(hidden)] pub fn clipboard_shutdown() {
    if let Some(h) = CLIPBOARD_HOST.get() {
        (h.shutdown)();
    }
}

/// Lazy per-window clipboard client slot owned by `Host`; stays unallocated until used.
#[doc(hidden)] pub struct ClipboardSlot {
    wake: Waker,
    inner: OnceCell<Box<dyn ClipboardClient>>,
}

impl Default for ClipboardSlot {
    fn default() -> Self {
        Self::new(Arc::new(|| {}))
    }
}

impl ClipboardSlot {
    #[doc(hidden)] pub fn new(wake: Waker) -> Self {
        Self {
            wake,
            inner: OnceCell::new(),
        }
    }
    #[doc(hidden)] pub fn connect(&mut self, wake: Waker) {
        self.wake = wake.clone();
        if let Some(inner) = self.inner.get_mut() {
            inner.connect(wake);
        }
    }
    #[inline]
    fn get(&self) -> Option<&dyn ClipboardClient> {
        if let Some(inner) = self.inner.get() {
            return Some(&**inner);
        }
        let new_client = lazy_host(
            &CLIPBOARD_HOST,
            used::clipboard_used,
            register_clipboard_default,
        )?
        .new_client;
        Some(&**self.inner.get_or_init(|| new_client(self.wake.clone())))
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn get_or_init_for_test(&self) -> &dyn ClipboardClient {
        if let Some(inner) = self.inner.get() {
            return &**inner;
        }
        let new_client =
            ensure_host_for_test(&CLIPBOARD_HOST, register_clipboard_default).new_client;
        &**self.inner.get_or_init(|| new_client(self.wake.clone()))
    }
    #[inline]
    #[doc(hidden)] pub fn flush_core(&self, rt: &mut RuntimeCore) {
        if let Some(client) = self.get() {
            client.flush_core(rt);
        }
    }
    #[inline]
    #[doc(hidden)] pub fn receive_core(&self, rt: &mut RuntimeCore) -> bool {
        self.get().is_some_and(|client| client.receive_core(rt))
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn use_memory(&mut self, clipboard: &rune_transfer::clipboard::MemoryClipboard) {
        let _ = self.get_or_init_for_test();
        if let Some(inner) = self.inner.get_mut() {
            inner.use_memory(clipboard);
        }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn read_core(&self, rt: &RuntimeCore) {
        self.get_or_init_for_test().read_core(rt);
    }
}

impl ClipboardClient for ClipboardSlot {
    fn connect(&mut self, wake: Waker) {
        Self::connect(self, wake);
    }
    fn flush_core(&self, rt: &mut RuntimeCore) {
        Self::flush_core(self, rt);
    }
    fn receive_core(&self, rt: &mut RuntimeCore) -> bool {
        Self::receive_core(self, rt)
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn use_memory(&mut self, clipboard: &rune_transfer::clipboard::MemoryClipboard) {
        Self::use_memory(self, clipboard);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn read_core(&self, rt: &RuntimeCore) {
        Self::read_core(self, rt);
    }
}

#[doc(hidden)] pub type ClipboardWatchSubscribeFn = fn(Box<dyn Fn() + Send + Sync>) -> Box<dyn std::any::Any + Send>;

static CLIPBOARD_WATCH_HOST: OnceLock<ClipboardWatchSubscribeFn> = OnceLock::new();

/// Registers the desktop clipboard-change watcher callback (first wins).
#[doc(hidden)] pub fn register_clipboard_watch_host(subscribe: ClipboardWatchSubscribeFn) {
    CLIPBOARD_WATCH_HOST.set(subscribe).ok();
}

/// Event-loop owner of the shared `ClipboardSubscription` for `App::on_clipboard_change`.
#[derive(Default)]
#[doc(hidden)] pub struct ClipboardWatch {
    subscription: Option<Box<dyn std::any::Any + Send>>,
}

impl ClipboardWatch {
    /// Starts watching when any live host uses `App::on_clipboard_change`; drops otherwise.
    #[doc(hidden)] pub fn sync(
        &mut self,
        hosts: &[Option<Box<dyn AnyHost>>],
        proxy: &EventLoopProxy<WakeEvent>,
    ) {
        let Some(&subscribe) = CLIPBOARD_WATCH_HOST.get() else {
            return;
        };
        if !hosts
            .iter()
            .flatten()
            .any(|h| !h.finished() && h.has_clipboard_change_hook())
        {
            self.shutdown();
        } else if self.subscription.is_none() {
            let wake_proxy = proxy.clone();
            self.subscription = Some(subscribe(Box::new(move || {
                wake_proxy.send_event(WakeEvent::ClipboardChange).ok();
            })));
        }
    }
    /// Stops watching before the event loop closes.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.subscription = None;
    }
}

/// Dispatches a window's share sheet through `SHARE_HOOK`; returns `true` if answered immediately.
#[inline]
#[doc(hidden)] pub fn share_show_in_window(
    rt: &mut RuntimeCore,
    window: Option<&Window>,
    wake: impl FnOnce() -> Waker,
) -> bool {
    crate::runtime::hooks::share_show_in_window(rt, window.map(|w| w as &dyn std::any::Any), wake)
}

/// Where a drag without its own image takes a picture of what it drags: the surface's last frame.
#[doc(hidden)] pub struct SnapshotSource<'a> {
    #[doc(hidden)] pub gpu: &'a Gpu,
    #[doc(hidden)] pub renderer: &'a Renderer,
    /// The drawable's physical size.
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub scale: f32,
}

/// Desktop OS drag-out callbacks registered lazily when `drag_out` activates.
#[doc(hidden)] pub struct DragOutHostHooks {
    #[doc(hidden)] pub capture_and_notify:
        fn(&DragItem, [f32; 4], [f32; 4], Option<SnapshotSource<'_>>) -> Option<DragImage>,
    #[doc(hidden)] pub begin_from: fn(
        &Window,
        &RuntimeCore,
        DragOutStart,
        Option<SnapshotSource<'_>>,
        Arc<dyn Fn() + Send + Sync>,
    ),
    #[doc(hidden)] pub set_image: fn(&Window, &DragImage),
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub consume_macos_escape: fn(bool, bool) -> bool,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
        feature = "x11"
    ))]
    #[doc(hidden)] pub pump_x11: fn(),
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
        feature = "x11"
    ))]
    #[doc(hidden)] pub shutdown_x11: fn(),
}

static DRAG_OUT_HOST: OnceLock<DragOutHostHooks> = OnceLock::new();
static DRAG_OUT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)] pub fn register_drag_out_bootstrap(boot: fn()) {
    DRAG_OUT_BOOTSTRAP.set(boot).ok();
}

/// Registers the desktop OS drag-out callback table when `drag_out` activates.
/// The first registration wins.
#[doc(hidden)] pub fn register_drag_out_host(hooks: DragOutHostHooks) {
    DRAG_OUT_HOST.set(hooks).ok();
}

#[cold]
#[inline(never)]
fn register_drag_out_default() {
    run_bootstrap(&DRAG_OUT_BOOTSTRAP);
}

#[inline(always)]
fn drag_out_hooks() -> Option<&'static DragOutHostHooks> {
    lazy_host(
        &DRAG_OUT_HOST,
        used::drag_out_used,
        register_drag_out_default,
    )
}

/// Consumes a macOS Escape press/release belonging to an active OS drag-out session.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn drag_out_consume_macos_escape(pressed: bool, repeat: bool) -> bool {
    drag_out_hooks().is_some_and(|h| (h.consume_macos_escape)(pressed, repeat))
}

/// Pumps any active X11 XDND drag-out source session; no-op when drag-out is unregistered.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    feature = "x11"
))]
#[inline]
#[doc(hidden)] pub fn drag_out_pump_x11() {
    if let Some(h) = drag_out_hooks() {
        (h.pump_x11)();
    }
}

/// Tears down any X11 XDND drag-out source helper on event-loop exit; no-op when unregistered.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    feature = "x11"
))]
#[inline]
#[doc(hidden)] pub fn drag_out_shutdown_x11() {
    if let Some(h) = drag_out_hooks() {
        (h.shutdown_x11)();
    }
}

/// Captures an element snapshot from `source` when `item` carries no custom image, then notifies
/// `DragItem::on_image` with whichever picture the drag will show.
#[doc(hidden)] pub fn drag_out_capture_and_notify(
    item: &DragItem,
    clear: [f32; 4],
    rect: [f32; 4],
    source: Option<SnapshotSource<'_>>,
) -> Option<DragImage> {
    let Some(h) = drag_out_hooks() else {
        debug_assert!(
            false,
            "drag_out::capture_and_notify dispatched without drag-out hook registered"
        );
        return None;
    };
    (h.capture_and_notify)(item, clear, rect, source)
}

/// Starts the OS drag `start` armed on `window` and queues its outcome for `rt`.
#[doc(hidden)] pub fn drag_out_begin_from(
    window: &Window,
    rt: &RuntimeCore,
    start: DragOutStart,
    source: Option<SnapshotSource<'_>>,
    wake: impl Fn() + Send + Sync + 'static,
) {
    let Some(h) = drag_out_hooks() else {
        debug_assert!(
            false,
            "drag_out::begin_from dispatched without drag-out hook registered"
        );
        let sink = rt.drag_end_sink();
        sink.borrow_mut().push((start.path, DragOutcome::Cancelled));
        wake();
        return;
    };
    (h.begin_from)(window, rt, start, source, Arc::new(wake));
}

/// Replaces the picture of the active OS drag started by `window`; no-op when unregistered.
#[inline]
#[doc(hidden)] pub fn drag_out_set_image(window: &Window, image: &DragImage) {
    if let Some(h) = drag_out_hooks() {
        (h.set_image)(window, image);
    }
}
