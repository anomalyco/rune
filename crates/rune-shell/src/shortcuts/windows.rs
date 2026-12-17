//! A message-only window receives `WM_HOTKEY` inside winit's event-loop thread.
//!
//! Press-only chord shortcuts use `RegisterHotKey` alone with no global keyboard hook. When at
//! least one hold-to-talk shortcut (release events) or modifier double-press is registered, a
//! `WH_KEYBOARD_LL` low-level keyboard hook is installed on the same thread and removed as soon
//! as the last hook-dependent registration is unregistered or the backend drops.

#![allow(unsafe_code)]

use super::{
    Backend, DoublePress, Shortcut, ShortcutDetails, ShortcutError, ShortcutId, ShortcutPhase, Sink,
    double_tap::{DoubleTapBank, win32_vk_to_modifier},
    native_status,
    parse::*,
};
use std::{cell::RefCell, collections::HashMap, ptr};
use winit::platform::scancode::PhysicalKeyExtScancode;
use rune_win32::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

struct ChordEntry {
    id: ShortcutId,
    vk: u32,
    wants_release: bool,
}

struct Context {
    sink: Sink,
    ids: RefCell<HashMap<i32, ChordEntry>>,
    /// Hold-to-talk chords currently pressed via `WM_HOTKEY`, waiting for their `vk` key-up.
    held_chords: RefCell<Vec<(ShortcutId, u32)>>,
    double_taps: RefCell<DoubleTapBank>,
}

impl Context {
    fn needs_hook(&self) -> bool {
        !self.double_taps.borrow().is_empty()
            || self.ids.borrow().values().any(|entry| entry.wants_release)
    }

    fn handle_ll_key(&self, vk: u32, down: bool, up: bool, raw_ms: u32) {
        if up {
            let mut released = Vec::new();
            self.held_chords.borrow_mut().retain(|&(id, held_vk)| {
                if held_vk == vk {
                    released.push(id);
                    false
                } else {
                    true
                }
            });
            for id in released {
                (self.sink)(id, ShortcutPhase::Released, None);
            }
        }
        let mut emitted = Vec::new();
        {
            let mut bank = self.double_taps.borrow_mut();
            if !bank.is_empty() {
                if let Some(modifier) = win32_vk_to_modifier(vk) {
                    if down || up {
                        let at_ms = bank.widen_ms(raw_ms);
                        bank.on_modifier_key(modifier, down, at_ms, &mut |id, phase| emitted.push((id, phase)));
                    }
                } else if down {
                    bank.on_other_key_down(&mut |id, phase| emitted.push((id, phase)));
                }
            }
        }
        for (id, phase) in emitted {
            (self.sink)(id, phase, None);
        }
    }
}

thread_local! {
    /// Active Win32 contexts on this event-loop thread that currently have `WH_KEYBOARD_LL`
    /// installed. `WH_KEYBOARD_LL` always dispatches on the installing thread.
    static HOOK_CONTEXTS: RefCell<Vec<*const Context>> = const { RefCell::new(Vec::new()) };
}

#[doc(hidden)] pub struct Native {
    window: HWND,
    hook: HHOOK,
    context: Box<Context>,
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Win32 passes a live `KBDLLHOOKSTRUCT` when `code == HC_ACTION`. Every context
    // pointer in `HOOK_CONTEXTS` is registered only while its boxed `Context` lives on this
    // thread and is removed before unhook/drop.
    unsafe {
        if code == HC_ACTION as i32 && l != 0 {
            let kb = &*(l as *const KBDLLHOOKSTRUCT);
            let msg = w as u32;
            let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
            if down || up {
                let contexts: Vec<*const Context> = HOOK_CONTEXTS.with(|list| list.borrow().clone());
                for ptr in contexts {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (&*ptr).handle_ll_key(kb.vkCode, down, up, kb.time);
                    })).ok();
                }
            }
        }
        CallNextHookEx(ptr::null_mut(), code, w, l)
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows owns the message parameters. The context outlives the window and is
    // only accessed on its creating thread; it is cleared before destruction completes.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        if message == WM_HOTKEY {
            let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Context;
            if let Some(context) = p.as_ref() {
                let entry = context.ids.borrow().get(&(w as i32)).map(|e| (e.id, e.vk, e.wants_release));
                if let Some((id, vk, wants_release)) = entry {
                    if wants_release {
                        let mut held = context.held_chords.borrow_mut();
                        if !held.iter().any(|&(existing, _)| existing == id) {
                            held.push((id, vk));
                        }
                    }
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (context.sink)(id, ShortcutPhase::Pressed, None);
                    })).ok();
                }
            }
            return 0;
        }
        if message == WM_NCDESTROY { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); }
        DefWindowProcW(hwnd, message, w, l)
    }
}

