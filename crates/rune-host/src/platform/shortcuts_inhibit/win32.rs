//! Windows per-window system shortcut inhibition via a focused-only `WH_KEYBOARD_LL` hook.
//!
//! Installed strictly while the target Rune `HWND` is foreground/focused and opted in; removed
//! immediately on blur, hide, minimize, close, disable, or drop. Intercepts OS shell chords
//! (`VK_LWIN`/`VK_RWIN`, `Alt+Tab`, `Alt+Esc`), forwards them into the focused window's key
//! stream, and returns non-zero to suppress OS shell handling.

#![cfg_attr(target_os = "windows", allow(unsafe_code))]

use rune_el::shortcuts::PhysicalKeyCode;

use crate::{Key, Modifier};

/// Win32 virtual key constants used by the pure chord classifier.
#[doc(hidden)] pub const VK_TAB_CODE: u32 = 0x09;
#[doc(hidden)] pub const VK_ESCAPE_CODE: u32 = 0x1B;
#[doc(hidden)] pub const VK_LWIN_CODE: u32 = 0x5B;
#[doc(hidden)] pub const VK_RWIN_CODE: u32 = 0x5C;

/// Decoded system chord intercepted by `WH_KEYBOARD_LL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32Intercepted {
    #[doc(hidden)] pub physical: PhysicalKeyCode,
    #[doc(hidden)] pub logical: Option<KeyKind>,
    #[doc(hidden)] pub logical_modifier: Option<Modifier>,
}

/// Copyable logical key tag converted to [`Key`] at dispatch time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeyKind {
    Tab,
    Escape,
}

impl KeyKind {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub fn into_key(self) -> Key {
        match self {
            Self::Tab => Key::Tab,
            Self::Escape => Key::Escape,
        }
    }
}

