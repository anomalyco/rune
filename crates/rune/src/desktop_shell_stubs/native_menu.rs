//! Lean compile-time stubs for `crate::native_menu` OS backends when `desktop-shell` is disabled.

#![allow(dead_code)]

pub(crate) mod hooks {
    #[cfg(not(target_arch = "wasm32"))]
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(not(target_arch = "wasm32"))]
    use crate::app::Shared;

    use super::guard::MenuGuard;

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    pub(crate) fn register_native_menu() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn native_menu_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> MenuGuard {
        MenuGuard::attach(shared, headless)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn shutdown() {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn bar_waits() -> bool {
        false
    }

    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn bar_ready() -> bool {
        false
    }

    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn list_window(_window: &winit::window::Window) {}

    // TODO(rune-objc): switch to `rune_objc::app_kit::NSApplication` once `platform::macos` and
    // `native_menu::hooks` migrate off `objc2`.
    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn promote_default_menu(_app: &objc2_app_kit::NSApplication) {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn install_standard_menus(_opt_in: bool) {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn settle_standard_menus() {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn adopt_standard_view() {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn take_unhandled(
        _key: Option<&crate::KeyEvent>,
    ) -> Option<crate::runtime::Unhandled> {
        None
    }
}

pub(crate) mod guard {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Weak};

    use crate::app::Shared;
    use crate::native_menu::hub::{HubCore, Presence, enqueue_core};
    use crate::native_menu::MenuError;

    use super::hooks;

    pub(crate) struct MenuGuard {
        core: Weak<HubCore>,
        synced_app_menu_title_gen: u64,
    }

    impl MenuGuard {
        pub(crate) fn attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> Self {
            crate::sync::lock_unpoisoned(&shared.menus.core.state).presence =
                Presence::Running { headless };
            Self {
                core: Arc::downgrade(&shared.menus.core),
                synced_app_menu_title_gen: 0,
            }
        }

        #[cfg(target_os = "windows")]
        #[inline(always)]
        pub(crate) fn attach_window(&mut self, _window: &winit::window::Window) {}

        #[cfg(all(target_os = "linux", feature = "dbus"))]
        #[inline(always)]
        pub(crate) fn attach_window(
            &mut self,
            _window: &winit::window::Window,
            _wake: crate::runtime::Waker,
        ) {
        }

        #[cfg(all(target_os = "linux", feature = "dbus"))]
        #[inline(always)]
        pub(crate) fn needs_window_attach(&self) -> bool {
            false
        }

        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        #[inline(always)]
        pub(crate) fn detach_window(&mut self) {}

        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        #[inline(always)]
        pub(crate) fn detach_destroyed(&mut self) {}

        #[inline(always)]
        pub(crate) fn has_native_menubar(&self) -> bool {
            false
        }

        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        #[inline(always)]
        pub(crate) fn match_accelerator(
            &self,
            _physical: Option<crate::PhysicalKeyCode>,
            _logical: Option<&crate::KeyEvent>,
            _mods: crate::Mods,
        ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
            None
        }

        pub(crate) fn sync_app_menu_title(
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

        pub(crate) fn fire(&self, selector: &str) -> Result<(), MenuError> {
            hooks::register_native_menu();
            let Some(core) = self.core.upgrade() else {
                return Err(MenuError::NotRunning);
            };
            enqueue_core(&core, selector, None)
        }

        #[cfg(not(target_arch = "wasm32"))]
        #[inline(always)]
        pub(crate) fn claim(&mut self) {}

        #[inline(always)]
        pub(crate) fn drain(&mut self) {}
    }

    impl Drop for MenuGuard {
        fn drop(&mut self) {
            if let Some(core) = self.core.upgrade() {
                let mut state = crate::sync::lock_unpoisoned(&core.state);
                state.presence = Presence::Absent;
                state.clear();
            }
        }
    }
}

#[cfg(any(test, target_os = "ios"))]
pub(crate) mod ios {
    pub(crate) const UI_MENU_OPTIONS_DISPLAY_INLINE: usize = 1 << 0;
    pub(crate) const UI_MENU_ELEMENT_ATTRIBUTES_DISABLED: usize = 1 << 0;
    pub(crate) const UI_MENU_ELEMENT_STATE_OFF: isize = 0;
    pub(crate) const UI_MENU_ELEMENT_STATE_ON: isize = 1;

    #[cfg(target_os = "ios")]
    #[inline(always)]
    pub(crate) fn request_rebuild() {}

    // TODO(rune-objc): switch these five iOS stub signatures to `rune_objc::{AnyObject, ClassBuilder}`
    // once `native_menu::ios::uikit` and `platform::ios` callers migrate off `objc2`.
    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    pub(crate) unsafe fn build_menu_with_builder(_builder: *mut objc2::runtime::AnyObject) {}

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    pub(crate) unsafe fn handle_validate_command(_command: *mut objc2::runtime::AnyObject) -> bool {
        false
    }

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    pub(crate) unsafe fn handle_perform_command(_sender: *mut objc2::runtime::AnyObject) {}

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    pub(crate) unsafe fn can_perform_menu_command(_sender: *mut objc2::runtime::AnyObject) -> bool {
        false
    }

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    pub(crate) unsafe fn register_view_methods(_builder: &mut objc2::runtime::ClassBuilder) {}
}
