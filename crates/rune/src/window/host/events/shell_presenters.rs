//! Lazy `OnceLock` hook tables and type-erased presenter traits decoupling `crate::window` and
//! `crate::overlay` from Tier-B desktop-shell modules (`native_menu`, `file_dialog`,
//! `popup_menu`, `clipboard`, and `drag_out`).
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

use std::sync::{Arc, Mutex, OnceLock};

#[cfg(any(
    test,
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    )
))]
use rune_transfer::drag_out::{DragImage, DragItem};
use rune_transfer::drag_out::{DragOutStart, DragOutcome};
use winit::window::Window;

use crate::render::{Gpu, Renderer};
use crate::runtime::{AppDriver, RuntimeCore, Waker};

/// Type-erased per-window clipboard client backed by `crate::clipboard::Client`.
pub(crate) trait ClipboardClient {
    fn flush_core(&self, rt: &mut RuntimeCore);
}

/// Type-erased per-window file-dialog presenter backed by `crate::file_dialog::Presenter`.
pub(crate) trait FileDialogPresenter {
    fn cancel_core(&mut self, rt: &mut RuntimeCore, app: &mut dyn AppDriver);

    #[cfg(any(
        feature = "tooling",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    ))]
    fn dismiss(&mut self);
}

/// Type-erased per-window pop-up menu presenter backed by `crate::popup_menu::Presenter`.
pub(crate) trait PopupMenuPresenter {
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
        test
    ))]
    fn dismiss(&mut self);
}

/// Native-menu lifecycle callbacks registered lazily when `native_menu` activates.
#[cfg(all(
    feature = "desktop-shell",
    any(target_os = "macos", all(target_os = "linux", feature = "dbus"))
))]
pub(crate) struct NativeMenuHostHooks {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    pub(crate) shutdown: fn(),
    #[cfg(target_os = "macos")]
    pub(crate) bar_waits: fn() -> bool,
    #[cfg(target_os = "macos")]
    pub(crate) bar_ready: fn() -> bool,
    #[cfg(target_os = "macos")]
    pub(crate) settle_standard_menus: fn(),
    #[cfg(target_os = "macos")]
    pub(crate) adopt_standard_view: fn(),
    #[cfg(target_os = "macos")]
    pub(crate) take_unhandled: fn(Option<&crate::KeyEvent>) -> Option<crate::runtime::Unhandled>,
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
pub(crate) fn register_native_menu_host(hooks: NativeMenuHostHooks) {
    NATIVE_MENU_HOST.set(hooks).ok();
}

/// Activates native menus for regular macOS apps built with `macos-standard-menus`.
#[cfg(all(target_os = "macos", feature = "macos-standard-menus"))]
#[inline]
pub(crate) fn native_menu_register_standard() {
    crate::native_menu::register_native_menu();
}

/// Begins deferring macOS menu-bar creation until the first window's first frame when native menus
/// are registered, returning `true` to suppress winit's eager default menu.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn native_menu_bar_waits() -> bool {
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
pub(crate) fn native_menu_bar_ready() {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.bar_ready)();
    }
}

/// Reconciles macOS standard Edit menu items once AppKit finishes launching.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn native_menu_settle_standard_menus() {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.settle_standard_menus)();
    }
}

/// Hooks `WinitView` standard menu action selectors after window or panel creation.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn native_menu_adopt_standard_view() {
    #[cfg(feature = "desktop-shell")]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.adopt_standard_view)();
    }
}