/// Classifies whether a low-level Win32 virtual key should be intercepted by the focused window.
///
/// Intercepts `VK_LWIN` / `VK_RWIN` (preventing Start Menu and `Win+*` shell chords from stealing
/// focus), `Alt+Tab` (Task Switcher), and `Alt+Esc` (Z-order window cycle). Ordinary typing and
/// non-system keys pass through untouched.
#[doc(hidden)] pub const fn classify_win32_key(vk: u32, alt_down: bool) -> Option<Win32Intercepted> {
    match vk {
        VK_LWIN_CODE => Some(Win32Intercepted {
            physical: PhysicalKeyCode::SuperLeft,
            logical: None,
            logical_modifier: Some(Modifier::SuperLeft),
        }),
        VK_RWIN_CODE => Some(Win32Intercepted {
            physical: PhysicalKeyCode::SuperRight,
            logical: None,
            logical_modifier: Some(Modifier::SuperRight),
        }),
        VK_TAB_CODE if alt_down => Some(Win32Intercepted {
            physical: PhysicalKeyCode::Tab,
            logical: Some(KeyKind::Tab),
            logical_modifier: None,
        }),
        VK_ESCAPE_CODE if alt_down => Some(Win32Intercepted {
            physical: PhysicalKeyCode::Escape,
            logical: Some(KeyKind::Escape),
            logical_modifier: None,
        }),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
mod native {
    use std::cell::RefCell;
    use std::ptr;
    use std::sync::Arc;

    use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
    use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
    };
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetForegroundWindow, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
        SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
        WM_SYSKEYDOWN, WM_SYSKEYUP,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{
        VK_LWIN_CODE, VK_RWIN_CODE, Win32Intercepted, classify_win32_key,
    };
    use crate::Mods;
    use crate::platform::shortcuts_inhibit::{
        AcquireError, InterceptedKey, ShortcutsInhibitStatus,
    };

    const LLKHF_INJECTED_MASK: u32 = 0x10;
    const LLKHF_ALTDOWN_MASK: u32 = 0x20;

    #[doc(hidden)] pub struct HookContext {
        hwnd: HWND,
        wake: Arc<dyn Fn() + Send + Sync>,
        queue: RefCell<Vec<InterceptedKey>>,
        /// Intercepted VKs currently held down so matching key-up events are also suppressed
        /// and forwarded rather than leaking to the OS shell.
        held_vks: RefCell<Vec<(u32, Win32Intercepted)>>,
        lwin_down: std::cell::Cell<bool>,
        rwin_down: std::cell::Cell<bool>,
    }

    impl HookContext {
        fn current_mods(&self, alt_flag: bool) -> Mods {
            // SAFETY: `GetAsyncKeyState` is safe to query on the UI thread inside `WH_KEYBOARD_LL`.
            let (shift, ctrl, alt_async) = unsafe {
                (
                    GetAsyncKeyState(VK_SHIFT as i32) < 0,
                    GetAsyncKeyState(VK_CONTROL as i32) < 0,
                    GetAsyncKeyState(VK_MENU as i32) < 0,
                )
            };
            let logo = self.lwin_down.get() || self.rwin_down.get();
            Mods {
                shift,
                cmd: ctrl,
                alt: alt_flag || alt_async,
                ctrl,
                logo,
            }
        }

        fn handle_key(&self, vk: u32, flags: u32, down: bool, up: bool) -> bool {
            // SAFETY: `GetForegroundWindow` is safe on any thread and verifies our target HWND
            // is still the active foreground window before intercepting anything.
            if unsafe { GetForegroundWindow() } != self.hwnd {
                self.held_vks.borrow_mut().clear();
                self.lwin_down.set(false);
                self.rwin_down.set(false);
                return false;
            }
            if (flags & LLKHF_INJECTED_MASK) != 0 {
                return false;
            }
            // SAFETY: `GetAsyncKeyState` is safe to query on the UI thread inside `WH_KEYBOARD_LL`.
            let alt_async = unsafe { GetAsyncKeyState(VK_MENU as i32) < 0 };
            let alt_down = (flags & LLKHF_ALTDOWN_MASK) != 0 || alt_async;

            if down {
                let Some(decoded) = classify_win32_key(vk, alt_down) else {
                    return false;
                };
                if vk == VK_LWIN_CODE {
                    self.lwin_down.set(true);
                } else if vk == VK_RWIN_CODE {
                    self.rwin_down.set(true);
                }
                let mut held = self.held_vks.borrow_mut();
                let repeat = held.iter().any(|&(held_vk, _)| held_vk == vk);
                if !repeat {
                    held.push((vk, decoded));
                }
                drop(held);
                let mods = self.current_mods(alt_down);
                self.queue.borrow_mut().push(InterceptedKey {
                    physical: decoded.physical,
                    mods,
                    pressed: true,
                    repeat,
                    logical: decoded.logical.map(super::KeyKind::into_key),
                    logical_modifier: decoded.logical_modifier,
                });
                (self.wake)();
                return true;
            }

            if up {
                let mut held = self.held_vks.borrow_mut();
                let Some(pos) = held.iter().position(|&(held_vk, _)| held_vk == vk) else {
                    return false;
                };
                let (_, decoded) = held.swap_remove(pos);
                drop(held);
                if vk == VK_LWIN_CODE {
                    self.lwin_down.set(false);
                } else if vk == VK_RWIN_CODE {
                    self.rwin_down.set(false);
                }
                let mods = self.current_mods(alt_down);
                self.queue.borrow_mut().push(InterceptedKey {
                    physical: decoded.physical,
                    mods,
                    pressed: false,
                    repeat: false,
                    logical: decoded.logical.map(super::KeyKind::into_key),
                    logical_modifier: decoded.logical_modifier,
                });
                (self.wake)();
                return true;
            }

            false
        }
    }

    thread_local! {
        /// Active focused-window `WH_KEYBOARD_LL` contexts on this event-loop thread.
        static ACTIVE_HOOKS: RefCell<Vec<*const HookContext>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "system" fn ll_keyboard_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: Win32 passes a live `KBDLLHOOKSTRUCT` when `code == HC_ACTION`. Every pointer
        // in `ACTIVE_HOOKS` belongs to a live boxed `HookContext` on this thread and is removed
        // before unhooking/dropping.
        unsafe {
            if code == HC_ACTION as i32 && l != 0 {
                let kb = &*(l as *const KBDLLHOOKSTRUCT);
                let msg = w as u32;
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
                if down || up {
                    let contexts: Vec<*const HookContext> =
                        ACTIVE_HOOKS.with(|list| list.borrow().clone());
                    for ptr in contexts {
                        let intercepted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || (&*ptr).handle_key(kb.vkCode, kb.flags, down, up),
                        ))
                        .unwrap_or(false);
                        if intercepted {
                            return 1;
                        }
                    }
                }
            }
            CallNextHookEx(ptr::null_mut(), code, w, l)
        }
    }

    /// RAII `WH_KEYBOARD_LL` guard active strictly while its target Rune `HWND` is focused.
    #[doc(hidden)] pub struct Win32Guard {
        hook: HHOOK,
        context: Box<HookContext>,
    }

    impl Win32Guard {
        #[doc(hidden)] pub fn acquire(
            window: &winit::window::Window,
            wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Result<(Self, ShortcutsInhibitStatus), AcquireError> {
            let RawWindowHandle::Win32(handle) = window
                .window_handle()
                .map_err(|_| AcquireError::Unsupported)?
                .as_raw()
            else {
                return Err(AcquireError::Unsupported);
            };
            let hwnd = handle.hwnd.get() as HWND;
            if hwnd.is_null() {
                return Err(AcquireError::Unsupported);
            }
            let context = Box::new(HookContext {
                hwnd,
                wake,
                queue: RefCell::new(Vec::new()),
                held_vks: RefCell::new(Vec::new()),
                lwin_down: std::cell::Cell::new(false),
                rwin_down: std::cell::Cell::new(false),
            });
            let ctx_ptr: *const HookContext = &*context;
            // SAFETY: `ll_keyboard_proc` is a valid hook proc in this module; `ctx_ptr` stays
            // live until removed from `ACTIVE_HOOKS` and unhooked in `Drop`.
            let hook = unsafe {
                let instance = GetModuleHandleW(ptr::null());
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), instance, 0)
            };
            if hook.is_null() {
                return Err(AcquireError::Unsupported);
            }
            ACTIVE_HOOKS.with(|list| list.borrow_mut().push(ctx_ptr));
            Ok((Self { hook, context }, ShortcutsInhibitStatus::Active))
        }

        #[doc(hidden)] pub fn drain_keys(&mut self) -> Vec<InterceptedKey> {
            self.context.queue.borrow_mut().drain(..).collect()
        }
    }

    impl Drop for Win32Guard {
        fn drop(&mut self) {
            let ctx_ptr: *const HookContext = &*self.context;
            ACTIVE_HOOKS.with(|list| list.borrow_mut().retain(|&p| p != ctx_ptr));
            if !self.hook.is_null() {
                // SAFETY: `self.hook` was installed on this thread by `SetWindowsHookExW`.
                unsafe {
                    UnhookWindowsHookEx(self.hook);
                }
                self.hook = ptr::null_mut();
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use native::Win32Guard;