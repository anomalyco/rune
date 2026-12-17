//! macOS per-window system shortcut inhibition via a focused-only session `CGEventTap`.
//!
//! Checks `AXIsProcessTrusted()` **without prompting** first: when Accessibility trust is not
//! granted, reports [`ShortcutsInhibitStatus::PermissionRequired`] and creates no event tap.
//! When trusted and focused, installs a `kCGSessionEventTap` that forwards intercepted system
//! chords into the focused window's key stream and disables immediately on blur, resign-key,
//! hide, minimize, close, or drop.

#![cfg_attr(target_os = "macos", allow(unsafe_code))]

use rune_el::shortcuts::PhysicalKeyCode;

use crate::{Key, Mods};

/// CoreGraphics `CGEventFlags` bitmasks.
#[doc(hidden)] pub const CG_FLAG_SHIFT: u64 = 0x0002_0000;
#[doc(hidden)] pub const CG_FLAG_CONTROL: u64 = 0x0004_0000;
#[doc(hidden)] pub const CG_FLAG_ALTERNATE: u64 = 0x0008_0000;
#[doc(hidden)] pub const CG_FLAG_COMMAND: u64 = 0x0010_0000;

/// macOS virtual keycodes for system-reserved shortcuts.
#[doc(hidden)] pub const KC_H: u16 = 0x04;
#[doc(hidden)] pub const KC_Q: u16 = 0x0C;
#[doc(hidden)] pub const KC_3: u16 = 0x14;
#[doc(hidden)] pub const KC_4: u16 = 0x15;
#[doc(hidden)] pub const KC_5: u16 = 0x17;
#[doc(hidden)] pub const KC_M: u16 = 0x2E;
#[doc(hidden)] pub const KC_TAB: u16 = 0x30;
#[doc(hidden)] pub const KC_SPACE: u16 = 0x31;
#[doc(hidden)] pub const KC_GRAVE: u16 = 0x32;
#[doc(hidden)] pub const KC_LEFT: u16 = 0x7B;
#[doc(hidden)] pub const KC_RIGHT: u16 = 0x7C;
#[doc(hidden)] pub const KC_DOWN: u16 = 0x7D;
#[doc(hidden)] pub const KC_UP: u16 = 0x7E;

/// Copyable logical key representation produced by the macOS shortcut classifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MacKeyKind {
    Tab,
    Space,
    Command(char),
    Left,
    Right,
    Up,
    Down,
}

impl MacKeyKind {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub fn into_key(self) -> Key {
        match self {
            Self::Tab => Key::Tab,
            Self::Space => Key::Text(" ".to_owned()),
            Self::Command(c) => Key::Command(c),
            Self::Left => Key::Left,
            Self::Right => Key::Right,
            Self::Up => Key::Up,
            Self::Down => Key::Down,
        }
    }
}

/// Decoded macOS system shortcut intercepted by the session `CGEventTap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct MacIntercepted {
    #[doc(hidden)] pub physical: PhysicalKeyCode,
    #[doc(hidden)] pub logical: MacKeyKind,
}

/// Converts CoreGraphics `CGEventFlags` into Rune [`Mods`].
#[doc(hidden)] pub const fn cg_flags_to_mods(flags: u64) -> Mods {
    let cmd = (flags & CG_FLAG_COMMAND) != 0;
    Mods {
        shift: (flags & CG_FLAG_SHIFT) != 0,
        cmd,
        alt: (flags & CG_FLAG_ALTERNATE) != 0,
        ctrl: (flags & CG_FLAG_CONTROL) != 0,
        logo: cmd,
    }
}

