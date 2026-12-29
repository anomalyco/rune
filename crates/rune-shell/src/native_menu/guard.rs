//! [`MenuGuard`] and macOS `BAR` / `BAR_WAIT` menu-bar installation lifecycle.

use std::sync::{Arc, Weak};

use crate::machine::Attempt;

#[cfg(target_os = "ios")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

#[cfg(target_os = "ios")]
use super::ios;
#[cfg(all(target_os = "linux", feature = "dbus"))]
use super::linux;
#[cfg(target_os = "macos")]
use super::{bar_wait, default_macos, macos, standard_macos};
#[cfg(target_os = "windows")]
use super::win32;
#[cfg(target_os = "macos")]
use super::Presence;
use super::{HubCore, MenuError, enqueue_core, hooks, validate};

#[cfg(target_os = "ios")]
static NEXT_IOS_GUARD: AtomicU64 = AtomicU64::new(1);

/// Who holds the macOS menu bar's custom items: nobody, or the guard of the App whose window
/// last took focus (`MenuGuard::claim`), with the items it put there.
#[cfg(target_os = "macos")]
enum Bar {
    Free,
    Owned { guard: u64, core: usize, revision: Attempt, native: macos::Native },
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
#[doc(hidden)] pub fn bar_state<R>(f: impl FnOnce(&mut bar_wait::BarWait) -> R) -> R {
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
#[doc(hidden)] pub fn ensure_default_menu(
    app: &rune_objc::app_kit::NSApplication,
) -> rune_objc::Retained<rune_objc::app_kit::NSMenu> {
    bar_ready_impl();
    default_macos::ensure_objc(app)
}

/// `default_macos::promote`, once a launch's waiting menu bar is made.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn promote_default_menu_impl(app: &rune_objc::app_kit::NSApplication) {
    bar_ready_impl();
    default_macos::promote_objc(app);
}

/// The event loop starts a regular app with winit's default menu turned off: the menu bar is
/// made once the first window's first frame is on its way (`bar_ready_impl`).
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn bar_waits_impl() {
    bar_state(bar_wait::BarWait::begin);
}

/// The menu bar a launch left waiting, now: winit's default menu, then the standard items its
/// window starts asked for. A window's own items follow as its guard drains. Called once the
/// first window's first frame is on its way, at the end of a launch that drew none, and by
/// whatever needs the menu bar before that (`ensure_default_menu`). True when this call made it.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn bar_ready_impl() -> bool {
    let Some(owed) = bar_state(bar_wait::BarWait::end) else { return false };
    winit::platform::macos::install_default_menu();
    if let Some(opt_in) = owed.standard {
        standard_macos::install(opt_in);
    } else if rune_objc::foundation::NSThread::is_main_thread() {
        // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
        let app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
        default_macos::relabel_objc(&app);
    }
    true
}

/// Lists `window` in the Window menu now, as AppKit does when a window is ordered in. The
/// launch's first window was ordered in before its menu bar was made (`bar_ready_impl`): AppKit
/// would list it once the app is active, after the launch's later windows, where it was the
/// first of the list.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn list_window_impl(window: &winit::window::Window) {
    if !rune_objc::foundation::NSThread::is_main_thread() {
        return;
    }
    let Some(window) = crate::platform::macos::ns_window(window) else { return };
    // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
    let app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
    // SAFETY: main thread; `window` is live and `isExcludedFromWindowsMenu` returns `BOOL`.
    let excluded: rune_objc::BOOL =
        unsafe { rune_objc::msg_send![&*window, isExcludedFromWindowsMenu] };
    if rune_objc::from_objc_bool(excluded) {
        return;
    }
    let title = window.title();
    // SAFETY: main thread; the window and its title are retained across AppKit's own call for
    // a window's item (it adds the item when the window has none).
    unsafe {
        let (): () = rune_objc::msg_send![
            &app,
            changeWindowsItem: window.as_ptr(),
            title: title.as_objc_ptr(),
            filename: rune_objc::NO
        ];
    }
}