/// `"RuneGlobalShortcuts\0"` as UTF-16, widened at compile time instead of on each `new`.
static CLASS_NAME: [u16; 20] = {
    let ascii = b"RuneGlobalShortcuts\0";
    let mut wide = [0u16; 20];
    let mut i = 0;
    while i < ascii.len() {
        wide[i] = ascii[i] as u16;
        i += 1;
    }
    wide
};

#[cold]
#[inline(never)]
fn last_error() -> ShortcutError {
    // SAFETY: Reads this thread's last Win32 status immediately after a failed call.
    native_status(unsafe { GetLastError() }.into(), ERROR_HOTKEY_ALREADY_REGISTERED.into()).unwrap_err()
}

impl Native {
    #[doc(hidden)] pub fn new(sink: Sink) -> Result<Self, ShortcutError> {
        let class = &CLASS_NAME;
        let mut context = Box::new(Context {
            sink,
            ids: RefCell::default(),
            held_chords: RefCell::default(),
            double_taps: RefCell::default(),
        });
        // SAFETY: Class name is NUL-terminated; the box is stable until after DestroyWindow.
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            let wc = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS { return Err(last_error()); }
            let window = CreateWindowExW(0, class.as_ptr(), ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE,
                ptr::null_mut(), instance, (&mut *context as *mut Context).cast());
            if window.is_null() { return Err(last_error()); }
            Ok(Self { window, hook: ptr::null_mut(), context })
        }
    }

    fn ensure_hook(&mut self) -> Result<(), ShortcutError> {
        if !self.hook.is_null() { return Ok(()); }
        let ctx_ptr: *const Context = &*self.context;
        // SAFETY: `ll_keyboard_proc` is a valid hook proc in this module; `ctx_ptr` stays valid
        // until `uninstall_hook` removes it in `unregister` or `Drop`.
        let hook = unsafe {
            let instance = GetModuleHandleW(ptr::null());
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), instance, 0)
        };
        if hook.is_null() { return Err(last_error()); }
        self.hook = hook;
        HOOK_CONTEXTS.with(|list| list.borrow_mut().push(ctx_ptr));
        Ok(())
    }

    fn sync_hook(&mut self) {
        if self.hook.is_null() || self.context.needs_hook() { return; }
        self.uninstall_hook();
    }

    fn uninstall_hook(&mut self) {
        if self.hook.is_null() { return; }
        let ctx_ptr: *const Context = &*self.context;
        HOOK_CONTEXTS.with(|list| list.borrow_mut().retain(|&p| p != ctx_ptr));
        // SAFETY: `self.hook` was returned by `SetWindowsHookExW` on this thread.
        unsafe { UnhookWindowsHookEx(self.hook); }
        self.hook = ptr::null_mut();
    }
}

fn virtual_key(shortcut: &Shortcut) -> Result<u32, ShortcutError> {
    if shortcut.physical_key() == super::PhysicalKeyCode::PrintScreen {
        return Ok(u32::from(VK_SNAPSHOT));
    }
    let scan = shortcut.physical_key().to_scancode().ok_or_else(|| ShortcutError::InvalidAccelerator(shortcut.to_string()))?;
    // RegisterHotKey takes a virtual key. Resolve the physical scan code in the
    // current layout rather than assuming US letters. Re-register on layout changes.
    // SAFETY: `MapVirtualKeyW` takes integer values only and reads the active keyboard layout.
    let key = unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) };
    if key == 0 { return Err(ShortcutError::InvalidAccelerator(shortcut.to_string())); }
    Ok(key)
}

impl Backend for Native {
    fn register(&mut self, id: ShortcutId, shortcut: &Shortcut) -> Result<(), ShortcutError> {
        self.register_with(id, shortcut, &ShortcutDetails::default())
    }

