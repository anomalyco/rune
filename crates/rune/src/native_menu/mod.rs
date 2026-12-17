//! Native application, window, and Dock menus.
//!
//! - **macOS:** one App owns the process-wide menu bar at a time (the one whose window last took
//!   focus), preserving default AppKit/winit items.
//! - **Windows:** each standard OS-decorated window (`!borderless && App::titlebar` unset) gets
//!   its own Win32 menu bar holding the App's named top-level menus (`MenuItem::menu`) with
//!   submenus, separators, checked/enabled states, `WM_COMMAND` dispatch, and keyboard
//!   accelerators. Custom-titlebar (`App::titlebar`) and borderless windows keep the Win32 menu
//!   bar unattached so Rune's custom chrome is not clobbered.
//! - **Linux (with the `dbus` feature):** exports each window's named top-level menus
//!   (`MenuItem::menu`) over `com.canonical.dbusmenu` v3 on the session D-Bus and announces them
//!   to the desktop's global menu host via Wayland `org_kde_kwin_appmenu` or X11
//!   `_KDE_NET_WM_APPMENU_*` properties and `com.canonical.AppMenu.Registrar`. Reports
//!   `Cx::has_native_menubar() == true` only while a non-empty menu bar is served, announced, and
//!   `com.canonical.AppMenu.Registrar` is owned on the session bus so desktops without a global
//!   menu panel automatically keep in-window fallback bars (`rune_kit::native_menu_bar`).
//! - **iOS / iPadOS:** publishes the active App's menu tree and hardware-keyboard shortcuts into
//!   `UIMenuSystem.mainSystem` via `UIMenuBuilder`, `UIMenu`, `UIKeyCommand`, and `UICommand`
//!   (rebuilding on menu changes and validating live enabled/checked state in `validateCommand:`).
//! - **Other native platforms** (and Linux built without the `dbus` feature) return
//!   `MenuError::Unsupported`; headless scripts use the same item lookup and action dispatch on
//!   every platform.
use std::sync::Arc;
#[cfg(test)]
use crate::App;
#[cfg(all(feature = "desktop-shell", test))]
use crate::AppHandle;
#[cfg(not(feature = "desktop-shell"))]
use crate::app::Shared;
#[cfg(any(feature = "devtools", test))]
use crate::Shortcut;
#[cfg(test)]
use crate::Tx;

mod about_panel;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "macos")))]
mod bar_wait;
mod edit_actions;
mod erased;
#[cfg(test)]
mod erased_tests;
#[cfg(feature = "desktop-shell")]
mod guard;
#[cfg(feature = "desktop-shell")]
pub(crate) mod hooks;
mod hub;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "ios")))]
pub(crate) mod ios;
#[cfg(all(feature = "desktop-shell", any(test, all(target_os = "linux", feature = "dbus"))))]
pub(crate) mod linux;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) mod macos;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod default_macos;
#[cfg_attr(not(all(feature = "desktop-shell", target_os = "macos")), allow(dead_code))]
mod key_equivalent;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows", all(target_os = "linux", feature = "dbus"))))]
mod plan;
#[cfg(test)]
mod fallback_tests;
#[cfg(all(feature = "desktop-shell", test))]
mod key_equivalent_tests;
#[cfg(all(feature = "desktop-shell", test))]
mod tests;
#[cfg(feature = "desktop-shell")]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod standard;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod standard_macos;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod repeat_macos;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
pub(crate) mod win32;
#[cfg(not(feature = "desktop-shell"))]
#[path = "../desktop_shell_stubs/native_menu.rs"]
mod stubs;
#[cfg(not(feature = "desktop-shell"))]
pub(crate) use stubs::hooks;
#[cfg(not(feature = "desktop-shell"))]
use stubs::guard;
#[cfg(all(not(feature = "desktop-shell"), any(test, target_os = "ios")))]
pub(crate) use stubs::ios;

pub use about_panel::AboutPanel;
pub use edit_actions::StandardEditAction;
pub use erased::{ErasedMenu, ErasedMenuItem, ErasedMenuItemAction, MenuActionHandler};

const NATIVE_SUPPORTED: bool = cfg!(all(
    feature = "desktop-shell",
    any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        all(target_os = "linux", feature = "dbus"),
    )
));
#[allow(unused_imports)]
use hub::{HubCore, MenusHubExt, Presence, enqueue_core, validate};
#[cfg(test)]
pub(crate) use hub::fire;
pub(crate) use crate::app::shell_hooks::MenuGuard;
pub(crate) use hooks::register_native_menu;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
use guard::{bar_state, ensure_default_menu};
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) use default_macos::set_layout_direction;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) use key_equivalent::set_key_equivalent;
// Shutdown routes through `overlay::runtime_hooks::shell_presenters::native_menu_shutdown`.

pub use crate::app::menu::{MenuItem, MenuItemAction, MenuLocation};
#[allow(unused_imports)]
pub(crate) use crate::app::menu::{
    Description, EntryKind, ItemMeta, MenuAction, normalize_access_key,
};

type Location = MenuLocation;

/// Normalizes an optional app-menu title (`App::app_menu_title` / `AppHandle::set_app_menu_title`),
/// trimming surrounding whitespace and treating empty or whitespace-only strings as `None`.
pub(crate) fn normalize_app_menu_title(title: Option<&str>) -> Option<&str> {
    rune_el::runtime_pods::native_menu::normalize_app_menu_title(title)
}

pub use crate::app::shell_hooks::MenuError;

fn downcast_core(core: &crate::app::shell_hooks::ErasedShellCore) -> &HubCore {
    core.downcast_ref::<HubCore>()
        .expect("MenusHub core must be native_menu::hub::HubCore")
}

