//! Lazy `OnceLock` dispatch table (`NATIVE_MENU_HOOK`) for native menu backends and macOS
//! menu-bar lifecycle entrypoints.
//!
//! Apps that never configure custom menus (`MenuItem`, `App::menu_item`, `AppHandle::set_menu`,
//! `AppHandle::take_menu_errors`), macOS standard menus (`App::standard_menus`), `AboutPanel`,
//! macOS Dock promotion (`AppHandle::set_dock_icon`), or macOS jump menus (`set_jump_list`)
//! never register `NATIVE_MENU_HOOK`. Under Thin LTO, `NATIVE_MENU_HOOK.get()` folds to `None`
//! across every `window/*` lifecycle caller and `MenuGuard::{attach, drain, claim, drop}`,
//! dead-stripping `native_menu::{macos, default_macos, standard_macos, repeat_macos, win32, linux}`
//! from menu-free binaries while keeping `winit`'s built-in macOS default menu (`⌘Q`, `⌘H`,
//! About, Services) intact.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use crate::app::Shared;

use super::guard::MenuGuard;
use super::hub::HubCore;
#[cfg(all(target_os = "linux", feature = "dbus"))]
use super::linux;
#[cfg(target_os = "macos")]
use super::standard_macos;

#[allow(clippy::type_complexity)]
struct NativeMenuVtable {
    attach_hooked: fn(&mut MenuGuard, &HubCore),
    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "tooling",
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        test,
    ))]
    drain: fn(&mut MenuGuard),
    #[cfg(not(target_arch = "wasm32"))]
    claim: fn(&mut MenuGuard),
    #[cfg(target_os = "windows")]
    attach_hwnd: fn(&mut MenuGuard, rune_win32::Win32::Foundation::HWND),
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
    #[cfg(target_os = "macos")]
    bar_waits: fn(),
    #[cfg(target_os = "macos")]
    bar_ready: fn() -> bool,
    #[cfg(target_os = "macos")]
    list_window: fn(&winit::window::Window),
    #[cfg(target_os = "macos")]
    promote_default_menu: fn(&rune_objc::app_kit::NSApplication),
    #[cfg(target_os = "macos")]
    install_standard_menus: fn(bool),
    #[cfg(target_os = "macos")]
    settle_standard_menus: fn(),
    #[cfg(target_os = "macos")]
    adopt_standard_view: fn(),
    #[cfg(target_os = "macos")]
    take_unhandled: fn(&crate::KeyEvent) -> Option<crate::runtime::Unhandled>,
}

static NATIVE_MENU_HOOK: crate::runtime::hooks::HookSlot<NativeMenuVtable> =
    crate::runtime::hooks::HookSlot::new();

/// Registers the native-menu host vtable on first `MenuItem`, `App::menu_item`,
/// `App::standard_menus`, `AppHandle::set_menu`, `AppHandle::take_menu_errors`,
/// `AppHandle::set_dock_icon(true)` (macOS), `AboutPanel::new`, or `set_jump_list` use.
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
    crate::ensure_el_hooks();
    NATIVE_MENU_HOOK.register(NativeMenuVtable {
        attach_hooked: MenuGuard::attach_hooked_impl,
        #[cfg(any(
            not(target_arch = "wasm32"),
            feature = "tooling",
            feature = "devtools",
            all(debug_assertions, feature = "json"),
            test,
        ))]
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
        #[cfg(target_os = "macos")]
        bar_waits: super::guard::bar_waits_impl,
        #[cfg(target_os = "macos")]
        bar_ready: super::guard::bar_ready_impl,
        #[cfg(target_os = "macos")]
        list_window: super::guard::list_window_impl,
        #[cfg(target_os = "macos")]
        promote_default_menu: super::guard::promote_default_menu_impl,
        #[cfg(target_os = "macos")]
        install_standard_menus: standard_macos::install,
        #[cfg(target_os = "macos")]
        settle_standard_menus: standard_macos::settle,
        #[cfg(target_os = "macos")]
        adopt_standard_view: standard_macos::adopt,
        #[cfg(target_os = "macos")]
        take_unhandled: standard_macos::take_unhandled,
    });
    #[cfg(any(target_os = "macos", all(target_os = "linux", feature = "dbus")))]
    crate::overlay::runtime_hooks::shell_presenters::register_native_menu_host(
        crate::overlay::runtime_hooks::shell_presenters::NativeMenuHostHooks {
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            shutdown,
            #[cfg(target_os = "macos")]
            bar_waits,
            #[cfg(target_os = "macos")]
            bar_ready,
            #[cfg(target_os = "macos")]
            settle_standard_menus,
            #[cfg(target_os = "macos")]
            adopt_standard_view,
            #[cfg(target_os = "macos")]
            take_unhandled,
        },
    );
}

#[cfg(test)]
pub(crate) fn native_menu_hook_registered() -> bool {
    NATIVE_MENU_HOOK.get().is_some()
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline]
pub(super) fn is_registered() -> bool {
    NATIVE_MENU_HOOK.get().is_some()
}