/// Classifies whether a macOS keycode + modifier mask is a system shortcut that should be
/// intercepted while the focused window opts in to `inhibit_shortcuts`.
///
/// Ordinary typing and non-system keys pass through untouched so AppKit/IME stays intact.
#[doc(hidden)] pub const fn classify_macos_shortcut(keycode: u16, flags: u64) -> Option<MacIntercepted> {
    let cmd = (flags & CG_FLAG_COMMAND) != 0;
    let ctrl = (flags & CG_FLAG_CONTROL) != 0;
    let shift = (flags & CG_FLAG_SHIFT) != 0;

    if cmd && !ctrl {
        return match keycode {
            KC_TAB => Some(MacIntercepted {
                physical: PhysicalKeyCode::Tab,
                logical: MacKeyKind::Tab,
            }),
            KC_SPACE => Some(MacIntercepted {
                physical: PhysicalKeyCode::Space,
                logical: MacKeyKind::Space,
            }),
            KC_H => Some(MacIntercepted {
                physical: PhysicalKeyCode::KeyH,
                logical: MacKeyKind::Command('h'),
            }),
            KC_Q => Some(MacIntercepted {
                physical: PhysicalKeyCode::KeyQ,
                logical: MacKeyKind::Command('q'),
            }),
            KC_M => Some(MacIntercepted {
                physical: PhysicalKeyCode::KeyM,
                logical: MacKeyKind::Command('m'),
            }),
            KC_GRAVE => Some(MacIntercepted {
                physical: PhysicalKeyCode::Backquote,
                logical: MacKeyKind::Command('`'),
            }),
            KC_3 if shift => Some(MacIntercepted {
                physical: PhysicalKeyCode::Digit3,
                logical: MacKeyKind::Command('3'),
            }),
            KC_4 if shift => Some(MacIntercepted {
                physical: PhysicalKeyCode::Digit4,
                logical: MacKeyKind::Command('4'),
            }),
            KC_5 if shift => Some(MacIntercepted {
                physical: PhysicalKeyCode::Digit5,
                logical: MacKeyKind::Command('5'),
            }),
            _ => None,
        };
    }

    if ctrl && !cmd {
        return match keycode {
            KC_LEFT => Some(MacIntercepted {
                physical: PhysicalKeyCode::ArrowLeft,
                logical: MacKeyKind::Left,
            }),
            KC_RIGHT => Some(MacIntercepted {
                physical: PhysicalKeyCode::ArrowRight,
                logical: MacKeyKind::Right,
            }),
            KC_UP => Some(MacIntercepted {
                physical: PhysicalKeyCode::ArrowUp,
                logical: MacKeyKind::Up,
            }),
            KC_DOWN => Some(MacIntercepted {
                physical: PhysicalKeyCode::ArrowDown,
                logical: MacKeyKind::Down,
            }),
            _ => None,
        };
    }

    None
}

#[cfg(target_os = "macos")]
mod native {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rune_objc::app_kit::{NSApplication, NSRunningApplication, NSView, NSWindow};
    use rune_objc::foundation::NSThread;
    use rune_objc::{Retained, msg_send};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{MacIntercepted, cg_flags_to_mods, classify_macos_shortcut};
    use crate::platform::shortcuts_inhibit::{
        AcquireError, InterceptedKey, ShortcutsInhibitStatus,
    };

    const K_CG_SESSION_EVENT_TAP: u32 = 1;
    const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
    const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
    const K_CG_EVENT_KEY_DOWN: u32 = 10;
    const K_CG_EVENT_KEY_UP: u32 = 11;
    const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
    const K_CG_KEYBOARD_EVENT_AUTOREPEAT: u32 = 8;
    const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;

