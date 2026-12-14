//! [`MenuGuard`] and macOS `BAR` / `BAR_WAIT` menu-bar installation lifecycle.

use std::sync::{Arc, Weak};

use crate::app::Shared;
use crate::machine::Attempt;

#[cfg(target_os = "ios")]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "ios")]
use super::ios;
#[cfg(all(target_os = "linux", feature = "dbus"))]
use super::linux;
#[cfg(target_os = "macos")]
use super::{bar_wait, default_macos, macos, standard_macos};
#[cfg(target_os = "windows")]
use super::win32;
use super::{Dispatch, HubCore, MenuError, Presence, dispatch_typed, enqueue_core, validate};

#[cfg(target_os = "ios")]
static NEXT_IOS_GUARD: AtomicU64 = AtomicU64::new(1);

/// Who holds the macOS menu bar's custom items: nobody, or the guard of the App whose window
/// last took focus (`MenuGuard::claim`), with the items it put there.
#[cfg(target_os = "macos")]
enum Bar {
    Free,
    Owned { guard: u64, native: macos::Native },
}

/// `BAR`'s cell. Only the main thread holds a `Native`, so its thread-locals end only with the
/// process (`std::process::exit`), in no set order: the `Native` is left to the process then,
/// because taking its items out reads thread-locals that may be gone (a panic, so an abort).
#[cfg(target_os = "macos")]
struct Held(Bar);

#[cfg(target_os = "macos")]
impl Drop for Held {
    fn drop(&mut self) {
        std::mem::forget(std::mem::replace(&mut self.0, Bar::Free));
    }
}

#[cfg(target_os = "macos")]
thread_local! {
    static BAR: std::cell::RefCell<Held> = const { std::cell::RefCell::new(Held(Bar::Free)) };
    static NEXT_GUARD: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
    /// The launch's menu bar while it waits for the first window's first frame.
    static BAR_WAIT: std::cell::Cell<bar_wait::BarWait> = const { std::cell::Cell::new(bar_wait::BarWait::new()) };
}

#[cfg(target_os = "macos")]
pub(super) fn bar_state<R>(f: impl FnOnce(&mut bar_wait::BarWait) -> R) -> R {
    BAR_WAIT.with(|cell| {
        let mut wait = cell.get();
        let out = f(&mut wait);
        cell.set(wait);
        out
    })
}

/// `default_macos::ensure`, once a launch's waiting menu bar is made: winit's default menu is
/// the root it keeps.
#[cfg(target_os = "macos")]
pub(crate) fn ensure_default_menu(app: &objc2_app_kit::NSApplication) -> objc2::rc::Retained<objc2_app_kit::NSMenu> {
    bar_ready();
    default_macos::ensure(app)
}

/// `default_macos::promote`, once a launch's waiting menu bar is made.
#[cfg(target_os = "macos")]
pub(crate) fn promote_default_menu(app: &objc2_app_kit::NSApplication) {
    bar_ready();
    default_macos::promote(app);
}

/// The event loop starts a regular app with winit's default menu turned off: the menu bar is
/// made once the first window's first frame is on its way (`bar_ready`).
#[cfg(target_os = "macos")]
pub(crate) fn bar_waits() {
    bar_state(bar_wait::BarWait::begin);
}

/// The menu bar a launch left waiting, now: winit's default menu, then the standard items its
/// window starts asked for. A window's own items follow as its guard drains. Called once the
/// first window's first frame is on its way, at the end of a launch that drew none, and by
/// whatever needs the menu bar before that (`ensure_default_menu`). True when this call made it.
#[cfg(target_os = "macos")]
pub(crate) fn bar_ready() -> bool {
    let Some(owed) = bar_state(bar_wait::BarWait::end) else { return false };
    winit::platform::macos::install_default_menu();
    if let Some(opt_in) = owed.standard { standard_macos::install(opt_in); }
    true
}

/// Lists `window` in the Window menu now, as AppKit does when a window is ordered in. The
/// launch's first window was ordered in before its menu bar was made (`bar_ready`): AppKit
/// would list it once the app is active, after the launch's later windows, where it was the
/// first of the list.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn list_window(window: &winit::window::Window) {
    let (Some(mtm), Some(window)) = (objc2::MainThreadMarker::new(), crate::platform::macos::ns_window(window)) else { return };
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    // SAFETY: main thread; the window and its title are retained across AppKit's own call for
    // a window's item (it adds the item when the window has none).
    unsafe {
        if window.isExcludedFromWindowsMenu() { return; }
        let _: () = objc2::msg_send![&*app, changeWindowsItem: &*window, title: &*window.title(), filename: false];
    }
}