/// Attaches a [`MenuGuard`] to `shared`, dispatching startup validation and initial native sync
/// through `NATIVE_MENU_HOOK` only when menus are registered in this process.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> MenuGuard {
    MenuGuard::attach(shared, headless)
}

#[inline]
pub(super) fn attach_hooked(guard: &mut MenuGuard, core: &HubCore) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.attach_hooked)(guard, core);
    }
}

#[cfg(any(
    not(target_arch = "wasm32"),
    feature = "tooling",
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    test,
))]
#[inline]
pub(super) fn drain(guard: &mut MenuGuard) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.drain)(guard);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn claim(guard: &mut MenuGuard) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.claim)(guard);
    }
}

#[cfg(target_os = "windows")]
#[inline]
pub(super) fn attach_hwnd(
    guard: &mut MenuGuard,
    hwnd: rune_win32::Win32::Foundation::HWND,
) -> bool {
    let Some(h) = NATIVE_MENU_HOOK.get() else {
        return false;
    };
    (h.attach_hwnd)(guard, hwnd);
    true
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline]
pub(super) fn attach_window_linux(
    guard: &mut MenuGuard,
    window: &winit::window::Window,
    wake: crate::runtime::Waker,
) -> bool {
    let Some(h) = NATIVE_MENU_HOOK.get() else {
        return false;
    };
    (h.attach_window_linux)(guard, window, wake);
    true
}

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
#[inline]
pub(super) fn detach_window(guard: &mut MenuGuard) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.detach_window)(guard);
    }
}

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
#[inline]
pub(super) fn detach_destroyed(guard: &mut MenuGuard) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.detach_destroyed)(guard);
    }
}

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
#[inline]
pub(super) fn has_native_menubar(guard: &MenuGuard) -> bool {
    NATIVE_MENU_HOOK
        .get()
        .is_some_and(|h| (h.has_native_menubar)(guard))
}

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
#[inline]
pub(super) fn match_accelerator(
    guard: &MenuGuard,
    physical: Option<crate::PhysicalKeyCode>,
    logical: Option<&crate::KeyEvent>,
    mods: crate::Mods,
) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
    NATIVE_MENU_HOOK
        .get()
        .and_then(|h| (h.match_accelerator)(guard, physical, logical, mods))
}

#[inline]
pub(super) fn drop_guard(guard: &mut MenuGuard) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.drop_guard)(guard);
    }
}

/// Tears down any process-wide native menu worker before exit (Linux `com.canonical.dbusmenu`
/// session bus connection).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn shutdown() {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.shutdown)();
    }
}

/// Begins deferring macOS menu-bar creation until the first window's first frame when
/// `NATIVE_MENU_HOOK` is registered, returning `true` so the event loop suppresses winit's eager
/// default menu. Returns `false` when unregistered so menu-free apps keep winit's built-in default
/// menu (`⌘Q`, `⌘H`, About, Services) without linking `native_menu::macos`.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn bar_waits() -> bool {
    let Some(h) = NATIVE_MENU_HOOK.get() else {
        return false;
    };
    (h.bar_waits)();
    true
}

/// Installs the deferred macOS menu bar once the first frame is ready (or at the end of a
/// windowless launch). No-op when `NATIVE_MENU_HOOK` is unregistered.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn bar_ready() -> bool {
    NATIVE_MENU_HOOK.get().is_some_and(|h| (h.bar_ready)())
}

/// Lists `window` in the macOS Window menu after deferred menu-bar creation. No-op when
/// `NATIVE_MENU_HOOK` is unregistered.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn list_window(window: &winit::window::Window) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.list_window)(window);
    }
}

/// Promotes an accessory app's menu bar to winit's default app menu when its Dock icon becomes
/// visible. No-op when `NATIVE_MENU_HOOK` is unregistered.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn promote_default_menu(app: &rune_objc::app_kit::NSApplication) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.promote_default_menu)(app);
    }
}

/// Installs macOS standard Edit/Window menu items on window startup. No-op when
/// `NATIVE_MENU_HOOK` is unregistered.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn install_standard_menus(opt_in: bool) {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.install_standard_menus)(opt_in);
    }
}

/// Reconciles macOS standard Edit menu items once AppKit finishes launching. No-op when
/// `NATIVE_MENU_HOOK` is unregistered.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn settle_standard_menus() {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.settle_standard_menus)();
    }
}

/// Hooks `WinitView` standard menu action selectors after window/panel creation. No-op when
/// `NATIVE_MENU_HOOK` is unregistered.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn adopt_standard_view() {
    if let Some(h) = NATIVE_MENU_HOOK.get() {
        (h.adopt_standard_view)();
    }
}

/// Returns the pending fallback action for a key press handed from a macOS menu item (`⌘W`, `⌘M`,
/// or `MenuItem::keys_first`). Always `None` when `NATIVE_MENU_HOOK` is unregistered or off macOS.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn take_unhandled(key: Option<&crate::KeyEvent>) -> Option<crate::runtime::Unhandled> {
    #[cfg(target_os = "macos")]
    {
        let h = NATIVE_MENU_HOOK.get()?;
        key.and_then(h.take_unhandled)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = key;
        None
    }
}