    type CGEventTapCallBack = unsafe extern "C" fn(
        proxy: *mut c_void,
        event_type: u32,
        event: *mut c_void,
        user_info: *mut c_void,
    ) -> *mut c_void;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        /// Checks Accessibility trust without prompting the user.
        fn AXIsProcessTrusted() -> u8;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: CGEventTapCallBack,
            user_info: *mut c_void,
        ) -> *mut c_void;
        fn CGEventTapEnable(tap: *mut c_void, enable: u8);
        fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
        fn CGEventGetFlags(event: *mut c_void) -> u64;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFMachPortCreateRunLoopSource(
            allocator: *const c_void,
            port: *mut c_void,
            order: isize,
        ) -> *mut c_void;
        fn CFMachPortInvalidate(port: *mut c_void);
        fn CFRunLoopGetCurrent() -> *mut c_void;
        fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopRemoveSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRelease(cf: *const c_void);
        static kCFRunLoopCommonModes: *const c_void;
    }

    #[doc(hidden)] pub struct TapContext {
        tap: std::cell::Cell<*mut c_void>,
        window_addr: usize,
        active: AtomicBool,
        disabled_by_user: AtomicBool,
        wake: Arc<dyn Fn() + Send + Sync>,
        queue: RefCell<Vec<InterceptedKey>>,
        held_keycodes: RefCell<Vec<(u16, MacIntercepted)>>,
    }

    fn target_window_is_key(target_addr: usize) -> bool {
        if !NSThread::is_main_thread() {
            return false;
        }
        if !NSRunningApplication::current_application().is_active() {
            return false;
        }
        // SAFETY: verified main thread above.
        let app = unsafe { NSApplication::shared_application() };
        // SAFETY: main-thread query of `-[NSApplication keyWindow]`.
        let key_window: *const NSWindow = unsafe { msg_send![&*app, keyWindow] };
        !key_window.is_null() && (key_window as usize) == target_addr
    }

    unsafe extern "C" fn tap_callback(
        _proxy: *mut c_void,
        event_type: u32,
        event: *mut c_void,
        user_info: *mut c_void,
    ) -> *mut c_void {
        if user_info.is_null() {
            return event;
        }
        // SAFETY: `user_info` points to our boxed `TapContext` on the main run loop and stays
        // valid strictly until after `CFMachPortInvalidate` and `CFRunLoopRemoveSource` in `Drop`.
        let ctx = unsafe { &*user_info.cast::<TapContext>() };
        if !ctx.active.load(Ordering::Acquire) {
            return event;
        }

        if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT {
            let tap = ctx.tap.get();
            if !tap.is_null() && target_window_is_key(ctx.window_addr) {
                // SAFETY: `tap` is our live CFMachPortRef on the main thread.
                unsafe { CGEventTapEnable(tap, 1) };
            }
            return event;
        }
        if event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT {
            ctx.disabled_by_user.store(true, Ordering::Release);
            ctx.held_keycodes.borrow_mut().clear();
            return event;
        }

        if event.is_null()
            || !matches!(event_type, K_CG_EVENT_KEY_DOWN | K_CG_EVENT_KEY_UP)
        {
            return event;
        }

        let intercepted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !target_window_is_key(ctx.window_addr) {
                ctx.held_keycodes.borrow_mut().clear();
                return false;
            }
            // SAFETY: `event` is a non-null CGEventRef delivered by CoreGraphics.
            let (raw_code, flags, repeat) = unsafe {
                (
                    CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE),
                    CGEventGetFlags(event),
                    CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_AUTOREPEAT) != 0,
                )
            };
            let Ok(keycode) = u16::try_from(raw_code) else {
                return false;
            };
            let mods = cg_flags_to_mods(flags);
            if event_type == K_CG_EVENT_KEY_DOWN {
                let Some(decoded) = classify_macos_shortcut(keycode, flags) else {
                    return false;
                };
                let mut held = ctx.held_keycodes.borrow_mut();
                if !held.iter().any(|&(k, _)| k == keycode) {
                    held.push((keycode, decoded));
                }
                drop(held);
                ctx.queue.borrow_mut().push(InterceptedKey {
                    physical: decoded.physical,
                    mods,
                    pressed: true,
                    repeat,
                    logical: Some(decoded.logical.into_key()),
                    logical_modifier: None,
                });
                (ctx.wake)();
                true
            } else {
                let mut held = ctx.held_keycodes.borrow_mut();
                let Some(pos) = held.iter().position(|&(k, _)| k == keycode) else {
                    return false;
                };
                let (_, decoded) = held.swap_remove(pos);
                drop(held);
                ctx.queue.borrow_mut().push(InterceptedKey {
                    physical: decoded.physical,
                    mods,
                    pressed: false,
                    repeat: false,
                    logical: Some(decoded.logical.into_key()),
                    logical_modifier: None,
                });
                (ctx.wake)();
                true
            }
        }))
        .unwrap_or(false);

        if intercepted {
            ptr::null_mut()
        } else {
            event
        }
    }

    /// RAII session `CGEventTap` active strictly while the window is key and trusted.
    #[doc(hidden)] pub struct MacGuard {
        tap: *mut c_void,
        source: *mut c_void,
        run_loop: *mut c_void,
        context: Box<TapContext>,
    }

    impl MacGuard {
        #[doc(hidden)] pub fn acquire(
            window: &winit::window::Window,
            wake: Arc<dyn Fn() + Send + Sync>,
        ) -> Result<(Self, ShortcutsInhibitStatus), AcquireError> {
            // Hard rule: NEVER prompt on macOS. Check Accessibility trust silently.
            // SAFETY: `AXIsProcessTrusted` is safe and never presents UI.
            if unsafe { AXIsProcessTrusted() } == 0 {
                return Err(AcquireError::PermissionRequired);
            }
            if !NSThread::is_main_thread() {
                return Err(AcquireError::Unsupported);
            }
            let RawWindowHandle::AppKit(handle) = window
                .window_handle()
                .map_err(|_| AcquireError::Unsupported)?
                .as_raw()
            else {
                return Err(AcquireError::Unsupported);
            };
            // SAFETY: `handle.ns_view` is a live `NSView` owned by `window` on the main thread.
            let ns_window = unsafe { handle.ns_view.cast::<NSView>().as_ref() }
                .window()
                .ok_or(AcquireError::Unsupported)?;
            let window_addr = Retained::as_ptr(&ns_window) as usize;

            let context = Box::new(TapContext {
                tap: std::cell::Cell::new(ptr::null_mut()),
                window_addr,
                active: AtomicBool::new(true),
                disabled_by_user: AtomicBool::new(false),
                wake,
                queue: RefCell::new(Vec::new()),
                held_keycodes: RefCell::new(Vec::new()),
            });
            let ctx_ptr = (&*context as *const TapContext).cast_mut().cast::<c_void>();
            let mask = (1u64 << K_CG_EVENT_KEY_DOWN) | (1u64 << K_CG_EVENT_KEY_UP);
            // SAFETY: `tap_callback` and `ctx_ptr` remain live until `Drop` invalidates the port
            // and removes the run loop source before dropping `context`.
            let tap = unsafe {
                CGEventTapCreate(
                    K_CG_SESSION_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_DEFAULT,
                    mask,
                    tap_callback,
                    ctx_ptr,
                )
            };
            if tap.is_null() {
                // Re-check trust silently in case permission was revoked concurrently.
                // SAFETY: `AXIsProcessTrusted` is safe and never presents UI.
                if unsafe { AXIsProcessTrusted() } == 0 {
                    return Err(AcquireError::PermissionRequired);
                }
                return Err(AcquireError::Unsupported);
            }
            context.tap.set(tap);
            // SAFETY: `tap` is a valid non-null CFMachPortRef; `CFRunLoopGetCurrent` is the main
            // thread's run loop.
            let (source, run_loop) = unsafe {
                let source = CFMachPortCreateRunLoopSource(ptr::null(), tap, 0);
                if source.is_null() {
                    CFMachPortInvalidate(tap);
                    CFRelease(tap.cast());
                    return Err(AcquireError::Unsupported);
                }
                let rl = CFRunLoopGetCurrent();
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, 1);
                (source, rl)
            };
            Ok((Self { tap, source, run_loop, context }, ShortcutsInhibitStatus::Active))
        }

        #[doc(hidden)] pub fn poll_status(&self) -> ShortcutsInhibitStatus {
            if self.context.disabled_by_user.load(Ordering::Acquire) {
                ShortcutsInhibitStatus::Inactive
            } else {
                ShortcutsInhibitStatus::Active
            }
        }

        #[doc(hidden)] pub fn drain_keys(&mut self) -> Vec<InterceptedKey> {
            self.context.queue.borrow_mut().drain(..).collect()
        }
    }

    impl Drop for MacGuard {
        fn drop(&mut self) {
            self.context.active.store(false, Ordering::Release);
            // SAFETY: Disable, remove from run loop, invalidate, and release strictly before
            // `self.context` drops so `tap_callback` can never see freed `user_info`.
            unsafe {
                if !self.tap.is_null() {
                    CGEventTapEnable(self.tap, 0);
                }
                if !self.run_loop.is_null() && !self.source.is_null() {
                    CFRunLoopRemoveSource(self.run_loop, self.source, kCFRunLoopCommonModes);
                }
                if !self.tap.is_null() {
                    CFMachPortInvalidate(self.tap);
                }
                if !self.source.is_null() {
                    CFRelease(self.source.cast());
                    self.source = ptr::null_mut();
                }
                if !self.tap.is_null() {
                    CFRelease(self.tap.cast());
                    self.tap = ptr::null_mut();
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub use native::MacGuard;