#[doc(hidden)] pub struct MenuGuard {
    core: Weak<HubCore>,
    /// Whether the bar holds this guard's items.
    placed: Placed,
    /// Last `HubCore::app_menu_title_gen` synced into `RuntimeCore` (`Cx::app_menu_title`).
    synced_app_menu_title_gen: u64,
    /// This guard's name in the process-wide menu bar (`BAR` on macOS, `ACTIVE` on iOS); `0`
    /// until the first hooked `drain` or `claim`.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    id: u64,
    /// Type-erased `win32::Native` attached per-window Win32 menu bar so dropping an unused
    /// `MenuGuard` never roots `win32::Native::drop`.
    #[cfg(target_os = "windows")]
    win32: Option<Box<dyn std::any::Any>>,
    /// Lightweight Win32 `WM_ENTERMENULOOP` modal-turn subclass kept on standard OS-decorated
    /// windows while `NATIVE_MENU_HOOK` is unregistered (also retains the `HWND` for lazy upgrade).
    #[cfg(target_os = "windows")]
    win32_modal_turns: Option<win32::ModalTurnsGuard>,
    /// Type-erased `linux::Native` attached per-window `com.canonical.dbusmenu` controller so
    /// dropping an unused `MenuGuard` never roots `linux::Native::drop`.
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    linux: Option<Box<dyn std::any::Any>>,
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
    #[doc(hidden)] pub fn attach_core(core: &Arc<HubCore>, headless: bool) -> Self {
        let mut guard = Self::attach_empty(core, headless);
        hooks::attach_hooked(&mut guard, core);
        guard
    }

    fn attach_empty(core: &Arc<HubCore>, headless: bool) -> Self {
        crate::sync::lock_unpoisoned(&core.state).attach_guard(headless);
        Self {
            core: Arc::downgrade(core),
            placed: Placed::Fresh,
            synced_app_menu_title_gen: 0,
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
        }
    }

    #[doc(hidden)] pub fn attach_hooked_impl(&mut self, core: &HubCore) {
        let mut state = crate::sync::lock_unpoisoned(&core.state);
        if !state.descriptions.is_empty() && let Err(error) = validate(&state.descriptions) {
            state.clear();
            state.errors.push(error);
        }
        drop(state);
        self.drain_impl();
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
    #[doc(hidden)] pub fn attach_window(&mut self, window: &winit::window::Window) {
        self.win32_modal_turns = None;
        let Some(hwnd) = crate::platform::win32::hwnd(window) else {
            return;
        };
        if !hooks::attach_hwnd(self, hwnd) {
            self.win32_modal_turns = win32::ModalTurnsGuard::new(hwnd);
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub fn attach_hwnd(&mut self, hwnd: rune_win32::Win32::Foundation::HWND) {
        hooks::register_native_menu();
        self.win32_modal_turns = None;
        self.attach_hwnd_impl(hwnd);
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn attach_hwnd_impl(&mut self, hwnd: rune_win32::Win32::Foundation::HWND) {
        self.win32 = None;
        match win32::Native::new(hwnd) {
            Ok(native) => {
                self.win32 = Some(Box::new(native));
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
    #[doc(hidden)] pub fn attach_window(
        &mut self,
        window: &winit::window::Window,
        wake: crate::runtime::Waker,
    ) {
        if !hooks::attach_window_linux(self, window, wake) {
            self.needs_window_attach = true;
            return;
        }
        self.needs_window_attach = false;
    }

    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline]
    #[doc(hidden)] pub fn needs_window_attach(&self) -> bool {
        self.needs_window_attach && hooks::is_registered()
    }

    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[doc(hidden)] pub fn attach_window_linux_impl(
        &mut self,
        window: &winit::window::Window,
        wake: crate::runtime::Waker,
    ) {
        self.linux = None;
        self.linux = Some(Box::new(linux::Native::new(window, wake)));
        self.placed = Placed::Fresh;
        self.drain_impl();
    }

    /// Detaches any active per-window native menu bar (for window release/teardown or Windows
    /// custom-titlebar windows).
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[doc(hidden)] pub fn detach_window(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.win32_modal_turns = None;
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.needs_window_attach = false;
        }
        self.placed = Placed::Fresh;
        hooks::detach_window(self);
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[doc(hidden)] pub fn detach_window_impl(&mut self) {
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
    #[doc(hidden)] pub fn detach_destroyed(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.win32_modal_turns = None;
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.needs_window_attach = false;
        }
        self.placed = Placed::Fresh;
        hooks::detach_destroyed(self);
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[doc(hidden)] pub fn detach_destroyed_impl(&mut self) {
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        if let Some(linux) = self
            .linux
            .as_mut()
            .and_then(|native| native.downcast_mut::<linux::Native>())
        {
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
            test, feature = "test-hooks",
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn has_native_menubar(&self) -> bool {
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
            hooks::has_native_menubar(self)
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
    #[doc(hidden)] pub fn has_native_menubar_impl(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.win32
                .as_ref()
                .and_then(|native| native.downcast_ref::<win32::Native>())
                .is_some_and(win32::Native::has_attached_menubar)
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.linux
                .as_ref()
                .and_then(|native| native.downcast_ref::<linux::Native>())
                .is_some_and(linux::Native::has_exported_menubar)
        }
    }

    /// Matches a key press against the active native menu bar's enabled `key_equivalent` items.
    /// Returns `(run, keys_first)` when an item matches.
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline]
    #[doc(hidden)] pub fn match_accelerator(
        &self,
        physical: Option<crate::PhysicalKeyCode>,
        logical: Option<&crate::KeyEvent>,
        mods: crate::Mods,
        alt_graph: bool,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
        hooks::match_accelerator(self, physical, logical, mods, alt_graph)
    }

    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[doc(hidden)] pub fn match_accelerator_impl(
        &self,
        physical: Option<crate::PhysicalKeyCode>,
        logical: Option<&crate::KeyEvent>,
        mods: crate::Mods,
        alt_graph: bool,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
        #[cfg(target_os = "windows")]
        {
            self.win32
                .as_ref()
                .and_then(|native| native.downcast_ref::<win32::Native>())?
                .match_accelerator(physical, logical, mods, alt_graph)
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            let native = self
                .linux
                .as_ref()
                .and_then(|native| native.downcast_ref::<linux::Native>())?;
            if !native.has_exported_menubar() {
                return None;
            }
            native.match_accelerator(physical, logical, mods, alt_graph)
        }
    }

    /// Syncs any changed `App::app_menu_title` / `AppHandle::set_app_menu_title` value into
    /// `runtime_core` (`Cx::app_menu_title`), returning `true` when it marked the view dirty.
    #[doc(hidden)] pub fn sync_app_menu_title(
        &mut self,
        runtime_core: &mut crate::runtime::RuntimeCore,
    ) -> bool {
        let Some(core) = self.core.upgrade() else {
            return false;
        };
        if core.app_menu_title_gen.load(Ordering::Acquire) == self.synced_app_menu_title_gen {
            return false;
        }
        let title = {
            let state = crate::sync::lock_unpoisoned(&core.state);
            self.synced_app_menu_title_gen = core.app_menu_title_gen.load(Ordering::Acquire);
            state.app_menu_title.clone()
        };
        let before = runtime_core.needs_commit();
        runtime_core.set_app_menu_title(title.as_deref());
        !before && runtime_core.needs_commit()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn fire(&self, selector: &str) -> Result<(), MenuError> {
        hooks::register_native_menu();
        let Some(core) = self.core.upgrade() else { return Err(MenuError::NotRunning) };
        enqueue_core(&core, selector, None)
    }

    /// This App's window took focus: its items take the menu bar, so they act in it. An App
    /// without items of its own leaves the bar to the one that has it.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn claim(&mut self) {
        hooks::claim(self);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn claim_impl(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let Some(core) = self.core.upgrade() else { return };
            let state = crate::sync::lock_unpoisoned(&core.state);
            if state.presence.headless() || state.descriptions.is_empty() { return; }
            drop(state);
            let core_addr = Arc::as_ptr(&core).addr();
            let taken = BAR.with(|bar| match &bar.borrow().0 {
                // A sibling window of the same app already owns the bar for this core; menu
                // picks route to the focused window, so the items stay put.
                Bar::Owned { core: owned_core, .. } if *owned_core == core_addr => false,
                Bar::Owned { .. } | Bar::Free => true,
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

    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "tooling",
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        test, feature = "test-hooks",
    ))]
    #[inline]
    #[doc(hidden)] pub fn drain(&mut self) {
        hooks::drain(self);
    }

    #[cfg_attr(target_os = "macos", allow(unsafe_code))]
    #[doc(hidden)] pub fn drain_impl(&mut self) {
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
        if let Some(native) = self
            .linux
            .as_mut()
            .and_then(|native| native.downcast_mut::<linux::Native>())
        {
            native.poll_bus();
        }
        // A launch's menu bar waits for the first frame; this guard's items go in after it.
        #[cfg(target_os = "macos")]
        if bar_state(|wait| wait.waits()) { return; }
        let Some(core) = self.core.upgrade() else { return };
        let state = crate::sync::lock_unpoisoned(&core.state);
        if matches!(self.placed, Placed::Synced(at) if at == state.revision.current()) { return; }
        let (descriptions, revision, headless) = (state.descriptions.clone(), state.revision.current(), state.presence.headless());
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        let app_menu_title = state.app_menu_title.clone();
        drop(state);
        // When `NATIVE_MENU_HOOK` registers lazily after window startup (for example via a
        // runtime `AppHandle::set_menu` under `default-features = false`), replay the skipped
        // macOS standard-menu install, `WinitView` adoption, and post-launch settle before
        // merging custom items. All three calls are idempotent no-ops once already applied.
        #[cfg(target_os = "macos")]
        if !headless {
            standard_macos::install(false);
            standard_macos::adopt();
            standard_macos::settle();
        }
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
                Arc::new(move |id: &str| {
                    if let Some(core) = weak.upgrade()
                        && let Err(error) = enqueue_core(&core, id, Some(revision))
                    {
                        eprintln!("rune: {error}");
                    }
                })
            };
            #[cfg(target_os = "macos")]
            {
                let core_addr = Arc::as_ptr(&core).addr();
                BAR.with(|bar| {
                    let mut bar = bar.borrow_mut();
                    let (next, result) = match std::mem::replace(&mut bar.0, Bar::Free) {
                        // Another window's App has the bar until this one's window takes focus.
                        Bar::Owned { guard, core: owned_core, revision: owned_rev, native }
                            if owned_core != core_addr =>
                        {
                            (Bar::Owned { guard, core: owned_core, revision: owned_rev, native }, Ok(()))
                        }
                        // Dropping the `Native` takes its items out.
                        Bar::Owned { .. } | Bar::Free if descriptions.is_empty() => (Bar::Free, Ok(())),
                        // A sibling window sharing this `HubCore` already synced this revision.
                        Bar::Owned { guard, core: owned_core, revision: owned_rev, native }
                            if owned_rev == revision =>
                        {
                            (Bar::Owned { guard, core: owned_core, revision: owned_rev, native }, Ok(()))
                        }
                        Bar::Owned { mut native, .. } => match native.set(&descriptions, make_sink()) {
                            Ok(()) => (Bar::Owned { guard: id, core: core_addr, revision, native }, Ok(())),
                            Err(error) => (Bar::Free, Err(error)),
                        },
                        Bar::Free => match macos::Native::new() {
                            Ok(mut native) => match native.set(&descriptions, make_sink()) {
                                Ok(()) => (Bar::Owned { guard: id, core: core_addr, revision, native }, Ok(())),
                                Err(error) => (Bar::Free, Err(error)),
                            },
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
                let Some(native) = self
                    .win32
                    .as_mut()
                    .and_then(|native| native.downcast_mut::<win32::Native>())
                else {
                    return Ok(());
                };
                native.set(&descriptions, app_menu_title.as_deref(), make_sink())
            }
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            {
                let Some(native) = self
                    .linux
                    .as_mut()
                    .and_then(|native| native.downcast_mut::<linux::Native>())
                else {
                    return Ok(());
                };
                native.set(&descriptions, app_menu_title.as_deref(), make_sink())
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
        if !headless && rune_objc::foundation::NSThread::is_main_thread() {
            // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
            let app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
            default_macos::relabel_objc(&app);
        }
        self.placed = Placed::Synced(revision);
        if let Err(error) = result {
            eprintln!("rune: {error}");
            crate::sync::lock_unpoisoned(&core.state).errors.push(error);
        }
    }

    #[doc(hidden)] pub fn drop_guard_impl(&mut self) {
        // The bar waits for the next window to take focus (`claim`) once the last guard of this
        // core drops; a sibling window keeps the shared items in place until then.
        #[cfg(target_os = "macos")]
        {
            let last = self.core.upgrade().is_none_or(|core| {
                crate::sync::lock_unpoisoned(&core.state).guards == 0
            });
            if last {
                let core_addr = self.core.as_ptr().addr();
                let id = self.id;
                BAR.try_with(|bar| {
                    let mut bar = bar.borrow_mut();
                    if matches!(
                        &bar.0,
                        Bar::Owned { guard, core, .. }
                            if *core == core_addr || (id != 0 && *guard == id)
                    ) {
                        bar.0 = Bar::Free;
                    }
                }).ok();
            }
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
        // `drop_guard_impl` observes whether this was the last guard via `guards == 0`.
        if let Some(core) = self.core.upgrade() {
            let _last = crate::sync::lock_unpoisoned(&core.state).detach_guard();
        }
        hooks::drop_guard(self);
    }
}