pub(crate) fn core_new() -> crate::app::shell_hooks::ErasedShellCore {
    Arc::new(HubCore::default())
}

pub(crate) fn core_set_app_menu_title(
    core: &crate::app::shell_hooks::ErasedShellCore,
    title: Option<String>,
) -> bool {
    downcast_core(core).set_app_menu_title(title)
}

#[inline]
pub(crate) fn core_take_errors(core: &crate::app::shell_hooks::ErasedShellCore) -> Vec<MenuError> {
    register_native_menu();
    downcast_core(core).take_errors()
}

pub(crate) fn core_sync_app_menu_title(
    core: &crate::app::shell_hooks::ErasedShellCore,
    runtime_core: &mut crate::runtime::RuntimeCore,
) -> bool {
    downcast_core(core).sync_app_menu_title(runtime_core)
}

#[cfg(any(feature = "devtools", test))]
pub(crate) fn core_push_playground(
    core: &crate::app::shell_hooks::ErasedShellCore,
    shortcut: Option<Shortcut>,
    fire: crate::app::shell_hooks::StatelessMenuFire,
) {
    let mut meta = ItemMeta::new("Playground".into());
    meta.id = "rune.playground".into();
    meta.location = Location::Named("View".into());
    meta.equivalent = shortcut;
    meta.stateless = true;
    rune_core::render_used::mark_layer_isolation();
    downcast_core(core).push_stateless(Description { meta, kind: EntryKind::Action }, fire);
}

pub(crate) fn attach_erased(
    core: &crate::app::shell_hooks::ErasedShellCore,
    headless: bool,
) -> MenuGuard {
    let core = Arc::clone(core)
        .downcast::<HubCore>()
        .expect("MenusHub core must be native_menu::hub::HubCore");
    #[cfg(feature = "desktop-shell")]
    let inner = guard::MenuGuard::attach_core(&core, headless);
    #[cfg(not(feature = "desktop-shell"))]
    let inner = {
        let core: crate::app::shell_hooks::ErasedShellCore = core;
        let dummy = Arc::new(Shared::<()>::with_menus(
            crate::app::shell_hooks::MenusHub::from_core(core),
        ));
        guard::MenuGuard::attach(&dummy, headless)
    };
    MenuGuard::from_host(Box::new(inner))
}

#[rustfmt::skip]
#[allow(clippy::type_complexity)]
impl crate::app::shell_hooks::NativeMenuGuardHost for guard::MenuGuard {
    #[cfg(target_os = "windows")]
    #[inline] fn attach_window(&mut self, window: &winit::window::Window) { Self::attach_window(self, window); }
    #[cfg(all(test, target_os = "windows", feature = "desktop-shell"))]
    #[inline] fn attach_hwnd(&mut self, hwnd: rune_win32::Win32::Foundation::HWND) { Self::attach_hwnd(self, hwnd); }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline] fn attach_window(&mut self, window: &winit::window::Window, wake: crate::runtime::Waker) { Self::attach_window(self, window, wake); }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    #[inline] fn needs_window_attach(&self) -> bool { Self::needs_window_attach(self) }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] fn detach_window(&mut self) { Self::detach_window(self); }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] fn detach_destroyed(&mut self) { Self::detach_destroyed(self); }
    #[inline] fn has_native_menubar(&self) -> bool { Self::has_native_menubar(self) }
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    #[inline] fn match_accelerator(&self, physical: Option<rune_el::shortcuts::PhysicalKeyCode>, logical: Option<&crate::KeyEvent>, mods: crate::Mods) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> { Self::match_accelerator(self, physical, logical, mods) }
    #[inline] fn sync_app_menu_title(&mut self, runtime_core: &mut crate::runtime::RuntimeCore) -> bool { Self::sync_app_menu_title(self, runtime_core) }
    #[inline] fn fire(&self, selector: &str) -> Result<(), MenuError> { Self::fire(self, selector) }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] fn claim(&mut self) { Self::claim(self); }
    #[cfg(any(not(target_arch = "wasm32"), feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[inline] fn drain(&mut self) { Self::drain(self); }
}

fn core_push(
    core: &crate::app::shell_hooks::ErasedShellCore,
    description: Description,
    make_dispatch: &mut dyn FnMut() -> crate::app::menu::MenuDispatch,
    update_actions: &mut dyn FnMut(u64),
) {
    downcast_core(core).push_core(description, make_dispatch, update_actions);
}

fn core_set(
    core: &crate::app::shell_hooks::ErasedShellCore,
    descriptions: Vec<Description>,
    make_dispatch: &mut dyn FnMut() -> crate::app::menu::MenuDispatch,
    replace_actions: &mut dyn FnMut(u64),
) -> Result<(), MenuError> {
    downcast_core(core).set_core(descriptions, make_dispatch, replace_actions)
}

fn core_resolve(
    core: &crate::app::shell_hooks::ErasedShellCore,
    revision: crate::machine::Attempt,
    id: &str,
    on_found: &mut dyn FnMut(u64, usize),
) {
    downcast_core(core).resolve_core(revision, id, on_found);
}

/// Registers the non-generic native-menu dispatch callbacks with `crate::app::menu`.
pub(crate) fn ensure_dispatch_hooks() {
    crate::app::menu::register_dispatch_hooks(crate::app::menu::MenuDispatchHooks {
        new_core: core_new,
        push: core_push,
        set: core_set,
        resolve: core_resolve,
    });
}

/// The jump list as the Dock menu (`set_jump_list` on macOS).
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) fn set_jump_menu(list: &crate::jump_list::JumpList) {
    register_native_menu();
    macos::set_jump_menu(list);
}

#[cfg(test)]
pub(crate) use hooks::native_menu_hook_registered;