    fn register_with(&mut self, id: ShortcutId, shortcut: &Shortcut, details: &ShortcutDetails) -> Result<(), ShortcutError> {
        let local = (1..=0xbfff).find(|id| !self.context.ids.borrow().contains_key(id))
            .ok_or_else(|| ShortcutError::Backend("Win32 hotkey id space exhausted".into()))?;
        let mut mods = MOD_NOREPEAT;
        for (bit, native) in [(CTRL, MOD_CONTROL), (ALT, MOD_ALT), (SHIFT, MOD_SHIFT), (SUPER, MOD_WIN)] {
            if shortcut.mods & bit != 0 { mods |= native; }
        }
        let key = virtual_key(shortcut)?;
        if details.wants_release {
            self.ensure_hook()?;
        }
        // SAFETY: RegisterHotKey and its window run on the event-loop thread.
        if unsafe { RegisterHotKey(self.window, local, mods, key) } == 0 {
            let err = last_error();
            self.sync_hook();
            return Err(err);
        }
        self.context.ids.borrow_mut().insert(local, ChordEntry { id, vk: key, wants_release: details.wants_release });
        Ok(())
    }

    fn register_double_press(&mut self, id: ShortcutId, trigger: DoublePress, _wants_release: bool) -> Result<(), ShortcutError> {
        self.context.double_taps.borrow_mut().register(id, trigger)?;
        if let Err(err) = self.ensure_hook() {
            self.context.double_taps.borrow_mut().unregister(id).ok();
            return Err(err);
        }
        Ok(())
    }

    fn unregister(&mut self, id: ShortcutId) -> Result<(), ShortcutError> {
        if self.context.double_taps.borrow().contains(id) {
            self.context.double_taps.borrow_mut().unregister(id)?;
            self.sync_hook();
            return Ok(());
        }
        let local = self.context.ids.borrow().iter().find(|(_, e)| e.id == id).map(|(k, _)| *k).ok_or(ShortcutError::UnknownId)?;
        // SAFETY: The hotkey belongs to this window and thread.
        if unsafe { UnregisterHotKey(self.window, local) } == 0 { return Err(last_error()); }
        self.context.ids.borrow_mut().remove(&local);
        self.context.held_chords.borrow_mut().retain(|&(held, _)| held != id);
        self.sync_hook();
        Ok(())
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.uninstall_hook();
        // SAFETY: Context remains alive throughout destruction. The host drops on this thread.
        unsafe {
            for (id, _) in self.context.ids.get_mut().drain() { UnregisterHotKey(self.window, id); }
            DestroyWindow(self.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShortcutModifier;
    use std::sync::{Arc, Mutex};

    #[test]
    fn printscreen_resolves_to_vk_snapshot() {
        for accel in ["printscreen", "print", "prtsc", "ctrl+printscreen", "alt+printscreen", "shift+printscreen"] {
            let shortcut: Shortcut = accel.parse().unwrap();
            assert_eq!(virtual_key(&shortcut), Ok(u32::from(VK_SNAPSHOT)), "{accel}");
        }
        let space: Shortcut = "ctrl+space".parse().unwrap();
        assert_eq!(virtual_key(&space), Ok(u32::from(VK_SPACE)));
    }

    #[test]
    fn low_level_hook_handler_emits_chord_releases_and_double_presses() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink_events = events.clone();
        let sink: Sink = Arc::new(move |id, phase, _| sink_events.lock().unwrap().push((id, phase)));
        let ctx = Context {
            sink,
            ids: RefCell::default(),
            held_chords: RefCell::new(vec![(ShortcutId(7), u32::from(VK_SPACE))]),
            double_taps: RefCell::default(),
        };
        ctx.double_taps.borrow_mut().register(ShortcutId(9), DoublePress::new(ShortcutModifier::RightAlt)).unwrap();
        assert!(ctx.needs_hook());

        // Key-up of a held chord's virtual key emits Released once.
        ctx.handle_ll_key(u32::from(VK_SPACE), false, true, 10);
        ctx.handle_ll_key(u32::from(VK_SPACE), false, true, 20);
        assert_eq!(*events.lock().unwrap(), vec![(ShortcutId(7), ShortcutPhase::Released)]);

        // Double-tap Right Alt (VK_RMENU = 0xA5), hold, then release.
        events.lock().unwrap().clear();
        ctx.handle_ll_key(u32::from(VK_RMENU), true, false, 100);
        ctx.handle_ll_key(u32::from(VK_RMENU), false, true, 140);
        ctx.handle_ll_key(u32::from(VK_RMENU), true, false, 260);
        ctx.handle_ll_key(u32::from(VK_RMENU), false, true, 900);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                (ShortcutId(9), ShortcutPhase::Pressed),
                (ShortcutId(9), ShortcutPhase::Released),
            ]
        );
    }
}
