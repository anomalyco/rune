//! Native menu builders on [`App`](super::App) and runtime menu controls on
//! [`AppHandle`](super::AppHandle).

// Public menu types are re-exported at EOF so builder line numbers stay stable.

use super::{App, AppHandle, shell_hooks::MenuError};

impl<S: 'static> App<S> {
    /// Add a custom native item at startup. Deferred failures (including Unsupported on
    /// unsupported platforms such as web, Android, or Linux without the `dbus` feature) are
    /// available through AppHandle::take_menu_errors(). On Windows, named menus (`MenuItem::menu`)
    /// attach as a Win32 menu bar on standard OS-decorated windows; custom-titlebar
    /// (`App::titlebar`) and borderless windows keep the Win32 menu bar unattached so Rune's
    /// custom chrome is not clobbered. On Linux (with `dbus`), named menus export over
    /// `com.canonical.dbusmenu` to the desktop's global menu host (for example KDE Plasma) on all
    /// toplevel windows.
    pub fn menu_item(self, item: MenuItem<S>) -> Self {
        items::app_menu_item(&self.shared, item);
        self
    }

    /// Like [`Self::menu_item`], accepting a non-generic [`ErasedMenuItem`] (including nested
    /// submenus) and moving its [`MenuActionHandler`](crate::MenuActionHandler) leaves into the
    /// app's menu table.
    #[inline]
    pub fn menu_item_erased(self, item: ErasedMenuItem) -> Self {
        self.menu_item(item.into_typed())
    }

    /// Opt in to showing app-menu items ([`MenuLocation::App`](crate::MenuLocation::App),
    /// including [`MenuItem::about`]) as a leftmost top-level menu (slot 0, ahead of `File` and
    /// `Edit`) titled `title` on Windows, Linux (`com.canonical.dbusmenu`), and in-window fallback
    /// bars (`rune_kit::native_menu_bar`).
    ///
    /// Defaults to `None`, preserving standard desktop menu bar ordering (`File`, `Edit`, …)
    /// with `MenuLocation::App` omitted on non-macOS/iOS platforms. Passing an empty or
    /// whitespace-only string clears the title back to `None`. On macOS and iOS,
    /// `MenuLocation::App` items continue going into the OS's native application menu with no
    /// duplication.
    pub fn app_menu_title(self, title: impl Into<String>) -> Self {
        super::shell_hooks::menu_app_title(&self.shared.menus, title.into());
        self
    }
}

impl<S: 'static> AppHandle<S> {
    /// Replace all this App's custom items, preserving native defaults on macOS, rebuilding
    /// the attached Win32 menu bar on standard OS-decorated Windows windows, updating the
    /// exported `com.canonical.dbusmenu` global menu on Linux (with the `dbus` feature), and
    /// rebuilding `UIMenuSystem.mainSystem` on iOS / iPadOS. Validates and queues the new
    /// snapshot; enabled/checked changes reach the native menu bar on the next event-loop drain.
    /// Native installation failures are retained by take_menu_errors(). On unsupported platforms
    /// (web, Android, or Linux without `dbus`) this returns Unsupported without changing anything
    /// (except inside a headless run). Named top-level menus also take the app's current labels
    /// (`rune::set_labels`), so an app calls this again after its language changes.
    pub fn set_menu(&self, items: impl IntoIterator<Item = MenuItem<S>>) -> Result<(), MenuError> {
        items::handle_set_menu(&self.shared, items)?;
        self.shared.wake_menu_peers();
        Ok(())
    }

    /// Like [`Self::set_menu`], replacing all custom items from an iterator of non-generic
    /// [`ErasedMenuItem`]s.
    #[inline]
    pub fn set_menu_erased(
        &self,
        items: impl IntoIterator<Item = ErasedMenuItem>,
    ) -> Result<(), MenuError> {
        self.set_menu(items.into_iter().map(ErasedMenuItem::into_typed))
    }

    /// Updates the opt-in leftmost app-menu title for
    /// [`MenuLocation::App`](crate::MenuLocation::App) items on Windows, Linux
    /// (`com.canonical.dbusmenu`), and in-window fallback bars
    /// ([`Cx::app_menu_title`](crate::Cx::app_menu_title) / `rune_kit::native_menu_bar`).
    ///
    /// Passing `None` or an empty/whitespace-only string clears the title back to `None`,
    /// restoring default non-macOS menu bar ordering (`File`, `Edit`, …) with
    /// `MenuLocation::App` omitted. On macOS and iOS this updates
    /// [`Cx::app_menu_title`](crate::Cx::app_menu_title) while leaving native application menus
    /// unchanged with no duplication. Safe to call from any thread.
    pub fn set_app_menu_title(&self, title: Option<String>) {
        if super::shell_hooks::menu_set_app_menu_title(&self.shared.menus, title) {
            self.shared.wake_menu_peers();
        }
    }

    /// Sets (or clears when `None`) the app-wide fallback state for the standard macOS
    /// `Edit > Undo` and `Edit > Redo` menu items when no editable text field is focused and the
    /// key window has no per-window `Tx::set_standard_undo_state` override. Safe to call from any
    /// thread; no-op off macOS.
    pub fn set_standard_undo_state(&self, state: Option<StandardUndoState>) {
        undo::set_app_standard_undo_state(state);
        self.shared.core.wake();
    }

    #[inline]
    pub fn take_menu_errors(&self) -> Vec<MenuError> {
        super::shell_hooks::menu_errors(&self.shared.menus)
    }
}

mod edit_actions;
mod erased;
mod items;
#[cfg(test)]
mod items_tests;

#[doc(hidden)] pub mod undo;

pub use edit_actions::StandardEditAction;
pub use rune_el::{StandardUndoItem, StandardUndoState};
pub use erased::{ErasedMenu, ErasedMenuItem, ErasedMenuItemAction, MenuActionHandler};
pub use items::{MenuItem, MenuItemAction, MenuLocation};
#[doc(hidden)] pub use items::{
    Description, EntryKind, ItemMeta, MenuAction, MenuActions, MenuDispatch, MenuDispatchHooks,
    normalize_access_key, register_dispatch_bootstrap, register_dispatch_hooks,
};