#[allow(clippy::type_complexity)]
struct NativeMenuHooks {
    drain: fn(&mut MenuGuard),
    #[cfg(not(target_arch = "wasm32"))]
    claim: fn(&mut MenuGuard),
    #[cfg(target_os = "windows")]
    attach_hwnd: fn(&mut MenuGuard, windows_sys::Win32::Foundation::HWND),
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    attach_window_linux: fn(&mut MenuGuard, &winit::window::Window, crate::runtime::Waker),
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    detach_window: fn(&mut MenuGuard),
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    detach_destroyed: fn(&mut MenuGuard),
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    has_native_menubar: fn(&MenuGuard) -> bool,
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    match_accelerator: fn(
        &MenuGuard,
        Option<crate::PhysicalKeyCode>,
        Option<&crate::KeyEvent>,
        crate::Mods,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)>,
    drop_guard: fn(&mut MenuGuard),
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    shutdown: fn(),
}

static NATIVE_MENU_HOOK: crate::runtime::hooks::HookSlot<NativeMenuHooks> =
    crate::runtime::hooks::HookSlot::new();

/// Registers the custom native-menu host hooks on first `MenuItem`, `App::menu_item`,
/// `AppHandle::set_menu`, or `AboutPanel` use.
#[inline]
pub(crate) fn register_native_menu() {
    if NATIVE_MENU_HOOK.get().is_some() {
        return;
    }
    register_native_menu_cold();
}

#[cold]
#[inline(never)]
fn register_native_menu_cold() {
    NATIVE_MENU_HOOK.register(NativeMenuHooks {
        drain: MenuGuard::drain_impl,
        #[cfg(not(target_arch = "wasm32"))]
        claim: MenuGuard::claim_impl,
        #[cfg(target_os = "windows")]
        attach_hwnd: MenuGuard::attach_hwnd_impl,
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        attach_window_linux: MenuGuard::attach_window_linux_impl,
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        detach_window: MenuGuard::detach_window_impl,
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        detach_destroyed: MenuGuard::detach_destroyed_impl,
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        has_native_menubar: MenuGuard::has_native_menubar_impl,
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        match_accelerator: MenuGuard::match_accelerator_impl,
        drop_guard: MenuGuard::drop_guard_impl,
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        shutdown: linux::shutdown,
    });
}

#[cfg(test)]
pub(crate) fn native_menu_hook_registered() -> bool {
    NATIVE_MENU_HOOK.get().is_some()
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline]
pub(super) fn shutdown_linux() {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.shutdown)();
    }
}

pub(crate) struct MenuGuard {
    core: Weak<HubCore>,
    dispatch: Dispatch,
    /// Whether the bar holds this guard's items.
    placed: Placed,
    /// This guard's name in the process-wide menu bar (`BAR` on macOS, `ACTIVE` on iOS); `0`
    /// until the first hooked `drain` or `claim`.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    id: u64,
    /// Attached per-window Win32 menu bar on standard OS-decorated Windows windows.
    #[cfg(target_os = "windows")]
    win32: Option<win32::Native>,
    /// Lightweight Win32 `WM_ENTERMENULOOP` modal-turn subclass kept on standard OS-decorated
    /// windows while `NATIVE_MENU_HOOK` is unregistered (also retains the `HWND` for lazy upgrade).
    #[cfg(target_os = "windows")]
    win32_modal_turns: Option<win32::ModalTurnsGuard>,
    /// Attached per-window Linux `com.canonical.dbusmenu` global menu controller.
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    linux: Option<linux::Native>,
    /// `true` when `attach_window` ran on Linux before `NATIVE_MENU_HOOK` registered so
    /// `Host::drain` lazily attaches once `AppHandle::set_menu` registers the hook.
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    needs_window_attach: bool,
}

/// Where this guard's items stand: not in the bar yet, or the set it last put there.
#[derive(Clone, Copy)]
enum Placed {
    /// Its first drain, or another App's window took the bar since.
    Fresh,
    /// The bar holds the items of this revision.
    Synced(Attempt),
}

impl MenuGuard {
    pub(crate) fn attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> Self {
        let weak = Arc::downgrade(shared);
        let dispatch: Dispatch = Arc::new(move |revision, id| {
            if let Some(shared) = weak.upgrade() {
                dispatch_typed(&shared, revision, id);
            }
        });
        Self::attach_core(&shared.menus.core, dispatch, headless)
    }