/// Returns the pending fallback action for a key press handed from a macOS menu item.
#[inline]
pub(crate) fn native_menu_take_unhandled(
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

/// Tears down any process-wide native menu worker before exit (Linux `com.canonical.dbusmenu`).
#[inline]
pub(crate) fn native_menu_shutdown() {
    #[cfg(all(target_os = "linux", feature = "dbus", feature = "desktop-shell"))]
    if let Some(h) = NATIVE_MENU_HOST.get() {
        (h.shutdown)();
    }
}

#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
static FILE_DIALOG_WINDOW_FOCUS: OnceLock<fn(&Window, bool)> = OnceLock::new();

/// Notifies the Linux file-dialog portal helper of window focus changes without registering
/// `FILE_DIALOG_HOOK`, so dialogs opened before first hook activation observe the focused parent.
#[cfg(all(feature = "native-file-dialog", target_os = "linux"))]
#[inline]
pub(crate) fn file_dialog_window_focus(window: &Window, focused: bool) {
    let hook = *FILE_DIALOG_WINDOW_FOCUS.get_or_init(|| crate::file_dialog::window_focus);
    hook(window, focused);
}

/// Whether real-window native file dialogs stay virtual so requests remain pending in
/// `RuntimeCore` for `tree.fileDialog` and synthetic `--inspect-socket` input events.
#[inline]
pub(crate) const fn virtual_file_dialogs_for(
    dev_tooling: bool,
    inspect_socket_active: bool,
) -> bool {
    dev_tooling && inspect_socket_active
}

static PENDING_POPUP_TURN: Mutex<Option<Waker>> = Mutex::new(None);
static POPUP_MENU_HOST: OnceLock<fn(Waker)> = OnceLock::new();

/// Registers the pop-up menu modal-turn callback and forwards any waker already saved by the event
/// loop. The first registration wins for the slot.
pub(crate) fn register_popup_menu_host(start: fn(Waker)) {
    POPUP_MENU_HOST.set(start).ok();
    let pending_turn = crate::sync::lock_unpoisoned(&PENDING_POPUP_TURN).clone();
    if let Some(turn) = pending_turn {
        start(turn);
    }
}

/// Returns the event loop's saved modal-turn waker even before `POPUP_MENU_HOOK` registers (used
/// by Win32 system/titlebar menu modal loops).
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
pub(crate) fn pending_popup_turn() -> Option<Waker> {
    crate::sync::lock_unpoisoned(&PENDING_POPUP_TURN).clone()
}

/// Saves the event loop's modal-turn waker and forwards it to `popup_menu` once active.
pub(crate) fn popup_menu_start(turn: Waker) {
    *crate::sync::lock_unpoisoned(&PENDING_POPUP_TURN) = Some(turn.clone());
    if let Some(&start) = POPUP_MENU_HOST.get() {
        start(turn);
    } else if crate::el::used::popup_menu_used() {
        register_popup_menu_default();
    }
}

#[cold]
#[inline(never)]
fn register_popup_menu_default() {
    crate::popup_menu::register_popup_menu();
}

static CLIPBOARD_SHUTDOWN: OnceLock<fn()> = OnceLock::new();

/// Registers the desktop clipboard shutdown hook when `CLIPBOARD_HOOK` activates.
/// The first registration wins.
pub(crate) fn register_clipboard_host(shutdown: fn()) {
    CLIPBOARD_SHUTDOWN.set(shutdown).ok();
}

/// Tears down the shared desktop clipboard worker if clipboard hooks were ever registered.
#[inline]
pub(crate) fn clipboard_shutdown() {
    if let Some(&shutdown) = CLIPBOARD_SHUTDOWN.get() {
        shutdown();
    }
}

/// Where a drag without its own image takes a picture of what it drags: the surface's last frame.
pub(crate) struct SnapshotSource<'a> {
    pub(crate) gpu: &'a Gpu,
    pub(crate) renderer: &'a Renderer,
    /// The drawable's physical size.
    pub(crate) size: (u32, u32),
    pub(crate) scale: f32,
}

/// Desktop OS drag-out callbacks registered lazily when `drag_out` activates.
pub(crate) struct DragOutHostHooks {
    #[cfg(any(
        test,
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )
    ))]
    pub(crate) capture_and_notify:
        fn(&DragItem, [f32; 4], [f32; 4], Option<SnapshotSource<'_>>) -> Option<DragImage>,
    pub(crate) begin_from: fn(
        &Window,
        &RuntimeCore,
        DragOutStart,
        Option<SnapshotSource<'_>>,
        Arc<dyn Fn() + Send + Sync>,
    ),
    #[cfg(target_os = "macos")]
    pub(crate) consume_macos_escape: fn(bool, bool) -> bool,
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
        feature = "x11"
    ))]
    pub(crate) pump_x11: fn(),
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
        feature = "x11"
    ))]
    pub(crate) shutdown_x11: fn(),
}

static DRAG_OUT_HOST: OnceLock<DragOutHostHooks> = OnceLock::new();

/// Registers the desktop OS drag-out callback table when `drag_out` activates.
/// The first registration wins.
pub(crate) fn register_drag_out_host(hooks: DragOutHostHooks) {
    DRAG_OUT_HOST.set(hooks).ok();
}

#[cold]
#[inline(never)]
fn register_drag_out_default() {
    crate::drag_out::register_drag_out();
}

#[inline(always)]
fn drag_out_hooks() -> Option<&'static DragOutHostHooks> {
    if let Some(h) = DRAG_OUT_HOST.get() {
        return Some(h);
    }
    if crate::el::used::drag_out_used() {
        register_drag_out_default();
        return DRAG_OUT_HOST.get();
    }
    None
}

/// Consumes a macOS Escape press/release belonging to an active OS drag-out session.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn drag_out_consume_macos_escape(pressed: bool, repeat: bool) -> bool {
    drag_out_hooks().is_some_and(|h| (h.consume_macos_escape)(pressed, repeat))
}

/// Pumps any active X11 XDND drag-out source session; no-op when drag-out is unregistered.
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    feature = "x11"
))]
#[inline]
pub(crate) fn drag_out_pump_x11() {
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
pub(crate) fn drag_out_shutdown_x11() {
    if let Some(h) = drag_out_hooks() {
        (h.shutdown_x11)();
    }
}

/// Captures an element snapshot from `source` when `item` carries no custom image, then notifies
/// `DragItem::on_image` with whichever picture the drag will show.
#[cfg(any(
    test,
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    )
))]
pub(crate) fn drag_out_capture_and_notify(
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
pub(crate) fn drag_out_begin_from(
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
