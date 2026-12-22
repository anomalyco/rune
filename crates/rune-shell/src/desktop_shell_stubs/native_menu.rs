//! Lean compile-time stubs for `crate::native_menu` OS backends when `desktop-shell` is disabled.

#![allow(dead_code)]

#[doc(hidden)] pub mod hooks {
    #[cfg(not(target_arch = "wasm32"))]
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(not(target_arch = "wasm32"))]
    use crate::app::Shared;

    use super::guard::MenuGuard;

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    #[doc(hidden)] pub fn register_native_menu() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn native_menu_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> MenuGuard {
        MenuGuard::attach(shared, headless)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn shutdown() {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn bar_waits() -> bool {
        false
    }

    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn bar_ready() -> bool {
        false
    }

    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn list_window(_window: &winit::window::Window) {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn promote_default_menu(_app: &rune_objc::app_kit::NSApplication) {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn install_standard_menus(_opt_in: bool) {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn settle_standard_menus() {}

    #[cfg(target_os = "macos")]
    #[inline(always)]
    #[doc(hidden)] pub fn adopt_standard_view() {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn take_unhandled(
        _key: Option<&crate::KeyEvent>,
    ) -> Option<crate::runtime::Unhandled> {
        None
    }
}

#[doc(hidden)] pub mod guard {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Weak};

    use crate::app::Shared;
    use crate::native_menu::hub::{HubCore, MenusHubExt, Presence, enqueue_core};
    use crate::native_menu::MenuError;

    use super::hooks;

    #[doc(hidden)] pub struct MenuGuard {
        core: Weak<HubCore>,
        synced_app_menu_title_gen: u64,
    }

    impl MenuGuard {
        #[doc(hidden)] pub fn attach<S: 'static>(shared: &Arc<Shared<S>>, headless: bool) -> Self {
            crate::sync::lock_unpoisoned(&shared.menus.hub().core.state).presence =
                Presence::Running { headless };
            Self {
                core: Arc::downgrade(&shared.menus.hub().core),
                synced_app_menu_title_gen: 0,
            }
        }

        #[cfg(target_os = "windows")]
        #[inline(always)]
        #[doc(hidden)] pub fn attach_window(&mut self, _window: &winit::window::Window) {}

        #[cfg(all(target_os = "linux", feature = "dbus"))]
        #[inline(always)]
        #[doc(hidden)] pub fn attach_window(
            &mut self,
            _window: &winit::window::Window,
            _wake: crate::runtime::Waker,
        ) {
        }

        #[cfg(all(target_os = "linux", feature = "dbus"))]
        #[inline(always)]
        #[doc(hidden)] pub fn needs_window_attach(&self) -> bool {
            false
        }

        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        #[inline(always)]
        #[doc(hidden)] pub fn detach_window(&mut self) {}

        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        #[inline(always)]
        #[doc(hidden)] pub fn detach_destroyed(&mut self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn has_native_menubar(&self) -> bool {
            false
        }

        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        #[inline(always)]
        #[doc(hidden)] pub fn match_accelerator(
            &self,
            _physical: Option<crate::PhysicalKeyCode>,
            _logical: Option<&crate::KeyEvent>,
            _mods: crate::Mods,
            _alt_graph: bool,
        ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
            None
        }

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

        #[doc(hidden)] pub fn fire(&self, selector: &str) -> Result<(), MenuError> {
            hooks::register_native_menu();
            let Some(core) = self.core.upgrade() else {
                return Err(MenuError::NotRunning);
            };
            enqueue_core(&core, selector, None)
        }

        #[cfg(not(target_arch = "wasm32"))]
        #[inline(always)]
        #[doc(hidden)] pub fn claim(&mut self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn drain(&mut self) {}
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

#[cfg(any(test, feature = "test-hooks", target_os = "ios"))]
#[doc(hidden)] pub mod ios {
    #[doc(hidden)] pub const UI_MENU_OPTIONS_DISPLAY_INLINE: usize = 1 << 0;
    #[doc(hidden)] pub const UI_MENU_ELEMENT_ATTRIBUTES_DISABLED: usize = 1 << 0;
    #[doc(hidden)] pub const UI_MENU_ELEMENT_STATE_OFF: isize = 0;
    #[doc(hidden)] pub const UI_MENU_ELEMENT_STATE_ON: isize = 1;

    #[cfg(target_os = "ios")]
    #[inline(always)]
    #[doc(hidden)] pub fn request_rebuild() {}

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    #[doc(hidden)] pub unsafe fn build_menu_with_builder(_builder: *mut rune_objc::AnyObject) {}

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    #[doc(hidden)] pub unsafe fn handle_validate_command(_command: *mut rune_objc::AnyObject) -> bool {
        false
    }

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    #[doc(hidden)] pub unsafe fn handle_perform_command(_sender: *mut rune_objc::AnyObject) {}

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    #[doc(hidden)] pub unsafe fn can_perform_menu_command(_sender: *mut rune_objc::AnyObject) -> bool {
        false
    }

    #[cfg(target_os = "ios")]
    #[allow(unsafe_code)]
    #[inline(always)]
    #[doc(hidden)] pub unsafe fn register_view_methods(_builder: &mut rune_objc::ClassBuilder) {}
}