    fn attach_core(core: &Arc<HubCore>, dispatch: Dispatch, headless: bool) -> Self {
        let mut state = crate::sync::lock_unpoisoned(&core.state);
        state.presence = Presence::Running { headless };
        if !state.descriptions.is_empty() && let Err(error) = validate(&state.descriptions) {
            state.clear();
            state.errors.push(error);
        }
        drop(state);
        let mut guard = Self {
            core: Arc::downgrade(core),
            dispatch,
            placed: Placed::Fresh,
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            id: 0,
            #[cfg(target_os = "windows")]
            win32: None,
            #[cfg(target_os = "windows")]
            win32_modal_turns: None,
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            linux: None,
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            needs_window_attach: false,
        };
        guard.drain();
        guard
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn ensure_id(&mut self) -> u64 {
        if self.id == 0 {
            #[cfg(target_os = "macos")]
            {
                self.id = NEXT_GUARD.with(|n| n.replace(n.get() + 1));
            }
            #[cfg(target_os = "ios")]
            {
                self.id = NEXT_IOS_GUARD.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.id
    }

    /// Attaches a Win32 menu bar to a standard OS-decorated Windows `window` and installs any
    /// queued items immediately. Custom-titlebar and borderless windows call `detach_window`
    /// instead so Rune's custom chrome is not clobbered.
    #[cfg(target_os = "windows")]
    pub(crate) fn attach_window(&mut self, window: &winit::window::Window) {
        self.win32_modal_turns = None;
        let Some(hwnd) = crate::platform::win32::hwnd(window) else {
            return;
        };
        let Some(h) = NATIVE_MENU_HOOK.get() else {
            self.win32_modal_turns = win32::ModalTurnsGuard::new(hwnd);
            return;
        };
        (h.attach_hwnd)(self, hwnd);
    }

    #[cfg(all(test, target_os = "windows"))]
    pub(super) fn attach_hwnd(&mut self, hwnd: windows_sys::Win32::Foundation::HWND) {
        register_native_menu();
        self.win32_modal_turns = None;
        self.attach_hwnd_impl(hwnd);
    }

    #[cfg(target_os = "windows")]
    fn attach_hwnd_impl(&mut self, hwnd: windows_sys::Win32::Foundation::HWND) {
        self.win32 = None;
        match win32::Native::new(hwnd) {
            Ok(native) => {
                self.win32 = Some(native);
                self.placed = Placed::Fresh;
                self.drain_impl();
            }
            Err(error) => {
                eprintln!("rune: {error}");
                if let Some(core) = self.core.upgrade() {
                    crate::sync::lock_unpoisoned(&core.state).errors.push(error);
                }
            }
        }
    }

    /// Attaches a Linux `com.canonical.dbusmenu` global menu controller to `window` and syncs
    /// any queued items immediately. `wake` wakes the window's event loop when
    /// `com.canonical.AppMenu.Registrar` appears or disappears on the session bus.
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    pub(crate) fn attach_window(
        &mut self,
        window: &winit::window::Window,
        wake: crate::runtime::Waker,
    ) {
        let Some(h) = NATIVE_MENU_HOOK.get() else {
            self.needs_window_attach = true;
            return;
        };
        self.needs_window_attach = false;
        (h.attach_window_linux)(self, window, wake);
    }

    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline]
    pub(crate) fn needs_window_attach(&self) -> bool {
        self.needs_window_attach && NATIVE_MENU_HOOK.get().is_some()
    }

    #[cfg(all(target_os = "linux", feature = "dbus"))]
    fn attach_window_linux_impl(
        &mut self,
        window: &winit::window::Window,
        wake: crate::runtime::Waker,
    ) {
        self.linux = None;
        self.linux = Some(linux::Native::new(window, wake));
        self.placed = Placed::Fresh;
        self.drain_impl();
    }

    /// Detaches any active per-window native menu bar (for window release/teardown or Windows
    /// custom-titlebar windows).
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    pub(crate) fn detach_window(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.win32_modal_turns = None;
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.needs_window_attach = false;
        }
        self.placed = Placed::Fresh;
        if let Some(h) = NATIVE_MENU_HOOK.get() {
            (h.detach_window)(self);
        }
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn detach_window_impl(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.win32 = None;
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.linux = None;
        }
        self.placed = Placed::Fresh;
    }

    /// Detaches any active per-window native menu bar for an already-destroyed native window,
    /// skipping dead-XID X11 property deletes while still cleaning up D-Bus and local state.
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    pub(crate) fn detach_destroyed(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.win32_modal_turns = None;
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.needs_window_attach = false;
        }
        self.placed = Placed::Fresh;
        if let Some(h) = NATIVE_MENU_HOOK.get() {
            (h.detach_destroyed)(self);
        }
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn detach_destroyed_impl(&mut self) {
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        if let Some(linux) = self.linux.as_mut() {
            linux.mark_window_destroyed();
        }
        self.detach_window_impl();
    }

    /// Whether an OS native menu bar is currently attached or exported and visible for this window.
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "windows",
            all(target_os = "linux", feature = "dbus"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn has_native_menubar(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.core.upgrade().is_some_and(|core| {
                matches!(
                    crate::sync::lock_unpoisoned(&core.state).presence,
                    Presence::Running { headless: false }
                )
            })
        }
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        {
            NATIVE_MENU_HOOK
                .get()
                .is_some_and(|h| (h.has_native_menubar)(self))
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            all(target_os = "linux", feature = "dbus"),
        )))]
        {
            false
        }
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn has_native_menubar_impl(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.win32.as_ref().is_some_and(win32::Native::has_attached_menubar)
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.linux.as_ref().is_some_and(linux::Native::has_exported_menubar)
        }
    }

    /// Matches a key press against the active native menu bar's enabled `key_equivalent` items.
    /// Returns `(run, keys_first)` when an item matches.
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline]
    pub(crate) fn match_accelerator(
        &self,
        physical: Option<crate::PhysicalKeyCode>,
        logical: Option<&crate::KeyEvent>,
        mods: crate::Mods,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
        NATIVE_MENU_HOOK
            .get()
            .and_then(|h| (h.match_accelerator)(self, physical, logical, mods))
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    fn match_accelerator_impl(
        &self,
        physical: Option<crate::PhysicalKeyCode>,
        logical: Option<&crate::KeyEvent>,
        mods: crate::Mods,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
        #[cfg(target_os = "windows")]
        {
            self.win32.as_ref()?.match_accelerator(physical, logical, mods)
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            let native = self.linux.as_ref()?;
            if !native.has_exported_menubar() {
                return None;
            }
            native.match_accelerator(physical, logical, mods)
        }
    }

    pub(crate) fn fire(&self, selector: &str) -> Result<(), MenuError> {
        register_native_menu();
        let Some(core) = self.core.upgrade() else { return Err(MenuError::NotRunning) };
        enqueue_core(&core, &*self.dispatch, selector, None)
    }

    /// This App's window took focus: its items take the menu bar, so they act in it. An App
    /// without items of its own leaves the bar to the one that has it.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn claim(&mut self) {
        if let Some(h) = NATIVE_MENU_HOOK.get() {
            (h.claim)(self);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn claim_impl(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let Some(core) = self.core.upgrade() else { return };
            let state = crate::sync::lock_unpoisoned(&core.state);
            if state.presence.headless() || state.descriptions.is_empty() { return; }
            drop(state);
            let id = self.ensure_id();
            let taken = BAR.with(|bar| match &bar.borrow().0 {
                Bar::Owned { guard, .. } => *guard != id,
                Bar::Free => true,
            });
            if taken {
                // The previous holder's items leave with its `Native`, before this one's go in.
                BAR.with(|bar| bar.borrow_mut().0 = Bar::Free);
                self.placed = Placed::Fresh;
                self.drain_impl();
            }
        }
        #[cfg(target_os = "ios")]
        {
            let Some(core) = self.core.upgrade() else { return };
            let state = crate::sync::lock_unpoisoned(&core.state);
            if state.presence.headless() || state.descriptions.is_empty() { return; }
            drop(state);
            let id = self.ensure_id();
            if ios::release_for_claim(id) {
                self.placed = Placed::Fresh;
                self.drain_impl();
            }
        }
    }

    #[inline]
    pub(crate) fn drain(&mut self) {
        if let Some(h) = NATIVE_MENU_HOOK.get() {
            (h.drain)(self);
        }
    }

    fn drain_impl(&mut self) {
        #[cfg(target_os = "windows")]
        if self.win32.is_none() && let Some(guard) = self.win32_modal_turns.take() {
            let hwnd = guard.hwnd();
            drop(guard);
            self.attach_hwnd_impl(hwnd);
            return;
        }
        // Reconcile async D-Bus registration or disconnect before checking whether descriptions
        // changed so Wayland/X11 address announcements and disconnect fallbacks take effect
        // immediately on wake.
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        if let Some(native) = &mut self.linux {
            native.poll_bus();
        }
        // A launch's menu bar waits for the first frame; this guard's items go in after it.
        #[cfg(target_os = "macos")]
        if bar_state(|wait| wait.waits()) { return; }
        let Some(core) = self.core.upgrade() else { return };
        let state = crate::sync::lock_unpoisoned(&core.state);
        if matches!(self.placed, Placed::Synced(at) if at == state.revision.current()) { return; }
        let (descriptions, revision, headless) = (state.descriptions.clone(), state.revision.current(), state.presence.headless());
        drop(state);
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let id = self.ensure_id();
        let result = validate(&descriptions).and_then(|()| {
            if headless { return Ok(()); }
            #[cfg(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "ios",
                all(target_os = "linux", feature = "dbus"),
            ))]
            let make_sink = || -> Arc<dyn Fn(&str) + Send + Sync> {
                let weak = self.core.clone();
                let dispatch = self.dispatch.clone();
                Arc::new(move |id: &str| {
                    if let Some(core) = weak.upgrade()
                        && let Err(error) = enqueue_core(&core, &*dispatch, id, Some(revision))
                    {
                        eprintln!("rune: {error}");
                    }
                })
            };
            #[cfg(target_os = "macos")]
            {
                BAR.with(|bar| {
                    let mut bar = bar.borrow_mut();
                    let (next, result) = match std::mem::replace(&mut bar.0, Bar::Free) {
                        // Another window's App has the bar until this one's window takes focus.
                        Bar::Owned { guard, native } if guard != id => (Bar::Owned { guard, native }, Ok(())),
                        // Dropping the `Native` takes its items out.
                        Bar::Owned { .. } | Bar::Free if descriptions.is_empty() => (Bar::Free, Ok(())),
                        Bar::Owned { mut native, .. } => {
                            let result = native.set(&descriptions, make_sink());
                            (Bar::Owned { guard: id, native }, result)
                        }
                        Bar::Free => match macos::Native::new() {
                            Ok(mut native) => {
                                let result = native.set(&descriptions, make_sink());
                                (Bar::Owned { guard: id, native }, result)
                            }
                            Err(error) => (Bar::Free, Err(error)),
                        },
                    };
                    bar.0 = next;
                    result
                })
            }
            #[cfg(target_os = "ios")]
            {
                ios::sync_guard(id, &descriptions, make_sink())
            }
            #[cfg(target_os = "windows")]
            {
                let Some(native) = &mut self.win32 else { return Ok(()); };
                native.set(&descriptions, make_sink())
            }
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            {
                let Some(native) = &mut self.linux else { return Ok(()); };
                native.set(&descriptions, make_sink())
            }
            #[cfg(not(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "ios",
                all(target_os = "linux", feature = "dbus"),
            )))]
            { if descriptions.is_empty() { Ok(()) } else { Err(MenuError::Unsupported) } }
        });
        // The app's labels may have changed with its language since the menus were made.
        #[cfg(target_os = "macos")]
        if !headless && let Some(mtm) = objc2::MainThreadMarker::new() {
            default_macos::relabel(&objc2_app_kit::NSApplication::sharedApplication(mtm));
        }
        self.placed = Placed::Synced(revision);
        if let Err(error) = result {
            eprintln!("rune: {error}");
            crate::sync::lock_unpoisoned(&core.state).errors.push(error);
        }
    }

    fn drop_guard_impl(&mut self) {
        // The bar waits for the next window to take focus (`claim`).
        #[cfg(target_os = "macos")]
        if self.id != 0 {
            let id = self.id;
            BAR.try_with(|bar| {
                let mut bar = bar.borrow_mut();
                if matches!(&bar.0, Bar::Owned { guard, .. } if *guard == id) { bar.0 = Bar::Free; }
            }).ok();
        }
        #[cfg(target_os = "ios")]
        if self.id != 0 {
            ios::clear_guard(self.id);
        }
        #[cfg(target_os = "windows")]
        {
            self.win32 = None;
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.linux = None;
        }
    }
}

impl Drop for MenuGuard {
    fn drop(&mut self) {
        if let Some(core) = self.core.upgrade() {
            let mut state = crate::sync::lock_unpoisoned(&core.state);
            state.presence = Presence::Absent;
            state.clear();
        }
        if let Some(h) = NATIVE_MENU_HOOK.get() {
            (h.drop_guard)(self);
        }
    }
}
